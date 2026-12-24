//! Checking expressions.

use std::collections::HashMap;
use std::rc::Rc;

use super::declared::Declared;
use super::flow::Flow;
use super::literals::{is_comparison, is_literal_type, literal_array};
use super::resolve::{int_value, same};
use super::ty::{self, Access, Const, Signature, Ty, TypeId};
use super::{Binding, Checker, DeclId, Item, ModRef, TypeKind, decl_name};
use crate::ast::{self, BinaryOp, CatchHandler, DeclKind, Expr, ExprKind, FormatPiece, UnaryOp};
use crate::diag::Diagnostic;
use crate::source::Span;

/// What an expression denotes.
#[derive(Clone, Debug)]
pub enum Val {
    Value(Value),
    Type(Ty),
    /// A generic type before its comptime arguments: `Vector`.
    Generic(DeclId),
    /// `int`, `uint`, `bits`, `float`, `string`.
    BuiltinGeneric(&'static str),
    Module(ModRef),
    /// A function; on a value, with its receiver.
    Func {
        decl: DeclId,
        instance: Option<TypeId>,
        receiver: bool,
    },
    /// Several functions that share a name, before the arguments of a call,
    /// or a function type, choose one.
    Overloaded {
        set: Rc<[DeclId]>,
        instance: Option<TypeId>,
        receiver: bool,
    },
    Builtin(Builtin),
    /// A value known at compile time, with its type: reflection, a
    /// comptime constant named on a type, an array's length.
    Const(Ty, Const),
    Unknown,
}

#[derive(Clone, Debug)]
pub struct Value {
    pub ty: Ty,
    /// For a place: whether it can be written.
    pub place: Option<bool>,
}

impl Value {
    pub fn of(ty: Ty) -> Value {
        Value { ty, place: None }
    }
}

#[derive(Clone, Debug)]
pub enum Builtin {
    /// `T.from`
    From(Ty),
    /// `T.from` of a number literal, for a type that declares `from(str)`:
    /// computed at compile time.
    Literal(Ty),
    /// `T.truncate`
    Truncate(Ty),
    Assert,
    Panic,
    /// `string(N).format`
    Format(u64),
    /// `s.text()`, on a `string(N)`.
    Text,
    /// `a.equals(b)`, on slices of these elements.
    Equals(Ty),
    /// `T[].init(pointer, length)`
    SliceInit(Ty),
    /// `std.atomic.add` and the like.
    Atomic(&'static str),
    /// `std.arch.wait_for_interrupt` and the like, without arguments.
    Arch(&'static str),
    /// `std.arch.aarch64.read_register` and the like.
    Aarch64(&'static str),
    /// `std.math.add_saturate` and the like.
    Math(&'static str),
    /// A union member with a payload, which builds a value when called.
    UnionMember {
        union: TypeId,
        payload: Ty,
    },
}

pub const ATOMICS: &[&str] = &["load", "store", "swap", "add", "sub", "and", "or", "compare_exchange"];
/// Barriers and waiting, the same on every target.
pub const ARCH: &[&str] = &[
    "data_memory_barrier",
    "data_synchronization_barrier",
    "instruction_synchronization_barrier",
    "wait_for_interrupt",
    "no_operation",
];
/// What a 64-bit ARM has of its own: system registers, caches and address
/// translation.
pub const AARCH64: &[&str] = &[
    "read_register",
    "write_register",
    "clean_data",
    "invalidate_data",
    "invalidate_instructions",
    "invalidate_translations",
    "semihosting_call",
    "hypervisor_call",
    "secure_monitor_call",
];
/// Two integers of one type, then one float.
pub const MATH: &[&str] = &[
    "add_saturate",
    "sub_saturate",
    "mul_saturate",
    "add_checked",
    "sub_checked",
    "mul_checked",
    "round",
    "floor",
    "ceil",
    "trunc",
];

/// The names of a dotted path, such as `std.io.stdout`.
pub fn path_of(e: &Expr) -> Option<Vec<&str>> {
    match &e.kind {
        ExprKind::Name(name) => Some(vec![name.as_str()]),
        ExprKind::Member(inner, member) => {
            let mut path = path_of(inner)?;
            path.push(member.name.as_str());
            Some(path)
        }
        _ => None,
    }
}

/// Whether an expression reads some `@f.stack_size`.
pub fn reads_stack_size(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Member(_, member) if member.name == "stack_size" => true,
        ExprKind::Member(inner, _) | ExprKind::Paren(inner) | ExprKind::Unary(_, inner) => reads_stack_size(inner),
        ExprKind::Binary(_, l, r) => reads_stack_size(l) || reads_stack_size(r),
        ExprKind::Call(f, args) => reads_stack_size(f) || args.iter().any(reads_stack_size),
        _ => false,
    }
}

/// Whether `@` can apply: a name, a path, or a type.
fn describable(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Name(_) | ExprKind::Type(_) => true,
        ExprKind::Member(inner, _)
        | ExprKind::Call(inner, _)
        | ExprKind::PointerType(inner)
        | ExprKind::SliceType(inner)
        | ExprKind::Index(inner, _) => describable(inner),
        _ => false,
    }
}

/// A pointer or a slice made from another: it reads and writes as that one
/// does, which stays volatile or shared.
fn keep_qualifiers(target: Ty, source: &Value) -> Ty {
    let (mut access, mut volatile, mut shared) = (None, false, false);
    match &source.ty {
        Ty::Pointer(q) | Ty::Slice(q) => {
            (volatile, shared) = (q.volatile, q.shared);
            if !q.access.writes() {
                access = Some(Access::In);
            }
        }
        Ty::Array(..) if source.place == Some(false) => access = Some(Access::In),
        Ty::Str => access = Some(Access::In),
        _ => {}
    }
    let kept = |p: &ty::Pointer| {
        Rc::new(ty::Pointer {
            access: access.unwrap_or(p.access),
            volatile: volatile || p.volatile,
            shared: shared || p.shared,
            ..p.clone()
        })
    };
    match &target {
        Ty::Pointer(p) => Ty::Pointer(kept(p)),
        Ty::Slice(p) => Ty::Slice(kept(p)),
        _ => target,
    }
}

/// The type of an array of integer literals that `T.from` converts: bytes.
pub fn literal_bytes(e: &Expr) -> Option<Ty> {
    match &e.kind {
        ExprKind::Paren(inner) => literal_bytes(inner),
        ExprKind::ArrayLiteral(items) if items.iter().all(|i| matches!(i.kind, ExprKind::Int(_))) => {
            // Bits have no decimal literals.
            let decimal =
                |i: &Expr| matches!(&i.kind, ExprKind::Int(text) if !text.starts_with("0x") && !text.starts_with("0b"));
            let byte = if items.iter().any(decimal) { Ty::Int { signed: false, bits: 8 } } else { Ty::Bits(8) };
            Some(Ty::Array(Rc::new(byte), items.len() as u64))
        }
        _ => None,
    }
}

impl Checker<'_> {
    /// The value of an expression; types, modules and the like are reported
    /// where only a value makes sense.
    pub fn value_of(&mut self, e: &Expr, expected: Option<&Ty>) -> Value {
        let val = self.check_expr(e, expected);
        if let Some(message) = self.never_a_value(&val, e) {
            self.error(e.span, message);
        }
        match val {
            Val::Value(v) => v,
            Val::Const(ty, _) => Value { ty, place: Some(false) },
            Val::Type(_) => Value::of(Ty::Type),
            Val::Func { decl, instance, receiver: false } => {
                let info = self.signature(decl, instance);
                if info.params.iter().any(|p| p.comptime) {
                    return Value::of(Ty::Unknown);
                }
                let params = info.params.into_iter().map(|p| p.ty).collect();
                Value::of(self.function_type(decl, params, info.returns))
            }
            Val::Overloaded { set, instance, receiver: false } => match expected {
                Some(wanted @ Ty::Function(_)) => match self.of_function_type(&set, instance, wanted) {
                    Some(_) => Value::of(wanted.clone()),
                    None => {
                        let (name, shown) = (super::flow::render(e), self.show(wanted));
                        self.error(e.span, format!("no {name} has the type {shown}"));
                        Value::of(Ty::Unknown)
                    }
                },
                _ => {
                    self.error(e.span, super::overload::several(&super::flow::render(e)));
                    Value::of(Ty::Unknown)
                }
            },
            _ => Value::of(Ty::Unknown),
        }
    }

    /// What a loop expects of its source: a literal's elements take the
    /// type the loop declares.
    pub fn loop_source(&self, f: &ast::For, declared: &Ty) -> Option<Ty> {
        let literal = matches!(f.source.kind, ExprKind::ArrayLiteral(_) | ExprKind::Repeat(..));
        (literal && !matches!(declared, Ty::Pointer(_))).then(|| Ty::slice(declared.clone(), Access::In))
    }

    /// Checks an expression against the type its context expects.
    pub fn expect(&mut self, e: &Expr, ty: &Ty) -> Value {
        let mut v = self.value_of(e, Some(ty));
        if !matches!(ty, Ty::Type | Ty::Unknown | Ty::Param(_)) && v.ty == Ty::Type {
            self.error(e.span, format!("{} is a type, not a value", super::flow::render(e)));
            v.ty = Ty::Unknown;
            return v;
        }
        self.coerce(&v, ty, e.span);
        if matches!(ty, Ty::Slice(_)) {
            self.check_viewed(e, &v);
        }
        v
    }

    /// An array that becomes a slice: its elements are aligned.
    pub fn check_viewed(&mut self, e: &Expr, v: &Value) {
        if matches!(v.ty, Ty::Array(..))
            && v.place.is_some()
            && let Some(message) = self.no_address(e)
        {
            self.error(e.span, message);
        }
    }

    /// Reports a value that does not convert implicitly to a type.
    pub fn coerce(&mut self, v: &Value, to: &Ty, span: Span) {
        if self.assignable(v, to) {
            return;
        }
        let message = match (&v.ty, to) {
            (Ty::IntLiteral, Ty::Bool) => "integers do not convert to bool".to_string(),
            (Ty::IntLiteral, Ty::Pointer(_)) => "an integer is not a pointer".to_string(),
            (Ty::IntLiteral | Ty::FloatLiteral, to)
                if self.conversion_meant(&v.ty, to).is_none()
                    && let Some(message) = self.takes_no_literal(to) =>
            {
                message
            }
            (Ty::Slice(_), Ty::Str) => format!("{} is not str", self.show(&v.ty)),
            (Ty::Slice(q), Ty::Slice(p)) if same(&q.to, &p.to) && (q.volatile, q.shared) != (p.volatile, p.shared) => {
                format!("expected {}, found {}", self.show(to), self.show(&v.ty))
            }
            (Ty::Array(..) | Ty::Slice(_), Ty::Slice(p)) if p.access.writes() => {
                format!("expected {}, found {}: it is read-only", self.show(to), self.show(&v.ty))
            }
            _ => {
                let hint = self.conversion_meant(&v.ty, to).map_or(String::new(), |hint| format!(": {hint}"));
                format!("expected {}, found {}{hint}", self.show(to), self.show(&v.ty))
            }
        };
        self.error(span, message);
    }

    pub fn assignable(&self, v: &Value, to: &Ty) -> bool {
        let from = &v.ty;
        if from.is_unknown() || to.is_unknown() || matches!(from, Ty::Never) || self.can_be_same(from, to) {
            return true;
        }
        match (from, to) {
            (Ty::IntLiteral, Ty::Int { .. } | Ty::Bits(_) | Ty::Float { .. }) => true,
            (Ty::FloatLiteral, Ty::Float { .. }) => true,
            // A function fits where more errors are handled, or some.
            (Ty::Function(f), Ty::Function(g)) => {
                let without = |s: &Signature| {
                    Ty::Function(Rc::new(Signature {
                        params: s.params.clone(),
                        returns: s.returns.clone(),
                        fails: None,
                    }))
                };
                let handled = match (&f.fails, &g.fails) {
                    (Some(a), Some(b)) => a.within(b),
                    (fails, _) => fails.is_none(),
                };
                handled && same(&without(f), &without(g))
            }
            (Ty::Array(of, _), Ty::Slice(p)) => {
                self.can_be_same(of, &p.to) && (!p.access.writes() || v.place != Some(false))
            }
            (Ty::Pointer(p), Ty::Pointer(q)) | (Ty::Slice(p), Ty::Slice(q)) => {
                self.can_be_same(&p.to, &q.to)
                    && p.volatile == q.volatile
                    && p.shared == q.shared
                    && (p.access.writes() || !q.access.writes())
            }
            (Ty::Array(x, n), Ty::Array(y, m)) => n == m && self.assignable(&Value::of((**x).clone()), y),
            _ => false,
        }
    }

    // -------------------------------------------------------- expressions

    pub fn check_expr(&mut self, e: &Expr, expected: Option<&Ty>) -> Val {
        let value = |ty| Val::Value(Value::of(ty));
        // A literal gives no type.
        let expected = expected.filter(|t| !is_literal_type(t));
        if let Some((id, text, from)) = self.taken_literal(e, expected) {
            self.check_literal(id, &text, from, e.span);
            return value(Ty::Named(id));
        }
        match &e.kind {
            ExprKind::Int(text) => value(self.int_literal(text, false, e.span, expected)),
            ExprKind::Unary(UnaryOp::Negate, inner) if matches!(inner.kind, ExprKind::Int(_)) => {
                let ExprKind::Int(text) = &inner.kind else { unreachable!() };
                value(self.int_literal(text, true, e.span, expected))
            }
            ExprKind::Float(_) => value(match expected {
                Some(t @ Ty::Float { .. }) => t.clone(),
                _ => Ty::FloatLiteral,
            }),
            ExprKind::Char(_) => value(Ty::Char),
            ExprKind::Str(_) => value(Ty::Str),
            ExprKind::CStr(_) => value(Ty::pointer(Ty::Char, Access::In)),
            ExprKind::Bool(_) => value(Ty::Bool),
            ExprKind::Undefined => value(expected.cloned().unwrap_or(Ty::Unknown)),
            ExprKind::Elided => Val::Unknown,
            ExprKind::Format(pieces) => {
                if !std::mem::take(&mut self.formatting) {
                    self.error(e.span, "a formatted string is printed, or built with `string(N).format(...)`");
                }
                for piece in pieces {
                    if let FormatPiece::Placeholder { expr, options } = piece {
                        let ty = self.value_of(expr, None).ty;
                        if let Some(message) = self.placeholder_error(&ty, options.as_deref().unwrap_or("")) {
                            self.error(expr.span, message);
                        }
                    }
                }
                Val::Unknown
            }
            ExprKind::Name(name) => self.check_name(name, e.span, expected),
            ExprKind::Describe(target) => {
                if !describable(target) {
                    self.error(e.span, "@ applies to a name or a type, not to other expressions");
                    return Val::Unknown;
                }
                self.describe(target)
            }
            ExprKind::Member(base, member) => self.check_member(e, base, member),
            // Its fields are assigned one by one.
            ExprKind::NamedMember(base, _)
                if matches!(&base.kind, ExprKind::Name(n) if self.tracked_local(n).is_some())
                    && matches!(self.with_plain_members(e).kind, ExprKind::Member(..)) =>
            {
                let plain = self.with_plain_members(e);
                self.check_expr(&plain, expected)
            }
            ExprKind::NamedMember(base, name) => {
                self.expect(name, &Ty::Str);
                match self.comptime_eval(name, Some(&Ty::Str), "") {
                    Const::Str(text) => {
                        let member = ast::Ident { name: String::from_utf8_lossy(&text).into_owned(), span: name.span };
                        let saved = self.ctx.clone();
                        let result = match self.check_expr(base, None) {
                            Val::Value(v) => self.value_member(v, &member, false),
                            Val::Type(t) => self.type_member(&t, &member, false),
                            _ => Val::Unknown,
                        };
                        self.ctx = saved;
                        result
                    }
                    _ => {
                        self.check_expr(base, None);
                        Val::Unknown
                    }
                }
            }
            ExprKind::Call(callee, args) => self.check_call(e, callee, args, expected),
            ExprKind::Index(base, index) => self.choosing_once(|c| c.check_index(base, index, expected)),
            ExprKind::Slice(base, low, high) => self.check_slice(base, low.as_deref(), high.as_deref()),
            ExprKind::SliceType(inner) => match self.check_expr(inner, None) {
                Val::Type(t) => Val::Type(Ty::slice(t, Access::ReadWrite)),
                Val::Value(_) | Val::Const(..) => {
                    self.error(e.span, "an index is missing between the brackets");
                    Val::Unknown
                }
                _ => Val::Unknown,
            },
            ExprKind::PointerType(inner) => match self.check_expr(inner, None) {
                Val::Type(t) => Val::Type(Ty::pointer(t, Access::ReadWrite)),
                Val::Value(_) | Val::Const(..) => {
                    self.error(e.span, "an operand is missing after `*`");
                    Val::Unknown
                }
                _ => Val::Unknown,
            },
            ExprKind::Qualified(qualifiers, inner) => match self.check_expr(inner, None) {
                Val::Type(t) => Val::Type(super::resolve::qualify(qualifiers, t)),
                other => other,
            },
            ExprKind::Type(t) => Val::Type(self.resolve_type(t)),
            ExprKind::StructLiteral { ty, base, entries, elided } => {
                self.check_struct_literal(e, ty, base.as_deref(), entries, *elided)
            }
            ExprKind::ArrayLiteral(elements) => self.choosing_once(|c| c.check_array_literal(e, elements, expected)),
            ExprKind::Repeat(element, count) => {
                let (of, n) = match expected {
                    Some(Ty::Array(of, n)) => (Some((**of).clone()), Some(*n)),
                    Some(Ty::Slice(p)) => (Some(p.to.clone()), None),
                    _ => (None, None),
                };
                let element_ty = match &of {
                    Some(of) => self.expect(element, of).ty,
                    None => self.value_of(element, None).ty,
                };
                let count_value = self.const_eval(count);
                let integer = self.index_type(count);
                self.value_of(count, Some(&integer));
                match (count_value, n) {
                    (Const::Int(c), Some(n)) if c as u64 != n => {
                        self.error(count.span, format!("{c} elements for an array of {n}"));
                        value(expected.cloned().unwrap())
                    }
                    (Const::Int(c), _) => value(Ty::Array(Rc::new(of.unwrap_or(element_ty)), c as u64)),
                    _ => value(expected.cloned().unwrap_or(Ty::Unknown)),
                }
            }
            ExprKind::Unary(op, inner) => self.check_unary(e, *op, inner, expected),
            ExprKind::Binary(op, l, r) => self.choosing_once(|c| c.check_binary(e, *op, l, r, expected)),
            ExprKind::Paren(inner) => self.check_expr(inner, expected),
            // try passes the error to the caller.
            ExprKind::Try(inner) => {
                let v = self.check_expr(inner, expected);
                match self.take_failure(inner) {
                    Some(errs) => self.propagate(&errs, e.span),
                    // Even a call the compiler does not know cannot fail in a
                    // deferred statement.
                    None if self.in_defer > 0 => {
                        self.error(e.span, "a deferred statement cannot fail: it has nowhere to send the error")
                    }
                    None => {}
                }
                v
            }
            // Evaluated at compile time, and replaced by its value.
            ExprKind::Comptime(inner) => {
                let checked = self.check_expr(inner, expected);
                let value = self.comptime_eval(inner, expected, "");
                match checked {
                    Val::Value(v) => Val::Const(v.ty, value),
                    other => other,
                }
            }
            ExprKind::Catch { expr, binding, handler } => {
                let errors = self.diags.len();
                let v = self.value_of(expr, expected);
                let mistaken = self.diags.len() > errors;
                let ty =
                    if v.ty == Ty::IntLiteral { expected.cloned().unwrap_or(Ty::IntLiteral) } else { v.ty.clone() };
                // catch handles the error of the expression it applies to.
                let errs = self.take_failure(expr);
                if errs.is_none()
                    && !mistaken
                    && let Some(message) = self.cannot_fail(expr)
                {
                    self.error(expr.span, message);
                }
                self.ctx.scopes.push(HashMap::new());
                if let Some(binding) = binding {
                    let set = errs.as_ref().and_then(|errs| {
                        let first = errs.items.first()?.0;
                        (!errs.unknown && errs.items.iter().all(|(s, _)| *s == first)).then_some(Ty::Named(first))
                    });
                    self.declare_local(binding, set.unwrap_or(Ty::Unknown), false, None);
                    self.set_kind(&binding.name, super::LocalKind::Binding);
                    if let Some(errs) = &errs {
                        self.note_errors(binding.span, errs);
                    }
                    self.caught.insert(binding.span, errs.clone().unwrap_or_else(super::failures::Errs::unknown));
                }
                let entered = self.enter(super::comptime_vars::Order::Runtime);
                match &**handler {
                    CatchHandler::Value(fallback) => {
                        self.expect(fallback, &ty);
                    }
                    // The block runs on failure, and leaves the scope.
                    CatchHandler::Block(block) => {
                        let before = self.flow.clone();
                        self.check_block(block);
                        if self.flow.reach.is_some() && !self.function_elided {
                            let closing = Span { start: block.span.end.saturating_sub(1), end: block.span.end };
                            self.error(closing, "a catch block leaves the scope: end it with return, break or fail");
                        }
                        self.flow = before;
                    }
                    CatchHandler::Match(m) => {
                        self.check_match_caught(m, Some(&ty), false, errs.as_ref());
                    }
                }
                self.leave(entered);
                self.pop_scope();
                value(ty)
            }
            ExprKind::If { condition, then, otherwise } => {
                value(self.choosing_once(|c| c.check_if(e, condition, then, otherwise, expected)))
            }
            ExprKind::Match(m) => value(self.choosing_once(|c| c.check_match(m, expected, false))),
        }
    }

    /// Checks an `if` expression, and returns its type.
    fn check_if(&mut self, e: &Expr, condition: &Expr, then: &Expr, otherwise: &Expr, expected: Option<&Ty>) -> Ty {
        let (goes, before) = self.check_condition(condition);
        let start = self.diags.len();
        self.flow = goes.clone();
        let (holds, fails) = (super::flow::condition(condition, true), super::flow::condition(condition, false));
        self.path.push(holds.clone());
        let first = self.value_of(then, expected);
        self.path.pop();
        let after_then = std::mem::replace(&mut self.flow, before);
        let a = first.ty.clone();
        // The type that the second one must have.
        let target = match expected {
            Some(t) if is_literal_type(&a) || a == Ty::Never || !t.is_unknown() && self.assignable(&first, t) => {
                self.coerce(&first, t, then.span);
                if matches!(t, Ty::Slice(_)) {
                    self.check_viewed(then, &first);
                }
                Some(t.clone())
            }
            None if is_literal_type(&a) || a == Ty::Never => None,
            _ => Some(a.clone()),
        };
        let misfit = expected.filter(|t| !t.is_unknown() && target.as_ref() != Some(*t));
        // What the literals of the first one lack can come from the second.
        let found = if target.is_none() { self.diags.split_off(start) } else { Vec::new() };
        self.path.push(fails.clone());
        let second = match (&target, misfit) {
            (_, Some(t)) => self.value_of(otherwise, Some(t)),
            (Some(t), _) => self.expect(otherwise, t),
            (None, None) => self.value_of(otherwise, None),
        };
        self.path.pop();
        let after_else = std::mem::take(&mut self.flow);
        let ty = match (target, second.ty.clone()) {
            // The first one is not of the type expected. When the second one is
            // like it, what is around the `if` says so, once.
            (Some(a), b) if let Some(t) = misfit => {
                if same(&a, &b) {
                    a
                } else {
                    self.coerce(&first, t, then.span);
                    self.coerce(&second, t, otherwise.span);
                    t.clone()
                }
            }
            (Some(t), _) => t,
            (None, b) if is_literal_type(&a) && !is_literal_type(&b) && b != Ty::Never => {
                self.flow = goes;
                self.expect(then, &b);
                b
            }
            (None, b) => {
                self.diags.extend(found);
                match (&a, &b) {
                    (_, Ty::Never) => a,
                    (Ty::Never, _) => b,
                    _ if a == b => a,
                    _ => self.mixed_literals(&a, &b, e.span),
                }
            }
        };
        self.flow = Flow::merge(vec![(after_then, Some(holds)), (after_else, Some(fails))]);
        ty
    }

    fn int_literal(&mut self, text: &str, negative: bool, span: Span, expected: Option<&Ty>) -> Ty {
        let Some(magnitude) = int_value(text) else { return Ty::IntLiteral };
        let value = if negative { -magnitude } else { magnitude };
        let shown = if negative { format!("-{text}") } else { text.to_string() };
        match expected {
            Some(t @ Ty::Int { signed, bits }) => {
                let (low, high) = if *signed {
                    (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1)
                } else {
                    (0, (1i128 << bits) - 1)
                };
                if value < low || value > high {
                    let name = self.show(t);
                    self.error(span, format!("{shown} does not fit in {name}"));
                }
                t.clone()
            }
            Some(t @ Ty::Bits(bits)) => {
                let lower = text.to_ascii_lowercase();
                if !(lower.starts_with("0x") || lower.starts_with("0b")) {
                    self.error(span, "bits take binary or hexadecimal literals only");
                } else if negative || value >= (1i128 << bits) {
                    self.error(span, format!("{shown} does not fit in {bits} bits"));
                }
                t.clone()
            }
            Some(t @ Ty::Float { .. }) => t.clone(),
            _ => Ty::IntLiteral,
        }
    }

    // --------------------------------------------------------------- names

    pub fn check_name(&mut self, name: &str, span: Span, expected: Option<&Ty>) -> Val {
        if self.is_here(name) {
            self.proposes_names(span, expected);
            return Val::Unknown;
        }
        if let Some(binding) = self.lookup_binding(name).cloned() {
            match &binding {
                Binding::Local { span: declared, .. } => self.refers(span, (self.ctx.module, *declared)),
                Binding::TypeParam(_) | Binding::ConstParam(..) => self.refers_to_parameter(span, name),
            }
            return match binding {
                Binding::Local { ty, mutable, span: declared, .. } => {
                    if self.no_read == 0 && self.tracked.get(&declared).is_some_and(|t| !t.out) {
                        self.flow_read(declared, None, span, |n, w| format!("{n} is not assigned{w}"));
                    }
                    Val::Value(Value { ty, place: Some(mutable) })
                }
                Binding::TypeParam(t) => Val::Type(t),
                Binding::ConstParam(ty, _) => Val::Value(Value { ty, place: Some(false) }),
            };
        }
        if let Some((owner, current)) = self.ctx.owner
            && decl_name(&self.decls[owner].decl).is_some_and(|n| n.name == name)
        {
            self.refers_to_any(span, &[owner]);
            return Val::Type(self.builtin_itself(owner, current).unwrap_or(Ty::Named(current)));
        }
        if let Some(item) = self.lookup_item(self.ctx.module, name) {
            self.refers_to_item(span, item);
            return self.val_of_item(item);
        }
        if let Some(t) = ty::builtin_type(name) {
            self.refers_to_builtin(span, &t);
            self.lacks_a_format |=
                matches!(t, Ty::Float { exponent, mantissa } if !ty::processor_has(exponent, mantissa));
            return Val::Type(t);
        }
        if let Some(g) = ty::BUILTIN_GENERICS.iter().find(|g| **g == name) {
            if let Some(id) = self.builtin_declaration(name) {
                self.refers_to_any(span, &[id]);
            }
            return Val::BuiltinGeneric(g);
        }
        let provided = match name {
            "assert" => Some(Val::Builtin(Builtin::Assert)),
            "panic" => Some(Val::Builtin(Builtin::Panic)),
            "std" => Some(Val::Module(ModRef::Std)),
            _ => None,
        };
        if let Some(val) = provided {
            self.is_provided(span, name, &val, None);
            return val;
        }
        if self.ctx.ended.iter().any(|(n, _)| n == name) {
            self.error(span, format!("`{name}` is declared in a block that has ended"));
        } else {
            self.undeclared_name(span, name, expected);
        }
        Val::Unknown
    }

    pub fn val_of_item(&mut self, item: Item) -> Val {
        match item {
            Item::Module(m) => Val::Module(m),
            Item::Decl(id) => self.val_of_decl(id),
        }
    }

    fn val_of_decl(&mut self, id: DeclId) -> Val {
        let decl = &self.decls[id].decl;
        match &decl.kind {
            DeclKind::Struct { name, .. } if decl.qualifiers.builtin => {
                match ty::BUILTIN_GENERICS.iter().find(|g| **g == name.name) {
                    Some(g) => Val::BuiltinGeneric(g),
                    None => ty::builtin_type(&name.name).map_or(Val::Unknown, Val::Type),
                }
            }
            DeclKind::Var { .. } => {
                let writable = decl.qualifiers.mutable || decl.qualifiers.shared;
                let comptime = decl.qualifiers.comptime;
                let ty = self.global_type(id);
                Val::Value(Value { ty, place: Some(writable && !comptime) })
            }
            DeclKind::Function { .. } => {
                let set = self.functions_named(id);
                self.function_val(set, None, false)
            }
            DeclKind::Struct { params: Some(_), .. } | DeclKind::Union { params: Some(_), .. } => Val::Generic(id),
            DeclKind::Struct { .. } | DeclKind::Union { .. } | DeclKind::Enum { .. } | DeclKind::Errors { .. } => {
                Val::Type(Ty::Named(self.instantiate(id, Vec::new())))
            }
            DeclKind::TypeAlias { ty, .. } => {
                let ty = ty.clone();
                let ctx = self.decl_ctx(id);
                if !self.starts_resolving(id) {
                    return Val::Type(Ty::Unknown);
                }
                let resolved = self.in_ctx(ctx, |c| c.resolve_type(&ty));
                self.resolving.pop();
                Val::Type(resolved)
            }
            DeclKind::Import { .. } => Val::Unknown,
        }
    }

    // ------------------------------------------------------------- members

    /// `x.name`. On a tracked local, reading a field reads that field
    /// only, and a call keeps the receiver for its mode to be checked.
    fn check_member(&mut self, e: &Expr, base: &Expr, member: &ast::Ident) -> Val {
        let tracked = match &base.kind {
            ExprKind::Name(n) => self.tracked_local(n),
            _ => None,
        };
        let calling = std::mem::replace(&mut self.calling, false);
        self.no_read += 1;
        let val = self.check_member_inner(e, base, member, calling);
        self.no_read -= 1;
        if !matches!(val, Val::Unknown) || self.index_on() && self.std_path(e).is_some() {
            self.is_provided(member.span, &member.name, &val, Some(e));
            // A path of `std` is known as a whole: its start is only named.
            if self.index_on() && matches!(base.kind, ExprKind::Member(..)) && self.std_path(e).is_some() {
                self.aside(|c| c.check_expr(base, None));
            }
        }
        // A function the compiler does not know, called on a tracked local:
        // it reads its receiver.
        if calling
            && matches!(val, Val::Unknown)
            && let Some(span) = tracked
            && self.no_read == 0
        {
            let f = member.name.clone();
            self.flow_read(span, None, e.span, |n, w| format!("{f} reads {n}, which is not assigned{w}"));
            return val;
        }
        if let Val::Func { receiver: true, .. } | Val::Overloaded { receiver: true, .. } = &val {
            let receiver = self.receiver_of(base, tracked);
            self.receiver = Some(receiver);
        } else if let Some(span) = tracked {
            if self.no_read == 0 && matches!(val, Val::Builtin(_)) {
                self.flow_read(span, None, e.span, |n, w| format!("{n} is not assigned{w}"));
            } else if self.no_read == 0 && matches!(val, Val::Value(_) | Val::Unknown) {
                self.flow_read(span, Some(&member.name), e.span, |n, w| format!("{n} is not assigned{w}"));
            }
        } else if self.no_read == 0 {
            // Not a tracked local: the base is read as usual.
            self.read_base(base);
        }
        val
    }

    /// Reads a member's base for definite assignment, after its member was
    /// resolved without reading it.
    fn read_base(&mut self, base: &Expr) {
        match &base.kind {
            ExprKind::Name(name) => {
                if let Some(Binding::Local { span, .. }) = self.lookup_binding(name).cloned()
                    && self.tracked.get(&span).is_some_and(|t| !t.out)
                {
                    self.flow_read(span, None, base.span, |n, w| format!("{n} is not assigned{w}"));
                }
            }
            ExprKind::Member(inner, _) | ExprKind::Index(inner, _) | ExprKind::Paren(inner) => self.read_base(inner),
            _ => {}
        }
    }

    /// The value a function is called on.
    fn receiver_of(&mut self, base: &Expr, tracked: Option<crate::source::Span>) -> super::Receiver {
        self.no_read += 1;
        let saved = self.diags.len();
        let v = self.value_of(base, None);
        self.diags.truncate(saved);
        self.no_read -= 1;
        let (pointer, writable) = match &v.ty {
            Ty::Pointer(p) => (true, Some(p.access.writes())),
            _ => (false, v.place),
        };
        let comptime = matches!(&base.kind, ExprKind::Name(n) if self.is_comptime_name(n));
        let no_address = if pointer { None } else { self.no_address(base) };
        super::Receiver { name: super::flow::render(base), writable, comptime, pointer, tracked, no_address }
    }

    /// The part of `std.c` written in Jack.
    pub fn std_c(&self) -> Option<usize> {
        self.modules.iter().position(|m| m.name == "std.c")
    }

    /// A path in `std` as written in full: an import of one of its modules
    /// gives it a short name.
    pub fn std_path(&self, e: &Expr) -> Option<Vec<String>> {
        let path = path_of(e)?;
        if self.lookup_binding(path[0]).is_some() || self.frame_slot(path[0]).is_some() {
            return None;
        }
        let full = |first: &[&str]| first.iter().chain(&path[1..]).map(|s| s.to_string()).collect();
        if path[0] == "std" {
            return Some(full(&["std"]));
        }
        match self.items[self.ctx.module].get(path[0])? {
            Item::Decl(_) => return None,
            Item::Module(ModRef::Known(m)) => {
                let name = &self.modules[*m].name;
                return name.starts_with("std.").then(|| full(&name.split('.').collect::<Vec<_>>()));
            }
            Item::Module(_) => {}
        }
        self.decls.iter().filter(|d| d.module == self.ctx.module).find_map(|d| {
            let DeclKind::Import { path: module, alias } = &d.decl.kind else { return None };
            let name = alias.as_ref().or(module.last())?;
            let module: Vec<&str> = module.iter().map(|p| p.name.as_str()).collect();
            (name.name == path[0] && module[0] == "std").then(|| full(&module))
        })
    }

    pub fn check_member_inner(&mut self, e: &Expr, base: &Expr, member: &ast::Ident, calling: bool) -> Val {
        if self.is_here(&member.name) {
            self.proposes_members(e, base, member.span);
            return Val::Unknown;
        }
        let std_path = self.std_path(e);
        if std_path.as_ref().is_some_and(|p| *p == ["std", "io", "stdout"]) && self.stdout_use.is_none() {
            self.stdout_use = Some((self.ctx.module, e.span));
        }
        let name = member.name.as_str();
        if std_path.as_ref().is_some_and(|p| *p == ["std", "io", "semihosting"]) {
            return Val::Module(match self.modules.iter().position(|m| m.name == "std.io.semihosting") {
                Some(i) => ModRef::Known(i),
                None => {
                    if ty::target().is_host() {
                        self.error(e.span, "std.io.semihosting does not exist on this target: it needs a debugger");
                    }
                    ModRef::Unknown
                }
            });
        }
        if let Some(path) = &std_path
            && path.len() > 2
            && path[1] == "io"
            && path[2] != "semihosting"
        {
            let known = if path.len() == 3 { "stdout" } else { "print" };
            if name != known {
                let owner = path[..path.len() - 1].join(".");
                self.error(member.span, format!("{owner} has no declaration {name}: it has {known}"));
            }
            if path.len() > 3 {
                self.check_expr(base, None);
            }
            return Val::Unknown;
        }
        if let Some(path) = &std_path
            && path.len() == 4
            && path[1] == "target"
        {
            return Val::Const(Ty::Unknown, Const::Symbol(path.join(".").into()));
        }
        // Functions of std the compiler provides.
        if let Some(path) = &std_path
            && path.len() == 4
            && path[1..3] == ["arch", "aarch64"]
        {
            if ty::target().arch != "std.target.Arch.aarch64" {
                self.error(e.span, "std.arch.aarch64 does not exist on this target");
                return Val::Unknown;
            }
            return match AARCH64.iter().find(|f| **f == path[3]) {
                Some(f) => Val::Builtin(Builtin::Aarch64(f)),
                None => {
                    self.error(member.span, format!("std.arch.aarch64 has no declaration {name}"));
                    Val::Unknown
                }
            };
        }
        if let Some(path) = std_path
            && path.len() == 3
        {
            let find = |names: &[&'static str]| names.iter().copied().find(|f| *f == path[2]);
            let function = match path[1].as_str() {
                "arch" => find(ARCH).map(Builtin::Arch),
                _ => None,
            };
            if let Some(builtin) = function {
                return Val::Builtin(builtin);
            }
        }
        match self.check_expr(base, None) {
            Val::Module(ModRef::Std) => match name {
                "c" => {
                    self.refers_to_module(self.ctx.module, member.span, ModRef::StdC);
                    Val::Module(ModRef::StdC)
                }
                _ => match self.modules.iter().position(|m| m.name == format!("std.{name}")) {
                    Some(i) => {
                        self.refers_to_module(self.ctx.module, member.span, ModRef::Known(i));
                        Val::Module(ModRef::Known(i))
                    }
                    None => {
                        if !matches!(name, "arch" | "io" | "reflect" | "target") {
                            self.diags.push(Diagnostic::undeclared(member.span, format!("std has no module {name}")));
                        }
                        Val::Module(ModRef::Unknown)
                    }
                },
            },
            Val::Module(ModRef::Unknown)
            | Val::Unknown
            | Val::Generic(_)
            | Val::BuiltinGeneric(_)
            | Val::Builtin(_) => Val::Unknown,
            Val::Func { .. } | Val::Overloaded { .. } => Val::Unknown,
            Val::Const(_, Const::Desc(d)) => self.describe_member(&d, member),
            Val::Const(_, Const::List(items)) if name == "length" => {
                Val::Const(Ty::usize(), Const::Int(items.len() as i128))
            }
            Val::Const(ty, _) => self.value_member(Value { ty, place: Some(false) }, member, calling),
            Val::Module(ModRef::StdC) => {
                if let Some(t) = ty::c_type(name) {
                    return Val::Type(t);
                }
                match self.std_c().and_then(|m| self.items[m].get(name)).copied() {
                    Some(Item::Decl(id)) if self.decls[id].decl.qualifiers.public => {
                        self.refers_to_item(member.span, Item::Decl(id));
                        self.val_of_item(Item::Decl(id))
                    }
                    _ => {
                        self.error(member.span, format!("std.c has no declaration {name}"));
                        Val::Unknown
                    }
                }
            }
            Val::Module(ModRef::Known(m)) => match self.items[m].get(name).copied() {
                Some(item) => {
                    if let Item::Decl(id) = item
                        && m != self.ctx.module
                        && !self.functions_named(id).iter().any(|f| self.decls[*f].decl.qualifiers.public)
                    {
                        let module = self.module_name(m).to_string();
                        self.error(member.span, format!("{name} is private to {module}"));
                    }
                    self.refers_to_item(member.span, item);
                    self.val_of_item(item)
                }
                None => {
                    let module = self.module_name(m).to_string();
                    let names = self.items[m].iter().filter(|(_, item)| {
                        matches!(item, Item::Decl(id) if m == self.ctx.module || self.decls[*id].decl.qualifiers.public)
                    });
                    let hint = super::hints::closest(name, names.map(|(n, _)| n.as_str()))
                        .map_or(String::new(), |close| format!(": did you mean `{close}`?"));
                    self.error(member.span, format!("{module} has no declaration {name}{hint}"));
                    Val::Unknown
                }
            },
            Val::Type(t) => self.type_member(&t, member, calling),
            Val::Value(v) => self.value_member(v, member, calling),
        }
    }

    /// `T.name`: a member, a function or a constant of a type.
    pub fn type_member(&mut self, t: &Ty, member: &ast::Ident, calling: bool) -> Val {
        let name = member.name.as_str();
        if let Some(name) = ["from", "truncate"].into_iter().find(|n| *n == name) {
            self.refers_to_conversions(member.span, t, name);
        }
        match name {
            "from" => return Val::Builtin(Builtin::From(t.clone())),
            "truncate" => return Val::Builtin(Builtin::Truncate(t.clone())),
            "init" if matches!(t, Ty::Slice(_)) => return Val::Builtin(Builtin::SliceInit(t.clone())),
            _ => {}
        }
        let Ty::Named(id) = t else {
            if let Some((id, decl)) = self.function_of_builtin(t, name) {
                self.refers_to_any(member.span, &[decl]);
                if !self.decls[decl].decl.qualifiers.builtin {
                    return self.function_val(vec![decl], Some(id), false);
                }
                if let Ty::StringN(n) = t
                    && name == "format"
                {
                    return Val::Builtin(Builtin::Format(*n));
                }
                self.error(member.span, format!("{name} is called on a value, as in `x.{name}()`"));
                return Val::Unknown;
            }
            if !matches!(t, Ty::Unknown | Ty::Param(_) | Ty::Type) {
                let shown = self.show(t);
                let function = if calling { "function" } else { "member" };
                self.error(member.span, format!("{shown} has no {function} {name}"));
            }
            return Val::Unknown;
        };
        let id = *id;
        let kind = self.types[id].kind;
        let members = self.members(id);
        if let Some(m) = members.iter().find(|m| m.name.as_deref() == Some(name)) {
            self.refers_to_member(member.span, id, name);
            return match kind {
                TypeKind::Union if m.ty != Ty::Void => {
                    Val::Builtin(Builtin::UnionMember { union: id, payload: m.ty.clone() })
                }
                TypeKind::Union | TypeKind::Enum | TypeKind::Errors => Val::Value(Value::of(Ty::Named(id))),
                _ => {
                    let type_name = self.types[id].name.clone();
                    self.error(member.span, format!("{name} is a field: it is reached through a value of {type_name}"));
                    Val::Unknown
                }
            };
        }
        let entries = self.namespace_entries(id, name);
        if let Some(&decl) = entries.first() {
            let usable = self.usable(entries).unwrap_or_else(|message| {
                self.error(member.span, message);
                vec![decl]
            });
            self.refers_to_any(member.span, &usable);
            return match &self.decls[decl].decl.kind {
                DeclKind::Function { .. } => self.function_val(usable, Some(id), false),
                _ => {
                    let ctx = self.instance_ctx(id);
                    let entry = self.decls[decl].decl.clone();
                    let DeclKind::Var { ty, init, .. } = &entry.kind else {
                        return Val::Value(Value { ty: Ty::Unknown, place: Some(false) });
                    };
                    let ty = self.in_ctx(ctx.clone(), |c| c.resolve_type(ty));
                    if entry.qualifiers.comptime
                        && let Some(init) = init
                    {
                        let declared = ty.clone();
                        let value = self.in_ctx(ctx, |c| c.comptime_eval(init, Some(&declared), ""));
                        return Val::Const(ty, value);
                    }
                    Val::Value(Value { ty, place: Some(false) })
                }
            };
        }
        if self.types[id].elided {
            return Val::Unknown;
        }
        let type_name = self.types[id].name.clone();
        let hint = self.members_meant(id, name, calling && kind == TypeKind::Struct);
        self.error(member.span, format!("{type_name} has no member {name}{hint}"));
        Val::Unknown
    }

    /// `x.name`: a field, or a function of the value's type called on it.
    fn value_member(&mut self, v: Value, member: &ast::Ident, calling: bool) -> Val {
        let name = member.name.as_str();
        let (ty, writable) = match &v.ty {
            Ty::Pointer(p) => (p.to.clone(), Some(p.access.writes())),
            other => (other.clone(), v.place),
        };
        match &ty {
            Ty::Named(id) => {
                let id = *id;
                let kind = self.types[id].kind;
                let members = self.members(id);
                if let Some(m) = members.iter().find(|m| m.name.as_deref() == Some(name)) {
                    self.refers_to_member(member.span, id, name);
                    if kind == TypeKind::Union {
                        self.error(member.span, "a union payload is read through match");
                        return Val::Unknown;
                    }
                    if kind == TypeKind::Struct {
                        let module = self.types[id].module;
                        if m.private && module != self.ctx.module {
                            let module = self.module_name(module).to_string();
                            self.error(member.span, format!("{name} is private to {module}"));
                        }
                        return Val::Value(Value { ty: m.ty.clone(), place: writable });
                    }
                }
                let entries = self.namespace_entries(id, name);
                if let Some(&decl) = entries.first()
                    && matches!(self.decls[decl].decl.kind, DeclKind::Function { .. })
                {
                    // Without a receiver, it is called on the type.
                    let receiving: Vec<DeclId> = entries.into_iter().filter(|f| self.receives(*f, id, &ty)).collect();
                    if receiving.is_empty() {
                        let path = self.type_path(id);
                        self.error(
                            member.span,
                            format!("{name} has no receiver: it is called on the type, `{path}.{name}`"),
                        );
                        return Val::Unknown;
                    }
                    let usable = self.usable(receiving.clone()).unwrap_or_else(|message| {
                        self.error(member.span, message);
                        receiving
                    });
                    self.refers_to_any(member.span, &usable);
                    return self.function_val(usable, Some(id), true);
                }
                if kind == TypeKind::Opaque || self.types[id].elided {
                    return Val::Unknown;
                }
                let type_name = self.types[id].name.clone();
                let hint = self.members_meant(id, name, calling);
                let what = if calling { "function" } else { "field" };
                self.error(member.span, format!("{type_name} has no {what} {name}{hint}"));
                Val::Unknown
            }
            Ty::Array(_, n) if name == "length" => Val::Const(Ty::usize(), Const::Int(*n as i128)),
            Ty::Slice(_) if name == "length" => Val::Value(Value { ty: Ty::usize(), place: Some(false) }),
            Ty::Slice(p) if name == "equals" => Val::Builtin(Builtin::Equals(p.to.clone())),
            Ty::Slice(p) if name == "pointer" => Val::Value(Value { ty: Ty::Pointer(p.clone()), place: Some(false) }),
            t if t.is_unknown() || matches!(t, Ty::Param(_) | Ty::Type) => Val::Unknown,
            t => {
                if let Some(ty) = self.field_of_builtin(t, name) {
                    if let Some(id) = self.declared_type(t) {
                        self.refers_to_member(member.span, id, name);
                    }
                    return Val::Value(Value { ty, place: Some(false) });
                }
                if let Some((id, decl)) = self.function_of_builtin(t, name) {
                    self.refers_to_any(member.span, &[decl]);
                    if !self.receives(decl, id, t) {
                        let shown = self.show(t);
                        self.error(
                            member.span,
                            format!("{name} has no receiver: it is called on the type, `{shown}.{name}`"),
                        );
                        return Val::Unknown;
                    }
                    if self.decls[decl].decl.qualifiers.builtin {
                        return Val::Builtin(Builtin::Text);
                    }
                    return self.function_val(vec![decl], Some(id), true);
                }
                let shown = self.show(t);
                let what = if calling { "function" } else { "field" };
                self.error(member.span, format!("{shown} has no {what} {name}"));
                Val::Unknown
            }
        }
    }

    /// Whether a function of a type can be called on a value of it.
    fn receives(&mut self, decl: DeclId, id: TypeId, of: &Ty) -> bool {
        match self.signature(decl, Some(id)).params.first().map(|p| &p.ty) {
            Some(Ty::Pointer(p)) => p.to == *of || p.to.is_unknown(),
            Some(t) => t == of || t.is_unknown(),
            None => false,
        }
    }

    // --------------------------------------------------------------- calls

    fn check_call(&mut self, e: &Expr, callee: &Expr, args: &[Expr], expected: Option<&Ty>) -> Val {
        self.choosing_once(|c| c.check_call_once(e, callee, args, expected))
    }

    fn check_call_once(&mut self, e: &Expr, callee: &Expr, args: &[Expr], expected: Option<&Ty>) -> Val {
        if self.is_called_here(args) {
            self.shows_called(callee);
            return Val::Unknown;
        }
        // Output: one text, or a formatted string.
        if self.std_path(callee).is_some_and(|p| p == ["std", "io", "stdout", "print"]) {
            self.check_expr(callee, None);
            let [arg] = args else {
                self.error(e.span, "print takes one argument: a value goes inside the text, as in `f\"{x}\"`");
                return Val::Value(Value::of(Ty::Void));
            };
            self.formatting = matches!(arg.kind, ExprKind::Format(_));
            let v = self.value_of(arg, Some(&Ty::Str));
            if !matches!(arg.kind, ExprKind::Format(_)) && !self.assignable(&v, &Ty::Str) {
                let shown = self.show(&v.ty);
                let text = super::flow::render(arg);
                let hint = if matches!(v.ty, Ty::StringN(_)) {
                    "`.text()` gives its text".to_string()
                } else {
                    format!("write `f\"{{{text}}}\"`")
                };
                self.error(arg.span, format!("print takes text, not {shown}: {hint}"));
            }
            return Val::Value(Value::of(Ty::Void));
        }
        let called = self.callee(callee, args, e.span);
        self.refers_to_callee(callee, &called);
        match called {
            Val::Func { decl, instance, receiver } => self.call_function(e, decl, instance, receiver, args),
            Val::Generic(decl) => {
                let values: Vec<Const> = args.iter().map(|a| self.comptime_argument(a)).collect();
                if let Some(message) =
                    self.arguments_meant(decl, args.len()).or_else(|| self.wrong_argument(decl, &values))
                {
                    self.error(e.span, message);
                    return Val::Type(Ty::Unknown);
                }
                let id = self.instantiate(decl, values);
                self.uses_of_types.push((id, e.span));
                Val::Type(Ty::Named(id))
            }
            Val::BuiltinGeneric(name) => {
                let values: Vec<Const> = args.iter().map(|a| self.comptime_argument(a)).collect();
                Val::Type(self.builtin_generic(name, &values, e.span))
            }
            Val::Builtin(builtin) => self.call_builtin(e, builtin, args, expected),
            Val::Const(_, Const::Symbol(s)) if &*s == "@target.has_float" => {
                let value = self.has_float(args, e.span).map_or(Const::Unknown, Const::Bool);
                Val::Const(Ty::Bool, value)
            }
            Val::Const(_, Const::Symbol(s)) if &*s == "@build.has_option" => {
                for arg in args {
                    self.expect(arg, &Ty::Str);
                }
                let value = match args.first().map(|a| self.comptime_eval(a, Some(&Ty::Str), "")) {
                    Some(Const::Str(name)) => {
                        Const::Bool(ty::build().option(&String::from_utf8_lossy(&name)).is_some())
                    }
                    _ => Const::Unknown,
                };
                Val::Const(Ty::Bool, value)
            }
            Val::Value(Value { ty: Ty::Function(sig), .. }) => {
                if args.len() != sig.params.len() {
                    self.error(e.span, format!("expected {} arguments, found {}", sig.params.len(), args.len()));
                }
                for (arg, param) in args.iter().zip(&sig.params) {
                    self.expect(arg, param);
                }
                let name = super::flow::render(callee);
                if let Some(message) = self.unknown_function(callee) {
                    self.error(callee.span, message);
                }
                if let Some(errs) = &sig.fails {
                    self.register_failure(e.span, errs.clone(), Some(name));
                }
                Val::Value(Value::of(sig.returns.clone()))
            }
            other => {
                let what = match &other {
                    Val::Value(v) if !v.ty.is_unknown() && !matches!(v.ty, Ty::Param(_)) => Some(v.ty.clone()),
                    Val::Const(ty, _) if !ty.is_unknown() => Some(ty.clone()),
                    _ => None,
                };
                let name = super::flow::render(callee);
                if let Some(ty) = what {
                    let shown = self.show(&ty);
                    let hint = if args.is_empty() && matches!(callee.kind, ExprKind::Member(..)) {
                        ": it is read without parentheses"
                    } else {
                        ""
                    };
                    self.error(callee.span, format!("{name} is not a function, but a value of type {shown}{hint}"));
                } else if let Val::Type(t) = &other
                    && !matches!(t, Ty::Param(_) | Ty::Unknown)
                {
                    let structure = matches!(t, Ty::Named(id) if self.types[*id].kind == TypeKind::Struct);
                    let how = if structure {
                        format!("a value is built with `{name} {{ ... }}`")
                    } else {
                        format!("a conversion is `{name}.from(...)`")
                    };
                    self.error(callee.span, format!("{name} is a type, not a function: {how}"));
                }
                // A function the compiler does not know: an address passed
                // to it may be an out parameter, which assigns.
                for arg in args {
                    if let Some((span, field)) = self.tracked_address(arg)
                        && matches!(arg.kind, ExprKind::Unary(UnaryOp::AddressOf, _))
                    {
                        self.no_read += 1;
                        self.check_expr(arg, None);
                        self.no_read -= 1;
                        self.flow_assign(span, field.as_deref(), arg.span);
                        continue;
                    }
                    // `string(N).format`, where N is still open.
                    self.formatting = matches!(arg.kind, ExprKind::Format(_))
                        && matches!(&callee.kind, ExprKind::Member(_, f) if f.name == "format");
                    self.check_expr(arg, None);
                }
                self.formatting = false;
                Val::Unknown
            }
        }
    }

    /// A comptime argument of a type: a type, or a value known at compile
    /// time.
    fn comptime_argument(&mut self, arg: &Expr) -> Const {
        match self.check_expr(arg, None) {
            Val::Type(t) => Const::Type(t),
            _ => self.comptime_eval(arg, None, ""),
        }
    }

    fn call_function(
        &mut self,
        e: &Expr,
        decl: DeclId,
        instance: Option<TypeId>,
        receiver: bool,
        args: &[Expr],
    ) -> Val {
        let entry = &self.decls[decl].decl;
        let name = decl_name(entry).map(|n| n.name.clone()).unwrap_or_default();
        if entry.qualifiers.annotations.iter().any(|(a, _)| matches!(a, ast::Annotation::Interrupt(_))) {
            self.error(e.span, "an interrupt handler is called by the hardware only");
        }
        // Already reported: its type leads back to this call.
        let endless = self.resolving.contains(&decl);
        let mut info = self.signature(decl, instance);
        let skip = receiver as usize;
        let count = info.params.len().saturating_sub(skip);
        if args.len() != count && !endless {
            self.error(e.span, format!("{name} takes {count} argument{}, found {}", plural(count), args.len()));
        }
        if receiver && let Some(r) = self.receiver.take() {
            let first = info.params.first().map(|p| p.ty.clone());
            self.check_receiver(&name, &r, first.as_ref(), e.span);
        }
        let mut bound: Vec<(String, Const)> = Vec::new();
        for (i, arg) in args.iter().enumerate() {
            let Some(param) = info.params.get(i + skip).cloned() else { break };
            if param.type_param {
                let value = match self.check_expr(arg, None) {
                    Val::Type(t) => Const::Type(t),
                    Val::Unknown => Const::Unknown,
                    _ => {
                        self.error(arg.span, format!("{} is a type parameter: the argument is a type", param.name));
                        Const::Unknown
                    }
                };
                bound.push((param.name, value));
                info = self.specialized_signature(decl, instance, &bound, e.span);
                continue;
            }
            let ty = param.ty.clone();
            // Passing an address to an out parameter is how an immutable
            // variable declared undefined gets its one assignment.
            // Any other must be one that can be written.
            let plain = self.with_plain_members(arg);
            let arg = &plain;
            let tracked = self.tracked_address(arg);
            if let (Ty::Pointer(p), ExprKind::Unary(UnaryOp::AddressOf, inner)) = (&ty, &arg.kind)
                && let Some((span, field)) = &tracked
                && p.access == Access::Out
            {
                self.no_read += 1;
                let target = self.value_of(inner, Some(&p.to));
                self.no_read -= 1;
                if let Some(message) = self.no_address(inner) {
                    self.error(arg.span, message);
                }
                self.coerce(&Value::of(target.ty), &p.to, arg.span);
                self.flow_assign(*span, field.as_deref(), arg.span);
                continue;
            }
            if let (Ty::Pointer(p), Some((span, field))) = (&ty, tracked) {
                self.no_read += 1;
                self.expect(arg, &ty);
                self.no_read -= 1;
                if p.access == Access::Out {
                    self.flow_assign(span, field.as_deref(), arg.span);
                } else {
                    let mode = mode_name(p.access);
                    let f = name.clone();
                    self.flow_read(span, field.as_deref(), arg.span, |n, w| {
                        format!("{n} is not assigned{w}, and {f} reads it through {mode}")
                    });
                }
                continue;
            }
            self.expect(arg, &ty);
            // The argument of a comptime parameter is known at compile time.
            if param.comptime {
                let value = self.comptime_eval(arg, Some(&ty), "");
                bound.push((param.name, value));
                info = self.specialized_signature(decl, instance, &bound, e.span);
            }
        }
        self.check_specialization(decl, instance, &bound, e.span);
        if let Some((Builtin::Atomic(_), typed)) = self.provided(decl)
            && let Some(Ty::Pointer(p)) = info.params.get(typed as usize).map(|p| &p.ty)
        {
            let of = p.to.clone();
            self.check_atomic_access(&of, e.span);
        }
        if let Some(errs) = self.call_errors(decl) {
            self.register_failure(e.span, errs, Some(name));
        }
        let returns = info.returns;
        if returns == Ty::Never {
            self.flow_stop();
        }
        Val::Value(Value::of(returns))
    }

    /// Whether a callee is a function the compiler does not know: left out
    /// of the example, or in the standard library.
    pub fn callee_unknown(&mut self, callee: &Expr, args: &[Expr]) -> bool {
        let saved = self.diags.len();
        let flow = self.flow.clone();
        let receiver = self.receiver.take();
        let (val, _) = self.callee_of(callee, args);
        self.diags.truncate(saved);
        self.flow = flow;
        self.receiver = receiver;
        matches!(val, Val::Unknown) || matches!(val, Val::Value(v) if v.ty.is_unknown())
    }

    /// The receiver of a call: a pointer receiver writes only a `mut`
    /// value, and reads only an assigned one.
    fn check_receiver(&mut self, f: &str, r: &super::Receiver, first: Option<&Ty>, span: crate::source::Span) {
        let x = r.name.clone();
        match first {
            Some(Ty::Pointer(q)) => {
                let mode = mode_name(q.access);
                if let Some(message) = &r.no_address {
                    self.error(span, message.clone());
                }
                if q.access.writes() && !r.pointer {
                    if r.comptime {
                        self.error(span, format!("{f} takes {mode}, and {x} is read-only"));
                    } else if r.writable == Some(false) {
                        self.error(span, format!("{f} takes {mode}, and {x} is not mut"));
                    }
                }
                if let Some(t) = r.tracked {
                    if q.access == Access::Out {
                        self.flow_assign(t, None, span);
                    } else {
                        let f = f.to_string();
                        self.flow_read(t, None, span, |n, w| format!("{f} reads {n}, which is not assigned{w}"));
                    }
                }
            }
            _ => {
                if let Some(t) = r.tracked {
                    let f = f.to_string();
                    self.flow_read(t, None, span, |n, w| format!("{f} reads {n}, which is not assigned{w}"));
                }
            }
        }
    }

    /// `&x` or `&x.field` of a tracked local, or an `out` parameter passed
    /// on: what passing it to a pointer parameter reads or assigns.
    fn tracked_address(&self, arg: &Expr) -> Option<(crate::source::Span, Option<String>)> {
        match &arg.kind {
            ExprKind::Unary(UnaryOp::AddressOf, inner) => match &inner.kind {
                ExprKind::Name(n) => {
                    let span = self.tracked_local(n)?;
                    (!self.tracked[&span].out).then_some((span, None))
                }
                ExprKind::Member(base, m) => match &base.kind {
                    ExprKind::Name(n) => Some((self.tracked_local(n)?, Some(m.name.clone()))),
                    _ => None,
                },
                _ => None,
            },
            ExprKind::Name(n) => {
                let span = self.tracked_local(n)?;
                self.tracked[&span].out.then_some((span, None))
            }
            _ => None,
        }
    }

    fn call_builtin(&mut self, e: &Expr, builtin: Builtin, args: &[Expr], expected: Option<&Ty>) -> Val {
        let one = |c: &mut Self, what: &str| -> Option<Expr> {
            if args.len() != 1 {
                c.error(e.span, format!("{what} takes one argument"));
            }
            args.first().cloned()
        };
        match builtin {
            Builtin::Assert => {
                if let Some(arg) = one(self, "assert") {
                    let outer = std::mem::replace(&mut self.in_assertion, true);
                    let before = self.diags.len();
                    self.expect(&arg, &Ty::Bool);
                    let mistaken = self.diags.len() > before;
                    self.check_assertion_effects(&arg);
                    // A condition known at compile time is checked now; at
                    // module level, it must be known.
                    let value = if self.module_level || reads_stack_size(&arg) {
                        let errors = self.diags.len();
                        let value = self.comptime_eval(&arg, Some(&Ty::Bool), "");
                        // Nothing checks it later. In a snippet, a name can
                        // be missing.
                        if value == Const::Unknown
                            && errors == self.diags.len()
                            && self.speculative == 0
                            && !reads_stack_size(&arg)
                            && !self.modules[self.ctx.module].snippet
                        {
                            self.error(arg.span, "the compiler cannot compute this condition yet");
                        }
                        value
                    } else {
                        self.fold(&arg, Some(&Ty::Bool))
                    };
                    if value == Const::Bool(false) && !mistaken {
                        self.error(arg.span, "the assertion is false");
                    }
                    self.in_assertion = outer;
                }
                Val::Value(Value::of(Ty::Void))
            }
            Builtin::Text | Builtin::Arch(_) => {
                let (name, ty) = match builtin {
                    Builtin::Text => ("text", Ty::Str),
                    Builtin::Arch(f) => (f, Ty::Void),
                    _ => unreachable!(),
                };
                if !args.is_empty() {
                    self.error(e.span, format!("{name} takes no argument"));
                }
                Val::Value(Value::of(ty))
            }
            Builtin::Equals(of) => {
                if let Some(message) = self.equality_error(&of) {
                    self.error(e.span, message);
                } else {
                    let called = self.equalities(&of);
                    self.check_operators_called(called, e.span);
                }
                if let Some(arg) = one(self, "equals") {
                    // Only read: `in` is enough.
                    self.expect(&arg, &Ty::slice(of, Access::In));
                }
                Val::Value(Value::of(Ty::Bool))
            }
            Builtin::SliceInit(of) => self.check_slice_init(e, &of, args),
            // Declared in Jack, they are called as functions.
            Builtin::Atomic(_) | Builtin::Math(_) => Val::Unknown,
            Builtin::Aarch64(f) => {
                let params: &[Ty] = match f {
                    "read_register" => &[Ty::Str],
                    "write_register" => &[Ty::Str, Ty::Bits(64)],
                    "clean_data" | "invalidate_data" => &[Ty::usize()],
                    "semihosting_call" => &[Ty::usize(), Ty::usize()],
                    "hypervisor_call" | "secure_monitor_call" => &[Ty::usize(), Ty::usize(), Ty::usize(), Ty::usize()],
                    _ => &[],
                };
                if args.len() != params.len() {
                    let plural = if params.len() == 1 { "argument" } else { "arguments" };
                    self.error(e.span, format!("{f} takes {} {plural}, found {}", params.len(), args.len()));
                }
                for (arg, param) in args.iter().zip(params) {
                    self.expect(arg, param);
                }
                if let (Some(name), Some(Ty::Str)) = (args.first(), params.first()) {
                    self.register_name(name);
                }
                Val::Value(Value::of(match f {
                    "read_register" => Ty::Bits(64),
                    "semihosting_call" | "hypervisor_call" | "secure_monitor_call" => Ty::usize(),
                    _ => Ty::Void,
                }))
            }
            Builtin::Format(capacity) => {
                if let Some(arg) = one(self, "format") {
                    self.check_format_bound(&arg, capacity, e.span);
                }
                Val::Value(Value::of(Ty::StringN(capacity)))
            }
            Builtin::Panic => {
                if let Some(arg) = one(self, "panic") {
                    self.expect(&arg, &Ty::Str);
                }
                self.flow_stop();
                Val::Value(Value::of(Ty::Never))
            }
            Builtin::UnionMember { union, payload } => {
                if let Some(arg) = one(self, "a union member") {
                    self.expect(&arg, &payload);
                }
                Val::Value(Value::of(Ty::Named(union)))
            }
            Builtin::From(mut target) => {
                if let Some(arg) = one(self, "from") {
                    let mut source = self.value_of(&arg, literal_bytes(&arg).as_ref());
                    if source.ty == Ty::IntLiteral && matches!(target, Ty::Bits(_)) {
                        // The literal has the type itself.
                        source = self.value_of(&arg, Some(&target));
                    }
                    if matches!(target, Ty::Slice(_) | Ty::Str) {
                        self.check_viewed(&arg, &source);
                    }
                    // A literal is a character by its code, a u8.
                    if (&target, &source.ty) == (&Ty::Char, &Ty::IntLiteral) {
                        let errors = self.diags.len();
                        self.value_of(&arg, Some(&Ty::Int { signed: false, bits: 8 }));
                        for diag in &mut self.diags[errors..] {
                            diag.message = diag.message.replace("does not fit in u8", "does not fit in char");
                        }
                    }
                    if let ExprKind::Call(callee, _) = &e.kind {
                        self.refers_to_conversion(callee, &target, "from", &source.ty);
                    }
                    self.check_conversion(&target, &source.ty, arg.span);
                    self.check_reinterpretation(&target, &source.ty, &arg, e.span);
                    if let Some(errs) = self.conversion_errors(&target, &source.ty) {
                        self.register_failure(e.span, errs, None);
                    }
                    if let (Ty::Named(id), Ty::Pointer(_)) = (&target, &source.ty)
                        && self.optional_pointer(*id)
                    {
                        let shown = self.show(&target);
                        let message = format!("{shown}.from takes an address: `{shown}.some(p)` takes a pointer");
                        self.error(arg.span, message);
                    }
                    target = keep_qualifiers(target, &source);
                }
                let _ = expected;
                Val::Value(Value::of(target))
            }
            Builtin::Literal(target) => {
                if let Some(arg) = one(self, "from") {
                    let source = self.value_of(&arg, Some(&target));
                    if source.ty == Ty::FloatLiteral && target.is_integer() {
                        let shown = self.show(&target);
                        self.error(arg.span, format!("a floating-point literal does not convert to {shown}"));
                    }
                }
                Val::Value(Value::of(target))
            }
            Builtin::Truncate(target) => {
                if let Some(arg) = one(self, "truncate") {
                    let source = self.value_of(&arg, None);
                    if let ExprKind::Call(callee, _) = &e.kind {
                        self.refers_to_conversion(callee, &target, "truncate", &source.ty);
                    }
                    let other = matches!(target, Ty::Bits(_) | Ty::Bool | Ty::Char | Ty::Float { .. });
                    if other || matches!(target, Ty::Str | Ty::StringN(_)) {
                        let shown = self.show(&target);
                        self.error(e.span, format!("truncate gives an integer, not {shown}"));
                    } else if !source.ty.is_unknown() && !source.ty.is_integer() && !matches!(source.ty, Ty::Param(_)) {
                        let shown = self.show(&source.ty);
                        self.error(arg.span, format!("truncate takes an integer, not {shown}"));
                    } else if matches!(source.ty, Ty::Int { .. })
                        && matches!(self.declared_conversion(&target, "truncate", &source.ty), Some(Declared::No))
                    {
                        self.error(e.span, "truncate cannot widen, use from");
                    }
                }
                Val::Value(Value::of(target))
            }
        }
    }

    /// Whether a type is an enum or a union.
    fn is_value(&self, id: TypeId) -> bool {
        matches!(self.types[id].kind, TypeKind::Enum | TypeKind::Union)
    }

    fn is_struct(&self, ty: &Ty) -> bool {
        matches!(ty, Ty::Named(id) if self.types[*id].kind == TypeKind::Struct)
    }

    fn backing_of(&self, ty: &Ty) -> Option<Ty> {
        if let Ty::Named(id) = ty { self.types[*id].backing.clone() } else { None }
    }

    /// `T.from(x)`: between numbers it keeps the value, between bits and
    /// other types it keeps the bits (see "Conversions").
    fn check_conversion(&mut self, to: &Ty, from: &Ty, span: Span) {
        let literal = matches!(from, Ty::IntLiteral | Ty::FloatLiteral);
        if literal && (matches!(to, Ty::Slice(_) | Ty::Str | Ty::Bool) || (to, from) == (&Ty::Char, &Ty::FloatLiteral))
        {
            let (from, to) = (self.show(from), self.show(to));
            self.error(span, format!("{from} does not convert to {to}"));
        }
        if let (Ty::FloatLiteral, Ty::Bits(n)) = (from, to)
            && ty::float_of_width(*n).is_none()
        {
            self.error(span, format!("no floating-point literal has {n} bits: b16, b32 and b64 take one"));
        }
        if to.is_unknown() || from.is_unknown() || literal {
            return;
        }
        let widths = |c: &mut Self, a: &Ty, b: &Ty| {
            let width = |t: &Ty| if *t == Ty::Bool { Some(1) } else { t.bit_width() };
            if let (Some(x), Some(y)) = (width(a), width(b))
                && x != y
            {
                let (a, b) = (c.show(a), c.show(b));
                c.error(span, format!("{a} and {b} have different widths"));
            }
        };
        let declared = match from {
            // The language converts the other formats.
            Ty::Float { exponent, mantissa }
                if to != from && !ty::has_format(*exponent, *mantissa) && !matches!(to, Ty::Bool | Ty::Char) =>
            {
                None
            }
            Ty::Int { .. } | Ty::Bits(_) | Ty::Char | Ty::Bool | Ty::Float { .. } | Ty::Str | Ty::StringN(_) => {
                self.declared_conversion(to, "from", from)
            }
            // The text is only read, and an array is viewed.
            Ty::Slice(_) | Ty::Array(..)
                if *to == Ty::Str
                    && let Some(of) = q_elem(from) =>
            {
                self.declared_conversion(to, "from", &Ty::slice(of, Access::In))
            }
            Ty::Pointer(_) if matches!(to, Ty::Str | Ty::StringN(_)) => Some(Declared::No),
            _ if matches!(to, Ty::StringN(_)) => Some(Declared::No),
            _ => None,
        };
        match (to, from) {
            _ if matches!(declared, Some(Declared::Yes(_))) => {}
            (Ty::Bits(_), Ty::Int { .. } | Ty::Float { .. } | Ty::Char | Ty::Bool | Ty::Bits(_))
            | (Ty::Int { .. } | Ty::Float { .. } | Ty::Char | Ty::Bool, Ty::Bits(_)) => widths(self, from, to),
            (Ty::Str, Ty::Slice(_) | Ty::Array(..))
                if let Some(of) = q_elem(from)
                    && of.bit_width().is_some_and(|w| w != 8) =>
            {
                widths(self, &of, &Ty::Char)
            }
            _ if declared.is_some() || matches!((to, from), (Ty::Slice(_), Ty::Pointer(_) | Ty::StringN(_))) => {
                let hint = match (to, from) {
                    (Ty::Str | Ty::Slice(_), Ty::StringN(_)) => ": `.text()` gives its text".to_string(),
                    (Ty::StringN(_), Ty::Str) => format!(": `{}.format` builds it", self.show(to)),
                    (Ty::Str, Ty::Pointer(p)) if p.to == Ty::Char => ": `str.from_c` reads text from C".into(),
                    (Ty::Str, Ty::Slice(_) | Ty::Array(..)) => ": go through `b8[]`".into(),
                    _ => String::new(),
                };
                let (from, to) = (self.show(from), self.show(to));
                self.error(span, format!("{from} does not convert to {to}{hint}"));
            }
            (Ty::Slice(p), Ty::Str) => widths(self, &Ty::Char, &p.to),
            (Ty::Slice(p), Ty::Slice(_) | Ty::Array(_, _)) => {
                if let Some(from_elem) = q_elem(from) {
                    widths(self, &from_elem, &p.to);
                    if !same(&from_elem, &p.to)
                        && let Some(reason) = self.no_view(&p.to, &from_elem)
                    {
                        self.error(span, reason);
                    }
                }
            }
            (_, Ty::Type | Ty::Function(_) | Ty::Void)
            | (Ty::Slice(_) | Ty::Str, Ty::Int { .. } | Ty::Bits(_) | Ty::Float { .. } | Ty::Bool | Ty::Char)
            | (
                Ty::Int { .. } | Ty::Bits(_) | Ty::Float { .. } | Ty::Char | Ty::Bool,
                Ty::Slice(_) | Ty::Str | Ty::StringN(_),
            )
            | (Ty::Int { .. } | Ty::Float { .. }, Ty::Bool) => {
                let (from, to) = (self.show(from), self.show(to));
                self.error(span, format!("{from} does not convert to {to}"));
            }
            (t, other) | (other, t) if self.is_struct(t) && !matches!(other, Ty::Array(..)) => {
                // A structure converts to its bits, or to bytes.
                let bits = match self.backing_of(t) {
                    Some(word) => word.bit_width(),
                    None => self.layout(t).map(|l| l.bits as u32),
                };
                match other {
                    _ if same(to, from) => {}
                    Ty::Bits(n) => {
                        if let Some(bits) = bits
                            && bits != *n
                        {
                            let (to, shown) = (self.show(to), self.show(from));
                            self.error(span, format!("{shown} and {to} have different widths"));
                        }
                    }
                    _ => {
                        let (from, to) = (self.show(from), self.show(to));
                        self.error(span, format!("{from} does not convert to {to}: go through bits or bytes"));
                    }
                }
            }
            // Nor does an enum convert to another, or a union to its bytes.
            (Ty::Named(a), Ty::Named(b)) if !same(to, from) && (self.is_value(*a) && self.is_value(*b)) => {
                let (from, to) = (self.show(from), self.show(to));
                self.error(span, format!("{from} does not convert to {to}"));
            }
            (Ty::Named(id), Ty::Bits(_) | Ty::Int { .. }) | (Ty::Bits(_) | Ty::Int { .. }, Ty::Named(id))
                if self.types[*id].kind == TypeKind::Union && !self.optional_pointer(*id) =>
            {
                let (from, to) = (self.show(from), self.show(to));
                self.error(span, format!("{from} does not convert to {to}"));
            }
            // Nor does a float, whatever the backing type of an enum.
            (Ty::Float { .. }, Ty::Named(id)) | (Ty::Named(id), Ty::Float { .. })
                if self.types[*id].kind == TypeKind::Union
                    || self.types[*id].backing.is_some() && matches!(from, Ty::Float { .. }) =>
            {
                let (from, to) = (self.show(from), self.show(to));
                self.error(span, format!("{from} does not convert to {to}"));
            }
            // A pointer gives its address, which only `usize` holds everywhere.
            (Ty::Int { .. } | Ty::Bits(_) | Ty::Char | Ty::Bool | Ty::Float { .. }, Ty::Pointer(_))
                if *to != Ty::usize() =>
            {
                let (from, to) = (self.show(from), self.show(to));
                self.error(span, format!("{from} does not convert to {to}: `usize.from` gives its address"));
            }
            // The value of a member is a value of the backing type.
            (Ty::Int { .. } | Ty::Bits(_) | Ty::Char | Ty::Bool | Ty::Float { .. }, Ty::Named(id))
                if self.types[*id].kind == TypeKind::Enum
                    && let Some(backing) = self.types[*id].backing.clone() =>
            {
                let same_type = same(to, &backing);
                if !same_type
                    && (to.is_float()
                        || !matches!(self.declared_conversion(to, "from", &backing), Some(Declared::Yes(None))))
                    && !backing.is_unknown()
                {
                    let (from, to, backing) = (self.show(from), self.show(to), self.show(&backing));
                    self.error(
                        span,
                        format!("{from} does not convert to {to}: go through {backing}, its backing type"),
                    );
                }
            }
            (_, Ty::Named(id)) | (Ty::Named(id), _) => {
                let id = *id;
                if self.types[id].kind == TypeKind::Enum && self.types[id].backing.is_none() {
                    let other = if matches!(to, Ty::Named(_)) { from } else { to };
                    if !matches!(other, Ty::Named(_)) {
                        let name = self.types[id].name.clone();
                        self.error(span, format!("{name} has no backing type"));
                    }
                }
            }
            _ => {}
        }
    }

    /// Why memory of one type cannot be seen as another: a pattern that it
    /// does not accept, or spare bits, that a view cannot clear.
    fn no_view(&mut self, to: &Ty, from: &Ty) -> Option<String> {
        if let Some(reason) = self.rejects_patterns(to, false) {
            return Some(reason);
        }
        for ty in [to, from] {
            if self.value_mask(ty).is_some() {
                let shown = self.show(ty);
                let copied = self.show(to);
                return Some(format!("{shown} has spare bits, which a view cannot clear; copy it with {copied}.from"));
            }
        }
        None
    }

    /// `T[].init(pointer, length)`: the slice reads and writes as the
    /// pointer does.
    fn check_slice_init(&mut self, e: &Expr, of: &Ty, args: &[Expr]) -> Val {
        let Ty::Slice(slice) = of else { return Val::Unknown };
        let [pointer, length] = args else {
            self.error(e.span, "init takes a pointer and a length");
            return Val::Value(Value::of(of.clone()));
        };
        let v = self.value_of(pointer, None);
        self.expect(length, &Ty::usize());
        let ty = match &v.ty {
            Ty::Pointer(p) if same(&p.to, &slice.to) => keep_qualifiers(of.clone(), &v),
            t if t.is_unknown() => of.clone(),
            t => {
                let (found, wanted) = (self.show(t), self.show(&slice.to));
                self.error(pointer.span, format!("expected {wanted}*, found {found}"));
                of.clone()
            }
        };
        Val::Value(Value::of(ty))
    }

    /// Why no function of `std.atomic` takes these arguments.
    pub fn atomic_error(&mut self, f: &str, args: &[Expr], span: Span) {
        let count = match f {
            "load" => 1,
            "compare_exchange" => 3,
            _ => 2,
        };
        if args.len() != count {
            self.error(span, format!("{f} takes {count} argument{}, found {}", plural(count), args.len()));
        }
        let Some(pointer) = args.first() else { return };
        let of = match self.value_of(pointer, None).ty {
            Ty::Pointer(p) => {
                if !p.to.is_unknown() && !p.shared {
                    self.error(pointer.span, "std.atomic takes a pointer to shared data");
                } else if !p.to.is_unknown() && f != "load" && !p.access.writes() {
                    self.error(pointer.span, format!("{f} writes, and this pointer only reads"));
                }
                p.to.clone()
            }
            t if t.is_unknown() => return,
            t => {
                let shown = self.show(&t);
                self.error(pointer.span, format!("std.atomic takes a pointer to shared data, not {shown}"));
                return;
            }
        };
        if of.is_unknown() {
            return;
        }
        let shown = self.show(&of);
        let wrong = match f {
            "add" | "sub" if !matches!(of, Ty::Int { .. }) => Some("integers"),
            "and" | "or" if !matches!(of, Ty::Bits(_)) => Some("bits"),
            _ => None,
        };
        if let Some(wanted) = wrong {
            self.error(span, format!("{f} works on {wanted}, not {shown}"));
        } else if self.check_atomic_access(&of, span) && !matches!(of, Ty::Int { .. } | Ty::Bits(_) | Ty::Bool) {
            self.error(span, format!("the type comes first for {shown}: `{f}({shown}, ...)`"));
        }
        for arg in args.iter().skip(1) {
            self.expect(arg, &of);
        }
    }

    /// Whether the target has atomic accesses to a type; reports that it
    /// has not.
    fn check_atomic_access(&mut self, of: &Ty, span: Span) -> bool {
        let single = of.is_unknown()
            || matches!(of, Ty::Param(_))
            || self.is_single(of) && !matches!(of, Ty::Bits(n) if !n.is_power_of_two() || *n < 8);
        if !single {
            let shown = self.show(of);
            self.error(span, format!("the target has no atomic access to {shown}"));
        }
        single
    }

    /// The name of a system register, which the instruction holds.
    pub fn register_name(&mut self, e: &Expr) -> Option<String> {
        let Const::Str(name) = self.comptime_eval(e, Some(&Ty::Str), "a register's name") else { return None };
        let valid = |c: &u8| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_';
        if name.is_empty() || !name.iter().all(valid) {
            self.error(e.span, "a register's name is in lowercase, such as \"vbar_el1\"");
            return None;
        }
        Some(String::from_utf8_lossy(&name).into_owned())
    }

    /// Why no function of `std.math` takes these arguments.
    pub fn math_error(&mut self, f: &str, args: &[Expr], span: Span) {
        let rounds = !f.contains('_');
        let count = if rounds { 1 } else { 2 };
        if args.len() != count {
            let plural = if count == 1 { "argument" } else { "arguments" };
            self.error(span, format!("{f} takes {count} {plural}, found {}", args.len()));
            return;
        }
        let ty = if rounds {
            self.value_of(&args[0], None).ty
        } else {
            let (a, b) = self.operands(&args[0], &args[1], None);
            match (a.ty, b.ty) {
                (Ty::IntLiteral, t) | (t, Ty::IntLiteral) => t,
                (a, b) if a.is_unknown() || b.is_unknown() => return,
                (a, b) if same(&a, &b) => a,
                (a, b) => {
                    let (a, b) = (self.show(&a), self.show(&b));
                    self.error(span, format!("{a} and {b} are different types"));
                    return;
                }
            }
        };
        match ty {
            Ty::IntLiteral | Ty::FloatLiteral => {
                let what = if rounds { "it is a literal" } else { "both are literals" };
                self.error(span, format!("{f} needs the type of an operand: {what}"));
            }
            _ if ty.is_unknown() || matches!(ty, Ty::Param(_)) => {}
            Ty::Float { .. } if rounds => {
                let shown = self.show(&ty);
                self.error(span, format!("the type comes first for {shown}: `{f}({shown}, ...)`"));
            }
            _ => {
                let shown = self.show(&ty);
                let wanted = if rounds { "floats" } else { "integers" };
                self.error(span, format!("{f} works on {wanted}, not {shown}"));
            }
        }
    }

    /// Formatting into a `string(N)`: N covers the longest text the
    /// placeholders can give (see "Formatted strings").
    fn check_format_bound(&mut self, arg: &Expr, capacity: u64, span: Span) {
        let single;
        let pieces = match &arg.kind {
            ExprKind::Format(pieces) => pieces,
            // A str formats as itself.
            _ => {
                self.expect(arg, &Ty::Str);
                single = vec![FormatPiece::Placeholder { expr: arg.clone(), options: None }];
                &single
            }
        };
        self.formatting = matches!(arg.kind, ExprKind::Format(_));
        self.value_of(arg, None);
        let mut longest: u64 = 0;
        for piece in pieces {
            let (expr, options) = match piece {
                FormatPiece::Text(text) => {
                    longest += text.len() as u64;
                    continue;
                }
                FormatPiece::Placeholder { expr, options } => (expr, options.as_deref().unwrap_or("")),
            };
            let saved = self.diags.len();
            let value = self.fold(expr, None);
            self.diags.truncate(saved);
            // What cannot be read is reported already.
            let parsed = super::options::FormatOptions::parse(options).unwrap_or_default();
            let width = parsed.width as u64;
            let bound = match (self.quiet_value_type(expr), value) {
                (Ty::Int { .. } | Ty::IntLiteral, Const::Int(v)) if options.is_empty() => v.to_string().len() as u64,
                (Ty::Int { signed, bits }, _) => {
                    let most = match parsed.base {
                        Some('x') => bits as u64 / 4,
                        Some(_) => bits as u64,
                        _ => (if signed { 1u128 << (bits - 1) } else { (1u128 << bits) - 1 }).to_string().len() as u64,
                    };
                    most + signed as u64
                }
                (Ty::Bits(n), _) => match parsed.base {
                    Some('x') => (n as u64).div_ceil(4),
                    Some(_) => n as u64,
                    None => 2 + (n as u64).div_ceil(4),
                },
                // The shortest form has at most 17 digits; with a number of
                // decimals, every digit of the integer part.
                (Ty::Float { exponent, .. }, _) => match parsed.decimals {
                    Some(decimals) => 3 + (1u64 << (exponent - 1)) * 30103 / 100_000 + 1 + decimals as u64,
                    None => 24,
                },
                (Ty::Bool, _) => 5,
                (Ty::Char, _) => 1,
                (Ty::StringN(n), _) => n,
                (Ty::Named(id), _) if self.types[id].kind == TypeKind::Enum => {
                    let members = self.members(id);
                    members.iter().filter_map(|m| m.name.as_ref()).map(|n| n.len() as u64).max().unwrap_or(0)
                }
                (Ty::Str, Const::Str(s)) => s.len() as u64,
                (Ty::Str | Ty::Slice(_), _) => {
                    let name = super::flow::render(expr);
                    self.error(expr.span, format!("the length of {name} has no bound"));
                    return;
                }
                _ => return,
            };
            // A width is a least length.
            longest += bound.max(width);
        }
        if longest > capacity {
            self.error(span, format!("needs up to {longest} bytes, and string({capacity}) holds {capacity}"));
        }
    }

    /// An assertion's condition has no side effects, so that removing the
    /// assertion does not change the program (see "Assertions").
    pub fn check_assertion_effects(&mut self, e: &Expr) {
        if self.reads_register(e) {
            self.error(e.span, "the condition reads a register: a condition has no side effects");
            return;
        }
        match &e.kind {
            ExprKind::Call(callee, args) => {
                let saved = self.diags.len();
                let (callee_val, _) = self.callee_of(callee, args);
                self.diags.truncate(saved);
                let receiver = match (&callee_val, &callee.kind) {
                    (Val::Func { receiver: true, .. } | Val::Builtin(_), ExprKind::Member(base, _)) => Some(&**base),
                    _ => None,
                };
                if let Val::Func { decl, instance, .. } = callee_val {
                    let name = decl_name(&self.decls[decl].decl).map(|n| n.name.clone()).unwrap_or_default();
                    if self.decls[decl].decl.qualifiers.external.is_some() {
                        self.error(e.span, format!("{name} is an external function: a condition has no side effects"));
                    }
                    let info = self.signature(decl, instance);
                    for (arg, param) in receiver.into_iter().chain(args).zip(&info.params) {
                        let (Ty::Pointer(p) | Ty::Slice(p)) = &param.ty else { continue };
                        let target = match &arg.kind {
                            ExprKind::Unary(UnaryOp::AddressOf, inner) => super::flow::render(inner),
                            _ => super::flow::render(arg),
                        };
                        if p.access.writes() {
                            self.error(e.span, format!("{name} writes through {target}"));
                        } else if p.volatile {
                            self.error(
                                e.span,
                                format!("the condition reads a register: {name} reads through {target}"),
                            );
                        }
                    }
                }
                match callee_val {
                    Val::Builtin(Builtin::Atomic(name)) if name != "load" => {
                        self.error(e.span, format!("{name} writes: a condition has no side effects"));
                    }
                    Val::Builtin(Builtin::Arch(name) | Builtin::Aarch64(name)) => {
                        self.error(e.span, format!("{name} acts on the processor: a condition has no side effects"));
                    }
                    _ => {}
                }
                for arg in receiver.into_iter().chain(args) {
                    self.check_assertion_effects(arg);
                }
            }
            // The address of a register is not read; an index on the way is.
            ExprKind::Unary(UnaryOp::AddressOf, inner) => {
                let mut place = &**inner;
                loop {
                    match &place.kind {
                        ExprKind::Member(base, _) | ExprKind::Paren(base) => place = base,
                        ExprKind::Index(base, index) => {
                            self.check_assertion_effects(index);
                            place = base;
                        }
                        _ => break,
                    }
                }
            }
            ExprKind::Unary(_, inner)
            | ExprKind::Paren(inner)
            | ExprKind::Member(inner, _)
            | ExprKind::NamedMember(inner, _)
            | ExprKind::Try(inner) => self.check_assertion_effects(inner),
            ExprKind::Binary(_, l, r) | ExprKind::Index(l, r) => {
                self.check_assertion_effects(l);
                self.check_assertion_effects(r);
            }
            ExprKind::Slice(base, low, high) => {
                for part in [Some(base), low.as_ref(), high.as_ref()].into_iter().flatten() {
                    self.check_assertion_effects(part);
                }
            }
            ExprKind::If { condition, then, otherwise } => {
                for part in [condition, then, otherwise] {
                    self.check_assertion_effects(part);
                }
            }
            ExprKind::Catch { expr, handler, .. } => {
                self.check_assertion_effects(expr);
                if let CatchHandler::Value(fallback) = &**handler {
                    self.check_assertion_effects(fallback);
                }
            }
            _ => {}
        }
    }

    /// Whether evaluating a place reads a volatile one: a register.
    pub fn reads_register(&mut self, e: &Expr) -> bool {
        let base = match &e.kind {
            ExprKind::Paren(inner) => return self.reads_register(inner),
            ExprKind::Member(base, _) | ExprKind::Index(base, _) | ExprKind::Unary(UnaryOp::Deref, base) => base,
            _ => return false,
        };
        let volatile = match self.ty_of(base, None) {
            Ty::Pointer(p) => p.volatile,
            // Its length and its pointer are not registers.
            Ty::Slice(p) => p.volatile && matches!(e.kind, ExprKind::Index(..)),
            _ => false,
        };
        volatile || !matches!(e.kind, ExprKind::Unary(..)) && self.reads_register(base)
    }

    /// `.from` between views of memory: a pointer made from an address or
    /// from an array, and copies between a structure and bytes (see
    /// "Pointers", "Conversions" and "Memory-mapped I/O").
    fn check_reinterpretation(&mut self, to: &Ty, from: &Ty, arg: &Expr, span: Span) {
        if to.is_unknown() || from.is_unknown() {
            return;
        }
        let is_byte = |t: &Ty| matches!(t, Ty::Bits(8) | Ty::Int { bits: 8, .. });
        match (to, from) {
            (Ty::Pointer(p), f) if f.is_integer() => {
                let address = self.comptime_eval(arg, Some(&Ty::usize()), "the address must be known at compile time");
                if address == Const::Int(0) {
                    self.error(arg.span, "address 0 is not a pointer");
                }
                let align = self.align_of(&p.to);
                if let Const::Int(a) = address
                    && a % align as i128 != 0
                {
                    let shown = self.show(&p.to);
                    self.error(arg.span, format!("{a:#x} is not a multiple of {align}, the alignment of {shown}"));
                }
                if p.volatile
                    && let Some(reason) = self.register_error(&p.to)
                {
                    self.error(span, reason);
                }
            }
            (Ty::Pointer(p), Ty::Pointer(q)) if matches!(q.to, Ty::Array(..)) || !same(&p.to, &q.to) => {
                self.check_view(&p.to, &q.to, arg, span);
            }
            _ => {
                for side in [to, from] {
                    if let Ty::Named(id) = side
                        && self.types[*id].kind == TypeKind::Struct
                        && !same(to, from)
                        && self.struct_notes(*id).padded
                    {
                        let name = self.types[*id].name.clone();
                        self.error(span, format!("{name} is padded"));
                        return;
                    }
                }
                let (structure, bytes) = match (to, from) {
                    (Ty::Named(_), Ty::Array(of, n)) | (Ty::Array(of, n), Ty::Named(_)) if is_byte(of) => {
                        (if matches!(to, Ty::Named(_)) { to } else { from }, *n)
                    }
                    // An array from what has its size, or the reverse.
                    (Ty::Array(..), t) | (t, Ty::Array(..))
                        if !matches!(t, Ty::Pointer(_) | Ty::Slice(_) | Ty::Str | Ty::StringN(_)) =>
                    {
                        let (Some(a), Some(b)) = (self.layout(to), self.layout(from)) else { return };
                        if a.size != b.size {
                            let (s, shown) = (if b.size == 1 { "" } else { "s" }, self.show(to));
                            self.error(span, format!("{} byte{s}, {shown} takes {}", b.size, a.size));
                        } else if !same(to, from)
                            && let Some(reason) = self.rejects_patterns(to, true)
                        {
                            self.error(span, reason);
                        }
                        return;
                    }
                    _ => return,
                };
                if let Some(l) = self.layout(structure)
                    && l.size != bytes
                {
                    let shown = self.show(structure);
                    self.error(span, format!("{bytes} bytes, {shown} takes {}", l.size));
                }
                if matches!(to, Ty::Named(_))
                    && let Some(reason) = self.rejects_patterns(to, true)
                {
                    self.error(span, reason);
                }
            }
        }
    }

    /// `T*.from(&array)`: the array has T's size and at least its
    /// alignment, and T accepts every bit pattern.
    fn check_view(&mut self, to: &Ty, array: &Ty, arg: &Expr, span: Span) {
        if let Some(reason) = self.no_view(to, array) {
            self.error(span, reason);
            return;
        }
        let (Some(t), Some(a)) = (self.layout(to), self.layout(array)) else { return };
        let shown = self.show(to);
        if a.size != t.size {
            let s = if a.size == 1 { "" } else { "s" };
            self.error(span, format!("{} byte{s}, {shown} takes {}", a.size, t.size));
            return;
        }
        let ExprKind::Unary(UnaryOp::AddressOf, inner) = &arg.kind else {
            if a.align < t.align {
                let array = self.show(array);
                self.error(span, format!("{array} is aligned to {}, {shown} needs {}", a.align, t.align));
            }
            return;
        };
        let align = self.variable_align(inner).unwrap_or(1).max(a.align);
        if align < t.align {
            let name = path_of(inner).map_or("the array".to_string(), |p| p.last().unwrap().to_string());
            self.error(span, format!("{name} is aligned to {align}, {shown} needs {}", t.align));
        }
    }

    /// The `align(N)` declared on a variable.
    fn variable_align(&mut self, e: &Expr) -> Option<u64> {
        let ExprKind::Name(name) = &e.kind else { return None };
        if let Some(binding) = self.lookup_binding(name) {
            return match binding {
                Binding::Local { align, .. } => *align,
                _ => None,
            };
        }
        let Some(Item::Decl(id)) = self.lookup_item(self.ctx.module, name) else { return None };
        let annotations = self.decls[id].decl.qualifiers.annotations.clone();
        let ctx = self.decl_ctx(id);
        self.in_ctx(ctx, |c| c.align_annotation(&annotations))
    }

    // --------------------------------------------------- indexing, slicing

    fn check_index(&mut self, base: &Expr, index: &Expr, expected: Option<&Ty>) -> Val {
        // An unknown type causes no other error.
        let array = match (self.array_read(base, expected), expected) {
            (None, Some(t)) if t.is_unknown() && literal_array(base) => match self.own_type(base) {
                Ty::Array(_, n) => Some(Ty::Array(Ty::Unknown.into(), n)),
                _ => None,
            },
            (array, _) => array,
        };
        let mut b = self.check_expr(base, array.as_ref());
        if let Val::Const(ty, c) = b {
            if let Const::List(items) = &c {
                let integer = self.index_type(index);
                self.value_of(index, Some(&integer));
                return match self.const_eval(index) {
                    Const::Int(i) if i >= 0 && (i as usize) < items.len() => match &items[i as usize] {
                        Const::Desc(_) | Const::List(_) => Val::Const(Ty::Unknown, items[i as usize].clone()),
                        other => Val::Const(Ty::Unknown, other.clone()),
                    },
                    Const::Int(i) => {
                        let n = items.len();
                        self.error(index.span, format!("index {i} is out of bounds for a list of {n}"));
                        Val::Unknown
                    }
                    _ => Val::Unknown,
                };
            }
            b = Val::Value(Value { ty, place: Some(false) });
        }
        if let Val::Type(t) = &b {
            return match self.const_eval(index) {
                Const::Int(n) if n >= 0 => Val::Type(Ty::Array(Rc::new(t.clone()), n as u64)),
                _ => Val::Type(Ty::Unknown),
            };
        }
        let Val::Value(v) = b else {
            self.value_of(index, None);
            return Val::Unknown;
        };
        let integer = self.index_type(index);
        let i = self.value_of(index, Some(&integer));
        if !i.ty.is_unknown() && !i.ty.is_integer() {
            let shown = self.show(&i.ty);
            self.error(index.span, format!("an index is an integer, not {shown}"));
        }
        let constant = self.const_eval(index);
        match &v.ty {
            Ty::Array(of, n) => {
                if let Const::Int(i) = constant
                    && (i < 0 || i as u64 >= *n)
                {
                    self.error(index.span, format!("index {i} is out of bounds for an array of {n}"));
                }
                Val::Value(Value { ty: (**of).clone(), place: v.place })
            }
            Ty::Slice(p) => Val::Value(Value { ty: p.to.clone(), place: Some(p.access.writes()) }),
            Ty::Str => Val::Value(Value { ty: Ty::Char, place: Some(false) }),
            Ty::Pointer(p) => match &p.to {
                Ty::Array(of, _) => Val::Value(Value { ty: (**of).clone(), place: Some(p.access.writes()) }),
                Ty::Unknown | Ty::Param(_) => Val::Unknown,
                to => {
                    let shown = self.show(to);
                    self.error(base.span, format!("a pointer to one {shown} is not indexed: a slice is, `{shown}[]`"));
                    Val::Unknown
                }
            },
            Ty::Function(_) | Ty::Unknown | Ty::Param(_) => Val::Unknown,
            other => {
                let shown = self.show(other);
                self.error(base.span, format!("{shown} cannot be indexed"));
                Val::Unknown
            }
        }
    }

    fn check_slice(&mut self, base: &Expr, low: Option<&Expr>, high: Option<&Expr>) -> Val {
        let v = self.value_of(base, None);
        self.check_viewed(base, &v);
        for bound in [low, high].into_iter().flatten() {
            let integer = self.index_type(bound);
            let i = self.value_of(bound, Some(&integer));
            if !i.ty.is_unknown() && !i.ty.is_integer() {
                let shown = self.show(&i.ty);
                self.error(bound.span, format!("a bound is an integer, not {shown}"));
            }
            if let (Const::Int(b), Ty::Array(_, n)) = (self.const_eval(bound), &v.ty)
                && (b < 0 || b as u64 > *n)
            {
                self.error(bound.span, format!("{b} is out of bounds for an array of {n}"));
            }
        }
        let access = |writes: bool| if writes { Access::ReadWrite } else { Access::In };
        let ty = match &v.ty {
            Ty::Array(of, _) => Ty::slice((**of).clone(), access(v.place != Some(false))),
            Ty::Slice(p) => Ty::Slice(p.clone()),
            Ty::Str => Ty::Str,
            Ty::Unknown | Ty::Param(_) => Ty::Unknown,
            other => {
                let shown = self.show(other);
                self.error(base.span, format!("{shown} cannot be sliced"));
                Ty::Unknown
            }
        };
        Val::Value(Value::of(ty))
    }

    // ------------------------------------------------------------ literals

    fn check_struct_literal(
        &mut self,
        e: &Expr,
        ty: &Expr,
        base: Option<&Expr>,
        entries: &[ast::Entry],
        elided: bool,
    ) -> Val {
        let t = self.type_of_expr(ty);
        let Ty::Named(id) = t else {
            if let Some(base) = base {
                self.value_of(base, None);
            }
            for entry in entries {
                self.value_of(&entry.value, None);
            }
            return Val::Value(Value::of(t));
        };
        if let Some(base) = base {
            self.expect(base, &t);
        }
        let members = self.members(id);
        let type_name = self.types[id].name.clone();
        if self.types[id].kind != TypeKind::Struct {
            self.error(ty.span, format!("{type_name} is not a structure"));
            return Val::Value(Value::of(t));
        }
        let module = self.types[id].module;
        if module != self.ctx.module
            && let Some(private) = members.iter().find(|m| m.private)
        {
            let field = private.name.clone().unwrap_or_default();
            self.error(e.span, format!("{field} is private: {type_name} is built by its own module"));
        }
        let mut last = None;
        let mut given = Vec::new();
        let mut places = Vec::new();
        for entry in entries {
            if self.is_here(&entry.field.name) {
                let given: Vec<&str> = entries.iter().map(|e| e.field.name.as_str()).collect();
                self.proposes_fields(id, &given, entry.field.span);
            }
            let Some(position) = members.iter().position(|m| m.name.as_deref() == Some(entry.field.name.as_str()))
            else {
                let hint = self.members_meant(id, &entry.field.name, false);
                self.error(entry.field.span, format!("{type_name} has no field {}{hint}", entry.field.name));
                self.value_of(&entry.value, None);
                continue;
            };
            let name = &entry.field.name;
            self.refers_to_member(entry.field.span, id, name);
            if let Some((previous, previous_name)) = &last
                && position < *previous
            {
                self.error(
                    entry.field.span,
                    format!("{name} comes before {previous_name}: fields are given in their order"),
                );
            }
            last = Some((position, name.clone()));
            given.push(position);
            let mut field_ty = members[position].ty.clone();
            let mut place = vec![position as i128];
            for index in &entry.indices {
                let integer = self.index_type(index);
                self.value_of(index, Some(&integer));
                let known = self.const_eval(index);
                field_ty = match (field_ty, known) {
                    (Ty::Array(_, n), Const::Int(i)) if i < 0 || i >= n as i128 => {
                        self.error(index.span, format!("index {i} is out of bounds for an array of {n}"));
                        Ty::Unknown
                    }
                    (Ty::Array(of, _), known) => {
                        // An index known at runtime only can be any.
                        place.push(if let Const::Int(i) = known { i } else { -1 - places.len() as i128 });
                        (*of).clone()
                    }
                    _ => Ty::Unknown,
                };
            }
            if !entry.indices.is_empty() && base.is_none() && !elided {
                self.error(
                    entry.field.span,
                    format!("without `..base`, the other elements of {name} have no value: give it whole"),
                );
            }
            // An element after its whole field, too.
            if places.iter().any(|p: &Vec<i128>| place.starts_with(p) || p.starts_with(&place)) {
                self.error(entry.field.span, format!("{} is given twice", super::flow::render_entry(entry)));
            }
            places.push(place);
            self.expect(&entry.value, &field_ty);
        }
        if base.is_none() && !elided {
            for (i, m) in members.iter().enumerate() {
                if let Some(name) = &m.name
                    && !given.contains(&i)
                {
                    let type_name = self.types[id].name.clone();
                    self.error(e.span, format!("the field {name} of {type_name} is not given"));
                    break;
                }
            }
        }
        Val::Value(Value::of(t))
    }

    fn check_array_literal(&mut self, e: &Expr, elements: &[Expr], expected: Option<&Ty>) -> Val {
        if let Some(Ty::Array(of, n)) = expected {
            for element in elements {
                self.expect(element, of);
            }
            if elements.len() as u64 != *n {
                self.error(e.span, format!("{} elements for an array of {n}", elements.len()));
            }
            return Val::Value(Value::of(expected.unwrap().clone()));
        }
        let element_expected = match expected {
            Some(Ty::Slice(p)) => Some(p.to.clone()),
            _ => None,
        };
        if let Some(of) = element_expected.or_else(|| self.shared_type(elements)) {
            if is_literal_type(&of) {
                let of = self.untyped_elements(e, elements);
                let ty = Ty::Array(Rc::new(of), elements.len() as u64);
                return Val::Value(Value { ty, place: Some(false) });
            }
            for element in elements {
                self.expect(element, &of);
            }
            let ty = Ty::Array(Rc::new(of), elements.len() as u64);
            return Val::Value(Value { ty, place: Some(false) });
        }
        if expected.is_none() && elements.is_empty() {
            self.error(e.span, "nothing gives the type of []");
        }
        Val::Value(Value::of(expected.cloned().unwrap_or(Ty::Unknown)))
    }

    /// Checks elements that are all literals, and returns the type they share.
    fn untyped_elements(&mut self, e: &Expr, elements: &[Expr]) -> Ty {
        let mut shared = Ty::Never;
        for element in elements {
            let ty = self.value_of(element, None).ty;
            if shared == Ty::Never || ty.is_unknown() {
                shared = ty;
            } else if is_literal_type(&shared) && is_literal_type(&ty) && ty != shared {
                return self.mixed_literals(&shared, &ty, e.span);
            }
        }
        shared
    }

    // ----------------------------------------------------------- operators

    fn check_unary(&mut self, e: &Expr, op: UnaryOp, inner: &Expr, expected: Option<&Ty>) -> Val {
        let value = |ty| Val::Value(Value::of(ty));
        match op {
            UnaryOp::Negate => {
                let v = self.value_of(inner, expected);
                match &v.ty {
                    t @ (Ty::Int { .. } | Ty::Float { .. }) if !self.builtin_prefix(t, "-") => {
                        let shown = self.show(&v.ty);
                        self.error(e.span, format!("{shown} has no negation"));
                    }
                    t if t.is_unknown() || t.is_number() => {}
                    t if let Some(operator) = self.declared_negation(t) => {
                        if let Some(message) = self.private_operator(operator) {
                            self.error(e.span, message);
                        }
                        self.check_operators_called(vec![operator], e.span);
                    }
                    Ty::Named(id) if matches!(self.types[*id].kind, TypeKind::Struct | TypeKind::Union) => {
                        let shown = self.show(&v.ty);
                        self.error(e.span, format!("{shown} does not declare the unary -"));
                    }
                    t => {
                        let shown = self.show(t);
                        self.error(e.span, format!("{shown} has no negation"));
                    }
                }
                value(v.ty)
            }
            UnaryOp::Not => {
                self.expect(inner, &Ty::Bool);
                value(Ty::Bool)
            }
            UnaryOp::BitNot => {
                let v = self.value_of(inner, expected);
                if v.ty.is_integer() {
                    self.error(e.span, "integers have no bitwise operators: bits have them, such as `b32.from(x)`");
                } else if !self.builtin_prefix(&v.ty, "~")
                    && !matches!(v.ty, Ty::Param(_) | Ty::Never)
                    && !v.ty.is_unknown()
                {
                    let shown = self.show(&v.ty);
                    self.error(e.span, format!("{shown} has no operator ~"));
                }
                value(v.ty)
            }
            UnaryOp::AddressOf => {
                if let ExprKind::Name(name) = &inner.kind
                    && self.is_comptime_name(name)
                {
                    self.error(e.span, "a comptime variable has no runtime address");
                    return Val::Unknown;
                }
                let mut target = inner;
                while let ExprKind::Paren(e) = &target.kind {
                    target = e;
                }
                if !matches!(
                    target.kind,
                    ExprKind::Name(_)
                        | ExprKind::Member(..)
                        | ExprKind::NamedMember(..)
                        | ExprKind::Index(..)
                        | ExprKind::Unary(UnaryOp::Deref, _)
                ) {
                    self.value_of(inner, None);
                    self.error(e.span, "only a variable has an address: store the value in one first");
                    return Val::Unknown;
                }
                if self.unnamed_value(target).is_some() {
                    self.error(e.span, "only a variable has an address: store the value in one first");
                }
                // Any other use of the address of a mut local counts as
                // assigning it; an immutable one is read through it.
                if self.no_read == 0
                    && let Some((span, field)) = self.tracked_address(e)
                {
                    if self.tracked[&span].mutable {
                        self.flow_assign(span, field.as_deref(), e.span);
                    } else {
                        self.flow_read(span, field.as_deref(), e.span, |n, w| format!("{n} is not assigned{w}"));
                    }
                }
                self.no_read += 1;
                let v = self.value_of(inner, None);
                self.no_read -= 1;
                if let Some(message) = self.no_address(inner) {
                    self.error(e.span, message);
                }
                let access = if v.place == Some(false) { Access::In } else { Access::ReadWrite };
                let shared = self.is_shared_place(inner);
                let mut ty = Ty::pointer(v.ty, access);
                if shared && let Ty::Pointer(p) = &mut ty {
                    Rc::make_mut(p).shared = true;
                }
                value(ty)
            }
            UnaryOp::Deref => {
                // What an out parameter points to is read only once assigned.
                if self.no_read == 0
                    && let ExprKind::Name(n) = &inner.kind
                    && let Some(span) = self.tracked_local(n)
                    && self.tracked[&span].out
                {
                    self.flow_read(span, None, e.span, |n, w| format!("{n} is read before it is assigned{w}"));
                }
                let v = self.value_of(inner, None);
                match &v.ty {
                    Ty::Pointer(p) => Val::Value(Value { ty: p.to.clone(), place: Some(p.access.writes()) }),
                    t if t.is_unknown() => Val::Unknown,
                    t => {
                        let shown = self.show(t);
                        self.error(e.span, format!("{shown} is not a pointer"));
                        Val::Unknown
                    }
                }
            }
        }
    }

    /// Whether a name is a comptime variable, which has no storage at
    /// runtime.
    fn is_comptime_name(&self, name: &str) -> bool {
        if let Some(binding) = self.lookup_binding(name) {
            return matches!(binding, Binding::Local { value: Some(_), .. } | Binding::ConstParam(..));
        }
        match self.lookup_item(self.ctx.module, name) {
            Some(Item::Decl(id)) => {
                self.decls[id].decl.qualifiers.comptime && matches!(self.decls[id].decl.kind, DeclKind::Var { .. })
            }
            _ => false,
        }
    }
    /// Whether a place is shared data, or a part of some: its address is a
    /// shared pointer.
    fn is_shared_place(&mut self, e: &Expr) -> bool {
        if let Some(id) = self.global_named(e) {
            return self.decls[id].decl.qualifiers.shared;
        }
        match &e.kind {
            ExprKind::Paren(inner) => self.is_shared_place(inner),
            ExprKind::Unary(UnaryOp::Deref, base)
            | ExprKind::Member(base, _)
            | ExprKind::NamedMember(base, _)
            | ExprKind::Index(base, _) => match self.ty_of(base, None) {
                Ty::Pointer(p) | Ty::Slice(p) => p.shared,
                _ => self.is_shared_place(base),
            },
            _ => false,
        }
    }

    /// The type both operands share: a literal takes the type of the other
    /// operand, or the expected type.
    fn operands(&mut self, l: &Expr, r: &Expr, expected: Option<&Ty>) -> (Value, Value) {
        if self.is_literal(l) && !self.is_literal(r) {
            let b = self.value_of(r, expected);
            let a = self.value_of(l, Some(&b.ty));
            (a, b)
        } else {
            let a = self.value_of(l, expected);
            let hint =
                if matches!(a.ty, Ty::IntLiteral | Ty::FloatLiteral) { expected.cloned() } else { Some(a.ty.clone()) };
            let b = self.value_of(r, hint.as_ref());
            (a, b)
        }
    }

    fn check_binary(&mut self, e: &Expr, op: BinaryOp, l: &Expr, r: &Expr, expected: Option<&Ty>) -> Val {
        let value = |ty| Val::Value(Value::of(ty));
        if matches!(op, BinaryOp::And | BinaryOp::Or) {
            let (holds, fails) = self.check_condition(e);
            let shown = |holds| Some(super::flow::condition(e, holds));
            self.flow = if holds.differs(&fails) {
                Flow::merge(vec![(holds, shown(true)), (fails, shown(false))])
            } else {
                fails
            };
            return value(Ty::Bool);
        }
        if matches!(op, BinaryOp::Shl | BinaryOp::Shr) {
            let a = self.value_of(l, expected);
            self.check_shift(op, &a.ty, r, e.span);
            // Operations on comptime values are evaluated at compile time.
            self.fold(e, Some(&a.ty));
            return value(a.ty);
        }
        let comparison = is_comparison(op);
        let (a, b) = self.operands(l, r, if comparison { None } else { expected });
        let ty = match (&a.ty, &b.ty) {
            (x, y) if x.is_unknown() || y.is_unknown() => Ty::Unknown,
            (Ty::IntLiteral, y) if y.is_integer() || matches!(y, Ty::Bits(_) | Ty::Float { .. }) => b.ty.clone(),
            (x, Ty::IntLiteral) if x.is_integer() || matches!(x, Ty::Bits(_) | Ty::Float { .. }) => a.ty.clone(),
            // A literal cannot take the other operand's type: say why the
            // operator does not apply to that type, when it does not.
            (other, Ty::IntLiteral | Ty::FloatLiteral) | (Ty::IntLiteral | Ty::FloatLiteral, other)
                if self.operator_error(op, &other.clone()).is_some() =>
            {
                let message = self.operator_error(op, &other.clone()).unwrap();
                self.error(e.span, message);
                return value(if comparison { Ty::Bool } else { Ty::Unknown });
            }
            (x, y) if is_literal_type(x) && is_literal_type(y) && x != y => {
                if expected.is_some_and(|t| t.is_unknown()) {
                    return value(Ty::Unknown);
                }
                let ty = self.mixed_literals(x, y, e.span);
                return value(if comparison { Ty::Bool } else { ty });
            }
            (Ty::FloatLiteral, Ty::Float { .. }) => b.ty.clone(),
            (Ty::Float { .. }, Ty::FloatLiteral) => a.ty.clone(),
            (x, y) if same(x, y) || self.assignable(&b, x) => a.ty.clone(),
            (x, y) => {
                // A float holds more than an integer of its width.
                let rank = |t: &Ty| (t.is_float(), t.bit_width());
                let wider = if rank(x) >= rank(y) { x } else { y };
                let hint = match (x, y) {
                    (Ty::Int { .. } | Ty::Float { .. }, Ty::Int { .. } | Ty::Float { .. }) => {
                        format!(": convert one, as with `{}.from`", self.show(wider))
                    }
                    _ => String::new(),
                };
                let undeclared = match (x, y) {
                    (Ty::IntLiteral | Ty::FloatLiteral, t) | (t, Ty::IntLiteral | Ty::FloatLiteral) => {
                        self.takes_no_literal(t)
                    }
                    _ => None,
                };
                let (x, y) = (self.show(x), self.show(y));
                self.error(e.span, undeclared.unwrap_or(format!("{x} and {y} are different types{hint}")));
                return value(if comparison { Ty::Bool } else { Ty::Unknown });
            }
        };
        if let Some(message) = self.operator_error(op, &ty) {
            self.error(e.span, message);
        } else {
            let called = self.operators_called(op, &ty);
            self.check_operators_called(called, e.span);
            // Operations on comptime values are evaluated at compile time.
            self.fold(e, if comparison { None } else { Some(&ty) });
        }
        value(if comparison { Ty::Bool } else { ty })
    }

    /// Checks a shift of a value of type `ty`.
    pub fn check_shift(&mut self, op: BinaryOp, ty: &Ty, amount: &Expr, span: Span) {
        let b = self.value_of(amount, None);
        if !b.ty.is_unknown() && !b.ty.is_unsigned_integer() {
            let shown = self.show(&b.ty);
            self.error(amount.span, format!("a shift amount is an unsigned integer, not {shown}"));
        }
        if !(ty.is_unknown() || ty.is_integer() || matches!(ty, Ty::Bits(_))) {
            let shown = self.show(ty);
            let message = match ty {
                Ty::Named(id) if matches!(self.types[*id].kind, TypeKind::Struct | TypeKind::Union) => {
                    format!("{shown} has no operator {}", super::operators::written(op))
                }
                _ => format!("{shown} cannot be shifted"),
            };
            self.error(span, message);
        }
    }

    /// Why an operator does not apply to a type, if it does not.
    pub fn operator_error(&mut self, op: BinaryOp, ty: &Ty) -> Option<String> {
        use BinaryOp::*;
        let arithmetic = matches!(op, Mul | Div | Rem | MulWrap | Add | Sub | AddWrap | SubWrap);
        let bitwise = matches!(op, BitAnd | BitOr | BitXor);
        let ordering = matches!(op, Lt | Le | Gt | Ge);
        let equality = matches!(op, Eq | Ne);
        let shown = self.show(ty);
        let wrapping = matches!(op, MulWrap | AddWrap | SubWrap);
        match ty {
            t if t.is_unknown() => None,
            Ty::Int { .. } | Ty::Float { .. } | Ty::Bits(_) | Ty::Bool | Ty::Char if self.builtin_operator(ty, op) => {
                None
            }
            Ty::Int { .. } | Ty::IntLiteral if bitwise => {
                Some("integers have no bitwise operators: bits have them, such as `b32.from(x)`".into())
            }
            Ty::Int { .. } | Ty::Float { .. } => {
                Some(format!("{shown} has no operator {}", super::operators::written(op)))
            }
            Ty::IntLiteral => None,
            Ty::Bits(_) if arithmetic || ordering => {
                Some("bits have no arithmetic; convert to an integer first".into())
            }
            Ty::FloatLiteral if bitwise || wrapping || op == Rem => {
                Some(format!("{shown} has no operator {}", super::operators::written(op)))
            }
            Ty::FloatLiteral => None,
            Ty::Bool if arithmetic || ordering => Some("bool has no arithmetic".into()),
            Ty::Char if arithmetic || bitwise => Some("char has no arithmetic".into()),
            Ty::Pointer(_) if arithmetic => Some("pointers have no arithmetic".into()),
            Ty::Pointer(_) if equality => None,
            Ty::Slice(_) if equality => Some("slices have no ==; compare their contents with a call".into()),
            Ty::Str if equality => Some("strings have no ==; compare them with `a.equals(b)`".into()),
            Ty::Named(id) => {
                let id = *id;
                let kind = self.types[id].kind;
                let name = self.types[id].name.clone();
                match kind {
                    TypeKind::Enum | TypeKind::Errors if ordering => Some("enums have no ordering".into()),
                    TypeKind::Enum | TypeKind::Errors if !equality => Some("enums have no arithmetic".into()),
                    TypeKind::Struct | TypeKind::Union => self.declared_operator_error(op, ty),
                    _ if equality => None,
                    _ => Some(format!("{name} has no arithmetic")),
                }
            }
            Ty::Array(..) if equality => self.equality_error(ty),
            Ty::Str | Ty::StringN(_) if op == Add => {
                Some("text is not joined with +: build it with `string(N).format(f\"{a}{b}\")`".into())
            }
            _ => Some(format!("{shown} has no such operator")),
        }
    }
}

/// A pointer parameter's mode, as messages name it.
fn mode_name(access: Access) -> &'static str {
    match access {
        Access::In => "in",
        Access::Out => "out",
        Access::Inout => "inout",
        Access::ReadWrite => "a writable pointer",
    }
}

/// The element type of a slice or an array.
fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

fn q_elem(t: &Ty) -> Option<Ty> {
    match t {
        Ty::Slice(p) => Some(p.to.clone()),
        Ty::Array(of, _) => Some((**of).clone()),
        _ => None,
    }
}
