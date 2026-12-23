//! Layout (milestone 3): sizes, alignments and offsets on the reference
//! target, the rules that keep a structure's layout exact, and which types
//! accept every bit pattern (see "Structures", "Tagged unions" and
//! "Memory-mapped I/O").

use std::rc::Rc;

use super::resolve::int_value;
use super::ty::{Const, Ty, TypeId, pointer_bytes};
use super::{Checker, TypeKind};
use crate::ast::{self, Annotation, DeclKind, Expr, ExprKind};
use crate::source::Span;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// In bytes, on its own.
    pub size: u64,
    /// In bytes.
    pub align: u64,
    /// The width inside a structure, in bits: a `bool` takes one bit there.
    pub bits: u64,
}

impl Layout {
    /// A type of whole bytes, aligned like a scalar of its size.
    fn bytes(size: u64) -> Layout {
        Layout { size, align: natural_alignment(size), bits: size * 8 }
    }
}

/// A scalar's alignment: the largest power of two that divides its size.
pub fn natural_alignment(size: u64) -> u64 {
    if size == 0 { 1 } else { size.isolate_lowest_one() }
}

/// The alignment of what is at an offset, in bytes, from an aligned address.
pub fn align_at(align: u64, offset: u64) -> u64 {
    if offset == 0 { align } else { align.min(natural_alignment(offset)) }
}

/// The bits that number `count` members: at least one.
fn tag_bits(count: usize) -> u64 {
    if count <= 2 { 1 } else { 64 - (count as u64 - 1).leading_zeros() as u64 }
}

/// A named type's layout, with the offset and width of each field or union
/// member, in bits from the start, in declaration order. `layout` is None
/// for a type without a size, or one the compiler cannot know yet.
pub struct TypeLayout {
    pub layout: Option<Layout>,
    pub fields: Vec<(u64, u64)>,
}

impl TypeLayout {
    fn unknown() -> TypeLayout {
        TypeLayout { layout: None, fields: Vec::new() }
    }
}

/// A field as the layout needs it.
struct Field {
    name: Option<String>,
    ty: Ty,
    span: Span,
    /// `align(N)` on the field.
    align: Option<u64>,
}

/// What a structure's annotations say about its layout.
#[derive(Default)]
pub struct StructNotes {
    pub padded: bool,
    pub align: Option<u64>,
}

/// An element of an array that packs elements of `each` bits over several
/// bytes: its byte, then its place there, as the bytes of a word, the first
/// bit counted from the most significant one, and a width.
pub fn packed_element(i: u64, each: u64) -> (usize, (u64, u64, u64)) {
    let bit = i * each;
    let start = if each < 8 { 8 - each - bit % 8 } else { 0 };
    (bit as usize / 8, (1, start, each))
}

impl Checker<'_> {
    pub fn layout(&mut self, ty: &Ty) -> Option<Layout> {
        Some(match ty {
            Ty::Bool => Layout { size: 1, align: 1, bits: 1 },
            Ty::Char => Layout::bytes(1),
            Ty::Int { bits, .. } => Layout::bytes(*bits as u64 / 8),
            // A float of an odd width is like as many bits.
            Ty::Float { .. } | Ty::Bits(_) => {
                let bits = ty.bit_width()? as u64;
                let size = bits.div_ceil(8);
                Layout { size, align: natural_alignment(size), bits }
            }
            Ty::Pointer(_) | Ty::Function(_) => Layout::bytes(pointer_bytes()),
            // A pointer and a length.
            Ty::Str | Ty::Slice(_) => {
                Layout { size: 2 * pointer_bytes(), align: pointer_bytes(), bits: 16 * pointer_bytes() }
            }
            // Laid out like a padded structure of the bytes, then a usize
            // length: the compiler's choice, which the spec leaves open.
            Ty::StringN(n) => {
                let size = n.next_multiple_of(pointer_bytes()) + pointer_bytes();
                Layout { size, align: pointer_bytes(), bits: size * 8 }
            }
            Ty::Array(of, n) => {
                let e = self.layout(of)?;
                Layout { size: e.size * n, align: e.align, bits: e.bits * n }
            }
            Ty::Named(id) => return self.type_layout(*id).layout,
            _ => return None,
        })
    }

    /// The alignment every value of a type has on its own; 1 when not known.
    pub fn align_of(&mut self, ty: &Ty) -> u64 {
        self.layout(ty).map_or(1, |l| l.align)
    }

    /// The alignment the address of a place is known to have: a field of an
    /// `align(1)` structure, or of one inside it, may have less than its type
    /// needs.
    pub fn place_align(&mut self, e: &Expr) -> u64 {
        let whole = self.ty_of(e, None);
        match &e.kind {
            ExprKind::Paren(inner) => self.place_align(inner),
            ExprKind::Member(base, member) if self.global_named(e).is_none() => {
                let (container, ty) = match self.ty_of(base, None) {
                    Ty::Pointer(p) => (self.align_of(&p.to), p.to.clone()),
                    ty => (self.place_align(base), ty),
                };
                let Ty::Named(id) = ty else { return self.align_of(&whole) };
                let position = self.members(id).iter().position(|m| m.name.as_deref() == Some(&member.name));
                match position.and_then(|i| self.type_layout(id).fields.get(i).copied()) {
                    Some((offset, _)) => align_at(container, offset / 8),
                    None => self.align_of(&whole),
                }
            }
            ExprKind::Index(base, _) => match self.ty_of(base, None) {
                Ty::Array(of, _) => {
                    let size = self.layout(&of).map_or(1, |l| l.size);
                    align_at(self.place_align(base), size)
                }
                _ => self.align_of(&whole),
            },
            _ => self.align_of(&whole),
        }
    }

    /// Whether a field of a structure is stored as its type is on its own:
    /// not as bits, nor as an array whose elements share bytes. Always so in
    /// a padded structure.
    pub fn stored_whole(&mut self, ty: &Ty, (offset, width): (u64, u64)) -> bool {
        offset.is_multiple_of(8) && self.layout(ty).is_none_or(|l| width == l.size * 8)
    }

    /// Whether elements that share bytes each stay inside one.
    fn elements_fit(&mut self, ty: &Ty) -> bool {
        let Some(l) = self.layout(ty) else { return true };
        match ty {
            Ty::Array(of, _) if l.bits > 8 => {
                let each = self.layout(of).map_or(8, |l| l.bits);
                (each.is_multiple_of(8) || 8 % each.max(1) == 0) && self.elements_fit(of)
            }
            _ => true,
        }
    }

    /// What a byte order changes in a value: how many parts of how many
    /// bytes. None for what a single byte holds, and for what has an order
    /// of its own, such as a structure.
    pub fn ordered_parts(&mut self, ty: &Ty) -> Option<(u64, u64)> {
        match ty {
            Ty::Array(of, n) => self.ordered_parts(of).map(|(count, size)| (n * count, size)),
            Ty::Slice(_) | Ty::Str | Ty::StringN(_) | Ty::Unknown | Ty::Param(_) => None,
            Ty::Named(id)
                if matches!(self.types[*id].kind, TypeKind::Struct | TypeKind::Union | TypeKind::Opaque)
                    && !self.optional_pointer(*id) =>
            {
                None
            }
            _ => self.layout(ty).filter(|l| l.size > 1).map(|l| (1, l.size)),
        }
    }

    /// Whether the structure declares its byte order.
    pub fn declares_order(&self, id: TypeId) -> bool {
        self.types[id].decl.is_some_and(|d| {
            let annotations = &self.decls[d].decl.qualifiers.annotations;
            annotations.iter().any(|(a, _)| matches!(a, Annotation::ByteOrder(_)))
        })
    }

    /// Whether a value has parts of several bytes in the target's order
    /// that no declaration mentions.
    fn undeclared_order(&mut self, ty: &Ty) -> bool {
        match ty {
            Ty::Array(of, _) => self.undeclared_order(of),
            Ty::Slice(_) | Ty::Str | Ty::StringN(_) => true,
            Ty::Named(id) if self.optional_pointer(*id) => false,
            Ty::Named(id) if self.types[*id].kind == TypeKind::Struct && self.declares_order(*id) => false,
            Ty::Named(id) => match self.types[*id].kind {
                TypeKind::Struct if self.types[*id].backing.is_some() => self.layout(ty).is_some_and(|l| l.size > 1),
                TypeKind::Struct => {
                    let types: Vec<Ty> = self.members(*id).into_iter().map(|m| m.ty).collect();
                    types.iter().any(|t| self.ordered_parts(t).is_some() || self.undeclared_order(t))
                }
                // The tag, or a payload.
                TypeKind::Union => self.layout(ty).is_some_and(|l| l.size > 1),
                _ => false,
            },
            _ => false,
        }
    }

    /// Why no pointer to a place can be made, whatever its alignment: it is
    /// bits, or it is stored in an order that its type does not say.
    fn unaddressable(&mut self, e: &Expr) -> Option<String> {
        match &e.kind {
            ExprKind::Paren(inner) => self.unaddressable(inner),
            ExprKind::Index(base, _) if matches!(self.ty_of(base, None), Ty::Array(..)) => self.unaddressable(base),
            ExprKind::Member(base, member) if self.global_named(e).is_none() => {
                let (inside, ty) = match self.ty_of(base, None) {
                    Ty::Pointer(p) => (None, p.to.clone()),
                    ty => (self.unaddressable(base), ty),
                };
                let Ty::Named(id) = ty else { return None };
                if inside.is_some() || self.types[id].kind != TypeKind::Struct {
                    return inside;
                }
                let members = self.members(id);
                let i = members.iter().position(|m| m.name.as_deref() == Some(&member.name))?;
                let field = members[i].ty.clone();
                if let Some(word) = self.types[id].backing.clone() {
                    return Some(format!("is bits of a {}", self.show(&word)));
                }
                let part = self.type_layout(id).fields.get(i).copied();
                if part.is_some_and(|part| !self.stored_whole(&field, part)) {
                    return Some("is bits inside a byte".into());
                }
                if self.declares_order(id) && self.ordered_parts(&field).is_some() {
                    return Some(format!("is stored in the byte order {} declares", self.types[id].name));
                }
                None
            }
            _ => None,
        }
    }

    /// Why no pointer to a place can be made: what uses it would read it
    /// wrong, or trust it to have its type's alignment (see "Structures").
    pub fn no_address(&mut self, e: &Expr) -> Option<String> {
        if let Some(reason) = self.unaddressable(e) {
            return Some(format!(
                "{} {reason}, so it has no address: copy it to a variable first",
                super::flow::render(e)
            ));
        }
        let ty = self.ty_of(e, None);
        let needed = self.align_of(&ty);
        if needed == 1 {
            return None;
        }
        let known = self.place_align(e);
        let shown = self.show(&ty);
        let name = super::flow::render(e);
        (known < needed)
            .then(|| format!("{name} is aligned to {known}, {shown} needs {needed}: copy it to a variable first"))
    }

    /// A named type's layout, computed once. Its errors are the
    /// declaration's; a generic type's are checked per specialization with
    /// the interpreter (milestone 4).
    pub fn type_layout(&mut self, id: TypeId) -> Rc<TypeLayout> {
        match self.layouts.get(&id) {
            Some(Some(l)) => return l.clone(),
            // A type that contains itself.
            Some(None) => return Rc::new(TypeLayout::unknown()),
            None => {}
        }
        self.layouts.insert(id, None);
        let mut errors = Vec::new();
        let computed = Rc::new(self.compute_layout(id, &mut errors));
        // Those of a specialization are reported where it is used.
        if self.types[id].args.is_empty() {
            for (span, message) in errors {
                self.error(span, message);
            }
        } else if !errors.is_empty() {
            self.layout_errors.insert(id, errors.into_iter().map(|(_, message)| message).collect());
        }
        self.layouts.insert(id, Some(computed.clone()));
        computed
    }

    fn compute_layout(&mut self, id: TypeId, errors: &mut Vec<(Span, String)>) -> TypeLayout {
        match self.types[id].kind {
            TypeKind::Opaque => TypeLayout::unknown(),
            // An error is a code: the smallest integer that numbers every
            // error of the program, 0 being no error.
            TypeKind::Errors => {
                let count: usize = self
                    .decls
                    .iter()
                    .map(|d| if let DeclKind::Errors { members, .. } = &d.decl.kind { members.len() } else { 0 })
                    .sum();
                let layout = Layout::bytes(if count < 256 { 1 } else { 2 });
                TypeLayout { layout: Some(layout), fields: Vec::new() }
            }
            TypeKind::Enum => {
                let layout = match self.types[id].backing.clone() {
                    Some(backing) => self.layout(&backing),
                    None => {
                        let bits = tag_bits(self.members(id).len());
                        let size = bits.div_ceil(8);
                        Some(Layout { size, align: natural_alignment(size), bits })
                    }
                };
                TypeLayout { layout, fields: Vec::new() }
            }
            TypeKind::Struct => self.struct_layout(id, errors).unwrap_or_else(TypeLayout::unknown),
            TypeKind::Union => self.union_layout(id, errors).unwrap_or_else(TypeLayout::unknown),
        }
    }

    /// The word of a backed structure on its own: its bytes, and its spare
    /// bits, the most significant ones, before the first field.
    pub fn backed_word(&mut self, id: TypeId) -> Option<(u64, u64)> {
        let backing = self.types[id].backing.clone().filter(|_| self.types[id].kind == TypeKind::Struct)?;
        self.layout(&backing).map(|l| (l.size, l.size * 8 - l.bits))
    }

    /// The fields of a structure or the members of a union, with their
    /// resolved types.
    fn fields(&mut self, id: TypeId) -> Option<Vec<Field>> {
        let decl = self.types[id].decl?;
        let entry = self.decls[decl].decl.clone();
        let ast_members = match &entry.kind {
            DeclKind::Struct { members: Some(members), .. } | DeclKind::Union { members, .. } => members,
            _ => return None,
        };
        let members = self.members(id);
        let ctx = self.instance_ctx(id);
        let mut fields = Vec::new();
        let ast_fields = ast_members.iter().filter_map(|m| match m {
            ast::Member::Field { annotations, span, .. } => Some((annotations, *span)),
            _ => None,
        });
        for ((annotations, span), member) in ast_fields.zip(members) {
            let align = self.in_ctx(ctx.clone(), |c| c.align_annotation(annotations));
            fields.push(Field { name: member.name, ty: member.ty, span, align });
        }
        Some(fields)
    }

    /// The value of an `align(N)` annotation, if there is one.
    pub fn align_annotation(&mut self, annotations: &[(Annotation, Span)]) -> Option<u64> {
        let expr = annotations.iter().find_map(|(a, _)| match a {
            Annotation::Align(e) => Some(e.clone()),
            _ => None,
        })?;
        match self.comptime_eval(&expr, Some(&Ty::usize()), "") {
            Const::Int(n) if n > 0 && (n as u64).is_power_of_two() => Some(n as u64),
            Const::Int(_) => {
                self.error(expr.span, "an alignment is a power of two");
                None
            }
            _ => None,
        }
    }

    /// A structure's `padded` and `align(N)`.
    pub fn struct_notes(&mut self, id: TypeId) -> StructNotes {
        let Some(decl) = self.types[id].decl else { return StructNotes::default() };
        let annotations = self.decls[decl].decl.qualifiers.annotations.clone();
        let ctx = self.instance_ctx(id);
        StructNotes {
            padded: annotations.iter().any(|(a, _)| matches!(a, Annotation::Padded)),
            align: self.in_ctx(ctx, |c| c.align_annotation(&annotations)),
        }
    }

    fn struct_layout(&mut self, id: TypeId, errors: &mut Vec<(Span, String)>) -> Option<TypeLayout> {
        let decl = self.types[id].decl?;
        let entry = self.decls[decl].decl.clone();
        let DeclKind::Struct { backing: backing_type, .. } = &entry.kind else { return None };
        let type_name = self.types[id].name.clone();
        let closing = Span { start: entry.span.end.saturating_sub(1), end: entry.span.end };
        let fields = self.fields(id)?;
        let mut layouts = Vec::new();
        for field in &fields {
            if let Ty::Named(f) = field.ty
                && self.types[f].kind == TypeKind::Opaque
            {
                let name = self.types[f].name.clone();
                errors.push((field.span, format!("{name} has no size: it is used behind a pointer only")));
            }
            layouts.push(self.layout(&field.ty));
        }

        // A backed structure: one word, which the fields fill exactly.
        if let Some(backing) = self.types[id].backing.clone() {
            let word = self.layout(&backing);
            if !matches!(backing, Ty::Bits(_) | Ty::Unknown)
                && let Some(t) = backing_type
            {
                errors.push((t.span, "a backed structure is backed by bits, such as b32 or bits(N)".into()));
            }
            if let Ty::Bits(n) = backing
                && !n.is_multiple_of(8)
                && let Some((_, span)) =
                    entry.qualifiers.annotations.iter().find(|(a, _)| matches!(a, Annotation::ByteOrder(_)))
            {
                errors.push((*span, format!("a b{n} is not whole bytes, so it has no byte order")));
            }
            if self.types[id].elided {
                return Some(TypeLayout { layout: word, fields: Vec::new() });
            }
            for field in &fields {
                let mut inner = &field.ty;
                while let Ty::Array(of, _) = inner {
                    inner = of;
                }
                let Ty::Named(f) = *inner else { continue };
                if self.types[f].kind != TypeKind::Struct {
                    continue;
                }
                let shown = self.show(inner);
                if self.declares_order(f) {
                    let message = format!("{shown} declares a byte order: in {type_name} it is bits of one word");
                    errors.push((field.span, message));
                } else if self.types[f].backing.is_none() {
                    let message = format!("{shown} is not backed: only a backed structure can be bits of {type_name}");
                    errors.push((field.span, message));
                }
            }
            let mut offsets = Vec::new();
            let mut position = 0;
            for l in &layouts {
                let width = (*l)?.bits;
                offsets.push((position, width));
                position += width;
            }
            if let Some(word) = word
                && position != word.bits
            {
                errors.push((closing, format!("the fields take {position} bits, not {}", word.bits)));
            }
            return Some(TypeLayout { layout: word, fields: offsets });
        }
        if self.types[id].elided {
            return None;
        }

        let notes = self.struct_notes(id);
        let mut position: u64 = 0;
        let mut align = 1;
        let mut offsets = Vec::new();
        for (field, l) in fields.iter().zip(&layouts) {
            let l = (*l)?;
            // In a padded structure, a field is stored as it is on its own.
            let width = if notes.padded { l.size * 8 } else { l.bits };
            let whole = width % 8 == 0 && width > 0;
            let field_align = if whole { l.align.max(field.align.unwrap_or(1)) } else { 1 };
            let in_one_byte = |position: u64| width > 0 && position / 8 == (position + width - 1) / 8;
            if notes.padded {
                position = position.next_multiple_of(field_align * 8);
            }
            let name = field.name.clone().unwrap_or_else(|| "the reserved field".into());
            if !in_one_byte(position) && !whole {
                errors.push((field.span, format!("{name} is not whole bytes and does not fit in one")));
            } else if !in_one_byte(position) && !position.is_multiple_of(8) {
                errors.push((field.span, format!("{name} starts in the middle of a byte")));
            } else if whole && !notes.padded && !self.elements_fit(&field.ty) {
                errors.push((field.span, format!("the elements of {name} do not fit whole in bytes")));
            } else if whole && position.is_multiple_of(8) {
                let required = notes.align.map_or(field_align, |a| a.min(field_align));
                if !(position / 8).is_multiple_of(required) {
                    let shown = self.show(&field.ty);
                    let offset = position / 8;
                    errors.push((
                        field.span,
                        format!("{name} is at offset {offset}, and {shown} needs a multiple of {required}"),
                    ));
                }
            }
            if whole {
                align = align.max(field_align);
            }
            offsets.push((position, width));
            position += width;
        }
        if self.declares_order(id) {
            for field in &fields {
                if self.undeclared_order(&field.ty) {
                    let shown = self.show(&field.ty);
                    let mut inner = &field.ty;
                    while let Ty::Array(of, _) = inner {
                        inner = of;
                    }
                    let message = match inner {
                        Ty::Named(f) if self.types[*f].kind == TypeKind::Struct => {
                            let inner = self.show(inner);
                            format!("{inner} has fields of several bytes: it declares its own byte order")
                        }
                        _ => format!("{shown} has no byte order: it cannot be in a structure that declares one"),
                    };
                    errors.push((field.span, message));
                }
            }
        }
        if !position.is_multiple_of(8) {
            let missing = 8 - position % 8;
            errors.push((closing, format!("{type_name} ends in the middle of a byte; add a reserved b{missing}")));
            position = position.next_multiple_of(8);
        }
        let align = notes.align.unwrap_or(align);
        let mut size = position / 8;
        if notes.padded {
            size = size.next_multiple_of(align);
        }
        Some(TypeLayout { layout: Some(Layout { size, align, bits: size * 8 }), fields: offsets })
    }

    /// Whether a type is `Optional(T*)`, which the compiler lays out as a
    /// pointer, with `none` stored as address 0.
    pub fn optional_pointer(&self, id: TypeId) -> bool {
        let info = &self.types[id];
        info.decl.is_some_and(|d| self.decls[d].module == 0)
            && info.name.starts_with("Optional(")
            && matches!(info.args.first(), Some((_, Const::Type(Ty::Pointer(_)))))
    }

    fn union_layout(&mut self, id: TypeId, errors: &mut Vec<(Span, String)>) -> Option<TypeLayout> {
        if self.optional_pointer(id) {
            return Some(TypeLayout { layout: Some(Layout::bytes(pointer_bytes())), fields: Vec::new() });
        }
        let fields = self.fields(id)?;
        if self.types[id].elided {
            return None;
        }
        let mut payloads = Vec::new();
        for field in &fields {
            let l = if field.ty == Ty::Void { Layout { size: 0, align: 1, bits: 0 } } else { self.layout(&field.ty)? };
            payloads.push(l);
        }
        let backing = self.types[id].backing.clone();
        let tag_layout = match &backing {
            Some(tag) => self.layout(tag)?,
            None => {
                let bits = tag_bits(fields.len());
                Layout { size: bits.div_ceil(8), align: 1, bits }
            }
        };
        // Every payload fits in the rest of the tag's byte, or each is
        // stored as it is on its own, after the bytes of the tag.
        let in_byte = payloads.iter().all(|l| tag_layout.bits + l.bits <= 8);
        if !in_byte {
            for l in &mut payloads {
                l.bits = l.size * 8;
            }
        }
        let payload_bits = payloads.iter().map(|l| l.bits).max().unwrap_or(0);
        let payload_align = if in_byte { 1 } else { payloads.iter().map(|l| l.align).max().unwrap_or(1) };
        let (tag_width, size, align) = match backing {
            // A backed tag keeps its width: the payload must be aligned
            // after it.
            Some(_) => {
                let t = tag_layout;
                for (field, l) in fields.iter().zip(&payloads) {
                    if in_byte || l.bits == 0 {
                        continue;
                    }
                    if t.bits % 8 != 0 || (t.bits / 8) % l.align != 0 {
                        let shown = self.show(&field.ty);
                        let offset = t.bits as f64 / 8.0;
                        errors.push((
                            field.span,
                            format!("the payload is at offset {offset}, and {shown} needs a multiple of {}", l.align),
                        ));
                    }
                }
                ((t.bits), (t.bits + payload_bits).div_ceil(8), t.align.max(payload_align))
            }
            None => {
                if in_byte {
                    (tag_layout.bits, 1, 1)
                } else {
                    // The tag takes whole bytes, at least the payload's
                    // alignment, so that the payload area starts aligned.
                    let tag_bytes = tag_layout.size.max(payload_align);
                    (
                        tag_bytes * 8,
                        tag_bytes + payload_bits.div_ceil(8),
                        payload_align.max(natural_alignment(tag_bytes)),
                    )
                }
            }
        };
        let offsets = payloads.iter().map(|l| (tag_width, l.bits)).collect();
        Some(TypeLayout { layout: Some(Layout { size, align, bits: size * 8 }), fields: offsets })
    }

    /// Checks that an array's elements can follow each other: an element's
    /// size is a multiple of its alignment.
    pub fn check_array_element(&mut self, element: &Ty, span: Span) {
        if let Some(l) = self.layout(element)
            && l.size % l.align != 0
        {
            let shown = self.show(element);
            self.error(span, format!("{shown} takes {} bytes, not a multiple of {}", l.size, l.align));
        }
    }

    // ------------------------------------------------------- bit patterns

    /// The values of a backed enum's members.
    pub fn enum_values(&mut self, id: TypeId) -> Vec<Option<i128>> {
        let Some(decl) = self.types[id].decl else { return Vec::new() };
        let DeclKind::Enum { members, .. } = &self.decls[decl].decl.kind.clone() else { return Vec::new() };
        let ctx = self.instance_ctx(id);
        members
            .iter()
            .map(|m| match &m.value {
                Some(ast::Expr { kind: ast::ExprKind::Int(text), .. }) => int_value(text),
                Some(e) => match self.in_ctx(ctx.clone(), |c| c.comptime_eval(e, None, "")) {
                    Const::Int(n) => Some(n),
                    _ => None,
                },
                None => None,
            })
            .collect()
    }

    /// The first pattern of its backing type that a backed enum has no
    /// member for, written like a literal of that type.
    fn missing_pattern(&mut self, id: TypeId, backing: &Ty) -> Option<String> {
        let values = self.enum_values(id);
        if values.iter().any(Option::is_none) {
            return None;
        }
        let values: Vec<i128> = values.into_iter().flatten().collect();
        let (signed, width) = match backing {
            Ty::Int { signed, bits } => (*signed, *bits),
            Ty::Bits(n) => (false, *n),
            _ => return None,
        };
        let limit = if signed { 1i128 << (width - 1) } else { 1i128 << width };
        let candidates = (0..=values.len() as i128).take_while(|v| *v < limit);
        let negatives = (1..=values.len() as i128 + 1).map(|v| -v).take_while(|v| signed && *v >= -limit);
        let missing = candidates.chain(negatives).find(|v| !values.contains(v))?;
        Some(match backing {
            Ty::Bits(n) if *n < 8 => format!("0b{missing:0width$b}", width = *n as usize),
            Ty::Bits(n) => format!("0x{missing:0width$X}", width = n.div_ceil(4) as usize),
            _ => missing.to_string(),
        })
    }

    /// The bits of a value on its own that are its value, when its bytes
    /// have spare ones: always 0 in memory (see "Bits"). For an array, those
    /// of an element.
    pub fn value_mask(&mut self, ty: &Ty) -> Option<u64> {
        match ty {
            Ty::Array(of, _) => self.value_mask(of),
            Ty::Bool | Ty::Bits(_) | Ty::Float { .. } => {
                let bits = self.layout(ty)?.bits;
                (bits % 8 != 0).then(|| (1 << bits) - 1)
            }
            Ty::Named(id) => {
                let backing = self.types[*id].backing.clone();
                let word = matches!(self.types[*id].kind, TypeKind::Enum | TypeKind::Struct);
                backing.filter(|_| word).and_then(|b| self.value_mask(&b))
            }
            _ => None,
        }
    }

    /// Why a type does not accept every bit pattern, or None when it does
    /// (see "Memory-mapped I/O"). With `checked`, a backed enum that some
    /// patterns miss is accepted, since a `.from` copy checks it. Spare bits
    /// do not count: they are not part of the value.
    pub fn rejects_patterns(&mut self, ty: &Ty, checked: bool) -> Option<String> {
        match ty {
            Ty::Array(of, _) => self.rejects_patterns(of, checked),
            Ty::Pointer(_) | Ty::Slice(_) | Ty::Str | Ty::Function(_) => {
                Some(format!("{} is a pointer, which does not accept every pattern", self.show(ty)))
            }
            Ty::StringN(_) => Some(format!("{} has a length, which does not accept every pattern", self.show(ty))),
            Ty::Named(id) => self.named_rejects_patterns(*id, checked),
            _ => None,
        }
    }

    fn named_rejects_patterns(&mut self, id: TypeId, checked: bool) -> Option<String> {
        let name = self.types[id].name.clone();
        match self.types[id].kind {
            TypeKind::Enum => match self.types[id].backing.clone() {
                None => Some(format!("{name} is a plain enum")),
                Some(_) if checked => None,
                Some(backing) => {
                    self.missing_pattern(id, &backing).map(|pattern| format!("{name} has no member for {pattern}"))
                }
            },
            TypeKind::Errors => Some(format!("{name} is an error set")),
            TypeKind::Union if self.optional_pointer(id) => Some(format!("{name} is a pointer: only C can pass one")),
            TypeKind::Union => Some(format!("{name} is a union")),
            TypeKind::Opaque => None,
            TypeKind::Struct => {
                if self.struct_notes(id).padded {
                    return Some(format!("{name} is padded"));
                }
                for member in self.members(id) {
                    if matches!(member.ty, Ty::Pointer(_) | Ty::Slice(_) | Ty::Str | Ty::Function(_)) {
                        return Some(format!("{name} has a pointer field, which does not accept every pattern"));
                    }
                    if let Some(reason) = self.rejects_patterns(&member.ty, checked) {
                        return Some(reason);
                    }
                }
                None
            }
        }
    }

    /// Why a type cannot be read through a volatile pointer, if it cannot.
    /// Each field of a plain structure is a register; a backed structure or
    /// a scalar is one, of exactly 8, 16, 32 or 64 bits: spare bits would be
    /// written as 0.
    pub fn register_error(&mut self, ty: &Ty) -> Option<String> {
        if let Ty::Named(id) = ty
            && self.types[*id].kind == TypeKind::Struct
            && self.types[*id].backing.is_none()
        {
            let id = *id;
            let name = self.types[id].name.clone();
            let notes = self.struct_notes(id);
            if notes.padded {
                return Some(format!("{name} is padded"));
            }
            if notes.align == Some(1) {
                return Some(format!("{name} is align(1): its fields are not aligned registers"));
            }
            for (i, member) in self.members(id).into_iter().enumerate() {
                let part = self.type_layout(id).fields.get(i).copied();
                if let Some(field) = &member.name
                    && part.is_some_and(|part| !self.stored_whole(&member.ty, part))
                {
                    return Some(match member.ty {
                        Ty::Array(..) => {
                            format!("the elements of {field} are smaller than a byte; put them in a backed structure")
                        }
                        _ => format!("{field} is smaller than a byte; put it in a backed structure"),
                    });
                }
                if notes.align.is_some_and(|a| a < self.align_of(&member.ty)) {
                    return Some(format!("{name} is align({}): its fields are not aligned registers", notes.align?));
                }
                if member.name.is_some()
                    && let Some(reason) = self.register_error(&member.ty)
                {
                    return Some(reason);
                }
            }
            return None;
        }
        if let Ty::Array(of, _) = ty {
            return self.register_error(of);
        }
        if let Some(reason) = self.rejects_patterns(ty, false) {
            return Some(reason);
        }
        let l = self.layout(ty)?;
        if !matches!(l.bits, 8 | 16 | 32 | 64) {
            let shown = self.show(ty);
            return Some(format!("a register has 8, 16, 32 or 64 bits; {shown} has {}", l.bits));
        }
        None
    }
}
