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

/// The arguments of comptime parameters, by name and in order; a type is a
/// `Const::Type`.
pub type ComptimeArgs = [(String, Const)];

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
                TypeSuffix::Array(length) => {
                    // What it names is declared, and is a value.
                    let size = self.value_of(length, Some(&Ty::usize())).ty;
                    if !size.is_unknown() && !size.is_integer() && size != Ty::Type {
                        let shown = self.show(&size);
                        self.error(length.span, format!("an array's size is an integer, not {shown}"));
                        return Ty::Unknown;
                    }
                    match self.comptime_eval(length, Some(&Ty::usize()), "array size must be known at compile time") {
                        Const::Int(n) if n >= 0 => {
                            self.check_array_element(&ty, t.span);
                            Ty::Array(Rc::new(ty), n as u64)
                        }
                        Const::Type(_) | Const::Bool(_) | Const::Str(_) | Const::Float(_) | Const::Int(_) => {
                            self.error(
                                length.span,
                                if matches!(size, Ty::Type) {
                                    "an array's size is an integer, not a type"
                                } else {
                                    "an array's size is not negative"
                                },
                            );
                            Ty::Unknown
                        }
                        _ => Ty::Unknown,
                    }
                }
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
            TypeBase::Function { returns, parameters, fails } => {
                let returns = self.resolve_type(returns);
                let params = parameters.iter().map(|p| self.resolve_type(p)).collect();
                let fails = fails.as_ref().map(|path| self.named_errors(path));
                Ty::Function(Rc::new(Signature { params, returns, fails }))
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
            super::expr::Val::Unknown | super::expr::Val::Module(ModRef::Unknown) => Ty::Unknown,
            super::expr::Val::Generic(decl) => {
                let message = self.arguments_meant(decl, 0).unwrap_or_default();
                self.error(e.span, message);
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
                let shown = super::flow::render(e);
                let message = match &e.kind {
                    ExprKind::Name(n) if matches!(n.as_str(), "int" | "uint") => {
                        let short = &n[..n.len() - 2];
                        format!("{n} takes a width, as in `{n}(32)`, or `{short}32` for short")
                    }
                    ExprKind::Name(n) if n == "float" => {
                        "float takes its format; `f32` and `f64` are the usual ones".into()
                    }
                    ExprKind::Name(n) if n == "string" => {
                        "string takes a capacity, as in `string(16)`; text that does not change is a `str`".into()
                    }
                    ExprKind::Name(n) if n == "bits" => "bits takes a width, as in `bits(8)`, or `b8` for short".into(),
                    _ => format!("{shown} is not a type"),
                };
                self.error(e.span, message);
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

    pub fn show_const(&self, c: &Const, param: &str) -> String {
        match c {
            Const::Int(n) => n.to_string(),
            Const::Bool(b) => b.to_string(),
            Const::Type(t) => self.show(t),
            Const::Str(s) => format!("{:?}", String::from_utf8_lossy(s)),
            Const::Function(id, _) => decl_name(&self.decls[*id].decl).map_or(param.to_string(), |n| n.name.clone()),
            _ => param.to_string(),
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
    /// The types that depend on its own comptime parameters are left open.
    pub fn signature(&mut self, id: DeclId, instance: Option<TypeId>) -> FnInfo {
        self.resolve_signature(id, instance, &[])
    }

    /// The signature of a specialization: with these arguments for its
    /// first comptime parameters, by name. A parameter's type can use the
    /// comptime parameters before it, as in
    /// `u32 sum(comptime usize N, in u32[N]* values)`.
    ///
    /// Without reporting: `specialized_signature` reports at the call what
    /// these arguments make wrong.
    pub fn signature_of(&mut self, id: DeclId, instance: Option<TypeId>, args: &ComptimeArgs) -> FnInfo {
        let start = self.diags.len();
        let info = self.resolve_signature(id, instance, args);
        self.diags.truncate(start);
        info
    }

    pub fn resolve_signature(&mut self, id: DeclId, instance: Option<TypeId>, args: &ComptimeArgs) -> FnInfo {
        let ctx = match instance {
            Some(instance) => self.instance_ctx(instance),
            None => self.decl_ctx(id),
        };
        let decl = self.decls[id].decl.clone();
        let DeclKind::Function { returns, params, .. } = &decl.kind else {
            return FnInfo { params: Vec::new(), returns: Ty::Unknown };
        };
        if !self.starts_resolving(id) {
            return FnInfo { params: Vec::new(), returns: Ty::Unknown };
        }
        let info = self.in_ctx(ctx, |c| {
            c.ctx.scopes.push(HashMap::new());
            let mut infos = Vec::new();
            for (i, param) in params.iter().enumerate() {
                let type_param = is_type_param(param);
                let name = &param.name.name;
                let ty = if type_param {
                    Ty::Type
                } else {
                    let start = c.diags.len();
                    let ty = c.resolve_type(&param.ty);
                    c.declared_later(start, &params[i + 1..]);
                    ty
                };
                if param.comptime {
                    let binding = c.param_binding(name, &ty, type_param, args);
                    c.ctx.scopes.last_mut().unwrap().insert(name.clone(), binding);
                }
                infos.push(ParamInfo { name: param.name.name.clone(), ty, comptime: param.comptime, type_param });
            }
            let returns = c.resolve_type(returns);
            FnInfo { params: infos, returns }
        });
        self.resolving.pop();
        info
    }

    /// What a comptime parameter is in the code of a specialization; without
    /// an argument, it stays open.
    pub fn param_binding(&self, name: &str, ty: &Ty, type_param: bool, args: &ComptimeArgs) -> Binding {
        let value = args.iter().find(|(n, _)| n == name).map_or(Const::Unknown, |(_, value)| value.clone());
        match value {
            Const::Type(t) if type_param => Binding::TypeParam(t),
            _ if type_param => Binding::TypeParam(Ty::Param(name.into())),
            value => Binding::ConstParam(ty.clone(), value),
        }
    }

    /// Says why a parameter's type cannot name a comptime parameter that
    /// comes after it.
    fn declared_later(&mut self, start: usize, later: &[ast::Param]) {
        for param in later.iter().filter(|p| p.comptime) {
            let name = &param.name.name;
            let undeclared = format!("`{name}` is not declared");
            for diag in self.diags[start..].iter_mut().filter(|d| d.undeclared && d.message.starts_with(&undeclared)) {
                diag.message =
                    format!("{name} is declared after this: put it before the parameters whose type uses it");
                diag.undeclared = false;
            }
        }
    }

    /// The comptime arguments of a call, and the signature they give. The
    /// first `skip` parameters are the receiver.
    pub fn bind_arguments(
        &mut self,
        id: DeclId,
        instance: Option<TypeId>,
        skip: usize,
        args: &[Expr],
    ) -> (Vec<(String, Const)>, FnInfo) {
        let mut bound = Vec::new();
        let mut info = self.signature(id, instance);
        for (i, arg) in args.iter().enumerate() {
            let Some(param) = info.params.get(i + skip).filter(|p| p.comptime).cloned() else { continue };
            let value = match param.type_param {
                true => match self.val_of(arg) {
                    super::expr::Val::Type(t) => Const::Type(t),
                    _ => Const::Unknown,
                },
                false => self.comptime_eval(arg, Some(&param.ty), ""),
            };
            bound.push((param.name, value));
            info = self.signature_of(id, instance, &bound);
        }
        (bound, info)
    }

    /// Whether a type is known, in generic code: it does not depend on an
    /// open comptime parameter.
    pub fn is_concrete(&self, t: &Ty) -> bool {
        match t {
            Ty::Unknown | Ty::Param(_) => false,
            Ty::Pointer(p) | Ty::Slice(p) => self.is_concrete(&p.to),
            Ty::Array(of, _) => self.is_concrete(of),
            Ty::Function(sig) => sig.params.iter().all(|p| self.is_concrete(p)) && self.is_concrete(&sig.returns),
            Ty::Named(id) => self.types[*id].args.iter().all(|(_, a)| self.is_known(a)),
            _ => true,
        }
    }

    /// Whether a comptime argument is known.
    pub fn is_known(&self, value: &Const) -> bool {
        match value {
            Const::Type(t) => self.is_concrete(t),
            Const::Unknown => false,
            _ => true,
        }
    }

    /// Whether two types are the same, or can be for some arguments of the
    /// comptime parameters left open: `Pair(T)` and `Pair(u8)`.
    pub fn can_be_same(&self, a: &Ty, b: &Ty) -> bool {
        if same(a, b) {
            return true;
        }
        match (a, b) {
            (Ty::Named(x), Ty::Named(y)) => {
                let (x, y) = (&self.types[*x], &self.types[*y]);
                x.decl.is_some()
                    && x.decl == y.decl
                    && x.args.iter().zip(&y.args).all(|((_, x), (_, y))| match (x, y) {
                        (Const::Unknown, _) | (_, Const::Unknown) => true,
                        (Const::Type(x), Const::Type(y)) => self.can_be_same(x, y),
                        _ => x == y,
                    })
            }
            (Ty::Pointer(p), Ty::Pointer(q)) | (Ty::Slice(p), Ty::Slice(q)) => {
                p.access.writes() == q.access.writes()
                    && p.volatile == q.volatile
                    && p.shared == q.shared
                    && self.can_be_same(&p.to, &q.to)
            }
            (Ty::Array(x, n), Ty::Array(y, m)) => n == m && self.can_be_same(x, y),
            _ => false,
        }
    }

    /// Starts resolving the types a declaration names; false, after
    /// reporting it, when they lead back to the declaration.
    pub fn starts_resolving(&mut self, id: DeclId) -> bool {
        if self.resolving.contains(&id) {
            if let Some(name) = decl_name(&self.decls[id].decl).cloned() {
                self.error(name.span, format!("the type of {} names {} itself", name.name, name.name));
            }
            return false;
        }
        self.resolving.push(id);
        true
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

    /// The item a module path names, from a module: `drivers.uart.send`.
    pub fn module_item(&self, module: ModRef, name: &str) -> Option<Item> {
        match module {
            ModRef::Known(m) => self.items[m].get(name).copied(),
            ModRef::Std | ModRef::StdC | ModRef::Unknown => None,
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
            ("float", Some(e), Some(m)) if !super::soft::is_format(e, m) => {
                self.error(span, "a float has 2 to 11 exponent bits and 1 to 52 mantissa bits");
                Ty::Unknown
            }
            ("float", Some(e), Some(m)) => {
                let (exponent, mantissa) = (e as u32, m as u32);
                if !super::ty::has_format(exponent, mantissa) && !super::ty::build().soft_float {
                    let message = format!(
                        "the target has no float({e}, {m}): only software can compute it, which the build enables \
                         with --soft-float"
                    );
                    self.error(span, message);
                    return Ty::Unknown;
                }
                Ty::Float { exponent, mantissa }
            }
            ("string", Some(n), _) => Ty::StringN(n),
            _ if args.contains(&Const::Unknown) => Ty::Unknown,
            _ => {
                let takes = match name {
                    "string" => "a capacity in bytes, as in `string(16)`",
                    "float" => "the bits of its exponent and of its mantissa, as in `float(8, 23)`",
                    _ => "a width in bits, as in `bits(12)` or `uint(32)`",
                };
                self.error(span, format!("{name} takes {takes}"));
                Ty::Unknown
            }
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
                && match (&f.fails, &g.fails) {
                    (Some(a), Some(b)) => a.within(b) && b.within(a),
                    (None, None) => true,
                    _ => false,
                }
        }
        _ => a == b,
    }
}
