//! Number literals of a type (see "Number literals of a type"): a structure
//! or a union that declares `from(str)` takes them, and the compiler calls it
//! with the text of the literal.

use super::eval::{Mode, Stop, Tv};
use super::ty::{Const, Ty, TypeId};
use super::{Checker, DeclId, TypeKind};
use crate::ast::{BinaryOp, Expr, ExprKind, UnaryOp};
use crate::source::Span;

/// The value of a literal, or why the type cannot hold it: no message when
/// the evaluation met an error that is reported elsewhere.
pub type LiteralValue = Result<Const, Option<String>>;

/// The text of a number literal, as `from(str)` receives it: with its sign,
/// without the `_`.
pub fn number_literal(e: &Expr) -> Option<String> {
    match &e.kind {
        ExprKind::Int(text) | ExprKind::Float(text) => Some(text.replace('_', "")),
        ExprKind::Unary(UnaryOp::Negate, inner) => match &inner.kind {
            ExprKind::Int(_) | ExprKind::Float(_) => Some(format!("-{}", number_literal(inner)?)),
            _ => None,
        },
        _ => None,
    }
}

/// A literal, or an expression made only of literals: it takes the type of
/// its context.
pub fn is_literalish(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Int(_) | ExprKind::Float(_) => true,
        ExprKind::Paren(inner) | ExprKind::Unary(UnaryOp::Negate, inner) => is_literalish(inner),
        ExprKind::Binary(op, l, r) => !is_comparison(*op) && is_literalish(l) && is_literalish(r),
        _ => false,
    }
}

/// An expression that can be made of literals without being written as one:
/// `if (b) 1 else 2`, `comptime 1`, `[1, 2][n]`.
fn hides_literals(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Index(base, _) => literal_array(base),
        ExprKind::If { .. } | ExprKind::Match(_) | ExprKind::Comptime(_) => true,
        _ => false,
    }
}

/// An array literal, or an element of one.
pub fn literal_array(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Paren(inner) | ExprKind::Index(inner, _) => literal_array(inner),
        ExprKind::ArrayLiteral(_) | ExprKind::Repeat(..) => true,
        _ => false,
    }
}

pub fn is_literal_type(ty: &Ty) -> bool {
    matches!(ty, Ty::IntLiteral | Ty::FloatLiteral)
}

pub fn is_comparison(op: BinaryOp) -> bool {
    matches!(op, BinaryOp::Eq | BinaryOp::Ne | BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge)
}

impl Checker<'_> {
    /// Whether an expression has no type but the one its context gives,
    /// because it is made of literals.
    pub fn is_literal(&mut self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Paren(inner) | ExprKind::Unary(UnaryOp::Negate, inner) => self.is_literal(inner),
            ExprKind::Binary(op, l, r) => !is_comparison(*op) && self.is_literal(l) && self.is_literal(r),
            _ => is_literalish(e) || hides_literals(e) && is_literal_type(&self.own_type(e)),
        }
    }

    /// The type that an expression has where nothing expects one, found
    /// without reporting. It is kept until the expression around it is
    /// checked: each level of `(if (b) 1 else 2) + 1 + 1` asks for it.
    pub fn own_type(&mut self, e: &Expr) -> Ty {
        if let Some(known) = self.own_types.get(&e.span) {
            return known.clone();
        }
        self.choosing += 1;
        let ty = self.aside(|c| c.value_of(e, None)).ty;
        self.choosing -= 1;
        if self.choosing > 0 {
            self.own_types.insert(e.span, ty.clone());
        }
        ty
    }

    /// The type that an index, a bound or an array's size is read with. Any integer will do: only
    /// a literal is a `usize`, and `(if (a) b else 0) + 1` keeps its own type.
    pub fn index_type(&mut self, index: &Expr) -> Ty {
        match &index.kind {
            ExprKind::Paren(inner) => self.index_type(inner),
            // What is expected changes nothing for these.
            ExprKind::Int(_) | ExprKind::Name(_) | ExprKind::Member(..) | ExprKind::Index(..) => Ty::usize(),
            _ => match self.own_type(index) {
                own @ Ty::Int { .. } => own,
                _ => Ty::usize(),
            },
        }
    }

    /// Reports an integer literal and a floating-point literal that nothing
    /// gives a type, once for an expression, and returns the type of the two.
    /// They are still literals, which what comes after them can give a type.
    pub fn mixed_literals(&mut self, first: &Ty, second: &Ty, span: Span) -> Ty {
        let (first, second) = (self.show(first), self.show(second));
        let messages = [(&first, &second), (&second, &first)].map(|(a, b)| format!("{a} and {b} are different types"));
        let inside = |s: Span| span.start <= s.start && s.end <= span.end;
        if !self.diags.iter().any(|d| inside(d.span) && messages.contains(&d.message)) {
            let [message, _] = messages;
            self.error(span, message);
        }
        Ty::FloatLiteral
    }

    /// The type an array literal takes, when an element of it is read where a
    /// type is expected: a `u8[2]` in `u8 x = [1, 2][n];`.
    pub fn array_read(&mut self, base: &Expr, expected: Option<&Ty>) -> Option<Ty> {
        let expected = expected?;
        if !literal_array(base) {
            return None;
        }
        fn item(ty: &Ty) -> &Ty {
            if let Ty::Array(of, _) = ty { item(of) } else { ty }
        }
        if !matches!(item(expected), Ty::Int { .. } | Ty::Bits(_) | Ty::Float { .. } | Ty::Named(_)) {
            return None;
        }
        match self.own_type(base) {
            ty @ Ty::Array(_, n) if is_literal_type(item(&ty)) => Some(Ty::Array(expected.clone().into(), n)),
            _ => None,
        }
    }

    /// The type that the elements of an array literal share, when nothing
    /// expects one: that of the first element that has one.
    pub fn shared_type(&mut self, elements: &[Expr]) -> Option<Ty> {
        let mut shared = None;
        for element in elements {
            let ty = self.own_type(element);
            match (&shared, &ty) {
                (_, Ty::IntLiteral | Ty::Never) if shared.is_some() => {}
                (_, Ty::IntLiteral | Ty::FloatLiteral) => shared = Some(ty),
                _ => return Some(ty),
            }
        }
        shared
    }

    /// The `from(str)` that a type declares.
    pub fn from_str_of(&mut self, id: TypeId) -> Option<DeclId> {
        if !matches!(self.types[id].kind, TypeKind::Struct | TypeKind::Union) {
            return None;
        }
        let set = self.namespace_entries(id, "from");
        set.into_iter().find(|&f| {
            let info = self.quietly(|c| c.signature(f, Some(id)));
            matches!(&info.params[..], [p] if p.ty == Ty::Str) && info.returns == Ty::Named(id)
        })
    }

    /// The type that takes a number literal, the text it receives and its
    /// function, when the context expects one that declares `from(str)`.
    pub fn taken_literal(&mut self, e: &Expr, expected: Option<&Ty>) -> Option<(TypeId, String, DeclId)> {
        let Some(Ty::Named(id)) = expected else { return None };
        let text = number_literal(e)?;
        Some((*id, text, self.from_str_of(*id)?))
    }

    /// Checks a literal that a type takes.
    pub fn check_literal(&mut self, id: TypeId, text: &str, from: DeclId, span: Span) {
        let entry = &self.decls[from];
        if entry.module != self.ctx.module && !entry.decl.qualifiers.public {
            let message =
                format!("from(str) of {} is private to {}", self.types[id].name, self.module_name(entry.module));
            self.error(span, message);
            return;
        }
        if let Err(Some(message)) = self.literal_value(id, text, from, span) {
            self.error(span, message);
        }
    }

    /// Why a structure or a union takes no number literal.
    pub fn takes_no_literal(&self, ty: &Ty) -> Option<String> {
        match ty {
            Ty::Named(id) if matches!(self.types[*id].kind, TypeKind::Struct | TypeKind::Union) => {
                Some(format!("{} does not declare from(str)", self.show(ty)))
            }
            _ => None,
        }
    }

    /// `T.from(text)`, computed once for each text.
    pub fn literal_value(&mut self, id: TypeId, text: &str, from: DeclId, span: Span) -> LiteralValue {
        if !self.is_concrete(&Ty::Named(id)) {
            return Err(None);
        }
        let key = (id, text.to_string());
        if let Some(known) = self.literals.get(&key) {
            return known.clone();
        }
        let shown = self.types[id].name.clone();
        let circular = format!("{shown}.from(str) needs the {shown} {text} to compute it");
        self.literals.insert(key.clone(), Err(Some(circular)));
        // An evaluation of its own, whatever asks for it.
        let frames = std::mem::take(&mut self.frames);
        let steps = std::mem::replace(&mut self.steps, 0);
        let speculative = std::mem::replace(&mut self.speculative, 0);
        let argument = Tv::new(Const::Str(text.as_bytes().into()), Ty::Str);
        let result = self.call(from, Some(id), vec![argument], span, Mode::Comptime);
        let value = match result {
            Ok(tv) if tv.value == Const::Unknown => Err(None),
            Ok(tv) => Ok(tv.value),
            Err(Stop::Fail(error)) => Err(Some(format!("{}: {shown} cannot hold {text}", self.show_value(&error)))),
            Err(stop) => {
                let reported = std::mem::take(self.diags);
                self.report_stop(stop, span, &format!("{shown} {text}"));
                let found = std::mem::replace(self.diags, reported);
                Err(found.into_iter().next().map(|d| d.message))
            }
        };
        self.frames = frames;
        self.steps = steps;
        self.speculative = speculative;
        self.literals.insert(key, value.clone());
        value
    }
}
