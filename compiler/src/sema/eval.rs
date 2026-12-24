//! The comptime interpreter (milestone 4), see "Comptime execution" and
//! "Overflow" in the spec.
//!
//! One evaluator serves two modes. In a compile-time context (comptime and
//! global initializers, `comptime` calls, comptime arguments, conditions of
//! `comptime if`, array sizes...), everything must be known: reading a
//! runtime value is an error that names the chain of calls that led there.
//! In runtime code, an operation is still evaluated when its operands are
//! comptime values, so that overflow, division by zero and shift amounts
//! are checked "when known"; anything runtime is left alone, silently.
//!
//! Values carry their type, so that arithmetic is checked at its width. A
//! value the compiler cannot compute, such as a call into the standard
//! library or code an example leaves out, is unknown and causes no error.

use std::borrow::Cow;
use std::collections::HashMap;
use std::rc::Rc;

use super::expr::{Builtin, Val};
use super::literals::{is_comparison, is_literalish};
use super::operators::Operator;
use super::resolve::int_value;
use super::ty::{Const, Ty, TypeId, build};
use super::{Binding, Checker, DeclId, Item, ModRef, TypeKind, decl_name};
use crate::ast::{
    self, ArmBody, BinaryOp, Block, CatchHandler, DeclKind, Expr, ExprKind, Match, Pattern, Stmt, StmtKind, UnaryOp,
};
use crate::diag::Diagnostic;
use crate::source::Span;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// A compile-time context: everything must be known.
    Comptime,
    /// Runtime code: only operations on comptime values are evaluated.
    Fold,
}

/// Why an evaluation stops before giving a value.
#[derive(Debug)]
pub enum Stop {
    /// The value cannot be known here; no error.
    Unknown,
    /// Something only the target can do, in a compile-time context.
    /// `function` is set when it is a call; `chain` names the functions
    /// evaluated on the way, outermost first.
    Runtime {
        subject: String,
        is: String,
        function: bool,
        chain: Vec<String>,
    },
    /// An error found by evaluating, such as an overflow.
    Error {
        message: String,
        span: Span,
        chain: Vec<String>,
    },
    /// `comptime panic`.
    Panic(String),
    /// An error that is already reported.
    Reported,
    Return(Tv),
    Break(Option<String>),
    Continue(Option<String>),
    /// An error value of the program's own, raised by `fail` or a `.from`.
    Fail(Tv),
}

type R<T> = Result<T, Stop>;

/// A value with its type.
#[derive(Clone, Debug)]
pub struct Tv {
    pub value: Const,
    pub ty: Ty,
}

impl Tv {
    pub fn new(value: Const, ty: Ty) -> Tv {
        Tv { value, ty }
    }
}

/// The locals of a function evaluated at compile time.
pub struct Frame {
    scopes: Vec<HashMap<String, Slot>>,
}

#[derive(Clone, Debug)]
pub struct Slot {
    ty: Ty,
    value: Const,
    /// Declared `mut`: what views it can see it change.
    mutable: bool,
}

/// A global's value, with the errors its evaluation found: they belong to
/// the global's declaration, which reports them.
pub struct GlobalValue {
    pub value: Option<Const>,
    pub errors: Vec<Diagnostic>,
}

/// The range of an integer type, or of the patterns of a bits type.
fn range(ty: &Ty) -> Option<(i128, i128)> {
    match ty {
        Ty::Int { signed: true, bits } => Some((-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1)),
        Ty::Int { signed: false, bits } | Ty::Bits(bits) => Some((0, (1i128 << bits) - 1)),
        Ty::Char => Some((0, 255)),
        _ => None,
    }
}

fn fits(value: i128, ty: &Ty) -> bool {
    range(ty).is_none_or(|(low, high)| value >= low && value <= high)
}

/// Wraps a value to a type's width, in two's complement.
fn wrap(value: i128, ty: &Ty) -> Option<i128> {
    let (signed, bits) = match ty {
        Ty::Int { signed, bits } => (*signed, *bits),
        Ty::Bits(bits) => (false, *bits),
        _ => return None,
    };
    let modulus = 1i128 << bits;
    let low = value.rem_euclid(modulus);
    Some(if signed && low >= modulus / 2 { low - modulus } else { low })
}

/// `*pointer`, what a receiver taken by value reads through a pointer.
pub fn deref(pointer: &Expr) -> Expr {
    Expr { kind: ExprKind::Unary(UnaryOp::Deref, Box::new(pointer.clone())), span: pointer.span }
}

fn float(value: &Const) -> Option<f64> {
    match value {
        Const::Float(bits) => Some(f64::from_bits(*bits)),
        Const::Int(n) => Some(*n as f64),
        _ => None,
    }
}

/// A value of a floating-point type as the type holds it: rounded, as the
/// target would. A literal without a type stays as written.
fn in_format(tv: Tv) -> Tv {
    let Ty::Float { exponent, mantissa } = tv.ty else { return tv };
    let x = match tv.value {
        // In one step: through f64, it would round twice.
        Const::Int(n) => Some(super::soft::from_integer(n, (exponent, mantissa))),
        _ => float(&tv.value),
    };
    let Some(x) = x else { return tv };
    let x = super::ty::round_to_format(x, exponent, mantissa);
    Tv::new(Const::Float(x.to_bits()), tv.ty)
}

/// Reads the value at a path of field and element indices.
fn read_path(value: &Const, path: &[usize]) -> R<Const> {
    let mut current = value;
    for &index in path {
        current = match current {
            Const::Struct(_, fields) => fields.get(index).ok_or(Stop::Unknown)?,
            Const::List(items) => items.get(index).ok_or(Stop::Unknown)?,
            _ => return Err(Stop::Unknown),
        };
    }
    Ok(current.clone())
}

/// The most elements of an array computed at compile time: each takes the
/// compiler's memory.
const MOST_ELEMENTS: i128 = 1 << 24;

fn too_many(n: i128) -> String {
    format!("an array of {n} elements is too large to compute: at most {MOST_ELEMENTS}")
}

/// What the names of the results that an evaluation keeps start with: no
/// name of a program has a space.
const HELD: &str = "the result ";

/// Whether evaluating a part of a place can call a function.
fn calls(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Paren(inner)
        | ExprKind::Unary(_, inner)
        | ExprKind::Member(inner, _)
        | ExprKind::NamedMember(inner, _) => calls(inner),
        ExprKind::Index(a, b) | ExprKind::Binary(_, a, b) => calls(a) || calls(b),
        ExprKind::Slice(base, low, high) => {
            calls(base) || low.as_deref().is_some_and(calls) || high.as_deref().is_some_and(calls)
        }
        ExprKind::Call(..) | ExprKind::Try(_) | ExprKind::Catch { .. } | ExprKind::If { .. } | ExprKind::Match(_) => {
            true
        }
        _ => false,
    }
}

pub fn is_undefined(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Paren(inner) => is_undefined(inner),
        kind => matches!(kind, ExprKind::Undefined),
    }
}

/// Writes the value at a path of field and element indices.
fn write_path(target: &mut Const, path: &[usize], value: Const) -> R<()> {
    let Some((&first, rest)) = path.split_first() else {
        *target = value;
        return Ok(());
    };
    let slot = match target {
        Const::Struct(_, fields) => Rc::make_mut(fields).get_mut(first),
        Const::List(items) => Rc::make_mut(items).get_mut(first),
        _ => None,
    };
    write_path(slot.ok_or(Stop::Unknown)?, rest, value)
}

impl Checker<'_> {
    // ------------------------------------------------------------ entries

    /// The value of an expression in runtime code, when its operands are
    /// comptime values. Errors in the operations it evaluates are reported.
    pub fn fold(&mut self, e: &Expr, expected: Option<&Ty>) -> Const {
        self.entry(e, expected, Mode::Fold, "")
    }

    /// The value of an expression in a compile-time context. `context`
    /// introduces the error when something is not known, such as "array
    /// size must be known at compile time".
    pub fn comptime_eval(&mut self, e: &Expr, expected: Option<&Ty>, context: &str) -> Const {
        self.entry(e, expected, Mode::Comptime, context)
    }

    pub fn const_eval(&mut self, e: &Expr) -> Const {
        self.fold(e, None)
    }

    fn entry(&mut self, e: &Expr, expected: Option<&Ty>, mode: Mode, context: &str) -> Const {
        if self.frames.is_empty() {
            self.steps = 0;
        }
        match self.eval(e, expected, mode) {
            Ok(tv) => tv.value,
            Err(stop) => {
                self.report_stop(stop, e.span, context);
                Const::Unknown
            }
        }
    }

    /// Reports why an evaluation stopped, at `span` unless the error has a
    /// place of its own.
    pub fn report_stop(&mut self, stop: Stop, span: Span, context: &str) {
        let with_context = |message: String| {
            if context.is_empty() { message } else { format!("{context}: {message}") }
        };
        match stop {
            Stop::Runtime { subject, is, function, chain } => {
                let message = match chain.last() {
                    None => format!("{subject} is {is}"),
                    Some(_) if function => {
                        let mut calls = format!("{} calls {}", chain[0], chain.get(1).unwrap_or(&subject));
                        for callee in chain.iter().skip(2).chain(if chain.len() > 1 { Some(&subject) } else { None }) {
                            calls.push_str(&format!(", which calls {callee}"));
                        }
                        format!("{calls}, {is}")
                    }
                    Some(last) => format!("{subject} is {is}, in {last}"),
                };
                self.error(span, with_context(message));
            }
            Stop::Error { message, span: at, chain } => {
                if chain.is_empty() {
                    self.error(at, message);
                } else {
                    self.error(span, format!("{message}, in {}", chain.join(", called by ")));
                }
            }
            Stop::Panic(message) => {
                if self.speculative == 0 {
                    self.error(span, format!("comptime panic: {message}"));
                }
            }
            Stop::Fail(error) => {
                let shown = self.show_value(&error);
                self.error(span, with_context(format!("the evaluation fails with {shown}")));
            }
            _ => {}
        }
    }

    /// A value as a message shows it.
    pub fn show_value(&self, tv: &Tv) -> String {
        match &tv.value {
            Const::Member(id, index, _) => {
                let member = self.types[*id].members.as_ref().and_then(|m| m.get(*index)).and_then(|m| m.name.clone());
                format!("{}.{}", self.types[*id].name, member.unwrap_or_default())
            }
            Const::Int(n) => n.to_string(),
            other => format!("{other:?}"),
        }
    }

    /// Stops on something runtime: an error in a compile-time context,
    /// unknown otherwise.
    fn runtime(&self, mode: Mode, subject: impl Into<String>, is: &str, function: bool) -> Stop {
        match mode {
            Mode::Comptime => Stop::Runtime { subject: subject.into(), is: is.into(), function, chain: Vec::new() },
            Mode::Fold => Stop::Unknown,
        }
    }

    pub fn fail_error(&mut self, message: String, span: Span) -> Stop {
        Stop::Error { message, span, chain: Vec::new() }
    }

    /// A step of an evaluation: a call or a loop iteration.
    fn step(&mut self, span: Span) -> R<()> {
        self.steps += 1;
        let limit = build().comptime_limit;
        if self.steps > limit {
            let message = format!("the evaluation passes @build.comptime_limit, {limit} calls and iterations");
            return Err(self.fail_error(message, span));
        }
        Ok(())
    }

    /// Checks an expression without reporting, for what it denotes.
    fn quiet_check(&mut self, e: &Expr, expected: Option<&Ty>) -> Val {
        let saved = self.diags.len();
        let flow = self.flow.clone();
        let failures = self.failures.len();
        let receiver = self.receiver.take();
        let val = self.check_expr(e, expected);
        self.diags.truncate(saved);
        self.flow = flow;
        self.failures.truncate(failures);
        self.receiver = receiver;
        val
    }

    /// The value a checked expression denotes, when it is not a runtime
    /// value: a type, a function, a description.
    fn val_to_tv(&mut self, val: Val) -> R<Tv> {
        match val {
            Val::Type(t) => Ok(Tv::new(Const::Type(t), Ty::Type)),
            Val::Const(_, Const::Unknown) => Err(Stop::Unknown),
            Val::Const(ty, value) => Ok(Tv::new(value, ty)),
            Val::Func { decl, instance, receiver: false } => Ok(Tv::new(Const::Function(decl, instance), Ty::Unknown)),
            Val::Module(ModRef::Known(m)) => Ok(Tv::new(Const::Module(m), Ty::Unknown)),
            Val::Module(ModRef::StdC) => {
                self.std_c().map_or(Err(Stop::Unknown), |m| Ok(Tv::new(Const::Module(m), Ty::Unknown)))
            }
            _ => Err(Stop::Unknown),
        }
    }

    // ------------------------------------------------------------ globals

    /// The value of a global's initializer, evaluated once in a
    /// compile-time context.
    pub fn global_value(&mut self, id: DeclId) -> Option<Const> {
        if let Some(cached) = self.global_values.get(&id) {
            return cached.value.clone();
        }
        let decl = self.decls[id].decl.clone();
        let DeclKind::Var { init: Some(init), ty, .. } = &decl.kind else { return None };
        if matches!(init.kind, ExprKind::Undefined) || decl.qualifiers.external.is_some() {
            return None;
        }
        self.global_values.insert(id, GlobalValue { value: None, errors: Vec::new() });
        let context = if decl.qualifiers.comptime || self.decls[id].owner.is_some() {
            ""
        } else {
            "a global's initializer is evaluated at compile time"
        };
        let ctx = self.decl_ctx(id);
        let start = self.diags.len();
        let saved_frames = std::mem::take(&mut self.frames);
        let saved_steps = self.steps;
        let value = self.in_ctx(ctx, |c| {
            let declared = c.resolve_type(ty);
            c.steps = 0;
            match c
                .eval(init, Some(&declared), Mode::Comptime)
                .and_then(|tv| c.convert_declared(tv, &declared, init.span))
            {
                Ok(tv) => Some(tv.value),
                Err(stop) => {
                    c.report_stop(stop, init.span, context);
                    None
                }
            }
        });
        self.frames = saved_frames;
        self.steps = saved_steps;
        let errors = self.diags.drain(start.min(self.diags.len())..).collect();
        let value = value.filter(|v| *v != Const::Unknown);
        self.global_values.insert(id, GlobalValue { value: value.clone(), errors });
        value
    }

    /// Reports the errors found evaluating a global, once: its declaration
    /// calls this.
    pub fn report_global_errors(&mut self, id: DeclId) {
        let errors = match self.global_values.get_mut(&id) {
            Some(cached) => std::mem::take(&mut cached.errors),
            None => return,
        };
        for diag in errors {
            self.error(diag.span, diag.message);
        }
    }

    /// The value a declaration gives a name, when it is known.
    fn eval_decl(&mut self, id: DeclId, mode: Mode) -> R<Tv> {
        let decl = self.decls[id].decl.clone();
        match &decl.kind {
            DeclKind::Var { name, .. } => {
                let q = &decl.qualifiers;
                if q.mutable || q.shared || q.external.is_some() {
                    return Err(self.runtime(mode, name.name.clone(), "not known at compile time", false));
                }
                let ty = self.global_type(id);
                match self.global_value(id) {
                    Some(value) => Ok(Tv::new(value, ty)),
                    None => Err(Stop::Unknown),
                }
            }
            DeclKind::Function { .. } => Ok(Tv::new(Const::Function(id, None), Ty::Unknown)),
            _ => {
                let val = self.val_of_item(Item::Decl(id));
                self.val_to_tv(val)
            }
        }
    }

    // -------------------------------------------------------- expressions

    pub fn eval(&mut self, e: &Expr, expected: Option<&Ty>, mode: Mode) -> R<Tv> {
        // A function type chooses among those that share a name.
        if let Some(wanted @ Ty::Function(_)) = expected
            && matches!(e.kind, ExprKind::Name(_) | ExprKind::Member(..))
            && self.is_shared(e)
            && !matches!(&e.kind, ExprKind::Name(name) if self.frame_slot(name).is_some())
            && let Val::Overloaded { set, instance, .. } = self.quiet_check(e, None)
        {
            let decl = self.of_function_type(&set, instance, wanted).ok_or(Stop::Unknown)?;
            return Ok(Tv::new(Const::Function(decl, instance), wanted.clone()));
        }
        // An array that becomes a slice is used where it is.
        if matches!(expected, Some(Ty::Slice(_)))
            && matches!(e.kind, ExprKind::Name(_) | ExprKind::Member(..) | ExprKind::Index(..) | ExprKind::Paren(_))
        {
            let e = self.with_calls_done(e, mode)?;
            if let Ok((frame, name, path, Ty::Array(of, n))) = self.place(&e, mode) {
                let view = Const::View(frame, name.into(), Rc::new(path), 0, n as usize);
                return Ok(Tv::new(view, Ty::slice((*of).clone(), super::ty::Access::ReadWrite)));
            }
            return Ok(in_format(self.eval_exact(&e, expected, mode)?));
        }
        Ok(in_format(self.eval_exact(e, expected, mode)?))
    }

    fn eval_exact(&mut self, e: &Expr, expected: Option<&Ty>, mode: Mode) -> R<Tv> {
        if let Some((id, text, from)) = self.taken_literal(e, expected) {
            return match self.literal_value(id, &text, from, e.span) {
                Ok(value) => Ok(Tv::new(value, Ty::Named(id))),
                Err(Some(message)) => Err(self.fail_error(message, e.span)),
                Err(None) => Err(Stop::Unknown),
            };
        }
        match &e.kind {
            ExprKind::Int(text) => {
                let value = int_value(text).ok_or(Stop::Unknown)?;
                Ok(Tv::new(Const::Int(value), self.literal_type(expected, true)))
            }
            ExprKind::Float(text) => {
                let (ty, format) = match expected {
                    Some(t @ Ty::Float { exponent, mantissa }) => (t.clone(), (*exponent, *mantissa)),
                    _ => (Ty::FloatLiteral, (11, 52)),
                };
                let value = super::soft::from_decimal(&text.replace('_', ""), format).ok_or(Stop::Unknown)?;
                Ok(Tv::new(Const::Float(value.to_bits()), ty))
            }
            ExprKind::Char(c) => Ok(Tv::new(Const::Int(*c as i128), Ty::Char)),
            ExprKind::Str(s) => Ok(Tv::new(Const::Str(s.clone()), Ty::Str)),
            ExprKind::Bool(b) => Ok(Tv::new(Const::Bool(*b), Ty::Bool)),
            ExprKind::Undefined => Ok(Tv::new(Const::Undefined, expected.cloned().unwrap_or(Ty::Unknown))),
            ExprKind::Slice(base, low, high) => self.eval_slice(e, base, low.as_deref(), high.as_deref(), mode),
            ExprKind::CStr(_) | ExprKind::Format(_) | ExprKind::Elided => Err(Stop::Unknown),
            ExprKind::Paren(inner) | ExprKind::Try(inner) => self.eval(inner, expected, mode),
            ExprKind::Comptime(inner) => match self.eval(inner, expected, Mode::Comptime) {
                Ok(tv) => Ok(tv),
                Err(stop @ (Stop::Runtime { .. } | Stop::Error { .. } | Stop::Panic(_))) if self.frames.is_empty() => {
                    self.report_stop(stop, inner.span, "");
                    Err(Stop::Reported)
                }
                Err(stop) => Err(stop),
            },
            ExprKind::Name(name) => self.eval_name(e, name, mode),
            ExprKind::Member(base, member) => self.eval_member(e, base, &member.name, mode),
            ExprKind::NamedMember(base, name) => {
                let name = self.member_named(name, mode)?;
                self.eval_member(e, base, &name.name, mode)
            }
            ExprKind::Describe(_)
            | ExprKind::SliceType(_)
            | ExprKind::PointerType(_)
            | ExprKind::Qualified(..)
            | ExprKind::Type(_) => {
                let val = self.quiet_check(e, expected);
                self.val_to_tv(val)
            }
            ExprKind::Call(callee, args) => self.eval_call(e, callee, args, expected, mode),
            ExprKind::Index(base, index) => self.eval_index(e, base, index, expected, mode),
            ExprKind::StructLiteral { ty, base, entries, elided } => {
                self.eval_struct_literal(ty, base.as_deref(), entries, *elided, mode)
            }
            ExprKind::ArrayLiteral(elements) => {
                let element = match expected {
                    Some(Ty::Array(of, _)) => Some((**of).clone()),
                    Some(Ty::Slice(p)) => Some(p.to.clone()),
                    // Literals first, which take the type of the others.
                    _ if elements.first().is_some_and(is_literalish) && !elements.iter().all(is_literalish) => {
                        self.shared_type(elements).filter(|t| !t.is_unknown())
                    }
                    _ => None,
                };
                let mut values = Vec::new();
                let mut first = None;
                for item in elements {
                    let tv = self.eval(item, element.as_ref().or(first.as_ref()), mode)?;
                    first.get_or_insert(tv.ty.clone());
                    values.push(tv.value);
                }
                let of = element.or(first).unwrap_or(Ty::Unknown);
                let n = values.len() as u64;
                Ok(Tv::new(Const::List(Rc::new(values)), Ty::Array(Rc::new(of), n)))
            }
            ExprKind::Repeat(element, count) => {
                let of = match expected {
                    Some(Ty::Array(of, _)) => Some((**of).clone()),
                    Some(Ty::Slice(p)) => Some(p.to.clone()),
                    _ => None,
                };
                let tv = self.eval(element, of.as_ref(), mode)?;
                let Const::Int(n) = self.eval(count, Some(&Ty::usize()), Mode::Comptime)?.value else {
                    return Err(Stop::Unknown);
                };
                if n > MOST_ELEMENTS {
                    return match mode {
                        Mode::Comptime if self.frames.is_empty() => {
                            let ty = Ty::Array(Rc::new(of.unwrap_or(tv.ty)), n as u64);
                            Ok(Tv::new(Const::Filled(Rc::new(tv.value), n as u64), ty))
                        }
                        // The program fills it.
                        Mode::Fold => Err(Stop::Unknown),
                        _ => Err(self.fail_error(too_many(n), e.span)),
                    };
                }
                let values = vec![tv.value; n.max(0) as usize];
                Ok(Tv::new(Const::List(Rc::new(values)), Ty::Array(Rc::new(of.unwrap_or(tv.ty)), n as u64)))
            }
            ExprKind::Unary(op, inner) => self.eval_unary(e, *op, inner, expected, mode),
            ExprKind::Binary(op, l, r) => self.eval_binary(e, *op, l, r, expected, mode),
            ExprKind::Catch { expr, binding, handler } => match self.eval(expr, expected, mode) {
                Err(Stop::Fail(error)) => {
                    self.push_scope();
                    if let Some(binding) = binding {
                        self.bind(&binding.name, error.clone());
                    }
                    let result = match &**handler {
                        CatchHandler::Value(fallback) => self.eval(fallback, expected, mode),
                        CatchHandler::Block(block) => {
                            self.exec_block(block, mode).map(|_| Tv::new(Const::Void, Ty::Void))
                        }
                        CatchHandler::Match(m) => self.eval_match(m, error, expected, mode),
                    };
                    self.pop_frame_scope();
                    result
                }
                other => other,
            },
            ExprKind::If { condition, then, otherwise } => match self.eval(condition, Some(&Ty::Bool), mode)?.value {
                Const::Bool(true) => self.eval(then, expected, mode),
                Const::Bool(false) => self.eval(otherwise, expected, mode),
                _ => Err(Stop::Unknown),
            },
            ExprKind::Match(m) => {
                let scrutinee = self.eval(&m.scrutinee, None, mode)?;
                self.eval_match(m, scrutinee, expected, mode)
            }
        }
    }

    /// The type a literal takes: the expected one when it is a number type.
    fn literal_type(&self, expected: Option<&Ty>, integer: bool) -> Ty {
        match expected {
            Some(t @ (Ty::Int { .. } | Ty::Bits(_))) if integer => t.clone(),
            Some(t @ Ty::Float { .. }) => t.clone(),
            _ if integer => Ty::IntLiteral,
            _ => Ty::FloatLiteral,
        }
    }

    fn eval_name(&mut self, e: &Expr, name: &str, mode: Mode) -> R<Tv> {
        if let Some(slot) = self.frame_slot(name) {
            return match slot.value {
                Const::Undefined | Const::Unknown => Err(Stop::Unknown),
                value => Ok(Tv::new(value, slot.ty)),
            };
        }
        if let Some(binding) = self.lookup_binding(name).cloned() {
            return match binding {
                Binding::Local { value: Some(Const::Unknown), .. } | Binding::ConstParam(_, Const::Unknown) => {
                    Err(Stop::Unknown)
                }
                Binding::Local { value: Some(value), ty, .. } | Binding::ConstParam(ty, value) => {
                    Ok(Tv::new(value, ty))
                }
                Binding::TypeParam(t) => Ok(Tv::new(Const::Type(t), Ty::Type)),
                Binding::Local { .. } => Err(self.runtime(mode, name, "not known at compile time", false)),
            };
        }
        let in_own_type =
            self.ctx.owner.is_some_and(|(owner, _)| decl_name(&self.decls[owner].decl).is_some_and(|n| n.name == name));
        if !in_own_type && let Some(Item::Decl(id)) = self.lookup_item(self.ctx.module, name) {
            return self.eval_decl(id, mode);
        }
        let val = self.quiet_check(e, None);
        self.val_to_tv(val)
    }

    /// A local of the function being evaluated.
    pub fn frame_slot(&self, name: &str) -> Option<Slot> {
        let frame = self.frames.last()?;
        frame.scopes.iter().rev().find_map(|scope| scope.get(name)).cloned()
    }

    fn push_scope(&mut self) {
        if let Some(frame) = self.frames.last_mut() {
            frame.scopes.push(HashMap::new());
        }
    }

    fn pop_frame_scope(&mut self) {
        if let Some(frame) = self.frames.last_mut() {
            frame.scopes.pop();
        }
    }

    fn bind(&mut self, name: &str, tv: Tv) {
        if let Some(scope) = self.frames.last_mut().and_then(|f| f.scopes.last_mut()) {
            scope.insert(name.to_string(), Slot { ty: tv.ty, value: tv.value, mutable: false });
        }
    }

    /// Whether a view is of an array that no longer changes.
    pub fn is_fixed(&self, view: &Const) -> bool {
        let Const::View(frame, name, ..) = view else { return false };
        let slot = self.frames.get(*frame).and_then(|f| f.scopes.iter().rev().find_map(|s| s.get(&**name)));
        slot.is_some_and(|slot| !slot.mutable)
    }

    fn eval_member(&mut self, e: &Expr, base: &Expr, name: &str, mode: Mode) -> R<Tv> {
        // Values of the standard library the compiler knows by name; the
        // modules written in Jack are read like the program's.
        let mut std_base = None;
        if let Some(path) = self.std_path(e) {
            if path.len() == 4 && path[1] == "target" {
                return Ok(Tv::new(Const::Symbol(path.join(".").into()), Ty::Unknown));
            }
            match self.quiet_check(base, None) {
                Val::Type(t) => std_base = Some(Tv::new(Const::Type(t), Ty::Type)),
                Val::Module(ModRef::Known(m)) => std_base = Some(Tv::new(Const::Module(m), Ty::Unknown)),
                _ => {
                    let val = self.quiet_check(e, None);
                    return self.val_to_tv(val);
                }
            }
        }
        // An array's length is part of its type, even for a runtime array.
        if name == "length"
            && let Val::Const(ty, value @ Const::Int(_)) = self.quiet_check(e, None)
        {
            return Ok(Tv::new(value, ty));
        }
        let base_tv = match std_base {
            Some(tv) => tv,
            None => self.eval(base, None, mode)?,
        };
        let member = || ast::Ident { name: name.to_string(), span: e.span };
        match base_tv.value {
            Const::Desc(d) => {
                let val = self.describe_member(&d, &member());
                self.val_to_tv(val)
            }
            Const::Filled(_, n) if name == "length" => Ok(Tv::new(Const::Int(n as i128), Ty::usize())),
            Const::List(items) if name == "length" => Ok(Tv::new(Const::Int(items.len() as i128), Ty::usize())),
            Const::View(.., length) if name == "length" => Ok(Tv::new(Const::Int(length as i128), Ty::usize())),
            Const::Str(s) if name == "length" => Ok(Tv::new(Const::Int(s.len() as i128), Ty::usize())),
            Const::Struct(id, fields) => {
                let members = self.members(id);
                match members.iter().position(|m| m.name.as_deref() == Some(name)) {
                    Some(i) => match &fields[i] {
                        Const::Undefined | Const::Unknown => Err(Stop::Unknown),
                        value => Ok(Tv::new(value.clone(), members[i].ty.clone())),
                    },
                    None => Err(Stop::Unknown),
                }
            }
            Const::Ref(..) => {
                let target = self.deref(&base_tv)?;
                let Const::Struct(id, _) = &target.value else { return Err(Stop::Unknown) };
                let members = self.members(*id);
                let i = members.iter().position(|m| m.name.as_deref() == Some(name)).ok_or(Stop::Unknown)?;
                let value = read_path(&target.value, &[i])?;
                if matches!(value, Const::Undefined | Const::Unknown) {
                    return Err(Stop::Unknown);
                }
                Ok(Tv::new(value, members[i].ty.clone()))
            }
            Const::Pointer(_) | Const::Address(..) => Err(self.memory_access(&base_tv.ty, mode)),
            Const::Module(m) => match self.items[m].get(name).copied() {
                Some(Item::Decl(id)) => self.eval_decl(id, mode),
                Some(Item::Module(ModRef::Known(m))) => Ok(Tv::new(Const::Module(m), Ty::Unknown)),
                _ => Err(Stop::Unknown),
            },
            Const::Type(Ty::Named(id)) => {
                let kind = self.types[id].kind;
                let members = self.members(id);
                if let Some(i) = members.iter().position(|m| m.name.as_deref() == Some(name))
                    && matches!(kind, TypeKind::Enum | TypeKind::Errors | TypeKind::Union)
                {
                    return Ok(Tv::new(Const::Member(id, i, None), Ty::Named(id)));
                }
                let val = self.quiet_check(e, None);
                self.val_to_tv(val)
            }
            Const::Type(_) => {
                let val = self.quiet_check(e, None);
                self.val_to_tv(val)
            }
            _ => Err(Stop::Unknown),
        }
    }

    /// Reading memory through a pointer made from an address: a register,
    /// or memory that only exists on the target.
    fn memory_access(&self, ty: &Ty, mode: Mode) -> Stop {
        match ty {
            Ty::Pointer(p) if p.volatile => self.runtime(mode, "a volatile access", "runtime", false),
            _ => self.runtime(mode, "memory at an address", "read at runtime", false),
        }
    }

    fn deref(&mut self, pointer: &Tv) -> R<Tv> {
        let to = match &pointer.ty {
            Ty::Pointer(p) => p.to.clone(),
            _ => Ty::Unknown,
        };
        match &pointer.value {
            Const::Ref(frame, name, path) => {
                let slot = self
                    .frames
                    .get(*frame)
                    .and_then(|f| f.scopes.iter().rev().find_map(|s| s.get(&**name)))
                    .cloned()
                    .ok_or(Stop::Unknown)?;
                Ok(Tv::new(read_path(&slot.value, path)?, to))
            }
            _ => Err(Stop::Unknown),
        }
    }

    /// The value in a local of a comptime evaluation, at a path inside it.
    fn read(&self, frame: usize, name: &str, path: &[usize]) -> R<Const> {
        let scopes = self.frames.get(frame).map(|f| &f.scopes).ok_or(Stop::Unknown)?;
        let slot = scopes.iter().rev().find_map(|s| s.get(name)).ok_or(Stop::Unknown)?;
        read_path(&slot.value, path)
    }

    /// An element of a slice, where it is.
    fn view_path(path: &[usize], start: usize, i: usize) -> Vec<usize> {
        path.iter().copied().chain([start + i]).collect()
    }

    /// The elements of an array or a slice, when they are known.
    pub fn elements(&self, value: &Const) -> R<Vec<Const>> {
        match value {
            Const::List(items) => Ok((**items).clone()),
            Const::View(frame, name, path, start, length) => {
                (0..*length).map(|i| self.read(*frame, name, &Self::view_path(path, *start, i))).collect()
            }
            _ => Err(Stop::Unknown),
        }
    }

    /// `a[low..high]`: a view of an array in a local, or of a part of
    /// another view; a part of a constant, which nothing changes.
    fn eval_slice(&mut self, e: &Expr, base: &Expr, low: Option<&Expr>, high: Option<&Expr>, mode: Mode) -> R<Tv> {
        let view = Ty::slice(Ty::Unknown, super::ty::Access::ReadWrite);
        let b = self.eval(base, Some(&view), mode)?;
        let length = match &b.value {
            Const::List(items) => items.len(),
            Const::Filled(_, n) => *n as usize,
            Const::Str(s) => s.len(),
            Const::View(.., length) => *length,
            Const::Pointer(_) | Const::Address(..) => return Err(self.memory_access(&b.ty, mode)),
            _ => return Err(Stop::Unknown),
        };
        let mut bound = |bound: Option<&Expr>, default: usize| -> R<usize> {
            let Some(bound) = bound else { return Ok(default) };
            let Const::Int(i) = self.eval(bound, Some(&Ty::usize()), mode)?.value else { return Err(Stop::Unknown) };
            if i < 0 || i as usize > length {
                let message = format!("{i} is out of bounds for an array of {length}");
                return Err(self.fail_error(message, bound.span));
            }
            Ok(i as usize)
        };
        let (low, high) = (bound(low, 0)?, bound(high, length)?);
        if low > high {
            return Err(self.fail_error(format!("the slice ends at {high}, before it starts at {low}"), e.span));
        }
        let of = match &b.ty {
            Ty::Array(of, _) => Ty::slice((**of).clone(), super::ty::Access::In),
            ty => ty.clone(),
        };
        let value = match b.value {
            Const::List(items) => Const::List(Rc::new(items[low..high].to_vec())),
            Const::Filled(element, _) if (high - low) as i128 > MOST_ELEMENTS => {
                Const::Filled(element, (high - low) as u64)
            }
            Const::Filled(element, _) => Const::List(Rc::new(vec![(*element).clone(); high - low])),
            Const::Str(s) => Const::Str(s[low..high].to_vec()),
            Const::View(frame, name, path, start, _) => Const::View(frame, name, path, start + low, high - low),
            _ => unreachable!(),
        };
        Ok(Tv::new(value, of))
    }

    fn eval_index(&mut self, e: &Expr, base: &Expr, index: &Expr, expected: Option<&Ty>, mode: Mode) -> R<Tv> {
        let array = self.array_read(base, expected);
        let b = self.eval(base, array.as_ref(), mode)?;
        if let Const::Type(_) = b.value {
            let val = self.quiet_check(e, None);
            return self.val_to_tv(val);
        }
        let Const::Int(i) = self.eval(index, Some(&Ty::usize()), mode)?.value else { return Err(Stop::Unknown) };
        let (items_len, element) = match (&b.value, &b.ty) {
            (Const::Filled(_, n), Ty::Array(of, _)) => (*n as usize, (**of).clone()),
            (Const::List(items), Ty::Array(of, _)) => (items.len(), (**of).clone()),
            (Const::List(items), _) => (items.len(), Ty::Unknown),
            (Const::Str(s), _) => (s.len(), Ty::Char),
            (Const::View(.., length), Ty::Str) => (*length, Ty::Char),
            (Const::View(.., length), Ty::Slice(p)) => (*length, p.to.clone()),
            (Const::Pointer(_) | Const::Address(..), _) => return Err(self.memory_access(&b.ty, mode)),
            _ => return Err(Stop::Unknown),
        };
        if i < 0 || i as usize >= items_len {
            let message = format!("index {i} is out of bounds for an array of {items_len}");
            return Err(self.fail_error(message, index.span));
        }
        let value = match &b.value {
            Const::List(items) => items[i as usize].clone(),
            Const::Filled(element, _) => (**element).clone(),
            Const::Str(s) => Const::Int(s[i as usize] as i128),
            Const::View(frame, name, path, start, _) => {
                self.read(*frame, name, &Self::view_path(path, *start, i as usize))?
            }
            _ => unreachable!(),
        };
        if matches!(value, Const::Undefined | Const::Unknown) {
            return Err(Stop::Unknown);
        }
        Ok(Tv::new(value, element))
    }

    fn eval_struct_literal(
        &mut self,
        ty: &Expr,
        base: Option<&Expr>,
        entries: &[ast::Entry],
        elided: bool,
        mode: Mode,
    ) -> R<Tv> {
        if elided {
            return Err(Stop::Unknown);
        }
        let Val::Type(Ty::Named(id)) = self.quiet_check(ty, None) else { return Err(Stop::Unknown) };
        if self.types[id].kind != TypeKind::Struct || self.types[id].elided {
            return Err(Stop::Unknown);
        }
        let members = self.members(id);
        let fields: Vec<Const> = match base {
            Some(base) => match self.eval(base, Some(&Ty::Named(id)), mode)?.value {
                Const::Struct(_, fields) => (*fields).clone(),
                _ => return Err(Stop::Unknown),
            },
            None => members.iter().map(|m| if m.name.is_some() { Const::Undefined } else { Const::Int(0) }).collect(),
        };
        let mut value = Const::Struct(id, Rc::new(fields));
        for entry in entries {
            let i = members
                .iter()
                .position(|m| m.name.as_deref() == Some(entry.field.name.as_str()))
                .ok_or(Stop::Unknown)?;
            let mut path = vec![i];
            let mut field_ty = members[i].ty.clone();
            for index in &entry.indices {
                let Const::Int(n) = self.eval(index, Some(&Ty::usize()), mode)?.value else {
                    return Err(Stop::Unknown);
                };
                path.push(n as usize);
                field_ty = match field_ty {
                    Ty::Array(of, _) => (*of).clone(),
                    _ => Ty::Unknown,
                };
            }
            let v = self.eval(&entry.value, Some(&field_ty), mode)?;
            let v = self.convert_declared(v, &field_ty, entry.value.span)?;
            write_path(&mut value, &path, v.value)?;
        }
        Ok(Tv::new(value, Ty::Named(id)))
    }

    /// A value given to a declared type: a literal takes the type, and an
    /// integer must fit it.
    fn convert_declared(&mut self, tv: Tv, declared: &Ty, span: Span) -> R<Tv> {
        if let Const::Int(n) = tv.value
            && range(declared).is_some()
        {
            if !fits(n, declared) {
                let shown = self.show(declared);
                return Err(self.fail_error(format!("{n} does not fit in {shown}"), span));
            }
            return Ok(Tv::new(tv.value, declared.clone()));
        }
        if declared.is_unknown() || matches!(declared, Ty::Type) {
            return Ok(tv);
        }
        Ok(in_format(Tv::new(tv.value, declared.clone())))
    }

    fn eval_unary(&mut self, e: &Expr, op: UnaryOp, inner: &Expr, expected: Option<&Ty>, mode: Mode) -> R<Tv> {
        match op {
            UnaryOp::Negate => {
                let tv = self.eval(inner, expected, mode)?;
                if let Some(operator) = self.declared_negation(&tv.ty) {
                    return self.call_operator(operator, vec![tv], e.span, mode);
                }
                match tv.value {
                    Const::Int(n) => self.checked(-n, &tv.ty, e.span),
                    Const::Float(bits) => Ok(Tv::new(Const::Float((-f64::from_bits(bits)).to_bits()), tv.ty)),
                    _ => Err(Stop::Unknown),
                }
            }
            UnaryOp::Not => match self.eval(inner, Some(&Ty::Bool), mode)?.value {
                Const::Bool(b) => Ok(Tv::new(Const::Bool(!b), Ty::Bool)),
                _ => Err(Stop::Unknown),
            },
            UnaryOp::BitNot => {
                let tv = self.eval(inner, expected, mode)?;
                match (&tv.value, &tv.ty) {
                    (Const::Int(n), Ty::Bits(bits)) => {
                        Ok(Tv::new(Const::Int(!n & ((1i128 << bits) - 1)), tv.ty.clone()))
                    }
                    _ => Err(Stop::Unknown),
                }
            }
            UnaryOp::AddressOf => self.address_of(inner, mode),
            UnaryOp::Deref => {
                let pointer = self.eval(inner, None, mode)?;
                match pointer.value {
                    Const::Ref(..) => self.deref(&pointer),
                    Const::Pointer(_) | Const::Address(..) => Err(self.memory_access(&pointer.ty, mode)),
                    _ => Err(Stop::Unknown),
                }
            }
        }
    }

    /// `&x`: a pointer to a local of the evaluation, or the address of a
    /// global, which the linker fills in.
    fn address_of(&mut self, inner: &Expr, mode: Mode) -> R<Tv> {
        let inner = &*self.with_calls_done(inner, mode)?;
        if let Ok((frame, name, path, ty)) = self.place(inner, mode) {
            let pointer = Ty::pointer(ty, super::ty::Access::ReadWrite);
            return Ok(Tv::new(Const::Ref(frame, name.into(), Rc::new(path)), pointer));
        }
        let mut root = inner;
        while let ExprKind::Member(base, _)
        | ExprKind::NamedMember(base, _)
        | ExprKind::Index(base, _)
        | ExprKind::Paren(base) = &root.kind
        {
            root = base;
        }
        if let Some((id, offset)) = self.global_offset(inner, mode) {
            let ty = self.ty_of(inner, None);
            return Ok(Tv::new(Const::Address(id, offset), Ty::pointer(ty, super::ty::Access::ReadWrite)));
        }
        match &root.kind {
            ExprKind::Name(name) if self.lookup_binding(name).is_some() => {
                Err(self.runtime(mode, name.clone(), "not known at compile time", false))
            }
            _ => Err(Stop::Unknown),
        }
    }

    /// A global and an offset in bytes inside it, when an expression names
    /// one at a place known at compile time.
    fn global_offset(&mut self, e: &Expr, mode: Mode) -> Option<(DeclId, u64)> {
        if let Some(id) = self.global_named(e) {
            return (!self.decls[id].decl.qualifiers.comptime).then_some((id, 0));
        }
        match &e.kind {
            ExprKind::Paren(inner) => self.global_offset(inner, mode),
            ExprKind::Member(base, member) => {
                let (id, offset) = self.global_offset(base, mode)?;
                let Ty::Named(t) = self.ty_of(base, None) else { return None };
                let i = self.members(t).iter().position(|m| m.name.as_deref() == Some(&member.name))?;
                let (bits, width) = *self.type_layout(t).fields.get(i)?;
                (bits % 8 == 0 && width % 8 == 0 && self.types[t].backing.is_none()).then_some((id, offset + bits / 8))
            }
            ExprKind::NamedMember(base, name) => {
                let member = self.member_named(name, mode).ok()?;
                self.global_offset(&Expr { kind: ExprKind::Member(base.clone(), member), span: e.span }, mode)
            }
            ExprKind::Index(base, index) => {
                let (id, offset) = self.global_offset(base, mode)?;
                let Ty::Array(of, _) = self.ty_of(base, None) else { return None };
                let Const::Int(i) = self.eval(index, Some(&Ty::usize()), mode).ok()?.value else { return None };
                Some((id, offset + i as u64 * self.layout(&of)?.size))
            }
            _ => None,
        }
    }

    /// The member that `x.@(name)` names. The checker reports a name that is
    /// not known, wherever the expression is.
    fn member_named(&mut self, name: &Expr, mode: Mode) -> R<ast::Ident> {
        let text = match self.eval(name, Some(&Ty::Str), Mode::Comptime) {
            Ok(tv) => tv.value,
            Err(Stop::Runtime { .. }) if mode == Mode::Fold => return Err(Stop::Unknown),
            Err(stop) => return Err(stop),
        };
        let Const::Str(text) = text else { return Err(Stop::Unknown) };
        Ok(ast::Ident { name: String::from_utf8_lossy(&text).into_owned(), span: name.span })
    }

    /// A place with the calls it contains done, each replaced by a name for
    /// its result: what follows can look at the place several times.
    fn with_calls_done<'e>(&mut self, e: &'e Expr, mode: Mode) -> R<Cow<'e, Expr>> {
        // Without a local, a call can change nothing.
        if self.frames.is_empty() || !calls(e) {
            return Ok(Cow::Borrowed(e));
        }
        let kind = match &e.kind {
            ExprKind::Paren(inner) => ExprKind::Paren(Box::new(self.call_done(inner, None, mode)?)),
            ExprKind::Unary(UnaryOp::Deref, inner) => {
                ExprKind::Unary(UnaryOp::Deref, Box::new(self.call_done(inner, None, mode)?))
            }
            ExprKind::Member(base, member) => {
                ExprKind::Member(Box::new(self.call_done(base, None, mode)?), member.clone())
            }
            ExprKind::NamedMember(base, name) => {
                let base = Box::new(self.call_done(base, None, mode)?);
                ExprKind::Member(base, self.member_named(name, mode)?)
            }
            ExprKind::Index(base, index) => {
                let base = Box::new(self.call_done(base, None, mode)?);
                ExprKind::Index(base, Box::new(self.call_done(index, Some(&Ty::usize()), mode)?))
            }
            _ => return Ok(Cow::Borrowed(e)),
        };
        Ok(Cow::Owned(Expr { kind, span: e.span }))
    }

    /// The same, for a part of a place: its value, when it is not one.
    fn call_done(&mut self, e: &Expr, expected: Option<&Ty>, mode: Mode) -> R<Expr> {
        if !calls(e) {
            return Ok(e.clone());
        }
        if expected.is_none()
            && matches!(
                e.kind,
                ExprKind::Paren(_)
                    | ExprKind::Unary(UnaryOp::Deref, _)
                    | ExprKind::Member(..)
                    | ExprKind::NamedMember(..)
                    | ExprKind::Index(..)
            )
        {
            return Ok(self.with_calls_done(e, mode)?.into_owned());
        }
        let tv = match self.eval(e, expected, mode) {
            Ok(tv) => tv,
            Err(Stop::Unknown) => return Ok(e.clone()),
            Err(stop) => return Err(stop),
        };
        // A specialization, such as `Queue(u8, 4)`, is not a value.
        if matches!(tv.value, Const::Type(_) | Const::Module(_) | Const::Desc(_) | Const::Symbol(_)) {
            return Ok(e.clone());
        }
        self.held += 1;
        let name = format!("{HELD}{}", self.held);
        self.bind(&name, tv);
        Ok(Expr { kind: ExprKind::Name(name), span: e.span })
    }

    /// Where an assignable expression lives in the evaluation: its frame,
    /// the local's name, the path inside it, and its type.
    fn place(&mut self, target: &Expr, mode: Mode) -> R<(usize, String, Vec<usize>, Ty)> {
        match &target.kind {
            ExprKind::Paren(inner) => self.place(inner, mode),
            ExprKind::Name(name) => {
                // The result of a call is a value, not a place.
                let slot = self.frame_slot(name).filter(|_| !name.starts_with(HELD)).ok_or(Stop::Unknown)?;
                Ok((self.frames.len() - 1, name.clone(), Vec::new(), slot.ty))
            }
            ExprKind::Unary(UnaryOp::Deref, pointer) => self.place_of_pointer(pointer, mode),
            ExprKind::Member(base, member) => {
                let (frame, name, mut path, ty) = match self.place(base, mode) {
                    Ok(place) => place,
                    Err(_) => self.place_of_pointer(base, mode)?,
                };
                let ty = match ty {
                    Ty::Pointer(p) => {
                        // A local holding a pointer: follow it.
                        let pointer = self.eval(base, None, mode)?;
                        let Const::Ref(frame, name, inner) = pointer.value else { return Err(Stop::Unknown) };
                        let Ty::Named(id) = p.to.clone() else { return Err(Stop::Unknown) };
                        let members = self.members(id);
                        let i = members
                            .iter()
                            .position(|m| m.name.as_deref() == Some(member.name.as_str()))
                            .ok_or(Stop::Unknown)?;
                        let mut path = (*inner).clone();
                        path.push(i);
                        return Ok((frame, name.to_string(), path, members[i].ty.clone()));
                    }
                    other => other,
                };
                let Ty::Named(id) = ty else { return Err(Stop::Unknown) };
                let members = self.members(id);
                let i = members
                    .iter()
                    .position(|m| m.name.as_deref() == Some(member.name.as_str()))
                    .ok_or(Stop::Unknown)?;
                path.push(i);
                Ok((frame, name, path, members[i].ty.clone()))
            }
            ExprKind::NamedMember(base, name) => {
                let member = self.member_named(name, mode)?;
                self.place(&Expr { kind: ExprKind::Member(base.clone(), member), span: target.span }, mode)
            }
            ExprKind::Index(base, index) => {
                let (frame, name, path, start, n, of) = match self.place(base, mode) {
                    Ok((frame, name, path, Ty::Array(of, n))) => (frame, name, path, 0, n as usize, (*of).clone()),
                    // A slice: the element is where the array is.
                    Ok(_) | Err(Stop::Unknown) => {
                        let b = self.eval(base, None, mode)?;
                        let (Const::View(frame, name, path, start, n), Ty::Slice(p)) = (b.value, b.ty) else {
                            return Err(Stop::Unknown);
                        };
                        (frame, name.to_string(), (*path).clone(), start, n, p.to.clone())
                    }
                    Err(stop) => return Err(stop),
                };
                let Const::Int(i) = self.eval(index, Some(&Ty::usize()), mode)?.value else {
                    return Err(Stop::Unknown);
                };
                if i < 0 || i as usize >= n {
                    return Err(self.fail_error(format!("index {i} is out of bounds for an array of {n}"), index.span));
                }
                Ok((frame, name, Self::view_path(&path, start, i as usize), of))
            }
            _ => Err(Stop::Unknown),
        }
    }

    fn place_of_pointer(&mut self, pointer: &Expr, mode: Mode) -> R<(usize, String, Vec<usize>, Ty)> {
        let p = self.eval(pointer, None, mode)?;
        match (&p.value, &p.ty) {
            (Const::Ref(frame, name, path), Ty::Pointer(to)) => {
                Ok((*frame, name.to_string(), (**path).clone(), to.to.clone()))
            }
            (Const::Pointer(_) | Const::Address(..), _) => Err(self.memory_access(&p.ty, mode)),
            _ => Err(Stop::Unknown),
        }
    }

    fn store(&mut self, frame: usize, name: &str, path: &[usize], value: Const) -> R<()> {
        let slot = self.frames[frame].scopes.iter_mut().rev().find_map(|s| s.get_mut(name)).ok_or(Stop::Unknown)?;
        write_path(&mut slot.value, path, value)
    }

    /// An integer result checked against its type: overflow is an error at
    /// compile time.
    fn checked(&mut self, value: i128, ty: &Ty, span: Span) -> R<Tv> {
        if !fits(value, ty) {
            let shown = self.show(ty);
            return Err(self.fail_error(format!("{value} does not fit in {shown}"), span));
        }
        Ok(Tv::new(Const::Int(value), ty.clone()))
    }

    /// Two operands of one type: a literal takes the type of the other.
    fn eval_operands(&mut self, l: &Expr, r: &Expr, hint: Option<&Ty>, mode: Mode) -> (R<Tv>, R<Tv>) {
        let typed = |tv: &R<Tv>| {
            tv.as_ref().ok().map(|tv| tv.ty.clone()).filter(|t| !matches!(t, Ty::IntLiteral | Ty::FloatLiteral))
        };
        if self.is_literal(l) && !self.is_literal(r) {
            let b = self.eval(r, hint, mode);
            let a = self.eval(l, typed(&b).as_ref().or(hint), mode);
            (a, b)
        } else {
            let a = self.eval(l, hint, mode);
            let b = self.eval(r, typed(&a).as_ref().or(hint), mode);
            (a, b)
        }
    }

    fn eval_binary(&mut self, e: &Expr, op: BinaryOp, l: &Expr, r: &Expr, expected: Option<&Ty>, mode: Mode) -> R<Tv> {
        use BinaryOp::*;
        if matches!(op, And | Or) {
            let a = self.eval(l, Some(&Ty::Bool), mode)?;
            let b = self.eval(r, Some(&Ty::Bool), mode)?;
            return match (a.value, b.value) {
                (Const::Bool(a), Const::Bool(b)) => {
                    Ok(Tv::new(Const::Bool(if op == And { a && b } else { a || b }), Ty::Bool))
                }
                _ => Err(Stop::Unknown),
            };
        }
        let comparison = is_comparison(op);
        let shift = matches!(op, Shl | Shr);
        let hint = if comparison { None } else { expected };
        let (a, b) = if shift {
            (self.eval(l, hint, mode), self.eval(r, None, mode))
        } else {
            self.eval_operands(l, r, hint, mode)
        };
        // The divisor and the shift amount are checked when known, whatever
        // the other operand.
        if let Ok(Tv { value: Const::Int(n), .. }) = &b {
            let n = *n;
            if matches!(op, Div | Rem) && n == 0 {
                return Err(self.fail_error("division by zero".into(), e.span));
            }
            if shift && n < 0 {
                // A signed amount is an error of its own.
                let literal = matches!(b, Ok(Tv { ty: Ty::IntLiteral, .. }));
                let message = format!("shift amount {n} is negative");
                return Err(if literal { self.fail_error(message, e.span) } else { Stop::Unknown });
            }
            if shift {
                let shifted = match &a {
                    Ok(a) => a.ty.clone(),
                    Err(_) => match self.quiet_check(l, hint) {
                        Val::Value(v) => v.ty,
                        _ => Ty::Unknown,
                    },
                };
                let width = match shifted {
                    Ty::Int { bits, .. } | Ty::Bits(bits) => Some(bits as i128),
                    _ => None,
                };
                if let Some(width) = width
                    && n >= width
                {
                    return Err(
                        self.fail_error(format!("shift amount {n} is not smaller than the width {width}"), e.span)
                    );
                }
            }
        }
        let (a, b) = (a?, b?);
        if matches!(a.value, Const::Unknown | Const::Undefined) || matches!(b.value, Const::Unknown | Const::Undefined)
        {
            return Err(Stop::Unknown);
        }
        if let Some(operator) = self.declared_operator(op, &a.ty) {
            let operands = if operator.swapped { vec![b, a] } else { vec![a, b] };
            let result = self.call_operator(operator, operands, e.span, mode)?;
            return match result.value {
                Const::Bool(value) => Ok(Tv::new(Const::Bool(value != operator.negated), Ty::Bool)),
                _ => Ok(result),
            };
        }
        if matches!(op, Eq | Ne) {
            let equal = self.equal(&a.value, &b.value, e.span, mode)?;
            return Ok(Tv::new(Const::Bool(equal == (op == Eq)), Ty::Bool));
        }
        if let (Const::Float(_), _) | (_, Const::Float(_)) = (&a.value, &b.value) {
            return self.float_binary(op, &a, &b);
        }
        let (Const::Int(x), Const::Int(y)) = (&a.value, &b.value) else { return Err(Stop::Unknown) };
        let (x, y) = (*x, *y);
        if comparison {
            let result = match op {
                Lt => x < y,
                Le => x <= y,
                Gt => x > y,
                _ => x >= y,
            };
            return Ok(Tv::new(Const::Bool(result), Ty::Bool));
        }
        let ty = if shift || !matches!(a.ty, Ty::IntLiteral) { a.ty.clone() } else { b.ty.clone() };
        let ty = if matches!(ty, Ty::IntLiteral) { self.literal_type(expected, true) } else { ty };
        let too_large = |c: &mut Self| c.fail_error("the value is too large".into(), e.span);
        let bits = matches!(ty, Ty::Bits(_));
        let mask = |v: i128| match &ty {
            Ty::Bits(n) => v & ((1i128 << n) - 1),
            _ => v,
        };
        let value = match op {
            Add => x.checked_add(y).ok_or_else(|| too_large(self))?,
            Sub => x.checked_sub(y).ok_or_else(|| too_large(self))?,
            Mul => x.checked_mul(y).ok_or_else(|| too_large(self))?,
            Div => x / y,
            Rem => x % y,
            AddWrap | SubWrap | MulWrap => {
                let raw = match op {
                    AddWrap => x.wrapping_add(y),
                    SubWrap => x.wrapping_sub(y),
                    _ => x.wrapping_mul(y),
                };
                let wrapped = wrap(raw, &ty).ok_or(Stop::Unknown)?;
                return Ok(Tv::new(Const::Int(wrapped), ty));
            }
            Shl if bits => mask(x << y),
            Shl => x
                .checked_mul(1i128.checked_shl(y.min(128) as u32).ok_or_else(|| too_large(self))?)
                .ok_or_else(|| too_large(self))?,
            Shr => x >> y.min(127),
            BitAnd => x & y,
            BitOr => x | y,
            BitXor => x ^ y,
            _ => return Err(Stop::Unknown),
        };
        self.checked(value, &ty, e.span)
    }

    fn float_binary(&mut self, op: BinaryOp, a: &Tv, b: &Tv) -> R<Tv> {
        use BinaryOp::*;
        let ty = if matches!(a.ty, Ty::Float { .. }) { a.ty.clone() } else { b.ty.clone() };
        // A literal takes the other operand's type.
        let operand = |tv: &Tv| float(&in_format(Tv::new(tv.value.clone(), ty.clone())).value);
        let (Some(x), Some(y)) = (operand(a), operand(b)) else { return Err(Stop::Unknown) };
        let format = match ty {
            Ty::Float { exponent, mantissa } => (exponent, mantissa),
            _ => (11, 52),
        };
        let value = match op {
            Add => super::soft::add(x, y, format),
            Sub => super::soft::add(x, -y, format),
            Mul => super::soft::mul(x, y, format),
            Div => super::soft::div(x, y, format),
            Lt | Le | Gt | Ge => {
                let result = match op {
                    Lt => x < y,
                    Le => x <= y,
                    Gt => x > y,
                    _ => x >= y,
                };
                return Ok(Tv::new(Const::Bool(result), Ty::Bool));
            }
            _ => return Err(Stop::Unknown),
        };
        Ok(Tv::new(Const::Float(value.to_bits()), ty))
    }

    /// Like any call, evaluated only in a compile-time context.
    fn call_operator(&mut self, operator: Operator, operands: Vec<Tv>, span: Span, mode: Mode) -> R<Tv> {
        if mode == Mode::Fold {
            return Err(Stop::Unknown);
        }
        self.call(operator.decl, Some(operator.of), operands, span, mode)
    }

    /// Whether two values are equal; unknown when a part is.
    fn equal(&mut self, a: &Const, b: &Const, span: Span, mode: Mode) -> R<bool> {
        if let (Const::Struct(id, _) | Const::Member(id, ..), Const::Struct(other, _) | Const::Member(other, ..)) =
            (a, b)
            && id == other
            && let Some(operator) = self.declared_operator(BinaryOp::Eq, &Ty::Named(*id))
        {
            let operand = |c: &Const| Tv::new(c.clone(), Ty::Named(*id));
            return match self.call_operator(operator, vec![operand(a), operand(b)], span, mode)?.value {
                Const::Bool(equal) => Ok(equal),
                _ => Err(Stop::Unknown),
            };
        }
        match (a, b) {
            (Const::Unknown | Const::Undefined, _) | (_, Const::Unknown | Const::Undefined) => Err(Stop::Unknown),
            (Const::Float(x), Const::Float(y)) => Ok(f64::from_bits(*x) == f64::from_bits(*y)),
            (Const::List(x), Const::List(y)) | (Const::Struct(_, x), Const::Struct(_, y)) => {
                if x.len() != y.len() {
                    return Ok(false);
                }
                for (p, q) in x.iter().zip(y.iter()) {
                    if !self.equal(p, q, span, mode)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            (Const::Member(t, i, p), Const::Member(u, j, q)) => {
                if t != u || i != j {
                    return Ok(false);
                }
                match (p, q) {
                    (Some(p), Some(q)) => self.equal(p, q, span, mode),
                    _ => Ok(true),
                }
            }
            (Const::Address(..), _) | (_, Const::Address(..)) => Err(Stop::Unknown),
            _ => Ok(a == b),
        }
    }

    // --------------------------------------------------------------- calls

    fn eval_call(&mut self, e: &Expr, callee: &Expr, args: &[Expr], expected: Option<&Ty>, mode: Mode) -> R<Tv> {
        // Like any call, evaluated only in a compile-time context.
        // A receiver is looked at several times.
        let callee = &*self.with_calls_done(callee, mode)?;
        match self.chosen(callee, args) {
            Some((Val::Builtin(Builtin::Math(f)), args)) => {
                return if mode == Mode::Fold { Err(Stop::Unknown) } else { self.eval_math(f, args, expected, mode) };
            }
            Some((Val::Builtin(Builtin::Literal(ty)), [arg])) => return self.eval(arg, Some(&ty), mode),
            Some((Val::Func { decl, instance, receiver: false }, args)) => {
                let mut values = Vec::new();
                self.eval_arguments(decl, instance, args, mode, &mut values)?;
                if mode == Mode::Fold {
                    return Err(Stop::Unknown);
                }
                return self.call(decl, instance, values, e.span, mode);
            }
            Some((Val::Func { decl, instance: Some(id), receiver: true }, args))
                if let ExprKind::Member(base, _) = &callee.kind =>
            {
                let base_tv = self.eval(base, None, mode)?;
                return self.call_on(base, base_tv, (decl, id), args, e.span, mode);
            }
            // None fits, or several do.
            Some((Val::Unknown, _)) => return Err(Stop::Unknown),
            _ => {}
        }
        // Methods called on a value, and the conversions named on a type.
        if let ExprKind::Member(base, member) = &callee.kind {
            let name = member.name.as_str();
            let base_tv = match self.eval(base, None, mode) {
                Ok(tv) => tv,
                Err(Stop::Unknown) => {
                    // Still evaluate the arguments: a comptime argument
                    // must be known whatever the receiver.
                    return Err(Stop::Unknown);
                }
                Err(stop) => return Err(stop),
            };
            match (&base_tv.value, name) {
                (Const::Type(t), "from" | "truncate") => {
                    let [arg] = args else { return Err(Stop::Unknown) };
                    let t = t.clone();
                    // An array becomes a slice where it is; the elements of
                    // a literal are raw bits.
                    let expected = match &t {
                        Ty::Slice(p) => {
                            let of = p.to.bit_width().map_or(p.to.clone(), Ty::Bits);
                            Some(Ty::slice(of, super::ty::Access::In))
                        }
                        Ty::Str => Some(Ty::slice(Ty::Bits(8), super::ty::Access::In)),
                        Ty::Named(_) => self.layout(&t).map(|l| Ty::Array(Rc::new(Ty::Bits(8)), l.size)),
                        _ => super::expr::literal_bytes(arg),
                    };
                    let value = self.eval(arg, expected.as_ref(), mode)?;
                    return if name == "from" {
                        self.convert(&t, value, e.span, mode)
                    } else {
                        self.truncate(&t, value)
                    };
                }
                (Const::Type(Ty::Named(id)), _) if self.types[*id].kind == TypeKind::Union => {
                    let id = *id;
                    let members = self.members(id);
                    if let Some(i) = members.iter().position(|m| m.name.as_deref() == Some(name)) {
                        let [arg] = args else { return Err(Stop::Unknown) };
                        let payload = self.eval(arg, Some(&members[i].ty), mode)?;
                        let payload = self.convert_declared(payload, &members[i].ty, arg.span)?;
                        return Ok(Tv::new(Const::Member(id, i, Some(Rc::new(payload.value))), Ty::Named(id)));
                    }
                }
                (Const::Str(_), "text") if matches!(base_tv.ty, Ty::StringN(_)) => {
                    return Ok(Tv::new(base_tv.value, Ty::Str));
                }
                (Const::Type(Ty::StringN(capacity)), "format") => {
                    let [arg] = args else { return Err(Stop::Unknown) };
                    let capacity = *capacity;
                    return self.eval_format(arg, capacity, e.span, mode);
                }
                (Const::List(_) | Const::View(..), "equals") if base_tv.ty != Ty::Str => {
                    let [arg] = args else { return Err(Stop::Unknown) };
                    let view = Ty::slice(Ty::Unknown, super::ty::Access::In);
                    let other = self.eval(arg, Some(&view), mode)?;
                    let (a, b) = (self.elements(&base_tv.value)?, self.elements(&other.value)?);
                    if a.len() != b.len() {
                        return Ok(Tv::new(Const::Bool(false), Ty::Bool));
                    }
                    for (x, y) in a.iter().zip(&b) {
                        if !self.equal(x, y, e.span, mode)? {
                            return Ok(Tv::new(Const::Bool(false), Ty::Bool));
                        }
                    }
                    return Ok(Tv::new(Const::Bool(true), Ty::Bool));
                }
                (Const::Type(_) | Const::Module(_) | Const::Desc(_), _) => {}
                _ => {
                    // A function named on the value's type, with the value
                    // as receiver.
                    let receiver_type = match &base_tv.ty {
                        Ty::Pointer(p) => p.to.clone(),
                        other => other.clone(),
                    };
                    let function = match receiver_type {
                        Ty::Named(id) => self.namespace_entry(id, name).map(|decl| (id, decl)),
                        other => self.function_of_builtin(&other, name),
                    };
                    if let Some((id, decl)) = function {
                        return self.call_on(base, base_tv, (decl, id), args, e.span, mode);
                    }
                    // A function in a field, as in a table's element.
                    if !matches!(self.eval(callee, None, mode), Ok(Tv { value: Const::Function(..), .. })) {
                        return Err(Stop::Unknown);
                    }
                }
            }
        }
        if let ExprKind::Name(name) = &callee.kind
            && self.frame_slot(name).is_none()
            && self.lookup_binding(name).is_none()
            && self.lookup_item(self.ctx.module, name).is_none()
        {
            match name.as_str() {
                "panic" => {
                    if mode == Mode::Fold {
                        return Err(Stop::Unknown);
                    }
                    let message = match args.first().map(|a| self.eval(a, Some(&Ty::Str), mode)) {
                        Some(Ok(Tv { value: Const::Str(s), .. })) => String::from_utf8_lossy(&s).into_owned(),
                        _ => String::new(),
                    };
                    return Err(Stop::Panic(message));
                }
                "assert" => {
                    let [arg] = args else { return Err(Stop::Unknown) };
                    return match self.eval(arg, Some(&Ty::Bool), mode)?.value {
                        Const::Bool(false) => Err(self.fail_error("the assertion is false".into(), arg.span)),
                        _ => Ok(Tv::new(Const::Void, Ty::Void)),
                    };
                }
                _ => {}
            }
        }
        let f = match self.eval(callee, None, mode) {
            Ok(f) => f,
            Err(Stop::Unknown) => {
                let val = self.quiet_check(e, expected);
                return self.val_to_tv(val);
            }
            Err(stop) => return Err(stop),
        };
        match f.value {
            Const::Function(decl, instance) => {
                let mut values = Vec::new();
                self.eval_arguments(decl, instance, args, mode, &mut values)?;
                if mode == Mode::Fold {
                    return Err(Stop::Unknown);
                }
                self.call(decl, instance, values, e.span, mode)
            }
            Const::Symbol(s) if &*s == "@target.has_float" => {
                let [exponent, mantissa] = args else { return Err(Stop::Unknown) };
                let mut number = |arg| match self.eval(arg, Some(&Ty::usize()), mode)?.value {
                    Const::Int(n) => u32::try_from(n).map_err(|_| Stop::Unknown),
                    _ => Err(Stop::Unknown),
                };
                let has = super::ty::processor_has(number(exponent)?, number(mantissa)?);
                Ok(Tv::new(Const::Bool(has), Ty::Bool))
            }
            Const::Symbol(s) if &*s == "@build.has_option" => {
                let [arg] = args else { return Err(Stop::Unknown) };
                let Const::Str(name) = self.eval(arg, Some(&Ty::Str), mode)?.value else { return Err(Stop::Unknown) };
                let defined = build().option(&String::from_utf8_lossy(&name)).is_some();
                Ok(Tv::new(Const::Bool(defined), Ty::Bool))
            }
            Const::Type(_) => {
                // A specialization of a generic type.
                let val = self.quiet_check(e, expected);
                self.val_to_tv(val)
            }
            _ => Err(Stop::Unknown),
        }
    }

    /// A call of a function of a type on a value of it.
    fn call_on(
        &mut self,
        base: &Expr,
        base_tv: Tv,
        (decl, id): (DeclId, TypeId),
        args: &[Expr],
        span: Span,
        mode: Mode,
    ) -> R<Tv> {
        if mode == Mode::Fold {
            return Err(Stop::Unknown);
        }
        let info = self.signature(decl, Some(id));
        // A constant is not in a local: it gets a place for
        // the call, which only reads it.
        let mut constant = None;
        let receiver = match info.params.first().map(|p| &p.ty) {
            Some(Ty::Pointer(p)) if !matches!(base_tv.ty, Ty::Pointer(_)) => {
                if !p.access.writes() && self.place(base, mode).is_err() {
                    let ty = Ty::pointer(base_tv.ty.clone(), super::ty::Access::In);
                    constant = Some(Slot { ty: base_tv.ty, value: base_tv.value, mutable: false });
                    let path = Rc::new(Vec::new());
                    Tv::new(Const::Ref(self.frames.len(), "a constant".into(), path), ty)
                } else {
                    self.address_of(base, mode)?
                }
            }
            // By value: what the pointer points to.
            Some(first) if !matches!(first, Ty::Pointer(_)) && matches!(base_tv.ty, Ty::Pointer(_)) => {
                self.eval(&deref(base), None, mode)?
            }
            _ => base_tv,
        };
        let mut values = vec![receiver];
        self.eval_arguments(decl, Some(id), args, mode, &mut values)?;
        let Some(constant) = constant else {
            return self.call(decl, Some(id), values, span, mode);
        };
        let frame = self.frames.len();
        self.frames.push(Frame { scopes: vec![HashMap::from([("a constant".to_string(), constant)])] });
        let result = self.call(decl, Some(id), values, span, mode).and_then(|tv| match &tv.value {
            // What points into the constant is constant too.
            Const::View(f, ..) if *f == frame => Ok(Tv::new(Const::List(Rc::new(self.elements(&tv.value)?)), tv.ty)),
            Const::Ref(f, ..) if *f == frame => Err(Stop::Unknown),
            _ => Ok(tv),
        });
        self.frames.pop();
        result
    }

    /// What a call calls when several functions have its name: the types of
    /// the arguments choose, with those of this evaluation's locals.
    fn chosen<'a>(&mut self, callee: &Expr, args: &'a [Expr]) -> Option<(Val, &'a [Expr])> {
        if !self.is_shared(callee) {
            return None;
        }
        let mut scope = HashMap::new();
        for (name, slot) in self.frames.last().iter().flat_map(|f| f.scopes.iter().flatten()) {
            let binding = match &slot.value {
                Const::Type(t) => Binding::TypeParam(t.clone()),
                value => Binding::Local {
                    ty: slot.ty.clone(),
                    mutable: slot.mutable,
                    value: (!slot.mutable).then(|| value.clone()),
                    span: callee.span,
                    align: None,
                    kind: super::LocalKind::Local,
                },
            };
            scope.insert(name.clone(), binding);
        }
        self.ctx.scopes.push(scope);
        // Those locals are not where the program declares them.
        let recording = std::mem::replace(&mut self.index.on, false);
        let chosen = self.choosing_anew(|c| c.callee_of(callee, args));
        self.index.on = recording;
        self.ctx.scopes.pop();
        Some(chosen)
    }

    /// `string(N).format(...)`: the text of its placeholders.
    fn eval_format(&mut self, arg: &Expr, capacity: u64, span: Span, mode: Mode) -> R<Tv> {
        let mut text = Vec::new();
        match &arg.kind {
            ExprKind::Format(pieces) => {
                for piece in pieces {
                    match piece {
                        ast::FormatPiece::Text(piece) => text.extend_from_slice(piece.as_bytes()),
                        ast::FormatPiece::Placeholder { expr, options } => {
                            text.extend(self.placeholder_text(expr, options.as_deref().unwrap_or(""), mode)?);
                        }
                    }
                }
            }
            _ => {
                let tv = self.eval(arg, Some(&Ty::Str), mode)?;
                text = self.text_of(&tv.value)?;
            }
        }
        if text.len() as u64 > capacity {
            let message = format!("the text takes {} bytes, and string({capacity}) holds {capacity}", text.len());
            return Err(self.fail_error(message, span));
        }
        Ok(Tv::new(Const::Str(text), Ty::StringN(capacity)))
    }

    /// The text of a placeholder, as the program would write it.
    pub fn placeholder_text(&mut self, e: &Expr, options: &str, mode: Mode) -> R<Vec<u8>> {
        use super::text::{float, integer, padded_number, padded_text, with_zeros};
        let options = super::options::FormatOptions::parse(options).ok_or(Stop::Unknown)?;
        let tv = self.eval(e, None, mode)?;
        let zeros = if options.zeros { options.width as usize } else { 0 };
        let base = options.base.map(|b| if b == 'x' { 16 } else { 2 });
        let number = |text: String| Ok(padded_number(text, options).into_bytes());
        match (&tv.ty, &tv.value) {
            (Ty::Str | Ty::StringN(_) | Ty::Unknown, Const::Str(_)) | (Ty::Str, Const::View(..)) => {
                Ok(padded_text(self.text_of(&tv.value)?, options))
            }
            (_, Const::Bool(b)) => Ok(padded_text(b.to_string().into_bytes(), options)),
            (Ty::Char, Const::Int(c)) => Ok(padded_text(vec![*c as u8], options)),
            (Ty::Bits(_), Const::Int(v)) => match base {
                Some(base) => number(integer(*v, base, zeros)),
                // The width counts the 0x.
                None => number(format!("0x{}", integer(*v, 16, zeros.saturating_sub(2)))),
            },
            (Ty::Int { .. } | Ty::IntLiteral | Ty::Unknown, Const::Int(v)) => {
                number(integer(*v, base.unwrap_or(10), zeros))
            }
            (Ty::Float { .. } | Ty::FloatLiteral, Const::Float(bits)) => {
                let (exponent, mantissa) = match tv.ty {
                    Ty::Float { exponent, mantissa } => (exponent, mantissa),
                    _ => (11, 52),
                };
                let bits = super::ty::format_bits(f64::from_bits(*bits), exponent, mantissa);
                number(with_zeros(float(bits, exponent, mantissa, options.decimals), zeros))
            }
            (_, Const::Member(id, i, None)) if self.types[*id].kind == TypeKind::Enum => {
                let name = self.members(*id)[*i].name.clone().unwrap_or_default();
                Ok(padded_text(name.into_bytes(), options))
            }
            _ => Err(Stop::Unknown),
        }
    }

    /// The arguments of a call, after the receiver in `values`.
    fn eval_arguments(
        &mut self,
        decl: DeclId,
        instance: Option<TypeId>,
        args: &[Expr],
        mode: Mode,
        values: &mut Vec<Tv>,
    ) -> R<()> {
        let mut info = self.signature(decl, instance);
        let mut bound = Vec::new();
        for arg in args {
            let Some(param) = info.params.get(values.len()).cloned() else { break };
            let param_mode = if param.comptime { Mode::Comptime } else { mode };
            let value = self.eval(arg, Some(&param.ty), param_mode)?;
            if param.comptime {
                bound.push((param.name, value.value.clone()));
                info = self.signature_of(decl, instance, &bound);
            }
            values.push(value);
        }
        Ok(())
    }

    /// Calls a function at compile time.
    pub fn call(&mut self, decl: DeclId, instance: Option<TypeId>, args: Vec<Tv>, span: Span, mode: Mode) -> R<Tv> {
        let entry = self.decls[decl].decl.clone();
        let DeclKind::Function { name, params, body, .. } = &entry.kind else { return Err(Stop::Unknown) };
        let fn_name = name.name.clone();
        if entry.qualifiers.external.is_some() {
            return Err(self.runtime(mode, fn_name, "an external function", true));
        }
        if entry.qualifiers.runtime {
            return Err(self.runtime(mode, fn_name, "a runtime function", true));
        }
        let Some(body) = body else { return Err(Stop::Unknown) };
        self.step(span)?;
        if let Some(n) = args.iter().find_map(|a| if let Const::Filled(_, n) = a.value { Some(n) } else { None }) {
            return Err(self.fail_error(too_many(n as i128), span));
        }
        if self.frames.len() > 200 {
            return Err(self.fail_error("the evaluation nests calls too deeply".into(), span));
        }
        // The comptime arguments first: the types of the others use them.
        let mut info = self.signature(decl, instance);
        let mut args = args;
        let mut bound = Vec::new();
        for (i, arg) in args.iter_mut().enumerate() {
            let Some(param) = info.params.get(i).filter(|p| p.comptime).cloned() else { continue };
            if !param.type_param {
                let given = std::mem::replace(arg, Tv::new(Const::Unknown, Ty::Unknown));
                *arg = self.convert_declared(given, &param.ty, span)?;
            } else if !matches!(arg.value, Const::Type(_)) {
                return Err(Stop::Unknown);
            }
            bound.push((param.name, arg.value.clone()));
            info = self.signature_of(decl, instance, &bound);
        }
        let mut ctx = self.function_ctx(decl, instance);
        let mut scope = HashMap::new();
        let mut frame = Frame { scopes: vec![HashMap::new()] };
        for ((param, pinfo), arg) in params.iter().zip(&info.params).zip(args) {
            if pinfo.type_param {
                let Const::Type(t) = arg.value else { return Err(Stop::Unknown) };
                scope.insert(param.name.name.clone(), Binding::TypeParam(t));
                continue;
            }
            let ty = pinfo.ty.clone();
            let arg = self.convert_declared(arg, &ty, span)?;
            frame.scopes[0].insert(param.name.name.clone(), Slot { ty, value: arg.value, mutable: false });
        }
        let returns = info.returns;
        ctx.scopes.push(scope);
        ctx.returns = Some(returns.clone());
        self.frames.push(frame);
        let result = self.in_ctx(ctx, |c| c.exec_block(body, Mode::Comptime));
        self.frames.pop();
        let with_chain = |mut chain: Vec<String>| {
            chain.insert(0, fn_name.clone());
            chain
        };
        match result {
            Ok(()) => Ok(Tv::new(Const::Void, Ty::Void)),
            Err(Stop::Return(tv)) => self.convert_declared(tv, &returns, span),
            Err(Stop::Runtime { subject, is, function, chain }) => {
                Err(Stop::Runtime { subject, is, function, chain: with_chain(chain) })
            }
            Err(Stop::Error { message, span, chain }) => Err(Stop::Error { message, span, chain: with_chain(chain) }),
            Err(Stop::Break(_) | Stop::Continue(_)) => Err(Stop::Unknown),
            Err(other) => Err(other),
        }
    }

    // ---------------------------------------------------------- conversions

    /// `T.from(x)` at compile time: it keeps the value between numbers, the
    /// bits between bits and other types, and fails as at runtime.
    pub fn convert(&mut self, to: &Ty, arg: Tv, span: Span, mode: Mode) -> R<Tv> {
        let result = |v: Const| Ok(Tv::new(v, to.clone()));
        match (to, &arg.ty, &arg.value) {
            (_, _, Const::Unknown | Const::Undefined) => Err(Stop::Unknown),
            (Ty::Slice(_) | Ty::Str, _, _) => self.view_as(to, arg, span),
            (Ty::Bits(_) | Ty::Bool | Ty::StringN(_), from, _) if from == to => Ok(arg),
            (Ty::Bool, Ty::Bits(1), Const::Int(v)) => result(Const::Bool(*v != 0)),
            (Ty::Bits(1), Ty::Bool, Const::Bool(v)) => result(Const::Int(*v as i128)),
            (Ty::Int { .. } | Ty::Bits(_) | Ty::Char, Ty::Pointer(_), Const::Pointer(address)) => {
                result(Const::Int(*address as i128))
            }
            // Runtime code converts it like any pointer.
            (Ty::Int { .. }, _, Const::Address(..)) if mode == Mode::Fold => Err(Stop::Unknown),
            (Ty::Int { .. }, _, Const::Address(..)) => {
                Err(self.fail_error("an address is not known at compile time: the linker fixes it".into(), span))
            }
            (Ty::Pointer(_), _, Const::Int(address)) => result(Const::Pointer(*address as u64)),
            (Ty::Named(id), _, Const::Int(address)) if self.optional_pointer(*id) => {
                let id = *id;
                let members = self.members(id);
                let none = members.iter().position(|m| m.name.as_deref() == Some("none")).unwrap_or(0);
                let some = members.iter().position(|m| m.name.as_deref() == Some("some")).unwrap_or(1);
                if let Ty::Pointer(p) = &members[some].ty {
                    let (align, shown) = (self.align_of(&p.to), self.show(&p.to));
                    if address % align as i128 != 0 {
                        let message = format!("{address:#x} is not a multiple of {align}, the alignment of {shown}");
                        return Err(self.fail_error(message, span));
                    }
                }
                result(if *address == 0 {
                    Const::Member(id, none, None)
                } else {
                    Const::Member(id, some, Some(Rc::new(Const::Pointer(*address as u64))))
                })
            }
            (Ty::Named(id), _, Const::Int(v)) if self.types[*id].kind == TypeKind::Enum => {
                let id = *id;
                let values = self.enum_values(id);
                match values.iter().position(|w| *w == Some(*v)) {
                    Some(i) => result(Const::Member(id, i, None)),
                    None => Err(self.prelude_error("EnumError", "no_member")),
                }
            }
            (Ty::Int { .. } | Ty::Bits(_), Ty::Named(id), Const::Member(_, i, None))
                if self.types[*id].kind == TypeKind::Enum =>
            {
                let values = self.enum_values(*id);
                values.get(*i).copied().flatten().map_or(Err(Stop::Unknown), |v| result(Const::Int(v)))
            }
            (Ty::Int { signed, bits }, Ty::Bits(_), Const::Int(v)) => {
                // Reinterprets the same bits.
                let v = if *signed && *v >= 1i128 << (bits - 1) { v - (1i128 << bits) } else { *v };
                result(Const::Int(v))
            }
            (Ty::Bits(bits), Ty::Int { .. } | Ty::IntLiteral | Ty::Char, Const::Int(v)) => {
                result(Const::Int(v.rem_euclid(1i128 << bits)))
            }
            (Ty::Int { .. } | Ty::Char, _, Const::Int(v)) => {
                if fits(*v, to) {
                    result(Const::Int(*v))
                } else {
                    Err(self.prelude_error("ConversionError", "out_of_range"))
                }
            }
            // Between bits and a float, `from` keeps the bits.
            (Ty::Float { exponent, mantissa }, Ty::Bits(_), Const::Int(v)) => {
                result(Const::Float(super::ty::value_of_bits(*v as u64, *exponent, *mantissa).to_bits()))
            }
            (Ty::Bits(n), Ty::Float { .. } | Ty::FloatLiteral, value) => {
                let format = match arg.ty {
                    Ty::FloatLiteral => super::ty::float_of_width(*n).ok_or(Stop::Unknown)?,
                    _ => arg.ty.clone(),
                };
                let (Some(x), Ty::Float { exponent, mantissa }) = (float(value), format) else {
                    return Err(Stop::Unknown);
                };
                result(Const::Int(super::ty::format_bits(x, exponent, mantissa) as i128))
            }
            (Ty::Float { .. }, _, Const::Int(v)) => Ok(in_format(Tv::new(Const::Int(*v), to.clone()))),
            (Ty::Float { .. }, _, Const::Float(bits)) => result(Const::Float(*bits)),
            (Ty::Int { .. }, _, Const::Float(bits)) => {
                let x = f64::from_bits(*bits).trunc();
                if x.is_nan() || !fits(x as i128, to) {
                    Err(self.prelude_error("ConversionError", "out_of_range"))
                } else {
                    result(Const::Int(x as i128))
                }
            }
            _ if self.copies_bytes(to, &arg.ty) => self.copy_bytes(to, &arg, span),
            _ => Err(Stop::Unknown),
        }
    }

    fn truncate(&mut self, to: &Ty, arg: Tv) -> R<Tv> {
        match arg.value {
            Const::Int(v) => Ok(Tv::new(Const::Int(wrap(v, to).ok_or(Stop::Unknown)?), to.clone())),
            _ => Err(Stop::Unknown),
        }
    }

    /// An error of the prelude, such as `EnumError.no_member`, as a failure.
    fn prelude_error(&mut self, set: &str, member: &str) -> Stop {
        self.std_failure("std.prelude", set, member)
    }

    fn std_failure(&mut self, module: &str, set: &str, member: &str) -> Stop {
        match self.std_error(module, set, member) {
            Some((id, i)) => Stop::Fail(Tv::new(Const::Member(id, i, None), Ty::Named(id))),
            None => Stop::Unknown,
        }
    }

    // ------------------------------------------------------------ std.math

    fn eval_math(&mut self, f: &str, args: &[Expr], expected: Option<&Ty>, mode: Mode) -> R<Tv> {
        if let [arg] = args {
            let x = self.eval(arg, expected.filter(|t| t.is_float()), mode)?;
            let value = float(&x.value).ok_or(Stop::Unknown)?;
            let value = match f {
                "round" => value.round(),
                "floor" => value.floor(),
                "ceil" => value.ceil(),
                "trunc" => value.trunc(),
                _ => return Err(Stop::Unknown),
            };
            let ty = if matches!(x.ty, Ty::IntLiteral) { Ty::FloatLiteral } else { x.ty };
            return Ok(Tv::new(Const::Float(value.to_bits()), ty));
        }
        let [l, r] = args else { return Err(Stop::Unknown) };
        let (a, b) = self.eval_operands(l, r, expected.filter(|t| t.is_integer()), mode);
        let (a, b) = (a?, b?);
        let ty = if matches!(a.ty, Ty::IntLiteral) { b.ty.clone() } else { a.ty.clone() };
        let Some((low, high)) = range(&ty) else { return Err(Stop::Unknown) };
        let (a, b) = (self.convert_declared(a, &ty, l.span)?, self.convert_declared(b, &ty, r.span)?);
        let (Const::Int(a), Const::Int(b)) = (a.value, b.value) else { return Err(Stop::Unknown) };
        let exact = match &f[..3] {
            "add" => a + b,
            "sub" => a - b,
            // Two 64-bit unsigned values can exceed an i128.
            _ => a.saturating_mul(b),
        };
        if exact != exact.clamp(low, high) && f.ends_with("_checked") {
            return Err(self.std_failure("std.math", "ArithmeticError", "overflow"));
        }
        Ok(Tv::new(Const::Int(exact.clamp(low, high)), ty))
    }

    // ----------------------------------------------------------- statements

    pub fn exec_block(&mut self, block: &Block, mode: Mode) -> R<()> {
        self.push_scope();
        let mut deferred: Vec<(&Stmt, bool)> = Vec::new();
        let mut result = Ok(());
        for stmt in &block.items {
            if let StmtKind::Defer { on_error, body } = &stmt.kind {
                deferred.push((body, *on_error));
                continue;
            }
            result = self.exec_stmt(stmt, mode);
            if result.is_err() {
                break;
            }
        }
        let failing = matches!(result, Err(Stop::Fail(_)));
        for (body, on_error) in deferred.into_iter().rev() {
            if on_error && !failing {
                continue;
            }
            if let Err(stop) = self.exec_stmt(body, mode) {
                result = Err(stop);
            }
        }
        self.pop_frame_scope();
        result
    }

    /// Runs a statement of a body being checked or generated on one of its
    /// comptime variables; returns its new value, Unknown after an error.
    pub fn run_on_local(&mut self, stmt: &Stmt, name: &str, ty: Ty, value: Const, mode: Mode) -> Const {
        let slot = Slot { ty, value, mutable: true };
        let outer = std::mem::replace(
            &mut self.frames,
            vec![Frame { scopes: vec![HashMap::from([(name.to_string(), slot)])] }],
        );
        self.steps = 0;
        let result = self.exec_stmt(stmt, mode);
        let frames = std::mem::replace(&mut self.frames, outer);
        match result {
            Ok(()) => frames[0].scopes[0][name].value.clone(),
            Err(stop) => {
                self.report_stop(stop, stmt.span, "");
                Const::Unknown
            }
        }
    }

    /// The value a comptime variable starts with.
    pub fn comptime_init(&mut self, init: Option<&Expr>, ty: &Ty) -> Const {
        match init {
            Some(Expr { kind: ExprKind::Undefined, .. }) => self.undefined_value(ty),
            Some(init) => self.comptime_eval(init, Some(ty), ""),
            None => Const::Unknown,
        }
    }

    fn exec_stmt(&mut self, stmt: &Stmt, mode: Mode) -> R<()> {
        match &stmt.kind {
            StmtKind::Decl(decl) => {
                if let DeclKind::Var { ty, name, init } = &decl.kind {
                    let declared = self.resolve_type(ty);
                    let value = match init {
                        Some(Expr { kind: ExprKind::Undefined, .. }) | None => self.undefined_value(&declared),
                        Some(init) => {
                            let tv = self.eval(init, Some(&declared), mode)?;
                            self.convert_declared(tv, &declared, init.span)?.value
                        }
                    };
                    self.bind(&name.name, Tv::new(value, declared));
                    if let Some(slot) = self.frames.last_mut().and_then(|f| f.scopes.last_mut()?.get_mut(&name.name)) {
                        slot.mutable = decl.qualifiers.mutable;
                    }
                }
                Ok(())
            }
            StmtKind::Expr(e) | StmtKind::Discard(e) => self.eval(e, None, mode).map(|_| ()),
            StmtKind::Assign { target, op, value } => {
                // The place comes first, and once.
                let target = &*self.with_calls_done(target, mode)?;
                let (frame, name, path, ty) = self.place(target, mode)?;
                let new = match op {
                    // The memory is left as it is.
                    ast::AssignOp::Assign if is_undefined(value) => return Ok(()),
                    ast::AssignOp::Assign => {
                        let tv = self.eval(value, Some(&ty), mode)?;
                        self.convert_declared(tv, &ty, value.span)?
                    }
                    other => {
                        let binary = compound(*other);
                        let e = Expr {
                            kind: ExprKind::Binary(binary, Box::new(target.clone()), Box::new(value.clone())),
                            span: stmt.span,
                        };
                        self.eval(&e, Some(&ty), mode)?
                    }
                };
                self.store(frame, &name, &path, new.value)
            }
            StmtKind::If { condition, then, otherwise } | StmtKind::ComptimeIf { condition, then, otherwise } => {
                match self.eval(condition, Some(&Ty::Bool), mode)?.value {
                    Const::Bool(true) => self.exec_block(then, mode),
                    Const::Bool(false) => match otherwise {
                        Some(otherwise) => self.exec_stmt(otherwise, mode),
                        None => Ok(()),
                    },
                    _ => Err(Stop::Unknown),
                }
            }
            StmtKind::While { label, condition, body } => loop {
                self.step(stmt.span)?;
                match self.eval(condition, Some(&Ty::Bool), mode)?.value {
                    Const::Bool(true) => {}
                    Const::Bool(false) => return Ok(()),
                    _ => return Err(Stop::Unknown),
                }
                if self.loop_body(body, label, mode)? {
                    return Ok(());
                }
            },
            StmtKind::Loop { label, body } => loop {
                self.step(stmt.span)?;
                if self.loop_body(body, label, mode)? {
                    return Ok(());
                }
            },
            StmtKind::For(f) => self.exec_for(f, stmt.span, mode),
            StmtKind::Match(m) => {
                let scrutinee = self.eval(&m.scrutinee, None, mode)?;
                self.eval_match(m, scrutinee, None, mode).map(|_| ())
            }
            StmtKind::Block(block) | StmtKind::Critical(block) => self.exec_block(block, mode),
            StmtKind::Return(value) => {
                let returns = self.ctx.returns.clone();
                let tv = match value {
                    Some(v) => self.eval(v, returns.as_ref(), mode)?,
                    None => Tv::new(Const::Void, Ty::Void),
                };
                Err(Stop::Return(tv))
            }
            StmtKind::Fail(e) => {
                let error = self.eval(e, None, mode)?;
                Err(Stop::Fail(error))
            }
            StmtKind::Break(label) => Err(Stop::Break(label.as_ref().map(|l| l.name.clone()))),
            StmtKind::Continue(label) => Err(Stop::Continue(label.as_ref().map(|l| l.name.clone()))),
            StmtKind::Defer { .. } => Ok(()),
            StmtKind::Elided => Err(Stop::Unknown),
        }
    }

    /// An `undefined` value with its shape, so that its elements and fields
    /// can be assigned one by one.
    fn undefined_value(&mut self, ty: &Ty) -> Const {
        match ty {
            Ty::Array(of, n) if *n as i128 <= MOST_ELEMENTS => {
                let element = self.undefined_value(of);
                Const::List(Rc::new(vec![element; *n as usize]))
            }
            Ty::Named(id) if self.types[*id].kind == TypeKind::Struct && !self.types[*id].elided => {
                let members = self.members(*id);
                let fields = members
                    .iter()
                    .map(|m| if m.name.is_some() { self.undefined_value(&m.ty) } else { Const::Int(0) })
                    .collect();
                Const::Struct(*id, Rc::new(fields))
            }
            _ => Const::Undefined,
        }
    }

    /// Runs a loop's body once; true when the loop ends.
    fn loop_body(&mut self, body: &Block, label: &Option<ast::Ident>, mode: Mode) -> R<bool> {
        let ours = |l: &Option<String>| l.is_none() || l.as_deref() == label.as_ref().map(|l| l.name.as_str());
        match self.exec_block(body, mode) {
            Ok(()) => Ok(false),
            Err(Stop::Break(l)) if ours(&l) => Ok(true),
            Err(Stop::Continue(l)) if ours(&l) => Ok(false),
            Err(stop) => Err(stop),
        }
    }

    fn exec_for(&mut self, f: &ast::For, span: Span, mode: Mode) -> R<()> {
        let declared = self.resolve_type(&f.element.0);
        let elements: Vec<Tv> = match &f.range_end {
            Some(end) => {
                let (Const::Int(low), Const::Int(high)) =
                    (self.eval(&f.source, Some(&declared), mode)?.value, self.eval(end, Some(&declared), mode)?.value)
                else {
                    return Err(Stop::Unknown);
                };
                if high - low > build().comptime_limit as i128 {
                    return Err(self.fail_error("the evaluation passes @build.comptime_limit".into(), span));
                }
                (low..high).map(|i| Tv::new(Const::Int(i), declared.clone())).collect()
            }
            None => {
                let view = Ty::slice(Ty::Unknown, super::ty::Access::ReadWrite);
                let source = self.eval(&f.source, Some(&view), mode)?;
                let element = match &source.ty {
                    Ty::Array(of, _) => (**of).clone(),
                    Ty::Str => Ty::Char,
                    _ => declared.clone(),
                };
                match source.value {
                    Const::List(items) => items.iter().map(|v| Tv::new(v.clone(), element.clone())).collect(),
                    Const::Str(s) => s.iter().map(|b| Tv::new(Const::Int(*b as i128), Ty::Char)).collect(),
                    // Each element is read, or pointed to, at its turn: the
                    // loop can change the array.
                    Const::View(frame, name, path, start, length) => {
                        let of = match &source.ty {
                            Ty::Slice(p) => p.to.clone(),
                            _ => Ty::Unknown,
                        };
                        let by_pointer = matches!(&declared, Ty::Pointer(q) if super::resolve::same(&of, &q.to));
                        for i in 0..length {
                            let path = Self::view_path(&path, start, i);
                            let element = if by_pointer {
                                Const::Ref(frame, name.clone(), Rc::new(path))
                            } else {
                                self.read(frame, &name, &path)?
                            };
                            if self.run_iteration(f, i, Tv::new(element, declared.clone()), span, mode)? {
                                break;
                            }
                        }
                        return Ok(());
                    }
                    _ => return Err(Stop::Unknown),
                }
            }
        };
        for (i, element) in elements.into_iter().enumerate() {
            if self.run_iteration(f, i, element, span, mode)? {
                break;
            }
        }
        Ok(())
    }

    /// Runs the body of a `for` with an element; true when the loop ends.
    fn run_iteration(&mut self, f: &ast::For, i: usize, element: Tv, span: Span, mode: Mode) -> R<bool> {
        self.step(span)?;
        self.push_scope();
        if let Some((ty, name)) = &f.index {
            let ty = self.resolve_type(ty);
            self.bind(&name.name, Tv::new(Const::Int(i as i128), ty));
        }
        // A type is found where those of comptime parameters are.
        let mut types = HashMap::new();
        match element.value {
            Const::Type(t) => {
                types.insert(f.element.1.name.clone(), Binding::TypeParam(t));
            }
            _ => self.bind(&f.element.1.name, element),
        }
        self.ctx.scopes.push(types);
        let done = self.loop_body(&f.body, &f.label, mode);
        self.ctx.scopes.pop();
        self.pop_frame_scope();
        done
    }

    /// Evaluates a `match`: the first arm whose pattern matches.
    fn eval_match(&mut self, m: &Match, scrutinee: Tv, expected: Option<&Ty>, mode: Mode) -> R<Tv> {
        for arm in &m.arms {
            let mut bound = None;
            let mut matched = arm.patterns.is_empty();
            for pattern in &arm.patterns {
                if let Some(binding) = self.pattern_matches(pattern, &scrutinee, mode)? {
                    matched = true;
                    bound = binding;
                    break;
                }
            }
            if !matched {
                continue;
            }
            self.push_scope();
            if let Some((name, tv)) = bound {
                self.bind(&name, tv);
            }
            let result = match &arm.body {
                ArmBody::Expr(e) => self.eval(e, expected, mode),
                ArmBody::Block(block) => self.exec_block(block, mode).map(|_| Tv::new(Const::Void, Ty::Void)),
                ArmBody::Fail(e) => {
                    let error = self.eval(e, None, mode)?;
                    Err(Stop::Fail(error))
                }
                ArmBody::Return(value) => {
                    let returns = self.ctx.returns.clone();
                    let tv = match value {
                        Some(v) => self.eval(v, returns.as_ref(), mode)?,
                        None => Tv::new(Const::Void, Ty::Void),
                    };
                    Err(Stop::Return(tv))
                }
                ArmBody::Break(label) => Err(Stop::Break(label.as_ref().map(|l| l.name.clone()))),
                ArmBody::Continue(label) => Err(Stop::Continue(label.as_ref().map(|l| l.name.clone()))),
            };
            self.pop_frame_scope();
            return result;
        }
        Err(Stop::Unknown)
    }

    /// Whether a pattern matches a value: None when it does not, and the
    /// binding it makes when it does.
    #[allow(clippy::type_complexity)]
    pub fn pattern_matches(
        &mut self,
        pattern: &Pattern,
        scrutinee: &Tv,
        mode: Mode,
    ) -> R<Option<Option<(String, Tv)>>> {
        match pattern {
            Pattern::Value(e) => {
                let value = self.eval(e, Some(&scrutinee.ty), mode)?;
                let equal = match (&value.value, &scrutinee.value) {
                    // A union member without its payload matches the tag.
                    (Const::Member(t, i, None), Const::Member(u, j, _)) => t == u && i == j,
                    _ => self.equal(&value.value, &scrutinee.value, e.span, mode)?,
                };
                Ok(equal.then_some(None))
            }
            Pattern::Range { low, high, inclusive } => {
                let Const::Int(v) = scrutinee.value else { return Err(Stop::Unknown) };
                let above = match low {
                    Some(low) => {
                        let Const::Int(l) = self.eval(low, Some(&scrutinee.ty), mode)?.value else {
                            return Err(Stop::Unknown);
                        };
                        v >= l
                    }
                    None => true,
                };
                let below = match high {
                    Some(high) => {
                        let Const::Int(h) = self.eval(high, Some(&scrutinee.ty), mode)?.value else {
                            return Err(Stop::Unknown);
                        };
                        if *inclusive { v <= h } else { v < h }
                    }
                    None => true,
                };
                Ok((above && below).then_some(None))
            }
            Pattern::Binding { member, ty, name } => {
                let Const::Member(t, i, None) = self.eval(member, Some(&scrutinee.ty), mode)?.value else {
                    return Err(Stop::Unknown);
                };
                let Const::Member(u, j, Some(payload)) = &scrutinee.value else { return Ok(None) };
                if t != *u || i != *j {
                    return Ok(None);
                }
                let declared = self.resolve_type(ty);
                if matches!(declared, Ty::Pointer(_)) {
                    return Err(Stop::Unknown);
                }
                Ok(Some(Some((name.name.clone(), Tv::new((**payload).clone(), declared)))))
            }
        }
    }
}

impl Checker<'_> {
    /// The arm a `comptime match` takes, when its value is known.
    pub fn comptime_arm(&mut self, m: &Match) -> Option<usize> {
        if self.frames.is_empty() {
            self.steps = 0;
        }
        let scrutinee = match self.eval(&m.scrutinee, None, Mode::Comptime) {
            Ok(tv) => tv,
            Err(stop) => {
                self.report_stop(stop, m.scrutinee.span, "");
                return None;
            }
        };
        for (index, arm) in m.arms.iter().enumerate() {
            if arm.patterns.is_empty() {
                return Some(index);
            }
            for pattern in &arm.patterns {
                match self.pattern_matches(pattern, &scrutinee, Mode::Comptime) {
                    Ok(Some(_)) => return Some(index),
                    Ok(None) => {}
                    Err(_) => return None,
                }
            }
        }
        None
    }
}

pub fn compound(op: ast::AssignOp) -> BinaryOp {
    use ast::AssignOp as A;
    match op {
        A::Add => BinaryOp::Add,
        A::Sub => BinaryOp::Sub,
        A::Mul => BinaryOp::Mul,
        A::Div => BinaryOp::Div,
        A::Rem => BinaryOp::Rem,
        A::AddWrap => BinaryOp::AddWrap,
        A::SubWrap => BinaryOp::SubWrap,
        A::MulWrap => BinaryOp::MulWrap,
        A::BitAnd => BinaryOp::BitAnd,
        A::BitOr => BinaryOp::BitOr,
        A::BitXor => BinaryOp::BitXor,
        A::Shl => BinaryOp::Shl,
        A::Shr => BinaryOp::Shr,
        A::Assign => BinaryOp::Eq,
    }
}
