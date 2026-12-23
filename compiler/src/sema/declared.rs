//! What the built-in integers can do, read from their declarations in
//! `std/integers.jack` (see "Declarations of the built-in types").

use std::rc::Rc;

use super::failures::{Errs, Fails};
use super::operators::written;
use super::ty::{Const, Ty, TypeId};
use super::{Checker, DeclId, Item};
use crate::ast::{BinaryOp, DeclKind};

/// What `from` or `truncate` of one built-in type takes, and the errors it
/// fails with.
pub type Conversions = Rc<Vec<(Ty, Option<Errs>)>>;

/// What the declarations say of a conversion.
pub enum Declared {
    No,
    /// With the errors it fails with, when it can.
    Yes(Option<Errs>),
}

impl Checker<'_> {
    /// The declaration of a built-in type, such as `uint`.
    pub fn builtin_declaration(&self, name: &str) -> Option<DeclId> {
        let module = self.modules.iter().position(|m| m.name == "std.integers")?;
        match self.items[module].get(name) {
            Some(Item::Decl(id)) => Some(*id),
            _ => None,
        }
    }

    /// Whether a declaration is a built-in type, or in the body of one. They
    /// are the same in every program: tests/declared.rs checks them, not each
    /// compilation.
    pub fn of_builtin_type(&self, id: DeclId) -> bool {
        let owner = self.decls[id].owner.unwrap_or(id);
        let decl = &self.decls[owner].decl;
        decl.qualifiers.builtin && matches!(decl.kind, DeclKind::Struct { .. })
    }

    /// The type that the name of a built-in type is in its own body: `uint`
    /// in `uint(32)`. Unknown before its width is.
    pub fn builtin_itself(&self, owner: DeclId, current: TypeId) -> Option<Ty> {
        let decl = &self.decls[owner].decl;
        if !decl.qualifiers.builtin {
            return None;
        }
        let signed = super::decl_name(decl).is_some_and(|n| n.name == "int");
        Some(match self.types[current].args.first() {
            Some((_, Const::Int(bits))) => Ty::Int { signed, bits: *bits as u32 },
            _ => Ty::Unknown,
        })
    }

    /// Whether an integer type declares an operator of some operands.
    fn declares_operator(&self, ty: &Ty, symbol: &str, operands: usize) -> bool {
        let Ty::Int { signed, .. } = ty else { return false };
        let Some(owner) = self.builtin_declaration(if *signed { "int" } else { "uint" }) else { return true };
        let set = self.namespaces[&owner].get(&format!("operator {symbol}"));
        set.is_some_and(|set| set.iter().any(|d| super::decl_fn_params(&self.decls[*d].decl).len() == operands))
    }

    /// Whether an integer type has an operator with two operands.
    pub fn integer_operator(&self, ty: &Ty, op: BinaryOp) -> bool {
        // The others follow from these.
        let symbol = match op {
            BinaryOp::Ne => "==",
            BinaryOp::Gt => "<",
            BinaryOp::Ge => "<=",
            _ => written(op),
        };
        self.declares_operator(ty, symbol, 2)
    }

    /// Whether an integer type has the unary `-`.
    pub fn integer_negation(&self, ty: &Ty) -> bool {
        self.declares_operator(ty, "-", 1)
    }

    /// Whether an integer type declares `from` or `truncate` of another type.
    /// None when `to` is not an integer type.
    pub fn declared_conversion(&mut self, to: &Ty, name: &'static str, from: &Ty) -> Option<Declared> {
        let Ty::Int { signed, bits } = to else { return None };
        let list = self.conversions((*signed, *bits), name)?;
        Some(match list.iter().find(|(t, _)| t == from) {
            Some((_, errs)) => Declared::Yes(errs.clone()),
            None => Declared::No,
        })
    }

    /// None while the declarations themselves are read.
    fn conversions(&mut self, of: (bool, u32), name: &'static str) -> Option<Conversions> {
        if let Some(known) = self.conversions_of.get(&(of, name)) {
            return known.clone();
        }
        let owner = self.builtin_declaration(if of.0 { "int" } else { "uint" })?;
        self.conversions_of.insert((of, name), None);
        let id = self.instantiate(owner, vec![Const::Int(of.1 as i128)]);
        let mut found = Vec::new();
        for decl in self.namespace_entries(id, name) {
            let info = self.quietly(|c| c.signature(decl, Some(id)));
            let errs = match self.fn_fails(decl) {
                Fails::Declared(errs) => Some(errs),
                _ => None,
            };
            found.extend(info.params.first().map(|p| (p.ty.clone(), errs)));
        }
        let found = Some(Rc::new(found));
        self.conversions_of.insert((of, name), found.clone());
        found
    }
}
