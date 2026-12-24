//! Reflection (milestone 3): what `@` gives, and the members of
//! descriptions (see "Reflection"). Every result is a comptime value.

use std::rc::Rc;

use super::expr::{Val, path_of};
use super::ty::{Access, Const, Desc, Ty, TypeId, build};
use super::{Checker, DeclId, TypeKind, decl_name, decl_params};
use crate::ast::{self, Annotation, DeclKind, Expr, ExprKind};

fn desc(d: Desc) -> Val {
    Val::Const(Ty::Unknown, Const::desc(d))
}

fn text(s: impl Into<String>) -> Val {
    Val::Const(Ty::Str, Const::Str(s.into().into_bytes()))
}

fn size(n: u64) -> Val {
    Val::Const(Ty::usize(), Const::Int(n as i128))
}

fn symbol(name: &str) -> Val {
    Val::Const(Ty::Unknown, Const::Symbol(name.into()))
}

fn list(items: Vec<Const>) -> Val {
    Val::Const(Ty::Unknown, Const::List(Rc::new(items)))
}

impl Checker<'_> {
    /// `@target`, where the target is a name, a path or a type.
    pub fn describe(&mut self, target: &Expr) -> Val {
        match &target.kind {
            ExprKind::Name(n) if n == "target" || n == "build" => {
                let val = desc(if n == "target" { Desc::Target } else { Desc::Build });
                self.is_provided(target.span, &format!("@{n}"), &val, None);
                return val;
            }
            ExprKind::Name(n) if self.is_here(n) => self.proposes_descriptions(),
            _ => {}
        }
        match self.check_expr(target, None) {
            Val::Overloaded { .. } => {
                self.error(target.span, super::overload::several(&super::flow::render(target)));
                Val::Unknown
            }
            // A function value is the function it names.
            Val::Value(super::expr::Value { ty: Ty::Function(_), .. }) | Val::Const(Ty::Function(_), _)
                if let Const::Function(decl, _) = self.quietly(|c| c.fold(target, None)) =>
            {
                desc(Desc::Function(decl))
            }
            Val::Type(t) => desc(Desc::Type(t)),
            Val::Func { decl, .. } => desc(Desc::Function(decl)),
            // A comptime variable holding a type, such as a comptime loop's.
            Val::Value(v) if v.ty == Ty::Type => desc(Desc::Type(Ty::Unknown)),
            Val::Const(Ty::Type, Const::Type(t)) => desc(Desc::Type(t)),
            Val::Value(v) => match path_of(target) {
                Some(path) => desc(Desc::Variable { name: path.last().unwrap().to_string(), ty: v.ty }),
                None => Val::Unknown,
            },
            Val::Const(ty, _) => match path_of(target) {
                Some(path) => desc(Desc::Variable { name: path.last().unwrap().to_string(), ty }),
                None => Val::Unknown,
            },
            _ => Val::Unknown,
        }
    }

    /// A member of a description: `@Status.fields`, `@read.returns`...
    pub fn describe_member(&mut self, d: &Desc, member: &ast::Ident) -> Val {
        let name = member.name.as_str();
        match d {
            Desc::Type(t) => self.describe_type_member(t, member),
            Desc::Function(id) => self.describe_function_member(*id, member),
            Desc::Variable { name: variable, ty } => match name {
                "name" => text(variable.clone()),
                "type" => desc(Desc::Type(ty.clone())),
                _ => self.no_description_member("a variable", member),
            },
            Desc::Arguments(t) => self.argument(t, member),
            Desc::Target => match name {
                "cpu" => text(super::ty::target().cpu),
                "arch" => symbol(super::ty::target().arch),
                "byte_order" => symbol("std.target.ByteOrder.little"),
                "features" => desc(Desc::Features),
                "has_float" => Val::Const(Ty::Unknown, Const::Symbol("@target.has_float".into())),
                _ => self.no_description_member("the target", member),
            },
            // A Cortex-M4 with a floating-point unit.
            Desc::Features => match name {
                "fpu" | "divide" | "atomics" | "unaligned_access" => Val::Const(Ty::Bool, Const::Bool(true)),
                _ => {
                    self.error(member.span, format!("the target has no feature {name}"));
                    Val::Unknown
                }
            },
            Desc::Build => match name {
                "checked" => Val::Const(Ty::Bool, Const::Bool(build().checked)),
                "assertions" => Val::Const(Ty::Bool, Const::Bool(build().assertions)),
                "soft_float" => Val::Const(Ty::Bool, Const::Bool(build().soft_float)),
                "comptime_limit" => Val::Const(Ty::usize(), Const::Int(build().comptime_limit as i128)),
                "options" => desc(Desc::Options),
                "has_option" => Val::Const(Ty::Unknown, Const::Symbol("@build.has_option".into())),
                _ => self.no_description_member("the build", member),
            },
            Desc::Options => match build().option(name) {
                Some(value) => {
                    let ty = match value {
                        Const::Bool(_) => Ty::Bool,
                        Const::Int(_) => Ty::IntLiteral,
                        _ => Ty::Str,
                    };
                    Val::Const(ty, value.clone())
                }
                None => {
                    let build = build();
                    let names = build.options.iter().map(|(n, _)| n.as_str());
                    let hint = super::hints::closest(name, names)
                        .map_or(String::new(), |close| format!(": did you mean `{close}`?"));
                    self.error(member.span, format!("the build defines no option {name}{hint}"));
                    Val::Unknown
                }
            },
            Desc::Record(entries) => match entries.iter().find(|(n, _, _)| *n == name) {
                Some((_, ty, value)) => Val::Const(ty.clone(), value.clone()),
                None => self.no_description_member("this description", member),
            },
        }
    }

    fn no_description_member(&mut self, what: &str, member: &ast::Ident) -> Val {
        self.error(member.span, format!("{what} has no description member {}", member.name));
        Val::Unknown
    }

    fn describe_type_member(&mut self, t: &Ty, member: &ast::Ident) -> Val {
        if t.is_unknown() {
            return Val::Unknown;
        }
        match member.name.as_str() {
            "name" => text(self.canonical(t)),
            "size" | "alignment" => match self.layout(t) {
                Some(l) => size(if member.name == "size" { l.size } else { l.align }),
                None => {
                    if let Ty::Named(id) = t
                        && self.types[*id].kind == TypeKind::Opaque
                    {
                        let shown = self.show(t);
                        self.error(member.span, format!("{shown} has no size"));
                    }
                    Val::Const(Ty::usize(), Const::Unknown)
                }
            },
            "arguments" => desc(Desc::Arguments(t.clone())),
            "generic" => match self.generic_name(t) {
                Some(name) => {
                    Val::Const(Ty::Unknown, Const::record(vec![("name", Ty::Str, Const::Str(name.into_bytes()))]))
                }
                // Written with a suffix: the generic type has no name.
                None => {
                    let shown = self.show(t);
                    self.error(member.span, format!("{shown} is written with a suffix: its generic type has no name"));
                    Val::Unknown
                }
            },
            _ => match t {
                Ty::Named(id) => self.describe_named_member(*id, member),
                _ => {
                    let shown = self.show(t);
                    self.no_description_member(&shown, member)
                }
            },
        }
    }

    /// The enum the compiler creates for the tag of a plain union: its
    /// members have the names of the union's.
    fn tag_enum(&mut self, union: TypeId) -> TypeId {
        if let Some(&id) = self.tags.get(&union) {
            return id;
        }
        let names: Vec<_> = self.members(union).into_iter().map(|m| m.name).collect();
        let id = self.types.len();
        let of = &self.types[union];
        let name = format!("{}.tag", of.name);
        let member = |name| super::MemberInfo { name, ty: Ty::Named(id), private: false };
        self.types.push(super::TypeInfo {
            name: name.clone(),
            kind: TypeKind::Enum,
            decl: None,
            module: of.module,
            args: Vec::new(),
            members: Some(names.into_iter().map(member).collect()),
            backing: None,
            elided: of.elided,
        });
        self.type_names.push(name);
        self.tags.insert(union, id);
        id
    }

    fn describe_named_member(&mut self, id: TypeId, member: &ast::Ident) -> Val {
        let kind = self.types[id].kind;
        let type_name = self.types[id].name.clone();
        let backing = self.types[id].backing.clone();
        let name = member.name.as_str();
        let type_desc = |t: Ty| Const::desc(Desc::Type(t));
        match (kind, name) {
            (TypeKind::Struct, "fields") => {
                let layout = self.type_layout(id);
                let members = self.members(id);
                let fields = members
                    .iter()
                    .enumerate()
                    .filter_map(|(i, m)| {
                        let name = m.name.clone()?;
                        let (offset, width) = match layout.fields.get(i) {
                            Some(&(o, w)) => (Const::Int(o as i128), Const::Int(w as i128)),
                            None => (Const::Unknown, Const::Unknown),
                        };
                        Some(Const::record(vec![
                            ("name", Ty::Str, Const::Str(name.into_bytes())),
                            ("type", Ty::Unknown, type_desc(m.ty.clone())),
                            ("offset", Ty::usize(), offset),
                            ("width", Ty::usize(), width),
                        ]))
                    })
                    .collect();
                if self.types[id].elided {
                    return Val::Unknown;
                }
                list(fields)
            }
            (TypeKind::Struct | TypeKind::Enum, "backing") => match backing {
                Some(b) => desc(Desc::Type(b)),
                None => {
                    self.error(member.span, format!("{type_name} has no backing type"));
                    Val::Unknown
                }
            },
            (TypeKind::Enum, "members") => {
                let values = if backing.is_some() { self.enum_values(id) } else { Vec::new() };
                let members = self.members(id);
                let items = members
                    .iter()
                    .enumerate()
                    .map(|(i, m)| {
                        let mut entries =
                            vec![("name", Ty::Str, Const::Str(m.name.clone().unwrap_or_default().into_bytes()))];
                        if let Some(b) = &backing {
                            let value = values.get(i).copied().flatten().map_or(Const::Unknown, Const::Int);
                            entries.push(("value", b.clone(), value));
                        }
                        Const::record(entries)
                    })
                    .collect();
                list(items)
            }
            (TypeKind::Union, "members") => {
                let members = self.members(id);
                let items = members
                    .iter()
                    .map(|m| {
                        Const::record(vec![
                            ("name", Ty::Str, Const::Str(m.name.clone().unwrap_or_default().into_bytes())),
                            ("type", Ty::Unknown, type_desc(m.ty.clone())),
                        ])
                    })
                    .collect();
                list(items)
            }
            // A plain union's tag is an enum the compiler creates.
            (TypeKind::Union, "tag") => match backing {
                Some(tag) => desc(Desc::Type(tag)),
                None => desc(Desc::Type(Ty::Named(self.tag_enum(id)))),
            },
            (TypeKind::Errors, "errors") => {
                let members = self.members(id);
                let items = members
                    .iter()
                    .map(|m| {
                        Const::record(vec![(
                            "name",
                            Ty::Str,
                            Const::Str(m.name.clone().unwrap_or_default().into_bytes()),
                        )])
                    })
                    .collect();
                list(items)
            }
            _ => self.no_description_member(&type_name, member),
        }
    }

    fn describe_function_member(&mut self, id: DeclId, member: &ast::Ident) -> Val {
        let decl = self.decls[id].decl.clone();
        let DeclKind::Function { name: fn_name, fails, .. } = &decl.kind else { return Val::Unknown };
        match member.name.as_str() {
            "name" => text(fn_name.name.clone()),
            // Known once the code is generated: reading it elsewhere could
            // change the code it measures (see "Stack").
            "stack_size" => {
                if !self.in_assertion {
                    self.error(member.span, "stack_size is read in assertions only");
                }
                // A generic function has one per specialization.
                let generic = self.decls[id].owner.is_some_and(|o| decl_params(&self.decls[o].decl).is_some())
                    || matches!(&decl.kind, DeclKind::Function { params, .. } if params.iter().any(|p| p.comptime));
                if generic {
                    let message = format!("{} is generic: each specialization has its own stack size", fn_name.name);
                    self.error(member.span, message);
                } else if !self.measured.iter().any(|(m, _)| *m == id) {
                    self.measured.push((id, member.span));
                }
                let size = self.stack_sizes.get(&self.plain_c_name(id)).copied();
                Val::Const(Ty::usize(), size.map_or(Const::Unknown, |n| Const::Int(n as i128)))
            }
            "returns" => {
                let info = self.signature(id, None);
                desc(Desc::Type(info.returns))
            }
            "parameters" => {
                let info = self.signature(id, None);
                let items = info
                    .params
                    .into_iter()
                    .map(|p| {
                        let (read, write) = match &p.ty {
                            Ty::Pointer(q) | Ty::Slice(q) => match q.access {
                                Access::In => (true, false),
                                Access::Out => (false, true),
                                Access::Inout => (true, true),
                                Access::ReadWrite => (false, false),
                            },
                            _ => (false, false),
                        };
                        let mode = Const::record(vec![
                            ("read", Ty::Bool, Const::Bool(read)),
                            ("write", Ty::Bool, Const::Bool(write)),
                        ]);
                        Const::record(vec![
                            ("name", Ty::Str, Const::Str(p.name.into_bytes())),
                            ("type", Ty::Unknown, Const::desc(Desc::Type(p.ty))),
                            ("mode", Ty::Unknown, mode),
                            ("is_comptime", Ty::Bool, Const::Bool(p.comptime)),
                        ])
                    })
                    .collect();
                list(items)
            }
            "errors" => match fails {
                None => list(Vec::new()),
                // An inferred set is known once bodies are analysed.
                Some(sets) if sets.is_empty() => Val::Unknown,
                Some(sets) => {
                    let ctx = self.decl_ctx(id);
                    let mut items = Vec::new();
                    for path in sets {
                        let mut e = Expr { kind: ExprKind::Name(path[0].name.clone()), span: path[0].span };
                        for segment in &path[1..] {
                            let span = e.span.to(segment.span);
                            e = Expr { kind: ExprKind::Member(Box::new(e), segment.clone()), span };
                        }
                        let saved = self.diags.len();
                        let val = self.in_ctx(ctx.clone(), |c| c.check_expr(&e, None));
                        self.diags.truncate(saved);
                        match val {
                            Val::Type(Ty::Named(set)) if self.types[set].kind == TypeKind::Errors => {
                                for m in self.members(set) {
                                    let name = m.name.unwrap_or_default().into_bytes();
                                    items.push(Const::record(vec![("name", Ty::Str, Const::Str(name))]));
                                }
                            }
                            _ => {
                                let name = path.last().unwrap().name.clone().into_bytes();
                                items.push(Const::record(vec![("name", Ty::Str, Const::Str(name))]));
                            }
                        }
                    }
                    list(items)
                }
            },
            "priority" => {
                let priority = decl.qualifiers.annotations.iter().find_map(|(a, _)| match a {
                    Annotation::Interrupt(p) => Some(p.clone()),
                    _ => None,
                });
                match priority {
                    Some(Some(e)) => {
                        let ctx = self.decl_ctx(id);
                        let value = self.in_ctx(ctx, |c| c.comptime_eval(&e, None, ""));
                        Val::Const(Ty::usize(), value)
                    }
                    Some(None) => Val::Unknown,
                    None => {
                        let name = fn_name.name.clone();
                        self.error(member.span, format!("{name} is not an interrupt handler"));
                        Val::Unknown
                    }
                }
            }
            _ => {
                let what = fn_name.name.clone();
                self.no_description_member(&what, member)
            }
        }
    }

    /// `@T.arguments.name`: a comptime argument of a type.
    fn argument(&mut self, t: &Ty, member: &ast::Ident) -> Val {
        let n = |v: u64| Const::Int(v as i128);
        let arguments: Vec<(String, Const)> = match t {
            t if t.is_unknown() => return Val::Unknown,
            Ty::Int { bits, .. } | Ty::Bits(bits) => vec![("N".into(), n(*bits as u64))],
            Ty::StringN(length) => vec![("N".into(), n(*length))],
            Ty::Float { exponent, mantissa } => {
                vec![("E".into(), n(*exponent as u64)), ("M".into(), n(*mantissa as u64))]
            }
            Ty::Array(of, length) => vec![("T".into(), Const::Type((**of).clone())), ("N".into(), n(*length))],
            Ty::Slice(p) => vec![("T".into(), Const::Type(p.to.clone()))],
            Ty::Named(id) => {
                self.refers_to_argument(member.span, *id, &member.name);
                self.types[*id].args.clone()
            }
            _ => Vec::new(),
        };
        match arguments.into_iter().find(|(name, _)| *name == member.name) {
            Some((_, Const::Type(ty))) => desc(Desc::Type(ty)),
            Some((_, value)) => Val::Const(Ty::Unknown, value),
            None => {
                let shown = self.show(t);
                self.error(member.span, format!("{shown} has no argument {}", member.name));
                Val::Unknown
            }
        }
    }

    /// A type's canonical name, as reflection gives it: aliases resolved,
    /// such as `"bits(8)"` or `"Array(10)"`.
    pub fn canonical(&self, t: &Ty) -> String {
        match t {
            Ty::Int { signed, bits } => format!("{}({bits})", if *signed { "int" } else { "uint" }),
            Ty::Bits(n) => format!("bits({n})"),
            Ty::Float { exponent, mantissa } => format!("float({exponent}, {mantissa})"),
            Ty::StringN(n) => format!("string({n})"),
            Ty::Pointer(p) | Ty::Slice(p) => {
                let mode = match p.access {
                    Access::In => "in ",
                    Access::Out => "out ",
                    Access::Inout => "inout ",
                    Access::ReadWrite => "",
                };
                let volatile = if p.volatile { "volatile " } else { "" };
                let shared = if p.shared { "shared " } else { "" };
                let suffix = if matches!(t, Ty::Pointer(_)) { "*" } else { "[]" };
                format!("{mode}{volatile}{shared}{}{suffix}", self.canonical(&p.to))
            }
            Ty::Array(of, n) => format!("{}[{n}]", self.canonical(of)),
            Ty::Function(sig) => {
                let params: Vec<String> = sig.params.iter().map(|p| self.canonical(p)).collect();
                let fails = if sig.fails.is_some() {
                    self.show(t).rsplit(" fails ").next().map(|e| format!(" fails {e}"))
                } else {
                    None
                };
                format!("fn {}({}){}", self.canonical(&sig.returns), params.join(", "), fails.unwrap_or_default())
            }
            Ty::Named(id) => {
                let info = &self.types[*id];
                let Some(decl) = info.decl else { return info.name.clone() };
                let base = decl_name(&self.decls[decl].decl).map(|n| n.name.clone()).unwrap_or_default();
                if info.args.is_empty() {
                    return base;
                }
                let args: Vec<String> = info
                    .args
                    .iter()
                    .map(|(param, value)| match value {
                        Const::Type(t) => self.canonical(t),
                        Const::Int(n) => n.to_string(),
                        Const::Bool(b) => b.to_string(),
                        Const::Str(s) => format!("{:?}", String::from_utf8_lossy(s)),
                        _ => param.clone(),
                    })
                    .collect();
                format!("{base}({})", args.join(", "))
            }
            _ => self.show(t),
        }
    }

    /// The name of the generic type a type specializes; a type that is not
    /// generic is its own generic.
    fn generic_name(&self, t: &Ty) -> Option<String> {
        Some(match t {
            Ty::Int { signed: true, .. } => "int".into(),
            Ty::Int { signed: false, .. } => "uint".into(),
            Ty::Bits(_) => "bits".into(),
            Ty::Float { .. } => "float".into(),
            Ty::StringN(_) => "string".into(),
            Ty::Pointer(_) | Ty::Slice(_) | Ty::Array(..) => return None,
            Ty::Named(id) => {
                let decl = self.types[*id].decl?;
                match decl_params(&self.decls[decl].decl) {
                    Some(_) => decl_name(&self.decls[decl].decl)?.name.clone(),
                    None => self.canonical(t),
                }
            }
            _ => self.canonical(t),
        })
    }
}
