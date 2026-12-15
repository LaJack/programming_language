//! Resolving types: names, specializations, members, signatures, and the
//! small part of compile-time evaluation that types need before the
//! interpreter (milestone 4): integer arithmetic on literals and constants.

use std::collections::HashMap;
use std::rc::Rc;

use super::ty::{Access, Const, Pointer, Signature, Ty, TypeId};
use super::{
    Binding, Checker, Ctx, DeclId, Item, MemberInfo, ModRef, TypeInfo, TypeKind, decl_name, decl_params, is_type_param,
};
use crate::ast::{self, DeclKind, Expr, ExprKind, TypeBase, TypeQualifier, TypeSuffix};

/// A function's signature, as its callers see it.
#[derive(Clone, Debug)]
pub struct FnInfo {
    pub params: Vec<ParamInfo>,
    pub returns: Ty,
}

#[derive(Clone, Debug)]
pub struct ParamInfo {
    pub name: String,
    pub ty: Ty,
    pub comptime: bool,
    /// `comptime type T`: the argument is a type, bound to the name.
    pub type_param: bool,
}

/// Parses an integer literal as written: decimal, `0x` or `0b`, with `_`.
pub fn int_value(text: &str) -> Option<i128> {
    let digits: String = text.chars().filter(|&c| c != '_').collect();
    if let Some(hex) = digits.strip_prefix("0x").or_else(|| digits.strip_prefix("0X")) {
        i128::from_str_radix(hex, 16).ok()
    } else if let Some(bin) = digits.strip_prefix("0b").or_else(|| digits.strip_prefix("0B")) {
        i128::from_str_radix(bin, 2).ok()
    } else {
        digits.parse().ok()
    }
}

impl Checker<'_> {
    // -------------------------------------------------------------- types

    pub fn resolve_type(&mut self, t: &ast::Type) -> Ty {
        let mut ty = self.resolve_base(&t.base, t.span);
        let last_reference = t.suffixes.iter().rposition(|s| matches!(s, TypeSuffix::Pointer | TypeSuffix::Slice));
        for (i, suffix) in t.suffixes.iter().enumerate() {
            let qualifiers: &[TypeQualifier] = if Some(i) == last_reference { &t.qualifiers } else { &[] };
            ty = match suffix {
                TypeSuffix::Pointer => Ty::Pointer(Rc::new(pointer(qualifiers, ty))),
                TypeSuffix::Slice => Ty::Slice(Rc::new(pointer(qualifiers, ty))),
                TypeSuffix::Array(length) => match self.const_eval(length) {
                    Const::Int(n) if n >= 0 => {
                        self.check_array_element(&ty, t.span);
                        Ty::Array(Rc::new(ty), n as u64)
                    }
                    _ => Ty::Unknown,
                },
            };
        }
        ty
    }

    fn resolve_base(&mut self, base: &TypeBase, span: crate::source::Span) -> Ty {
        match base {
            TypeBase::Void => Ty::Void,
            TypeBase::Never => Ty::Never,
            TypeBase::Type => Ty::Type,
            TypeBase::Paren(inner) => self.resolve_type(inner),
            TypeBase::Description(e) => self.type_of_expr(e),
            TypeBase::Function { returns, parameters } => {
                let returns = self.resolve_type(returns);
                let params = parameters.iter().map(|p| self.resolve_type(p)).collect();
                Ty::Function(Rc::new(Signature { params, returns }))
            }
            TypeBase::Named { path, arguments } => {
                let mut e = Expr { kind: ExprKind::Name(path[0].name.clone()), span: path[0].span };
                for segment in &path[1..] {
                    let span = e.span.to(segment.span);
                    e = Expr { kind: ExprKind::Member(Box::new(e), segment.clone()), span };
                }
                if let Some(arguments) = arguments {
                    e = Expr { kind: ExprKind::Call(Box::new(e), arguments.clone()), span };
                }
                self.type_of_expr(&e)
            }
        }
    }

    /// The type an expression denotes, where a type is expected.
    pub fn type_of_expr(&mut self, e: &Expr) -> Ty {
        match self.check_expr(e, None) {
            super::expr::Val::Type(ty) => ty,
            super::expr::Val::Unknown | super::expr::Val::Module(_) => Ty::Unknown,
            super::expr::Val::Generic(decl) => {
                let name = decl_name(&self.decls[decl].decl).map(|n| n.name.clone()).unwrap_or_default();
                self.error(e.span, format!("{name} takes comptime arguments"));
                Ty::Unknown
            }
            super::expr::Val::Value(v) if v.ty.is_unknown() => Ty::Unknown,
            // A type description stands where a type is expected.
            super::expr::Val::Const(_, Const::Desc(d)) if matches!(*d, super::ty::Desc::Type(_)) => {
                let super::ty::Desc::Type(t) = &*d else { unreachable!() };
                t.clone()
            }
            super::expr::Val::Const(_, Const::Unknown) => Ty::Unknown,
            _ => {
                self.error(e.span, "not a type");
                Ty::Unknown
            }
        }
    }

    /// A type declaration's specialization for these comptime arguments.
    pub fn instantiate(&mut self, decl: DeclId, args: Vec<Const>) -> TypeId {
        if let Some(&id) = self.instances.get(&(decl, args.clone())) {
            return id;
        }
        let entry = &self.decls[decl];
        let module = entry.module;
        let base_name = decl_name(&entry.decl).map(|n| n.name.clone()).unwrap_or_default();
        let kind = match &entry.decl.kind {
            DeclKind::Struct { members: None, .. } => TypeKind::Opaque,
            DeclKind::Struct { .. } => TypeKind::Struct,
            DeclKind::Union { .. } => TypeKind::Union,
            DeclKind::Enum { .. } => TypeKind::Enum,
            _ => TypeKind::Errors,
        };
        let params: Vec<String> =
            decl_params(&entry.decl).map(|ps| ps.iter().map(|p| p.name.name.clone()).collect()).unwrap_or_default();
        let id = self.types.len();
        let name = if params.is_empty() {
            base_name
        } else {
            let shown: Vec<String> = args.iter().zip(&params).map(|(a, p)| self.show_const(a, p)).collect();
            format!("{base_name}({})", shown.join(", "))
        };
        self.types.push(TypeInfo {
            name: name.clone(),
            kind,
            decl: Some(decl),
            module,
            args: params.into_iter().zip(args.iter().cloned()).collect(),
            members: None,
            backing: None,
            elided: match &self.decls[decl].decl.kind {
                DeclKind::Struct { members: Some(members), .. } | DeclKind::Union { members, .. } => {
                    members.iter().any(|m| matches!(m, ast::Member::Elided(_)))
                }
                _ => false,
            },
        });
        self.type_names.push(name);
        self.instances.insert((decl, args), id);
        let backing = match &self.decls[decl].decl.kind {
            DeclKind::Struct { backing, .. } => backing.clone(),
            DeclKind::Union { tag, .. } => tag.clone(),
            DeclKind::Enum { backing, .. } => backing.clone(),
            _ => None,
        };
        if let Some(backing) = backing {
            let ctx = self.instance_ctx(id);
            let ty = self.in_ctx(ctx, |c| c.resolve_type(&backing));
            self.types[id].backing = Some(ty);
        }
        id
    }

    fn show_const(&self, c: &Const, param: &str) -> String {
        match c {
            Const::Int(n) => n.to_string(),
            Const::Bool(b) => b.to_string(),
            Const::Type(t) => self.show(t),
            Const::Str(s) => format!("{:?}", String::from_utf8_lossy(s)),
            Const::Desc(_) | Const::List(_) | Const::Unknown => param.to_string(),
        }
    }

    /// Inside a generic type's body, its bare name: the specialization by
    /// its own parameters.
    pub fn current_specialization(&mut self, decl: DeclId) -> TypeId {
        let args =
            match decl_params(&self.decls[decl].decl) {
                Some(params) => params
                    .iter()
                    .map(|p| {
                        if is_type_param(p) {
                            Const::Type(Ty::Param(p.name.name.clone().into()))
                        } else {
                            Const::Unknown
                        }
                    })
                    .collect(),
                None => Vec::new(),
            };
        self.instantiate(decl, args)
    }

    /// The context of a specialization: its module, with its comptime
    /// arguments bound to their parameters.
    pub fn instance_ctx(&mut self, id: TypeId) -> Ctx {
        let info = &self.types[id];
        let module = info.module;
        let decl = info.decl;
        let args = info.args.clone();
        let mut scope = HashMap::new();
        if let Some(decl) = decl
            && let Some(params) = decl_params(&self.decls[decl].decl).cloned()
        {
            for (param, (_, value)) in params.iter().zip(args) {
                let binding = if is_type_param(param) {
                    Binding::TypeParam(match value {
                        Const::Type(t) => t,
                        _ => Ty::Unknown,
                    })
                } else {
                    let ty = self.in_ctx(Ctx { module, ..Ctx::default() }, |c| c.resolve_type(&param.ty));
                    Binding::ConstParam(ty, value)
                };
                scope.insert(param.name.name.clone(), binding);
            }
        }
        Ctx { module, scopes: vec![scope], owner: decl.map(|d| (d, id)), ..Ctx::default() }
    }

    /// A named type's members, resolved on first use.
    pub fn members(&mut self, id: TypeId) -> Vec<MemberInfo> {
        if let Some(members) = &self.types[id].members {
            return members.clone();
        }
        self.types[id].members = Some(Vec::new());
        let Some(decl) = self.types[id].decl else { return Vec::new() };
        let ast_decl = self.decls[decl].decl.clone();
        let ctx = self.instance_ctx(id);
        let members = self.in_ctx(ctx, |c| match &ast_decl.kind {
            DeclKind::Struct { members: Some(members), .. } | DeclKind::Union { members, .. } => members
                .iter()
                .filter_map(|m| match m {
                    ast::Member::Field { private, ty, name, .. } => Some(MemberInfo {
                        name: name.as_ref().map(|n| n.name.clone()),
                        ty: c.resolve_type(ty),
                        private: *private,
                    }),
                    _ => None,
                })
                .collect(),
            DeclKind::Enum { members, .. } => members
                .iter()
                .map(|m| MemberInfo { name: Some(m.name.name.clone()), ty: Ty::Named(id), private: false })
                .collect(),
            DeclKind::Errors { members, .. } => members
                .iter()
                .map(|m| MemberInfo { name: Some(m.name.clone()), ty: Ty::Named(id), private: false })
                .collect(),
            _ => Vec::new(),
        });
        self.types[id].members = Some(members.clone());
        members
    }

    /// The declarations of a type's body, by name.
    pub fn namespace_entry(&self, id: TypeId, name: &str) -> Option<DeclId> {
        let decl = self.types[id].decl?;
        self.namespaces.get(&decl)?.get(name).copied()
    }

    /// A function's signature; for a function in a generic type's body,
    /// as seen from one specialization.
    pub fn signature(&mut self, id: DeclId, instance: Option<TypeId>) -> FnInfo {
        let ctx = match instance {
            Some(instance) => self.instance_ctx(instance),
            None => self.decl_ctx(id),
        };
        let decl = self.decls[id].decl.clone();
        let DeclKind::Function { returns, params, .. } = &decl.kind else {
            return FnInfo { params: Vec::new(), returns: Ty::Unknown };
        };
        self.in_ctx(ctx, |c| {
            c.ctx.scopes.push(HashMap::new());
            let mut infos = Vec::new();
            for param in params {
                let type_param = is_type_param(param);
                let ty = if type_param {
                    let t = Ty::Param(param.name.name.clone().into());
                    c.ctx.scopes.last_mut().unwrap().insert(param.name.name.clone(), Binding::TypeParam(t));
                    Ty::Type
                } else {
                    c.resolve_type(&param.ty)
                };
                infos.push(ParamInfo { name: param.name.name.clone(), ty, comptime: param.comptime, type_param });
            }
            let returns = c.resolve_type(returns);
            FnInfo { params: infos, returns }
        })
    }

    /// The declared type of a global, or of a comptime constant in a type.
    pub fn global_type(&mut self, id: DeclId) -> Ty {
        match self.global_types.get(&id) {
            Some(Some(ty)) => return ty.clone(),
            Some(None) => return Ty::Unknown,
            None => {}
        }
        self.global_types.insert(id, None);
        let DeclKind::Var { ty, .. } = &self.decls[id].decl.kind.clone() else { return Ty::Unknown };
        let ctx = self.decl_ctx(id);
        let resolved = self.in_ctx(ctx, |c| c.resolve_type(ty));
        self.global_types.insert(id, Some(resolved.clone()));
        resolved
    }

    // ---------------------------------------------------- comptime values

    /// Evaluates what milestone 2 can: integer literals, comptime constants
    /// and parameters, integer arithmetic, and types.
    pub fn const_eval(&mut self, e: &Expr) -> Const {
        match &e.kind {
            ExprKind::Int(text) => int_value(text).map_or(Const::Unknown, Const::Int),
            ExprKind::Bool(b) => Const::Bool(*b),
            ExprKind::Str(s) => Const::Str(s.clone()),
            ExprKind::Paren(inner) => self.const_eval(inner),
            ExprKind::Unary(ast::UnaryOp::Negate, inner) => match self.const_eval(inner) {
                Const::Int(n) => Const::Int(-n),
                _ => Const::Unknown,
            },
            ExprKind::Unary(ast::UnaryOp::Not, inner) => match self.const_eval(inner) {
                Const::Bool(b) => Const::Bool(!b),
                _ => Const::Unknown,
            },
            ExprKind::Binary(op, l, r) => {
                use ast::BinaryOp::*;
                let (a, b) = (self.const_eval(l), self.const_eval(r));
                if let (Const::Bool(a), Const::Bool(b)) = (&a, &b) {
                    return match op {
                        And => Const::Bool(*a && *b),
                        Or => Const::Bool(*a || *b),
                        Eq => Const::Bool(a == b),
                        Ne => Const::Bool(a != b),
                        _ => Const::Unknown,
                    };
                }
                if let (Const::Str(a), Const::Str(b), Eq | Ne) = (&a, &b, op) {
                    return Const::Bool((a == b) == (*op == Eq));
                }
                let (Const::Int(a), Const::Int(b)) = (a, b) else {
                    return Const::Unknown;
                };
                let compare = |c: bool| Some(Const::Bool(c));
                let value = match op {
                    Eq => compare(a == b),
                    Ne => compare(a != b),
                    Lt => compare(a < b),
                    Le => compare(a <= b),
                    Gt => compare(a > b),
                    Ge => compare(a >= b),
                    _ => None,
                };
                if let Some(value) = value {
                    return value;
                }
                // Wrapping needs the operands' type: the interpreter's job
                // (milestone 4).
                let value = match op {
                    Add => a.checked_add(b),
                    Sub => a.checked_sub(b),
                    Mul => a.checked_mul(b),
                    Div if b != 0 => Some(a / b),
                    Rem if b != 0 => Some(a % b),
                    Shl if (0..64).contains(&b) => a.checked_mul(1 << b),
                    Shr if (0..64).contains(&b) => Some(a >> b),
                    _ => None,
                };
                value.map_or(Const::Unknown, Const::Int)
            }
            ExprKind::Name(name) => {
                if let Some(binding) = self.lookup_binding(name).cloned() {
                    return match binding {
                        Binding::ConstParam(_, value) => value,
                        Binding::Local { value: Some(value), .. } => value,
                        Binding::TypeParam(t) => Const::Type(t),
                        Binding::Local { .. } => Const::Unknown,
                    };
                }
                match self.lookup_item(self.ctx.module, name) {
                    Some(Item::Decl(id)) => self.global_value(id),
                    _ => self.const_type(e),
                }
            }
            _ => self.const_type(e),
        }
    }

    /// An expression as a comptime value, when checking it gives one: a
    /// type, a description, a constant named on a type.
    fn const_type(&mut self, e: &Expr) -> Const {
        let saved = self.diags.len();
        let value = match self.check_expr(e, None) {
            super::expr::Val::Type(ty) => Const::Type(ty),
            super::expr::Val::Const(_, value) => value,
            _ => Const::Unknown,
        };
        self.diags.truncate(saved);
        value
    }

    /// The value of a comptime constant or an immutable global, when its
    /// initializer can be evaluated now.
    fn global_value(&mut self, id: DeclId) -> Const {
        let decl = self.decls[id].decl.clone();
        let DeclKind::Var { init: Some(init), .. } = &decl.kind else { return Const::Unknown };
        if decl.qualifiers.mutable || decl.qualifiers.shared || decl.qualifiers.external.is_some() {
            return Const::Unknown;
        }
        let ctx = self.decl_ctx(id);
        self.in_ctx(ctx, |c| c.const_eval(init))
    }

    /// The item a module path names, from a module: `drivers.uart.send`.
    pub fn module_item(&self, module: ModRef, name: &str) -> Option<Item> {
        match module {
            ModRef::Known(m) => self.items[m].get(name).copied(),
            ModRef::StdC | ModRef::Unknown => None,
        }
    }

    /// A built-in generic type with its arguments: `int(32)`, `bits(4)`.
    pub fn builtin_generic(&mut self, name: &str, args: &[Const], span: crate::source::Span) -> Ty {
        let int = |i: usize| match args.get(i) {
            Some(Const::Int(n)) if *n >= 0 => Some(*n as u64),
            _ => None,
        };
        match (name, int(0), int(1)) {
            ("int" | "uint", Some(bits), _) => {
                if !matches!(bits, 8 | 16 | 32 | 64) {
                    self.error(span, "integer width must be 8, 16, 32 or 64");
                    return Ty::Unknown;
                }
                Ty::Int { signed: name == "int", bits: bits as u32 }
            }
            ("bits", Some(bits), _) if (1..=64).contains(&bits) => Ty::Bits(bits as u32),
            ("bits", Some(_), _) => {
                self.error(span, "a bits width is from 1 to 64");
                Ty::Unknown
            }
            ("float", Some(e), Some(m)) => Ty::Float { exponent: e as u32, mantissa: m as u32 },
            ("string", Some(n), _) => Ty::StringN(n),
            _ => Ty::Unknown,
        }
    }
}

/// Qualifiers written on a type in an expression, such as
/// `volatile Gpio*`: they apply to its pointer or slice.
pub fn qualify(qualifiers: &[TypeQualifier], t: Ty) -> Ty {
    match t {
        Ty::Pointer(p) => Ty::Pointer(Rc::new(pointer(qualifiers, p.to.clone()))),
        Ty::Slice(p) => Ty::Slice(Rc::new(pointer(qualifiers, p.to.clone()))),
        other => other,
    }
}

fn pointer(qualifiers: &[TypeQualifier], to: Ty) -> Pointer {
    let mut p = Pointer { access: Access::ReadWrite, has_mode: false, volatile: false, shared: false, to };
    for q in qualifiers {
        match q {
            TypeQualifier::In => (p.access, p.has_mode) = (Access::In, true),
            TypeQualifier::Out => (p.access, p.has_mode) = (Access::Out, true),
            TypeQualifier::Inout => (p.access, p.has_mode) = (Access::Inout, true),
            TypeQualifier::Volatile => p.volatile = true,
            TypeQualifier::Shared => p.shared = true,
        }
    }
    p
}

/// Whether two types are the same, where a pointer's mode only says how a
/// parameter is used: `inout T*` and `T*` point the same way.
pub fn same(a: &Ty, b: &Ty) -> bool {
    if a.is_unknown() || b.is_unknown() {
        return true;
    }
    match (a, b) {
        (Ty::Pointer(p), Ty::Pointer(q)) | (Ty::Slice(p), Ty::Slice(q)) => {
            p.access.writes() == q.access.writes()
                && p.volatile == q.volatile
                && p.shared == q.shared
                && same(&p.to, &q.to)
        }
        (Ty::Array(x, n), Ty::Array(y, m)) => n == m && same(x, y),
        (Ty::Function(f), Ty::Function(g)) => {
            f.params.len() == g.params.len()
                && f.params.iter().zip(&g.params).all(|(x, y)| same(x, y))
                && same(&f.returns, &g.returns)
        }
        _ => a == b,
    }
}

/// Substitutes comptime type parameters in a type.
pub fn substitute(t: &Ty, bound: &HashMap<String, Ty>) -> Ty {
    match t {
        Ty::Param(name) => bound.get(name.as_ref()).cloned().unwrap_or_else(|| t.clone()),
        Ty::Pointer(p) => Ty::Pointer(Rc::new(Pointer { to: substitute(&p.to, bound), ..(**p).clone() })),
        Ty::Slice(p) => Ty::Slice(Rc::new(Pointer { to: substitute(&p.to, bound), ..(**p).clone() })),
        Ty::Array(of, n) => Ty::Array(Rc::new(substitute(of, bound)), *n),
        _ => t.clone(),
    }
}
