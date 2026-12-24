//! Checking statements, scopes and `match`.

use std::collections::HashMap;
use std::rc::Rc;

use super::comptime_vars::Order;
use super::eval::is_undefined;
use super::expr::{Builtin, Val};
use super::flow::{Flow, LoopFlow};
use super::literals::is_literal_type;
use super::resolve::{ComptimeArgs, same};
use super::ty::{self, Access, Const, Ty};
use super::{Binding, Checker, Ctx, Item, LocalKind, TypeKind};
use crate::ast::{self, ArmBody, Block, DeclKind, Expr, ExprKind, Match, Pattern, Stmt, StmtKind};

impl Checker<'_> {
    pub fn check_block(&mut self, block: &Block) {
        self.ctx.scopes.push(HashMap::new());
        for item in &block.items {
            self.check_stmt(item);
        }
        self.pop_scope();
    }

    /// The body of a loop that runs a number of times only the program knows.
    fn check_runtime_block(&mut self, block: &Block) {
        let entered = self.enter(Order::Runtime);
        self.check_block(block);
        self.leave(entered);
    }

    /// Ends the innermost scope; its names are remembered for a precise
    /// error if code after the block uses them.
    pub fn pop_scope(&mut self) {
        if let Some(scope) = self.ctx.scopes.pop() {
            for (name, binding) in scope {
                if let Binding::Local { span, .. } = binding {
                    self.ctx.ended.push((name, span));
                }
            }
        }
    }

    /// Declares a local, rejecting a name that is already visible.
    pub fn declare_local(&mut self, name: &ast::Ident, ty: Ty, mutable: bool, value: Option<Const>) {
        self.refers(name.span, (self.ctx.module, name.span));
        self.declares_here(&name.name);
        let n = name.name.as_str();
        if self.lookup_binding(n).is_some() {
            self.error(name.span, format!("{n} is already declared"));
        } else {
            match self.items[self.ctx.module].get(n) {
                Some(Item::Module(_)) => self.error(name.span, format!("{n} names an imported module")),
                Some(Item::Decl(_)) => {
                    let at = self.declared_at(self.ctx.module, n);
                    self.error(name.span, format!("{n} is already declared in this module{at}"))
                }
                None if ty::is_language_name(n) => self.error(name.span, format!("{n} is provided by the language")),
                None => {}
            }
        }
        if let Some(scope) = self.ctx.scopes.last_mut() {
            scope.insert(
                n.to_string(),
                Binding::Local { ty, mutable, value, span: name.span, align: None, kind: LocalKind::Local },
            );
        }
    }

    /// Checks a statement. A call that can fail and that the statement
    /// does not handle is reported at its end.
    pub fn check_stmt(&mut self, stmt: &Stmt) {
        let failures = self.failures.len();
        self.check_stmt_inner(stmt);
        self.flush_failures(failures);
    }

    fn check_stmt_inner(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            // Other declarations in a snippet's body are hoisted to its module.
            StmtKind::Decl(decl) => {
                if let DeclKind::Var { ty, name, init } = &decl.kind {
                    if decl.qualifiers.shared && decl.qualifiers.mutable {
                        self.error(decl.span, "shared already implies mut");
                    }
                    let t = self.resolve_type(ty);
                    self.check_sized(&t, ty.span);
                    let comptime = decl.qualifiers.comptime;
                    // An element of a table, chosen at runtime: the functions
                    // it can be are known.
                    let chosen = !decl.qualifiers.mutable
                        && init.as_ref().is_some_and(|i| {
                            self.quietly(|c| c.fold(i, None)) == Const::Unknown && !self.candidates(i).is_empty()
                        });
                    if !comptime && !chosen && matches!(t, Ty::Function(_)) {
                        self.error(ty.span, "a function value must be known at compile time: declare it comptime");
                    }
                    let mut known = None;
                    if let Some(init) = init {
                        let errors = self.diags.len();
                        self.expect(init, &t);
                        // One mistake is one error.
                        let mistaken = self.diags.len() > errors;
                        let v = if mistaken {
                            Const::Unknown
                        } else if comptime {
                            self.comptime_init(Some(init), &t)
                        } else {
                            self.fold(init, Some(&t))
                        };
                        self.record_value(decl.span, &t, &v);
                        known = Some(v);
                    }
                    let mutable = decl.qualifiers.mutable || decl.qualifiers.shared;
                    let value = comptime.then(|| known.clone().unwrap_or(Const::Unknown));
                    let align = self.align_annotation(&decl.qualifiers.annotations);
                    if let Some(init) = init
                        && !mutable
                        && !comptime
                        && self.holds_function(&t)
                    {
                        let values = self.candidates(init);
                        self.keep_functions(name, values);
                    }
                    self.declare_local(name, t.clone(), mutable, value);
                    if !comptime && init.as_ref().is_some_and(|i| matches!(i.kind, ast::ExprKind::Undefined)) {
                        self.track(name.span, &name.name, &t, mutable, false);
                    }
                    if let Some(Binding::Local { align: slot, .. }) =
                        self.ctx.scopes.last_mut().and_then(|scope| scope.get_mut(&name.name))
                    {
                        *slot = align;
                    }
                }
            }
            StmtKind::Expr(e) => {
                // The previous value is easily dropped by accident, whatever
                // its type is.
                if let ast::ExprKind::Call(callee, _) = &e.kind
                    && matches!(self.provided_name(callee), Some(super::expr::Builtin::Atomic(f)) if f != "store")
                {
                    self.error(e.span, "the result is not used: use it, or discard it with `_ =`");
                    self.value_of(e, None);
                    return;
                }
                // A function the compiler does not know may never return.
                if let ast::ExprKind::Call(callee, args) = &e.kind
                    && self.callee_unknown(callee, args)
                {
                    let v = self.value_of(e, None);
                    let _ = v;
                    self.flow.uncertain = true;
                    return;
                }
                self.check_unused(e);
            }
            StmtKind::Assign { target, op, value } => {
                let plain = self.with_plain_members(target);
                let target = &plain;
                if matches!(self.quietly(|c| c.val_of(target)), Val::Func { .. } | Val::Builtin(_)) {
                    let name = super::flow::render(target);
                    self.error(target.span, format!("{name} is a function: it cannot be assigned"));
                    self.expect(value, &Ty::Unknown);
                    return;
                }
                let (ty, assigned) = self.check_target(target, *op != ast::AssignOp::Assign);
                self.check_register_write(target);
                match op {
                    ast::AssignOp::Assign => {
                        self.expect(value, &ty);
                    }
                    ast::AssignOp::Shl | ast::AssignOp::Shr => {
                        self.check_shift(super::eval::compound(*op), &ty, value, stmt.span);
                    }
                    other => {
                        self.expect(value, &ty);
                        let binary = super::eval::compound(*other);
                        if let Some(message) = self.operator_error(binary, &ty) {
                            self.error(stmt.span, message);
                        } else {
                            let called = self.operators_called(binary, &ty);
                            self.check_operators_called(called, stmt.span);
                        }
                    }
                }
                if let Some((span, field)) = assigned {
                    let before = self.flow.vars.clone();
                    self.flow_assign(span, field.as_deref(), target.span);
                    // Nothing is written: the variable is as unassigned as
                    // it was. What an `out` parameter points to is left so
                    // on purpose.
                    if is_undefined(value) && !self.tracked[&span].out {
                        self.flow.vars = before;
                    }
                }
                if self.assign_comptime(stmt, target).is_none() && *op != ast::AssignOp::Assign {
                    // As for the operator: checked when its operand is known.
                    let (l, r) = (Box::new(target.clone()), Box::new(value.clone()));
                    let kind = ExprKind::Binary(super::eval::compound(*op), l, r);
                    self.fold(&Expr { kind, span: stmt.span }, Some(&ty));
                }
            }
            StmtKind::Discard(e) => {
                self.value_of(e, None);
            }
            StmtKind::If { condition, then, otherwise } => {
                let (goes, before) = self.check_condition(condition);
                self.flow = goes;
                let entered = self.enter(Order::Runtime);
                self.check_branches(condition, then, otherwise.as_deref(), before);
                self.leave(entered);
            }
            // Only the taken branch is analyzed.
            StmtKind::ComptimeIf { condition, then, otherwise } => match self.comptime_condition(condition) {
                Some(true) => self.check_block(then),
                Some(false) => {
                    if let Some(otherwise) = otherwise {
                        self.check_stmt(otherwise);
                    }
                }
                None => {
                    self.speculative += 1;
                    let entered = self.enter(Order::Undecided);
                    let before = self.flow.clone();
                    self.check_branches(condition, then, otherwise.as_deref(), before);
                    self.leave(entered);
                    self.speculative -= 1;
                }
            },
            StmtKind::While { condition, body, label } => {
                let start = self.flow.clone();
                let (goes, ends) = self.check_condition(condition);
                self.flow = goes;
                let forever = self.fold(condition, Some(&Ty::Bool)) == Const::Bool(true);
                let leaves = (!forever).then(|| (ends, super::flow::condition(condition, false)));
                self.check_loop(label.as_ref(), start, leaves, |c| c.check_runtime_block(body));
            }
            StmtKind::Loop { body, label } => {
                let start = self.flow.clone();
                self.check_loop(label.as_ref(), start, None, |c| c.check_runtime_block(body));
            }
            StmtKind::Critical(body) | StmtKind::Block(body) => self.check_block(body),
            StmtKind::For(f) if f.comptime => self.check_comptime_loop(f),
            StmtKind::For(f) => {
                let start = self.flow.clone();
                let leaves = Some((start.clone(), "the loop does not run".to_string()));
                self.check_loop(f.label.as_ref(), start, leaves, |c| c.check_for(f));
            }
            StmtKind::Match(m) => {
                self.check_match(m, None, true);
            }
            StmtKind::Return(value) => {
                let returns = self.ctx.returns.clone();
                match (value, returns) {
                    (Some(v), Some(Ty::Never)) => {
                        self.value_of(v, None);
                        self.error(stmt.span, "a function declared `never` does not return");
                    }
                    (Some(v), Some(Ty::Void)) => {
                        let saved = self.value_of(v, None).ty;
                        if matches!(saved, Ty::Void) {
                            self.error(v.span, "the function returns nothing: call it, then return");
                        } else if !saved.is_unknown() {
                            let shown = self.show(&saved);
                            self.error(v.span, format!("the function returns void, and no value: not {shown}"));
                        }
                    }
                    (Some(v), Some(t)) => {
                        self.expect(v, &t);
                    }
                    (Some(v), None) => {
                        self.value_of(v, None);
                    }
                    (None, Some(t)) if !matches!(t, Ty::Void | Ty::Unknown) => {
                        let shown = self.show(&t);
                        self.error(stmt.span, format!("the function returns {shown}: return a value"));
                    }
                    _ => {}
                }
                self.check_out_parameters(stmt.span);
                self.flow_stop();
            }
            StmtKind::Fail(e) => self.check_fail(e, stmt.span),
            // A deferred statement runs when the scope exits: it is checked
            // here, but does not change what follows.
            StmtKind::Defer { body, .. } => {
                let saved = self.flow.clone();
                self.in_defer += 1;
                let entered = self.enter(Order::Runtime);
                self.check_stmt(body);
                self.leave(entered);
                self.in_defer -= 1;
                self.flow = saved;
            }
            StmtKind::Break(label) => self.flow_jump(label.as_ref(), true, stmt.span),
            StmtKind::Continue(label) => self.flow_jump(label.as_ref(), false, stmt.span),
            StmtKind::Elided => self.flow_elided(),
        }
    }

    /// `fail e`: the function passes the error to its caller.
    pub fn check_fail(&mut self, e: &ast::Expr, span: crate::source::Span) {
        self.value_of(e, None);
        let errs = self.fail_errors(e);
        self.propagate(&errs, span);
        self.flow_stop();
    }

    /// The branches of an `if`: each path, then where they join. The first
    /// one starts from the current state, the other from `before`.
    fn check_branches(&mut self, condition: &ast::Expr, then: &Block, otherwise: Option<&Stmt>, before: Flow) {
        self.path.push(super::flow::condition(condition, true));
        self.check_block(then);
        self.path.pop();
        let after_then = std::mem::replace(&mut self.flow, before);
        self.path.push(super::flow::condition(condition, false));
        if let Some(otherwise) = otherwise {
            self.check_stmt(otherwise);
        }
        self.path.pop();
        let after_else = std::mem::take(&mut self.flow);
        self.flow = Flow::merge(vec![
            (after_then, Some(super::flow::condition(condition, true))),
            (after_else, Some(super::flow::condition(condition, false))),
        ]);
    }

    /// A loop: it may run zero times when `leaves` says how it ends
    /// without running, and in which state. It leaves through `break` too.
    /// `start` is the state before its condition, which each turn checks.
    fn check_loop(
        &mut self,
        label: Option<&ast::Ident>,
        start: Flow,
        leaves: Option<(Flow, String)>,
        check: impl FnOnce(&mut Self),
    ) {
        let label = self.labels(label);
        let scope = self.ctx.scopes.len();
        self.loops.push(LoopFlow { label, exits: Vec::new(), again: Vec::new(), scope });
        check(self);
        self.end_jumps(scope, &[Order::Break, Order::Continue]);
        let lp = self.loops.pop().unwrap();
        let end = std::mem::take(&mut self.flow);
        let again: Vec<&Flow> = lp.again.iter().chain([&end]).collect();
        self.check_assigned_once(&start, &again);
        let mut paths = Vec::new();
        if let Some((ends, how)) = leaves {
            // A turn leaves through the condition too.
            let turns = [end].into_iter().chain(lp.again).map(|turn| (turn.then(&ends), None));
            paths.extend(turns.collect::<Vec<_>>());
            paths.insert(0, (ends, Some(how)));
        }
        paths.extend(lp.exits.into_iter().map(|f| (f, None)));
        if paths.is_empty() {
            paths.push((Flow::default(), None));
        }
        self.flow = Flow::merge(paths);
    }

    /// The label of a loop, which refers to itself.
    fn labels(&mut self, label: Option<&ast::Ident>) -> Option<ast::Ident> {
        if let Some(l) = label {
            self.refers(l.span, (self.ctx.module, l.span));
            self.declares_here(&l.name);
        }
        label.cloned()
    }

    /// A `comptime for`: its copies run one after the other, each once.
    fn check_comptime_loop(&mut self, f: &ast::For) {
        let before = self.flow.clone();
        let label = self.labels(f.label.as_ref());
        let scope = self.ctx.scopes.len();
        self.loops.push(LoopFlow { label, exits: Vec::new(), again: Vec::new(), scope });
        let known = self.check_comptime_for(f);
        if !known {
            self.check_for(f);
            self.join_continues();
        }
        self.end_jumps(scope, &[Order::Break, Order::Continue]);
        let exits = self.loops.pop().unwrap().exits;
        let mut paths = vec![(std::mem::take(&mut self.flow), None)];
        // How many copies a generic body has is not known. One at least is
        // the useful guess: each specialization is checked with its own.
        if !known && paths[0].0.reach.is_none() {
            paths.push((before, None));
        }
        paths.extend(exits.into_iter().map(|f| (f, None)));
        self.flow = Flow::merge(paths);
    }

    /// The end of a copy of a `comptime for`, where each `continue` in it
    /// goes.
    fn join_continues(&mut self) {
        let again = self.loops.last_mut().map(|l| std::mem::take(&mut l.again)).unwrap_or_default();
        if !again.is_empty() {
            let end = std::mem::take(&mut self.flow);
            self.flow = Flow::merge([end].into_iter().chain(again).map(|f| (f, None)).collect());
        }
    }

    fn check_for(&mut self, f: &ast::For) {
        self.ctx.scopes.push(HashMap::new());
        let declared = self.resolve_type(&f.element.0);
        if let Some(end) = &f.range_end {
            self.expect(&f.source, &declared);
            self.expect(end, &declared);
        } else if !matches!(declared, Ty::Type) {
            let expected = self.loop_source(f, &declared);
            let source = self.value_of(&f.source, expected.as_ref());
            let (element, writable) = match &source.ty {
                Ty::Array(of, _) => (Some((**of).clone()), source.place != Some(false)),
                Ty::Slice(p) => (Some(p.to.clone()), p.access.writes()),
                Ty::Str => (Some(Ty::Char), false),
                Ty::Unknown | Ty::Param(_) => (None, false),
                other => {
                    let shown = self.show(other);
                    let message = format!("a `for` goes over a range, such as `0..10`, or a slice, not {shown}");
                    self.error(f.source.span, message);
                    (None, false)
                }
            };
            if let Some(element) = element {
                match &declared {
                    Ty::Pointer(p) if same(&p.to, &element) => {
                        self.check_viewed(&f.source, &source);
                        if p.access.writes() && !writable {
                            let what = if source.ty == Ty::Str { "a str" } else { "the source" };
                            self.error(
                                f.element.0.span,
                                format!("{what} is read-only: loop with in {}*", self.show(&element)),
                            );
                        }
                    }
                    Ty::Pointer(p) if !p.to.is_unknown() && source.ty == Ty::Str => {
                        self.error(f.element.0.span, "a str is read-only, and its elements are char");
                    }
                    t if !t.is_unknown() && !same(t, &element) && !matches!(t, Ty::Pointer(_)) => {
                        let (t, element) = (self.show(t), self.show(&element));
                        self.error(f.element.0.span, format!("the elements are {element}, not {t}"));
                    }
                    _ => {}
                }
            }
        } else {
            self.value_of(&f.source, None);
        }
        // The elements of a `comptime for` in a generic body: comptime
        // values, not known before the specialization.
        let unknown = f.comptime.then_some(Const::Unknown);
        if let Some((ty, name)) = &f.index {
            let t = self.resolve_type(ty);
            self.declare_local(name, t, false, unknown.clone());
            self.set_kind(&name.name, LocalKind::LoopVar);
        }
        if self.holds_function(&declared) {
            let elements = self.candidates(&f.source).into_iter().flat_map(|source| match source {
                Const::List(items) => (*items).clone(),
                _ => Vec::new(),
            });
            let elements = elements.collect();
            self.keep_functions(&f.element.1, elements);
        }
        self.declare_local(&f.element.1, declared, false, unknown);
        self.set_kind(&f.element.1.name, LocalKind::LoopVar);
        let entered = self.enter(if f.comptime { Order::Undecided } else { Order::Runtime });
        self.check_block(&f.body);
        self.leave(entered);
        self.pop_scope();
    }

    /// Marks what declares a local, for the rules on assigning it.
    pub fn set_kind(&mut self, name: &str, kind: LocalKind) {
        if let Some(Binding::Local { kind: slot, .. }) = self.ctx.scopes.last_mut().and_then(|s| s.get_mut(name)) {
            *slot = kind;
        }
    }

    /// Whether an expression only reads a place: a variable, a field, an
    /// element, or what a pointer points to.
    fn is_read(&mut self, e: &ast::Expr) -> bool {
        match &e.kind {
            ast::ExprKind::Name(_) | ast::ExprKind::Unary(ast::UnaryOp::Deref, _) => true,
            ast::ExprKind::Paren(inner) => self.is_read(inner),
            ast::ExprKind::Member(base, _) | ast::ExprKind::NamedMember(base, _) | ast::ExprKind::Index(base, _) => {
                // What a function returns is a result, but not what it points to.
                let through = |t: &Ty| matches!(t, Ty::Pointer(_) | Ty::Slice(_));
                match self.aside(|c| c.check_expr(base, None)) {
                    Val::Type(_) => false,
                    Val::Value(v) if through(&v.ty) => true,
                    _ => self.is_read(base),
                }
            }
            _ => false,
        }
    }

    /// Checks an expression whose value nothing uses. Reading a place is
    /// allowed: it can be a register.
    fn check_unused(&mut self, e: &ast::Expr) -> super::expr::Value {
        let errors = self.diags.len();
        let v = self.value_of(e, None);
        if !matches!(v.ty, Ty::Void | Ty::Never | Ty::Unknown | Ty::Param(_))
            && !self.is_read(e)
            && self.diags.len() == errors
        {
            self.error(e.span, "the result is not used: use it, or discard it with `_ =`");
        }
        v
    }

    /// Checks a `match`, and returns the type of its value.
    pub fn check_match(&mut self, m: &Match, expected: Option<&Ty>, statement: bool) -> Ty {
        self.check_match_caught(m, expected, statement, None)
    }

    /// Checks a `match`; on an error a `catch` holds, `caught` gives the
    /// errors the arms must cover.
    pub fn check_match_caught(
        &mut self,
        m: &Match,
        expected: Option<&Ty>,
        statement: bool,
        caught: Option<&super::failures::Errs>,
    ) -> Ty {
        let scrutinee = self.value_of(&m.scrutinee, None);
        if let Some(message) = self.not_matched(&scrutinee.ty) {
            self.error(m.scrutinee.span, message);
        }
        // A comptime match analyzes the arm it takes only.
        let taken = if m.comptime { self.comptime_arm(m) } else { None };
        let speculative = m.comptime && taken.is_none();
        self.speculative += speculative as u32;
        let entered = taken.is_none().then(|| self.enter(if speculative { Order::Undecided } else { Order::Runtime }));
        let before = self.flow.clone();
        let mut paths = Vec::new();
        let mut result = expected.cloned().filter(|t| !is_literal_type(t));
        // The type of the arms that are literals, and the first of these arms.
        let mut literals: Option<Ty> = None;
        let mut untyped = Vec::new();
        let mut mixed = None;
        for (index, arm) in m.arms.iter().enumerate() {
            self.ctx.scopes.push(HashMap::new());
            self.flow = before.clone();
            for pattern in &arm.patterns {
                self.check_pattern(pattern, &scrutinee.ty);
            }
            if taken.is_some_and(|t| t != index) {
                self.pop_scope();
                continue;
            }
            let shown = if arm.patterns.is_empty() {
                "no other arm matches".to_string()
            } else {
                let patterns: Vec<String> = arm.patterns.iter().map(pattern_text).collect();
                format!("{} is {}", super::flow::render(&m.scrutinee), patterns.join(" or "))
            };
            self.path.push(shown.clone());
            // In an arm, a caught error is one of the arm's errors.
            let narrowed = caught.and_then(|errs| self.narrow_caught(m, index, errs));
            match &arm.body {
                ArmBody::Expr(e) => {
                    let start = self.diags.len();
                    let v = match &result {
                        Some(t) if !statement => self.expect(e, t),
                        _ if statement => self.check_unused(e),
                        _ => self.value_of(e, None),
                    };
                    if result.is_none() && !statement {
                        match v.ty {
                            Ty::Never => {}
                            ty if is_literal_type(&ty) => {
                                // An arm after it can give the type it lacks.
                                untyped.push((index, self.diags.split_off(start)));
                                let first = literals.get_or_insert_with(|| ty.clone());
                                if *first != ty && mixed.is_none() {
                                    mixed = Some((first.clone(), ty, e.span));
                                }
                            }
                            ty => result = Some(ty),
                        }
                    }
                }
                ArmBody::Block(block) => self.check_block(block),
                ArmBody::Fail(e) => self.check_fail(e, e.span),
                ArmBody::Return(value) => {
                    if let Some(value) = value {
                        let returns = self.ctx.returns.clone();
                        match returns {
                            Some(t) => {
                                self.expect(value, &t);
                            }
                            None => {
                                self.value_of(value, None);
                            }
                        }
                    }
                    self.check_out_parameters(arm.span);
                    self.flow_stop();
                }
                ArmBody::Break(label) => self.flow_jump(label.as_ref(), true, arm.span),
                ArmBody::Continue(label) => self.flow_jump(label.as_ref(), false, arm.span),
            }
            if let Some((span, previous)) = narrowed {
                self.caught.insert(span, previous);
            }
            self.path.pop();
            paths.push((std::mem::take(&mut self.flow), Some(shown)));
            self.pop_scope();
        }
        // The literals take the type of an arm after them.
        if let Some(ty) = result.clone() {
            for (index, _) in untyped {
                self.ctx.scopes.push(HashMap::new());
                self.flow = before.clone();
                self.aside(|c| {
                    for pattern in &m.arms[index].patterns {
                        c.check_pattern(pattern, &scrutinee.ty);
                    }
                });
                if let ArmBody::Expr(e) = &m.arms[index].body {
                    self.expect(e, &ty);
                }
                self.pop_scope();
            }
        } else {
            self.diags.extend(untyped.into_iter().flat_map(|(_, found)| found));
            if let Some((first, second, span)) = mixed {
                literals = Some(self.mixed_literals(&first, &second, span));
            }
        }
        let result = result.or(literals);
        let exhaustive = self.check_coverage(m, &scrutinee.ty, caught) || taken.is_some();
        if !exhaustive {
            paths.push((before, Some("no arm matches".into())));
        }
        if let Some(entered) = entered {
            self.leave(entered);
        }
        self.flow = Flow::merge(paths);
        self.speculative -= speculative as u32;
        if statement { Ty::Void } else { result.unwrap_or(Ty::Unknown) }
    }

    /// Narrows the error a `catch` binding holds to an arm's patterns, or
    /// to what the other arms leave for `else`. Returns the binding and its
    /// errors before.
    fn narrow_caught(
        &mut self,
        m: &Match,
        index: usize,
        errs: &super::failures::Errs,
    ) -> Option<(crate::source::Span, super::failures::Errs)> {
        let ast::ExprKind::Name(name) = &m.scrutinee.kind else { return None };
        let Some(Binding::Local { span, .. }) = self.lookup_binding(name).cloned() else { return None };
        let previous = self.caught.get(&span)?.clone();
        let members_of = |c: &mut Self, arm: &ast::Arm| -> Option<Vec<(usize, usize)>> {
            let mut items = Vec::new();
            for pattern in &arm.patterns {
                let Pattern::Value(e) = pattern else { return None };
                match c.fold(e, None) {
                    Const::Member(t, i, None) => items.push((t, i)),
                    _ => return None,
                }
            }
            Some(items)
        };
        let arm = &m.arms[index];
        let items = if arm.patterns.is_empty() {
            let mut covered = Vec::new();
            for other in &m.arms {
                covered.extend(members_of(self, other)?);
            }
            errs.items.iter().copied().filter(|i| !covered.contains(i)).collect()
        } else {
            members_of(self, arm)?
        };
        self.caught.insert(span, super::failures::Errs { items, unknown: errs.unknown });
        Some((span, previous))
    }

    /// Why `match` does not work on a type, if it does not.
    fn not_matched(&self, ty: &Ty) -> Option<String> {
        match ty {
            Ty::Int { .. } | Ty::IntLiteral | Ty::Bits(_) | Ty::Char | Ty::Never | Ty::Unknown | Ty::Param(_) => None,
            Ty::Bool => Some("match does not work on bool: use `if`".into()),
            Ty::Named(id) if matches!(self.types[*id].kind, TypeKind::Errors | TypeKind::Enum | TypeKind::Union) => {
                None
            }
            _ => Some(format!(
                "match does not work on {}: only on errors, enums, unions, integers, bits and char",
                self.show(ty)
            )),
        }
    }

    pub fn check_pattern(&mut self, pattern: &Pattern, scrutinee: &Ty) {
        match pattern {
            Pattern::Value(e) => {
                if let Val::Builtin(Builtin::UnionMember { union, .. }) = self.check_expr(e, Some(scrutinee)) {
                    if !scrutinee.is_unknown() && *scrutinee != Ty::Named(union) {
                        let (a, b) = (self.show(&Ty::Named(union)), self.show(scrutinee));
                        self.error(e.span, format!("a member of {a} does not match {b}"));
                    }
                    return;
                }
                self.expect(e, scrutinee);
            }
            Pattern::Range { low, high, .. } => {
                for end in [low, high].into_iter().flatten() {
                    self.expect(end, scrutinee);
                }
            }
            Pattern::Binding { member, ty, name } => {
                let declared = self.resolve_type(ty);
                if let Val::Builtin(Builtin::UnionMember { payload, .. }) = self.check_expr(member, Some(scrutinee)) {
                    let copy = as_local(&payload);
                    let pointer = matches!(&declared, Ty::Pointer(p) if same(&p.to, &payload));
                    if !declared.is_unknown() && !payload.is_unknown() && !same(&declared, &copy) && !pointer {
                        let (p, c) = (self.show(&payload), self.show(&copy));
                        self.error(ty.span, format!("the payload is {p}: bind it as {c}, or as a pointer to it"));
                    }
                }
                self.declare_local(name, declared, false, None);
                self.set_kind(&name.name, LocalKind::Binding);
            }
        }
    }

    /// Through a volatile pointer, each field of a plain structure is a
    /// register, written whole: a write inside one is a read and a write
    /// (see "Memory-mapped I/O").
    fn check_register_write(&mut self, target: &ast::Expr) {
        // The steps from the root of the target, outermost last.
        let mut steps: Vec<Option<&str>> = Vec::new();
        let mut root = target;
        loop {
            match &root.kind {
                ast::ExprKind::Member(base, member) => {
                    steps.push(Some(member.name.as_str()));
                    root = base;
                }
                ast::ExprKind::Index(base, _) => {
                    steps.push(None);
                    root = base;
                }
                ast::ExprKind::Paren(inner) => root = inner,
                _ => break,
            }
        }
        steps.reverse();
        let saved = self.diags.len();
        let mut current = self.value_of(root, None).ty;
        self.diags.truncate(saved);
        let mut volatile = false;
        let mut register: Option<String> = None;
        let mut last_name = String::new();
        for step in steps {
            if let Some(register) = &register {
                let inner = step.map_or_else(|| format!("an element of {last_name}"), str::to_string);
                self.error(target.span, format!("{inner} is inside the register {register}; write {register} whole"));
                return;
            }
            if let Ty::Pointer(p) = &current {
                volatile |= p.volatile;
                current = p.to.clone();
            }
            current = match (step, &current) {
                (Some(name), Ty::Named(id)) if self.types[*id].kind == TypeKind::Struct => {
                    match self.members(*id).into_iter().find(|m| m.name.as_deref() == Some(name)) {
                        Some(m) => m.ty,
                        None => return,
                    }
                }
                (None, Ty::Array(of, _)) => (**of).clone(),
                _ => return,
            };
            if let Some(name) = step {
                last_name = name.to_string();
            }
            let block = matches!(&current, Ty::Named(id)
                if self.types[*id].kind == TypeKind::Struct && self.types[*id].backing.is_none());
            if volatile && !block && !matches!(current, Ty::Array(..)) {
                register = Some(last_name.clone());
            }
        }
    }

    /// `comptime for`: the body is checked once per element, with the
    /// element as a comptime value, so that each copy can use a different
    /// type. False when the elements are not known.
    fn check_comptime_for(&mut self, f: &ast::For) -> bool {
        let declared = self.resolve_type(&f.element.0);
        let elements = match self.comptime_eval(&f.source, None, "") {
            Const::List(items) => (*items).clone(),
            _ => return false,
        };
        self.declares_loop(f);
        for (i, element) in elements.into_iter().enumerate() {
            self.ctx.scopes.push(HashMap::new());
            if let Some((ty, name)) = &f.index {
                let t = self.resolve_type(ty);
                self.declare_local(name, t, false, Some(Const::Int(i as i128)));
            }
            match (&declared, element) {
                (Ty::Type, Const::Type(t)) => {
                    self.check_param_name(&f.element.1);
                    self.ctx.scopes.last_mut().unwrap().insert(f.element.1.name.clone(), Binding::TypeParam(t));
                }
                (_, value) => self.declare_local(&f.element.1, declared.clone(), false, Some(value)),
            }
            self.choosing_anew(|c| c.check_block(&f.body));
            self.pop_scope();
            // The next copy runs whatever this one skipped.
            self.join_continues();
            self.end_jumps(self.ctx.scopes.len(), &[Order::Continue]);
        }
        true
    }

    // ------------------------------------------------------ specialization

    /// Checks the specialization a call reaches, once: a type parameter is
    /// checked when the specialization is built (see "Type parameters").
    /// Its errors that the generic check does not report are reported at
    /// the call, with the specialization that needs them.
    pub fn check_specialization(
        &mut self,
        decl: usize,
        instance: Option<ty::TypeId>,
        args: &ComptimeArgs,
        span: crate::source::Span,
    ) {
        let generic_type = instance.is_some_and(|i| !self.types[i].args.is_empty());
        if (args.is_empty() && !generic_type) || self.decls[decl].decl.qualifiers.external.is_some() {
            return;
        }
        let owner_known = instance.is_none_or(|i| self.is_concrete(&Ty::Named(i)));
        if !owner_known || !args.iter().all(|(_, value)| self.is_known(value)) {
            return;
        }
        let key = (decl, instance, args.to_vec());
        if !self.specializations.contains_key(&key) {
            // Each one calls another: the whole-program analysis reports
            // those that never end.
            if self.specializing > 60 {
                return;
            }
            self.specializations.insert(key.clone(), Vec::new());
            let generic = self.generic_errors(decl);
            let start = self.diags.len();
            let saved_speculative = std::mem::replace(&mut self.speculative, 0);
            self.specializing += 1;
            self.check_body(decl, instance, args);
            self.specializing -= 1;
            self.speculative = saved_speculative;
            let found: Vec<String> = self
                .diags
                .drain(start..)
                .filter(|d| !d.undeclared && !generic.contains(&(d.span, d.message.clone())))
                .map(|d| d.message)
                .collect();
            self.specializations.insert(key.clone(), found);
        }
        let messages = self.specializations[&key].clone();
        if messages.is_empty() {
            return;
        }
        let needed_by = self.show_specialization(decl, instance, args);
        for message in messages {
            self.error(span, format!("{message}, needed by {needed_by}"));
        }
    }

    /// `Vector(u8, 4).push`, or `sum(u32, 8)` with the comptime arguments.
    pub fn show_specialization(&self, decl: usize, instance: Option<ty::TypeId>, args: &ComptimeArgs) -> String {
        let name = decl_name_of(&self.decls[decl].decl);
        let name = match instance {
            Some(i) if !self.types[i].args.is_empty() => format!("{}.{name}", self.types[i].name),
            _ => name,
        };
        if args.is_empty() {
            return name;
        }
        let shown: Vec<_> = args.iter().map(|(param, value)| self.show_const(value, param)).collect();
        format!("{name}({})", shown.join(", "))
    }

    /// The signature a call reaches. The errors these arguments cause in it,
    /// such as a width out of range, are reported at the call.
    pub fn specialized_signature(
        &mut self,
        decl: usize,
        instance: Option<ty::TypeId>,
        args: &ComptimeArgs,
        span: crate::source::Span,
    ) -> super::resolve::FnInfo {
        let start = self.diags.len();
        let info = self.resolve_signature(decl, instance, args);
        let found = self.diags.split_off(start);
        // Without the errors any argument gives, reported where they are.
        let known = |d: &crate::diag::Diagnostic| self.diags.iter().any(|k| k.span == d.span && k.message == d.message);
        let found: Vec<_> = found.into_iter().filter(|d| !d.undeclared && !known(d)).map(|d| d.message).collect();
        if !found.is_empty() {
            let needed_by = self.show_specialization(decl, instance, args);
            for message in found {
                self.error(span, format!("{message}, needed by {needed_by}"));
            }
        }
        info
    }

    /// The errors the generic check of a function's body reports, which a
    /// specialization leaves to it.
    fn generic_errors(&mut self, decl: usize) -> std::collections::HashSet<(crate::source::Span, String)> {
        if let Some(errors) = self.generic_errors.get(&decl) {
            return errors.clone();
        }
        self.generic_errors.insert(decl, Default::default());
        let start = self.diags.len();
        self.speculative += 1;
        self.check_function_body(decl);
        self.speculative -= 1;
        let errors: std::collections::HashSet<_> = self.diags.drain(start..).map(|d| (d.span, d.message)).collect();
        self.generic_errors.insert(decl, errors.clone());
        errors
    }

    // --------------------------------------------------------------- bodies

    /// A function's body, with its parameters in scope.
    pub fn check_function_body(&mut self, id: usize) {
        self.check_body(id, None, &[]);
    }

    /// A function's body: generic, with its type parameters permissive, or
    /// one specialization, with the type's arguments and the function's own.
    fn check_body(&mut self, id: usize, instance: Option<ty::TypeId>, args: &ComptimeArgs) {
        let decl = self.decls[id].decl.clone();
        let DeclKind::Function { params, body: Some(body), .. } = &decl.kind else { return };
        let info = self.signature_of(id, instance, args);
        let ctx = self.function_ctx(id, instance);
        let fails = self.fn_fails(id);
        let fn_name = decl_name_of(&decl);
        let saved = self.enter_body();
        self.in_ctx(ctx, |c| {
            c.ctx.returns = Some(info.returns.clone());
            c.ctx.function = Some(fn_name.clone());
            c.ctx.fails = fails;
            c.ctx.scopes.push(HashMap::new());
            let mut outs = Vec::new();
            for (param, info) in params.iter().zip(&info.params) {
                if param.comptime {
                    c.check_param_name(&param.name);
                    let binding = c.param_binding(&param.name.name, &info.ty, info.type_param, args);
                    c.ctx.scopes.last_mut().unwrap().insert(param.name.name.clone(), binding);
                } else {
                    c.declare_local(&param.name, info.ty.clone(), false, None);
                    c.set_kind(&param.name.name, LocalKind::Param);
                    outs.push((param.name.clone(), info.ty.clone()));
                }
            }
            c.track_out_parameters(&outs);
            c.check_block(body);
            c.check_body_end(&fn_name, &info.returns, body);
        });
        self.leave_body(saved);
    }

    /// What reaches the end of a body: a `never` function that returns, a
    /// function that returns no value, an `out` parameter not assigned.
    fn check_body_end(&mut self, name: &str, returns: &Ty, body: &Block) {
        let Some(path) = self.flow.reach.clone() else { return };
        if self.function_elided {
            return;
        }
        let closing = crate::source::Span { start: body.span.end.saturating_sub(1), end: body.span.end };
        let when = super::flow::when(&path);
        if self.flow.uncertain {
            return;
        }
        match returns {
            Ty::Never => self.error(
                closing,
                format!("{name} returns{when}, but it is declared `never`: end it with a `loop`, or a call that never returns"),
            ),
            _ if self.flow.uncertain => {}
            Ty::Void | Ty::Unknown | Ty::Param(_) => {}
            _ => self.error(closing, format!("{name} ends without returning a value{when}")),
        }
        self.check_out_parameters(closing);
    }

    /// Starts the flow analysis of a body; returns the state to restore.
    pub fn enter_body(&mut self) -> BodyState {
        BodyState {
            flow: std::mem::replace(&mut self.flow, Flow::start()),
            tracked: std::mem::take(&mut self.tracked),
            loops: std::mem::take(&mut self.loops),
            elided: std::mem::replace(&mut self.function_elided, false),
            failures: std::mem::take(&mut self.failures),
            in_defer: std::mem::replace(&mut self.in_defer, 0),
            path: std::mem::take(&mut self.path),
        }
    }

    pub fn leave_body(&mut self, saved: BodyState) {
        let failures = self.failures.len();
        let _ = failures;
        self.flush_failures(0);
        self.flow = saved.flow;
        self.tracked = saved.tracked;
        self.loops = saved.loops;
        self.function_elided = saved.elided;
        self.failures = saved.failures;
        self.in_defer = saved.in_defer;
        self.path = saved.path;
    }

    fn check_param_name(&mut self, name: &ast::Ident) {
        let saved = self.ctx.scopes.len();
        self.declare_local(name, Ty::Unknown, false, None);
        if let Some(scope) = self.ctx.scopes.get_mut(saved - 1) {
            scope.remove(&name.name);
        }
    }

    /// A snippet's statements, read as one function body.
    pub fn check_snippet_body(&mut self, module: usize) {
        let items = std::mem::take(&mut self.modules[module].ast.items);
        // The body infers its error set (see "How to read this reference").
        let ctx = Ctx {
            module,
            scopes: vec![HashMap::new()],
            function: Some("the example".into()),
            fails: super::failures::Fails::Inferred,
            ..Ctx::default()
        };
        let saved = self.enter_body();
        self.in_ctx(ctx, |c| {
            for item in &items {
                let hoisted = match &item.kind {
                    StmtKind::Decl(d) => !matches!(d.kind, DeclKind::Var { .. }) || d.qualifiers.external.is_some(),
                    StmtKind::For(f) => f.comptime && super::declares_functions(f),
                    _ => false,
                };
                if !hoisted {
                    c.check_stmt(item);
                }
            }
        });
        self.leave_body(saved);
        self.modules[module].ast.items = items;
    }

    /// A module's statements: `comptime if` conditions, assertions and
    /// `comptime panic`. Its declarations are checked on their own.
    pub fn check_module_statements(&mut self, module: usize) {
        let items = std::mem::take(&mut self.modules[module].ast.items);
        let ctx = Ctx { module, ..Ctx::default() };
        self.in_ctx(ctx, |c| c.check_module_items(&items));
        self.modules[module].ast.items = items;
    }

    fn check_module_items(&mut self, items: &[Stmt]) {
        for item in items {
            match &item.kind {
                StmtKind::ComptimeIf { condition, then, otherwise } => match self.comptime_condition(condition) {
                    Some(true) => self.check_module_items(&then.items),
                    Some(false) => {
                        if let Some(otherwise) = otherwise {
                            self.check_module_items(std::slice::from_ref(otherwise));
                        }
                    }
                    None => {
                        self.speculative += 1;
                        self.check_module_items(&then.items);
                        if let Some(otherwise) = otherwise {
                            self.check_module_items(std::slice::from_ref(otherwise));
                        }
                        self.speculative -= 1;
                    }
                },
                StmtKind::Block(block) => self.check_module_items(&block.items),
                StmtKind::Match(m) => {
                    let scrutinee = self.value_of(&m.scrutinee, None);
                    let taken = self.comptime_arm(m);
                    self.speculative += taken.is_none() as u32;
                    for (index, arm) in m.arms.iter().enumerate() {
                        for pattern in &arm.patterns {
                            self.check_pattern(pattern, &scrutinee.ty);
                        }
                        if taken.is_some_and(|t| t != index) {
                            continue;
                        }
                        match &arm.body {
                            ArmBody::Block(block) => self.check_module_items(&block.items),
                            ArmBody::Expr(e) => self.check_module_expr(e),
                            _ => {}
                        }
                    }
                    self.speculative -= taken.is_none() as u32;
                }
                StmtKind::Expr(e) => self.check_module_expr(e),
                _ => {}
            }
        }
    }

    /// A statement at module level, such as an assertion: a compile-time
    /// context.
    fn check_module_expr(&mut self, e: &ast::Expr) {
        let outer = std::mem::replace(&mut self.module_level, true);
        let failures = self.failures.len();
        self.value_of(e, None);
        self.flush_failures(failures);
        self.module_level = outer;
    }

    /// The value of a `comptime if` condition, when it is known.
    pub fn comptime_condition(&mut self, condition: &ast::Expr) -> Option<bool> {
        self.expect(condition, &Ty::Bool);
        match self.comptime_eval(condition, Some(&Ty::Bool), "") {
            Const::Bool(b) => Some(b),
            _ => None,
        }
    }
}

/// The state of the enclosing body's flow analysis, while a nested body
/// is checked.
pub struct BodyState {
    flow: Flow,
    tracked: HashMap<crate::source::Span, super::flow::Tracked>,
    loops: Vec<LoopFlow>,
    elided: bool,
    failures: Vec<super::failures::Failure>,
    in_defer: u32,
    path: Vec<String>,
}

fn decl_name_of(decl: &ast::Decl) -> String {
    super::decl_name(decl).map(|n| n.name.clone()).unwrap_or_default()
}

/// A pattern as messages show it.
fn pattern_text(pattern: &Pattern) -> String {
    use super::flow::render;
    match pattern {
        Pattern::Value(e) => render(e),
        Pattern::Range { low, high, inclusive } => {
            let op = if *inclusive { "..=" } else { ".." };
            let end = |e: &Option<_>| e.as_ref().map(render).unwrap_or_default();
            format!("{}{op}{}", end(low), end(high))
        }
        Pattern::Binding { member, .. } => render(member),
    }
}

/// A payload as a local holds it: a pointer's parameter mode, such as
/// `inout T*`, becomes `T*`.
fn as_local(t: &Ty) -> Ty {
    match t {
        Ty::Pointer(p) if matches!(p.access, Access::Out | Access::Inout) => {
            Ty::Pointer(Rc::new(ty::Pointer { access: Access::ReadWrite, has_mode: false, ..(**p).clone() }))
        }
        _ => t.clone(),
    }
}
