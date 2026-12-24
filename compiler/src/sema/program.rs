//! Whole-program analyses (milestone 7): the call graph and recursion, data
//! shared between contexts, what runs before `main`, and pointer lifetimes
//! (see "Stack", "Concurrency", "Startup", "Pointer lifetimes" and "The call
//! graph through C").
//!
//! Each function, or each specialization of a generic one, is walked once
//! and summarized: its calls, its uses of globals, which parameters its
//! result can point into, and which it stores elsewhere. Lifetimes are
//! checked during the walk, with the summaries of the functions called; the
//! other analyses follow the calls from the program's contexts.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use super::cgen::FnKey;
use super::expr::{Builtin, Val, path_of};
use super::formats::Format;
use super::literals::is_comparison;
use super::resolve::same;
use super::ty::{Const, Ty};
use super::{Binding, Checker, Ctx, DeclId, Item, LocalKind, ModRef, TypeKind, decl_name, decl_params, is_type_param};
use crate::ast::{
    self, Annotation, ArmBody, AssignOp, BinaryOp, Block, CatchHandler, DeclKind, Expr, ExprKind, FormatPiece, Match,
    Pattern, Stmt, StmtKind, UnaryOp,
};
use crate::source::Span;

/// How code uses a global.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Use {
    Read,
    Write,
    /// `x += 1`, or a write of bits inside a byte.
    ReadWrite,
    /// Its address is taken: whoever holds it may read and write.
    Address,
}

impl Use {
    fn writes(self) -> bool {
        self != Use::Read
    }
}

#[derive(Clone, Debug)]
struct GlobalUse {
    global: DeclId,
    span: Span,
    what: Use,
    /// One instruction performs it: a scalar or a register-like structure,
    /// at most a word. Types the example leaves out count as such.
    single: bool,
    critical: bool,
}

#[derive(Clone, Debug)]
struct Call {
    to: FnKey,
    span: Span,
    critical: bool,
}

/// What memory a pointer may point into.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Root {
    /// A local, by its declaration.
    Local(Span),
    /// What a parameter points to.
    Param(usize),
    /// What the pointers held where a parameter points to point to, after
    /// following this many of them; `MANY` stands for more too.
    Held(usize, u8),
    Global(DeclId),
    /// Shared data, through an ordinary pointer: a function called on it, or
    /// a slice of it. It is valid in the critical section it was made in,
    /// whose scope has this depth, or in the function (depth 0). None when
    /// the data is behind a shared pointer.
    Shared(Option<DeclId>, usize),
    /// Static memory without a name, such as a fixed address. It has no root
    /// when it holds no pointers.
    Static,
}

/// How many pointers a summary follows one by one.
const MANY: u8 = 4;

/// One place a pointer may come from, through these calls.
#[derive(Clone, Debug)]
struct Origin {
    root: Root,
    through: Vec<String>,
}

type Origins = Vec<Origin>;

/// Where a function stores a parameter's pointer.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Dest {
    Global(DeclId),
    /// Into static memory without a name.
    Static,
    /// Into what another parameter points to.
    Param(usize),
    /// Into what the pointers held there point to, as for an origin.
    Held(usize, u8),
    /// C keeps it after the call: the function and its parameter.
    Kept(String, String),
}

/// What a function does, as its callers need it.
#[derive(Clone, Debug, Default)]
pub struct Summary {
    calls: Vec<Call>,
    uses: Vec<GlobalUse>,
    /// What the result can point into, a `Param` or a `Held`, and through
    /// which calls.
    returns: Vec<Origin>,
    stores: Vec<(Origin, Dest)>,
    /// What a condition may not do (see "Assertions").
    effects: Vec<Effect>,
    /// The floating-point formats it uses that the target does not have,
    /// and where first.
    formats: Vec<(Span, Format)>,
}

/// Something that removing a call would change, besides what the function
/// writes through its own parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Effect {
    Writes(DeclId),
    /// A read through a volatile pointer can clear flags.
    Register,
    /// `std.arch.wait_for_interrupt` and the like.
    Instruction(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scope {
    Block,
    /// The body of a loop: its locals end with each iteration.
    Iteration,
}

struct LocalInfo {
    name: String,
    depth: usize,
    scope: Scope,
}

/// The walk of one body.
struct Walk {
    name: String,
    params: Vec<String>,
    returns: Ty,
    scopes: Vec<Scope>,
    locals: HashMap<Span, LocalInfo>,
    /// What each local may point into, wherever the walk is: a loop can
    /// bring a later assignment back.
    points: HashMap<Span, Origins>,
    critical: u32,
    /// The depth of the outermost critical section's scope.
    critical_depth: usize,
    /// The depth of the scope that a value without a name lives in.
    block: usize,
    /// The last pass, which reports and records.
    last: bool,
    changed: bool,
    summary: Summary,
}

/// Where a place is.
enum Base {
    Local(Span),
    Global(DeclId),
    Through {
        origins: Origins,
        shared: bool,
    },
    /// A comptime value, in read-only memory.
    Static,
}

/// A context: code that others can interrupt, or that interrupts.
struct Context {
    name: String,
    level: Level,
    roots: Vec<FnKey>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Level {
    /// `main` is 0.
    Priority(i128),
    Unmaskable,
}

fn effect(w: &mut Walk, effect: Effect) {
    if w.last && !w.summary.effects.contains(&effect) {
        w.summary.effects.push(effect);
    }
}

/// A write through a pointer with these origins.
fn writes_globals(w: &mut Walk, origins: &Origins) {
    for origin in origins {
        if let Root::Global(id) | Root::Shared(Some(id), _) = origin.root {
            effect(w, Effect::Writes(id));
        }
    }
}

fn add(into: &mut Origins, from: Origins) -> bool {
    let mut changed = false;
    for origin in from {
        if !into.iter().any(|o| o.root == origin.root) {
            into.push(origin);
            changed = true;
        }
    }
    changed
}

/// Whether a slice of an array can be written, as far as its use tells.
fn writes(expected: Option<&Ty>) -> bool {
    !matches!(expected, Some(Ty::Slice(p)) if !p.access.writes())
}

fn chain(through: &[String]) -> String {
    if through.is_empty() { String::new() } else { format!(", through {}", through.join(", ")) }
}

impl Checker<'_> {
    /// What the pointers held in memory point to, from what points to that
    /// memory. A global, shared or not, holds pointers to static memory only.
    fn loaded(&mut self, w: &Walk, origins: Origins) -> Origins {
        let mut out = Vec::new();
        for Origin { root, through } in origins {
            let root = match root {
                Root::Local(x) => {
                    add(&mut out, w.points.get(&x).cloned().unwrap_or_default());
                    continue;
                }
                Root::Param(i) => Root::Held(i, 1),
                Root::Held(i, n) => Root::Held(i, MANY.min(n + 1)),
                Root::Global(id) | Root::Shared(Some(id), _) => {
                    let ty = self.global_type(id);
                    if !self.reaches_pointers(&ty) {
                        continue;
                    }
                    Root::Static
                }
                Root::Shared(None, _) | Root::Static => Root::Static,
            };
            add(&mut out, vec![Origin { root, through }]);
        }
        out
    }

    /// The same, following `n` pointers, or any number from `MANY`.
    fn followed(&mut self, w: &Walk, origins: Origins, n: u8) -> Origins {
        let mut all = (0..n).fold(origins, |origins, _| self.loaded(w, origins));
        while n == MANY && {
            let next = self.loaded(w, all.clone());
            add(&mut all, next)
        } {}
        all
    }

    /// What a value of this type from outside the function, but not from
    /// its parameters, points into. It matters when it points to pointers:
    /// one stored there must be to static memory.
    fn static_memory(&mut self, ty: &Ty) -> Origins {
        if self.reaches_pointers(ty) { vec![Origin { root: Root::Static, through: Vec::new() }] } else { Vec::new() }
    }

    /// Whether what a type's pointers point to can hold pointers.
    fn reaches_pointers(&mut self, ty: &Ty) -> bool {
        fn search(c: &mut Checker, ty: &Ty, seen: &mut HashSet<usize>) -> bool {
            match ty {
                Ty::Pointer(p) | Ty::Slice(p) => c.holds_pointer(&p.to),
                Ty::Array(of, _) => search(c, of, seen),
                Ty::Named(id) => {
                    matches!(c.types[*id].kind, TypeKind::Struct | TypeKind::Union)
                        && seen.insert(*id)
                        && c.members(*id).iter().any(|m| search(c, &m.ty, seen))
                }
                _ => false,
            }
        }
        search(self, ty, &mut HashSet::new())
    }

    /// Runs `f` without reporting what it finds: the checker has already.
    pub fn quietly<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let saved = self.diags.len();
        let result = f(self);
        self.diags.truncate(saved);
        result
    }

    pub fn check_whole_program(&mut self) {
        let functions = self.all_functions();
        for key in &functions {
            self.summarize(key);
        }
        // External functions too, called or not: their annotations name
        // parameters and functions.
        for id in 0..self.decls.len() {
            let entry = &self.decls[id].decl;
            if matches!(entry.kind, DeclKind::Function { .. }) && entry.qualifiers.external.is_some() {
                self.summarize(&Self::plain(id));
            }
        }
        let contexts = self.contexts(&functions);
        let mut running = HashSet::new();
        if !self.check_recursion(&contexts, &functions, &mut running) {
            return;
        }
        self.check_formats(&running);
        self.check_shared_data(&contexts);
        self.check_before_main();
        self.check_held_by_c();
        self.check_regions();
    }

    /// Notes a format that a value of running code has and the target does
    /// not.
    fn note_format(&mut self, w: &mut Walk, ty: &Ty, span: Span) {
        if w.last
            && let Some(format) = self.missing_format(ty)
            && !w.summary.formats.iter().any(|(_, f)| *f == format)
        {
            w.summary.formats.push((span, format));
        }
    }

    /// The formats a function uses that the target does not have. A function
    /// of the library has those that its caller gives it.
    pub fn formats_of(&mut self, key: &FnKey) -> Vec<(Span, Format)> {
        let library = self.decls.get(key.decl).is_some_and(|d| self.modules[d.module].name.starts_with("std."));
        if library { Vec::new() } else { self.summarize(key).formats.clone() }
    }

    fn name_of(&self, id: DeclId) -> String {
        decl_name(&self.decls[id].decl).map(|n| n.name.clone()).unwrap_or_default()
    }

    /// A function as messages name it: `Samples.init`.
    fn shown(&self, key: &FnKey) -> String {
        match key.instance {
            // `i32.from`, in the body of another type.
            Some(_) if let DeclKind::Function { on: Some(on), .. } = &self.decls[key.decl].decl.kind => {
                let on = match &on.base {
                    ast::TypeBase::Named { path, .. } => path.last().map(|n| n.name.clone()),
                    _ => None,
                };
                format!("{}.{}", on.unwrap_or_default(), self.name_of(key.decl))
            }
            Some(i) => format!("{}.{}", self.types[i].name, self.name_of(key.decl)),
            None => self.name_of(key.decl),
        }
    }

    fn is_handler(&self, id: DeclId) -> bool {
        self.decls[id].decl.qualifiers.annotations.iter().any(|(a, _)| matches!(a, Annotation::Interrupt(_)))
    }

    /// Every function of the program with a body, generic ones with their
    /// parameters left open.
    fn all_functions(&mut self) -> Vec<FnKey> {
        let mut out = Vec::new();
        for id in 0..self.decls.len() {
            let entry = &self.decls[id];
            if self.modules[entry.module].name.starts_with("std.")
                || !matches!(entry.decl.kind, DeclKind::Function { body: Some(_), .. })
            {
                continue;
            }
            let instance = entry.owner.map(|owner| self.current_specialization(owner));
            if self.is_declared(id, instance) == Some(false) {
                continue;
            }
            out.push(FnKey { decl: id, instance, args: Vec::new() });
        }
        out
    }

    fn is_open(&self, key: &FnKey) -> bool {
        let DeclKind::Function { params, .. } = &self.decls[key.decl].decl.kind else { return true };
        let owner_open = self.decls[key.decl].owner.is_some_and(|o| decl_params(&self.decls[o].decl).is_some());
        owner_open || params.iter().any(|p| p.comptime || is_type_param(p))
    }

    // ---------------------------------------------------------- summaries

    /// What a function does. A function being summarized, which calls
    /// itself, gives nothing: the recursion is reported on its own.
    fn summarize(&mut self, key: &FnKey) -> Rc<Summary> {
        match self.summaries.get(key) {
            Some(Some(s)) => return s.clone(),
            Some(None) => return Rc::default(),
            None => {}
        }
        // Specializations that never end: each call makes another one.
        if self.summaries.values().filter(|s| s.is_none()).count() > 200 {
            return Rc::default();
        }
        self.summaries.insert(key.clone(), None);
        let entry = self.decls[key.decl].decl.clone();
        let summary = match &entry.kind {
            DeclKind::Function { params, body, .. } => {
                let summary = match body {
                    Some(body) => self.walk_function(key, params, body),
                    None => self.external_summary(key, params, &entry),
                };
                Rc::new(summary)
            }
            _ => Rc::default(),
        };
        self.summaries.insert(key.clone(), Some(summary.clone()));
        summary
    }

    /// An external function: what it keeps, and what it calls back.
    fn external_summary(&mut self, key: &FnKey, params: &[ast::Param], entry: &ast::Decl) -> Summary {
        let mut summary = Summary::default();
        let module = self.decls[key.decl].module;
        for (annotation, span) in &entry.qualifiers.annotations {
            match annotation {
                Annotation::Keeps(names) => {
                    for name in names {
                        match params.iter().position(|p| p.name.name == name.name) {
                            Some(i) => {
                                self.refers_from(module, name.span, (module, params[i].name.span));
                                summary.stores.push((
                                    Origin { root: Root::Param(i), through: Vec::new() },
                                    Dest::Kept(self.name_of(key.decl), name.name.clone()),
                                ))
                            }
                            None => {
                                let message = format!("{} has no parameter {}", self.name_of(key.decl), name.name);
                                self.error(name.span, message);
                            }
                        }
                    }
                }
                Annotation::Calls(names) => {
                    for name in names {
                        if self.lookup_item(module, &name.name).is_none() {
                            self.undeclared_name(name.span, &name.name, None);
                            continue;
                        }
                        match self.called_back(module, name) {
                            Ok(id) => {
                                if let Some(place) = self.place_of(id) {
                                    self.refers_from(module, name.span, place);
                                }
                                let to = FnKey { decl: id, instance: None, args: Vec::new() };
                                summary.calls.push(Call { to, span: *span, critical: false });
                            }
                            Err(message) => self.error(name.span, message),
                        }
                    }
                }
                _ => {}
            }
        }
        summary
    }

    fn walk_function(&mut self, key: &FnKey, params: &[ast::Param], body: &Block) -> Summary {
        let info = self.signature_of(key.decl, key.instance, &key.args);
        let mut ctx = self.function_ctx(key.decl, key.instance);
        let returns = info.returns.clone();
        let mut walk = Walk {
            name: self.name_of(key.decl),
            params: params.iter().map(|p| p.name.name.clone()).collect(),
            returns: returns.clone(),
            scopes: vec![Scope::Block],
            locals: HashMap::new(),
            points: HashMap::new(),
            critical: 0,
            critical_depth: 0,
            block: 1,
            last: false,
            changed: false,
            summary: Summary::default(),
        };
        let mut scope = HashMap::new();
        for (i, (param, pinfo)) in params.iter().zip(&info.params).enumerate() {
            let name = param.name.name.clone();
            let ty = pinfo.ty.clone();
            if pinfo.comptime {
                let binding = self.param_binding(&name, &ty, pinfo.type_param, &key.args);
                scope.insert(name, binding);
                continue;
            }
            let span = param.name.span;
            walk.locals.insert(span, LocalInfo { name: name.clone(), depth: 0, scope: Scope::Block });
            if self.holds_pointer(&ty) {
                walk.points.insert(span, vec![Origin { root: Root::Param(i), through: Vec::new() }]);
            }
            let kind = LocalKind::Param;
            scope.insert(name, Binding::Local { ty, mutable: false, value: None, span, align: None, kind });
        }
        ctx.scopes.push(scope);
        ctx.returns = Some(returns.clone());
        if self.lacks_a_format {
            walk.last = true;
            if let DeclKind::Function { returns: written, .. } = &self.decls[key.decl].decl.clone().kind {
                self.note_format(&mut walk, &returns, written.span);
            }
            for (param, pinfo) in params.iter().zip(&info.params).filter(|(_, p)| !p.comptime) {
                self.note_format(&mut walk, &pinfo.ty, param.ty.span);
            }
            walk.last = false;
        }
        // Code left out of an example may return any of its pointers.
        let elided = matches!(&body.items[..], [Stmt { kind: StmtKind::Elided, .. }]);
        if elided && !returns.is_unknown() && self.holds_pointer(&returns) {
            for (i, p) in info.params.iter().enumerate() {
                if !p.type_param && !p.comptime && self.holds_pointer(&p.ty) {
                    for root in [Root::Param(i), Root::Held(i, 1)] {
                        walk.summary.returns.push(Origin { root, through: Vec::new() });
                    }
                }
            }
        }
        self.in_ctx(ctx, |c| c.walk_to_the_end(&mut walk, |c, w| c.walk_block(w, body, Scope::Block)));
        walk.summary
    }

    /// Walks a body until what its locals point to settles, then once more
    /// to report.
    fn walk_to_the_end(&mut self, w: &mut Walk, body: impl Fn(&mut Self, &mut Walk)) {
        let flow = std::mem::take(&mut self.flow);
        loop {
            w.changed = false;
            body(self, w);
            if !w.changed {
                break;
            }
        }
        w.last = true;
        body(self, w);
        self.flow = flow;
    }

    /// Whether values of a type can hold a pointer or a slice.
    fn holds_pointer(&mut self, ty: &Ty) -> bool {
        fn search(c: &mut Checker, ty: &Ty, seen: &mut HashSet<usize>) -> bool {
            match ty {
                Ty::Pointer(_) | Ty::Slice(_) | Ty::Str | Ty::Unknown | Ty::Param(_) => true,
                Ty::Array(of, _) => search(c, of, seen),
                Ty::Named(id) => {
                    matches!(c.types[*id].kind, TypeKind::Struct | TypeKind::Union)
                        && seen.insert(*id)
                        && c.members(*id).iter().any(|m| search(c, &m.ty, seen))
                }
                _ => false,
            }
        }
        search(self, ty, &mut HashSet::new())
    }

    // --------------------------------------------------------- statements

    fn walk_block(&mut self, w: &mut Walk, block: &Block, scope: Scope) {
        self.ctx.scopes.push(HashMap::new());
        w.scopes.push(scope);
        let outer = std::mem::replace(&mut w.block, w.scopes.len());
        for stmt in &block.items {
            self.walk_stmt(w, stmt);
        }
        w.block = outer;
        w.scopes.pop();
        self.ctx.scopes.pop();
    }

    /// Declares a local in the innermost scope, with what it points to.
    fn walk_local(&mut self, w: &mut Walk, name: &ast::Ident, ty: Ty, origins: Origins) {
        let depth = w.scopes.len();
        let scope = *w.scopes.last().unwrap_or(&Scope::Block);
        self.note_format(w, &ty, name.span);
        w.locals.insert(name.span, LocalInfo { name: name.name.clone(), depth, scope });
        if self.holds_pointer(&ty) {
            w.changed |= add(w.points.entry(name.span).or_default(), origins);
        }
        self.bind_local(name, ty, true, None, LocalKind::Local);
    }

    fn walk_stmt(&mut self, w: &mut Walk, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Decl(decl) => {
                let DeclKind::Var { ty, name, init } = &decl.kind else { return };
                let t = self.quietly(|c| c.resolve_type(ty));
                if decl.qualifiers.comptime {
                    let value = self.quietly(|c| c.comptime_init(init.as_ref(), &t));
                    self.bind_local(name, t, decl.qualifiers.mutable, Some(value), LocalKind::Local);
                    return;
                }
                self.note_format(w, &t, ty.span);
                let origins = init.as_ref().map(|i| self.walk_expr(w, i, Some(&t))).unwrap_or_default();
                self.walk_local(w, name, t, origins);
            }
            StmtKind::Expr(e) | StmtKind::Discard(e) | StmtKind::Fail(e) => {
                self.walk_expr(w, e, None);
            }
            StmtKind::Assign { target, .. } if self.quietly(|c| c.assign_comptime(stmt, target)).is_some() => {}
            StmtKind::Assign { target, op, value } => {
                let ty = self.ty_of(target, None);
                let origins = match *op {
                    AssignOp::Assign => self.walk_expr(w, value, Some(&ty)),
                    _ => {
                        let e = Expr { kind: ExprKind::Undefined, span: stmt.span };
                        match self.walk_operator(w, &e, super::eval::compound(*op), target, value, None) {
                            Some(origins) => origins,
                            None => self.walk_expr(w, value, Some(&ty)),
                        }
                    }
                };
                let Some(base) = self.walk_place(w, target) else { return };
                let bits = self.is_part_of_a_byte(target);
                let what = if *op != AssignOp::Assign || bits { Use::ReadWrite } else { Use::Write };
                let aligned = self.is_aligned(target, &ty);
                self.record(w, &base, what, &ty, aligned, target.span, stmt.span);
                if w.last && self.reads_register(target) {
                    effect(w, Effect::Register);
                }
                if self.holds_pointer(&ty) {
                    self.walk_store(w, base, origins, value.span);
                }
            }
            StmtKind::If { condition, then, otherwise } => {
                self.walk_expr(w, condition, Some(&Ty::Bool));
                self.walk_block(w, then, Scope::Block);
                if let Some(otherwise) = otherwise {
                    self.walk_stmt(w, otherwise);
                }
            }
            StmtKind::ComptimeIf { condition, then, otherwise } => {
                let taken = self.quietly(|c| c.comptime_eval(condition, Some(&Ty::Bool), ""));
                if taken != Const::Bool(false) {
                    self.walk_block(w, then, Scope::Block);
                }
                if taken != Const::Bool(true)
                    && let Some(otherwise) = otherwise
                {
                    self.walk_stmt(w, otherwise);
                }
            }
            StmtKind::While { condition, body, .. } => {
                self.walk_expr(w, condition, Some(&Ty::Bool));
                self.walk_block(w, body, Scope::Iteration);
            }
            StmtKind::Loop { body, .. } => self.walk_block(w, body, Scope::Iteration),
            StmtKind::Block(block) => self.walk_block(w, block, Scope::Block),
            StmtKind::Critical(block) => {
                if w.critical == 0 {
                    w.critical_depth = w.scopes.len() + 1;
                }
                w.critical += 1;
                self.walk_block(w, block, Scope::Block);
                w.critical -= 1;
                if w.critical == 0 {
                    w.critical_depth = 0;
                }
            }
            StmtKind::For(f) => self.walk_for(w, f),
            StmtKind::Match(m) => {
                self.walk_match(w, m, None);
            }
            StmtKind::Return(value) => {
                if let Some(value) = value {
                    self.walk_return(w, value);
                }
            }
            StmtKind::Defer { body, .. } => self.walk_stmt(w, body),
            StmtKind::Break(_) | StmtKind::Continue(_) | StmtKind::Elided => {}
        }
    }

    fn walk_for(&mut self, w: &mut Walk, f: &ast::For) {
        let declared = self.quietly(|c| c.resolve_type(&f.element.0));
        if f.comptime {
            let elements = match self.quietly(|c| c.comptime_eval(&f.source, None, "")) {
                Const::List(items) => (*items).clone(),
                _ => vec![Const::Unknown],
            };
            for (i, element) in elements.into_iter().enumerate() {
                self.ctx.scopes.push(HashMap::new());
                if let Some((ty, name)) = &f.index {
                    let t = self.quietly(|c| c.resolve_type(ty));
                    self.bind_local(name, t, false, Some(Const::Int(i as i128)), LocalKind::LoopVar);
                }
                match element {
                    Const::Type(t) => {
                        let scope = self.ctx.scopes.last_mut().unwrap();
                        scope.insert(f.element.1.name.clone(), Binding::TypeParam(t));
                    }
                    value => self.bind_local(&f.element.1, declared.clone(), false, Some(value), LocalKind::LoopVar),
                }
                self.walk_block(w, &f.body, Scope::Iteration);
                self.ctx.scopes.pop();
            }
            return;
        }
        let origins = match &f.range_end {
            Some(end) => {
                self.walk_expr(w, &f.source, Some(&declared));
                self.walk_expr(w, end, Some(&declared));
                Vec::new()
            }
            None => {
                match (self.ty_of(&f.source, None), &declared) {
                    (Ty::Array(of, _), Ty::Pointer(p)) if same(&of, &p.to) => {
                        self.walk_borrow(w, &f.source, p.access.writes(), f.source.span)
                    }
                    // The elements themselves, or pointers to them.
                    (Ty::Slice(s), declared) => {
                        let origins = self.walk_expr(w, &f.source, None);
                        let by_pointer = matches!(declared, Ty::Pointer(p) if same(&s.to, &p.to));
                        if by_pointer { origins } else { self.loaded(w, origins) }
                    }
                    _ => self.walk_expr(w, &f.source, None),
                }
            }
        };
        self.ctx.scopes.push(HashMap::new());
        w.scopes.push(Scope::Iteration);
        if let Some((ty, name)) = &f.index {
            let t = self.quietly(|c| c.resolve_type(ty));
            self.walk_local(w, name, t, Vec::new());
        }
        self.walk_local(w, &f.element.1, declared, origins);
        self.walk_block(w, &f.body, Scope::Iteration);
        w.scopes.pop();
        self.ctx.scopes.pop();
    }

    fn walk_match(&mut self, w: &mut Walk, m: &Match, expected: Option<&Ty>) -> Origins {
        let mut result = Vec::new();
        let taken = if m.comptime { self.quietly(|c| c.comptime_arm(m)) } else { None };
        let scrutinee = self.walk_expr(w, &m.scrutinee, None);
        for (index, arm) in m.arms.iter().enumerate() {
            if taken.is_some_and(|t| t != index) {
                continue;
            }
            self.ctx.scopes.push(HashMap::new());
            w.scopes.push(Scope::Block);
            for pattern in &arm.patterns {
                if let Pattern::Binding { ty, name, .. } = pattern {
                    let t = self.quietly(|c| c.resolve_type(ty));
                    // A pointer binding points into the value matched; a
                    // payload that is a pointer is copied.
                    let mut origins = scrutinee.clone();
                    if let Ty::Pointer(p) = &t
                        && !self.payload_is_pointer(pattern)
                    {
                        // One without a name is kept for the match.
                        let outer = std::mem::replace(&mut w.block, w.scopes.len());
                        origins = self.walk_borrow(w, &m.scrutinee, p.access.writes(), m.scrutinee.span);
                        w.block = outer;
                    }
                    self.walk_local(w, name, t, origins);
                }
            }
            match &arm.body {
                ArmBody::Expr(e) => {
                    let origins = self.walk_expr(w, e, expected);
                    add(&mut result, origins);
                }
                ArmBody::Block(block) => self.walk_block(w, block, Scope::Block),
                ArmBody::Fail(e) => {
                    self.walk_expr(w, e, None);
                }
                ArmBody::Return(Some(value)) => self.walk_return(w, value),
                ArmBody::Return(None) | ArmBody::Break(_) | ArmBody::Continue(_) => {}
            }
            w.scopes.pop();
            self.ctx.scopes.pop();
        }
        result
    }

    fn payload_is_pointer(&mut self, pattern: &Pattern) -> bool {
        let Pattern::Binding { member, .. } = pattern else { return false };
        matches!(self.val_of(member), Val::Builtin(Builtin::UnionMember { payload: Ty::Pointer(_), .. }))
    }

    /// A returned pointer outlives every local.
    fn walk_return(&mut self, w: &mut Walk, value: &Expr) {
        let returns = w.returns.clone();
        let origins = self.walk_expr(w, value, Some(&returns));
        if !w.last || !self.holds_pointer(&returns) {
            return;
        }
        for origin in origins {
            match origin.root {
                Root::Local(span) => {
                    let Some(local) = w.locals.get(&span) else { continue };
                    let message = if origin.through.is_empty() {
                        format!("{} ends with {}, and the pointer returned outlives it", local.name, w.name)
                    } else {
                        let through = chain(&origin.through);
                        format!("the result points into {}, a local of {}{through}", local.name, w.name)
                    };
                    self.error(value.span, message);
                }
                Root::Param(_) | Root::Held(..) | Root::Global(_) | Root::Static => {
                    add(&mut w.summary.returns, vec![origin]);
                }
                Root::Shared(id, _) => {
                    let what = self.shared_name(id);
                    let through = chain(&origin.through);
                    self.error(value.span, format!("the result points into {what}, which is shared{through}"));
                }
            }
        }
    }

    fn shared_name(&self, id: Option<DeclId>) -> String {
        id.map_or("what a shared pointer points to".into(), |id| self.name_of(id))
    }

    // ----------------------------------------------------- places and uses

    /// The global a name or a module path names.
    pub fn global_named(&mut self, e: &Expr) -> Option<DeclId> {
        let item = match &e.kind {
            ExprKind::Name(name) if self.lookup_binding(name).is_none() => self.lookup_item(self.ctx.module, name),
            ExprKind::Member(base, member) if path_of(base).is_some() => match self.val_of(base) {
                Val::Module(ModRef::Known(m)) => self.items[m].get(&member.name).copied(),
                _ => None,
            },
            _ => None,
        };
        match item {
            Some(Item::Decl(id)) if matches!(self.decls[id].decl.kind, DeclKind::Var { .. }) => Some(id),
            _ => None,
        }
    }

    /// Where an expression lives, when it is a place. Walks what it takes to
    /// reach it: indices and pointers.
    fn walk_place(&mut self, w: &mut Walk, e: &Expr) -> Option<Base> {
        if let Some(id) = self.global_named(e) {
            let comptime = self.decls[id].decl.qualifiers.comptime;
            return Some(if comptime { Base::Static } else { Base::Global(id) });
        }
        let through = |c: &mut Self, w: &mut Walk, pointer: &Expr| {
            let shared = matches!(c.ty_of(pointer, None), Ty::Pointer(p) | Ty::Slice(p) if p.shared);
            Some(Base::Through { origins: c.walk_expr(w, pointer, None), shared })
        };
        match &e.kind {
            ExprKind::Paren(inner) => self.walk_place(w, inner),
            ExprKind::Name(name) => match self.lookup_binding(name)? {
                Binding::Local { value: None, span, .. } => Some(Base::Local(*span)),
                Binding::Local { .. } | Binding::ConstParam(..) => Some(Base::Static),
                Binding::TypeParam(_) => None,
            },
            ExprKind::Unary(UnaryOp::Deref, pointer) => through(self, w, pointer),
            ExprKind::Member(base, _) | ExprKind::NamedMember(base, _) => {
                if matches!(self.val_of(base), Val::Type(_) | Val::Module(_) | Val::Generic(_)) {
                    return None;
                }
                match self.ty_of(base, None) {
                    Ty::Pointer(_) | Ty::Slice(_) | Ty::Str => through(self, w, base),
                    _ => self.walk_place(w, base),
                }
            }
            ExprKind::Index(base, index) => {
                let integer = self.index_type(index);
                self.walk_expr(w, index, Some(&integer));
                match self.ty_of(base, None) {
                    Ty::Pointer(_) | Ty::Slice(_) | Ty::Str => through(self, w, base),
                    _ => self.walk_place(w, base),
                }
            }
            _ => None,
        }
    }

    /// Whether a place is bits inside a byte or a word, which a write reads
    /// first.
    fn is_part_of_a_byte(&mut self, e: &Expr) -> bool {
        let mut e = e;
        loop {
            match &e.kind {
                ExprKind::Paren(inner) | ExprKind::Index(inner, _) => e = inner,
                ExprKind::Member(base, member) => {
                    let ty = match self.ty_of(base, None) {
                        Ty::Pointer(p) => p.to.clone(),
                        t => t,
                    };
                    let Ty::Named(id) = ty else { return false };
                    if self.types[id].kind == TypeKind::Struct {
                        if self.types[id].backing.is_some() {
                            return true;
                        }
                        let i = self.members(id).iter().position(|m| m.name.as_deref() == Some(&member.name));
                        let layout = self.type_layout(id);
                        if let Some((offset, width)) = i.and_then(|i| layout.fields.get(i))
                            && (offset % 8 != 0 || width % 8 != 0)
                        {
                            return true;
                        }
                    }
                    e = base;
                }
                _ => return false,
            }
        }
    }

    /// Whether the target reads or writes a value in one instruction.
    pub fn is_single(&mut self, ty: &Ty) -> bool {
        if ty.is_unknown() {
            return true;
        }
        let register = matches!(ty, Ty::Named(id) if self.types[*id].backing.is_some()
            && self.types[*id].kind == TypeKind::Struct);
        if self.is_blob(ty) && !register {
            return false;
        }
        self.layout(ty).is_none_or(|l| l.size <= super::ty::pointer_bytes() && l.size.is_power_of_two())
    }

    /// Whether a place is aligned as one access to it needs.
    fn is_aligned(&mut self, e: &Expr, ty: &Ty) -> bool {
        let needed = self.align_of(ty);
        needed == 1 || self.place_align(e) >= needed
    }

    /// Records the use of a place, and checks one through a shared pointer,
    /// whose variable is not known.
    #[allow(clippy::too_many_arguments)]
    fn record(&mut self, w: &mut Walk, base: &Base, what: Use, ty: &Ty, aligned: bool, span: Span, whole: Span) {
        let single = aligned && self.is_single(ty) && what != Use::ReadWrite;
        let span = if what == Use::ReadWrite { whole } else { span };
        self.record_use(w, base, what, single, span);
    }

    fn record_several(&mut self, w: &mut Walk, base: &Base, what: Use, span: Span) {
        self.record_use(w, base, what, false, span);
    }

    fn record_use(&mut self, w: &mut Walk, base: &Base, what: Use, single: bool, span: Span) {
        if !w.last {
            return;
        }
        if matches!(what, Use::Write | Use::ReadWrite) {
            match base {
                Base::Global(id) => effect(w, Effect::Writes(*id)),
                Base::Through { origins, .. } => writes_globals(w, origins),
                _ => {}
            }
        }
        match base {
            Base::Global(id) => {
                let critical = w.critical > 0;
                w.summary.uses.push(GlobalUse { global: *id, span, what, single, critical });
            }
            Base::Through { shared: true, .. } if !single && w.critical == 0 => {
                let what = match what {
                    Use::ReadWrite => "a read-modify-write",
                    Use::Write => "a write of several accesses",
                    _ => "a read of several accesses",
                };
                self.error(span, format!("{what} through a shared pointer needs critical"));
            }
            _ => {}
        }
    }

    /// What `&e`, or the slice of an array, points into.
    fn walk_address(&mut self, w: &mut Walk, e: &Expr) -> Origins {
        let one = |root| vec![Origin { root, through: Vec::new() }];
        match self.walk_place(w, e) {
            Some(Base::Local(span)) => one(Root::Local(span)),
            Some(Base::Global(id)) => {
                if w.last {
                    let critical = w.critical > 0;
                    let use_ = GlobalUse { global: id, span: e.span, what: Use::Address, single: true, critical };
                    w.summary.uses.push(use_);
                }
                one(Root::Global(id))
            }
            Some(Base::Through { origins, .. }) => origins,
            Some(Base::Static) => self.walk_static(e),
            None => self.walk_unnamed(w, e, None),
        }
    }

    /// What points into a comptime value.
    fn walk_static(&mut self, e: &Expr) -> Origins {
        let to = self.ty_of(e, None);
        self.static_memory(&Ty::pointer(to, super::ty::Access::In))
    }

    /// What points into a value without a name, such as what a call returns:
    /// the compiler keeps it until the end of the block, as a local.
    fn walk_unnamed(&mut self, w: &mut Walk, e: &Expr, expected: Option<&Ty>) -> Origins {
        let origins = self.walk_expr(w, e, expected);
        let ty = self.ty_of(e, expected);
        if ty.is_unknown() || !matches!(self.val_of(e), Val::Value(_)) {
            return origins;
        }
        let depth = w.block;
        let scope = depth.checked_sub(1).and_then(|i| w.scopes.get(i)).copied().unwrap_or(Scope::Block);
        w.locals.insert(e.span, LocalInfo { name: "a value without a name".into(), depth, scope });
        if self.holds_pointer(&ty) {
            w.changed |= add(w.points.entry(e.span).or_default(), origins);
        }
        vec![Origin { root: Root::Local(e.span), through: Vec::new() }]
    }

    /// Whether an array that becomes a slice only to be read is known: it is
    /// in read-only memory.
    fn is_static(&mut self, e: &Expr, array: &Ty, expected: Option<&Ty>) -> bool {
        !writes(expected) && matches!(self.quietly(|c| c.fold(e, Some(array))), Const::List(_))
    }

    /// A place used through an ordinary pointer or a slice that the program
    /// does not write as `&`: a function called on it, a slice of it. Shared
    /// data is used during all of that, so this counts as one use of several
    /// accesses, and what points into it does not outlive it.
    fn walk_borrow(&mut self, w: &mut Walk, e: &Expr, writes: bool, span: Span) -> Origins {
        let what = if writes { Use::ReadWrite } else { Use::Read };
        match self.walk_place(w, e) {
            Some(Base::Local(span)) => vec![Origin { root: Root::Local(span), through: Vec::new() }],
            Some(Base::Global(id)) if !self.decls[id].decl.qualifiers.shared => {
                let critical = w.critical > 0;
                if w.last {
                    let what = if writes { Use::Address } else { Use::Read };
                    w.summary.uses.push(GlobalUse { global: id, span, what, single: true, critical });
                }
                vec![Origin { root: Root::Global(id), through: Vec::new() }]
            }
            Some(Base::Global(id)) => {
                self.record_several(w, &Base::Global(id), what, span);
                vec![Origin { root: Root::Shared(Some(id), w.critical_depth), through: Vec::new() }]
            }
            Some(base @ Base::Through { shared: true, .. }) => {
                self.record_several(w, &base, what, span);
                vec![Origin { root: Root::Shared(None, w.critical_depth), through: Vec::new() }]
            }
            Some(Base::Through { origins, .. }) => origins,
            Some(Base::Static) => self.walk_static(e),
            None => self.walk_unnamed(w, e, None),
        }
    }

    /// Checks that pointers stored in a place do not outlive what they point
    /// to, and remembers them.
    fn walk_store(&mut self, w: &mut Walk, base: Base, origins: Origins, span: Span) {
        match base {
            Base::Local(variable) => self.store_in_local(w, variable, origins, span),
            Base::Global(id) => self.store_in(w, Dest::Global(id), origins, span),
            Base::Static => {}
            Base::Through { origins: into, .. } => {
                if into.is_empty() {
                    self.store_in(w, Dest::Static, origins.clone(), span);
                }
                for dest in into {
                    // Followed pointer by pointer, what is reached can be of
                    // a type that holds none.
                    let holds = match dest.root {
                        Root::Local(variable) => w.points.contains_key(&variable),
                        Root::Global(id) => {
                            let ty = self.global_type(id);
                            self.holds_pointer(&ty)
                        }
                        _ => true,
                    };
                    if !holds {
                        continue;
                    }
                    match dest.root {
                        Root::Local(variable) => self.store_in_local(w, variable, origins.clone(), span),
                        Root::Global(id) => self.store_in(w, Dest::Global(id), origins.clone(), span),
                        Root::Param(j) => self.store_in(w, Dest::Param(j), origins.clone(), span),
                        Root::Held(j, n) => self.store_in(w, Dest::Held(j, n), origins.clone(), span),
                        Root::Shared(Some(id), _) => self.store_in(w, Dest::Global(id), origins.clone(), span),
                        Root::Shared(None, _) | Root::Static => self.store_in(w, Dest::Static, origins.clone(), span),
                    }
                }
            }
        }
    }

    /// The lexical rule: a variable points to locals of its own scope or of
    /// an enclosing one.
    fn store_in_local(&mut self, w: &mut Walk, variable: Span, origins: Origins, span: Span) {
        let Some(LocalInfo { name, depth, .. }) = w.locals.get(&variable) else { return };
        let (name, depth) = (name.clone(), *depth);
        if w.last {
            for origin in &origins {
                if let Root::Shared(id, section) = origin.root
                    && depth < section
                {
                    let (what, through) = (self.shared_name(id), chain(&origin.through));
                    self.error(
                        span,
                        format!("{what} is shared, and {name} lives longer than the critical section{through}"),
                    );
                }
                if let Root::Local(x) = &origin.root
                    && let Some(local) = w.locals.get(x)
                    && local.depth > depth
                {
                    let through = chain(&origin.through);
                    let message = match local.scope {
                        Scope::Iteration => {
                            format!("{} ends with each iteration, and {name} lives longer{through}", local.name)
                        }
                        Scope::Block => {
                            format!("{} ends with this block, and {name} lives longer{through}", local.name)
                        }
                    };
                    self.error(span, message);
                }
            }
        }
        w.changed |= add(w.points.entry(variable).or_default(), origins);
    }

    /// Stores into memory that outlives the function: no local may be
    /// reached from it.
    fn store_in(&mut self, w: &mut Walk, dest: Dest, origins: Origins, span: Span) {
        if !w.last {
            return;
        }
        for origin in origins {
            match origin.root {
                Root::Local(x) => {
                    let Some(local) = w.locals.get(&x) else { continue };
                    let through = chain(&origin.through);
                    let local = local.name.clone();
                    let message = match &dest {
                        Dest::Static => format!("{local} would be stored in static memory{through}"),
                        Dest::Global(id) => {
                            format!("{local} would be stored in {}, a global{through}", self.name_of(*id))
                        }
                        Dest::Param(j) | Dest::Held(j, _) => format!(
                            "{local} would be stored through {}, which outlives {}{through}",
                            w.params.get(*j).cloned().unwrap_or_default(),
                            w.name
                        ),
                        Dest::Kept(f, param) => {
                            format!("{f} keeps {param}, and {local} ends with {}{through}", w.name)
                        }
                    };
                    self.error(span, message);
                }
                Root::Param(i) | Root::Held(i, _) => {
                    let known = |(o, d): &(Origin, Dest)| o.root == origin.root && *d == dest;
                    if dest != Dest::Param(i) && !w.summary.stores.iter().any(known) {
                        w.summary.stores.push((origin, dest.clone()));
                    }
                }
                Root::Global(_) | Root::Static => {}
                Root::Shared(id, _) => {
                    let (what, through) = (self.shared_name(id), chain(&origin.through));
                    self.error(span, format!("{what} is shared: an ordinary pointer into it cannot be kept{through}"));
                }
            }
        }
    }

    // -------------------------------------------------------- expressions

    /// Walks an expression; returns what its value points into, when it
    /// holds a pointer.
    fn walk_expr(&mut self, w: &mut Walk, e: &Expr, expected: Option<&Ty>) -> Origins {
        if self.lacks_a_format {
            if self.runs_nothing(e, expected) {
                return Vec::new();
            }
            if w.last && !matches!(e.kind, ExprKind::Comptime(_)) {
                let ty = self.ty_of(e, expected);
                self.note_format(w, &ty, e.span);
            }
        }
        // An array converts to a slice of its elements.
        if matches!(expected, Some(Ty::Slice(_)))
            && !matches!(e.kind, ExprKind::Undefined)
            && let array @ Ty::Array(..) = self.ty_of(e, expected)
        {
            if self.is_static(e, &array, expected) {
                return Vec::new();
            }
            return match e.kind {
                ExprKind::ArrayLiteral(_) | ExprKind::Repeat(..) => self.walk_unnamed(w, e, Some(&array)),
                _ => self.walk_borrow(w, e, writes(expected), e.span),
            };
        }
        match &e.kind {
            ExprKind::Paren(inner) | ExprKind::Try(inner) => self.walk_expr(w, inner, expected),
            ExprKind::Unary(UnaryOp::AddressOf, inner) => self.walk_address(w, inner),
            ExprKind::Name(_)
            | ExprKind::Member(..)
            | ExprKind::NamedMember(..)
            | ExprKind::Index(..)
            | ExprKind::Unary(UnaryOp::Deref, _) => self.walk_read(w, e),
            // Computed at compile time.
            _ if self.taken_literal(e, expected).is_some() => Vec::new(),
            ExprKind::Unary(op, inner) => {
                if *op == UnaryOp::Negate
                    && let ty = self.ty_of(inner, expected)
                    && let Some(operator) = self.declared_negation(&ty)
                {
                    let operands = std::slice::from_ref(&**inner);
                    return self.walk_function_call(w, e, operator.decl, Some(operator.of), None, operands);
                }
                self.walk_expr(w, inner, expected);
                Vec::new()
            }
            ExprKind::Binary(op, l, r) => {
                if let Some(origins) = self.walk_operator(w, e, *op, l, r, expected) {
                    return origins;
                }
                self.walk_expr(w, l, None);
                self.walk_expr(w, r, None);
                Vec::new()
            }
            ExprKind::Call(callee, args) => self.walk_call(w, e, callee, args),
            ExprKind::Slice(base, low, high) => {
                for bound in [low, high].into_iter().flatten() {
                    let integer = self.index_type(bound);
                    self.walk_expr(w, bound, Some(&integer));
                }
                match self.ty_of(base, None) {
                    Ty::Array(..) => self.walk_borrow(w, base, writes(expected), e.span),
                    _ => self.walk_expr(w, base, None),
                }
            }
            ExprKind::StructLiteral { ty, base, entries, .. } => {
                let mut origins = Vec::new();
                let id = match self.val_of(ty) {
                    Val::Type(Ty::Named(id)) => Some(id),
                    _ => None,
                };
                if let Some(base) = base {
                    origins = self.walk_expr(w, base, None);
                }
                let members = id.map(|id| self.members(id)).unwrap_or_default();
                for entry in entries {
                    for index in &entry.indices {
                        let integer = self.index_type(index);
                        self.walk_expr(w, index, Some(&integer));
                    }
                    let mut field =
                        members.iter().find(|m| m.name.as_deref() == Some(&entry.field.name)).map(|m| m.ty.clone());
                    for _ in &entry.indices {
                        field = match field {
                            Some(Ty::Array(of, _)) => Some((*of).clone()),
                            _ => None,
                        };
                    }
                    let value = self.walk_expr(w, &entry.value, field.as_ref());
                    if field.is_none_or(|t| self.holds_pointer(&t)) {
                        add(&mut origins, value);
                    }
                }
                origins
            }
            ExprKind::ArrayLiteral(elements) => {
                let of = match expected {
                    Some(Ty::Array(of, _)) => Some((**of).clone()),
                    Some(Ty::Slice(p)) => Some(p.to.clone()),
                    _ => None,
                };
                let mut origins = Vec::new();
                for element in elements {
                    let value = self.walk_expr(w, element, of.as_ref());
                    add(&mut origins, value);
                }
                origins
            }
            ExprKind::Repeat(element, _) => {
                let of = match expected {
                    Some(Ty::Array(of, _)) => Some((**of).clone()),
                    _ => None,
                };
                self.walk_expr(w, element, of.as_ref())
            }
            ExprKind::Catch { expr, binding, handler } => {
                let mut origins = self.walk_expr(w, expr, expected);
                self.ctx.scopes.push(HashMap::new());
                w.scopes.push(Scope::Block);
                if let Some(binding) = binding {
                    self.walk_local(w, binding, Ty::Unknown, Vec::new());
                }
                match &**handler {
                    CatchHandler::Value(value) => {
                        let value = self.walk_expr(w, value, expected);
                        add(&mut origins, value);
                    }
                    CatchHandler::Block(block) => self.walk_block(w, block, Scope::Block),
                    CatchHandler::Match(m) => {
                        let value = self.walk_match(w, m, expected);
                        add(&mut origins, value);
                    }
                }
                w.scopes.pop();
                self.ctx.scopes.pop();
                origins
            }
            ExprKind::If { condition, then, otherwise } => {
                self.walk_expr(w, condition, Some(&Ty::Bool));
                let mut origins = self.walk_expr(w, then, expected);
                let other = self.walk_expr(w, otherwise, expected);
                add(&mut origins, other);
                origins
            }
            ExprKind::Match(m) => self.walk_match(w, m, expected),
            ExprKind::Format(pieces) => {
                for piece in pieces {
                    if let FormatPiece::Placeholder { expr, .. } = piece {
                        self.walk_expr(w, expr, None);
                    }
                }
                Vec::new()
            }
            // Evaluated at compile time, or literals.
            ExprKind::Comptime(_) => {
                let ty = self.ty_of(e, expected);
                self.static_memory(&ty)
            }
            _ => Vec::new(),
        }
    }

    /// Reads a place, or names a type, a function or a constant.
    fn walk_read(&mut self, w: &mut Walk, e: &Expr) -> Origins {
        if let ExprKind::Member(base, member) = &e.kind {
            let parts = matches!(member.name.as_str(), "length" | "pointer");
            match self.ty_of(base, None) {
                // An array's length is part of its type.
                Ty::Array(..) if parts => return Vec::new(),
                Ty::Slice(_) | Ty::Str if parts => {
                    let origins = self.walk_expr(w, base, None);
                    return if member.name == "pointer" { origins } else { Vec::new() };
                }
                _ => {}
            }
        }
        let Some(base) = self.walk_place(w, e) else {
            // A field of a value that is not stored.
            if let ExprKind::Member(inner, _) | ExprKind::Index(inner, _) = &e.kind
                && matches!(self.val_of(inner), Val::Value(_))
            {
                return self.walk_expr(w, inner, None);
            }
            return Vec::new();
        };
        if w.last && self.reads_register(e) {
            effect(w, Effect::Register);
        }
        let ty = self.ty_of(e, None);
        let aligned = self.is_aligned(e, &ty);
        self.record(w, &base, Use::Read, &ty, aligned, e.span, e.span);
        if !self.holds_pointer(&ty) {
            return Vec::new();
        }
        match base {
            Base::Local(span) => w.points.get(&span).cloned().unwrap_or_default(),
            Base::Through { origins, .. } => {
                let mut origins = self.loaded(w, origins);
                if !self.reaches_pointers(&ty) {
                    origins.retain(|o| o.root != Root::Static);
                }
                origins
            }
            // A global holds pointers to static memory only.
            Base::Global(_) | Base::Static => self.static_memory(&ty),
        }
    }

    fn walk_call(&mut self, w: &mut Walk, e: &Expr, callee: &Expr, args: &[Expr]) -> Origins {
        if self.std_path(callee).is_some_and(|p| p == ["std", "io", "stdout", "print"]) {
            for arg in args {
                self.walk_expr(w, arg, None);
            }
            if let Some(Item::Decl(hook)) = self.items[self.root].get("stdout_write").copied() {
                let to = FnKey { decl: hook, instance: None, args: Vec::new() };
                self.record_call(w, to, e.span);
            }
            return Vec::new();
        }
        let (val, args) = self.callee_of(callee, args);
        match val {
            Val::Func { decl, instance, receiver } => {
                let base = match &callee.kind {
                    ExprKind::Member(base, _) if receiver => Some(&**base),
                    _ => None,
                };
                self.walk_function_call(w, e, decl, instance, base, args)
            }
            Val::Builtin(Builtin::Assert) => {
                let before = w.summary.calls.len();
                for arg in args {
                    self.walk_expr(w, arg, Some(&Ty::Bool));
                }
                for call in &w.summary.calls[before..] {
                    self.check_condition_call(&call.to, e.span);
                }
                Vec::new()
            }
            Val::Builtin(builtin) => {
                if let Builtin::Arch(name) | Builtin::Aarch64(name) = builtin {
                    effect(w, Effect::Instruction(name));
                }
                if let ExprKind::Member(base, _) = &callee.kind {
                    match builtin {
                        // A view of the string itself.
                        Builtin::Text => {
                            let base = self.through_pointer(base);
                            return self.walk_borrow(w, &base, false, e.span);
                        }
                        Builtin::Equals(ref of) => {
                            self.walk_equality(w, BinaryOp::Eq, of, e.span);
                            self.walk_expr(w, base, None);
                            for arg in args {
                                self.walk_expr(w, arg, Some(&Ty::slice(Ty::Unknown, super::ty::Access::In)));
                            }
                            return Vec::new();
                        }
                        // It keeps the lifetime of the pointer.
                        Builtin::SliceInit(_) => {
                            let mut origins = Vec::new();
                            for (i, arg) in args.iter().enumerate() {
                                let value = self.walk_expr(w, arg, None);
                                if i == 0 {
                                    origins = value;
                                }
                            }
                            return origins;
                        }
                        _ => {}
                    }
                }
                let target = match &builtin {
                    Builtin::From(t) | Builtin::Literal(t) => Some(t.clone()),
                    Builtin::UnionMember { payload, .. } => Some(payload.clone()),
                    _ => None,
                };
                let mut origins = match (&builtin, args.first().map(|arg| self.ty_of(arg, None))) {
                    // From an address.
                    (Builtin::From(to), Some(from)) if !self.holds_pointer(&from) => self.static_memory(to),
                    _ => Vec::new(),
                };
                for (i, arg) in args.iter().enumerate() {
                    // `T[].from(array)` views the array.
                    let of = match (&target, self.ty_of(arg, None)) {
                        (Some(t @ Ty::Slice(_)), Ty::Array(..)) => Some(t.clone()),
                        (Some(Ty::Str), Ty::Array(of, _)) => Some(Ty::slice((*of).clone(), super::ty::Access::In)),
                        (Some(t), _) if matches!(builtin, Builtin::UnionMember { .. }) => Some(t.clone()),
                        _ => None,
                    };
                    let value = self.walk_expr(w, arg, of.as_ref());
                    if i == 0 && matches!(builtin, Builtin::Atomic(f) if f != "load") {
                        writes_globals(w, &value);
                    }
                    add(&mut origins, value);
                }
                if target.is_some_and(|t| self.holds_pointer(&t)) { origins } else { Vec::new() }
            }
            Val::Value(_) | Val::Const(..) => {
                // A function value: known, or one of a table's.
                let functions = self.candidates(callee);
                if functions.len() != 1 {
                    self.walk_expr(w, callee, None);
                }
                let mut origins = Vec::new();
                for function in &functions {
                    if let Const::Function(decl, instance) = function {
                        let value = self.walk_function_call(w, e, *decl, *instance, None, args);
                        add(&mut origins, value);
                    }
                }
                if functions.is_empty() {
                    for arg in args {
                        self.walk_expr(w, arg, None);
                    }
                }
                origins
            }
            _ => {
                for arg in args {
                    self.walk_expr(w, arg, None);
                }
                if let ExprKind::Member(base, _) = &callee.kind
                    && matches!(self.val_of(base), Val::Value(_))
                {
                    self.walk_address(w, base);
                }
                Vec::new()
            }
        }
    }

    /// The values an expression can have, when it goes through a comptime
    /// table with an index known only at runtime.
    pub fn candidates(&mut self, e: &Expr) -> Vec<Const> {
        let value = self.quietly(|c| c.fold(e, None));
        if value != Const::Unknown {
            return vec![value];
        }
        match &e.kind {
            ExprKind::Paren(inner) | ExprKind::Unary(UnaryOp::Deref | UnaryOp::AddressOf, inner) => {
                self.candidates(inner)
            }
            // An element of a comptime table, kept in a local.
            ExprKind::Name(name) => match self.lookup_binding(name) {
                Some(Binding::Local { span, .. }) => self.known_functions.get(span).cloned().unwrap_or_default(),
                _ => Vec::new(),
            },
            ExprKind::Slice(table, ..) => self.candidates(table),
            ExprKind::Index(table, _) => self
                .candidates(table)
                .iter()
                .flat_map(|t| if let Const::List(items) = t { (**items).clone() } else { Vec::new() })
                .collect(),
            ExprKind::Member(base, member) => {
                let mut out = Vec::new();
                for value in self.candidates(base) {
                    if let Const::Struct(id, fields) = value
                        && let Some(i) = self.members(id).iter().position(|m| m.name.as_deref() == Some(&member.name))
                    {
                        out.push(fields[i].clone());
                    }
                }
                out
            }
            _ => Vec::new(),
        }
    }

    /// Remembers what an immutable local that holds functions can be: one of
    /// these values.
    pub fn keep_functions(&mut self, name: &ast::Ident, values: Vec<Const>) {
        if values.is_empty() {
            return;
        }
        let known = self.known_functions.entry(name.span).or_default();
        for value in values {
            if !known.contains(&value) {
                known.push(value);
            }
        }
    }

    pub fn holds_function(&mut self, ty: &Ty) -> bool {
        match ty {
            Ty::Function(_) => true,
            Ty::Pointer(p) => self.holds_function(&p.to.clone()),
            Ty::Array(of, _) => self.holds_function(&of.clone()),
            Ty::Named(id) if self.types[*id].kind == TypeKind::Struct => self
                .members(*id)
                .iter()
                .any(|m| matches!(m.ty, Ty::Function(_) | Ty::Array(..) | Ty::Named(_)) && self.holds_function(&m.ty)),
            _ => false,
        }
    }

    fn record_call(&mut self, w: &mut Walk, to: FnKey, span: Span) {
        if w.last {
            w.summary.calls.push(Call { to, span, critical: w.critical > 0 });
        }
    }

    /// An assertion's condition calls this function: what it does, and what
    /// the functions it calls do. The checker sees the call itself, and
    /// what it writes through its arguments.
    fn check_condition_call(&mut self, key: &FnKey, span: Span) {
        let mut seen = HashSet::from([key.clone()]);
        let mut todo = std::collections::VecDeque::from([(key.clone(), vec![self.shown(key)])]);
        while let Some((key, path)) = todo.pop_front() {
            let summary = self.summarize(&key);
            let done = match summary.effects.first() {
                Some(Effect::Writes(global)) => Some(format!("writes {}", self.name_of(*global))),
                Some(Effect::Register) => Some("reads or writes a register".to_string()),
                Some(Effect::Instruction(name)) => Some(format!("runs {name}")),
                None if path.len() > 1 && self.decls[key.decl].decl.qualifiers.external.is_some() => {
                    Some("is an external function".to_string())
                }
                None => None,
            };
            if let Some(done) = done {
                let mut text = path[0].clone();
                for (i, name) in path.iter().enumerate().skip(1) {
                    text += &format!("{} {name}", if i == 1 { " calls" } else { ", which calls" });
                }
                let joint = if path.len() > 1 { ", which" } else { "" };
                self.error(span, format!("{text}{joint} {done}: a condition has no side effects"));
                return;
            }
            for call in &summary.calls {
                // It stops the program: nothing runs differently after it.
                let panics = self.hook("panic_handler") == Some(call.to.decl);
                if !panics && seen.insert(call.to.clone()) {
                    let mut path = path.clone();
                    path.push(self.shown(&call.to));
                    todo.push_back((call.to.clone(), path));
                }
            }
        }
    }

    /// An operator that calls what a type declares: the call, or for an
    /// `==` on what holds such a type, those on its parts.
    fn walk_operator(
        &mut self,
        w: &mut Walk,
        e: &Expr,
        op: BinaryOp,
        l: &Expr,
        r: &Expr,
        expected: Option<&Ty>,
    ) -> Option<Origins> {
        let literal = |t: &Ty| matches!(t, Ty::IntLiteral | Ty::FloatLiteral);
        let mut ty = self.ty_of(l, None);
        if literal(&ty) {
            ty = self.ty_of(r, None);
        }
        if literal(&ty)
            && !is_comparison(op)
            && let Some(expected) = expected
        {
            ty = expected.clone();
        }
        if let Some(operator) = self.declared_operator(op, &ty) {
            let (first, second) = if operator.swapped { (r, l) } else { (l, r) };
            let operands = [first.clone(), second.clone()];
            return Some(self.walk_function_call(w, e, operator.decl, Some(operator.of), None, &operands));
        }
        self.walk_equality(w, op, &ty, e.span);
        None
    }

    /// The declared `==` that comparing values of a type calls.
    fn walk_equality(&mut self, w: &mut Walk, op: BinaryOp, ty: &Ty, span: Span) {
        for operator in self.operators_called(op, ty) {
            let key = FnKey { decl: operator.decl, instance: Some(operator.of), args: Vec::new() };
            self.record_call(w, key.clone(), span);
            self.summarize(&key);
        }
    }

    fn walk_function_call(
        &mut self,
        w: &mut Walk,
        e: &Expr,
        decl: DeclId,
        instance: Option<usize>,
        receiver: Option<&Expr>,
        args: &[Expr],
    ) -> Origins {
        let skip = receiver.is_some() as usize;
        let (bound, info) = self.quietly(|c| c.bind_arguments(decl, instance, skip, args));
        let external = self.decls[decl].decl.qualifiers.external.is_some();
        let mut given: Vec<Origins> = Vec::new();
        if let Some(base) = receiver {
            let first = info.params.first().map(|p| p.ty.clone()).unwrap_or(Ty::Unknown);
            given.push(match (&first, self.ty_of(base, None)) {
                (Ty::Pointer(to), Ty::Pointer(from)) if from.shared && !to.shared => {
                    let origins = self.walk_expr(w, base, Some(&first));
                    let what = if to.access.writes() { Use::ReadWrite } else { Use::Read };
                    self.record_several(w, &Base::Through { origins, shared: true }, what, e.span);
                    vec![Origin { root: Root::Shared(None, w.critical_depth), through: Vec::new() }]
                }
                (Ty::Pointer(_), Ty::Pointer(_)) => self.walk_expr(w, base, Some(&first)),
                // By value: what the pointer points to is read.
                (_, Ty::Pointer(_)) => self.walk_expr(w, &super::eval::deref(base), Some(&first)),
                (Ty::Pointer(to), _) => self.walk_borrow(w, base, to.access.writes(), e.span),
                _ => self.walk_expr(w, base, Some(&first)),
            });
        }
        for (arg, param) in args.iter().zip(info.params.iter().skip(given.len())) {
            if param.comptime {
                given.push(Vec::new());
                continue;
            }
            let ty = param.ty.clone();
            if external
                && matches!(ty, Ty::Function(_))
                && let Const::Function(id, _) = self.quietly(|c| c.fold(arg, Some(&ty)))
                && !self.held_by_c.contains(&id)
            {
                self.held_by_c.push(id);
            }
            let origins = self.walk_expr(w, arg, Some(&ty));
            given.push(if self.holds_pointer(&ty) { origins } else { Vec::new() });
        }
        let key = FnKey { decl, instance, args: bound };
        let name = self.shown(&key);
        self.record_call(w, key.clone(), e.span);
        let summary = self.summarize(&key);
        let via = |origins: &Origins, rest: &[String]| -> Origins {
            origins
                .iter()
                .map(|o| {
                    let mut through = o.through.clone();
                    through.push(name.clone());
                    through.extend(rest.iter().cloned());
                    Origin { root: o.root.clone(), through }
                })
                .collect()
        };
        for (origins, param) in given.iter().zip(&info.params) {
            if writes(Some(&param.ty)) {
                writes_globals(w, origins);
            }
        }
        // What an origin in the function is here, from the argument given.
        let here = |c: &mut Self, w: &Walk, root: &Root| match root {
            Root::Param(i) => given.get(*i).cloned(),
            Root::Held(i, n) => given.get(*i).map(|origins| c.followed(w, origins.clone(), *n)),
            Root::Global(_) | Root::Static => Some(vec![Origin { root: root.clone(), through: Vec::new() }]),
            _ => None,
        };
        for (origin, dest) in &summary.stores {
            let Some(origins) = here(self, w, &origin.root) else { continue };
            let origins = if external { origins } else { via(&origins, &origin.through) };
            match dest {
                Dest::Param(j) => {
                    if let Some(into) = given.get(*j).cloned() {
                        self.walk_store(w, Base::Through { origins: into, shared: false }, origins, e.span);
                    }
                }
                Dest::Held(j, n) => {
                    if let Some(into) = given.get(*j).cloned() {
                        let into = self.followed(w, into, *n);
                        self.walk_store(w, Base::Through { origins: into, shared: false }, origins, e.span);
                    }
                }
                other => self.store_in(w, other.clone(), origins, e.span),
            }
        }
        // A pointer received from C is trusted as static memory.
        let mut result = if external { self.static_memory(&info.returns) } else { Vec::new() };
        for origin in &summary.returns {
            if let Some(origins) = here(self, w, &origin.root) {
                add(&mut result, via(&origins, &origin.through));
            }
        }
        result
    }

    // ----------------------------------------------------------- contexts

    fn plain(decl: DeclId) -> FnKey {
        FnKey { decl, instance: None, args: Vec::new() }
    }

    fn hook(&self, name: &str) -> Option<DeclId> {
        match self.items[self.root].get(name).copied() {
            Some(Item::Decl(id)) if matches!(self.decls[id].decl.kind, DeclKind::Function { .. }) => Some(id),
            _ => None,
        }
    }

    /// The program's contexts: `main`, lowest, then each handler. An
    /// example without a `main` leaves it out: it may call anything that is
    /// not a handler.
    fn contexts(&mut self, functions: &[FnKey]) -> Vec<Context> {
        let mut main = Context { name: "main".into(), level: Level::Priority(0), roots: Vec::new() };
        let snippet = (1..self.modules.len()).find(|&m| self.modules[m].snippet);
        if let Some(module) = snippet {
            let key = FnKey { decl: usize::MAX, instance: None, args: Vec::new() };
            let summary = self.walk_snippet(module);
            self.summaries.insert(key.clone(), Some(Rc::new(summary)));
            main.roots.push(key);
        } else if let Some(id) = self.hook("main") {
            main.roots.push(Self::plain(id));
            main.roots.extend(self.hook("early_init").map(Self::plain));
        } else {
            for key in functions {
                if !self.is_handler(key.decl) && !self.is_open(key) {
                    main.roots.push(key.clone());
                }
            }
        }
        let mut contexts = vec![main];
        for key in functions {
            let priority = self.decls[key.decl].decl.qualifiers.annotations.iter().find_map(|(a, _)| match a {
                Annotation::Interrupt(p) => Some(p.clone()),
                _ => None,
            });
            let level = match priority {
                None => continue,
                Some(None) => Level::Unmaskable,
                Some(Some(e)) => {
                    let ctx = self.decl_ctx(key.decl);
                    match self.quietly(|c| c.in_ctx(ctx, |c| c.comptime_eval(&e, Some(&Ty::usize()), ""))) {
                        Const::Int(n) => Level::Priority(n),
                        _ => continue,
                    }
                }
            };
            contexts.push(Context { name: self.name_of(key.decl), level, roots: vec![key.clone()] });
        }
        contexts
    }

    /// A snippet's statements, as the body of `main`.
    fn walk_snippet(&mut self, module: usize) -> Summary {
        let items = std::mem::take(&mut self.modules[module].ast.items);
        let mut walk = Walk {
            name: "the example".into(),
            params: Vec::new(),
            returns: Ty::Unknown,
            scopes: vec![Scope::Block],
            locals: HashMap::new(),
            points: HashMap::new(),
            critical: 0,
            critical_depth: 0,
            block: 1,
            last: false,
            changed: false,
            summary: Summary::default(),
        };
        let ctx = Ctx { module, scopes: vec![HashMap::new()], ..Ctx::default() };
        self.in_ctx(ctx, |c| {
            c.walk_to_the_end(&mut walk, |c, w| {
                c.ctx.scopes.push(HashMap::new());
                for item in &items {
                    let hoisted = matches!(&item.kind, StmtKind::Decl(d)
                        if !matches!(d.kind, DeclKind::Var { .. }) || d.qualifiers.external.is_some());
                    if !hoisted {
                        c.walk_stmt(w, item);
                    }
                }
                c.ctx.scopes.pop();
            })
        });
        self.modules[module].ast.items = items;
        walk.summary
    }

    // ---------------------------------------------------------- recursion

    /// Runtime code has no cycle of calls: its stack would have no bound.
    /// False when specializations never end: the program cannot be followed.
    /// `running` receives every function that runs.
    fn check_recursion(&mut self, contexts: &[Context], functions: &[FnKey], running: &mut HashSet<FnKey>) -> bool {
        let mut roots: Vec<FnKey> = contexts.iter().flat_map(|c| c.roots.clone()).collect();
        for key in functions {
            let hook = ["panic_handler", "stdout_write"].iter().any(|h| self.hook(h) == Some(key.decl));
            if hook || self.decls[key.decl].decl.qualifiers.export.is_some() {
                roots.push(key.clone());
            }
        }
        let mut reported = HashSet::new();
        roots.iter().all(|root| self.find_cycles(root, &mut Vec::new(), running, &mut reported))
    }

    fn find_cycles(
        &mut self,
        key: &FnKey,
        path: &mut Vec<(FnKey, Span)>,
        done: &mut HashSet<FnKey>,
        reported: &mut HashSet<DeclId>,
    ) -> bool {
        if done.contains(key) {
            return true;
        }
        let summary = self.summarize(key);
        for call in &summary.calls {
            path.push((key.clone(), call.span));
            if let Some(start) = path.iter().position(|(k, _)| *k == call.to) {
                let cycle = &path[start..];
                if cycle.iter().all(|(k, _)| !reported.contains(&k.decl)) {
                    reported.extend(cycle.iter().map(|(k, _)| k.decl));
                    let names: Vec<String> = cycle[1..].iter().map(|(k, _)| self.shown(k)).collect();
                    let itself = self.shown(&cycle[0].0);
                    let span = cycle[0].1;
                    let through = chain(&names).trim_start_matches(',').to_string();
                    self.error(span, format!("{itself} calls itself{through}, and runtime code calls it"));
                }
            } else if path.len() > 200 {
                let name = self.shown(key);
                self.error(call.span, format!("the specializations of {name} never end"));
                return false;
            } else if !self.find_cycles(&call.to, path, done, reported) {
                return false;
            }
            path.pop();
        }
        done.insert(key.clone());
        true
    }

    // -------------------------------------------------------- shared data

    /// Every use of a global a context can reach; one reached only inside
    /// critical sections is masked.
    fn uses_of(&mut self, context: &Context) -> Vec<GlobalUse> {
        let mut seen: HashSet<(FnKey, bool)> = HashSet::new();
        let mut todo: Vec<(FnKey, bool)> = context.roots.iter().map(|k| (k.clone(), false)).collect();
        let mut uses = Vec::new();
        while let Some((key, critical)) = todo.pop() {
            if !seen.insert((key.clone(), critical)) || seen.len() > 100_000 {
                continue;
            }
            let summary = self.summarize(&key);
            for u in &summary.uses {
                uses.push(GlobalUse { critical: critical || u.critical, ..u.clone() });
            }
            for call in &summary.calls {
                todo.push((call.to.clone(), critical || call.critical));
            }
        }
        uses.sort_by_key(|u| (u.span.start, u.span.end));
        uses
    }

    fn check_shared_data(&mut self, contexts: &[Context]) {
        let uses: Vec<Vec<GlobalUse>> = contexts.iter().map(|c| self.uses_of(c)).collect();
        let mut globals: Vec<DeclId> = uses.iter().flatten().map(|u| u.global).collect();
        globals.sort_unstable();
        globals.dedup();
        for global in globals {
            let q = &self.decls[global].decl.qualifiers;
            let (shared, mutable, external) = (q.shared, q.mutable, q.external.is_some());
            let name = self.name_of(global);
            let users: Vec<usize> =
                (0..contexts.len()).filter(|&c| uses[c].iter().any(|u| u.global == global)).collect();
            if !shared {
                // An external global is trusted as declared.
                if mutable && !external && users.len() > 1 {
                    let first = uses[users[0]].iter().find(|u| u.global == global).unwrap();
                    let names: Vec<&str> = users.iter().map(|&c| contexts[c].name.as_str()).collect();
                    let names = format!("{} and {}", names[..names.len() - 1].join(", "), names.last().unwrap());
                    self.error(first.span, format!("{name} is used by {names}: declare it shared"));
                }
                continue;
            }
            for &c in &users {
                for u in uses[c].iter().filter(|u| u.global == global && !u.single) {
                    let other = users.iter().find(|&&d| {
                        let preempts = match (contexts[c].level, contexts[d].level) {
                            (_, Level::Unmaskable) => d != c,
                            (a, b) => b > a && !u.critical,
                        };
                        preempts && uses[d].iter().any(|v| v.global == global && (u.what.writes() || v.what.writes()))
                    });
                    let Some(&d) = other else {
                        // A C interrupt writes an external shared global.
                        if external && !u.critical && contexts[c].level != Level::Unmaskable {
                            self.error(u.span, format!("a C interrupt can write {name} during this access"));
                        }
                        continue;
                    };
                    let who = contexts[d].name.clone();
                    let writes = uses[d].iter().any(|v| v.global == global && v.what.writes());
                    let message = if u.critical {
                        format!("{who} is unmaskable and {} {name}", if writes { "writes" } else { "reads" })
                    } else {
                        match u.what {
                            Use::ReadWrite => format!("{who} can preempt this read-modify-write of {name}"),
                            Use::Write => format!("{who} can use {name} during this write"),
                            _ => format!("{who} can write {name} during this read"),
                        }
                    };
                    self.error(u.span, message);
                }
            }
        }
    }

    // -------------------------------------------------------- before main

    /// `early_init` runs before memory is initialized: no `mut` global has
    /// its value, and no function placed in RAM is there yet.
    fn check_before_main(&mut self) {
        let Some(hook) = self.hook("early_init") else { return };
        let summary = self.summarize(&Self::plain(hook));
        for u in &summary.uses {
            self.check_early_use(u.global, u.span, &[]);
        }
        for call in &summary.calls {
            let mut seen = HashSet::new();
            self.check_early_call(&call.to, call.span, &mut Vec::new(), &mut seen);
        }
    }

    fn check_early_use(&mut self, global: DeclId, span: Span, through: &[String]) {
        let q = &self.decls[global].decl.qualifiers;
        if (q.mutable || q.shared) && q.external.is_none() {
            let message = format!("{} is not initialized before main{}", self.name_of(global), chain(through));
            self.error(span, message);
        }
    }

    fn check_early_call(&mut self, key: &FnKey, span: Span, through: &mut Vec<String>, seen: &mut HashSet<FnKey>) {
        if !seen.insert(key.clone()) {
            return;
        }
        let name = self.shown(key);
        if self.in_writable_region(key.decl) {
            let message = format!("{name} is placed in RAM, and not copied there yet{}", chain(through));
            self.error(span, message);
        }
        through.push(name);
        let summary = self.summarize(key);
        for u in &summary.uses {
            self.check_early_use(u.global, span, through);
        }
        for call in &summary.calls {
            self.check_early_call(&call.to, span, through, seen);
        }
        through.pop();
    }

    // ------------------------------------------------------------ regions

    /// The memory map's regions, when the program declares one the compiler
    /// can read: each name, and whether it is writable.
    pub fn regions(&mut self) -> Option<Vec<(String, bool)>> {
        let Some(Item::Decl(hook)) = self.items[self.root].get("memory").copied() else { return None };
        let Some(Const::Struct(_, fields)) = self.global_value(hook) else { return None };
        let Some(Const::List(regions)) = fields.first() else { return None };
        let mut out = Vec::new();
        for region in regions.iter() {
            let Const::Struct(_, r) = region else { return None };
            let (Const::Str(name), Const::Member(_, kind, _)) = (r.first()?, r.get(3)?) else { return None };
            out.push((String::from_utf8_lossy(name).into_owned(), *kind != 0));
        }
        Some(out)
    }

    pub fn region_of(&self, id: DeclId) -> Option<(String, Span)> {
        self.decls[id].decl.qualifiers.annotations.iter().find_map(|(a, span)| match a {
            Annotation::Region(name) => Some((String::from_utf8_lossy(name).into_owned(), *span)),
            _ => None,
        })
    }

    fn in_writable_region(&mut self, id: DeclId) -> bool {
        let Some((name, _)) = self.region_of(id) else { return false };
        self.regions().is_none_or(|regions| regions.iter().any(|(n, writable)| *n == name && *writable))
    }

    /// `region("name")` names a region of the memory map.
    fn check_regions(&mut self) {
        let Some(regions) = self.regions() else { return };
        for id in 0..self.decls.len() {
            let Some((region, span)) = self.region_of(id) else { continue };
            let q = &self.decls[id].decl.qualifiers;
            match regions.iter().find(|(n, _)| *n == region) {
                None => self.error(span, format!("the memory map has no region {region}")),
                Some((_, false)) if q.mutable || q.shared => {
                    let name = self.name_of(id);
                    self.error(span, format!("{name} is mut, and {region} is read-only"));
                }
                _ => {}
            }
        }
    }

    // ------------------------------------------------------------------ C

    /// A Jack function whose address C holds is in some `calls`: otherwise
    /// C could call it from a context the compiler does not know.
    fn check_held_by_c(&mut self) {
        let mut names = Vec::new();
        for entry in &self.decls {
            for (annotation, _) in &entry.decl.qualifiers.annotations {
                if let Annotation::Calls(given) = annotation {
                    names.extend(given.iter().map(|name| (entry.module, name.clone())));
                }
            }
        }
        let called: Vec<DeclId> = names.iter().filter_map(|(m, name)| self.called_back(*m, name).ok()).collect();
        for id in 0..self.decls.len() {
            let entry = &self.decls[id].decl;
            let standard = self.modules[self.decls[id].module].name.starts_with("std.");
            let held = entry.qualifiers.export.is_some() && !standard || self.held_by_c.contains(&id);
            if held
                && !called.contains(&id)
                && matches!(entry.kind, DeclKind::Function { .. })
                && let Some(name) = decl_name(entry).cloned()
            {
                self.error(name.span, format!("no external function calls {}", name.name));
            }
        }
    }
}
