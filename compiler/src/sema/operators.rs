//! Operators that a type declares (see "Declared operators"), and what `==`
//! compares (see "Equality").

use super::ty::{Ty, TypeId};
use super::{Checker, DeclId, TypeKind, decl_name};
use crate::ast::{BinaryOp, DeclKind};
use crate::source::Span;

/// What an operator calls.
#[derive(Clone, Copy)]
pub struct Operator {
    pub decl: DeclId,
    pub of: TypeId,
    /// `a > b` is `b < a`.
    pub swapped: bool,
    /// `a != b` is `!(a == b)`.
    pub negated: bool,
}

/// The symbols a type can declare, and their names in C.
const SYMBOLS: &[(&str, &str)] =
    &[("+", "add"), ("-", "sub"), ("*", "mul"), ("/", "div"), ("==", "equal"), ("<", "less"), ("<=", "less_or_equal")];

/// The symbol of an operator's name, `+` in `operator +`.
pub fn operator_symbol(name: &str) -> Option<&str> {
    name.strip_prefix("operator ")
}

/// A function's name in C.
pub fn c_name(name: &str) -> String {
    match operator_symbol(name) {
        Some(symbol) => {
            let word = SYMBOLS.iter().find(|(s, _)| *s == symbol).map_or("other", |(_, word)| word);
            format!("operator${word}")
        }
        None => name.to_string(),
    }
}

/// How a program writes an operator.
pub fn written(op: BinaryOp) -> &'static str {
    super::flow::operator(op)
}

/// The symbol whose declaration an operator uses; empty for those that
/// cannot be declared.
fn declared_as(op: BinaryOp) -> (&'static str, bool, bool) {
    match op {
        BinaryOp::Add => ("+", false, false),
        BinaryOp::Sub => ("-", false, false),
        BinaryOp::Mul => ("*", false, false),
        BinaryOp::Div => ("/", false, false),
        BinaryOp::Eq => ("==", false, false),
        BinaryOp::Ne => ("==", false, true),
        BinaryOp::Lt => ("<", false, false),
        BinaryOp::Le => ("<=", false, false),
        BinaryOp::Gt => ("<", true, false),
        BinaryOp::Ge => ("<=", true, false),
        _ => ("", false, false),
    }
}

impl Checker<'_> {
    fn operator_function(&mut self, ty: &Ty, symbol: &str, operands: usize) -> Option<(DeclId, TypeId)> {
        let Ty::Named(id) = ty else { return None };
        if !matches!(self.types[*id].kind, TypeKind::Struct | TypeKind::Union) {
            return None;
        }
        let set = self.namespace_entries(*id, &format!("operator {symbol}"));
        let decl = set.into_iter().find(|d| super::decl_fn_params(&self.decls[*d].decl).len() == operands)?;
        Some((decl, *id))
    }

    /// What `op` calls on two values of a type, when the type declares it.
    pub fn declared_operator(&mut self, op: BinaryOp, ty: &Ty) -> Option<Operator> {
        let (symbol, swapped, negated) = declared_as(op);
        let (decl, of) = self.operator_function(ty, symbol, 2)?;
        Some(Operator { decl, of, swapped, negated })
    }

    /// What `op` calls on two values of a float that the processor does not
    /// have, in the program: at compile time, the compiler computes it.
    pub fn software_binary(&mut self, op: BinaryOp, ty: &Ty) -> Option<Operator> {
        let (symbol, swapped, negated) = declared_as(op);
        let (decl, of) = self.software_operator(ty, symbol, 2)?;
        Some(Operator { decl, of, swapped, negated })
    }

    /// What `-x` calls.
    pub fn declared_negation(&mut self, ty: &Ty) -> Option<Operator> {
        let (decl, of) = self.operator_function(ty, "-", 1)?;
        Some(Operator { decl, of, swapped: false, negated: false })
    }

    /// Why this module cannot use an operator that a type declares.
    pub fn private_operator(&mut self, operator: Operator) -> Option<String> {
        let entry = &self.decls[operator.decl];
        if entry.module == self.ctx.module || entry.decl.qualifiers.public {
            return None;
        }
        let name = decl_name(&entry.decl).map(|n| n.name.clone()).unwrap_or_default();
        let symbol = operator_symbol(&name).unwrap_or(&name);
        let module = self.module_name(entry.module);
        Some(format!("the {symbol} of {} is private to {module}", self.types[operator.of].name))
    }

    /// Why an operator does not apply to a structure or a union.
    pub fn declared_operator_error(&mut self, op: BinaryOp, ty: &Ty) -> Option<String> {
        if let Some(operator) = self.declared_operator(op, ty) {
            return self.private_operator(operator);
        }
        let (symbol, ..) = declared_as(op);
        let (shown, written) = (self.show(ty), written(op));
        match op {
            BinaryOp::Eq | BinaryOp::Ne => self.equality_error(ty),
            _ if symbol.is_empty() => Some(format!("{shown} has no operator {written}")),
            _ if symbol != written => Some(format!("{shown} does not declare {symbol}, which {written} uses")),
            _ => Some(format!("{shown} does not declare {symbol}")),
        }
    }

    /// Why two values of a type cannot be compared, for what `==` does on
    /// its own: every part has an `==` that this module can use.
    pub fn equality_error(&mut self, ty: &Ty) -> Option<String> {
        if let Some(operator) = self.declared_operator(BinaryOp::Eq, ty) {
            return self.private_operator(operator);
        }
        let id = match ty {
            Ty::Array(of, _) => return self.equality_error(&of.clone()),
            Ty::Slice(_) => return Some("slices have no ==; compare their contents with a call".into()),
            Ty::Str => return Some("strings have no ==; compare them with `a.equals(b)`".into()),
            Ty::Named(id) => *id,
            _ => return None,
        };
        if !matches!(self.types[id].kind, TypeKind::Struct | TypeKind::Union) {
            return None;
        }
        let members = self.members(id);
        let name = self.types[id].name.clone();
        if self.types[id].module != self.ctx.module && members.iter().any(|m| m.private) {
            return Some(format!("{name} has private fields, and declares no =="));
        }
        for member in members {
            let Some(field) = member.name else { continue };
            // A type that contains itself is an error of its own.
            if member.ty != *ty
                && let Some(message) = self.equality_error(&member.ty)
            {
                return Some(format!("{name} has no ==, for its field {field}: {message}"));
            }
        }
        None
    }

    /// The declared `==` that comparing two values of a type calls, itself
    /// or on its parts.
    pub fn equalities(&mut self, ty: &Ty) -> Vec<Operator> {
        if let Some(operator) = self.declared_operator(BinaryOp::Eq, ty) {
            return vec![operator];
        }
        let mut found: Vec<Operator> = Vec::new();
        match ty {
            Ty::Array(of, _) => return self.equalities(&of.clone()),
            Ty::Named(id) if matches!(self.types[*id].kind, TypeKind::Struct | TypeKind::Union) => {
                for member in self.members(*id) {
                    if member.name.is_none() || member.ty == *ty {
                        continue;
                    }
                    for operator in self.equalities(&member.ty) {
                        if !found.iter().any(|o| (o.decl, o.of) == (operator.decl, operator.of)) {
                            found.push(operator);
                        }
                    }
                }
            }
            _ => {}
        }
        found
    }

    /// What an operator calls on two values of a type.
    pub fn operators_called(&mut self, op: BinaryOp, ty: &Ty) -> Vec<Operator> {
        match op {
            BinaryOp::Eq | BinaryOp::Ne => self.equalities(ty),
            _ => self.declared_operator(op, ty).into_iter().collect(),
        }
    }

    /// Checks, for a generic type, the operators that an expression calls.
    pub fn check_operators_called(&mut self, operators: Vec<Operator>, span: Span) {
        for operator in operators {
            self.check_specialization(operator.decl, Some(operator.of), &Vec::new(), span);
        }
    }

    /// The rules on an operator's declaration.
    pub fn check_operator(&mut self, id: DeclId, of: Option<TypeId>) {
        let decl = self.decls[id].decl.clone();
        let DeclKind::Function { name, params, fails, .. } = &decl.kind else { return };
        let (Some(symbol), Some(of)) = (operator_symbol(&name.name), of) else { return };
        if decl.qualifiers.builtin {
            return;
        }
        if !SYMBOLS.iter().any(|(s, _)| *s == symbol) {
            self.error(name.span, format!("{symbol} cannot be declared"));
            return;
        }
        if !matches!(self.types[of].kind, TypeKind::Struct | TypeKind::Union) {
            self.error(name.span, "only a structure or a union declares operators");
            return;
        }
        let own = Ty::Named(of);
        let shown = self.show(&own);
        let info = self.signature(id, Some(of));
        let counts: &[usize] = if symbol == "-" { &[1, 2] } else { &[2] };
        let is_own = |t: &Ty| t.is_unknown() || *t == own;
        if !counts.contains(&params.len()) {
            let how_many = if symbol == "-" { "one operand or two" } else { "two operands" };
            self.error(name.span, format!("{symbol} has {how_many}"));
        } else if params.iter().any(|p| p.comptime) {
            self.error(name.span, "an operand is not comptime");
        } else if !info.params.iter().all(|p| is_own(&p.ty)) {
            self.error(
                name.span,
                match params.len() {
                    1 => format!("the operand of the unary - is {}", super::overload::one(&shown)),
                    _ => format!("both operands of an operator are {shown}"),
                },
            );
        }
        let comparison = matches!(symbol, "==" | "<" | "<=");
        let returns = if comparison { Ty::Bool } else { own };
        if !info.returns.is_unknown() && info.returns != returns {
            self.error(name.span, format!("{symbol} returns {}", super::overload::one(&self.show(&returns))));
        }
        if fails.is_some() {
            self.error(name.span, "an operator cannot fail");
        }
        if decl.qualifiers.external.is_some() || decl.qualifiers.export.is_some() {
            self.error(name.span, "an operator has no C symbol: export a function that uses it");
        }
    }
}
