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
    /// The errors it can fail with, in order; None when it cannot.
    pub fails: Option<super::failures::Errs>,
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
                write!(f, "fn {}({})", show(&sig.returns), params.join(", "))?;
                let Some(errs) = &sig.fails else { return Ok(()) };
                let mut sets: Vec<usize> = errs.items.iter().map(|(set, _)| *set).collect();
                sets.dedup();
                let sets: Vec<String> = sets.into_iter().map(|set| show(&Ty::Named(set))).collect();
                write!(f, " fails {}", sets.join(", "))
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
    /// `[element; n]` of too many elements to list: only a global's value.
    Filled(Rc<Const>, u64),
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
    /// A slice of an array that is in a local of a comptime evaluation:
    /// where the array is, like a `Ref`, the first element and the length.
    View(usize, Rc<str>, Rc<Vec<usize>>, usize, usize),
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

impl Target {
    /// Whether programs run on this computer.
    pub fn is_host(self) -> bool {
        self.name == HOST.name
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
    /// Whether the processor computes `f32`, and `f16` through it.
    pub has_f32: bool,
    pub has_f64: bool,
}

/// The reference target the examples are written for: a 32-bit Cortex-M4,
/// little-endian (see compiler_plan.md).
pub const REFERENCE: Target = Target {
    name: "reference",
    pointer_bytes: 4,
    cpu: "cortex-m4",
    arch: "std.target.Arch.arm",
    has_f32: true,
    has_f64: false,
};
/// The computer the compiler runs on, for tests: 64-bit, little-endian.
pub const HOST: Target =
    Target { name: "host", pointer_bytes: 8, cpu: "host", arch: "std.target.Arch.host", has_f32: true, has_f64: true };
/// The Cortex-A72 of an LX2160A, or of QEMU's virt machine.
pub const A72: Target = Target {
    name: "qemu-a72",
    pointer_bytes: 8,
    cpu: "cortex-a72",
    arch: "std.target.Arch.aarch64",
    has_f32: true,
    has_f64: true,
};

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

/// How a program is built: what `@build` describes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Build {
    /// Overflow, divisions and addresses are checked in the program.
    pub checked: bool,
    pub assertions: bool,
    /// The formats the target's instructions do not have are in software.
    pub soft_float: bool,
    /// The calls and loop iterations of an evaluation at compile time.
    pub comptime_limit: u64,
    /// `@build.options`, by name.
    pub options: Vec<(String, Const)>,
}

impl Default for Build {
    fn default() -> Build {
        Build { checked: true, assertions: true, soft_float: false, comptime_limit: 1_000_000, options: Vec::new() }
    }
}

impl Build {
    /// The build the reference's examples are written for, with the options
    /// they read.
    pub fn reference() -> Build {
        let board = Const::Str(b"nucleo_f401".to_vec());
        let options = vec![("board".into(), board), ("version".into(), Const::Int(1))];
        // One of them uses a format of its own.
        Build { options, soft_float: true, ..Build::default() }
    }

    pub fn option(&self, name: &str) -> Option<&Const> {
        self.options.iter().find(|(n, _)| n == name).map(|(_, value)| value)
    }

    /// Reads an option's value: `true` or `false`, an integer, or text,
    /// which quotes keep from being one of these.
    pub fn read_option(text: &str) -> Const {
        if let Some(quoted) = text.strip_prefix('"').and_then(|t| t.strip_suffix('"')) {
            return Const::Str(quoted.into());
        }
        let (negative, digits) = text.strip_prefix('-').map_or((false, text), |rest| (true, rest));
        let number = digits.starts_with(|c: char| c.is_ascii_digit()).then(|| super::resolve::int_value(digits));
        match (text, number.flatten()) {
            ("true" | "false", _) => Const::Bool(text == "true"),
            (_, Some(n)) => Const::Int(if negative { -n } else { n }),
            _ => Const::Str(text.into()),
        }
    }
}

/// What a program is built for, and how.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Setup {
    pub target: Target,
    pub build: Build,
}

impl From<Target> for Setup {
    fn from(target: Target) -> Setup {
        Setup { target, build: Build::default() }
    }
}

thread_local! {
    static BUILD: std::cell::RefCell<Rc<Build>> = std::cell::RefCell::new(Rc::new(Build::reference()));
}

/// The build of the program being checked.
pub fn build() -> Rc<Build> {
    BUILD.with(|b| b.borrow().clone())
}

pub fn set_build(build: Build) {
    BUILD.with(|b| *b.borrow_mut() = Rc::new(build));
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

/// A value rounded to the nearest one a floating-point format holds, halfway
/// cases to the even one, as the target's operations do.
pub fn round_to_format(x: f64, exponent: u32, mantissa: u32) -> f64 {
    if mantissa >= 52 || x == 0.0 || !x.is_finite() {
        return x;
    }
    let bias = (1i32 << (exponent - 1)) - 1;
    // A multiple of the last place; below the smallest normal number, the
    // last place stays the same.
    let place = (float_exponent(x).max(1 - bias) - mantissa as i32) as f64;
    let rounded = (x / place.exp2()).round_ties_even() * place.exp2();
    if rounded != 0.0 && float_exponent(rounded) > bias { f64::INFINITY.copysign(x) } else { rounded }
}

/// The floating-point type a literal takes where `bits` bits are expected.
pub fn float_of_width(bits: u32) -> Option<Ty> {
    match bits {
        16 => Some(Ty::Float { exponent: 5, mantissa: 10 }),
        32 => Some(Ty::Float { exponent: 8, mantissa: 23 }),
        64 => Some(Ty::Float { exponent: 11, mantissa: 52 }),
        _ => None,
    }
}

/// The value these bits are in a floating-point format: the reverse of
/// `format_bits`.
pub fn value_of_bits(bits: u64, exponent: u32, mantissa: u32) -> f64 {
    if (exponent, mantissa) == (11, 52) {
        return f64::from_bits(bits);
    }
    let bias = (1i32 << (exponent - 1)) - 1;
    let largest = (1u64 << exponent) - 1;
    let field = (bits >> mantissa) & largest;
    let fraction = bits & ((1 << mantissa) - 1);
    let magnitude = if field == largest {
        // A NaN keeps its payload, in the high bits.
        f64::from_bits(0x7ff << 52 | fraction << (52 - mantissa))
    } else {
        // Subnormal numbers have no leading 1, and the smallest exponent.
        let places = if field == 0 { fraction } else { fraction | 1 << mantissa };
        places as f64 * ((field.max(1) as i32 - bias - mantissa as i32) as f64).exp2()
    };
    let sign = (bits >> (exponent + mantissa) & 1) << 63;
    f64::from_bits(magnitude.to_bits() | sign)
}

/// Whether the processor computes a floating-point format:
/// `@target.has_float`. An `f16` is computed as an `f32`, then rounded: the
/// result is the same.
pub fn processor_has(exponent: u32, mantissa: u32) -> bool {
    match (exponent, mantissa) {
        (5, 10) | (8, 23) => target().has_f32,
        (11, 52) => target().has_f64,
        _ => false,
    }
}

/// A float that the processor does not compute: `std/types.jack` does.
pub fn in_software(ty: &Ty) -> bool {
    matches!(ty, Ty::Float { exponent, mantissa } if !processor_has(*exponent, *mantissa))
}

/// Whether a format is one of C's, on every target.
pub fn has_format(exponent: u32, mantissa: u32) -> bool {
    matches!((exponent, mantissa), (5, 10) | (8, 23) | (11, 52))
}

/// A format that C does not have: a value is its bits, a `bits(N)`.
pub fn soft_format(ty: &Ty) -> Option<(u32, u32)> {
    match ty {
        Ty::Float { exponent, mantissa } if !has_format(*exponent, *mantissa) => Some((*exponent, *mantissa)),
        _ => None,
    }
}

/// The bits of a value in a floating-point format that holds it.
pub fn format_bits(x: f64, exponent: u32, mantissa: u32) -> u64 {
    if (exponent, mantissa) == (11, 52) {
        return x.to_bits();
    }
    let x = round_to_format(x, exponent, mantissa);
    let bias = (1i32 << (exponent - 1)) - 1;
    let infinity = ((1u64 << exponent) - 1) << mantissa;
    let magnitude = if x.is_nan() {
        let payload = (x.to_bits() & ((1 << 52) - 1)) >> (52 - mantissa);
        infinity | if payload == 0 { 1 << (mantissa - 1) } else { payload }
    } else if x.is_infinite() {
        infinity
    } else if x == 0.0 {
        0
    } else {
        // Counted in last places, the leading 1 of a normal number adds
        // one to the exponent field.
        let power = float_exponent(x).max(1 - bias);
        let places = (x.abs() / ((power - mantissa as i32) as f64).exp2()) as u64;
        (((power + bias - 1) as u64) << mantissa) + places
    };
    (x.is_sign_negative() as u64) << (exponent + mantissa) | magnitude
}

/// The power of two just below a finite value, as `f64` stores it.
fn float_exponent(x: f64) -> i32 {
    ((x.to_bits() >> 52) & 0x7ff) as i32 - 1023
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

#[cfg(test)]
mod tests {
    use super::{format_bits, round_to_format, value_of_bits};

    /// `f32` has the conversions of the host to compare with.
    #[test]
    fn rounding_to_f32_matches_the_host() {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut values = vec![0.0, -0.0, 0.1, 16_777_217.0, 16_777_219.0, 1e300, -1e300, 3.402_823_5e38, 1e-45, 7e-46];
        values.extend([f64::INFINITY, f64::NEG_INFINITY, f32::MIN_POSITIVE as f64, 1.175_494_3e-38, 1e-310]);
        for _ in 0..200_000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            values.push(f64::from_bits(state));
            // Exponents near those of f32, subnormal numbers included.
            values.push(f64::from_bits((state & !(0x7ff << 52)) | ((860 + (state >> 52) % 300) << 52)));
        }
        for x in values.into_iter().filter(|x| !x.is_nan()) {
            assert_eq!(round_to_format(x, 8, 23).to_bits(), (x as f32 as f64).to_bits(), "{x:e}");
            assert_eq!(format_bits(x, 8, 23), (x as f32).to_bits() as u64, "{x:e}");
            let bits = x.to_bits() as u32;
            let (value, host) = (value_of_bits(bits as u64, 8, 23), f32::from_bits(bits));
            assert!(value == host as f64 || host.is_nan() && value.is_nan(), "{bits:#x}");
        }
    }

    #[test]
    fn f16_bits() {
        let cases = [
            (1.0, 0x3c00),
            (-2.5, 0xc100),
            (0.1, 0x2e66),
            (65504.0, 0x7bff),
            (65519.0, 0x7bff),
            (65520.0, 0x7c00),
            (6.103_515_625e-5, 0x0400),
            (5.960_464_477_539_063e-8, 0x0001),
            (2.980_232_238_769_531_3e-8, 0x0000),
            (6.1e-5, 0x03ff),
            (-0.0, 0x8000),
        ];
        for (x, bits) in cases {
            assert_eq!(format_bits(x, 5, 10), bits, "{x:e}");
        }
        // Every f16, NaN with its payload, comes back from its value.
        for bits in 0..=0xffff {
            assert_eq!(format_bits(value_of_bits(bits, 5, 10), 5, 10), bits, "{bits:#x}");
        }
    }
}
