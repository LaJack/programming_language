//! What can be written at a place, for an editor: the text checked has `HERE`
//! there, in place of a name. Where the checker meets it, each name that could
//! be there is checked in its place, and kept unless it is an error: so what is
//! private, or has no receiver, is not proposed.

use std::collections::{BTreeMap, BTreeSet};

use super::expr::{AARCH64, ARCH, Builtin, Val};
use super::index::Place;
use super::operators::operator_symbol;
use super::ty::{self, Const, Desc, Ty};
use super::{Checker, Ctx, DeclId, Item, ModRef, TypeKind};
use crate::ast::{Annotation, DeclKind, Expr, ExprKind, Ident};
use crate::names::{Proposal, Proposed, Signature};
use crate::source::Span;

/// The name that stands for the one being typed.
pub const HERE: &str = "jackc_completes_here";

/// The members of descriptions, such as `@T.size`: those that a description
/// does not have are errors.
const DESCRIPTIONS: &[&str] = &[
    "alignment",
    "arch",
    "arguments",
    "assertions",
    "backing",
    "byte_order",
    "checked",
    "comptime_limit",
    "cpu",
    "errors",
    "features",
    "fields",
    "generic",
    "has_float",
    "has_option",
    "is_comptime",
    "members",
    "mode",
    "name",
    "offset",
    "options",
    "parameters",
    "priority",
    "read",
    "returns",
    "size",
    "soft_float",
    "stack_size",
    "tag",
    "type",
    "value",
    "width",
    "write",
];
const FEATURES: &[&str] = &["atomics", "divide", "fpu", "unaligned_access"];

const BUILTIN_TYPES: &[&str] = &[
    "bool", "char", "str", "u8", "u16", "u32", "u64", "usize", "i8", "i16", "i32", "i64", "b1", "b2", "b4", "b8",
    "b16", "b32", "b64", "f16", "f32", "f64",
];
const C_TYPES: &[&str] = &[
    "schar",
    "uchar",
    "short",
    "ushort",
    "int",
    "uint",
    "long",
    "ulong",
    "longlong",
    "ulonglong",
    "size_t",
    "ptrdiff_t",
    "intptr_t",
    "uintptr_t",
];

/// The name that stands for the arguments of the call being typed.
pub const CALLED: &str = "jackc_is_called_here";

#[derive(Default)]
pub struct Completing {
    /// Whether the text has `HERE`, or `CALLED`.
    pub on: bool,
    /// Whether names are being tried in its place.
    trying: bool,
    /// By name, with the place that declares it.
    pub found: BTreeMap<String, (Proposal, Option<Place>)>,
    /// `HERE` is a name being declared: nothing can be proposed.
    pub declared: bool,
    /// It is a name on its own, where a keyword could be.
    pub alone: bool,
    /// It is in a function's body.
    pub in_function: bool,
    /// What the function called with `CALLED` can be.
    pub signatures: Vec<(Signature, Option<Place>)>,
}

impl Checker<'_> {
    /// Not while a name is tried: what it leads to can come back here.
    pub fn is_here(&self, name: &str) -> bool {
        self.completing.on && !self.completing.trying && name == HERE
    }

    pub fn declares_here(&mut self, name: &str) {
        if self.is_here(name) {
            self.completing.declared = true;
        }
    }

    fn proposes(&mut self, name: &str, kind: Proposed, detail: String, rank: u8, place: Option<Place>) {
        let proposal = Proposal { name: name.to_string(), kind, detail, rank, target: None };
        // A specialization can say more than the generic function.
        self.completing.found.entry(name.to_string()).or_insert((proposal, place));
    }

    /// Checks `f`, which has a name in the place of `HERE`: what it is, whether
    /// it is an error, and where it is declared.
    pub fn tries(&mut self, span: Span, f: impl FnOnce(&mut Self) -> Val) -> (Val, bool, Option<Place>) {
        self.index.forgets((self.ctx.module, span));
        let (val, wrong) = self.aside(|c| {
            c.no_read += 1;
            let before = c.diags.len();
            let val = f(c);
            c.no_read -= 1;
            (val, c.diags.len() > before)
        });
        (val, wrong, self.index.forgets((self.ctx.module, span)))
    }

    /// What a name is, and its type, or what a function takes.
    fn presents(&mut self, val: &Val, member: bool) -> (Proposed, String) {
        let function = if member { Proposed::Method } else { Proposed::Function };
        match val {
            Val::Module(_) => (Proposed::Module, String::new()),
            Val::Type(Ty::Named(id)) => match self.types[*id].kind {
                TypeKind::Enum => (Proposed::Enum, "enum".into()),
                TypeKind::Errors => (Proposed::Enum, "errors".into()),
                TypeKind::Union => (Proposed::Struct, "union".into()),
                _ => (Proposed::Struct, "struct".into()),
            },
            Val::Type(t) => (Proposed::Struct, self.show(t)),
            Val::Generic(_) | Val::BuiltinGeneric(_) => (Proposed::Struct, "generic type".into()),
            Val::Func { decl, instance, .. } => {
                let detail = self.presents_function(*decl, *instance);
                (function, detail)
            }
            Val::Overloaded { set, instance, .. } => {
                let detail = self.presents_function(set[0], *instance);
                (function, format!("{detail}, and {} more", set.len() - 1))
            }
            Val::Builtin(Builtin::UnionMember { payload, .. }) => (Proposed::EnumMember, self.show(payload)),
            Val::Builtin(_) => (function, String::new()),
            Val::Const(ty, value) => {
                let known = matches!(value, Const::Int(_) | Const::Bool(_) | Const::Str(_));
                let value = if known { format!(" = {}", self.show_const(value, "")) } else { String::new() };
                let ty = if ty.is_unknown() { String::new() } else { self.show(ty) };
                (Proposed::Constant, ty + &value)
            }
            Val::Value(v) => {
                let kind = if member { Proposed::Field } else { Proposed::Variable };
                (kind, if v.ty.is_unknown() { String::new() } else { self.show(&v.ty) })
            }
            Val::Unknown => (if member { Proposed::Field } else { Proposed::Variable }, String::new()),
        }
    }

    fn presents_function(&mut self, id: DeclId, instance: Option<super::ty::TypeId>) -> String {
        let info = self.aside(|c| c.signature(id, instance));
        let params: Vec<String> = info.params.iter().map(|p| format!("{} {}", self.show(&p.ty), p.name)).collect();
        format!("{} ({})", self.show(&info.returns), params.join(", "))
    }

    /// The names in scope, and the members of the type expected, by their path.
    pub fn proposes_names(&mut self, span: Span, expected: Option<&Ty>) {
        self.completing.trying = true;
        self.tries_names(span, expected);
        self.completing.trying = false;
    }

    fn tries_names(&mut self, span: Span, expected: Option<&Ty>) {
        self.completing.alone = true;
        self.completing.in_function |= self.ctx.function.is_some();
        if let Some(Ty::Named(id)) = expected
            && matches!(self.types[*id].kind, TypeKind::Enum | TypeKind::Union | TypeKind::Errors)
        {
            let owner = Ty::Named(*id);
            let path = self.type_path(*id);
            for name in self.members(*id).into_iter().filter_map(|m| m.name) {
                let (val, _, place) = self.tries(span, |c| c.type_member(&owner, &here(&name, span), false));
                let detail = self.presents(&val, true).1;
                self.proposes(&format!("{path}.{name}"), Proposed::EnumMember, detail, 0, place);
            }
        }
        let mut names: BTreeMap<String, u8> = BTreeMap::new();
        let mut add = |name: &str, rank: u8| {
            names.entry(name.to_string()).or_insert(rank);
        };
        self.ctx.scopes.iter().flat_map(|s| s.keys()).for_each(|n| add(n, 1));
        if let Some((owner, _)) = self.ctx.owner
            && let Some(name) = super::decl_name(&self.decls[owner].decl)
        {
            add(&name.name, 2);
        }
        self.items[self.ctx.module].keys().for_each(|n| add(n, 2));
        self.items[0].keys().for_each(|n| add(n, 3));
        BUILTIN_TYPES.iter().chain(ty::BUILTIN_GENERICS).for_each(|n| add(n, 3));
        (1..=64).for_each(|n| add(&format!("b{n}"), if n % 8 == 0 { 3 } else { 5 }));
        ["assert", "panic", "std"].iter().for_each(|n| add(n, 3));
        for (name, rank) in names.into_iter().filter(|(n, _)| n != HERE) {
            let (val, _, place) = self.tries(span, |c| c.check_name(&name, span, None));
            let (mut kind, detail) = self.presents(&val, false);
            if let Some(Item::Decl(id)) = self.lookup_item(self.ctx.module, &name)
                && rank > 1
                && matches!(self.decls[id].decl.kind, DeclKind::Var { .. })
                && self.decls[id].decl.qualifiers.comptime
            {
                kind = Proposed::Constant;
            }
            self.proposes(&name, kind, detail, rank, place);
        }
    }

    /// What can follow `base.`.
    pub fn proposes_members(&mut self, e: &Expr, base: &Expr, span: Span) {
        self.completing.trying = true;
        self.tries_members(e, base, span);
        self.completing.trying = false;
    }

    fn tries_members(&mut self, e: &Expr, base: &Expr, span: Span) {
        let std_path = self.std_path(base);
        let mut names: BTreeSet<String> = BTreeSet::new();
        match std_path.unwrap_or_default().iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["std"] => {
                add(&mut names, &["arch", "c", "io", "reflect", "target"]);
                let modules = self.modules.iter().filter_map(|m| m.name.strip_prefix("std."));
                names.extend(modules.filter(|m| !m.contains('.') && *m != "prelude").map(String::from));
            }
            ["std", "io"] => {
                add(&mut names, if ty::target().is_host() { &["stdout"] } else { &["semihosting", "stdout"] })
            }
            ["std", "io", "stdout"] => add(&mut names, &["print"]),
            ["std", "target"] => add(&mut names, &["Arch", "ByteOrder"]),
            ["std", "target", "Arch"] => add(&mut names, &["aarch64", "arm", "host", "riscv"]),
            ["std", "target", "ByteOrder"] => add(&mut names, &["big", "little"]),
            ["std", "reflect"] => add(&mut names, &["Field"]),
            ["std", "arch"] => {
                add(&mut names, ARCH);
                if ty::target().arch == "std.target.Arch.aarch64" {
                    add(&mut names, &["aarch64"]);
                }
            }
            ["std", "arch", "aarch64"] => add(&mut names, AARCH64),
            _ => {}
        }
        let val = self.aside(|c| {
            c.no_read += 1;
            let val = c.check_expr(base, None);
            c.no_read -= 1;
            val
        });
        let mut of = None;
        match &val {
            // What it imports is its own.
            Val::Module(ModRef::Known(m)) => {
                let declared = self.items[*m].iter().filter(|(_, item)| matches!(item, Item::Decl(_)));
                names.extend(declared.map(|(name, _)| name.clone()));
            }
            Val::Module(ModRef::StdC) => {
                add(&mut names, C_TYPES);
                names.extend(self.std_c().into_iter().flat_map(|m| self.items[m].keys().cloned()));
            }
            Val::Type(t) => {
                add(&mut names, if matches!(t, Ty::Slice(_)) { &["init"] } else { &[] });
                of = Some(t.clone());
            }
            Val::Const(_, Const::Desc(d)) => match &**d {
                Desc::Features => add(&mut names, FEATURES),
                Desc::Options => names.extend(ty::build().options.iter().map(|(n, _)| n.clone())),
                Desc::Arguments(t) => {
                    add(&mut names, &["E", "M", "N", "T"]);
                    if let Ty::Named(id) = t {
                        names.extend(self.types[*id].args.iter().map(|(n, _)| n.clone()));
                    }
                }
                _ => add(&mut names, DESCRIPTIONS),
            },
            Val::Const(_, Const::List(_)) => add(&mut names, &["length"]),
            Val::Const(ty, _) => of = Some(ty.clone()),
            Val::Value(v) => of = Some(v.ty.clone()),
            _ => {}
        }
        if let Some(t) = of {
            let t = match (&val, &t) {
                (Val::Type(_), _) => t,
                (_, Ty::Pointer(p)) => p.to.clone(),
                _ => t,
            };
            add(
                &mut names,
                match &t {
                    Ty::Array(..) | Ty::Slice(_) if !matches!(val, Val::Type(_)) => &["equals", "length", "pointer"],
                    _ => &[],
                },
            );
            names.extend(self.names_of_type(&t));
            // Its bits, or its value.
            if matches!(val, Val::Type(_)) {
                let converts = match &t {
                    Ty::Named(id) => {
                        let of = &self.types[*id];
                        // An address can be that of nothing.
                        let absent = matches!(of.args.first(), Some((_, Const::Type(Ty::Pointer(_)))));
                        of.backing.is_some()
                            || of.kind == TypeKind::Struct
                            || of.name.starts_with("Optional(") && absent
                    }
                    Ty::Array(..) | Ty::Slice(_) | Ty::Pointer(_) => true,
                    _ => false,
                };
                add(&mut names, if converts { &["from"] } else { &[] });
            }
        }
        let of_module = matches!(val, Val::Module(_));
        for name in names.into_iter().filter(|n| n != HERE && operator_symbol(n).is_none()) {
            let member = here(&name, span);
            let whole = Expr { kind: ExprKind::Member(Box::new(base.clone()), member.clone()), span: e.span };
            let (val, wrong, place) = self.tries(span, |c| c.check_member_inner(&whole, base, &member, false));
            if wrong {
                continue;
            }
            let (mut kind, detail) = self.presents(&val, !of_module);
            if let Val::Value(v) = &val
                && let Ty::Named(id) = v.ty
                && let Some(base) = self.names_a_type(base)
                && base == Ty::Named(id)
                && self.types[id].kind != TypeKind::Struct
            {
                kind = Proposed::EnumMember;
            }
            // The fields come before the functions.
            let rank = matches!(kind, Proposed::Method) as u8;
            self.proposes(&name, kind, detail, rank, place);
        }
    }

    fn names_a_type(&mut self, e: &Expr) -> Option<Ty> {
        match self.aside(|c| c.check_expr(e, None)) {
            Val::Type(t) => Some(t),
            _ => None,
        }
    }

    /// The fields of a type, and what its body declares.
    fn names_of_type(&mut self, t: &Ty) -> Vec<String> {
        let id = match t {
            Ty::Named(id) => Some(*id),
            _ => self.declared_type(t),
        };
        let Some(id) = id else { return Vec::new() };
        let mut names: Vec<String> = self.members(id).into_iter().filter_map(|m| m.name).collect();
        let space = self.types[id].decl.and_then(|d| self.namespaces.get(&d));
        names.extend(space.into_iter().flat_map(|s| s.keys().cloned()));
        names
    }

    /// The fields that a structure literal does not give yet.
    pub fn proposes_fields(&mut self, id: super::ty::TypeId, given: &[&str], span: Span) {
        let fields = self.members(id).into_iter();
        for (i, m) in fields.enumerate() {
            let Some(name) = m.name.filter(|n| !given.contains(&n.as_str())) else { continue };
            self.index.forgets((self.ctx.module, span));
            self.refers_to_member(span, id, &name);
            let place = self.index.forgets((self.ctx.module, span));
            let detail = self.show(&m.ty);
            // They are given in their order.
            self.proposes(&name, Proposed::Field, detail, i.min(99) as u8, place);
        }
    }

    /// What can follow in `import drivers.`.
    pub fn proposes_modules(&mut self, path: &[Ident]) {
        let Some(at) = path.iter().position(|p| p.name == HERE).filter(|_| self.completing.on) else { return };
        let before: String = path[..at].iter().map(|p| format!("{}.", p.name)).collect();
        let provided =
            ["std.arch", "std.arch.aarch64", "std.io.stdout", "std.io.semihosting", "std.target"].map(String::from);
        let own = (0..self.modules.len()).filter(|m| *m != self.root).map(|m| self.modules[m].name.clone());
        let names: BTreeSet<String> = own
            .chain(provided)
            .filter(|n| n != "std.prelude")
            .filter_map(|n| Some(n.strip_prefix(&before)?.split('.').next()?.to_string()))
            .collect();
        for name in names {
            let full = format!("{before}{name}");
            let module = self.modules.iter().position(|m| m.name == full);
            let place = module.and_then(|m| self.index.starts.get(m).map(|s| (m, Span::new(*s, *s))));
            self.proposes(&name, Proposed::Module, String::new(), 0, place);
        }
    }

    /// The functions of the module, for `calls` before a declaration.
    pub fn proposes_callbacks(&mut self) {
        for id in 0..self.decls.len() {
            for (annotation, _) in self.decls[id].decl.qualifiers.annotations.clone() {
                let Annotation::Calls(names) = annotation else { continue };
                for name in names.iter().filter(|n| n.name == HERE) {
                    let module = self.decls[id].module;
                    self.in_ctx(Ctx { module, ..Ctx::default() }, |c| c.proposes_names(name.span, None));
                    self.completing.found.retain(|_, (p, _)| p.kind == Proposed::Function && p.rank == 2);
                    self.completing.alone = false;
                }
            }
        }
    }

    /// The labels of the loops around, the innermost first.
    pub fn proposes_labels(&mut self) {
        let labels: Vec<Ident> = self.loops.iter().rev().filter_map(|l| l.label.clone()).collect();
        for (i, label) in labels.into_iter().enumerate() {
            let place = Some((self.ctx.module, label.span));
            self.proposes(&label.name, Proposed::Label, String::new(), i.min(99) as u8, place);
        }
    }

    /// What `@` can describe besides what is in scope.
    pub fn proposes_descriptions(&mut self) {
        for name in ["target", "build"] {
            self.proposes(name, Proposed::Constant, String::new(), 0, None);
        }
    }
}

fn add(names: &mut BTreeSet<String>, list: &[&str]) {
    names.extend(list.iter().map(|n| n.to_string()));
}

fn here(name: &str, span: Span) -> Ident {
    Ident { name: name.to_string(), span }
}
