//! Semantic types.

use std::fmt;
use std::rc::Rc;

/// An index into the checker's table of named types (structures, unions,
/// enums, error sets, opaque types), one per specialization.
pub type TypeId = usize;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Ty {
    /// The type of something the compiler cannot know yet: an undeclared
    /// name, or a part of the standard library not modeled. It accepts
    /// everything and causes no further errors.
    Unknown,
    Void,
    Never,
    Bool,
    Char,
    Str,
    /// `type`, the type of types.
    Type,
    Int {
        signed: bool,
        bits: u32,
    },
    Bits(u32),
    Float {
        exponent: u32,
        mantissa: u32,
    },
    /// `string(N)`.
    StringN(u64),
    /// An integer literal that no context typed.
    IntLiteral,
    FloatLiteral,
    Pointer(Rc<Pointer>),
    Slice(Rc<Pointer>),
    Array(Rc<Ty>, u64),
    Named(TypeId),
    Function(Rc<Signature>),
    /// A comptime type parameter, inside the generic code that declares it.
    /// Checked when the code is specialized (milestone 4): permissive here.
    Param(Rc<str>),
}

/// How a pointer, a slice or a pointer parameter accesses what it points to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Access {
    /// `T*` or `T[]`: reads and writes.
    ReadWrite,
    /// `in`: only reads.
    In,
    /// `out` (parameters only): provided by the callee.
    Out,
    /// `inout` (parameters only): read and written.
    Inout,
}

impl Access {
    pub fn writes(self) -> bool {
        self != Access::In
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Pointer {
    pub access: Access,
    /// Whether the mode was written (`in`, `out`, `inout`), as parameters
    /// require.
    pub has_mode: bool,
    pub volatile: bool,
    pub shared: bool,
    pub to: Ty,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Signature {
    pub params: Vec<Ty>,
    pub returns: Ty,
}

impl Ty {
    pub fn usize() -> Ty {
        Ty::Int { signed: false, bits: pointer_bytes() as u32 * 8 }
    }

    pub fn is_unknown(&self) -> bool {
        matches!(self, Ty::Unknown | Ty::Param(_))
    }

    pub fn is_integer(&self) -> bool {
        matches!(self, Ty::Int { .. } | Ty::IntLiteral)
    }

    pub fn is_unsigned_integer(&self) -> bool {
        matches!(self, Ty::Int { signed: false, .. } | Ty::IntLiteral)
    }

    pub fn is_float(&self) -> bool {
        matches!(self, Ty::Float { .. } | Ty::FloatLiteral)
    }

    pub fn is_number(&self) -> bool {
        self.is_integer() || self.is_float()
    }

    pub fn pointer(to: Ty, access: Access) -> Ty {
        Ty::Pointer(Rc::new(Pointer { access, has_mode: false, volatile: false, shared: false, to }))
    }

    pub fn slice(of: Ty, access: Access) -> Ty {
        Ty::Slice(Rc::new(Pointer { access, has_mode: false, volatile: false, shared: false, to: of }))
    }

    /// The width in bits of a scalar whose width is part of its type.
    pub fn bit_width(&self) -> Option<u32> {
        match self {
            Ty::Int { bits, .. } | Ty::Bits(bits) => Some(*bits),
            Ty::Float { exponent, mantissa } => Some(1 + exponent + mantissa),
            Ty::Char => Some(8),
            _ => None,
        }
    }
}

/// Names that show types in messages; named types need the checker's table.
pub struct TypeNames<'a> {
    pub names: &'a [String],
}

impl TypeNames<'_> {
    pub fn show(&self, ty: &Ty) -> String {
        Shown { ty, names: self.names }.to_string()
    }
}

struct Shown<'a> {
    ty: &'a Ty,
    names: &'a [String],
}

impl fmt::Display for Shown<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let show = |ty: &Ty| Shown { ty, names: self.names }.to_string();
        match self.ty {
            Ty::Unknown => write!(f, "an unknown type"),
            Ty::Void => write!(f, "void"),
            Ty::Never => write!(f, "never"),
            Ty::Bool => write!(f, "bool"),
            Ty::Char => write!(f, "char"),
            Ty::Str => write!(f, "str"),
            Ty::Type => write!(f, "type"),
            Ty::Int { signed, bits } if matches!(bits, 8 | 16 | 32 | 64) => {
                write!(f, "{}{bits}", if *signed { 'i' } else { 'u' })
            }
            Ty::Int { signed, bits } => write!(f, "{}({bits})", if *signed { "int" } else { "uint" }),
            Ty::Bits(bits) => write!(f, "b{bits}"),
            Ty::Float { exponent: 5, mantissa: 10 } => write!(f, "f16"),
            Ty::Float { exponent: 8, mantissa: 23 } => write!(f, "f32"),
            Ty::Float { exponent: 11, mantissa: 52 } => write!(f, "f64"),
            Ty::Float { exponent, mantissa } => write!(f, "float({exponent}, {mantissa})"),
            Ty::StringN(n) => write!(f, "string({n})"),
            Ty::IntLiteral => write!(f, "an integer literal"),
            Ty::FloatLiteral => write!(f, "a floating-point literal"),
            Ty::Pointer(p) | Ty::Slice(p) => {
                let mode = match (p.access, p.has_mode) {
                    (Access::In, _) => "in ",
                    (Access::Out, _) => "out ",
                    (Access::Inout, _) => "inout ",
                    (Access::ReadWrite, _) => "",
                };
                let volatile = if p.volatile { "volatile " } else { "" };
                let shared = if p.shared { "shared " } else { "" };
                let suffix = if matches!(self.ty, Ty::Pointer(_)) { "*" } else { "[]" };
                write!(f, "{mode}{volatile}{shared}{}{suffix}", show(&p.to))
            }
            Ty::Array(of, n) => write!(f, "{}[{n}]", show(of)),
            Ty::Named(id) => write!(f, "{}", self.names.get(*id).map_or("?", String::as_str)),
            Ty::Function(sig) => {
                let params: Vec<String> = sig.params.iter().map(show).collect();
                write!(f, "fn {}({})", show(&sig.returns), params.join(", "))
            }
            Ty::Param(name) => write!(f, "{name}"),
        }
    }
}

/// A value known at compile time, as far as the checker needs: comptime
/// arguments of types, array sizes, constants and reflection. The
/// interpreter comes with milestone 4.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Const {
    Int(i128),
    Bool(bool),
    Type(Ty),
    Str(Vec<u8>),
    /// What `@` gives: a description (see "Reflection").
    Desc(Rc<Desc>),
    /// An array, or a list of descriptions such as `@Status.fields`.
    List(Rc<Vec<Const>>),
    /// A floating-point number, as the bits of an f64.
    Float(u64),
    /// A structure's fields, in declaration order, reserved ones included.
    Struct(TypeId, Rc<Vec<Const>>),
    /// An enum member, an error, or a union member with its payload, by
    /// index in the type's members.
    Member(TypeId, usize, Option<Rc<Const>>),
    /// A function, with the specialization of the type that names it.
    Function(usize, Option<TypeId>),
    /// A pointer made from an address known at compile time.
    Pointer(u64),
    /// The address of a global, by its declaration, and an offset in bytes
    /// inside it: an opaque value the linker fills in.
    Address(usize, u64),
    /// A pointer to a local of a comptime evaluation: its frame, its name,
    /// and the path of field and element indices inside it.
    Ref(usize, Rc<str>, Rc<Vec<usize>>),
    Module(usize),
    /// A value of the standard library the compiler knows by name, such as
    /// `std.target.Arch.arm`.
    Symbol(Rc<str>),
    /// `undefined`: a value not assigned yet.
    Undefined,
    Void,
    /// Not known: a runtime value, or a part of the program or of the
    /// standard library the compiler cannot evaluate.
    Unknown,
}

/// A description, the result of `@`. Types, functions and the target are
/// described lazily: their members are computed when read.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Desc {
    Type(Ty),
    Function(usize),
    Variable {
        name: String,
        ty: Ty,
    },
    /// A type's comptime arguments, by parameter name.
    Arguments(Ty),
    /// `@target`, and its `features`.
    Target,
    Features,
    /// `@build`, and its `options`.
    Build,
    Options,
    /// A description made of named members, such as a field or a
    /// parameter: each member's name, type and value.
    Record(Vec<(&'static str, Ty, Const)>),
}

impl Const {
    pub fn desc(d: Desc) -> Const {
        Const::Desc(Rc::new(d))
    }

    pub fn record(entries: Vec<(&'static str, Ty, Const)>) -> Const {
        Const::desc(Desc::Record(entries))
    }
}

/// What the checker needs to know about the target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub name: &'static str,
    pub pointer_bytes: u64,
    pub cpu: &'static str,
    /// The member of `std.target.Arch`.
    pub arch: &'static str,
}

/// The reference target the examples are written for: a 32-bit Cortex-M4,
/// little-endian (see compiler_plan.md).
pub const REFERENCE: Target =
    Target { name: "reference", pointer_bytes: 4, cpu: "cortex-m4", arch: "std.target.Arch.arm" };
/// The computer the compiler runs on, for tests: 64-bit, little-endian.
pub const HOST: Target = Target { name: "host", pointer_bytes: 8, cpu: "host", arch: "std.target.Arch.host" };
/// The Cortex-A72 of an LX2160A, or of QEMU's virt machine.
pub const A72: Target =
    Target { name: "qemu-a72", pointer_bytes: 8, cpu: "cortex-a72", arch: "std.target.Arch.aarch64" };

thread_local! {
    static TARGET: std::cell::Cell<Target> = const { std::cell::Cell::new(REFERENCE) };
}

/// The target of the program being checked.
pub fn target() -> Target {
    TARGET.with(|t| t.get())
}

pub fn set_target(target: Target) {
    TARGET.with(|t| t.set(target));
}

pub fn pointer_bytes() -> u64 {
    target().pointer_bytes
}

/// The reference build the examples are checked with: a checked build that
/// keeps assertions, and the options the examples read.
pub const REFERENCE_CHECKED: bool = true;
pub const REFERENCE_ASSERTIONS: bool = true;
pub const REFERENCE_SOFT_FLOAT: bool = false;
pub const COMPTIME_LIMIT: u64 = 1_000_000;

pub fn reference_option(name: &str) -> Option<(Ty, Const)> {
    match name {
        "board" => Some((Ty::Str, Const::Str(b"nucleo_f401".to_vec()))),
        "version" => Some((Ty::IntLiteral, Const::Int(1))),
        _ => None,
    }
}

/// The built-in type a name denotes, if any: `u8`, `bits`, `usize`, `b24`...
/// Generic built-ins (`int`, `uint`, `bits`, `float`, `string`) return None:
/// they need arguments.
pub fn builtin_type(name: &str) -> Option<Ty> {
    let ty = match name {
        "bool" => Ty::Bool,
        "char" => Ty::Char,
        "str" => Ty::Str,
        "usize" => Ty::usize(),
        "f16" => Ty::Float { exponent: 5, mantissa: 10 },
        "f32" => Ty::Float { exponent: 8, mantissa: 23 },
        "f64" => Ty::Float { exponent: 11, mantissa: 52 },
        _ => {
            let (head, digits) = name.split_at(1);
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) || digits.starts_with('0') {
                return None;
            }
            let bits: u32 = digits.parse().ok()?;
            match head {
                "u" | "i" if matches!(bits, 8 | 16 | 32 | 64) => Ty::Int { signed: head == "i", bits },
                "b" if (1..=64).contains(&bits) => Ty::Bits(bits),
                _ => return None,
            }
        }
    };
    Some(ty)
}

/// The C types `std.c` gives on the reference target, as aliases.
pub fn c_type(name: &str) -> Option<Ty> {
    let (signed, bits) = match name {
        "schar" => (true, 8),
        "uchar" => (false, 8),
        "short" => (true, 16),
        "ushort" => (false, 16),
        "int" => (true, 32),
        "uint" => (false, 32),
        // C's long and the pointer-sized types follow the target.
        "long" | "ptrdiff_t" | "intptr_t" => (true, pointer_bytes() as u32 * 8),
        "ulong" | "size_t" | "uintptr_t" => (false, pointer_bytes() as u32 * 8),
        "longlong" => (true, 64),
        "ulonglong" => (false, 64),
        _ => return None,
    };
    Some(Ty::Int { signed, bits })
}

/// Built-in generic types, which take comptime arguments.
pub const BUILTIN_GENERICS: &[&str] = &["int", "uint", "bits", "float", "string"];

/// Names the language provides: built-in types, and the prelude.
pub fn is_language_name(name: &str) -> bool {
    builtin_type(name).is_some()
        || BUILTIN_GENERICS.contains(&name)
        || matches!(name, "Optional" | "PanicInfo" | "EnumError" | "ConversionError" | "assert" | "panic")
}
