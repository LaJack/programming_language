//! Checking declarations: globals, functions and their signatures, types,
//! program hooks and the entry point.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use super::resolve::int_value;
use super::ty::{Access, Const, Ty};
use super::{Checker, DeclId, HOOKS, Item, TypeKind, decl_name};
use crate::ast::{Annotation, DeclKind, Expr, Member, TypeQualifier, TypeSuffix};

impl Checker<'_> {
    pub fn check_decl(&mut self, id: DeclId) {
        let decl = self.decls[id].decl.clone();
        let module = self.decls[id].module;
        let top_level = self.decls[id].owner.is_none();
        if top_level
            && module != self.root
            && let Some(name) = decl_name(&decl)
            && HOOKS.contains(&name.name.as_str())
        {
            self.error(name.span, "program hooks are declared in the root module");
        }
        match &decl.kind {
            DeclKind::Var { init, ty: ast_ty, .. } => {
                if decl.qualifiers.shared && decl.qualifiers.mutable {
                    self.error(decl.span, "shared already implies mut");
                }
                if decl.qualifiers.comptime && decl.qualifiers.mutable {
                    let message =
                        "a comptime mut variable is declared in a function: outside, no order says when it changes";
                    self.error(decl.span, message);
                }
                let ty = self.global_type(id);
                self.check_sized(&ty, ast_ty.span);
                if decl.qualifiers.external.is_some()
                    && let Some(reason) = self.rejects_from_c(&ty)
                {
                    self.error(decl.span, reason);
                }
                let q = &decl.qualifiers;
                if (q.mutable || q.shared) && matches!(ty, Ty::Function(_)) {
                    self.error(ast_ty.span, "a function value must be known at compile time: it cannot be mut");
                }
                if let Some(init) = init {
                    let ctx = self.decl_ctx(id);
                    let (failures, errors) = (self.failures.len(), self.diags.len());
                    self.in_ctx(ctx, |c| {
                        c.expect(init, &ty);
                    });
                    self.flush_failures(failures);
                    // One mistake is one error.
                    if self.diags.len() > errors {
                        return;
                    }
                    // A global's initializer is evaluated at compile time.
                    if let Some(value) = self.global_value(id) {
                        self.record_value(decl.span, &ty, &value);
                    }
                    self.report_global_errors(id);
                }
            }
            DeclKind::Function { .. } => {
                let instance = self.decls[id].owner.map(|owner| self.current_specialization(owner));
                self.check_layers(id, instance);
                let declared = self.is_declared(id, instance);
                if declared == Some(false) {
                    return;
                }
                self.check_signature(id);
                self.check_operator(id, instance);
                // For each specialization, its condition says.
                self.speculative += declared.is_none() as u32;
                self.check_function_body(id);
                self.speculative -= declared.is_none() as u32;
            }
            DeclKind::Struct { params, .. } | DeclKind::Union { params, .. } => {
                let tid =
                    if params.is_some() { self.current_specialization(id) } else { self.instantiate(id, Vec::new()) };
                self.members(tid);
                if let DeclKind::Union { tag: Some(_), members, .. } = &decl.kind {
                    self.check_backed_union(tid, members, decl.span);
                }
                let padded = decl.qualifiers.annotations.iter().any(|(a, _)| matches!(a, Annotation::Padded));
                for (annotation, span) in &decl.qualifiers.annotations {
                    if padded && matches!(annotation, Annotation::ByteOrder(_)) {
                        self.error(*span, "a padded structure has no byte order");
                    }
                }
                // The layout reports its errors on the declaration.
                self.type_layout(tid);
                self.check_type_assertions(tid);
            }
            DeclKind::Enum { members, .. } => {
                let tid = self.instantiate(id, Vec::new());
                self.check_type_assertions(tid);
                let Some(backing) = self.types[tid].backing.clone() else { return };
                let mut seen: Vec<(i128, String)> = Vec::new();
                let ctx = self.instance_ctx(tid);
                for member in members {
                    let Some(value) = &member.value else {
                        self.error(member.name.span, format!("{} does not state its value", member.name.name));
                        continue;
                    };
                    self.in_ctx(ctx.clone(), |c| {
                        c.expect(value, &backing);
                    });
                    let constant = match &value.kind {
                        crate::ast::ExprKind::Int(text) => int_value(text).map(Const::Int).unwrap_or(Const::Unknown),
                        _ => self.in_ctx(ctx.clone(), |c| c.const_eval(value)),
                    };
                    if let Const::Int(v) = constant {
                        if let Some((_, other)) = seen.iter().find(|(w, _)| *w == v) {
                            self.error(
                                member.name.span,
                                format!("{other} and {} have the same value", member.name.name),
                            );
                        }
                        seen.push((v, member.name.name.clone()));
                    }
                }
            }
            DeclKind::Errors { .. } => {
                let tid = self.instantiate(id, Vec::new());
                self.members(tid);
            }
            DeclKind::TypeAlias { ty, .. } => {
                let ctx = self.decl_ctx(id);
                self.in_ctx(ctx, |c| c.resolve_type(ty));
            }
            // `import drivers.uart.send` next to `import drivers.uart`:
            // the path names a declaration of a module, not a module.
            DeclKind::Import { path, .. } => {
                if self.find_module(path) == super::ModRef::Unknown && path.len() > 1 {
                    let prefix: Vec<&str> = path[..path.len() - 1].iter().map(|p| p.name.as_str()).collect();
                    let imported = self.decls.iter().any(|d| {
                        d.module == module
                            && matches!(&d.decl.kind, DeclKind::Import { path: other, .. }
                                if other.iter().map(|p| p.name.as_str()).eq(prefix.iter().copied()))
                    });
                    if imported {
                        let shown = format!("{}.{}", prefix.last().unwrap(), path.last().unwrap().name);
                        self.error(decl.span, format!("import names a module; use {shown}"));
                    }
                }
            }
        }
    }

    /// The `comptime` blocks around a function: the list of each loop, and
    /// in the body of a type, each condition.
    fn check_layers(&mut self, id: DeclId, instance: Option<super::ty::TypeId>) {
        let layers = self.decls[id].layers.clone();
        if layers.is_empty() {
            return;
        }
        let ctx = match instance {
            Some(instance) => self.instance_ctx(instance),
            None => self.owner_ctx(id),
        };
        let ctx = self.with_layers(ctx, &layers);
        if instance.is_none() {
            return;
        }
        for layer in layers.iter() {
            self.in_ctx(ctx.clone(), |c| match layer {
                super::Layer::For { .. } => {}
                super::Layer::If { condition, .. } => {
                    c.expect(condition, &Ty::Bool);
                }
                super::Layer::Arm { of, .. } => {
                    let scrutinee = c.value_of(&of.scrutinee, None);
                    for pattern in of.arms.iter().flat_map(|arm| &arm.patterns) {
                        c.check_pattern(pattern, &scrutinee.ty);
                    }
                }
            });
        }
    }

    /// The conditions of the assertions in a type's body.
    fn type_assertions(&self, id: usize) -> Vec<Expr> {
        let Some(decl) = self.types[id].decl else { return Vec::new() };
        match &self.decls[decl].decl.kind {
            DeclKind::Struct { members: Some(members), .. } | DeclKind::Union { members, .. } => members
                .iter()
                .filter_map(|m| if let Member::Assert(condition) = m { Some(condition.clone()) } else { None })
                .collect(),
            DeclKind::Enum { asserts, .. } => asserts.clone(),
            _ => Vec::new(),
        }
    }

    /// Checks the assertions of a type's body where it is declared. Their
    /// value is known there only without comptime parameters.
    fn check_type_assertions(&mut self, id: usize) {
        let ctx = self.instance_ctx(id);
        let known = self.types[id].args.is_empty();
        for condition in self.type_assertions(id) {
            self.in_ctx(ctx.clone(), |c| {
                c.expect(&condition, &Ty::Bool);
                c.check_assertion_effects(&condition);
            });
            if known && let Some(message) = self.false_assertion(id, &condition) {
                self.error(condition.span, message);
            }
        }
    }

    /// Why an assertion of a type's body does not hold; None too when the
    /// condition itself has an error, which is reported.
    fn false_assertion(&mut self, id: usize, condition: &Expr) -> Option<String> {
        let inside = |at: crate::source::Span| at.start >= condition.span.start && at.end <= condition.span.end;
        if self.diags.iter().any(|d| inside(d.span)) {
            return None;
        }
        let ctx = self.instance_ctx(id);
        let start = self.diags.len();
        let value = self.in_ctx(ctx, |c| c.comptime_eval(condition, Some(&Ty::Bool), ""));
        let failed = self.diags.drain(start..).next().map(|d| d.message);
        match value {
            _ if failed.is_some() => failed,
            Const::Bool(false) => Some("the assertion is false".into()),
            Const::Unknown => Some("the compiler cannot compute this condition yet".into()),
            _ => None,
        }
    }

    /// What is wrong in each specialization of a type, reported where the
    /// program names it. Checking one can name others.
    pub fn check_specialized_types(&mut self) {
        let mut found: HashMap<usize, Vec<String>> = HashMap::new();
        while let Some((id, span)) = self.uses_of_types.pop() {
            if !self.is_concrete(&Ty::Named(id)) {
                continue;
            }
            if let Entry::Vacant(entry) = found.entry(id) {
                // An assertion that is false says why: what follows from it
                // is not reported.
                let failed = self.type_assertions(id).iter().find_map(|c| self.false_assertion(id, c));
                self.type_layout(id);
                let messages = match failed {
                    Some(message) => vec![message],
                    None => self.layout_errors.get(&id).cloned().unwrap_or_default(),
                };
                entry.insert(messages);
            }
            let name = self.types[id].name.clone();
            for message in &found[&id] {
                self.error(span, format!("{message}, in {name}"));
            }
        }
    }

    /// A union backed by an enum: one member for each of the enum's.
    fn check_backed_union(&mut self, tid: usize, members: &[crate::ast::Member], span: crate::source::Span) {
        let Some(Ty::Named(tag)) = self.types[tid].backing.clone() else { return };
        if self.types[tag].kind != TypeKind::Enum {
            return;
        }
        let tag_name = self.types[tag].name.clone();
        let tag_members: Vec<String> = self.members(tag).into_iter().filter_map(|m| m.name).collect();
        let names: Vec<String> = members
            .iter()
            .filter_map(|m| match m {
                crate::ast::Member::Field { name: Some(n), .. } => Some(n.name.clone()),
                _ => None,
            })
            .collect();
        for member in &tag_members {
            if !names.contains(member) {
                self.error(span, format!("{tag_name}.{member} has no union member"));
            }
        }
        for member in members {
            if let crate::ast::Member::Field { name: Some(n), .. } = member
                && !tag_members.contains(&n.name)
            {
                self.error(n.span, format!("{tag_name} has no member {}", n.name));
            }
        }
    }

    /// The rules on a function's declaration: parameter modes, interrupt
    /// handlers, the C boundary, the entry point and the hooks.
    fn check_signature(&mut self, id: DeclId) {
        let decl = self.decls[id].decl.clone();
        let module = self.decls[id].module;
        let DeclKind::Function { name, params, fails, .. } = &decl.kind else { return };
        let info = self.signature(id, None);
        let q = &decl.qualifiers;
        let annotation = |f: fn(&Annotation) -> bool| q.annotations.iter().any(|(a, _)| f(a));
        let external = q.external.is_some();
        let export = q.export.is_some();

        for (param, pinfo) in params.iter().zip(&info.params) {
            let top_is_reference = matches!(param.ty.suffixes.last(), Some(TypeSuffix::Pointer | TypeSuffix::Slice));
            let has_mode = param
                .ty
                .qualifiers
                .iter()
                .any(|q| matches!(q, TypeQualifier::In | TypeQualifier::Out | TypeQualifier::Inout));
            if top_is_reference && !has_mode && !param.comptime {
                self.error(param.ty.span, "a pointer parameter needs in, out or inout: to read, to assign, or both");
            }
            // `in T*` is also the type of a pointer that only reads.
            let mode = param.ty.qualifiers.iter().any(|q| matches!(q, TypeQualifier::Out | TypeQualifier::Inout));
            if param.comptime && top_is_reference && mode {
                self.error(param.ty.span, "a comptime pointer takes no mode: its type is T*, or in T* to only read");
            }
            if self.optional_out(&pinfo.ty) {
                self.error(param.ty.span, "an optional pointer cannot be out; use inout");
            }
            // What C writes through a pointer, or passes to an exported
            // function, is received from C.
            let received = match &pinfo.ty {
                Ty::Pointer(p) if external && matches!(p.access, Access::Out | Access::Inout) => Some(p.to.clone()),
                t if export && !matches!(t, Ty::Pointer(_) | Ty::Slice(_)) => Some(t.clone()),
                _ => None,
            };
            if let Some(t) = received
                && let Some(reason) = self.rejects_from_c(&t)
            {
                self.error(param.ty.span, reason);
            }
            if (external || export) && matches!(&pinfo.ty, Ty::Function(sig) if sig.fails.is_some()) {
                self.error(param.ty.span, "C cannot receive an error: the function must not fail");
            }
            if export {
                if param.comptime {
                    self.error(param.ty.span, "C cannot pass a comptime argument");
                } else if matches!(pinfo.ty, Ty::Slice(_)) {
                    self.error(param.ty.span, "a slice cannot cross to C; pass a pointer and a length");
                } else if matches!(pinfo.ty, Ty::Pointer(_)) {
                    self.error(param.ty.span, "C may pass 0: use an Optional pointer");
                }
            }
        }
        if external || export {
            let mut types: Vec<_> = params.iter().zip(&info.params).map(|(p, i)| (p.ty.span, i.ty.clone())).collect();
            types.push((name.span, info.returns.clone()));
            for (span, t) in types.into_iter().filter(|(_, t)| super::ty::soft_format(t).is_some()) {
                let (shown, bits) = (self.show(&t), t.bit_width().unwrap_or(0));
                self.error(span, format!("C has no {shown}: pass its bits, as a b{bits}"));
            }
        }
        if export && fails.is_some() {
            self.error(name.span, "C cannot receive an error");
        }
        if external {
            if !annotation(|a| matches!(a, Annotation::Stack(_))) {
                self.error(name.span, "an external function declares its stack, with stack(N)");
            }
            if matches!(info.returns, Ty::Pointer(_)) {
                self.error(name.span, "C may return 0: return an Optional pointer");
            } else if let Some(reason) = self.rejects_from_c(&info.returns) {
                self.error(name.span, reason);
            }
        }
        if annotation(|a| matches!(a, Annotation::Interrupt(_))) {
            if !params.is_empty() {
                self.error(name.span, "an interrupt handler has no parameters");
            }
            if !matches!(info.returns, Ty::Void) {
                self.error(name.span, "an interrupt handler returns void");
            }
            if fails.is_some() {
                self.error(name.span, "an interrupt handler cannot fail");
            }
        }
        let top_level = self.decls[id].owner.is_none();
        if !top_level || module != self.root || self.modules[module].snippet {
            return;
        }
        match name.name.as_str() {
            "main" => {
                if !matches!(info.returns, Ty::Never | Ty::Unknown) {
                    self.error(name.span, "the entry point returns never: `never main()`");
                }
                if !params.is_empty() {
                    self.error(name.span, "the entry point has no parameters");
                }
                if fails.is_some() {
                    self.error(name.span, "the entry point cannot fail");
                }
            }
            "stdout_write" => {
                if fails.is_some() {
                    self.error(name.span, "stdout_write cannot fail");
                }
                let bytes = matches!(&info.params[..], [p] if matches!(&p.ty, Ty::Slice(s) if s.access == Access::In && s.to == Ty::Bits(8)));
                if !bytes || info.returns != Ty::Void {
                    self.error(name.span, "the hook is void stdout_write(in b8[] bytes)");
                }
            }
            "panic_handler" | "early_init" if fails.is_some() => {
                self.error(name.span, format!("{} cannot fail", name.name));
            }
            _ => {}
        }
    }

    /// Why a value received from C is not valid, if it may not be: it must
    /// accept every bit pattern, except that `Optional(T*)` stands for C's
    /// nullable pointer (see "C types").
    pub fn rejects_from_c(&mut self, t: &Ty) -> Option<String> {
        if matches!(t, Ty::Void | Ty::Pointer(_)) {
            return None;
        }
        if let Ty::Named(id) = t
            && self.optional_pointer(*id)
        {
            return None;
        }
        let reason = self.rejects_patterns(t, false)?;
        Some(match t {
            Ty::Named(id) if self.types[*id].kind == TypeKind::Enum && self.types[*id].backing.is_some() => {
                let backing = self.types[*id].backing.clone().unwrap();
                format!("{} does not accept every {}: {reason}", self.types[*id].name, self.show(&backing))
            }
            _ => reason,
        })
    }

    /// A variable's type has a size: an opaque C type is used behind a
    /// pointer only.
    pub fn check_sized(&mut self, t: &Ty, span: crate::source::Span) {
        let mut inner = t;
        while let Ty::Array(of, _) = inner {
            inner = of;
        }
        if let Ty::Named(id) = inner
            && self.types[*id].kind == TypeKind::Opaque
        {
            let name = self.types[*id].name.clone();
            self.error(span, format!("{name} has no size: it is used behind a pointer only"));
        }
    }

    /// Records the value of an initializer known at compile time, for the
    /// example runner to compare with the comment that states it. A value
    /// that does not fit its type is an overflow, which milestone 5 checks.
    pub fn record_value(&mut self, span: crate::source::Span, ty: &Ty, value: &Const) {
        let value = value.clone();
        let fits = match (&value, ty) {
            (Const::Int(v), Ty::Int { signed: true, bits }) => {
                *v >= -(1i128 << (bits - 1)) && *v < (1i128 << (bits - 1))
            }
            (Const::Int(v), Ty::Int { signed: false, bits } | Ty::Bits(bits)) => *v >= 0 && *v < (1i128 << bits),
            (Const::Int(_), t) => t.is_unknown(),
            (Const::Bool(_) | Const::Str(_), _) => true,
            _ => false,
        };
        // The standard library's own are no statement of the program.
        if fits && !self.modules[self.ctx.module].name.starts_with("std.") {
            self.evaluated.push(super::Evaluated { span, value });
        }
    }

    /// Whether a type is `Optional(out T*)`.
    fn optional_out(&self, t: &Ty) -> bool {
        let Ty::Named(id) = t else { return false };
        let info = &self.types[*id];
        let is_optional = info.decl.is_some_and(|d| self.decls[d].module == 0) && info.name.starts_with("Optional(");
        is_optional
            && info.args.iter().any(|(_, a)| matches!(a, Const::Type(Ty::Pointer(p)) if p.access == Access::Out))
    }

    /// The functions of a vector table's value, in order: one per vector,
    /// arrays standing for runs of vectors; None for an empty entry.
    pub fn table_entries(value: &Const) -> Vec<Option<DeclId>> {
        let mut out = Vec::new();
        fn walk(c: &Const, out: &mut Vec<Option<DeclId>>) {
            match c {
                Const::Struct(_, fields) => fields.iter().for_each(|f| walk(f, out)),
                Const::List(items) => items.iter().for_each(|i| walk(i, out)),
                Const::Function(decl, _) => out.push(Some(*decl)),
                _ => out.push(None),
            }
        }
        walk(value, &mut out);
        out
    }

    /// The `vectors` hook: every entry is an interrupt handler, and every
    /// interrupt handler is in the table (see "Vector table").
    pub fn check_vectors(&mut self) {
        let Some(Item::Decl(hook)) = self.items[self.root].get("vectors").copied() else { return };
        let Some(value) = self.global_value(hook) else { return };
        let entries: Vec<DeclId> = Self::table_entries(&value).into_iter().flatten().collect();
        let span = self.decls[hook].decl.span;
        let is_handler = |c: &Self, id: DeclId| {
            c.decls[id].decl.qualifiers.annotations.iter().any(|(a, _)| matches!(a, Annotation::Interrupt(_)))
        };
        let mut reported = Vec::new();
        for &id in &entries {
            if !is_handler(self, id) && !reported.contains(&id) {
                reported.push(id);
                let name = decl_name(&self.decls[id].decl).map(|n| n.name.clone()).unwrap_or_default();
                self.error(span, format!("{name} is not an interrupt handler"));
            }
        }
        let first_user = self.modules.iter().position(|m| !m.name.starts_with("std.")).unwrap_or(0);
        for id in 0..self.decls.len() {
            if self.decls[id].module >= first_user && is_handler(self, id) && !entries.contains(&id) {
                let name = decl_name(&self.decls[id].decl).unwrap().clone();
                self.error(name.span, format!("{} is in no vector", name.name));
            }
        }
    }

    /// Using `std.io.stdout` needs the `stdout_write` hook. A snippet's root
    /// module comes with one (see "How to read this reference").
    pub fn check_stdout_hook(&mut self) {
        let Some((module, span)) = self.stdout_use else { return };
        if self.modules[module].snippet || self.items[self.root].contains_key("stdout_write") {
            return;
        }
        self.error(span, "the root module declares no stdout_write, which receives the output: `void stdout_write(in b8[] bytes) { ... }`");
    }
}
