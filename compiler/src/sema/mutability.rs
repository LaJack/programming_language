//! What an assignment may write (milestone 5), see "Mutability" and
//! "Pointer parameters": `mut` declarations, parameters and loop
//! variables, `in` pointers and slices, and the fields of slices.

use super::expr::Val;
use super::flow::render;
use super::ty::{Const, Ty};
use super::{Binding, Checker, Item, LocalKind};
use crate::ast::{DeclKind, Expr, ExprKind, Ident, UnaryOp};
use crate::source::Span;

/// A variable, or a field of one, whose assignment the flow analysis
/// records.
pub type Assigned = (Span, Option<String>);

impl Checker<'_> {
    /// Checks an assignment's target, before its value. Returns the
    /// target's type, and what the flow analysis records once the value is
    /// checked.
    pub fn check_target(&mut self, target: &Expr, compound: bool) -> (Ty, Option<Assigned>) {
        self.no_read += 1;
        let ty = self.value_of(target, None).ty;
        self.no_read -= 1;
        // A generic body does not know which field it assigns.
        if let ExprKind::NamedMember(base, _) = &target.kind
            && let ExprKind::Name(name) = &base.kind
            && let Some(span) = self.tracked_local(name)
        {
            if compound {
                self.value_of(target, None);
            }
            self.flow_assign_some(span);
            return (ty, None);
        }
        if let Some(assigned) = self.tracked_target(target) {
            if compound {
                let (span, field) = assigned.clone();
                self.flow_read(span, field.as_deref(), target.span, |name, when| {
                    format!("{name} is not assigned{when}")
                });
            }
            return (ty, Some(assigned));
        }
        if let Err(message) = self.writability(target) {
            self.error(target.span, message);
        }
        // Reads in the target, such as an index, are still reads.
        if compound {
            self.value_of(target, None);
        }
        (ty, None)
    }

    /// A target that the flow analysis tracks: a local declared `undefined`
    /// or one of its fields, or what an `out` parameter points to.
    fn tracked_target(&self, target: &Expr) -> Option<Assigned> {
        match &target.kind {
            ExprKind::Paren(inner) => self.tracked_target(inner),
            ExprKind::Name(name) => {
                let span = self.tracked_local(name)?;
                (!self.tracked[&span].out).then_some((span, None))
            }
            ExprKind::Member(base, member) => {
                let ExprKind::Name(name) = &base.kind else { return None };
                let span = self.tracked_local(name)?;
                Some((span, Some(member.name.clone())))
            }
            ExprKind::Unary(UnaryOp::Deref, inner) => {
                let ExprKind::Name(name) = &inner.kind else { return None };
                let span = self.tracked_local(name)?;
                self.tracked[&span].out.then_some((span, None))
            }
            _ => None,
        }
    }

    /// A place with each `x.@(name)` in it as `x.name`: the rules on what is
    /// written look at the members.
    pub fn with_plain_members(&mut self, e: &Expr) -> Expr {
        let mut plain = |inner: &Expr| Box::new(self.with_plain_members(inner));
        let kind = match &e.kind {
            ExprKind::Paren(inner) => ExprKind::Paren(plain(inner)),
            ExprKind::Unary(op @ (UnaryOp::Deref | UnaryOp::AddressOf), inner) => ExprKind::Unary(*op, plain(inner)),
            ExprKind::Index(base, index) => ExprKind::Index(plain(base), index.clone()),
            ExprKind::Member(base, member) => ExprKind::Member(plain(base), member.clone()),
            ExprKind::NamedMember(base, name) => {
                let base = plain(base);
                match self.quietly(|c| c.comptime_eval(name, Some(&Ty::Str), "")) {
                    Const::Str(text) => {
                        let name = Ident { name: String::from_utf8_lossy(&text).into_owned(), span: name.span };
                        ExprKind::Member(base, name)
                    }
                    _ => ExprKind::NamedMember(base, name.clone()),
                }
            }
            _ => return e.clone(),
        };
        Expr { kind, span: e.span }
    }

    /// The value that a place is a part of, when no variable holds it: what a
    /// call returns, or a literal.
    pub fn unnamed_value<'e>(&mut self, e: &'e Expr) -> Option<&'e Expr> {
        match &e.kind {
            ExprKind::Paren(inner) => self.unnamed_value(inner),
            ExprKind::Name(_) | ExprKind::Unary(UnaryOp::Deref, _) | ExprKind::Elided => None,
            ExprKind::Member(base, _) | ExprKind::NamedMember(base, _) | ExprKind::Index(base, _) => {
                if !matches!(self.quietly(|c| c.val_of(base)), Val::Value(_)) {
                    return None;
                }
                match self.quiet_value_type(base) {
                    Ty::Pointer(_) | Ty::Slice(_) | Ty::Str | Ty::Unknown => None,
                    _ => self.unnamed_value(base),
                }
            }
            _ => match self.quietly(|c| c.val_of(e)) {
                Val::Value(v) if !v.ty.is_unknown() => Some(e),
                _ => None,
            },
        }
    }

    /// Why an expression cannot be written, if it cannot.
    fn writability(&mut self, target: &Expr) -> Result<(), String> {
        if let Some(value) = self.unnamed_value(target) {
            return Err(match &value.kind {
                ExprKind::Call(callee, _) => {
                    format!("the result of {} is a value: it cannot be assigned", render(callee))
                }
                _ => "a value without a name cannot be assigned".into(),
            });
        }
        match &target.kind {
            ExprKind::Paren(inner) => self.writability(inner),
            ExprKind::Name(name) => match self.lookup_binding(name).cloned() {
                Some(Binding::Local { mutable: true, .. }) => Ok(()),
                Some(Binding::Local { kind, .. }) => Err(match kind {
                    LocalKind::Param => "a parameter is immutable; copy it into a mut local".to_string(),
                    LocalKind::LoopVar => format!("{name} is a loop variable: it is immutable"),
                    LocalKind::Binding => format!("{name} is a match binding: it is immutable"),
                    LocalKind::Local => format!("{name} is not mut: only a variable declared `mut` changes"),
                }),
                Some(_) => Err(format!("{name} is a comptime parameter")),
                None => match self.lookup_item(self.ctx.module, name) {
                    Some(Item::Decl(id)) => match &self.decls[id].decl.kind {
                        DeclKind::Var { .. } => {
                            let q = &self.decls[id].decl.qualifiers;
                            if q.mutable || q.shared {
                                Ok(())
                            } else {
                                Err(format!("{name} is not mut: only a variable declared `mut` changes"))
                            }
                        }
                        _ => Err(format!("{name} cannot be assigned")),
                    },
                    _ => Ok(()),
                },
            },
            ExprKind::Member(base, member) => match self.quiet_value_type(base) {
                Ty::Pointer(p) => self.through(p.access.writes(), base),
                Ty::Slice(_) | Ty::Str | Ty::StringN(_) if matches!(member.name.as_str(), "length" | "pointer") => {
                    Err(format!("{} cannot be written", member.name))
                }
                Ty::Array(..) if member.name == "length" => Err("length cannot be written".into()),
                _ => self.writability(base),
            },
            // The name is not known: a generic body.
            ExprKind::NamedMember(base, _) => match self.quiet_value_type(base) {
                Ty::Pointer(p) => self.through(p.access.writes(), base),
                Ty::Slice(_) | Ty::Str | Ty::Param(_) | Ty::Unknown => Ok(()),
                _ => self.writability(base),
            },
            ExprKind::Index(base, _) => match self.quiet_value_type(base) {
                Ty::Slice(p) | Ty::Pointer(p) => self.through(p.access.writes(), base),
                Ty::Str => Err("a str is read-only".into()),
                _ => self.writability(base),
            },
            ExprKind::Unary(UnaryOp::Deref, base) => match self.quiet_value_type(base) {
                Ty::Pointer(p) => self.through(p.access.writes(), base),
                _ => Ok(()),
            },
            _ => Ok(()),
        }
    }

    /// A write through a pointer or a slice: its access decides.
    fn through(&self, writes: bool, pointer: &Expr) -> Result<(), String> {
        if writes {
            return Ok(());
        }
        if let ExprKind::Name(name) = &pointer.kind
            && let Some(Binding::Local { kind: LocalKind::Param, .. }) = self.lookup_binding(name)
        {
            return Err(format!("{name} is an in parameter"));
        }
        Err(format!("{} only reads", render(pointer)))
    }
}
