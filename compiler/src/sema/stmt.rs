//! Checking statements, scopes and `match`.

use std::collections::HashMap;
use std::rc::Rc;

use super::expr::{Builtin, Val};
use super::resolve::same;
use super::ty::{self, Access, Const, Ty};
use super::{Binding, Checker, Ctx, Item, TypeKind};
use crate::ast::{self, ArmBody, Block, DeclKind, Match, Pattern, Stmt, StmtKind};

impl Checker<'_> {
    pub fn check_block(&mut self, block: &Block) {
        self.ctx.scopes.push(HashMap::new());
        for item in &block.items {
            self.check_stmt(item);
        }
        self.pop_scope();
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
        let n = name.name.as_str();
        if self.lookup_binding(n).is_some() {
            self.error(name.span, format!("{n} is already declared"));
        } else {
            match self.items[self.ctx.module].get(n) {
                Some(Item::Module(_)) => self.error(name.span, format!("{n} names an imported module")),
                Some(Item::Decl(_)) => self.error(name.span, format!("{n} is already declared in this module")),
                None if ty::is_language_name(n) => self.error(name.span, format!("{n} is provided by the language")),
                None => {}
            }
        }
        if let Some(scope) = self.ctx.scopes.last_mut() {
            scope.insert(n.to_string(), Binding::Local { ty, mutable, value, span: name.span, align: None });
        }
    }

    pub fn check_stmt(&mut self, stmt: &Stmt) {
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
                    if !comptime && matches!(t, Ty::Function(_)) {
                        self.error(ty.span, "a function value must be known at compile time: declare it comptime");
                    }
                    let mut known = None;
                    if let Some(init) = init {
                        self.expect(init, &t);
                        let v =
                            if comptime { self.comptime_eval(init, Some(&t), "") } else { self.fold(init, Some(&t)) };
                        self.record_value(decl.span, &t, &v);
                        known = Some(v);
                    }
                    let value = if comptime { Some(known.unwrap_or(Const::Unknown)) } else { None };
                    let mutable = (decl.qualifiers.mutable || decl.qualifiers.shared) && !decl.qualifiers.comptime;
                    let align = self.align_annotation(&decl.qualifiers.annotations);
                    self.declare_local(name, t, mutable, value);
                    if let Some(Binding::Local { align: slot, .. }) =
                        self.ctx.scopes.last_mut().and_then(|scope| scope.get_mut(&name.name))
                    {
                        *slot = align;
                    }
                }
            }
            StmtKind::Expr(e) => {
                let v = self.value_of(e, None);
                if !matches!(v.ty, Ty::Void | Ty::Never | Ty::Unknown | Ty::Param(_)) && is_call(e) {
                    self.error(e.span, "the result is not used: use it, or discard it with `_ =`");
                }
            }
            StmtKind::Assign { target, op, value } => {
                let t = self.value_of(target, None);
                self.check_register_write(target);
                match op {
                    ast::AssignOp::Assign => {
                        self.expect(value, &t.ty);
                    }
                    ast::AssignOp::Shl | ast::AssignOp::Shr => {
                        self.value_of(value, None);
                    }
                    other => {
                        self.expect(value, &t.ty);
                        let binary = compound_operator(*other);
                        if let Some(message) = self.operator_error(binary, &t.ty) {
                            self.error(stmt.span, message);
                        }
                    }
                }
            }
            StmtKind::Discard(e) => {
                self.value_of(e, None);
            }
            StmtKind::If { condition, then, otherwise } => {
                self.expect(condition, &Ty::Bool);
                self.check_block(then);
                if let Some(otherwise) = otherwise {
                    self.check_stmt(otherwise);
                }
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
                    self.check_block(then);
                    if let Some(otherwise) = otherwise {
                        self.check_stmt(otherwise);
                    }
                    self.speculative -= 1;
                }
            },
            StmtKind::While { condition, body, .. } => {
                self.expect(condition, &Ty::Bool);
                self.check_block(body);
            }
            StmtKind::Loop { body, .. } | StmtKind::Critical(body) | StmtKind::Block(body) => self.check_block(body),
            StmtKind::For(f) => self.check_for(f),
            StmtKind::Match(m) => {
                self.check_match(m, None, true);
            }
            StmtKind::Return(value) => {
                let returns = self.ctx.returns.clone();
                match (value, returns) {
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
            }
            StmtKind::Fail(e) => {
                self.value_of(e, None);
            }
            StmtKind::Defer { body, .. } => self.check_stmt(body),
            StmtKind::Break(_) | StmtKind::Continue(_) | StmtKind::Elided => {}
        }
    }

    fn check_for(&mut self, f: &ast::For) {
        if f.comptime && self.check_comptime_for(f) {
            return;
        }
        self.ctx.scopes.push(HashMap::new());
        let declared = self.resolve_type(&f.element.0);
        if let Some(end) = &f.range_end {
            self.expect(&f.source, &declared);
            self.expect(end, &declared);
        } else if !matches!(declared, Ty::Type) {
            let source = self.value_of(&f.source, None);
            let (element, writable) = match &source.ty {
                Ty::Array(of, _) => (Some((**of).clone()), source.place != Some(false)),
                Ty::Slice(p) => (Some(p.to.clone()), p.access.writes()),
                Ty::Str => (Some(Ty::Char), false),
                _ => (None, false),
            };
            if let Some(element) = element {
                match &declared {
                    Ty::Pointer(p) if same(&p.to, &element) => {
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
        if let Some((ty, name)) = &f.index {
            let t = self.resolve_type(ty);
            self.declare_local(name, t, false, None);
        }
        self.declare_local(&f.element.1, declared, false, None);
        self.check_block(&f.body);
        self.pop_scope();
    }

    /// Checks a `match`, and returns the type of its value.
    pub fn check_match(&mut self, m: &Match, expected: Option<&Ty>, statement: bool) -> Ty {
        let scrutinee = self.value_of(&m.scrutinee, None);
        // A comptime match analyzes the arm it takes only.
        let taken = if m.comptime { self.comptime_arm(m) } else { None };
        let speculative = m.comptime && taken.is_none();
        self.speculative += speculative as u32;
        let mut result = expected.cloned().filter(|t| !matches!(t, Ty::IntLiteral));
        for (index, arm) in m.arms.iter().enumerate() {
            self.ctx.scopes.push(HashMap::new());
            for pattern in &arm.patterns {
                self.check_pattern(pattern, &scrutinee.ty);
            }
            if taken.is_some_and(|t| t != index) {
                self.pop_scope();
                continue;
            }
            match &arm.body {
                ArmBody::Expr(e) => {
                    let v = match &result {
                        Some(t) if !statement => self.expect(e, t),
                        _ => self.value_of(e, None),
                    };
                    if result.is_none() && !statement && !matches!(v.ty, Ty::Never | Ty::IntLiteral | Ty::FloatLiteral)
                    {
                        result = Some(v.ty);
                    }
                }
                ArmBody::Block(block) => self.check_block(block),
                ArmBody::Fail(e) => {
                    self.value_of(e, None);
                }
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
                }
                ArmBody::Break(_) | ArmBody::Continue(_) => {}
            }
            self.pop_scope();
        }
        self.speculative -= speculative as u32;
        if statement { Ty::Void } else { result.unwrap_or(Ty::Unknown) }
    }

    fn check_pattern(&mut self, pattern: &Pattern, scrutinee: &Ty) {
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
                self.expect(low, scrutinee);
                if let Some(high) = high {
                    self.expect(high, scrutinee);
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
            self.check_block(&f.body);
            self.pop_scope();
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
        bound: &HashMap<String, Ty>,
        span: crate::source::Span,
    ) {
        let generic_type = instance.is_some_and(|i| !self.types[i].args.is_empty());
        if (bound.is_empty() && !generic_type) || self.decls[decl].decl.qualifiers.external.is_some() {
            return;
        }
        let concrete_args = instance.is_none_or(|i| {
            self.types[i].args.iter().all(|(_, a)| match a {
                Const::Type(t) => is_concrete(t),
                Const::Unknown => false,
                _ => true,
            })
        });
        if !concrete_args || !bound.values().all(is_concrete) {
            return;
        }
        let mut key: Vec<(String, Ty)> = bound.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        key.sort_by(|a, b| a.0.cmp(&b.0));
        let key = (decl, instance, key);
        if !self.specializations.contains_key(&key) {
            self.specializations.insert(key.clone(), Vec::new());
            let generic = self.generic_errors(decl);
            let start = self.diags.len();
            let saved_speculative = std::mem::replace(&mut self.speculative, 0);
            self.check_body(decl, instance, bound);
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
        let name = crate::sema::decl_name(&self.decls[decl].decl).map(|n| n.name.clone()).unwrap_or_default();
        let needed_by = match instance {
            Some(i) if generic_type => format!("{}.{name}", self.types[i].name),
            _ => {
                let mut types: Vec<_> = key.2.iter().map(|(_, t)| self.show(t)).collect();
                types.sort();
                format!("{name}({})", types.join(", "))
            }
        };
        for message in messages {
            self.error(span, format!("{message}, needed by {needed_by}"));
        }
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
        self.check_body(id, None, &HashMap::new());
    }

    /// A function's body: generic, with its type parameters permissive, or
    /// one specialization, with the type's arguments and the types `bound`
    /// to the function's type parameters.
    fn check_body(&mut self, id: usize, instance: Option<ty::TypeId>, bound: &HashMap<String, Ty>) {
        let decl = self.decls[id].decl.clone();
        let DeclKind::Function { params, body: Some(body), .. } = &decl.kind else { return };
        let info = self.signature(id, instance);
        let ctx = match instance {
            Some(instance) => self.instance_ctx(instance),
            None => self.decl_ctx(id),
        };
        let info = super::resolve::FnInfo {
            params: info
                .params
                .into_iter()
                .map(|p| super::resolve::ParamInfo { ty: super::resolve::substitute(&p.ty, bound), ..p })
                .collect(),
            returns: super::resolve::substitute(&info.returns, bound),
        };
        self.in_ctx(ctx, |c| {
            c.ctx.returns = Some(info.returns.clone());
            c.ctx.scopes.push(HashMap::new());
            for (param, info) in params.iter().zip(&info.params) {
                if info.type_param {
                    c.check_param_name(&param.name);
                    let t = bound.get(&param.name.name).cloned().unwrap_or(Ty::Param(param.name.name.clone().into()));
                    c.ctx.scopes.last_mut().unwrap().insert(param.name.name.clone(), Binding::TypeParam(t));
                } else if param.comptime {
                    c.check_param_name(&param.name);
                    c.ctx
                        .scopes
                        .last_mut()
                        .unwrap()
                        .insert(param.name.name.clone(), Binding::ConstParam(info.ty.clone(), Const::Unknown));
                } else {
                    c.declare_local(&param.name, info.ty.clone(), false, None);
                }
            }
            c.check_block(body);
        });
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
        let ctx = Ctx { module, scopes: vec![HashMap::new()], ..Ctx::default() };
        self.in_ctx(ctx, |c| {
            for item in &items {
                let hoisted = match &item.kind {
                    StmtKind::Decl(d) => !matches!(d.kind, DeclKind::Var { .. }) || d.qualifiers.external.is_some(),
                    _ => false,
                };
                if !hoisted {
                    c.check_stmt(item);
                }
            }
        });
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
        self.value_of(e, None);
        self.module_level = outer;
    }

    /// The value of a `comptime if` condition, when it is known.
    fn comptime_condition(&mut self, condition: &ast::Expr) -> Option<bool> {
        self.expect(condition, &Ty::Bool);
        match self.comptime_eval(condition, Some(&Ty::Bool), "") {
            Const::Bool(b) => Some(b),
            _ => None,
        }
    }
}

/// A type that names no type parameter and nothing unknown.
fn is_concrete(t: &Ty) -> bool {
    match t {
        Ty::Unknown | Ty::Param(_) => false,
        Ty::Pointer(p) | Ty::Slice(p) => is_concrete(&p.to),
        Ty::Array(of, _) => is_concrete(of),
        Ty::Function(sig) => sig.params.iter().all(is_concrete) && is_concrete(&sig.returns),
        _ => true,
    }
}

fn is_call(e: &ast::Expr) -> bool {
    match &e.kind {
        ast::ExprKind::Call(..) => true,
        ast::ExprKind::Try(inner) | ast::ExprKind::Paren(inner) | ast::ExprKind::Comptime(inner) => is_call(inner),
        _ => false,
    }
}

fn compound_operator(op: ast::AssignOp) -> ast::BinaryOp {
    use ast::{AssignOp as A, BinaryOp as B};
    match op {
        A::Add => B::Add,
        A::Sub => B::Sub,
        A::Mul => B::Mul,
        A::Div => B::Div,
        A::Rem => B::Rem,
        A::AddWrap => B::AddWrap,
        A::SubWrap => B::SubWrap,
        A::MulWrap => B::MulWrap,
        A::BitAnd => B::BitAnd,
        A::BitOr => B::BitOr,
        A::BitXor => B::BitXor,
        A::Shl => B::Shl,
        A::Shr => B::Shr,
        A::Assign => B::Eq,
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
