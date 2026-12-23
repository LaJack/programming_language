//! Errors and `fails` (milestone 5): which calls can fail, and that every
//! failure is handled, by `try` or `catch` (see "Errors").
//!
//! A call that can fail registers a pending failure. `try` and `catch`
//! take the failure of the expression they apply to; a failure still
//! pending when its statement ends is not handled.

use super::expr::Val;
use super::ty::{Const, Ty, TypeId};
use super::{Checker, DeclId, Item, TypeKind};
use crate::ast::{DeclKind, Expr, ExprKind};
use crate::source::Span;

/// Errors a call can fail with, as (error set, member). `unknown` when
/// some are not known, such as an inferred set.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Errs {
    pub items: Vec<(TypeId, usize)>,
    pub unknown: bool,
}

impl Errs {
    pub fn unknown() -> Errs {
        Errs { items: Vec::new(), unknown: true }
    }

    fn add(&mut self, item: (TypeId, usize)) {
        if !self.items.contains(&item) {
            self.items.push(item);
        }
    }
}

/// What a function says about failing.
#[derive(Clone, Debug, Default)]
pub enum Fails {
    #[default]
    Cannot,
    /// `fails` without a list: the set is inferred from the body.
    Inferred,
    Declared(Errs),
}

/// A call that can fail, not handled yet.
pub struct Failure {
    pub span: Span,
    pub errs: Errs,
    /// The function called; None for a conversion.
    pub what: Option<String>,
}

/// The expression without parentheses.
fn strip(e: &Expr) -> &Expr {
    match &e.kind {
        ExprKind::Paren(inner) => strip(inner),
        _ => e,
    }
}

impl Errs {
    /// Whether what handles `other` handles all of these.
    pub fn within(&self, other: &Errs) -> bool {
        other.unknown || !self.unknown && self.items.iter().all(|item| other.items.contains(item))
    }
}

impl Checker<'_> {
    /// A function's type (see "Function values"): what it can fail with is a
    /// part of it.
    pub fn function_type(&mut self, decl: DeclId, params: Vec<Ty>, returns: Ty) -> Ty {
        let mut fails = self.call_errors(decl);
        if let Some(errs) = &mut fails {
            errs.items.sort_unstable();
        }
        Ty::Function(std::rc::Rc::new(super::ty::Signature { params, returns, fails }))
    }

    /// The errors a function type names: a set, or one member.
    pub fn named_errors(&mut self, path: &[crate::ast::Ident]) -> Errs {
        let mut e = Expr { kind: ExprKind::Name(path[0].name.clone()), span: path[0].span };
        for segment in &path[1..] {
            let span = e.span.to(segment.span);
            e = Expr { kind: ExprKind::Member(Box::new(e), segment.clone()), span };
        }
        let mut errs = Errs::default();
        match self.check_expr(&e, None) {
            Val::Type(Ty::Named(set)) if self.types[set].kind == TypeKind::Errors => {
                errs.items = (0..self.members(set).len()).map(|i| (set, i)).collect();
            }
            Val::Value(v) => match v.ty {
                Ty::Named(set) if self.types[set].kind == TypeKind::Errors => {
                    let member = path.last().map(|p| p.name.as_str());
                    let i = self.members(set).iter().position(|m| m.name.as_deref() == member);
                    errs.items.extend(i.map(|i| (set, i)));
                }
                _ => errs.unknown = true,
            },
            Val::Unknown => errs.unknown = true,
            _ => {
                let name = super::flow::render(&e);
                self.error(e.span, format!("{name} is not a set of errors"));
                errs.unknown = true;
            }
        }
        errs
    }

    /// What a function declares about failing, with its list resolved.
    pub fn fn_fails(&mut self, decl: DeclId) -> Fails {
        let entry = self.decls[decl].decl.clone();
        let DeclKind::Function { fails, .. } = &entry.kind else { return Fails::Cannot };
        let Some(list) = fails else { return Fails::Cannot };
        if list.is_empty() {
            return Fails::Inferred;
        }
        let ctx = self.decl_ctx(decl);
        let mut errs = Errs::default();
        for path in list {
            let mut e = Expr { kind: ExprKind::Name(path[0].name.clone()), span: path[0].span };
            for segment in &path[1..] {
                let span = e.span.to(segment.span);
                e = Expr { kind: ExprKind::Member(Box::new(e), segment.clone()), span };
            }
            let saved = self.diags.len();
            let val = self.in_ctx(ctx.clone(), |c| c.check_expr(&e, None));
            self.diags.truncate(saved);
            match val {
                Val::Type(Ty::Named(set)) if self.types[set].kind == TypeKind::Errors => {
                    for i in 0..self.members(set).len() {
                        errs.add((set, i));
                    }
                }
                Val::Value(v) => match v.ty {
                    Ty::Named(set) if self.types[set].kind == TypeKind::Errors => {
                        let member = path.last().unwrap().name.as_str();
                        match self.members(set).iter().position(|m| m.name.as_deref() == Some(member)) {
                            Some(i) => errs.add((set, i)),
                            None => errs.unknown = true,
                        }
                    }
                    _ => errs.unknown = true,
                },
                _ => errs.unknown = true,
            }
        }
        Fails::Declared(errs)
    }

    /// The errors a call to a function can produce, if it can fail.
    pub fn call_errors(&mut self, decl: DeclId) -> Option<Errs> {
        match self.fn_fails(decl) {
            Fails::Cannot => None,
            Fails::Inferred => Some(Errs::unknown()),
            Fails::Declared(errs) => Some(errs),
        }
    }

    pub fn register_failure(&mut self, span: Span, errs: Errs, what: Option<String>) {
        if self.flow.reach.is_none() && self.speculative > 0 {
            return;
        }
        self.failures.push(Failure { span, errs, what });
    }

    /// Takes the failure of an expression, for `try` or `catch`.
    pub fn take_failure(&mut self, e: &Expr) -> Option<Errs> {
        let span = strip(e).span;
        let i = self.failures.iter().rposition(|f| f.span == span)?;
        Some(self.failures.remove(i).errs)
    }

    /// Reports the failures registered since `start` that nothing handled.
    pub fn flush_failures(&mut self, start: usize) {
        if start >= self.failures.len() {
            return;
        }
        let pending: Vec<Failure> = self.failures.drain(start..).collect();
        for failure in pending {
            let message = match failure.what {
                Some(f) => format!("the error of {f} is not handled: use try or catch"),
                None => "the error is not handled: this conversion can fail, use catch".to_string(),
            };
            self.error(failure.span, message);
        }
    }

    pub fn error_name(&mut self, (set, i): (TypeId, usize)) -> String {
        let member = self.members(set).get(i).and_then(|m| m.name.clone()).unwrap_or_default();
        format!("{}.{member}", self.types[set].name)
    }

    /// Passes errors to the caller, with `try` or `fail`: the function
    /// declares them.
    pub fn propagate(&mut self, errs: &Errs, span: Span) {
        if self.in_defer > 0 {
            self.error(span, "a deferred statement cannot fail: it has nowhere to send the error");
            return;
        }
        match self.ctx.fails.clone() {
            Fails::Cannot => {
                let name = self.ctx.function.clone().unwrap_or_else(|| "this code".into());
                self.error(
                    span,
                    if name == "main" {
                        "main cannot fail: handle the error with catch".to_string()
                    } else {
                        format!("{name} does not declare fails")
                    },
                );
            }
            Fails::Inferred => {}
            Fails::Declared(declared) => {
                if declared.unknown {
                    return;
                }
                for item in &errs.items {
                    if !declared.items.contains(item) {
                        let name = self.error_name(*item);
                        self.error(span, format!("{name} is not in the declared set"));
                    }
                }
            }
        }
    }

    /// The errors `fail e` passes on: an error, a caught error, or any
    /// error of a set.
    pub fn fail_errors(&mut self, e: &Expr) -> Errs {
        if let ExprKind::Name(name) = &strip(e).kind
            && let Some(super::Binding::Local { span, .. }) = self.lookup_binding(name)
            && let Some(errs) = self.caught.get(span)
        {
            return errs.clone();
        }
        match self.fold(e, None) {
            Const::Member(set, i, None) if self.types[set].kind == TypeKind::Errors => {
                Errs { items: vec![(set, i)], unknown: false }
            }
            _ => match self.quiet_value_type(e) {
                Ty::Named(set) if self.types[set].kind == TypeKind::Errors => {
                    let count = self.members(set).len();
                    Errs { items: (0..count).map(|i| (set, i)).collect(), unknown: false }
                }
                _ => Errs::unknown(),
            },
        }
    }

    /// The type of an expression, without reporting.
    pub fn quiet_value_type(&mut self, e: &Expr) -> Ty {
        let saved = self.diags.len();
        let saved_flow = self.flow.clone();
        let ty = self.value_of(e, None).ty;
        self.diags.truncate(saved);
        self.flow = saved_flow;
        ty
    }

    /// An error the standard library declares, such as
    /// `ConversionError.out_of_range` in `std.prelude`.
    pub fn std_error(&mut self, module: &str, set: &str, member: &str) -> Option<(TypeId, usize)> {
        let module = self.modules.iter().position(|m| m.name == module)?;
        let Some(Item::Decl(decl)) = self.lookup_item(module, set) else { return None };
        let id = self.instantiate(decl, Vec::new());
        let i = self.members(id).iter().position(|m| m.name.as_deref() == Some(member))?;
        Some((id, i))
    }

    fn prelude_errs(&mut self, set: &str, member: &str) -> Errs {
        match self.std_error("std.prelude", set, member) {
            Some(item) => Errs { items: vec![item], unknown: false },
            None => Errs::unknown(),
        }
    }

    /// The error a function of `std.math` can fail with, if it can.
    pub fn math_errors(&mut self, f: &str) -> Option<Errs> {
        if !f.ends_with("_checked") {
            return None;
        }
        Some(match self.std_error("std.math", "ArithmeticError", "overflow") {
            Some(item) => Errs { items: vec![item], unknown: false },
            None => Errs::unknown(),
        })
    }

    /// The errors `to.from(x)` can fail with, if it can (see
    /// "Conversions").
    pub fn conversion_errors(&mut self, to: &Ty, from: &Ty) -> Option<Errs> {
        let range = |t: &Ty| match t {
            Ty::Int { signed: true, bits } => Some((-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1)),
            Ty::Int { signed: false, bits } => Some((0, (1i128 << bits) - 1)),
            Ty::Char => Some((0, 255)),
            _ => None,
        };
        // An array fails as its elements do.
        if let (Ty::Array(..), Ty::Int { .. } | Ty::Bits(_) | Ty::Array(..)) = (to, from)
            && to != from
        {
            let strict = self.rejects_patterns(to, false);
            let checked = self.rejects_patterns(to, true);
            return (strict.is_some() && checked.is_none()).then(|| self.prelude_errs("EnumError", "no_member"));
        }
        match (to, from) {
            (Ty::Int { .. }, _)
                if let Some(super::declared::Declared::Yes(errs)) = self.declared_conversion(to, "from", from) =>
            {
                errs
            }
            (Ty::Char, Ty::Int { .. } | Ty::Char) => {
                let (Some((a, b)), Some((c, d))) = (range(to), range(from)) else { return None };
                (c < a || d > b).then(|| self.prelude_errs("ConversionError", "out_of_range"))
            }
            (Ty::Int { .. }, Ty::Float { .. } | Ty::FloatLiteral) => {
                Some(self.prelude_errs("ConversionError", "out_of_range"))
            }
            (Ty::Named(id), Ty::Int { .. } | Ty::Bits(_) | Ty::Array(..)) => {
                let id = *id;
                match self.types[id].kind {
                    TypeKind::Enum if self.types[id].backing.is_some() => {
                        self.rejects_patterns(to, false).map(|_| self.prelude_errs("EnumError", "no_member"))
                    }
                    TypeKind::Struct => {
                        // A structure fails only on an enum field that does not
                        // cover every pattern.
                        let strict = self.rejects_patterns(to, false);
                        let checked = self.rejects_patterns(to, true);
                        (strict.is_some() && checked.is_none()).then(|| self.prelude_errs("EnumError", "no_member"))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }
}
