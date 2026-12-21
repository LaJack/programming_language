//! Assigning a `comptime mut` variable (see "Comptime variables").
//!
//! The compiler does the assignment, as it goes through the code: what
//! follows it in the text uses the new value. It must then run exactly once
//! each time the variable's declaration does. In a runtime branch or loop,
//! or after a jump that can skip it, only running the program would tell:
//! this is an error.

use super::eval::Mode;
use super::ty::Ty;
use super::{Binding, Checker, Const};
use crate::ast::{Expr, ExprKind, Stmt};

/// Why the code being checked may not run once, whatever the program does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    /// In a branch, a loop or a deferred statement.
    Runtime,
    /// In a comptime branch or loop whose condition or elements are not
    /// known here, as in a generic function.
    Undecided,
    /// After a `break` or a `continue` of a loop, for the rest of it.
    Break,
    Continue,
}

/// It concerns the variables declared outside this number of scopes.
#[derive(Clone, Copy, Debug)]
pub struct Point {
    pub scope: usize,
    pub order: Order,
}

impl Checker<'_> {
    /// Starts code that may not run once; `leave` ends it.
    pub fn enter(&mut self, order: Order) -> usize {
        if order == Order::Undecided {
            // It may assign any of them, before or after they are read.
            for binding in self.ctx.scopes.iter_mut().flat_map(|scope| scope.values_mut()) {
                if let Binding::Local { mutable: true, value: Some(value), .. } = binding {
                    *value = Const::Unknown;
                }
            }
        }
        self.ctx.order.push(Point { scope: self.ctx.scopes.len(), order });
        self.ctx.order.len() - 1
    }

    /// A jump inside to a loop around it still counts after it.
    pub fn leave(&mut self, entered: usize) {
        self.ctx.order.remove(entered);
    }

    /// Ends the effect of the jumps to the loop whose body is in `scope`.
    pub fn end_jumps(&mut self, scope: usize, orders: &[Order]) {
        self.ctx.order.retain(|p| p.scope != scope || !orders.contains(&p.order));
    }

    /// The `comptime mut` variable a target is in: its scope and its name.
    /// What a pointer it holds points to is not in it.
    fn comptime_target(&mut self, target: &Expr) -> Option<(usize, String)> {
        match &target.kind {
            ExprKind::Paren(inner) => self.comptime_target(inner),
            ExprKind::Member(base, _) | ExprKind::Index(base, _) => {
                let found = self.comptime_target(base)?;
                (!matches!(self.ty_of(base, None), Ty::Pointer(_) | Ty::Slice(_))).then_some(found)
            }
            ExprKind::Name(name) => {
                let mut scopes = self.ctx.scopes.iter().enumerate().rev();
                let (at, binding) = scopes.find_map(|(i, s)| s.get(name).map(|b| (i, b)))?;
                matches!(binding, Binding::Local { mutable: true, value: Some(_), .. }).then(|| (at, name.clone()))
            }
            _ => None,
        }
    }

    /// Does an assignment to a `comptime mut` variable. None when the target
    /// is not in one; otherwise its new value, Unknown after an error.
    pub fn assign_comptime(&mut self, stmt: &Stmt, target: &Expr) -> Option<Const> {
        let (at, name) = self.comptime_target(target)?;
        let around: Vec<Order> = self.ctx.order.iter().filter(|p| at < p.scope).map(|p| p.order).collect();
        let reason = around.iter().find_map(|order| match order {
            Order::Runtime => Some("only code that runs once can assign it, not a runtime branch, loop or defer"),
            Order::Break => Some("a break before this may skip the assignment"),
            Order::Continue => Some("a continue before this may skip the assignment"),
            Order::Undecided => None,
        });
        let new = if let Some(reason) = reason {
            self.error(target.span, format!("{name} is a comptime variable: {reason}"));
            Const::Unknown
        } else if around.contains(&Order::Undecided) {
            Const::Unknown
        } else {
            let Some(Binding::Local { ty, value: Some(old), .. }) = self.ctx.scopes[at].get(&name).cloned() else {
                return None;
            };
            self.run_on_local(stmt, &name, ty, old, Mode::Comptime)
        };
        if let Some(Binding::Local { value, .. }) = self.ctx.scopes[at].get_mut(&name) {
            *value = Some(new.clone());
        }
        Some(new)
    }
}
