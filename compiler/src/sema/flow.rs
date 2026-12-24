//! Definite assignment and reachability (milestone 5), a flow analysis run
//! as the checker walks a body (see "Initialization", "Mutability",
//! "Pointer parameters" and "Functions that never return").
//!
//! The state at a point says whether it is reachable, and for each
//! tracked variable whether every path assigns it, whether some path does,
//! and the conditions of one path that does not. Branches merge by
//! prefixing their condition, which gives messages such as "partial is not
//! assigned when counter != 0".

use std::collections::HashMap;

use super::comptime_vars::{Order, Point};
use super::ty::{Access, Ty};
use super::{Binding, Checker, TypeKind};
use crate::ast::{self, BinaryOp, Expr, ExprKind, UnaryOp};
use crate::source::Span;

/// The conditions of a path, as messages show them.
pub type Witness = Vec<String>;

#[derive(Clone, Debug)]
pub struct VarState {
    /// Assigned on every path.
    pub all: bool,
    /// Assigned on some path.
    pub some: bool,
    /// Where the last assignment is, on some path.
    pub at: Option<Span>,
    /// Without `all`: the conditions of one path that does not assign it.
    pub missing: Witness,
}

impl VarState {
    fn unassigned() -> VarState {
        VarState { all: false, some: false, at: None, missing: Vec::new() }
    }
}

/// A tracked variable, or a field of one: its declaration, and the field.
pub type VarKey = (Span, Option<String>);

#[derive(Clone, Debug, Default)]
pub struct Flow {
    /// None when this point cannot be reached; otherwise the conditions of
    /// one path that reaches it.
    pub reach: Option<Witness>,
    /// Every path that reaches this point calls a function the compiler
    /// does not know, which may never return.
    pub uncertain: bool,
    pub vars: HashMap<VarKey, VarState>,
}

/// A variable whose assignment is tracked: a local declared `undefined`,
/// or what an `out` parameter points to.
#[derive(Clone, Debug)]
pub struct Tracked {
    pub name: String,
    pub mutable: bool,
    /// The fields tracked one by one, for a structure; None when the type
    /// is not known, and fields are then tracked as they are assigned.
    pub fields: Option<Vec<String>>,
    pub out: bool,
}

/// A loop being checked, with the states that leave it.
pub struct LoopFlow {
    pub label: Option<ast::Ident>,
    pub exits: Vec<Flow>,
    /// The states of each `continue`: the loop can run again from them.
    pub again: Vec<Flow>,
    /// The number of scopes around it.
    pub scope: usize,
}

fn prefix(condition: &Option<String>, witness: &Witness) -> Witness {
    let mut out: Witness = condition.iter().cloned().collect();
    out.extend(witness.iter().cloned());
    out
}

/// " when a and b", or nothing for an unconditional path.
pub fn when(witness: &Witness) -> String {
    if witness.is_empty() { String::new() } else { format!(" when {}", witness.join(" and ")) }
}

impl Flow {
    /// The start of a body: reachable, nothing tracked.
    pub fn start() -> Flow {
        Flow { reach: Some(Vec::new()), vars: HashMap::new(), uncertain: false }
    }

    /// Merges the states of paths that join, each with the condition that
    /// leads to it.
    pub fn merge(paths: Vec<(Flow, Option<String>)>) -> Flow {
        let mut live: Vec<&(Flow, Option<String>)> = paths.iter().filter(|(f, _)| f.reach.is_some()).collect();
        // A certain path gives the witness, when there is one.
        live.sort_by_key(|(f, _)| f.uncertain);
        let Some(((first, first_condition), rest)) = live.split_first() else {
            let vars = paths.into_iter().next().map(|(f, _)| f.vars).unwrap_or_default();
            return Flow { reach: None, vars, uncertain: false };
        };
        let uncertain = live.iter().all(|(f, _)| f.uncertain);
        let reach = Some(prefix(first_condition, first.reach.as_ref().unwrap()));
        let mut vars = HashMap::new();
        for (key, state) in &first.vars {
            let mut merged = VarState {
                all: state.all,
                some: state.some,
                at: state.at,
                missing: if state.all { Vec::new() } else { prefix(first_condition, &state.missing) },
            };
            let mut known_everywhere = true;
            for (flow, condition) in rest {
                let Some(other) = flow.vars.get(key) else {
                    known_everywhere = false;
                    break;
                };
                if merged.all && !other.all {
                    merged.missing = prefix(condition, &other.missing);
                }
                merged.all &= other.all;
                merged.some |= other.some;
                merged.at = merged.at.or(other.at);
            }
            if known_everywhere {
                vars.insert(key.clone(), merged);
            }
        }
        Flow { reach, vars, uncertain }
    }

    /// Merges two states without a condition to tell: the caller's says it.
    pub fn join(a: Flow, b: Flow) -> Flow {
        if a.differs(&b) { Flow::merge(vec![(a, None), (b, None)]) } else { b }
    }

    /// This state after a condition that assigns what `ends` says, on the
    /// path where it leaves its loop.
    pub fn then(mut self, ends: &Flow) -> Flow {
        for (key, state) in &mut self.vars {
            if let Some(end) = ends.vars.get(key) {
                state.some |= end.some;
                state.at = state.at.or(end.at);
                if end.all && !state.all {
                    state.all = true;
                    state.missing.clear();
                }
            }
        }
        self
    }

    /// Whether two states are not of the same variables, assigned alike.
    pub fn differs(&self, other: &Flow) -> bool {
        let alike =
            |(key, a): (&VarKey, &VarState)| other.vars.get(key).is_some_and(|b| (a.all, a.some) == (b.all, b.some));
        self.reach.is_some() != other.reach.is_some()
            || self.uncertain != other.uncertain
            || self.vars.len() != other.vars.len()
            || !self.vars.iter().all(alike)
    }
}

impl Checker<'_> {
    /// Checks a condition, and returns the states where it holds and where it
    /// does not: `&&` and `||` can leave their second operand out. The caller
    /// says which state continues.
    pub fn check_condition(&mut self, e: &Expr) -> (Flow, Flow) {
        match &e.kind {
            ExprKind::Paren(inner) => self.check_condition(inner),
            ExprKind::Unary(UnaryOp::Not, inner) => {
                let (holds, fails) = self.check_condition(inner);
                (fails, holds)
            }
            ExprKind::Binary(BinaryOp::And, l, r) => {
                let (goes, skips) = self.check_condition(l);
                self.flow = goes;
                let (holds, fails) = self.check_condition(r);
                (holds, Flow::join(skips, fails))
            }
            ExprKind::Binary(BinaryOp::Or, l, r) => {
                let (skips, goes) = self.check_condition(l);
                self.flow = goes;
                let (holds, fails) = self.check_condition(r);
                (Flow::join(skips, holds), fails)
            }
            _ => {
                self.expect(e, &Ty::Bool);
                let after = std::mem::take(&mut self.flow);
                (after.clone(), after)
            }
        }
    }
}

/// The field or the element that an entry of a literal gives.
pub fn render_entry(entry: &ast::Entry) -> String {
    entry.indices.iter().fold(entry.field.name.clone(), |text, index| format!("{text}[{}]", render(index)))
}

/// An expression as messages show it.
pub fn render(e: &Expr) -> String {
    match &e.kind {
        ExprKind::Name(n) => n.clone(),
        ExprKind::Int(t) | ExprKind::Float(t) => t.clone(),
        ExprKind::Bool(b) => b.to_string(),
        ExprKind::Char(c) => format!("'{}'", *c as char),
        ExprKind::Str(s) => format!("{:?}", String::from_utf8_lossy(s)),
        ExprKind::Member(base, m) => format!("{}.{}", render(base), m.name),
        ExprKind::Index(base, i) => format!("{}[{}]", render(base), render(i)),
        ExprKind::Call(f, args) => {
            let args: Vec<String> = args.iter().map(render).collect();
            format!("{}({})", render(f), args.join(", "))
        }
        ExprKind::Paren(inner) => format!("({})", render(inner)),
        ExprKind::Unary(op, inner) => {
            let op = match op {
                UnaryOp::Negate => "-",
                UnaryOp::Not => "!",
                UnaryOp::BitNot => "~",
                UnaryOp::AddressOf => "&",
                UnaryOp::Deref => "*",
            };
            format!("{op}{}", render(inner))
        }
        ExprKind::Binary(op, l, r) => format!("{} {} {}", render(l), operator(*op), render(r)),
        ExprKind::Describe(inner) => format!("@{}", render(inner)),
        _ => "the expression".into(),
    }
}

pub fn operator(op: BinaryOp) -> &'static str {
    use BinaryOp::*;
    match op {
        Mul => "*",
        Div => "/",
        Rem => "%",
        MulWrap => "*%",
        Add => "+",
        Sub => "-",
        AddWrap => "+%",
        SubWrap => "-%",
        Shl => "<<",
        Shr => ">>",
        BitAnd => "&",
        BitXor => "^",
        BitOr => "|",
        Eq => "==",
        Ne => "!=",
        Lt => "<",
        Le => "<=",
        Gt => ">",
        Ge => ">=",
        And => "&&",
        Or => "||",
    }
}

/// A condition as a path's witness: `counter != 0` for the path where
/// `counter == 0` is false.
pub fn condition(e: &Expr, holds: bool) -> String {
    use BinaryOp::*;
    match &e.kind {
        ExprKind::Paren(inner) => condition(inner, holds),
        ExprKind::Unary(UnaryOp::Not, inner) => condition(inner, !holds),
        ExprKind::Bool(b) => (*b == holds).to_string(),
        ExprKind::Binary(op @ (Eq | Ne | Lt | Le | Gt | Ge), l, r) => {
            let op = if holds {
                *op
            } else {
                match op {
                    Eq => Ne,
                    Ne => Eq,
                    Lt => Ge,
                    Le => Gt,
                    Gt => Le,
                    _ => Lt,
                }
            };
            format!("{} {} {}", render(l), operator(op), render(r))
        }
        ExprKind::Binary(And | Or, ..) if !holds => format!("not ({})", render(e)),
        ExprKind::Binary(And | Or, ..) => render(e),
        _ => format!("{} is {holds}", render(e)),
    }
}

impl Checker<'_> {
    /// Whether flow is checked here: inside a body, at a reachable point.
    fn flow_live(&self) -> bool {
        self.flow.reach.is_some()
    }

    /// Starts tracking a local declared `undefined`, or what an `out`
    /// parameter points to.
    pub fn track(&mut self, span: Span, name: &str, ty: &Ty, mutable: bool, out: bool) {
        if !self.flow_live() || matches!(ty, Ty::Array(..)) {
            return;
        }
        let fields = match ty {
            Ty::Named(id) if self.types[*id].kind == TypeKind::Struct && !self.types[*id].elided => {
                // Arrays are not tracked, nor fields whose type is not
                // known, such as an array sized by a parameter.
                let members = self.members(*id);
                let fields: Vec<String> = members
                    .iter()
                    .filter(|m| !matches!(m.ty, Ty::Array(..) | Ty::Unknown | Ty::Param(_)))
                    .filter_map(|m| m.name.clone())
                    .collect();
                if fields.is_empty() {
                    return;
                }
                Some(fields)
            }
            Ty::Named(_) | Ty::Unknown | Ty::Param(_) => None,
            _ => Some(Vec::new()),
        };
        match &fields {
            Some(fields) if !fields.is_empty() => {
                for field in fields {
                    self.flow.vars.insert((span, Some(field.clone())), VarState::unassigned());
                }
            }
            _ => {
                self.flow.vars.insert((span, None), VarState::unassigned());
            }
        }
        let fields = fields.filter(|f| !f.is_empty());
        self.tracked.insert(span, Tracked { name: name.to_string(), mutable, fields, out });
    }

    /// The keys a read or an assignment of a variable, or of one field,
    /// covers.
    fn keys(&self, span: Span, field: Option<&str>) -> Vec<VarKey> {
        let Some(tracked) = self.tracked.get(&span) else { return Vec::new() };
        match (&tracked.fields, field) {
            (Some(fields), None) => fields.iter().map(|f| (span, Some(f.clone()))).collect(),
            (Some(fields), Some(f)) if fields.iter().any(|g| g == f) => vec![(span, Some(f.to_string()))],
            (Some(_), Some(_)) => Vec::new(),
            (None, None) => vec![(span, None)],
            (None, Some(f)) => vec![(span, Some(f.to_string()))],
        }
    }

    /// Reports a read of a variable that some path leaves unassigned.
    /// `message` builds the error from the name and the path.
    pub fn flow_read(&mut self, span: Span, field: Option<&str>, at: Span, message: impl Fn(&str, &str) -> String) {
        if !self.flow_live() || !self.tracked.contains_key(&span) {
            return;
        }
        let name = self.tracked[&span].name.clone();
        let dynamic = self.tracked[&span].fields.is_none();
        let keys = self.keys(span, field);
        for key in keys {
            let state = match self.flow.vars.get(&key) {
                Some(state) => state.clone(),
                // A field of a structure whose type is not known: the
                // variable is assigned whole, or not at all.
                None if dynamic => match self.flow.vars.get(&(span, None)) {
                    Some(whole) => whole.clone(),
                    None => continue,
                },
                None => continue,
            };
            if !state.all {
                // Without the type, assigning some fields counts for the whole.
                if dynamic
                    && field.is_none()
                    && self.flow.vars.iter().any(|((s, f), v)| *s == span && f.is_some() && v.all)
                {
                    continue;
                }
                let shown = match &key.1 {
                    Some(f) if field.is_some() || !dynamic => format!("{name}.{f}"),
                    _ => name.clone(),
                };
                let shown = if field.is_none() && self.tracked[&span].fields.is_some() { name.clone() } else { shown };
                self.error(at, message(&shown, &when(&state.missing)));
                return;
            }
        }
    }

    /// Records an assignment; an immutable variable is assigned once.
    pub fn flow_assign(&mut self, span: Span, field: Option<&str>, at: Span) {
        if !self.flow_live() || !self.tracked.contains_key(&span) {
            return;
        }
        let tracked = self.tracked[&span].clone();
        let mut keys = self.keys(span, field);
        if keys.is_empty()
            && tracked.fields.is_none()
            && let Some(f) = field
        {
            keys.push((span, Some(f.to_string())));
        }
        for key in keys {
            let state = self.flow.vars.entry(key.clone()).or_insert_with(VarState::unassigned).clone();
            let whole_assigned = tracked.fields.is_none()
                && key.1.is_some()
                && self.flow.vars.get(&(span, None)).is_some_and(|w| w.some);
            if !tracked.mutable && !tracked.out && (state.some || whole_assigned) {
                let shown = match &key.1 {
                    Some(f) if field.is_some() => format!("{}.{f}", tracked.name),
                    _ => tracked.name.clone(),
                };
                if whole_assigned {
                    self.error(at, format!("{} is not mut: only a variable declared `mut` changes", tracked.name));
                } else {
                    self.error(at, format!("{shown} is already assigned"));
                }
                return;
            }
            self.flow.vars.insert(key, VarState { all: true, some: true, at: Some(at), missing: Vec::new() });
        }
    }

    /// An assignment to a field whose name is not known, in a generic body:
    /// it may be any of them. Each specialization checks the ones it assigns.
    pub fn flow_assign_some(&mut self, span: Span) {
        for ((of, _), state) in self.flow.vars.iter_mut() {
            if *of == span {
                state.all = true;
                state.missing.clear();
            }
        }
    }

    /// An immutable variable from outside a loop is not assigned on a path
    /// that runs the loop again: the next turn would assign it once more.
    pub fn check_assigned_once(&mut self, before: &Flow, again: &[&Flow]) {
        if before.reach.is_none() {
            return;
        }
        let mut found: Vec<(Span, String)> = Vec::new();
        for flow in again.iter().filter(|f| f.reach.is_some()) {
            for (key, state) in &flow.vars {
                let (Some(tracked), Some(at)) = (self.tracked.get(&key.0), state.at) else { continue };
                // What is not in `before` is declared inside, or a field of
                // a structure whose type is not known.
                let new = before.vars.get(key).is_some_and(|old| !old.some);
                if new && state.some && !tracked.mutable && !tracked.out && !found.iter().any(|(s, _)| *s == at) {
                    found.push((at, tracked.name.clone()));
                }
            }
        }
        found.sort_by_key(|(at, _)| at.start);
        for (at, name) in found {
            self.error(at, format!("the loop can assign {name} again: declare it mut"));
        }
    }

    /// Code left out of an example: it may assign anything, and return.
    pub fn flow_elided(&mut self) {
        for state in self.flow.vars.values_mut() {
            state.all = true;
            state.missing.clear();
        }
        self.function_elided = true;
    }

    /// A call to a function that never returns, or a jump.
    pub fn flow_stop(&mut self) {
        self.flow.reach = None;
    }

    /// The tracked local a name refers to, if it is one.
    pub fn tracked_local(&self, name: &str) -> Option<Span> {
        match self.lookup_binding(name)? {
            Binding::Local { span, .. } if self.tracked.contains_key(span) => Some(*span),
            _ => None,
        }
    }

    /// The `out` parameters still unassigned when a body returns.
    pub fn check_out_parameters(&mut self, at: Span) {
        if !self.flow_live() {
            return;
        }
        let outs: Vec<(Span, String)> =
            self.tracked.iter().filter(|(_, t)| t.out).map(|(s, t)| (*s, t.name.clone())).collect();
        for (span, name) in outs {
            for key in self.keys(span, None) {
                if let Some(state) = self.flow.vars.get(&key)
                    && !state.all
                {
                    let mut path = self.path.clone();
                    path.extend(state.missing.iter().cloned());
                    let message = format!("{name} is not assigned{}", when(&path));
                    self.error(at, message);
                    break;
                }
            }
        }
    }

    /// Starts tracking the `out` parameters of a body.
    pub fn track_out_parameters(&mut self, params: &[(ast::Ident, Ty)]) {
        for (name, ty) in params {
            if let Ty::Pointer(p) = ty
                && p.access == Access::Out
            {
                self.track(name.span, &name.name, &p.to.clone(), false, true);
            }
        }
    }

    /// A `break` or a `continue`: the state leaves through the loop.
    pub fn flow_jump(&mut self, label: Option<&ast::Ident>, is_break: bool, span: Span) {
        let word = if is_break { "break" } else { "continue" };
        // The innermost loop that it can mean.
        let meant = |l: &LoopFlow| label.is_none_or(|wanted| l.label.as_ref().is_some_and(|n| n.name == wanted.name));
        if let Some(l) = label {
            if self.is_here(&l.name) {
                self.proposes_labels();
            }
            if let Some(at) = self.loops.iter().rev().find(|at| meant(at)).and_then(|at| at.label.as_ref()) {
                self.refers(l.span, (self.ctx.module, at.span));
            }
        }
        match label {
            None if self.loops.is_empty() => self.error(span, format!("{word} is not inside a loop")),
            Some(l) if !self.loops.iter().any(meant) => {
                self.error(l.span, format!("no loop around this has the label {}", l.name));
            }
            _ => {}
        }
        if self.flow_live() {
            let target = self.loops.iter().rposition(meant);
            if let Some(i) = target {
                let state = self.flow.clone();
                let target = &mut self.loops[i];
                if is_break { target.exits.push(state) } else { target.again.push(state) }
            }
        }
        let mut loops = self.loops.iter().rev();
        if let Some(target) = loops.find(|l| meant(l)) {
            let order = if is_break { Order::Break } else { Order::Continue };
            self.ctx.order.push(Point { scope: target.scope, order });
        }
        self.flow_stop();
    }
}
