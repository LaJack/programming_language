//! What messages add to say how to fix an error: a close name, the Jack
//! spelling of another language's word, a conversion.

use super::declared::Declared;
use super::expr::Val;
use super::options::FormatOptions;
use super::ty::{self, Const, Ty, TypeId};
use super::{Binding, Checker, DeclId, Item, ModRef, TypeKind, decl_name};
use crate::ast::{DeclKind, Expr, ExprKind};
use crate::source::Span;

/// The edits that turn one name into another: a letter added, removed,
/// replaced, or swapped with the next one.
fn distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.to_lowercase().chars().collect(), b.to_lowercase().chars().collect());
    let mut rows = vec![vec![0; b.len() + 1]; a.len() + 1];
    for i in 0..=a.len() {
        for j in 0..=b.len() {
            rows[i][j] = if i == 0 || j == 0 {
                i + j
            } else {
                let replaced = rows[i - 1][j - 1] + (a[i - 1] != b[j - 1]) as usize;
                let mut least = replaced.min(rows[i - 1][j] + 1).min(rows[i][j - 1] + 1);
                if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                    least = least.min(rows[i - 2][j - 2] + 1);
                }
                least
            };
        }
    }
    rows[a.len()][b.len()]
}

/// The name meant, when one is close enough: one edit for three letters.
pub fn closest<'a>(name: &str, candidates: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let allowed = name.len() / 3;
    candidates
        .into_iter()
        .filter(|c| *c != name)
        .map(|c| (distance(name, c), c))
        .filter(|(d, _)| *d <= allowed)
        .min()
        .map(|(_, c)| c)
}

/// What a name of C, or of another language, is in Jack.
fn foreign_name(name: &str) -> Option<&'static str> {
    Some(match name {
        "uint8_t" => "write `u8`",
        "uint16_t" => "write `u16`",
        "uint32_t" => "write `u32`",
        "uint64_t" => "write `u64`",
        "int8_t" => "write `i8`",
        "int16_t" => "write `i16`",
        "int32_t" => "write `i32`",
        "int64_t" => "write `i64`",
        "size_t" | "uintptr_t" | "ptrdiff_t" | "ssize_t" => "write `usize`; `std.c` has the types of C",
        "double" => "write `f64`",
        "boolean" => "write `bool`",
        "byte" => "write `u8` for a number, or `b8` for bits",
        "String" => "write `str`, or `string(N)` for text built at runtime",
        "null" | "NULL" | "nullptr" | "nil" | "None" => {
            "there is no null: what may be absent is an `Optional(T)`, such as `Optional(u32*)`"
        }
        "True" => "write `true`",
        "False" => "write `false`",
        "printf" | "println" | "print" => "write `std.io.stdout.print(f\"...\")`",
        "sizeof" => "write `@T.size`, or `@(T).size` around a longer type",
        "malloc" | "free" | "new" | "delete" => "there is no heap: see `std.collections.Vector` for a list",
        "this" => "a function names its receiver, usually `self`, as its first parameter",
        _ => return None,
    })
}

impl Checker<'_> {
    /// Reports a name nothing declares, with what may be meant.
    pub fn undeclared_name(&mut self, span: Span, name: &str, expected: Option<&Ty>) {
        let hint = self.name_meant(name, expected).map_or(String::new(), |hint| format!(": {hint}"));
        self.undeclared(span, name, &hint);
    }

    fn name_meant(&mut self, name: &str, expected: Option<&Ty>) -> Option<String> {
        if let Some(hint) = foreign_name(name) {
            return Some(hint.into());
        }
        // A member of the enum expected, or of the only one that has it.
        if let Some(Ty::Named(id)) = expected
            && matches!(self.types[*id].kind, TypeKind::Enum | TypeKind::Union | TypeKind::Errors)
            && self.members(*id).iter().any(|m| m.name.as_deref() == Some(name))
        {
            return Some(format!("write `{}.{name}`", self.type_path(*id)));
        }
        let module = self.ctx.module;
        let mut owners = self.decls.iter().filter(|d| d.module == module).filter_map(|d| {
            let has = match &d.decl.kind {
                DeclKind::Enum { members, .. } => members.iter().any(|m| m.name.name == name),
                DeclKind::Errors { members, .. } => members.iter().any(|m| m.name == name),
                _ => false,
            };
            has.then(|| decl_name(&d.decl)).flatten()
        });
        if let (Some(owner), None) = (owners.next(), owners.next()) {
            return Some(format!("write `{}.{name}`", owner.name));
        }
        // What another module declares, imported or not.
        let mut imported = self.items[module].iter().filter_map(|(short, item)| match item {
            Item::Module(ModRef::Known(m)) => {
                let item = self.items[*m].get(name)?;
                matches!(item, Item::Decl(id) if self.decls[*id].decl.qualifiers.public).then_some(short)
            }
            _ => None,
        });
        if let Some(short) = imported.next() {
            return Some(format!("write `{short}.{name}`"));
        }
        let ends = |m: &&super::ModuleInput| m.name == name || m.name.ends_with(&format!(".{name}"));
        if let Some(m) = self.modules.iter().skip(1).find(ends) {
            return Some(format!("it is a module, to name with `import {};`", m.name));
        }
        let mut names: Vec<&str> = vec!["bool", "char", "str", "usize", "assert", "panic", "std"];
        names.extend(["u8", "u16", "u32", "u64", "i8", "i16", "i32", "i64", "f16", "f32", "f64", "b8", "b16", "b32"]);
        names.extend(ty::BUILTIN_GENERICS);
        names.extend(["Optional", "PanicInfo", "EnumError", "ConversionError"]);
        for scope in &self.ctx.scopes {
            names.extend(scope.iter().filter(|(_, b)| !matches!(b, Binding::TypeParam(_))).map(|(n, _)| n.as_str()));
        }
        names.extend(self.items[module].keys().map(String::as_str));
        closest(name, names).map(|name| format!("did you mean `{name}`?"))
    }

    /// After a member that a type does not have: the one meant, or those
    /// there are.
    pub fn members_meant(&mut self, id: TypeId, name: &str, functions: bool) -> String {
        let mut names: Vec<String> = self.members(id).into_iter().filter_map(|m| m.name).collect();
        let fields = names.len();
        if let Some(decl) = self.types[id].decl
            && let Some(space) = self.namespaces.get(&decl)
        {
            if space.contains_key(name) {
                return ": a comptime condition in the type leaves it out".into();
            }
            let mut others: Vec<String> =
                space.keys().filter(|n| super::operators::operator_symbol(n).is_none()).cloned().collect();
            others.sort();
            names.extend(others);
        }
        if let Some(close) = closest(name, names.iter().map(String::as_str)) {
            return format!(": did you mean `{close}`?");
        }
        let shown = if functions { &names[fields..] } else { &names[..fields] };
        if shown.is_empty() || shown.len() > 8 { String::new() } else { format!(": it has {}", shown.join(", ")) }
    }

    /// What makes a value of one type fit where another is expected.
    pub fn conversion_meant(&mut self, from: &Ty, to: &Ty) -> Option<String> {
        let shown = self.show(to);
        let optional = |c: &Self, t: &Ty| matches!(t, Ty::Named(id) if c.types[*id].name.starts_with("Optional("));
        Some(match (from, to) {
            (Ty::Int { bits: a, .. }, Ty::Int { bits: b, .. }) if b < a => {
                format!("convert it with `{shown}.from`, which can fail, or keep its low bits with `{shown}.truncate`")
            }
            (Ty::Float { .. }, Ty::Int { .. }) => format!("convert it with `{shown}.from`, which can fail"),
            (Ty::Int { .. } | Ty::Float { .. }, Ty::Int { .. } | Ty::Float { .. }) => {
                format!("convert it with `{shown}.from`")
            }
            (Ty::Int { .. }, Ty::Char) | (Ty::Char, Ty::Int { .. }) => format!("convert it with `{shown}.from`"),
            (Ty::Int { bits: a, .. }, Ty::Bits(b)) | (Ty::Bits(a), Ty::Int { bits: b, .. }) if a == b => {
                format!("convert it with `{shown}.from`")
            }
            (Ty::Int { .. }, Ty::Bool) => "compare it, as in `x != 0`".into(),
            (Ty::Bits(_), Ty::Bool) => "compare it, as in `x != 0x0`".into(),
            (Ty::StringN(_), Ty::Str) => "`.text()` gives its text".into(),
            (Ty::Pointer(a), Ty::Pointer(b)) if super::resolve::same(&a.to, &b.to) => {
                if a.shared && !b.shared {
                    "shared data is passed as a shared pointer".into()
                } else if b.access.writes() && !a.access.writes() {
                    "it only reads, or what it points to is not `mut`".into()
                } else {
                    return None;
                }
            }
            (Ty::Function(f), Ty::Function(g)) => {
                let errs = f.fails.as_ref()?;
                let handled = g.fails.clone().unwrap_or_default();
                let item = *errs.items.iter().find(|item| !handled.items.contains(item))?;
                format!("it can fail with {}", self.error_name(item))
            }
            (Ty::Function(f), _) if super::resolve::same(&f.returns, to) => {
                "it is not called, which takes parentheses".into()
            }
            (Ty::Str, Ty::Char) => "a character is in single quotes, as in `'a'`".into(),
            (Ty::Char, Ty::Str) => "text is in double quotes, as in `\"a\"`".into(),
            (Ty::Pointer(p), Ty::Slice(s)) if matches!(&p.to, Ty::Array(of, _) if super::resolve::same(of, &s.to)) => {
                "an array becomes a slice by itself, without `&`".into()
            }
            (a, Ty::Pointer(p)) if super::resolve::same(a, &p.to) => "its address is taken with `&`".into(),
            (Ty::Pointer(p), b) if super::resolve::same(&p.to, b) => "`*` reads what a pointer points to".into(),
            (a, b) if optional(self, b) && !optional(self, a) => format!("write `{shown}.some(...)`"),
            (a, b) if optional(self, a) && !optional(self, b) => {
                "it may be absent: `match` tells `some` from `none`".into()
            }
            _ => return None,
        })
    }

    /// A type's name, as this module writes it: `uart.Config`.
    pub fn type_path(&self, id: TypeId) -> String {
        let (name, module) = (&self.types[id].name, self.types[id].module);
        if module == self.ctx.module || module == 0 {
            return name.clone();
        }
        let short = self.items[self.ctx.module].iter().find(|(_, item)| **item == Item::Module(ModRef::Known(module)));
        match short {
            Some((short, _)) => format!("{short}.{name}"),
            None => format!("{}.{name}", self.modules[module].name),
        }
    }

    /// Why a generic type does not take this many arguments, if it does not.
    pub fn arguments_meant(&self, decl: DeclId, given: usize) -> Option<String> {
        let entry = &self.decls[decl].decl;
        let params = super::decl_params(entry)?;
        if params.len() == given {
            return None;
        }
        let name = decl_name(entry).map(|n| n.name.as_str()).unwrap_or_default();
        let names: Vec<&str> = params.iter().map(|p| p.name.name.as_str()).collect();
        let plural = if names.len() == 1 { "argument" } else { "arguments" };
        let found = if given == 0 { String::new() } else { format!(", found {given}") };
        Some(format!("{name} takes {} comptime {plural}, `{name}({})`{found}", names.len(), names.join(", ")))
    }

    /// Why what an expression names has no value, wherever it is.
    pub fn never_a_value(&self, val: &Val, e: &Expr) -> Option<String> {
        let name = super::flow::render(e);
        Some(match val {
            Val::Module(_) => format!("{name} is a module, not a value"),
            Val::Generic(_) | Val::BuiltinGeneric(_) => format!("{name} is a type, not a value"),
            Val::Builtin(super::expr::Builtin::UnionMember { .. }) => {
                format!("{name} holds a value: write `{name}(...)`")
            }
            Val::Func { decl, .. }
                if super::decl_fn_params(&self.decls[*decl].decl)
                    .iter()
                    .any(|p| p.comptime || super::is_type_param(p)) =>
            {
                format!("{name} takes comptime arguments: it can only be called")
            }
            Val::Func { receiver: true, .. } | Val::Overloaded { receiver: true, .. } => {
                format!("{name} is a function called on a value: write `{name}(...)`")
            }
            Val::Builtin(_) => format!("{name} is a function of the language: it can only be called"),
            _ => return None,
        })
    }

    /// A type given where a generic type takes a value, or the reverse.
    pub fn wrong_argument(&self, decl: DeclId, given: &[Const]) -> Option<String> {
        let params = super::decl_params(&self.decls[decl].decl)?;
        params.iter().zip(given).find_map(|(param, value)| {
            let (name, a_type) = (&param.name.name, super::is_type_param(param));
            match value {
                Const::Unknown => None,
                Const::Type(_) if a_type => None,
                Const::Type(_) => Some(format!("{name} is a value, and the argument is a type")),
                _ if a_type => Some(format!("{name} is a type, and the argument is a value")),
                _ => None,
            }
        })
    }

    /// Why `catch` has nothing to handle, when what it applies to is known
    /// not to fail. In generic code, it may fail for other arguments.
    pub fn cannot_fail(&mut self, e: &Expr) -> Option<String> {
        let mut e = e;
        while let ExprKind::Paren(inner) = &e.kind {
            e = inner;
        }
        let generic = self.ctx.scopes.iter().any(|s| s.values().any(|b| matches!(b, Binding::TypeParam(_))))
            || self.ctx.owner.is_some_and(|(_, id)| !self.types[id].args.is_empty());
        let ExprKind::Call(callee, args) = &e.kind else { return None };
        if generic {
            return None;
        }
        let name = super::flow::render(callee);
        match self.callee_of(callee, args).0 {
            Val::Func { decl, .. } if matches!(self.fn_fails(decl), super::failures::Fails::Cannot) => {
                Some(format!("{name} cannot fail: there is nothing to catch"))
            }
            Val::Builtin(super::expr::Builtin::Literal(_)) => {
                Some(format!("{name} cannot fail here: there is nothing to catch"))
            }
            Val::Builtin(super::expr::Builtin::From(to)) => {
                let from = self.ty_of(args.first()?, None);
                let known = |t: &Ty| matches!(t, Ty::Int { .. } | Ty::Float { .. } | Ty::Bits(_) | Ty::Char);
                let literal =
                    matches!((&to, &from), (Ty::Bits(_) | Ty::Char, Ty::IntLiteral) | (Ty::Bits(_), Ty::FloatLiteral));
                let cannot = literal
                    || match self.declared_conversion(&to, "from", &from) {
                        Some(Declared::Yes(errs)) => errs.is_none(),
                        // One that does not exist is another error, but the
                        // floats of other formats are not declared.
                        Some(Declared::No) if ty::soft_format(&from).is_none() => false,
                        _ => known(&to) && known(&from) && self.conversion_errors(&to, &from).is_none(),
                    };
                cannot.then(|| format!("{name} cannot fail here: there is nothing to catch"))
            }
            _ => None,
        }
    }

    /// Why a function value cannot be called: the functions it can be are not
    /// known, so neither is the call graph.
    pub fn unknown_function(&mut self, callee: &Expr) -> Option<String> {
        let mut root = callee;
        while let ExprKind::Member(inner, _) | ExprKind::Index(inner, _) | ExprKind::Paren(inner) = &root.kind {
            root = inner;
        }
        let ExprKind::Name(name) = &root.kind else { return None };
        if !matches!(self.lookup_binding(name), Some(Binding::Local { value: None, .. }))
            || !self.candidates(callee).is_empty()
        {
            return None;
        }
        let shown = super::flow::render(callee);
        Some(format!(
            "which functions {shown} can be is not known: call it from a comptime table, as in `table[i](...)`, or take it as a comptime parameter"
        ))
    }

    /// Why a placeholder cannot be written, if it cannot (see "Formatted
    /// strings").
    pub fn placeholder_error(&mut self, ty: &Ty, options: &str) -> Option<String> {
        let shown = self.show(ty);
        let parsed = FormatOptions::parse(options);
        let fits = |test: fn(FormatOptions) -> bool| parsed.is_some_and(test);
        let (allowed, valid) = match ty {
            Ty::Int { .. } | Ty::IntLiteral | Ty::Bits(_) => {
                ("a width such as `8`, or `08` for zeros, then `x` or `b`", fits(|o| o.decimals.is_none()))
            }
            Ty::Float { .. } | Ty::FloatLiteral => {
                ("a width such as `8`, or `08` for zeros, then decimals such as `.3`", fits(|o| o.base.is_none()))
            }
            Ty::Bool | Ty::Char | Ty::Str | Ty::StringN(_) => ("a width such as `8`", fits(FormatOptions::is_width)),
            Ty::Named(id) if self.types[*id].kind == TypeKind::Enum => {
                ("a width such as `8`", fits(FormatOptions::is_width))
            }
            Ty::Pointer(_) | Ty::Slice(_) | Ty::Array(..) | Ty::Named(_) | Ty::Function(_) => {
                let what = match ty {
                    Ty::Pointer(_) => "write what it points to, with `*`, or its address, with `usize.from`",
                    Ty::Slice(_) | Ty::Array(..) => "write its elements in a loop",
                    _ => "write its fields",
                };
                return Some(format!("{shown} has no text form: {what}"));
            }
            _ => return None,
        };
        let width: u32 = options.chars().take_while(char::is_ascii_digit).collect::<String>().parse().unwrap_or(0);
        if width > super::options::WIDEST {
            return Some(format!("a width is at most {}", super::options::WIDEST));
        }
        (!valid).then(|| format!("`{options}` is not a format option of {shown}, which takes {allowed}"))
    }

    /// Where a name of this module is declared: `, line 12`.
    pub fn declared_at(&self, module: usize, name: &str) -> String {
        let Some(Item::Decl(id)) = self.items[module].get(name) else { return String::new() };
        let (Some(&start), Some(n)) = (self.module_starts.get(module), decl_name(&self.decls[*id].decl)) else {
            return String::new();
        };
        if self.source_text.is_empty() || n.span.start < start {
            return String::new();
        }
        format!(", line {}", self.source_text[start..n.span.start].matches('\n').count() + 1)
    }
}
