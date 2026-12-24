//! What each name of a program refers to, for an editor: recorded while the
//! checker resolves them, and only when asked.
//!
//! A place is a module and a span. The span alone would not do: in the
//! reference's examples, the modules of the standard library and those of the
//! example start at 0 each.

use std::collections::HashMap;

use super::expr::Val;
use super::provided::Provided;
use super::ty::{Const, Ty, TypeId};
use super::{Checker, DeclId, HOOKS, Item, Layer, ModRef, decl_fn_params, decl_name, decl_params};
use crate::ast::{self, DeclKind, Expr, ExprKind};
use crate::names::{Names, Proposal, Signature, Target};
use crate::source::Span;

/// The module and the span of a name where it is declared. A module's own is
/// empty, at its start.
pub type Place = (usize, Span);

#[derive(Default)]
pub struct Index {
    pub on: bool,
    /// Where each module starts.
    pub starts: Vec<usize>,
    uses: HashMap<Place, Vec<Place>>,
    /// Names that several functions share, for the calls that choose none.
    possible: HashMap<Place, Vec<Place>>,
    /// The elements of the `comptime for` statements: the module, the loop, the
    /// name.
    loops: Vec<(usize, Span, ast::Ident)>,
    /// Where a declaration is, such as `drivers.uart.Flags`.
    paths: HashMap<Place, String>,
    /// Names that the compiler provides: nothing declares them.
    pub provided: HashMap<Place, Provided>,
    /// Why a declaration cannot have another name.
    fixed: HashMap<Place, String>,
    /// What the compiler knows of a declaration, besides its text.
    notes: HashMap<Place, String>,
}

impl Index {
    /// Removes what a name refers to, and returns the first.
    pub fn forgets(&mut self, at: Place) -> Option<Place> {
        let (chosen, possible) = (self.uses.remove(&at), self.possible.remove(&at));
        chosen.or(possible)?.first().copied()
    }
}

fn add(to: &mut HashMap<Place, Vec<Place>>, at: Place, places: Vec<Place>) {
    let known = to.entry(at).or_default();
    for place in places {
        if !known.contains(&place) {
            known.push(place);
        }
    }
}

/// The span of a callee's last name.
fn last_span(callee: &Expr) -> Option<Span> {
    match &callee.kind {
        ExprKind::Name(_) => Some(callee.span),
        ExprKind::Member(_, member) => Some(member.span),
        ExprKind::Paren(inner) => last_span(inner),
        _ => None,
    }
}

impl Checker<'_> {
    pub fn index_on(&self) -> bool {
        self.index.on
    }

    pub fn refers(&mut self, span: Span, place: Place) {
        self.refers_from(self.ctx.module, span, place);
    }

    pub fn refers_from(&mut self, module: usize, span: Span, place: Place) {
        if self.index.on {
            add(&mut self.index.uses, (module, span), vec![place]);
        }
    }

    pub fn place_of(&self, id: DeclId) -> Option<Place> {
        decl_name(&self.decls[id].decl).map(|name| (self.decls[id].module, name.span))
    }

    /// `N` in `@T.arguments.N`.
    pub fn refers_to_argument(&mut self, span: Span, id: TypeId, name: &str) {
        let Some(decl) = self.types[id].decl else { return };
        let param = decl_params(&self.decls[decl].decl).into_iter().flatten().find(|p| p.name.name == name);
        if let Some(at) = param.map(|p| p.name.span) {
            self.refers(span, (self.types[id].module, at));
        }
    }

    pub fn refers_to_module(&mut self, module: usize, span: Span, to: ModRef) {
        let to = match to {
            ModRef::Known(m) => Some(m),
            ModRef::StdC => self.std_c(),
            _ => None,
        };
        if let Some(m) = to
            && let Some(&start) = self.index.starts.get(m)
            && self.index.on
        {
            add(&mut self.index.uses, (module, span), vec![(m, Span::new(start, start))]);
        }
    }

    pub fn refers_to_item(&mut self, span: Span, item: Item) {
        if !self.index.on {
            return;
        }
        match item {
            Item::Module(m) => self.refers_to_module(self.ctx.module, span, m),
            Item::Decl(id) if matches!(self.decls[id].decl.kind, DeclKind::Function { .. }) => {
                let set = self.functions_named(id);
                self.refers_to_any(span, &set);
            }
            Item::Decl(id) => self.refers_to_any(span, &[id]),
        }
    }

    /// A name of a declaration, or of several functions.
    pub fn refers_to_any(&mut self, span: Span, set: &[DeclId]) {
        if self.index.on {
            let places: Vec<Place> = set.iter().filter_map(|id| self.place_of(*id)).collect();
            let to = if set.len() == 1 { &mut self.index.uses } else { &mut self.index.possible };
            add(to, (self.ctx.module, span), places);
        }
    }

    /// The function that a call chose.
    pub fn refers_to_callee(&mut self, callee: &Expr, val: &Val) {
        if let Val::Func { decl, .. } = val
            && let Some(span) = last_span(callee)
        {
            self.refers_to_any(span, &[*decl]);
        }
    }

    /// A built-in type: what declares it, `uint` for `u32`.
    pub fn refers_to_builtin(&mut self, span: Span, ty: &Ty) {
        if self.index.on
            && let Some((id, _)) = self.declaration_of(ty)
        {
            self.refers_to_any(span, &[id]);
        }
    }

    /// `T.from` or `T.truncate`, before the argument chooses one.
    pub fn refers_to_conversions(&mut self, span: Span, ty: &Ty, name: &str) {
        if !self.index.on {
            return;
        }
        let owner = match ty {
            Ty::Named(id) => self.types[*id].decl,
            _ => self.declaration_of(ty).map(|(id, _)| id),
        };
        let set = owner.and_then(|owner| self.namespaces.get(&owner)?.get(name)).cloned().unwrap_or_default();
        let places = set.iter().filter_map(|id| self.place_of(*id)).collect();
        add(&mut self.index.possible, (self.ctx.module, span), places);
    }

    /// The conversion that an argument of this type chose.
    pub fn refers_to_conversion(&mut self, callee: &Expr, to: &Ty, name: &'static str, from: &Ty) {
        if self.index.on
            && !matches!(to, Ty::Named(_))
            && let Some(span) = last_span(callee)
            && let Some(id) = self.conversion_declared(to, name, from)
        {
            self.refers_to_any(span, &[id]);
        }
    }

    /// A field, a member of an enum or of a union, or an error.
    pub fn refers_to_member(&mut self, span: Span, id: TypeId, name: &str) {
        if self.index.on
            && let Some(decl) = self.types[id].decl
            && let Some(at) = member_names(&self.decls[decl].decl).into_iter().flatten().find(|n| n.name == name)
        {
            self.refers(span, (self.types[id].module, at.span));
        }
    }

    /// A comptime parameter, or the element of a `comptime for`: nothing keeps
    /// where it is declared, but the innermost declaration around it has it.
    pub fn refers_to_parameter(&mut self, span: Span, name: &str) {
        if !self.index.on {
            return;
        }
        let module = self.ctx.module;
        let around = |s: Span| s.start <= span.start && span.end <= s.end;
        let loops = self.index.loops.iter().filter(|(m, s, n)| *m == module && around(*s) && n.name == name);
        let mut found: Vec<(Span, Span)> = loops.map(|(_, s, n)| (*s, n.span)).collect();
        for entry in self.decls.iter().filter(|d| d.module == module && around(d.decl.span)) {
            let params = decl_fn_params(&entry.decl).iter().chain(decl_params(&entry.decl).into_iter().flatten());
            let of_loops = entry.layers.iter().filter_map(|l| match l {
                Layer::For { of, .. } => Some(of),
                _ => None,
            });
            let of_loops = of_loops.flat_map(|f| [Some(&f.element.1), f.index.as_ref().map(|i| &i.1)]).flatten();
            let names = params.map(|p| &p.name).chain(of_loops);
            found.extend(names.filter(|n| n.name == name).map(|n| (entry.decl.span, n.span)));
        }
        if let Some((_, at)) = found.into_iter().min_by_key(|(s, _)| s.end - s.start) {
            self.refers(span, (module, at));
        }
    }

    pub fn declares_loop(&mut self, f: &ast::For) {
        if self.index.on {
            let around = f.element.0.span.to(f.body.span);
            for name in [Some(&f.element.1), f.index.as_ref().map(|i| &i.1)].into_iter().flatten() {
                self.refers(name.span, (self.ctx.module, name.span));
                let entry = (self.ctx.module, around, name.clone());
                if !self.index.loops.iter().any(|(m, _, n)| *m == entry.0 && n.span == name.span) {
                    self.index.loops.push(entry);
                }
            }
        }
    }

    /// The names in a `comptime for` that declares functions: its body is not
    /// checked as a statement's is, and its list only evaluated.
    pub fn refers_in_layer(&mut self, f: &ast::For) {
        self.refers(f.element.1.span, (self.ctx.module, f.element.1.span));
        if let Some((ty, name)) = &f.index {
            if self.completing.on {
                self.resolve_type(ty);
            }
            self.refers_to_builtin(ty.span, &Ty::usize());
            self.refers(name.span, (self.ctx.module, name.span));
        }
        if let ExprKind::Name(name) = &f.source.kind
            && self.lookup_binding(name).is_none()
            && let Some(item) = self.lookup_item(self.ctx.module, name)
        {
            self.refers_to_item(f.source.span, item);
        }
    }

    /// A name where it is declared refers to itself.
    fn declares(&mut self, module: usize, span: Span, path: Option<String>) {
        add(&mut self.index.uses, (module, span), vec![(module, span)]);
        if let Some(path) = path {
            self.index.paths.insert((module, span), path);
        }
    }

    /// A declaration of a module or of a type's body, with its members.
    pub fn declares_entry(&mut self, module: usize, owner: Option<DeclId>, decl: &ast::Decl) {
        let Some(name) = decl_name(decl).filter(|_| self.index.on) else { return };
        let mut path = self.modules[module].name.clone();
        if let Some(owner) = owner.and_then(|id| decl_name(&self.decls[id].decl)) {
            path = format!("{path}.{}", owner.name);
        }
        self.declares(module, name.span, Some(path.clone()));
        self.declares_here(&name.name);
        if let Some(why) = self.why_fixed(module, owner, decl, &name.name) {
            self.index.fixed.insert((module, name.span), why);
        }
        for param in decl_fn_params(decl).iter().chain(decl_params(decl).into_iter().flatten()) {
            self.declares(module, param.name.span, None);
            self.declares_here(&param.name.name);
        }
        for member in member_names(decl).into_iter().flatten() {
            self.declares(module, member.span, Some(format!("{path}.{}", name.name)));
            self.declares_here(&member.name);
        }
    }

    /// Why a declaration cannot have another name: something else looks for it.
    fn why_fixed(&self, module: usize, owner: Option<DeclId>, decl: &ast::Decl, name: &str) -> Option<String> {
        let (q, top) = (&decl.qualifiers, owner.is_none());
        let of_c = matches!(decl.kind, DeclKind::Function { .. } | DeclKind::Var { .. });
        let symbol = if q.export.is_some() { "export" } else { "extern" };
        if top && (name == "main" || HOOKS.contains(&name)) && module == self.root {
            Some(format!("the compiler looks for {name} by its name"))
        } else if top && matches!(name, "gic_distributor" | "gic_redistributor") {
            Some(format!("the startup code looks for {name} by its name"))
        } else if !top && name == "from" {
            Some("from is the name of every conversion".into())
        } else if of_c && (matches!(q.external, Some(None)) || matches!(q.export, Some(None))) {
            Some(format!("C knows it by this name: write `{symbol}(\"{name}\")` first, which keeps it for C"))
        } else {
            None
        }
    }

    pub fn note(&mut self, span: Span, note: impl FnOnce(&mut Self) -> String) {
        if self.index.on {
            let note = note(self);
            self.index.notes.insert((self.ctx.module, span), note);
        }
    }

    /// The errors that a `catch` binding can be.
    pub fn note_errors(&mut self, span: Span, errs: &super::failures::Errs) {
        self.note(span, |c| {
            let mut names: Vec<String> = errs.items.iter().map(|e| c.error_name(*e)).collect();
            if errs.unknown {
                names.push("errors that are not known here".into());
            }
            format!("One of: {}", names.join(", "))
        });
    }

    /// Sizes, offsets and values, once everything is checked.
    fn note_values(&mut self) {
        let bytes = |n: u64| format!("{n} byte{}", if n == 1 { "" } else { "s" });
        // Bits as datasheets number them: 0 is the least significant.
        let bits = |low: u64, width: u64| match width {
            1 => format!("bit {low}"),
            _ => format!("bits {low} to {}", low + width.max(1) - 1),
        };
        for id in 0..self.types.len() {
            // The size of a generic type depends on its arguments.
            let Some(decl) = self.types[id].decl.filter(|_| self.types[id].args.is_empty()) else { continue };
            if decl_params(&self.decls[decl].decl).is_some() {
                continue;
            }
            let Some(Some(layout)) = self.layouts.get(&id).cloned() else { continue };
            let (Some(whole), Some(place)) = (layout.layout, self.place_of(decl)) else { continue };
            self.index.notes.insert(place, format!("{}, aligned to {}", bytes(whole.size), whole.align));
            if !matches!(self.decls[decl].decl.kind, DeclKind::Struct { .. }) {
                continue;
            }
            for (name, (offset, width)) in member_names(&self.decls[decl].decl).into_iter().zip(&layout.fields) {
                let Some(name) = name else { continue };
                // The first field has the most significant bits: of the word, in a
                // backed structure, or of its byte.
                let note = if self.types[id].backing.is_some() {
                    format!("B{}", &bits((whole.size * 8).saturating_sub(offset + width), *width)[1..])
                } else if offset % 8 == 0 && width % 8 == 0 {
                    format!("At byte {:#x}: {}", offset / 8, bytes(width / 8))
                } else {
                    format!("At byte {:#x}, {}", offset / 8, bits(8u64.saturating_sub(offset % 8 + width), *width))
                };
                self.index.notes.insert((place.0, name.span), note);
            }
        }
        for id in 0..self.decls.len() {
            let DeclKind::Var { init: Some(init), .. } = &self.decls[id].decl.kind else { continue };
            // A literal says it already.
            let literal = matches!(init.kind, ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Str(_));
            if literal || !self.decls[id].decl.qualifiers.comptime {
                continue;
            }
            let span = self.decls[id].decl.span;
            let value = self.evaluated.iter().find(|e| e.span == span).map(|e| &e.value);
            if let Some(value @ (Const::Int(_) | Const::Bool(_) | Const::Str(_))) = value
                && let Some(place) = self.place_of(id)
            {
                self.index.notes.insert(place, format!("= {}", self.show_const(value, "")));
            }
        }
    }

    /// What was recorded, by file: `files` has the path and the text of each
    /// module's, and where the module's spans count from.
    pub fn names(&mut self, files: &[(String, &str, usize)]) -> Names {
        self.note_values();
        let mut index = std::mem::take(&mut self.index);
        // A conversion, for example, can have a declaration.
        let declared =
            |of: &HashMap<Place, Vec<Place>>, at: &Place| of.get(at).is_some_and(|places| !places.is_empty());
        index.provided.retain(|at, _| !declared(&index.uses, at) && !declared(&index.possible, at));
        let mut names = Names::default();
        let numbers: Vec<usize> = files.iter().map(|(path, text, _)| names.file(path, text)).collect();
        let local = |(module, span): Place| {
            let base = files[module].2;
            let at = |offset: usize| offset.saturating_sub(base);
            Target { file: numbers[module], span: Span::new(at(span.start), at(span.end)) }
        };
        for (m, start) in index.starts.iter().enumerate() {
            let module = local((m, Span::new(*start, *start)));
            names.files[module.file].modules.push((module.span.start, self.modules[m].name.clone()));
        }
        let completing = std::mem::take(&mut self.completing);
        names.proposals =
            completing.found.into_values().map(|(p, at)| Proposal { target: at.map(local), ..p }).collect();
        names.declared = completing.declared;
        names.alone = completing.alone;
        names.in_function = completing.in_function;
        let signatures = completing.signatures.into_iter();
        names.signatures = signatures.map(|(s, at)| Signature { target: at.map(local), ..s }).collect();
        for (at, provided) in index.provided {
            let about = self.explains(at.0, &provided);
            let at = local(at);
            names.files[at.file].uses.insert((at.span.start, at.span.end), Vec::new());
            names.files[at.file].provided.insert(at.span.start, about);
        }
        // Those that a call chose come first.
        let possible = index.possible.into_iter().filter(|(at, _)| !index.uses.contains_key(at));
        for (at, places) in possible.collect::<Vec<_>>().into_iter().chain(index.uses) {
            let at = local(at);
            let targets = places.into_iter().map(local).collect();
            names.files[at.file].uses.insert((at.span.start, at.span.end), targets);
        }
        for (at, path) in index.paths {
            let at = local(at);
            names.files[at.file].paths.insert(at.span.start, path);
        }
        for (at, why) in index.fixed {
            let at = local(at);
            names.files[at.file].fixed.insert(at.span.start, why);
        }
        for (at, note) in index.notes {
            let at = local(at);
            names.files[at.file].notes.insert(at.span.start, note);
        }
        names
    }
}

/// The names of a type's members, in order: none for a reserved field.
fn member_names(decl: &ast::Decl) -> Vec<Option<&ast::Ident>> {
    match &decl.kind {
        DeclKind::Struct { members: Some(members), .. } | DeclKind::Union { members, .. } => members
            .iter()
            .filter_map(|m| match m {
                ast::Member::Field { name, .. } => Some(name.as_ref()),
                _ => None,
            })
            .collect(),
        DeclKind::Enum { members, .. } => members.iter().map(|m| Some(&m.name)).collect(),
        DeclKind::Errors { members, .. } => members.iter().map(Some).collect(),
        _ => Vec::new(),
    }
}
