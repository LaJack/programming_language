//! What a function takes, for an editor: the text checked has `CALLED` for the
//! arguments of a call.

use super::complete::CALLED;
use super::expr::{Builtin, Val};
use super::failures::{Errs, Fails};
use super::ty::{Const, Ty, TypeId};
use super::{Checker, DeclId, TypeKind, decl_name, decl_params, is_type_param};
use crate::ast::{DeclKind, Expr, ExprKind};
use crate::names::Signature;

/// A function's text, with the place of each parameter in it.
fn signature(before: &str, parameters: &[String], after: &str) -> Signature {
    let mut label = format!("{before}(");
    let mut places = Vec::new();
    for (i, parameter) in parameters.iter().enumerate() {
        label += if i > 0 { ", " } else { "" };
        places.push((label.len(), label.len() + parameter.len()));
        label += parameter;
    }
    label = format!("{label}){after}");
    Signature { label, parameters: places, target: None }
}

impl Checker<'_> {
    pub fn is_called_here(&self, args: &[Expr]) -> bool {
        self.completing.on && matches!(args, [Expr { kind: ExprKind::Name(name), .. }] if name == CALLED)
    }

    /// Keeps what a call of `callee` can take.
    pub fn shows_called(&mut self, callee: &Expr) {
        let (val, ..) = self.tries(callee.span, |c| {
            c.calling = matches!(callee.kind, ExprKind::Member(..));
            let val = c.check_expr(callee, None);
            c.calling = false;
            val
        });
        let name = match &callee.kind {
            ExprKind::Name(name) => name.clone(),
            ExprKind::Member(_, member) => member.name.clone(),
            _ => super::flow::render(callee),
        };
        if self.std_path(callee).is_some_and(|p| p == ["std", "io", "stdout", "print"]) {
            return self.shows(signature("void print", &["str text".into()], ""), None);
        }
        self.shows_val(&val, &name);
    }

    /// The signatures of what a name is, as text.
    pub fn signatures_of(&mut self, val: &Val, name: &str) -> Vec<String> {
        let saved = std::mem::take(&mut self.completing.signatures);
        self.shows_val(val, name);
        let found = std::mem::replace(&mut self.completing.signatures, saved);
        found.into_iter().map(|(s, _)| s.label).collect()
    }

    fn shows_val(&mut self, val: &Val, name: &str) {
        match val.clone() {
            Val::Func { decl, instance, receiver } => self.shows_function(decl, instance, receiver),
            Val::Overloaded { set, instance, receiver } => {
                set.iter().for_each(|decl| self.shows_function(*decl, instance, receiver));
            }
            Val::Generic(decl) => self.shows_type(decl),
            Val::BuiltinGeneric(name) => {
                if let Some(decl) = self.builtin_declaration(name) {
                    self.shows_type(decl);
                }
            }
            Val::Value(super::expr::Value { ty: Ty::Function(of), .. }) | Val::Const(Ty::Function(of), _) => {
                let parameters: Vec<String> = of.params.iter().map(|p| self.show(p)).collect();
                let fails = of.fails.as_ref().map_or(String::new(), |errs| self.shows_errors(errs));
                self.shows(signature(&format!("{} {name}", self.show(&of.returns)), &parameters, &fails), None);
            }
            Val::Const(_, Const::Symbol(s)) if &*s == "@target.has_float" => {
                let bits = ["usize exponent".into(), "usize mantissa".into()];
                self.shows(signature("bool has_float", &bits, ""), None);
            }
            Val::Const(_, Const::Symbol(s)) if &*s == "@build.has_option" => {
                self.shows(signature("bool has_option", &["str name".into()], ""), None);
            }
            Val::Builtin(builtin) => self.shows_builtin(builtin, name),
            _ => {}
        }
    }

    fn shows(&mut self, signature: Signature, decl: Option<DeclId>) {
        // A function is checked once for each specialization.
        if !self.completing.signatures.iter().any(|(s, _)| s.label == signature.label) {
            let place = decl.and_then(|id| self.place_of(id));
            self.completing.signatures.push((signature, place));
        }
    }

    fn shows_errors(&mut self, errs: &Errs) -> String {
        let names: Vec<String> = errs.items.iter().map(|e| self.error_name(*e)).collect();
        if names.is_empty() { " fails".into() } else { format!(" fails {}", names.join(", ")) }
    }

    /// Without what it is called on.
    fn shows_function(&mut self, id: DeclId, instance: Option<TypeId>, receiver: bool) {
        let info = self.aside(|c| c.signature(id, instance));
        let parameters = info.params.iter().skip(receiver as usize).map(|p| {
            let ty = if p.type_param { "type".into() } else { self.show(&p.ty) };
            format!("{}{ty} {}", if p.comptime { "comptime " } else { "" }, p.name)
        });
        let parameters: Vec<String> = parameters.collect();
        let fails = match self.aside(|c| c.fn_fails(id)) {
            Fails::Cannot => String::new(),
            Fails::Inferred => " fails".into(),
            Fails::Declared(errs) => self.shows_errors(&errs),
        };
        let name = decl_name(&self.decls[id].decl).map(|n| n.name.clone()).unwrap_or_default();
        self.shows(signature(&format!("{} {name}", self.show(&info.returns)), &parameters, &fails), Some(id));
    }

    /// The comptime parameters of a generic type.
    fn shows_type(&mut self, id: DeclId) {
        let entry = self.decls[id].decl.clone();
        let ctx = self.decl_ctx(id);
        let mut parameters = Vec::new();
        for param in decl_params(&entry).into_iter().flatten() {
            let ty = if is_type_param(param) {
                "type".into()
            } else {
                let ty = self.aside(|c| c.in_ctx(ctx.clone(), |c| c.resolve_type(&param.ty)));
                self.show(&ty)
            };
            parameters.push(format!("comptime {ty} {}", param.name.name));
        }
        let what = if matches!(entry.kind, DeclKind::Union { .. }) { "union" } else { "struct" };
        let name = decl_name(&entry).map(|n| n.name.clone()).unwrap_or_default();
        self.shows(signature(&format!("{what} {name}"), &parameters, ""), Some(id));
    }

    fn shows_builtin(&mut self, builtin: Builtin, name: &str) {
        let (returns, parameters): (Ty, Vec<(Ty, &str)>) = match builtin {
            Builtin::From(t) | Builtin::Literal(t) => return self.shows_conversions(&t, "from"),
            Builtin::Truncate(t) => return self.shows_conversions(&t, "truncate"),
            Builtin::Assert => (Ty::Void, vec![(Ty::Bool, "condition")]),
            Builtin::Panic => (Ty::Never, vec![(Ty::Str, "message")]),
            Builtin::Format(capacity) => (Ty::StringN(capacity), vec![(Ty::Str, "text")]),
            Builtin::Text => (Ty::Str, Vec::new()),
            Builtin::Equals(of) => (Ty::Bool, vec![(Ty::slice(of, super::ty::Access::In), "other")]),
            Builtin::SliceInit(of) => {
                let first = match &of {
                    Ty::Slice(p) => Ty::Pointer(p.clone()),
                    _ => Ty::Unknown,
                };
                (of, vec![(first, "pointer"), (Ty::usize(), "length")])
            }
            Builtin::UnionMember { union, payload } => {
                let shown = [self.show(&payload)];
                let returns = self.show(&Ty::Named(union));
                return self.shows(signature(&format!("{returns} {name}"), &shown, ""), None);
            }
            Builtin::Arch(_) => (Ty::Void, Vec::new()),
            Builtin::Aarch64(f) => {
                let n = Ty::usize;
                match f {
                    "read_register" => (Ty::Bits(64), vec![(Ty::Str, "name")]),
                    "write_register" => (Ty::Void, vec![(Ty::Str, "name"), (Ty::Bits(64), "value")]),
                    "clean_data" | "invalidate_data" => (Ty::Void, vec![(n(), "address")]),
                    "semihosting_call" => (n(), vec![(n(), "operation"), (n(), "parameter")]),
                    "hypervisor_call" | "secure_monitor_call" => {
                        (n(), vec![(n(), "function"), (n(), "a"), (n(), "b"), (n(), "c")])
                    }
                    _ => (Ty::Void, Vec::new()),
                }
            }
            // Declared in Jack: they are functions.
            Builtin::Atomic(_) | Builtin::Math(_) => return,
        };
        let parameters: Vec<String> = parameters.iter().map(|(t, name)| format!("{} {name}", self.show(t))).collect();
        self.shows(signature(&format!("{} {name}", self.show(&returns)), &parameters, ""), None);
    }

    /// `T.from` or `T.truncate`: one for each type it takes.
    fn shows_conversions(&mut self, to: &Ty, name: &'static str) {
        let returns = format!("{} {name}", self.show(to));
        // What the type declares, and what another declares on it.
        if let Ty::Named(id) = to {
            for decl in self.namespace_entries(*id, name) {
                self.shows_function(decl, Some(*id), false);
            }
        }
        for decl in self.foreign.get(name).cloned().unwrap_or_default() {
            if self.decls[decl].decl.qualifiers.public || self.decls[decl].module == self.ctx.module {
                let owner = self.decls[decl].owner.map(|o| self.current_specialization(o));
                if self.aside(|c| c.other_type_of(decl, owner)).as_ref() == Some(to) {
                    self.shows_function(decl, owner, false);
                }
            }
        }
        for (from, errs, decl) in self.aside(|c| c.conversions(to, name)).iter().flat_map(|list| list.iter()) {
            let fails = errs.as_ref().map_or(String::new(), |errs| self.shows_errors(errs));
            let parameter = format!("{} x", self.show(from));
            self.shows(signature(&returns, &[parameter], &fails), Some(*decl));
        }
        // Those that the declarations leave out.
        let bytes = Ty::Array(std::rc::Rc::new(Ty::Bits(8)), self.aside(|c| c.layout(to)).map_or(0, |l| l.size));
        let given = match to {
            Ty::Named(id) => match (self.types[*id].backing.clone(), self.types[*id].kind) {
                (Some(backing), _) => vec![(backing, "bits")],
                (None, TypeKind::Struct) if name == "from" => vec![(bytes, "bytes")],
                (None, TypeKind::Union) if self.optional_pointer(*id) => vec![(Ty::usize(), "address")],
                _ => Vec::new(),
            },
            Ty::Pointer(_) if name == "from" => vec![(Ty::usize(), "address")],
            Ty::Array(..) if name == "from" => return self.shows(signature(&returns, &["value".into()], ""), None),
            Ty::Slice(_) if name == "from" => return self.shows(signature(&returns, &["array".into()], ""), None),
            _ => Vec::new(),
        };
        for (from, what) in given {
            let errs = self.aside(|c| c.conversion_errors(to, &from));
            let fails = errs.map_or(String::new(), |errs| self.shows_errors(&errs));
            self.shows(signature(&returns, &[format!("{} {what}", self.show(&from))], &fails), None);
        }
    }
}
