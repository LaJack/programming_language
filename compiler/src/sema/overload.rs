//! Functions that share a name (see "Overloading"): which one a call uses,
//! and that no call could use two of them.
//!
//! `Val::Overloaded` is a name before its arguments. `callee` chooses among
//! them, and is what every part of the compiler asks for what a call calls.

use std::rc::Rc;

use super::expr::{Builtin, Val, Value};
use super::resolve::{FnInfo, ParamInfo, same};
use super::ty::{Const, Ty, TypeId};
use super::{Checker, DeclId, Item, Layer, TypeKind, decl_name};
use crate::ast::{DeclKind, Expr, ExprKind, UnaryOp};
use crate::source::Span;

/// What an argument can be, before a parameter gives it a type.
enum Shape {
    /// `undefined`.
    Anything,
    /// Not known: an error, or generic code.
    Unknown,
    Type,
    /// An integer literal; bits take those in binary or hexadecimal only.
    Int {
        bits: bool,
    },
    Float,
    List(Vec<Shape>),
    /// `[x; n]`
    Repeat(Box<Shape>, Option<u64>),
    /// The branches of an `if`: each fits.
    Both(Vec<Shape>),
    /// The name of several functions: their types.
    Functions(Vec<Ty>),
    Value(Value),
}

impl Shape {
    fn is_unknown(&self) -> bool {
        match self {
            Shape::Unknown => true,
            Shape::List(items) | Shape::Both(items) => items.iter().any(Shape::is_unknown),
            Shape::Repeat(item, _) => item.is_unknown(),
            _ => false,
        }
    }
}

/// Whether an argument can fit two parameters.
enum Meet {
    No,
    Same,
    /// An argument of this type fits both.
    With(Ty),
}

/// The last name of a callee: `add` in `std.math.add`.
fn last_name(callee: &Expr) -> Option<&str> {
    match &callee.kind {
        ExprKind::Name(name) => Some(name),
        ExprKind::Member(_, member) => Some(&member.name),
        ExprKind::Paren(inner) => last_name(inner),
        _ => None,
    }
}

fn list_of(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [a, b, c, _, rest @ ..] if !rest.is_empty() => format!("{a}, {b}, {c} and {} others", rest.len() + 1),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

impl Checker<'_> {
    // -------------------------------------------------------------- lookup

    /// A function, or all those that share its name.
    pub fn function_val(&self, set: Vec<DeclId>, instance: Option<TypeId>, receiver: bool) -> Val {
        match set[..] {
            [decl] => Val::Func { decl, instance, receiver },
            _ => Val::Overloaded { set: set.into(), instance, receiver },
        }
    }

    /// The functions of a module with this one's name; from another module,
    /// the public ones, if there are.
    pub fn functions_named(&self, first: DeclId) -> Vec<DeclId> {
        let set = self.overloads.get(&first).cloned().unwrap_or_else(|| vec![first]);
        if self.decls[first].module == self.ctx.module {
            return set;
        }
        let public: Vec<DeclId> = set.into_iter().filter(|id| self.decls[*id].decl.qualifiers.public).collect();
        if public.is_empty() { vec![first] } else { public }
    }

    /// Whether a function of a type's body exists in a specialization: a
    /// `comptime if` around it may leave it out. None when its condition is
    /// not known.
    pub fn is_declared(&mut self, id: DeclId, instance: Option<TypeId>) -> Option<bool> {
        let layers = self.decls[id].layers.clone();
        if self.decls[id].owner.is_none() || layers.iter().all(|l| matches!(l, Layer::For { .. })) {
            return Some(true);
        }
        let ctx = self.function_ctx(id, instance);
        let mut declared = Some(true);
        for layer in layers.iter() {
            let holds = self.quietly(|c| {
                c.in_ctx(ctx.clone(), |c| match layer {
                    Layer::For { .. } => Some(true),
                    Layer::If { condition, taken } => match c.comptime_eval(condition, Some(&Ty::Bool), "") {
                        Const::Bool(value) => Some(value == *taken),
                        _ => None,
                    },
                    Layer::Arm { of, at } => c.comptime_arm(of).map(|index| index == *at),
                })
            });
            match holds {
                Some(false) => return Some(false),
                None => declared = None,
                Some(true) => {}
            }
        }
        declared
    }

    /// The declarations of a type's body with this name.
    pub fn namespace_entries(&mut self, id: TypeId, name: &str) -> Vec<DeclId> {
        let Some(set) = self.types[id].decl.and_then(|d| self.namespaces.get(&d)?.get(name)).cloned() else {
            return Vec::new();
        };
        set.into_iter().filter(|f| self.is_declared(*f, Some(id)) != Some(false)).collect()
    }

    /// Those of them that the current module can use; when there are only
    /// private ones, why it cannot.
    pub fn usable(&mut self, set: Vec<DeclId>) -> Result<Vec<DeclId>, String> {
        let private = |c: &Self, id: DeclId| c.decls[id].module != c.ctx.module && !c.decls[id].decl.qualifiers.public;
        let usable: Vec<DeclId> = set.iter().copied().filter(|id| !private(self, *id)).collect();
        match set.first() {
            Some(first) if usable.is_empty() => {
                let name = decl_name(&self.decls[*first].decl).map(|n| n.name.clone()).unwrap_or_default();
                Err(format!("{name} is private to {}", self.module_name(self.decls[*first].module)))
            }
            _ => Ok(usable),
        }
    }

    /// The type that a function of a type's body is named on, when it is
    /// another one: `i32` for `i32.from(Q16 x)`.
    pub fn other_type_of(&mut self, id: DeclId, instance: Option<TypeId>) -> Option<Ty> {
        let DeclKind::Function { on: Some(on), .. } = &self.decls[id].decl.kind else { return None };
        let on = on.clone();
        let ctx = self.function_ctx(id, instance);
        Some(self.in_ctx(ctx, |c| c.resolve_type(&on)))
    }

    /// Runs `f` without a trace: what it checks is checked again.
    pub fn aside<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let (saved, failures, flow) = (self.diags.len(), self.failures.len(), self.flow.clone());
        let (receiver, calling) = (self.receiver.take(), std::mem::take(&mut self.calling));
        self.quiet += 1;
        let result = f(self);
        self.quiet -= 1;
        self.diags.truncate(saved);
        self.failures.truncate(failures);
        self.flow = flow;
        (self.receiver, self.calling) = (receiver, calling);
        result
    }

    /// Whether several functions have the name of a callee.
    pub fn is_shared(&self, callee: &Expr) -> bool {
        last_name(callee).is_some_and(|n| self.shared_names.contains(n))
    }

    /// The function that `calls(name)` gives: one, or a comptime value.
    pub fn called_back(&mut self, module: usize, name: &crate::ast::Ident) -> Result<DeclId, String> {
        let Some(Item::Decl(id)) = self.lookup_item(module, &name.name) else {
            return Err(format!("{} is not a function", name.name));
        };
        match &self.decls[id].decl.kind {
            DeclKind::Function { .. } if self.overloads.contains_key(&id) => Err(several(&name.name)),
            DeclKind::Function { .. } => Ok(id),
            DeclKind::Var { .. } if self.decls[id].decl.qualifiers.comptime => match self.global_value(id) {
                Some(Const::Function(f, None)) => Ok(f),
                _ => Err(format!("{} is not a function", name.name)),
            },
            _ => Err(format!("{} is not a function", name.name)),
        }
    }

    // -------------------------------------------------------------- a call

    /// What a call calls: its callee, chosen by the arguments when several
    /// functions share its name.
    pub fn callee(&mut self, callee: &Expr, args: &[Expr], span: Span) -> Val {
        if !self.is_shared(callee) {
            return self.callee_named(callee);
        }
        // An argument that is such a call too is checked to choose, then
        // again as the argument of the function chosen.
        let key = (callee.span, args.len());
        let known = self.choices.get(&key).filter(|v| self.quiet > 0 || !matches!(v, Val::Unknown)).cloned();
        if let Some(known) = known {
            let foreign = |d: DeclId| matches!(&self.decls[d].decl.kind, DeclKind::Function { on: Some(_), .. });
            if !matches!(known, Val::Func { decl, .. } if foreign(decl)) {
                self.callee_named(callee);
            }
            return known;
        }
        self.choosing += 1;
        let val = self.choose_callee(callee, args, span);
        self.choosing -= 1;
        if self.choosing > 0 {
            self.choices.insert(key, val.clone());
        }
        val
    }

    fn callee_named(&mut self, callee: &Expr) -> Val {
        self.calling = matches!(callee.kind, ExprKind::Member(..));
        let val = self.check_expr(callee, None);
        self.calling = false;
        val
    }

    /// Runs `f`, the check of an expression: until it ends, what the calls in
    /// it call is chosen once, and the types of its parts are found once.
    pub fn choosing_once<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        self.choosing += 1;
        let result = f(self);
        self.choosing -= 1;
        if self.choosing == 0 {
            self.choices.clear();
            self.own_types.clear();
        }
        result
    }

    /// Runs `f`, where the same calls can be of other types.
    pub fn choosing_anew<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let (choices, own_types) = (std::mem::take(&mut self.choices), std::mem::take(&mut self.own_types));
        let (choosing, quiet) = (std::mem::take(&mut self.choosing), std::mem::take(&mut self.quiet));
        let result = f(self);
        (self.choices, self.own_types) = (choices, own_types);
        (self.choosing, self.quiet) = (choosing, quiet);
        result
    }

    fn choose_callee(&mut self, callee: &Expr, args: &[Expr], span: Span) -> Val {
        if let ExprKind::Member(base, member) = &callee.kind
            && self.foreign.contains_key(&member.name)
            && let Val::Type(on) = self.aside(|c| c.check_expr(base, None))
            && let Some(found) = self.foreign_function(&on, &member.name, args, member.span)
        {
            return found;
        }
        match self.callee_named(callee) {
            Val::Overloaded { set, instance, receiver } => self.choose(&set, instance, receiver, args, span),
            Val::Builtin(Builtin::From(Ty::Named(id))) => self.declared_from(id, args, span),
            // The literal has the type itself, as where it initializes one.
            Val::Builtin(Builtin::From(to))
                if matches!(to, Ty::Int { .. } | Ty::Float { .. }) && matches!(args, [arg] if self.is_literal(arg)) =>
            {
                Val::Builtin(Builtin::Literal(to))
            }
            val => val,
        }
    }

    /// The same without reporting, for a call that is checked already. What
    /// the compiler provides is a `Builtin`, with its arguments but the type.
    pub fn callee_of<'a>(&mut self, callee: &Expr, args: &'a [Expr]) -> (Val, &'a [Expr]) {
        let flow = std::mem::take(&mut self.flow);
        let val = self.choosing_once(|c| c.aside(|c| c.callee(callee, args, callee.span)));
        self.flow = flow;
        match val {
            Val::Func { decl, .. } if let Some((builtin, typed)) = self.provided(decl) => {
                (Val::Builtin(builtin), &args[(typed as usize).min(args.len())..])
            }
            val => (val, args),
        }
    }

    /// What the compiler provides under a callee's name, whatever the
    /// arguments are.
    pub fn provided_name(&mut self, callee: &Expr) -> Option<Builtin> {
        if !self.is_shared(callee) {
            return None;
        }
        let flow = std::mem::take(&mut self.flow);
        let val = self.aside(|c| c.check_expr(callee, None));
        self.flow = flow;
        match val {
            Val::Overloaded { set, .. } => Some(self.provided(set[0])?.0),
            Val::Func { decl, .. } => Some(self.provided(decl)?.0),
            _ => None,
        }
    }

    /// The compiler's own code for a `builtin` function, and whether its
    /// first argument is a type.
    pub fn provided(&self, decl: DeclId) -> Option<(Builtin, bool)> {
        let entry = &self.decls[decl];
        if !entry.decl.qualifiers.builtin {
            return None;
        }
        let DeclKind::Function { name, params, .. } = &entry.decl.kind else { return None };
        let find = |names: &[&'static str]| names.iter().copied().find(|f| *f == name.name);
        let builtin = match &*self.modules[entry.module].name {
            "std.atomic" => Builtin::Atomic(find(super::expr::ATOMICS)?),
            "std.math" => Builtin::Math(find(super::expr::MATH)?),
            _ => return None,
        };
        Some((builtin, params.first().is_some_and(super::is_type_param)))
    }

    fn choose(
        &mut self,
        set: &Rc<[DeclId]>,
        instance: Option<TypeId>,
        receiver: bool,
        args: &[Expr],
        span: Span,
    ) -> Val {
        let shapes: Vec<Shape> = args.iter().map(|a| self.shape(a)).collect();
        let skip = receiver as usize;
        let counted: Vec<DeclId> = set
            .iter()
            .copied()
            .filter(|id| super::decl_fn_params(&self.decls[*id].decl).len() == args.len() + skip)
            .collect();
        let fitting: Vec<DeclId> =
            counted.iter().copied().filter(|id| self.all_fit(*id, instance, skip, args, &shapes)).collect();
        match (&fitting[..], &counted[..]) {
            ([decl], _) => Val::Func { decl: *decl, instance, receiver },
            _ if fitting.len() != 1 && self.explain_provided(set[0], args, &shapes, span) => Val::Unknown,
            // The only one with as many parameters says what is wrong.
            ([], [decl]) => Val::Func { decl: *decl, instance, receiver },
            ([], _) => {
                self.none_fits(set, instance, skip, &shapes, span);
                Val::Unknown
            }
            (several, _) => {
                let clash = several.iter().any(|id| self.clashing.contains(id));
                if !clash && !shapes.iter().any(Shape::is_unknown) {
                    let titles: Vec<String> = several.iter().map(|id| self.title(*id, instance, skip)).collect();
                    self.both_fit(&titles, span);
                }
                Val::Unknown
            }
        }
    }

    /// Says what is wrong in a call of the functions the compiler provides,
    /// which have one version for each type.
    fn explain_provided(&mut self, first: DeclId, args: &[Expr], shapes: &[Shape], span: Span) -> bool {
        let Some((builtin, _)) = self.provided(first) else { return false };
        if shapes.iter().any(Shape::is_unknown) {
            return false;
        }
        let args = if matches!(shapes.first(), Some(Shape::Type)) { &args[1..] } else { args };
        let errors = self.diags.len();
        match builtin {
            Builtin::Atomic(f) => self.atomic_error(f, args, span),
            Builtin::Math(f) => self.math_error(f, args, span),
            _ => {}
        }
        self.diags.len() > errors
    }

    fn both_fit(&mut self, titles: &[String], span: Span) {
        let all = if titles.len() == 2 { "both fit" } else { "all fit" };
        let hint = "write the type of a literal, as in `u8.from(1)`";
        self.error(span, format!("{} {all}: {hint}", list_of(titles)));
    }

    fn none_fits(&mut self, set: &[DeclId], instance: Option<TypeId>, skip: usize, shapes: &[Shape], span: Span) {
        let given: Vec<String> = shapes.iter().map(|s| self.show_shape(s)).collect();
        let titles: Vec<String> = set.iter().map(|id| self.title(*id, instance, skip)).collect();
        let name = decl_name(&self.decls[set[0]].decl).map(|n| n.name.clone()).unwrap_or_default();
        self.error(span, format!("no {name} takes ({}): there are {}", given.join(", "), list_of(&titles)));
    }

    /// `T.from(x)`: a conversion that the type declares, or the language's.
    fn declared_from(&mut self, id: TypeId, args: &[Expr], span: Span) -> Val {
        let language = Val::Builtin(Builtin::From(Ty::Named(id)));
        let declared = self.namespace_entries(id, "from");
        if declared.is_empty() {
            return language;
        }
        // Those of another module that are private do not count.
        let set = match self.usable(declared) {
            Ok(set) => set,
            Err(message) => {
                let shape = args.first().map(|a| self.shape(a));
                let fits = match &shape {
                    Some(Shape::Value(v)) if v.ty == Ty::Named(id) => true,
                    Some(shape) => {
                        shape.is_unknown() || self.provided_from(id).into_iter().any(|t| self.fits(shape, &param(t)))
                    }
                    None => false,
                };
                if fits {
                    return language;
                }
                self.error(span, message);
                return Val::Unknown;
            }
        };
        let shapes: Vec<Shape> = args.iter().map(|a| self.shape(a)).collect();
        let fits: Vec<DeclId> = set.iter().copied().filter(|f| self.all_fit(*f, Some(id), 0, args, &shapes)).collect();
        let literal = match args {
            [arg] => self.taken_literal(arg, Some(&Ty::Named(id))).filter(|(.., f)| set.contains(f)),
            _ => None,
        };
        let provided = match &shapes[..] {
            [Shape::Value(v)] if v.ty == Ty::Named(id) && fits.is_empty() => return language,
            [shape] => self.provided_from(id).into_iter().filter(|t| self.fits(shape, &param(t.clone()))).collect(),
            _ => Vec::new(),
        };
        let name = self.types[id].name.clone();
        if let Some((_, text, _)) = literal {
            let other = match (&fits[..], &provided[..]) {
                ([], []) => return Val::Builtin(Builtin::Literal(Ty::Named(id))),
                ([f, ..], _) => self.title(*f, Some(id), 0),
                (_, [t, ..]) => format!("from({})", self.show(t)),
            };
            self.error(span, format!("from(str) and {other} both take {text}; write `{name} x = {text}`"));
            return Val::Unknown;
        }
        let mut titles: Vec<String> = fits.iter().map(|f| self.title(*f, Some(id), 0)).collect();
        titles.extend(provided.iter().take(1).map(|t: &Ty| format!("from({})", self.show(t))));
        let titles: Vec<String> = titles.into_iter().map(|t| format!("{name}.{t}")).collect();
        match (&fits[..], &provided[..]) {
            ([], [_, ..]) => language,
            ([decl], []) => Val::Func { decl: *decl, instance: Some(id), receiver: false },
            ([], []) => {
                if !shapes.iter().any(Shape::is_unknown) {
                    let mut titles: Vec<String> =
                        set.iter().map(|f| format!("{name}.{}", self.title(*f, Some(id), 0))).collect();
                    let provided = self.provided_from(id);
                    titles.extend(provided.iter().map(|t| format!("{name}.from({})", self.show(t))));
                    let given: Vec<String> = shapes.iter().map(|s| self.show_shape(s)).collect();
                    let message =
                        format!("no {name}.from takes ({}): there are {}", given.join(", "), list_of(&titles));
                    self.error(span, message);
                }
                Val::Unknown
            }
            _ => {
                if !shapes.iter().any(Shape::is_unknown) {
                    self.both_fit(&titles, span);
                }
                Val::Unknown
            }
        }
    }

    /// A function of `on` that the type of an argument declares.
    fn foreign_function(&mut self, on: &Ty, name: &str, args: &[Expr], span: Span) -> Option<Val> {
        let declared = self.foreign.get(name)?.clone();
        let shapes: Vec<Shape> = args.iter().map(|a| self.shape(a)).collect();
        for shape in &shapes {
            let Shape::Value(v) = shape else { continue };
            let id = match &v.ty {
                Ty::Named(id) => *id,
                Ty::Pointer(p) if let Ty::Named(id) = p.to => id,
                _ => continue,
            };
            for &f in &declared {
                if self.decls[f].owner.is_none() || self.decls[f].owner != self.types[id].decl {
                    continue;
                }
                let on_it = self.aside(|c| c.other_type_of(f, Some(id))).is_some_and(|t| same(&t, on));
                if on_it
                    && self.is_declared(f, Some(id)) != Some(false)
                    && super::decl_fn_params(&self.decls[f].decl).len() == args.len()
                    && self.all_fit(f, Some(id), 0, args, &shapes)
                {
                    if let Err(message) = self.usable(vec![f]) {
                        self.error(span, message);
                    }
                    return Some(Val::Func { decl: f, instance: Some(id), receiver: false });
                }
            }
        }
        None
    }

    /// The function of a set that has a function type.
    pub fn of_function_type(&mut self, set: &[DeclId], instance: Option<TypeId>, wanted: &Ty) -> Option<DeclId> {
        set.iter()
            .copied()
            .find(|id| self.type_of_function(*id, instance).is_some_and(|t| self.assignable(&Value::of(t), wanted)))
    }

    /// The type of a function as a value; those with comptime parameters
    /// have none.
    fn type_of_function(&mut self, id: DeclId, instance: Option<TypeId>) -> Option<Ty> {
        let info = self.signature(id, instance);
        if info.params.iter().any(|p| p.comptime) {
            return None;
        }
        let params = info.params.into_iter().map(|p| p.ty).collect();
        Some(self.function_type(id, params, info.returns))
    }

    // ----------------------------------------------------------- arguments

    fn shape(&mut self, e: &Expr) -> Shape {
        match &e.kind {
            ExprKind::Paren(inner) | ExprKind::Comptime(inner) => self.shape(inner),
            ExprKind::Undefined => Shape::Anything,
            ExprKind::Int(text) => {
                let text = text.to_ascii_lowercase();
                Shape::Int { bits: text.starts_with("0x") || text.starts_with("0b") }
            }
            ExprKind::Float(_) => Shape::Float,
            ExprKind::Unary(UnaryOp::Negate, inner) => match self.shape(inner) {
                Shape::Int { .. } => Shape::Int { bits: false },
                shape => shape,
            },
            ExprKind::ArrayLiteral(items) => Shape::List(items.iter().map(|i| self.shape(i)).collect()),
            ExprKind::Repeat(item, count) => {
                let count = match self.aside(|c| c.const_eval(count)) {
                    Const::Int(n) => Some(n as u64),
                    _ => None,
                };
                Shape::Repeat(Box::new(self.shape(item)), count)
            }
            ExprKind::If { then, otherwise, .. } => Shape::Both(vec![self.shape(then), self.shape(otherwise)]),
            _ => {
                let val = self.aside(|c| c.check_expr(e, None));
                let value = match val {
                    Val::Type(_) => return Shape::Type,
                    Val::Overloaded { set, instance, .. } => {
                        let types = set.iter().filter_map(|id| self.type_of_function(*id, instance)).collect();
                        return Shape::Functions(types);
                    }
                    Val::Func { decl, instance, .. } => match self.type_of_function(decl, instance) {
                        Some(ty) => Value::of(ty),
                        None => return Shape::Unknown,
                    },
                    Val::Value(v) => v,
                    Val::Const(ty, _) => Value { ty, place: Some(false) },
                    _ => return Shape::Unknown,
                };
                match &value.ty {
                    // An expression of literals.
                    Ty::IntLiteral => Shape::Int { bits: false },
                    Ty::FloatLiteral => Shape::Float,
                    Ty::Type => Shape::Type,
                    ty if self.is_concrete(ty) => Shape::Value(value),
                    _ => Shape::Unknown,
                }
            }
        }
    }

    /// What messages call an argument.
    fn show_shape(&self, shape: &Shape) -> String {
        match shape {
            Shape::Anything => "undefined".into(),
            Shape::Unknown => "...".into(),
            Shape::Type => "a type".into(),
            Shape::Int { .. } => "an integer literal".into(),
            Shape::Float => "a float literal".into(),
            Shape::List(_) | Shape::Repeat(..) => "an array literal".into(),
            Shape::Both(shapes) => self.show_shape(&shapes[0]),
            Shape::Functions(_) => "a function".into(),
            Shape::Value(v) => self.show(&v.ty),
        }
    }

    fn fits(&mut self, shape: &Shape, to: &ParamInfo) -> bool {
        if to.type_param {
            return matches!(shape, Shape::Type | Shape::Unknown);
        }
        if to.ty.is_unknown() {
            return !matches!(shape, Shape::Type);
        }
        let item = |ty: &Ty| param(ty.clone());
        if let (Shape::Int { .. } | Shape::Float, Ty::Named(id)) = (shape, &to.ty) {
            return self.from_str_of(*id).is_some_and(|f| self.usable(vec![f]).is_ok());
        }
        match shape {
            Shape::Anything | Shape::Unknown => true,
            Shape::Type => to.ty == Ty::Type,
            Shape::Int { bits } => match to.ty {
                Ty::Int { .. } | Ty::Float { .. } => true,
                Ty::Bits(_) => *bits,
                _ => false,
            },
            Shape::Float => matches!(to.ty, Ty::Float { .. }),
            Shape::List(items) => match &to.ty {
                Ty::Array(of, n) => *n == items.len() as u64 && items.iter().all(|i| self.fits(i, &item(of))),
                Ty::Slice(p) if !p.access.writes() => items.iter().all(|i| self.fits(i, &item(&p.to))),
                _ => false,
            },
            Shape::Repeat(of_item, count) => match &to.ty {
                Ty::Array(of, n) => count.is_none_or(|c| c == *n) && self.fits(of_item, &item(of)),
                Ty::Slice(p) if !p.access.writes() => self.fits(of_item, &item(&p.to)),
                _ => false,
            },
            Shape::Both(shapes) => shapes.iter().all(|s| self.fits(s, to)),
            Shape::Functions(types) => types.iter().any(|t| self.assignable(&Value::of(t.clone()), &to.ty)),
            Shape::Value(v) => self.assignable(v, &to.ty),
        }
    }

    /// Whether arguments fit a function; those of comptime parameters say
    /// what the types after them are.
    fn all_fit(&mut self, id: DeclId, instance: Option<TypeId>, skip: usize, args: &[Expr], shapes: &[Shape]) -> bool {
        let mut info = self.aside(|c| c.signature(id, instance));
        if info.params.len() != args.len() + skip {
            return false;
        }
        let mut bound = Vec::new();
        for (i, (arg, shape)) in args.iter().zip(shapes).enumerate() {
            let to = info.params[i + skip].clone();
            if !self.fits(shape, &to) {
                return false;
            }
            if to.comptime {
                let value = self.aside(|c| match c.check_expr(arg, None) {
                    Val::Type(t) if to.type_param => Const::Type(t),
                    _ if to.type_param => Const::Unknown,
                    _ => c.fold(arg, Some(&to.ty)),
                });
                bound.push((to.name, value));
                info = self.signature_of(id, instance, &bound);
            }
        }
        true
    }

    /// `set(u32)`: a function and the types of its parameters, without its
    /// receiver.
    pub fn title(&mut self, id: DeclId, instance: Option<TypeId>, skip: usize) -> String {
        let name = decl_name(&self.decls[id].decl).map(|n| n.name.clone()).unwrap_or_default();
        let info = self.aside(|c| c.signature(id, instance));
        let shown = |p: &ParamInfo| if p.type_param { format!("type {}", p.name) } else { self.show(&p.ty) };
        let params: Vec<String> = info.params.iter().skip(skip).map(shown).collect();
        format!("{name}({})", params.join(", "))
    }

    // -------------------------------------------------------- declarations

    /// What the language makes a type from, with `T.from`: its backing type,
    /// and the bytes of its size.
    fn provided_from(&mut self, id: TypeId) -> Vec<Ty> {
        let this = Ty::Named(id);
        let mut from = Vec::new();
        let kind = self.types[id].kind;
        let backing = self.types[id].backing.clone();
        if !matches!(kind, TypeKind::Struct | TypeKind::Enum) || kind == TypeKind::Enum && backing.is_none() {
            return from;
        }
        from.extend(backing.filter(|b| !b.is_unknown()));
        if self.rejects_patterns(&this, true).is_none()
            && let Some(l) = self.layout(&this)
        {
            for byte in [Ty::Bits(8), Ty::Int { signed: false, bits: 8 }] {
                from.push(Ty::Array(Rc::new(byte), l.size));
            }
        }
        from
    }

    /// No call may fit two functions that share a name.
    pub fn check_overloads(&mut self) {
        let mut sets: Vec<(Option<DeclId>, Vec<DeclId>)> = self.overloads.values().map(|s| (None, s.clone())).collect();
        for (owner, names) in &self.namespaces {
            sets.extend(names.values().map(|s| (Some(*owner), s.clone())));
        }
        for (owner, set) in sets {
            if owner.is_some_and(|o| self.of_builtin_type(o)) {
                continue;
            }
            let instance = owner.map(|o| self.current_specialization(o));
            let is_function = |c: &Self, id: DeclId| matches!(c.decls[id].decl.kind, DeclKind::Function { .. });
            if !is_function(self, set[0]) {
                continue;
            }
            self.check_symbols(&set);
            let infos: Vec<Option<FnInfo>> = match set.len() {
                1 => vec![None],
                _ => set.iter().map(|id| self.right_signature((*id, instance))).collect(),
            };
            for (i, &second) in set.iter().enumerate() {
                for (&first, info) in set.iter().zip(&infos).take(i) {
                    if let (Some(a), Some(b)) = (info, &infos[i]) {
                        self.check_signatures_apart((first, instance), (second, instance), "", a, b);
                    }
                }
                let named_from = decl_name(&self.decls[second].decl).is_some_and(|n| n.name == "from");
                if let (Some(id), true) = (instance, named_from) {
                    let provided = self.provided_from(id);
                    self.check_not_provided(second, id, &Ty::Named(id), &provided);
                }
            }
        }
        let foreign: Vec<DeclId> = self.foreign.values().flatten().copied().collect();
        for (i, &f) in foreign.iter().enumerate() {
            let owner = self.decls[f].owner.unwrap();
            let instance = self.current_specialization(owner);
            self.check_foreign(f, instance, &foreign[..i]);
        }
    }

    /// A function that a type's body declares on another type.
    fn check_foreign(&mut self, f: DeclId, instance: TypeId, others: &[DeclId]) {
        let Some(on) = self.other_type_of(f, Some(instance)) else { return };
        let Some(name) = decl_name(&self.decls[f].decl).cloned() else { return };
        let own = Ty::Named(instance);
        let info = self.aside(|c| c.signature(f, Some(instance)));
        let takes = |t: &Ty| *t == own || matches!(t, Ty::Pointer(p) if p.to == own);
        if !info.params.iter().any(|p| takes(&p.ty)) {
            let owner = self.types[instance].name.clone();
            self.error(name.span, format!("a function of another type takes {}, or a pointer to one", one(&owner)));
            return;
        }
        if on.is_unknown() {
            return;
        }
        let shown = format!("{}.", self.show(&on));
        if let Ty::Named(id) = on {
            for first in self.namespace_entries(id, &name.name) {
                if matches!(self.decls[first].decl.kind, DeclKind::Function { .. }) {
                    self.check_apart((first, Some(id)), (f, Some(instance)), &shown);
                }
            }
        }
        for &first in others {
            let owner = self.decls[first].owner.unwrap();
            let other = self.current_specialization(owner);
            let same_name = decl_name(&self.decls[first].decl).is_some_and(|n| n.name == name.name);
            if same_name && self.aside(|c| c.other_type_of(first, Some(other))).is_some_and(|t| same(&t, &on)) {
                self.check_apart((first, Some(other)), (f, Some(instance)), &shown);
            }
        }
        // The bits or the bytes of this type.
        if name.name == "from"
            && info.params.len() == 1
            && info.params[0].ty == own
            && self.provided_from(instance).contains(&on)
        {
            let title = self.title(f, Some(instance), 0);
            self.error(name.span, format!("the language provides {shown}{title}"));
        }
    }

    /// Whether the language already makes a type from what a `from` takes.
    fn check_not_provided(&mut self, f: DeclId, instance: TypeId, on: &Ty, provided: &[Ty]) {
        let Some(info) = self.right_signature((f, Some(instance))) else { return };
        let ([p], Some(name)) = (&info.params[..], decl_name(&self.decls[f].decl).cloned()) else { return };
        let on = self.show(on);
        for ty in provided {
            let message = match self.meet(ty, &p.ty) {
                Meet::No => continue,
                Meet::Same => format!("the language provides {on}.from({})", self.show(ty)),
                Meet::With(t) => format!("{} fits {on}.from({}) too", one(&self.show(&t)), self.show(ty)),
            };
            self.error(name.span, message);
            return;
        }
    }

    /// A function's signature, when its types have no error.
    fn right_signature(&mut self, (id, instance): (DeclId, Option<TypeId>)) -> Option<FnInfo> {
        let found = std::mem::take(&mut *self.diags);
        let info = self.signature(id, instance);
        let errors = std::mem::replace(&mut *self.diags, found);
        errors.is_empty().then_some(info)
    }

    fn check_apart(&mut self, first: (DeclId, Option<TypeId>), second: (DeclId, Option<TypeId>), on: &str) {
        if let (Some(a), Some(b)) = (self.right_signature(first), self.right_signature(second)) {
            self.check_signatures_apart(first, second, on, &a, &b);
        }
    }

    fn check_signatures_apart(
        &mut self,
        first: (DeclId, Option<TypeId>),
        second: (DeclId, Option<TypeId>),
        on: &str,
        a: &FnInfo,
        b: &FnInfo,
    ) {
        let of_type = first.1.filter(|_| first.1 == second.1);
        let Some(with) = self.common_call(a, b, of_type) else { return };
        if self.exclude_each_other(first.0, second.0)
            || self.is_declared(first.0, first.1) == Some(false)
            || self.is_declared(second.0, second.1) == Some(false)
        {
            return;
        }
        let Some(name) = decl_name(&self.decls[second.0].decl).cloned() else { return };
        let title = format!("{on}{}", self.title(first.0, first.1, 0));
        self.clashing.extend([first.0, second.0]);
        self.error(
            name.span,
            match with {
                None => format!("{title} is already declared"),
                Some(ty) if a.params.iter().any(|p| p.comptime) => {
                    format!("{} fits the other {} too", one(&self.show(&ty)), name.name)
                }
                Some(ty) => format!("{} fits {title} too", one(&self.show(&ty))),
            },
        );
    }

    /// Whether two functions are in different branches of one `comptime if`
    /// or `comptime match`.
    fn exclude_each_other(&self, a: DeclId, b: DeclId) -> bool {
        let (a, b) = (&self.decls[a].layers, &self.decls[b].layers);
        a.iter().any(|x| {
            b.iter().any(|y| match (x, y) {
                (Layer::If { condition: c, taken: t }, Layer::If { condition: d, taken: u }) => {
                    c.span == d.span && t != u
                }
                (Layer::Arm { of: m, at: i }, Layer::Arm { of: n, at: j }) => Rc::ptr_eq(m, n) && i != j,
                _ => false,
            })
        })
    }

    /// Whether some arguments fit both functions: None when none do, and
    /// otherwise the type of one that does, unless the parameters are the
    /// same.
    fn common_call(&mut self, a: &FnInfo, b: &FnInfo, of_type: Option<TypeId>) -> Option<Option<Ty>> {
        if a.params.len() != b.params.len() {
            return None;
        }
        let mut with = None;
        for (i, (p, q)) in a.params.iter().zip(&b.params).enumerate() {
            if p.type_param != q.type_param {
                return None;
            }
            match self.meet(&p.ty, &q.ty) {
                Meet::Same => {}
                Meet::With(ty) => with = with.or(Some(ty)),
                // `x.f()` fits a receiver by value and one by pointer.
                Meet::No => match (&p.ty, &q.ty, of_type) {
                    (Ty::Pointer(r), t, Some(id)) | (t, Ty::Pointer(r), Some(id))
                        if i == 0 && r.to == *t && *t == Ty::Named(id) =>
                    {
                        with = with.or(Some(t.clone()))
                    }
                    _ => return None,
                },
            }
        }
        Some(with)
    }

    fn meet(&mut self, a: &Ty, b: &Ty) -> Meet {
        // One that depends on a comptime parameter can be any type.
        let open = |t: &Ty| matches!(t, Ty::Param(_)) || t.is_unknown();
        match (a, b) {
            _ if a == b => Meet::Same,
            _ if open(a) => Meet::With(b.clone()),
            _ if open(b) => Meet::With(a.clone()),
            (Ty::Array(x, n), Ty::Array(y, m)) if n == m => match self.meet(x, y) {
                Meet::With(t) => Meet::With(Ty::Array(Rc::new(t), *n)),
                meet => meet,
            },
            (array @ Ty::Array(x, _), Ty::Slice(p)) | (Ty::Slice(p), array @ Ty::Array(x, _)) => {
                match self.meet(x, &p.to) {
                    Meet::No => Meet::No,
                    _ => Meet::With(array.clone()),
                }
            }
            (Ty::Pointer(p), Ty::Pointer(q)) | (Ty::Slice(p), Ty::Slice(q)) => {
                if (p.volatile, p.shared) != (q.volatile, q.shared) {
                    return Meet::No;
                }
                match self.meet(&p.to, &q.to) {
                    Meet::No => Meet::No,
                    // Only the mode differs: a pointer that writes fits both.
                    Meet::Same if p.access == q.access => Meet::Same,
                    _ => Meet::With(match (p.access.writes(), &p.to) {
                        (true, to) if !open(to) => a.clone(),
                        (_, to) if open(to) || q.access.writes() => b.clone(),
                        _ => a.clone(),
                    }),
                }
            }
            (Ty::Function(_), Ty::Function(_)) => {
                if self.assignable(&Value::of(a.clone()), b) {
                    Meet::With(a.clone())
                } else if self.assignable(&Value::of(b.clone()), a) {
                    Meet::With(b.clone())
                } else {
                    Meet::No
                }
            }
            _ if self.can_be_same(a, b) => Meet::With(if self.is_concrete(a) { a.clone() } else { b.clone() }),
            _ => Meet::No,
        }
    }

    /// Each function has its own symbol for C.
    fn check_symbols(&mut self, set: &[DeclId]) {
        let mut seen = Vec::new();
        for &id in set {
            let q = &self.decls[id].decl.qualifiers;
            if q.external.is_none() && q.export.is_none() {
                continue;
            }
            let symbol = self.plain_c_name(id);
            if seen.contains(&symbol)
                && let Some(name) = decl_name(&self.decls[id].decl).cloned()
            {
                self.error(name.span, format!("another {} has the C symbol {symbol}: name this one's", name.name));
            }
            seen.push(symbol);
        }
    }
}

/// `a u8`, `an i32`
pub fn one(ty: &str) -> String {
    let article = if ty.starts_with(['a', 'e', 'i', 'o', 'A', 'E', 'I', 'O']) { "an" } else { "a" };
    format!("{article} {ty}")
}

/// Why a name alone is no function.
pub fn several(name: &str) -> String {
    format!("{name} is several functions; name one with a function type")
}

/// A parameter of a type, for an argument that has no other.
fn param(ty: Ty) -> ParamInfo {
    ParamInfo { name: String::new(), ty, comptime: false, type_param: false }
}
