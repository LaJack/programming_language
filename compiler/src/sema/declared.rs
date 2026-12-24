//! What the built-in types can do, read from their declarations in
//! `std/types.jack` (see "Declarations of the built-in types").

use std::rc::Rc;

use super::failures::{Errs, Fails};
use super::operators::written;
use super::ty::{Const, Ty, TypeId, in_software};
use super::{Checker, DeclId, Item};
use crate::ast::{BinaryOp, DeclKind};

/// What `from` or `truncate` of one built-in type takes, and the errors it
/// fails with.
pub type Conversions = Rc<Vec<(Ty, Option<Errs>, DeclId)>>;

/// What the declarations say of a conversion.
pub enum Declared {
    No,
    /// With the errors it fails with, when it can.
    Yes(Option<Errs>),
}

impl Checker<'_> {
    /// The declaration of a built-in type, such as `uint`.
    pub fn builtin_declaration(&self, name: &str) -> Option<DeclId> {
        let module = self.modules.iter().position(|m| m.name == "std.types")?;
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
        let argument = |i: usize| match self.types[current].args.get(i) {
            Some((_, Const::Int(n))) => Some(*n as u64),
            _ => None,
        };
        let width = argument(0);
        let bits = width.map(|w| w as u32);
        Some(match (super::decl_name(decl)?.name.as_str(), bits) {
            ("str", _) => Ty::Str,
            ("string", Some(_)) => Ty::StringN(width?),
            ("bool", _) => Ty::Bool,
            ("char", _) => Ty::Char,
            ("uint", Some(bits)) => Ty::Int { signed: false, bits },
            ("int", Some(bits)) => Ty::Int { signed: true, bits },
            ("bits", Some(bits)) => Ty::Bits(bits),
            ("float", Some(exponent)) => Ty::Float { exponent, mantissa: argument(1)? as u32 },
            _ => Ty::Unknown,
        })
    }

    /// The declaration of a type that `std/types.jack` declares, and its
    /// arguments, such as its width.
    pub fn declaration_of(&self, ty: &Ty) -> Option<(DeclId, [Option<u64>; 2])> {
        let (name, first) = match ty {
            Ty::Int { signed: false, bits } => ("uint", Some(*bits as u64)),
            Ty::Int { signed: true, bits } => ("int", Some(*bits as u64)),
            Ty::Bits(bits) => ("bits", Some(*bits as u64)),
            Ty::Bool => ("bool", None),
            Ty::Char => ("char", None),
            Ty::Str => ("str", None),
            Ty::StringN(capacity) => ("string", Some(*capacity)),
            Ty::Float { exponent, .. } => ("float", Some(*exponent as u64)),
            _ => return None,
        };
        let second = if let Ty::Float { mantissa, .. } = ty { Some(*mantissa as u64) } else { None };
        Some((self.builtin_declaration(name)?, [first, second]))
    }

    /// The declaration of a built-in type for its arguments: what the functions of
    /// its body are functions of.
    pub fn declared_type(&mut self, ty: &Ty) -> Option<TypeId> {
        let (owner, args) = self.declaration_of(ty)?;
        Some(self.instantiate(owner, args.into_iter().flatten().map(|n| Const::Int(n as i128)).collect()))
    }

    /// A function of a built-in type, such as `char.is_digit`, other than its
    /// conversions.
    pub fn function_of_builtin(&mut self, ty: &Ty, name: &str) -> Option<(TypeId, DeclId)> {
        if matches!(name, "from" | "truncate") {
            return None;
        }
        let id = self.declared_type(ty)?;
        let decl = self.namespace_entry(id, name)?;
        let entry = &self.decls[decl];
        // To a program, what only the declarations use is not there.
        (entry.decl.qualifiers.public || entry.module == self.ctx.module).then_some((id, decl))
    }

    /// The type of a field of a built-in type, such as `length`.
    pub fn field_of_builtin(&mut self, ty: &Ty, name: &str) -> Option<Ty> {
        let id = self.declared_type(ty)?;
        self.members(id).into_iter().find(|m| m.name.as_deref() == Some(name)).map(|m| m.ty)
    }

    /// Whether a built-in type declares an operator of some operands.
    fn declares_operator(&self, ty: &Ty, symbol: &str, operands: usize) -> bool {
        let Some((owner, _)) = self.declaration_of(ty) else { return false };
        let set = self.namespaces[&owner].get(&format!("operator {symbol}"));
        set.is_some_and(|set| set.iter().any(|d| super::decl_fn_params(&self.decls[*d].decl).len() == operands))
    }

    /// Whether a built-in type has an operator with two operands.
    pub fn builtin_operator(&self, ty: &Ty, op: BinaryOp) -> bool {
        // The others follow from these.
        let symbol = match op {
            BinaryOp::Ne => "==",
            BinaryOp::Gt => "<",
            BinaryOp::Ge => "<=",
            _ => written(op),
        };
        self.declares_operator(ty, symbol, 2)
    }

    /// Whether a built-in type has the unary `-` or `~`.
    pub fn builtin_prefix(&self, ty: &Ty, symbol: &str) -> bool {
        self.declares_operator(ty, symbol, 1)
    }

    /// Whether a built-in type declares `from` or `truncate` of another type.
    /// None when `to` is not declared.
    pub fn declared_conversion(&mut self, to: &Ty, name: &'static str, from: &Ty) -> Option<Declared> {
        let list = self.conversions(to, name)?;
        Some(match list.iter().find(|(t, ..)| t == from) {
            Some((_, errs, _)) => Declared::Yes(errs.clone()),
            None => Declared::No,
        })
    }

    /// The declaration of that conversion.
    pub fn conversion_declared(&mut self, to: &Ty, name: &'static str, from: &Ty) -> Option<DeclId> {
        self.conversions(to, name)?.iter().find(|(t, ..)| t == from).map(|(.., id)| *id)
    }

    /// The function in Jack that computes an operator of a float, with one
    /// or two operands: none when the processor does.
    pub fn software_operator(&mut self, ty: &Ty, symbol: &str, operands: usize) -> Option<(DeclId, TypeId)> {
        if !in_software(ty) {
            return None;
        }
        let id = self.declared_type(ty)?;
        let set = self.namespace_entries(id, &format!("operator {symbol}"));
        let decl = set.into_iter().find(|d| super::decl_fn_params(&self.decls[*d].decl).len() == operands)?;
        Some((decl, id))
    }

    /// The function in Jack that converts to a float from a type: none when
    /// the processor does, or when no function is declared for it.
    pub fn software_conversion(&mut self, to: &Ty, from: &Ty) -> Option<(DeclId, TypeId)> {
        if !in_software(to) {
            return None;
        }
        let decl = self.conversions(to, "from")?.iter().find(|(t, ..)| t == from)?.2;
        if self.decls[decl].decl.qualifiers.builtin {
            return None;
        }
        Some((decl, self.declared_type(to)?))
    }

    /// None while the declarations themselves are read.
    pub fn conversions(&mut self, of: &Ty, name: &'static str) -> Option<Conversions> {
        let key = (of.clone(), name);
        if let Some(known) = self.conversions_of.get(&key) {
            return known.clone();
        }
        let id = self.declared_type(of)?;
        self.conversions_of.insert(key.clone(), None);
        let mut found = Vec::new();
        for decl in self.namespace_entries(id, name) {
            let info = self.quietly(|c| c.signature(decl, Some(id)));
            let errs = match self.fn_fails(decl) {
                Fails::Declared(errs) => Some(errs),
                _ => None,
            };
            found.extend(info.params.first().map(|p| match &p.ty {
                // Its access alone matters, not where the declaration writes it.
                Ty::Slice(p) => (Ty::slice(p.to.clone(), p.access), errs, decl),
                ty => (ty.clone(), errs, decl),
            }));
        }
        let found = Some(Rc::new(found));
        self.conversions_of.insert(key, found.clone());
        found
    }
}
