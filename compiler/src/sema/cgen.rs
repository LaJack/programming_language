//! C generation (milestone 6): the checked program as one C file, compiled
//! by clang (see compiler_plan.md, "Decisions").
//!
//! Scalars are C scalars. Structures, unions, arrays and `string(N)` are
//! byte blobs of their exact Jack size and alignment, and every field is
//! read and written through a load or a store that names its offset, width
//! and byte order: the layout is Jack's, never C's. Pointers are
//! `uint8_t*`; slices and `str` are a pointer and a length.
//!
//! The generator walks the program from `main` and the hooks, and emits
//! each function, or each specialization of a generic one, once. It asks
//! the checker for types and the interpreter for comptime values, so the
//! checked program and the generated one cannot disagree. Anything it does
//! not support yet is a compile error that says so, never wrong C.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;

use super::eval::{Mode, is_undefined};
use super::expr::{Builtin, Val};
use super::failures::Fails;
use super::layout::align_at;
use super::operators::Operator;
use super::ty::{Const, Ty, TypeId, in_software, soft_format};
use super::{Binding, Checker, DeclId, Item, LocalKind, TypeKind, decl_name};
use crate::ast::{
    self, ArmBody, BinaryOp, Block, CatchHandler, DeclKind, Expr, ExprKind, FormatPiece, Match, Pattern, Stmt,
    StmtKind, UnaryOp,
};
use crate::source::Span;

const RUNTIME: &str = include_str!("../../runtime/jack.h");

/// The part of the A72's startup that is not Jack, and the memory functions
/// C code calls. The rest is std/startup_a72.jack.
const A72_RUNTIME: &str = include_str!("../../runtime/a72.h");

/// A construct the generator does not handle yet.
pub struct Unsupported {
    pub span: Span,
    pub what: String,
}

type R<T> = Result<T, Unsupported>;

fn unsupported<T>(span: Span, what: impl Into<String>) -> R<T> {
    Err(Unsupported { span, what: what.into() })
}

/// What the generated program runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    /// The computer the compiler runs on, for tests: `int main` calls the
    /// entry point.
    Host,
    /// A bare-metal target: startup code calls the entry point.
    BareMetal,
}

impl Platform {
    pub fn of(target: super::ty::Target) -> Platform {
        if target.is_host() { Platform::Host } else { Platform::BareMetal }
    }
}

/// A C function the program declares, for the stack analysis.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct External {
    pub name: String,
    /// `stack(N)`
    pub declared: u64,
    /// `calls(...)`, by C name.
    pub calls: Vec<String>,
}

/// What the stack analysis needs beyond the code clang generates.
#[derive(Clone, Debug, Default)]
pub struct StackFacts {
    pub externals: Vec<External>,
    /// For each function that calls through a comptime table, the functions
    /// the table holds.
    pub tables: Vec<(String, Vec<String>)>,
    /// Each interrupt handler's C name and level; None when unmaskable.
    pub handlers: Vec<(String, Option<i128>)>,
    /// The region that holds the stack, its origin and its size.
    pub region: (String, u64, u64),
    /// Every region, the same way.
    pub regions: Vec<(String, u64, u64)>,
    /// The region that holds the code, and the initial values of variables.
    pub code_region: String,
    /// What each symbol of the C is in the program: `uart.send`.
    pub names: HashMap<String, String>,
}

/// One function to emit: a declaration, the specialization of the type
/// that names it, and the arguments of its comptime parameters.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FnKey {
    pub decl: DeclId,
    pub instance: Option<TypeId>,
    pub args: Vec<(String, Const)>,
}

/// Where a value lives.
#[derive(Clone, Debug)]
enum Base {
    /// A C variable holding a scalar.
    Scalar(String),
    /// Memory: a `uint8_t*` expression to the value's first byte.
    Mem(String),
}

/// Bits inside a container: a byte, or a backed structure's word.
#[derive(Clone, Debug)]
struct Sub {
    /// The container's size in bytes.
    container: u64,
    /// The first bit, counted from the container's most significant bit.
    start: String,
    width: u64,
}

#[derive(Clone, Debug)]
struct Place {
    base: Base,
    ty: Ty,
    sub: Option<Sub>,
    volatile: bool,
    big: bool,
    /// What its address is known to be a multiple of.
    align: u64,
}

/// A call that can fail: statements that run it, then the variables that
/// hold its error code and its value.
struct Fallible {
    setup: String,
    error: String,
    value: Option<String>,
}

/// What runs when a scope exits: a deferred statement, with whether it
/// runs only on error, or C, such as the end of a critical section.
#[derive(Clone)]
enum Deferred {
    Jack(Stmt, bool),
    C(String),
}

/// Where `break` and `continue` go, and the scopes outside the loop.
#[derive(Clone)]
struct LoopLabels {
    end: String,
    next: String,
    label: Option<String>,
    scopes: usize,
}

/// The bytes of a comptime value, and the addresses the linker fills in, by
/// offset.
struct Data {
    bytes: Vec<u8>,
    addresses: Vec<(usize, String)>,
}

/// The state of a generation.
pub struct Gen {
    pub platform: Platform,
    pub checked: bool,
    pub assertions: bool,
    blobs: BTreeSet<(u64, u64)>,
    protos: String,
    functions: String,
    data: String,
    queue: Vec<FnKey>,
    names: HashMap<FnKey, String>,
    globals: HashMap<DeclId, String>,
    /// Comptime values placed in read-only memory, by value and type.
    constants: HashMap<(Const, Ty), String>,
    /// Function pointer types, by signature, and their C declarations.
    function_types: HashMap<Ty, String>,
    /// Functions that give one that cannot fail the form of one that can.
    adapters: std::collections::HashSet<String>,
    typedefs: String,
    /// Functions that compare two values of a type, field by field.
    equals: HashMap<Ty, String>,
    errors: HashMap<(TypeId, usize), u16>,
    statics: usize,
    tmp: usize,
    // The function being generated.
    defers: Vec<Vec<Deferred>>,
    loops: Vec<LoopLabels>,
    /// Temporaries that live as long as the function's frame.
    held: String,
    /// The function's C name, and whether it calls through a table.
    current: String,
    through_table: bool,
    fails: bool,
    result: bool,
    file: String,
    unsupported: Vec<Unsupported>,
    stack: StackFacts,
}

impl Gen {
    fn temp(&mut self, what: &str) -> String {
        self.tmp += 1;
        format!("jack_{what}{}", self.tmp)
    }

    fn blob(&mut self, size: u64, align: u64) -> String {
        let size = size.max(1);
        self.blobs.insert((size, align));
        format!("jb_{size}_{align}")
    }
}

/// A C string literal holding these bytes.
fn c_string(bytes: &[u8]) -> String {
    let mut out = String::from("\"");
    for &b in bytes {
        match b {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            0x20..=0x7E => out.push(b as char),
            _ => {
                let _ = write!(out, "\\{b:03o}");
            }
        }
    }
    out.push('"');
    out
}

fn slice_literal(bytes: &[u8]) -> String {
    format!("((jack_slice){{(uint8_t *){}, {}}})", c_string(bytes), bytes.len())
}

fn mangle(text: &str) -> String {
    text.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect()
}

/// A module in the names of its functions and globals. Names are joined by
/// `$`, which none of Jack's has, so that no two of them are the same in C:
/// `a.b` is `a$$b`, and the method `S.f` of `a` is `a$S$f`.
fn mangle_module(name: &str) -> String {
    name.split('.').map(mangle).collect::<Vec<_>>().join("$$")
}

/// Whether C can be written several times, and moved after other code: it
/// calls nothing, and reads nothing but names.
fn repeatable(code: &str) -> bool {
    let mut previous = ' ';
    for c in code.chars() {
        if matches!(c, '{' | '[' | '=' | '"') || (c == '(' && (previous.is_ascii_alphanumeric() || previous == '_')) {
            return false;
        }
        previous = c;
    }
    !code.contains("->")
}

/// How many elements a comptime array has.
fn elements(array: &Const) -> u64 {
    match array {
        Const::List(items) => items.len() as u64,
        Const::Filled(_, n) => *n,
        _ => 0,
    }
}

/// A place whose address is computed once, by the declarations returned
/// with it, which come before what uses it.
fn pin(g: &mut Gen, mut place: Place) -> (String, Place) {
    let mut out = String::new();
    if let Base::Mem(ptr) = &place.base
        && !fixed(ptr)
    {
        let name = g.temp("at");
        let _ = write!(out, "uint8_t *{name} = {ptr}; ");
        place.base = Base::Mem(name);
    }
    if let Some(sub) = &mut place.sub
        && !fixed(&sub.start)
    {
        let name = g.temp("bit");
        let _ = write!(out, "unsigned {name} = {}; ", sub.start);
        sub.start = name;
    }
    (out, place)
}

/// What is left of assigning `undefined` to a pinned place: the calls that
/// say where it is.
fn left_as_is(pins: &str, place: &Place) -> String {
    if pins.is_empty() {
        return String::new();
    }
    let base = if let Base::Mem(ptr) = &place.base { ptr } else { "0" };
    let bit = place.sub.as_ref().map_or("0", |sub| &sub.start);
    format!("{{ {pins}(void){base}; (void){bit}; }} ")
}

/// Whether nothing that runs can change what C gives: the address of a
/// variable, or a number.
fn fixed(code: &str) -> bool {
    let whole_variable =
        code.strip_suffix(".b").is_some_and(|n| n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
    let global = code.strip_prefix("((uint8_t *)").and_then(|n| n.strip_suffix(')'));
    whole_variable
        || global.is_some_and(|n| n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$'))
        || code.chars().all(|c| c.is_ascii_digit())
}

/// The type in memory of literals that nothing gives a type: that of a literal
/// alone in C.
fn literal_storage(ty: &Ty) -> Ty {
    match ty {
        Ty::IntLiteral => Ty::Int { signed: true, bits: 64 },
        Ty::FloatLiteral => Ty::Float { exponent: 11, mantissa: 52 },
        Ty::Array(of, n) => Ty::Array(literal_storage(of).into(), *n),
        Ty::Slice(p) => Ty::Slice(super::ty::Pointer { to: literal_storage(&p.to), ..(**p).clone() }.into()),
        other => other.clone(),
    }
}

/// The same for arrays and slices only: a literal alone takes the type of what
/// it meets.
fn of_literals(ty: Ty) -> Ty {
    if matches!(ty, Ty::Array(..) | Ty::Slice(_)) { literal_storage(&ty) } else { ty }
}

impl Checker<'_> {
    /// Generates the program's C, and for a bare-metal target its linker
    /// script; None after reporting what is not supported. The program
    /// must have checked without errors.
    pub fn generate(&mut self, platform: Platform) -> Option<(String, Option<String>)> {
        let mut g = Gen {
            platform,
            checked: super::ty::build().checked,
            assertions: super::ty::build().assertions,
            blobs: BTreeSet::new(),
            protos: String::new(),
            functions: String::new(),
            data: String::new(),
            queue: Vec::new(),
            names: HashMap::new(),
            globals: HashMap::new(),
            constants: HashMap::new(),
            function_types: HashMap::new(),
            adapters: Default::default(),
            typedefs: String::new(),
            equals: HashMap::new(),
            errors: HashMap::new(),
            statics: 0,
            tmp: 0,
            defers: Vec::new(),
            loops: Vec::new(),
            held: String::new(),
            current: String::new(),
            through_table: false,
            fails: false,
            result: false,
            file: String::new(),
            unsupported: Vec::new(),
            stack: StackFacts::default(),
        };
        let root = self.root;
        let Some(Item::Decl(main)) = self.items[root].get("main").copied() else {
            return None;
        };
        let entry = self.fn_name(&mut g, FnKey { decl: main, instance: None, args: Vec::new() });
        let panic = self.gen_panic(&mut g);
        if platform == Platform::BareMetal
            && let Err(u) = self.gen_interrupts(&mut g)
        {
            g.unsupported.push(u);
        }
        let mut before_memory = String::new();
        if let Some(Item::Decl(hook)) = self.items[root].get("early_init").copied() {
            let name = self.fn_name(&mut g, FnKey { decl: hook, instance: None, args: Vec::new() });
            before_memory = format!("    {name}();\n");
        }
        // Functions C calls exist whether Jack calls them or not.
        for id in 0..self.decls.len() {
            let entry = &self.decls[id].decl;
            if entry.qualifiers.export.is_some() && matches!(entry.kind, DeclKind::Function { body: Some(_), .. }) {
                self.fn_name(&mut g, FnKey { decl: id, instance: None, args: Vec::new() });
            }
        }
        // Functions whose stack size an assertion reads exist on their own.
        for (id, span) in self.measured.clone() {
            if platform == Platform::Host {
                g.unsupported.push(Unsupported { span, what: "@f.stack_size on the host".into() });
            }
            let instance = self.decls[id].owner.map(|owner| self.instantiate(owner, Vec::new()));
            self.fn_name(&mut g, FnKey { decl: id, instance, args: Vec::new() });
        }
        let linker_script = match platform {
            Platform::Host => None,
            Platform::BareMetal => match self.linker_script(&mut g) {
                Ok(script) => Some(script),
                Err(u) => {
                    g.unsupported.push(u);
                    None
                }
            },
        };
        while let Some(key) = g.queue.pop() {
            if let Err(u) = self.gen_function(&mut g, &key) {
                g.unsupported.push(u);
            }
        }
        if !g.unsupported.is_empty() {
            for u in std::mem::take(&mut g.unsupported) {
                self.error(u.span, format!("the C generator does not support {} yet", u.what));
            }
            return None;
        }
        let mut out = String::new();
        out.push_str("/* Generated by jackc from Jack sources: do not edit. */\n");
        // What is odd in C and allowed in Jack: an unused local or parameter,
        // a value compared with itself or assigned to itself, a function of
        // C's library declared with Jack's types.
        for warning in [
            "unused-variable",
            "unused-parameter",
            "unused-but-set-variable",
            "unused-but-set-parameter",
            "unused-value",
            "tautological-compare",
            "tautological-constant-out-of-range-compare",
            "self-assign",
            "incompatible-library-redeclaration",
        ] {
            let _ = writeln!(out, "#pragma clang diagnostic ignored \"-W{warning}\"");
        }
        if platform == Platform::BareMetal {
            out.push_str("#define JACK_BARE_METAL 1\n");
        }
        out.push_str(RUNTIME);
        out.push('\n');
        for (size, align) in &g.blobs {
            let _ = writeln!(out, "typedef struct {{ _Alignas({align}) uint8_t b[{size}]; }} jb_{size}_{align};");
        }
        out.push('\n');
        out.push_str(&g.typedefs);
        out.push_str(&g.protos);
        out.push('\n');
        out.push_str(&g.data);
        out.push('\n');
        out.push_str(&g.functions);
        out.push_str(&panic);
        if platform == Platform::Host {
            let _ = writeln!(out, "\nint main(void) {{\n{before_memory}    {entry}();\n}}");
        } else {
            out.push('\n');
            out.push_str(A72_RUNTIME);
            let _ = writeln!(out, "\nvoid jack_before_memory(void) {{\n{before_memory}}}");
            let _ = writeln!(out, "\nJACK_NORETURN void jack_start(void) {{\n    {entry}();\n}}");
        }
        self.collect_stack_facts(&mut g);
        self.stack_facts = std::mem::take(&mut g.stack);
        Some((out, linker_script))
    }

    /// A declaration as a message outside its module names it: `uart.send`,
    /// `main.Queue.push`.
    fn full_name(&self, id: DeclId) -> String {
        let decl = &self.decls[id];
        let of = |id: DeclId| decl_name(&self.decls[id].decl).map(|n| n.name.clone()).unwrap_or_default();
        let owner = decl.owner.map(|o| format!("{}.", of(o))).unwrap_or_default();
        format!("{}.{owner}{}", self.modules[decl.module].name, of(id))
    }

    /// What the stack analysis needs beyond the C: the external functions
    /// with their declared stack and callbacks.
    fn collect_stack_facts(&mut self, g: &mut Gen) {
        // A variable that holds addresses is in a structure of its own.
        let mut name = |symbol: &str, shown: String| {
            g.stack.names.insert(format!("{symbol}$data"), shown.clone());
            g.stack.names.insert(symbol.to_string(), shown);
        };
        for (id, symbol) in &g.globals {
            name(symbol, self.full_name(*id));
        }
        for (key, symbol) in &g.names {
            name(symbol, self.full_name(key.decl));
        }
        for symbol in g.constants.values() {
            name(symbol, "a comptime value".into());
        }
        for (key, name) in g.names.clone() {
            let entry = &self.decls[key.decl];
            let module = entry.module;
            let decl = entry.decl.clone();
            if decl.qualifiers.external.is_none() {
                continue;
            }
            let mut declared = 0;
            let mut calls = Vec::new();
            for (annotation, _) in &decl.qualifiers.annotations {
                match annotation {
                    ast::Annotation::Stack(e) => {
                        let ctx = self.decl_ctx(key.decl);
                        if let Const::Int(n) = self.in_ctx(ctx, |c| c.comptime_eval(e, Some(&Ty::usize()), "")) {
                            declared = n as u64;
                        }
                    }
                    ast::Annotation::Calls(names) => {
                        for name in names {
                            if let Ok(id) = self.called_back(module, name) {
                                calls.push(self.plain_c_name(id));
                            }
                        }
                    }
                    _ => {}
                }
            }
            g.stack.externals.push(External { name, declared, calls });
        }
    }

    /// The interrupt controller's table, from the root's `vectors` hook:
    /// a handler, a priority and a group per interrupt number, and the
    /// controller's addresses, which the chip support library gives (see
    /// "Vector table").
    fn gen_interrupts(&mut self, g: &mut Gen) -> R<()> {
        let root = self.root;
        let Some(Item::Decl(hook)) = self.items[root].get("vectors").copied() else {
            Self::interrupt_table(g, 0, 0, &[]);
            return Ok(());
        };
        let span = self.decls[hook].decl.span;
        let Some(value) = self.global_value(hook) else {
            return unsupported(span, "a vector table that is not known at compile time");
        };
        let Const::Struct(table, _) = &value else { return unsupported(span, "this vector table") };
        let library = self.types[*table].module;
        let address = |c: &mut Self, name: &str| -> R<i128> {
            match c.items[library].get(name).copied() {
                Some(Item::Decl(id)) => match c.global_value(id) {
                    Some(Const::Int(a)) => Ok(a),
                    _ => unsupported(span, format!("{name}, which is not known at compile time")),
                },
                _ => unsupported(span, format!("a chip support library without {name}")),
            }
        };
        let distributor = address(self, "gic_distributor")?;
        let redistributor = address(self, "gic_redistributor")?;
        let entries = Self::table_entries(&value);
        // A line left at the library's default is not enabled: nothing would
        // handle what raised it.
        let defaults = match self.namespace_entry(*table, "default").map(|id| self.global_value(id)) {
            Some(Some(value)) => Self::table_entries(&value),
            _ => Vec::new(),
        };
        let mut lines = Vec::new();
        for (i, entry) in entries.iter().enumerate() {
            let given = entry.filter(|decl| defaults.get(i).copied().flatten() != Some(*decl));
            let Some(decl) = given else {
                lines.push(("0".to_string(), 0, 0));
                continue;
            };
            let name = self.fn_name(g, FnKey { decl, instance: None, args: Vec::new() });
            let priority = self.decls[decl].decl.qualifiers.annotations.iter().find_map(|(a, _)| match a {
                ast::Annotation::Interrupt(p) => Some(p.clone()),
                _ => None,
            });
            // Levels count up, the GIC's priorities count down: level n is
            // 0xF0 - 16n. Unmaskable handlers have the highest, 0, which no
            // priority mask stops; `critical` masks 0x10 and below.
            let (byte, level) = match priority {
                Some(Some(e)) => {
                    let ctx = self.decl_ctx(decl);
                    match self.in_ctx(ctx, |c| c.comptime_eval(&e, Some(&Ty::usize()), "")) {
                        Const::Int(level @ 1..=14) => (0xF0 - 16 * level, Some(level)),
                        Const::Int(level) => {
                            self.error(e.span, format!("this target has priorities 1 to 14, not {level}"));
                            continue;
                        }
                        _ => return unsupported(e.span, "a priority not known at compile time"),
                    }
                }
                Some(None) => (0, None),
                None => return unsupported(span, "a vector that is not an interrupt handler"),
            };
            if !g.stack.handlers.iter().any(|(n, _)| *n == name) {
                g.stack.handlers.push((name.clone(), level));
            }
            lines.push((name, 1, byte));
        }
        Self::interrupt_table(g, distributor, redistributor, &lines);
        Ok(())
    }

    /// What std/startup_a72.jack reads of the vectors hook: for each line of
    /// the GIC its use and its priority; and the only call of the handlers.
    fn interrupt_table(g: &mut Gen, distributor: i128, redistributor: i128, lines: &[(String, u8, i128)]) {
        let n = lines.len();
        let room = n.max(1);
        let handlers: Vec<&str> = lines.iter().map(|l| l.0.as_str()).collect();
        let uses: Vec<String> = lines.iter().map(|(_, what, priority)| format!("{{{what}, {priority}}}")).collect();
        let _ = write!(
            g.data,
            "static void (*const jack_vectors[{room}])(void) = {{{}}};\n\
             static const uint8_t jack_lines[{room}][2] = {{{}}};\n\
             const struct {{ uint64_t distributor, redistributor; const void *lines; uint64_t count; }}\n    \
             jack_interrupt_lines __asm__(\"jack_interrupts\") = {{{distributor:#x}, {redistributor:#x}, jack_lines, {n}}};\n\
             __attribute__((noinline)) void jack_run_handler(uint32_t line) {{\n    \
             if (line >= {n}u) return;\n    \
             /* Volatile: with one handler, clang would put it here, and its\n     \
              * stack could not be told from this function's. */\n    \
             void (*handler)(void) = *(void (*const volatile *)(void))&jack_vectors[line];\n    \
             if (handler) handler();\n}}\n",
            if n == 0 { "0".to_string() } else { handlers.join(", ") },
            if n == 0 { "{0, 0}".to_string() } else { uses.join(", ") },
        );
    }

    /// The linker script, from the root's `memory` hook (see "Memory map").
    fn linker_script(&mut self, g: &mut Gen) -> R<String> {
        let nowhere = Span { start: 0, end: 0 };
        let root = self.root;
        let Some(Item::Decl(hook)) = self.items[root].get("memory").copied() else {
            return unsupported(nowhere, "a bare-metal program without a memory hook");
        };
        let span = self.decls[hook].decl.span;
        let Some(Const::Struct(_, fields)) = self.global_value(hook) else {
            return unsupported(span, "a memory map that is not known at compile time");
        };
        let text = |c: &Const| match c {
            Const::Str(s) => Some(String::from_utf8_lossy(s).into_owned()),
            _ => None,
        };
        let (Some(Const::List(regions)), Some(code), Some(data), Some(stack)) =
            (fields.first(), text(&fields[1]), text(&fields[2]), text(&fields[3]))
        else {
            return unsupported(span, "this memory map");
        };
        g.stack.code_region = code.clone();
        let mut memory = String::from("MEMORY\n{\n");
        for region in regions.iter() {
            let Const::Struct(_, r) = region else { return unsupported(span, "this region") };
            let (Some(name), Const::Int(origin), Const::Int(size), Const::Member(_, kind, _)) =
                (text(&r[0]), &r[1], &r[2], &r[3])
            else {
                return unsupported(span, "a region not known at compile time");
            };
            let placed = (name.clone(), *origin as u64, *size as u64);
            if name == stack {
                g.stack.region = placed.clone();
            }
            g.stack.regions.push(placed);
            let access = if *kind == 0 { "rx" } else { "rwx" };
            let _ = writeln!(memory, "    {name} ({access}) : ORIGIN = {origin:#x}, LENGTH = {size:#x}");
        }
        memory.push_str("}\n");
        // What region("name") places: in a writable region, functions and
        // initial values are copied there at startup.
        let mut extra = String::new();
        let mut copies = String::from("QUAD(LOADADDR(.data)) QUAD(__data_start) QUAD(__data_end)");
        // What the program uses before the caches are on, whose old contents
        // must leave them first: early_init's stack is far below 1 MiB.
        let mut cleaned = String::from(
            "QUAD(__text_start) QUAD(__rodata_end) QUAD(LOADADDR(.data)) QUAD(LOADADDR(.data) + SIZEOF(.data)) \
             QUAD(__data_start) QUAD(__data_region_end) QUAD(MAX(__stack_floor, __stack_top - 0x100000)) QUAD(__stack_top)",
        );
        // What the MMU maps: each region, then the parts that differ.
        let mut maps = String::new();
        let mut parts =
            String::from("QUAD(__text_start) QUAD(__text_end) QUAD(1) QUAD(__rodata_start) QUAD(__rodata_end) QUAD(2)");
        let mut ranges = 2;
        let mut gigabytes = 0;
        for region in regions.iter() {
            let Const::Struct(_, r) = region else { continue };
            let (Const::Int(origin), Const::Int(size), Const::Member(_, kind, _)) = (&r[1], &r[2], &r[3]) else {
                continue;
            };
            if origin % 4096 != 0 || size % 4096 != 0 {
                let name = text(&r[0]).unwrap_or_default();
                return unsupported(span, format!("region {name}, which is not made of whole 4096-byte pages,"));
            }
            if *origin < 0 || origin + size > 1 << 39 {
                let name = text(&r[0]).unwrap_or_default();
                return unsupported(span, format!("region {name}, beyond 512 GiB,"));
            }
            let _ =
                write!(maps, "QUAD({origin:#x}) QUAD({:#x}) QUAD({}) ", origin + size, if *kind == 0 { 2 } else { 0 });
            ranges += 1;
            gigabytes += ((origin + size - 1) >> 30) - (origin >> 30) + 1;
        }
        let mut used: Vec<String> = (0..self.decls.len()).filter_map(|id| self.region_of(id)).map(|r| r.0).collect();
        used.sort();
        used.dedup();
        for (region, writable) in self.regions().unwrap_or_default() {
            if !used.contains(&region) {
                continue;
            }
            let load = if writable { format!(" AT > {code}") } else { String::new() };
            for (part, inputs) in [("code", &["text", "rodata"][..]), ("data", &["data"])] {
                let inputs: String = inputs.iter().map(|i| format!("*(.region.{region}.{i}) ")).collect();
                let name = format!("__region_{region}_{part}");
                let _ = writeln!(
                    extra,
                    "    .region.{region}.{part} : ALIGN(4096) {{ {name}_start = .; {inputs}. = ALIGN(4096); {name}_end = .; }} > {region}{load}"
                );
                if writable {
                    let _ =
                        write!(copies, " QUAD(LOADADDR(.region.{region}.{part})) QUAD({name}_start) QUAD({name}_end)");
                    let _ = write!(
                        cleaned,
                        " QUAD(LOADADDR(.region.{region}.{part})) \
                         QUAD(LOADADDR(.region.{region}.{part}) + SIZEOF(.region.{region}.{part}))"
                    );
                }
            }
            let _ = writeln!(
                extra,
                "    .region.{region}.noinit (NOLOAD) : ALIGN(16) {{ *(.region.{region}.noinit) __region_{region}_end = .; }} > {region}"
            );
            let _ = write!(cleaned, " QUAD(__region_{region}_code_start) QUAD(__region_{region}_end)");
            let _ = write!(parts, " QUAD(__region_{region}_code_start) QUAD(__region_{region}_code_end) QUAD(1)");
            ranges += 1;
        }
        if let Some(Const::List(sections)) = fields.get(4) {
            for section in sections.iter() {
                let Const::Struct(_, s) = section else { continue };
                if let (Some(name), Some(region)) = (text(&s[0]), text(&s[1])) {
                    // Code or data: the compiler does not know which.
                    let id = format!("__section_{}", mangle(&name));
                    let _ = writeln!(
                        extra,
                        "    {name} : ALIGN(4096) {{ {id}_start = .; KEEP(*({name} {name}.*)) . = ALIGN(4096); {id}_end = .; }} > {region}"
                    );
                    let _ = write!(parts, " QUAD({id}_start) QUAD({id}_end) QUAD(3)");
                    let _ = write!(cleaned, " QUAD({id}_start) QUAD({id}_end)");
                    ranges += 1;
                }
            }
        }
        // The first table, one for each GiB that holds a region, and one for
        // each end of a range, which can fall inside a 2 MiB block.
        let tables = (1 + gigabytes + 2 * ranges) * 4096;
        Ok(format!(
            "/* Generated by jackc from the memory hook: do not edit. */\nENTRY(_start)\n{memory}\nSECTIONS\n{{\n    \
             .text : ALIGN(4096) {{ __text_start = .; KEEP(*(.text.start)) *(.text .text.*) . = ALIGN(4096); __text_end = .; }} > {code}\n    \
             .rodata : ALIGN(4096) {{ __rodata_start = .; *(.rodata .rodata.* .got .got.plt) . = ALIGN(16); \
             __copy_start = .; {copies} __copy_end = .; \
             __maps_start = .; {maps}{parts} __maps_end = .; \
             __cleaned_start = .; {cleaned} __cleaned_end = .; \
             __jack_image = .; QUAD(__copy_start) QUAD((__copy_end - __copy_start) / 24) \
             QUAD(__maps_start) QUAD((__maps_end - __maps_start) / 24) QUAD(__bss_start) QUAD(__bss_end) \
             QUAD(__tables_start) QUAD(__tables_end) QUAD(__stack_top) \
             . = ALIGN(4096); __rodata_end = .; }} > {code}\n    \
             .data : ALIGN(4096) {{ __data_start = .; *(.data .data.*) . = ALIGN(16); __data_end = .; }} > {data} AT > {code}\n    \
             .bss (NOLOAD) : ALIGN(16) {{ __bss_start = .; *(.bss .bss.* COMMON) . = ALIGN(16); __bss_end = .; }} > {data}\n    \
             .jack_tables (NOLOAD) : ALIGN(4096) {{ __tables_start = .; . += {tables}; __tables_end = .; }} > {data}\n    \
             .noinit (NOLOAD) : ALIGN(16) {{ *(.noinit .noinit.*) __data_region_end = .; }} > {data}\n{extra}    \
             .jack_floor (NOLOAD) : {{ __stack_floor = .; }} > {stack}\n    \
             __stack_top = ORIGIN({stack}) + LENGTH({stack});\n    \
             /DISCARD/ : {{ *(.comment) *(.note .note.*) *(.eh_frame .eh_frame_hdr) }}\n}}\n"
        ))
    }

    /// The panic handler the runtime calls: the program's hook, or the
    /// standard library's default, which prints through `stdout_write`.
    fn gen_panic(&mut self, g: &mut Gen) -> String {
        let halt = match g.platform {
            Platform::Host => "    extern JACK_NORETURN void exit(int);\n    exit(101);\n",
            Platform::BareMetal => "    for (;;) {\n    }\n",
        };
        let mut body = String::new();
        let root = self.root;
        let hook = |c: &mut Self, name: &str| match c.items[root].get(name).copied() {
            Some(Item::Decl(id)) => Some(id),
            _ => None,
        };
        if let Some(handler) = hook(self, "panic_handler") {
            let name = self.fn_name(g, FnKey { decl: handler, instance: None, args: Vec::new() });
            let Some(Item::Decl(info_decl)) = self.lookup_item(0, "PanicInfo") else { return String::new() };
            let info = self.instantiate(info_decl, Vec::new());
            let layout = self.type_layout(info);
            let size = layout.layout.map_or(1, |l| l.size);
            let align = layout.layout.map_or(1, |l| l.align);
            let blob = g.blob(size, align);
            let offset = |i: usize| layout.fields.get(i).map_or(0, |f| f.0 / 8);
            let _ = write!(
                body,
                "    {blob} info;\n    __builtin_memset(&info, 0, sizeof info);\n    jack_slice m = {{(uint8_t *)message, length}};\n    \
                 jack_slice f = {{(uint8_t *)file, file_length}};\n    __builtin_memcpy(info.b + {}, &m, sizeof m);\n    \
                 __builtin_memcpy(info.b + {}, &f, sizeof f);\n    jack_st(info.b + {}, 4, 0, 4, line);\n    {name}(info.b);\n",
                offset(0),
                offset(1),
                offset(2)
            );
        } else if let Some(write) = hook(self, "stdout_write") {
            let name = self.fn_name(g, FnKey { decl: write, instance: None, args: Vec::new() });
            let _ = write!(
                body,
                "    {name}({});\n    {name}((jack_slice){{(uint8_t *)message, length}});\n    {name}({});\n    \
                 {name}((jack_slice){{(uint8_t *)file, file_length}});\n    {name}({});\n    uint8_t digits[24];\n    \
                 {name}((jack_slice){{digits, jack_fmt_u(digits, line, 10, 0)}});\n    {name}({});\n",
                slice_literal(b"panic: "),
                slice_literal(b" at "),
                slice_literal(b":"),
                slice_literal(b"\n")
            );
        }
        format!(
            "\nJACK_NORETURN void jack_panic_at(const char *message, uintptr_t length, const char *file, \
             uintptr_t file_length, uint32_t line) {{\n    (void)message; (void)length; (void)file; (void)file_length; \
             (void)line;\n    static volatile uint8_t panicking;\n    if (!panicking) {{\n    panicking = 1;\n{body}    }}\n{halt}}}\n"
        )
    }

    // -------------------------------------------------------------- names

    /// A function's C name; the first use queues it for generation.
    fn fn_name(&mut self, g: &mut Gen, key: FnKey) -> String {
        if let Some(name) = g.names.get(&key) {
            return name.clone();
        }
        let special = key.instance.is_some_and(|i| !self.types[i].args.is_empty()) || !key.args.is_empty();
        let suffix = if special { format!("$${}", g.names.len()) } else { String::new() };
        let name = format!("{}{suffix}", self.plain_c_name(key.decl));
        g.names.insert(key.clone(), name.clone());
        g.queue.push(key);
        name
    }

    /// A function's C name, apart from its specialization: its symbol for
    /// C, or a name made of its module, its type and its own.
    pub fn plain_c_name(&self, id: DeclId) -> String {
        let decl = &self.decls[id];
        let q = &decl.decl.qualifiers;
        let base = decl_name(&decl.decl).map(|n| n.name.clone()).unwrap_or_default();
        if let Some(symbol) = q.external.as_ref().or(q.export.as_ref()) {
            return symbol.as_ref().map_or(base, |s| String::from_utf8_lossy(s).into_owned());
        }
        let module = mangle_module(&self.modules[decl.module].name);
        let owner = decl.owner.and_then(|o| decl_name(&self.decls[o].decl)).map(|n| format!("{}$", n.name));
        let twin = if decl.twin > 0 { format!("${}", decl.twin) } else { String::new() };
        let base = super::operators::c_name(&base);
        format!("j_{module}${}{base}{twin}", owner.unwrap_or_default())
    }

    /// The C attribute that places a function or a global in its region.
    fn section_of(&mut self, g: &Gen, id: DeclId, kind: &str) -> String {
        match self.region_of(id) {
            Some((region, _)) if g.platform == Platform::BareMetal => {
                format!(" __attribute__((section(\".region.{region}.{kind}\")))")
            }
            _ => String::new(),
        }
    }

    /// An error's code: every error of the program is numbered once.
    fn error_code(&mut self, g: &mut Gen, item: (TypeId, usize)) -> u16 {
        let next = g.errors.len() as u16 + 1;
        *g.errors.entry(item).or_insert(next)
    }

    fn line(&self, span: Span) -> usize {
        match self.module_starts.get(self.ctx.module) {
            Some(&start) if span.start >= start => {
                self.source_text[start..span.start.min(self.source_text.len())].matches('\n').count() + 1
            }
            _ => 0,
        }
    }

    /// The file and line a panic reports.
    fn whereabouts(&self, g: &Gen, span: Span) -> String {
        format!("{}, {}", c_string(g.file.as_bytes()), self.line(span))
    }

    // -------------------------------------------------------------- types

    fn ctype(&mut self, g: &mut Gen, ty: &Ty, span: Span) -> R<String> {
        Ok(match ty {
            Ty::Void | Ty::Never => "void".into(),
            Ty::Bool | Ty::Char => "uint8_t".into(),
            Ty::Int { signed, bits } => format!("{}int{bits}_t", if *signed { "" } else { "u" }),
            Ty::IntLiteral => "int64_t".into(),
            Ty::Bits(n) => format!("uint{}_t", [8, 16, 32, 64].into_iter().find(|b| b >= n).unwrap_or(64)),
            Ty::Float { exponent: 8, mantissa: 23 } => "float".into(),
            Ty::Float { exponent: 11, mantissa: 52 } | Ty::FloatLiteral => "double".into(),
            Ty::Pointer(_) => "uint8_t *".into(),
            Ty::Slice(_) | Ty::Str => "jack_slice".into(),
            Ty::Named(id) => match self.types[*id].kind {
                TypeKind::Errors => "uint16_t".into(),
                TypeKind::Enum => {
                    let size = self.layout(ty).map_or(1, |l| l.size);
                    format!("uint{}_t", [8, 16, 32, 64].into_iter().find(|b| *b >= size * 8).unwrap_or(64))
                }
                TypeKind::Union if self.optional_pointer(*id) => "uint8_t *".into(),
                TypeKind::Struct | TypeKind::Union => match self.layout(ty) {
                    Some(l) => g.blob(l.size, l.align),
                    None => return unsupported(span, format!("{} without a known layout", self.show(ty))),
                },
                TypeKind::Opaque => return unsupported(span, "an opaque type outside a pointer"),
            },
            Ty::Array(..) | Ty::StringN(_) => match self.layout(ty) {
                Some(l) => g.blob(l.size, l.align),
                None => return unsupported(span, "an array without a known size"),
            },
            Ty::Float { exponent: 5, mantissa: 10 } => "_Float16".into(),
            // The bits of a format computed in software.
            Ty::Float { exponent, mantissa } => return self.ctype(g, &Ty::Bits(1 + exponent + mantissa), span),
            Ty::Function(sig) => {
                if let Some(name) = g.function_types.get(ty) {
                    return Ok(name.clone());
                }
                let ret = self.ctype(g, &sig.returns, span)?;
                let params: Vec<String> = sig.params.iter().map(|p| self.ctype(g, p, span)).collect::<R<_>>()?;
                let mut params = params;
                // Like a function that can fail: the error is returned, and
                // the result goes through a pointer.
                let ret = if sig.fails.is_some() {
                    if sig.returns != Ty::Void {
                        params.push(format!("{ret} *"));
                    }
                    "uint16_t".to_string()
                } else {
                    ret
                };
                let params = if params.is_empty() { "void".to_string() } else { params.join(", ") };
                let name = format!("jf_{}", g.function_types.len());
                let _ = writeln!(g.typedefs, "typedef {ret} (*{name})({params});");
                g.function_types.insert(ty.clone(), name.clone());
                name
            }
            other => return unsupported(span, format!("values of type {}", self.show(other))),
        })
    }

    pub fn is_blob(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Array(..) | Ty::StringN(_) => true,
            Ty::Named(id) => {
                matches!(self.types[*id].kind, TypeKind::Struct | TypeKind::Union) && !self.optional_pointer(*id)
            }
            _ => false,
        }
    }

    /// The type of an expression, as the checker sees it here.
    pub fn ty_of(&mut self, e: &Expr, expected: Option<&Ty>) -> Ty {
        let ty = self.quiet_type_as(e, expected);
        if expected.is_none() { of_literals(ty) } else { ty }
    }

    fn quiet_type_as(&mut self, e: &Expr, expected: Option<&Ty>) -> Ty {
        let saved = self.diags.len();
        let flow = std::mem::take(&mut self.flow);
        let failures = self.failures.len();
        let ty = self.value_of(e, expected).ty;
        self.diags.truncate(saved);
        self.flow = flow;
        self.failures.truncate(failures);
        self.receiver = None;
        ty
    }

    /// Whether a value is known here, so that finding it does nothing.
    fn is_constant(&mut self, e: &Expr) -> bool {
        if matches!(e.kind, ExprKind::Call(..) | ExprKind::Catch { .. } | ExprKind::Try(_)) {
            return false;
        }
        let saved = self.diags.len();
        let folded = self.eval(e, None, Mode::Fold);
        self.diags.truncate(saved);
        folded.is_ok_and(|tv| {
            matches!(tv.ty, Ty::Array(..) | Ty::Slice(_) | Ty::IntLiteral | Ty::FloatLiteral)
                && !matches!(tv.value, Const::Unknown | Const::Undefined)
        })
    }

    /// What a callee or a name denotes, without reporting.
    pub fn val_of(&mut self, e: &Expr) -> Val {
        let saved = self.diags.len();
        let flow = std::mem::take(&mut self.flow);
        let failures = self.failures.len();
        let val = self.check_expr(e, None);
        self.diags.truncate(saved);
        self.flow = flow;
        self.failures.truncate(failures);
        self.receiver = None;
        val
    }

    pub fn struct_big(&self, id: TypeId) -> bool {
        let Some(decl) = self.types[id].decl else { return false };
        self.decls[decl]
            .decl
            .qualifiers
            .annotations
            .iter()
            .any(|(a, _)| matches!(a, ast::Annotation::ByteOrder(o) if o.name == "big"))
    }

    /// Whether a type is a word stored in big-endian order: `from` keeps the
    /// value of the word, so it swaps its bytes.
    pub fn word_is_big(&self, ty: &Ty) -> bool {
        matches!(ty, Ty::Named(id) if self.types[*id].kind == TypeKind::Struct
            && self.types[*id].backing.is_some()
            && self.struct_big(*id))
    }

    // ---------------------------------------------------------- functions

    fn gen_function(&mut self, g: &mut Gen, key: &FnKey) -> R<()> {
        let entry = self.decls[key.decl].decl.clone();
        let DeclKind::Function { params, body, .. } = &entry.kind else { return Ok(()) };
        let name = g.names[key].clone();
        let info = self.signature_of(key.decl, key.instance, &key.args);
        let returns = info.returns.clone();
        let fails = !matches!(self.fn_fails(key.decl), Fails::Cannot);
        let module = self.decls[key.decl].module;
        let ret = self.ctype(g, &returns, entry.span)?;
        let mut ctx = self.function_ctx(key.decl, key.instance);
        let mut scope = HashMap::new();
        let mut cparams = Vec::new();
        // What C passes, without its spare bits.
        let from_c = self.called_by_c(key.decl);
        let mut received = String::new();
        for (param, pinfo) in params.iter().zip(&info.params) {
            let pname = &param.name.name;
            let ty = pinfo.ty.clone();
            if pinfo.comptime {
                scope.insert(pname.clone(), self.param_binding(pname, &ty, pinfo.type_param, &key.args));
                continue;
            }
            let ct = self.ctype(g, &ty, param.ty.span)?;
            cparams.push(format!("{ct} l_{pname}"));
            if from_c {
                let (raw, name) = (format!("l_{pname}"), &param.name);
                let value = self.without_spare(g, &ty, &raw, name.span)?;
                if value != raw {
                    let _ = writeln!(received, "    {raw} = {value};");
                }
            }
            scope.insert(
                pname.clone(),
                Binding::Local {
                    ty,
                    mutable: false,
                    value: None,
                    span: param.name.span,
                    align: None,
                    kind: LocalKind::Param,
                },
            );
        }
        let external = entry.qualifiers.external.is_some();
        let result = fails && returns != Ty::Void;
        if result {
            cparams.push(format!("{ret} *jack_result"));
        }
        let cret = if fails { "uint16_t".to_string() } else { ret.clone() };
        let noreturn = if returns == Ty::Never { "JACK_NORETURN " } else { "" };
        let linkage = if external || entry.qualifiers.export.is_some() { "" } else { "static " };
        let signature = format!(
            "{noreturn}{linkage}{cret} {name}({})",
            if cparams.is_empty() { "void".to_string() } else { cparams.join(", ") }
        );
        let mut attributes = self.section_of(g, key.decl, "text");
        if !attributes.is_empty() {
            attributes.push_str(" __attribute__((noinline))");
        }
        if self.measured.iter().any(|(id, _)| *id == key.decl) {
            attributes.push_str(" __attribute__((used))");
        }
        let Some(body) = body.as_ref().filter(|_| !external) else {
            let _ = writeln!(g.protos, "{signature}{attributes};");
            return Ok(());
        };
        ctx.scopes.push(scope);
        ctx.returns = Some(returns.clone());
        let file = format!("{}.jack", self.modules[module].name.replace('.', "/"));
        let saved = (std::mem::take(&mut g.defers), std::mem::take(&mut g.loops), g.fails, g.result);
        g.fails = fails;
        g.result = result;
        g.file = file;
        g.held.clear();
        g.current = name.clone();
        g.through_table = false;
        let code = self.in_ctx(ctx, |c| c.gen_block(g, body, 1));
        (g.defers, g.loops, g.fails, g.result) = saved;
        // A call through a table stays in its function: the stack analysis
        // knows what it can reach there.
        if g.through_table {
            attributes.push_str(" __attribute__((noinline))");
        }
        let _ = writeln!(g.protos, "{signature}{attributes};");
        let mut code = format!("{}{received}{}", g.held, code?);
        if fails {
            code.push_str("    return 0;\n");
        } else if !matches!(returns, Ty::Void) {
            code.push_str("    __builtin_unreachable();\n");
        }
        let _ = write!(g.functions, "\n{signature} {{\n{code}}}\n");
        Ok(())
    }

    // --------------------------------------------------------- statements

    fn gen_block(&mut self, g: &mut Gen, block: &Block, depth: usize) -> R<String> {
        self.gen_block_with(g, block, depth, Vec::new())
    }

    /// A block whose scope starts with what it runs on exit.
    fn gen_block_with(&mut self, g: &mut Gen, block: &Block, depth: usize, exits: Vec<Deferred>) -> R<String> {
        self.ctx.scopes.push(HashMap::new());
        g.defers.push(exits);
        let mut out = String::new();
        let mut result = Ok(());
        for stmt in &block.items {
            match self.gen_stmt(g, stmt, depth) {
                Ok(code) => out.push_str(&code),
                Err(u) => {
                    result = Err(u);
                    break;
                }
            }
        }
        let defers = g.defers.pop().unwrap_or_default();
        if result.is_ok() {
            for deferred in defers.iter().rev() {
                match deferred {
                    Deferred::Jack(stmt, false) => out.push_str(&self.gen_stmt(g, stmt, depth)?),
                    Deferred::Jack(_, true) => {}
                    Deferred::C(code) => out.push_str(&format!("{}{code}", "    ".repeat(depth))),
                }
            }
        }
        self.ctx.scopes.pop();
        result.map(|_| out)
    }

    /// The deferred statements of the scopes from `from` outward, run on a
    /// path that leaves them; `failing` runs errdefers too.
    fn gen_defers(&mut self, g: &mut Gen, from: usize, failing: bool, depth: usize) -> R<String> {
        let mut out = String::new();
        let scopes: Vec<Vec<Deferred>> = g.defers[from..].to_vec();
        for scope in scopes.iter().rev() {
            for deferred in scope.iter().rev() {
                match deferred {
                    Deferred::Jack(stmt, on_error) if !on_error || failing => {
                        out.push_str(&self.gen_stmt(g, stmt, depth)?)
                    }
                    Deferred::Jack(..) => {}
                    Deferred::C(code) => out.push_str(&format!("{}{code}", "    ".repeat(depth))),
                }
            }
        }
        Ok(out)
    }

    pub fn bind_local(&mut self, name: &ast::Ident, ty: Ty, mutable: bool, value: Option<Const>, kind: LocalKind) {
        if let Some(scope) = self.ctx.scopes.last_mut() {
            scope.insert(name.name.clone(), Binding::Local { ty, mutable, value, span: name.span, align: None, kind });
        }
    }

    fn gen_stmt(&mut self, g: &mut Gen, stmt: &Stmt, depth: usize) -> R<String> {
        let pad = "    ".repeat(depth);
        Ok(match &stmt.kind {
            StmtKind::Decl(decl) => {
                let DeclKind::Var { ty, name, init } = &decl.kind else {
                    return unsupported(stmt.span, "a declaration inside a function");
                };
                let t = self.resolve_type(ty);
                let comptime = decl.qualifiers.comptime;
                let mutable = decl.qualifiers.mutable || decl.qualifiers.shared;
                if comptime {
                    let value = self.comptime_init(init.as_ref(), &t);
                    self.bind_local(name, t.clone(), mutable, Some(value.clone()), LocalKind::Local);
                    // It has no storage: each use is its value.
                    if value == Const::Unknown {
                        return unsupported(
                            stmt.span,
                            format!("{}, whose value the compiler cannot compute", name.name),
                        );
                    }
                    return Ok(String::new());
                }
                let ct = self.ctype(g, &t, ty.span)?;
                let align = match self.align_annotation(&decl.qualifiers.annotations) {
                    Some(n) if self.layout(&t).is_some_and(|l| n > l.align) => format!("_Alignas({n}) "),
                    _ => String::new(),
                };
                let code = match init {
                    Some(Expr { kind: ExprKind::Undefined, .. }) | None => {
                        format!("{pad}{align}{ct} l_{};\n", name.name)
                    }
                    Some(init) => {
                        let value = self.gen_expr(g, init, Some(&t))?;
                        format!("{pad}{align}{ct} l_{} = {value};\n", name.name)
                    }
                };
                self.bind_local(name, t, mutable, None, LocalKind::Local);
                code
            }
            // A constant does nothing.
            StmtKind::Discard(e) if self.is_constant(e) => String::new(),
            StmtKind::Expr(e) | StmtKind::Discard(e) => {
                // Nothing gives a type to literals.
                let own = self.quiet_type_as(e, None);
                let ty = Some(literal_storage(&own)).filter(|t| *t != own);
                let code = self.gen_expr(g, e, ty.as_ref())?;
                format!("{pad}(void)({code});\n")
            }
            StmtKind::Assign { target, op, value } => match self.assign_comptime(stmt, target) {
                // Done now: what follows uses the new value.
                Some(Const::Unknown) => return unsupported(stmt.span, "an assignment the compiler cannot compute"),
                Some(_) => String::new(),
                None => self.gen_assign(g, target, *op, value, &pad, stmt.span)?,
            },
            StmtKind::If { condition, then, otherwise } => {
                let c = self.gen_expr(g, condition, Some(&Ty::Bool))?;
                let mut out = format!("{pad}if ({c}) {{\n{}", self.gen_block(g, then, depth + 1)?);
                if let Some(otherwise) = otherwise {
                    let _ = write!(out, "{pad}}} else {{\n{}", self.gen_stmt(g, otherwise, depth + 1)?);
                }
                format!("{out}{pad}}}\n")
            }
            // Only the taken branch is compiled.
            StmtKind::ComptimeIf { condition, then, otherwise } => {
                match self.comptime_eval(condition, Some(&Ty::Bool), "") {
                    Const::Bool(true) => format!("{pad}{{\n{}{pad}}}\n", self.gen_block(g, then, depth + 1)?),
                    Const::Bool(false) => match otherwise {
                        Some(otherwise) => self.gen_stmt(g, otherwise, depth)?,
                        None => String::new(),
                    },
                    _ => return unsupported(condition.span, "a comptime condition that is not known"),
                }
            }
            StmtKind::Block(block) => format!("{pad}{{\n{}{pad}}}\n", self.gen_block(g, block, depth + 1)?),
            // Masks interrupts, and restores the previous state on every
            // exit of the block.
            StmtKind::Critical(block) => {
                let state = g.temp("masked");
                let exit = Deferred::C(format!("jack_critical_exit({state});\n"));
                let inner = self.gen_block_with(g, block, depth + 1, vec![exit])?;
                format!("{pad}{{\n{pad}    uint64_t {state} = jack_critical_enter();\n{inner}{pad}}}\n")
            }
            StmtKind::While { label, condition, body } => {
                let id = g.temp("loop");
                g.loops.push(labels(&id, label.as_ref(), g.defers.len()));
                let c = self.gen_expr(g, condition, Some(&Ty::Bool))?;
                let inner = self.gen_block(g, body, depth + 1)?;
                g.loops.pop();
                format!(
                    "{pad}for (;;) {{\n{pad}    if (!({c})) break;\n{inner}{pad}{id}_continue: __attribute__((unused));\n{pad}}}\n{pad}{id}_break: __attribute__((unused));\n"
                )
            }
            StmtKind::Loop { label, body } => {
                let id = g.temp("loop");
                g.loops.push(labels(&id, label.as_ref(), g.defers.len()));
                let inner = self.gen_block(g, body, depth + 1)?;
                g.loops.pop();
                format!(
                    "{pad}for (;;) {{\n{inner}{pad}{id}_continue: __attribute__((unused));\n{pad}}}\n{pad}{id}_break: __attribute__((unused));\n"
                )
            }
            StmtKind::For(f) => self.gen_for(g, f, depth)?,
            StmtKind::Match(m) => self.gen_match_stmt(g, m, depth)?,
            StmtKind::Return(value) => {
                let mut out = String::new();
                let returns = self.ctx.returns.clone().unwrap_or(Ty::Void);
                let held = match value {
                    Some(v) => {
                        let ct = self.ctype(g, &returns, v.span)?;
                        let code = self.gen_expr(g, v, Some(&returns))?;
                        let _ = writeln!(out, "{pad}{ct} jack_return = {code};");
                        true
                    }
                    None => false,
                };
                out.push_str(&self.gen_defers(g, 0, false, depth)?);
                match (g.fails, held && g.result) {
                    (true, true) => {
                        let _ = writeln!(out, "{pad}*jack_result = jack_return;\n{pad}return 0;");
                    }
                    (true, false) => {
                        let _ = writeln!(out, "{pad}return 0;");
                    }
                    (false, _) if held => {
                        let _ = writeln!(out, "{pad}return jack_return;");
                    }
                    (false, _) => {
                        let _ = writeln!(out, "{pad}return;");
                    }
                }
                format!("{pad}{{\n{out}{pad}}}\n")
            }
            StmtKind::Fail(e) => {
                let code = self.gen_expr(g, e, None)?;
                let defers = self.gen_defers(g, 0, true, depth + 1)?;
                format!(
                    "{pad}{{\n{pad}    uint16_t jack_error = {code};\n{defers}{pad}    return jack_error;\n{pad}}}\n"
                )
            }
            StmtKind::Break(label) | StmtKind::Continue(label) => {
                let wanted = label.as_ref().map(|l| l.name.as_str());
                let Some(target) =
                    g.loops.iter().rev().find(|l| wanted.is_none() || l.label.as_deref() == wanted).cloned()
                else {
                    return unsupported(stmt.span, "a jump outside a loop");
                };
                let defers = self.gen_defers(g, target.scopes, false, depth)?;
                let to = if matches!(stmt.kind, StmtKind::Break(_)) { target.end } else { target.next };
                format!("{defers}{pad}goto {to};\n")
            }
            StmtKind::Defer { on_error, body } => {
                if let Some(scope) = g.defers.last_mut() {
                    scope.push(Deferred::Jack((**body).clone(), *on_error));
                }
                String::new()
            }
            StmtKind::Elided => return unsupported(stmt.span, "code left out with ..."),
        })
    }

    fn gen_assign(
        &mut self,
        g: &mut Gen,
        target: &Expr,
        op: ast::AssignOp,
        value: &Expr,
        pad: &str,
        span: Span,
    ) -> R<String> {
        let place = self.gen_place(g, target)?;
        let ty = place.ty.clone();
        // The place comes first, and once: C would not say so.
        let (pins, place) = pin(g, place);
        // Nothing is written; the calls of the place are still made.
        if op == ast::AssignOp::Assign && is_undefined(value) {
            let calls = left_as_is(&pins, &place);
            return Ok(if calls.is_empty() { calls } else { format!("{pad}{calls}\n") });
        }
        let code = if op == ast::AssignOp::Assign {
            self.gen_expr(g, value, Some(&ty))?
        } else {
            let current = self.load_place(g, &place, span)?;
            let operand = self.gen_expr(g, value, Some(&ty))?;
            let binary = super::eval::compound(op);
            match self.declared_operator(binary, &ty) {
                Some(operator) => self.operator_call(g, operator, &ty, &current, &operand, span)?,
                None => self.arithmetic(g, binary, &ty, &current, &operand, span)?,
            }
        };
        let store = self.store_place(g, &place, &code, span)?;
        Ok(if pins.is_empty() { format!("{pad}{store}\n") } else { format!("{pad}{{ {pins}{store} }}\n") })
    }

    fn gen_for(&mut self, g: &mut Gen, f: &ast::For, depth: usize) -> R<String> {
        let pad = "    ".repeat(depth);
        if f.comptime {
            return self.gen_comptime_for(g, f, depth);
        }
        let id = g.temp("loop");
        self.ctx.scopes.push(HashMap::new());
        let declared = self.resolve_type(&f.element.0);
        let element = &f.element.1.name;
        let mut head = String::new();
        let mut first = String::new();
        let index_name = match &f.index {
            Some((ty, name)) => {
                let t = self.resolve_type(ty);
                self.bind_local(name, t, false, None, LocalKind::LoopVar);
                format!("l_{}", name.name)
            }
            None => format!("{id}_i"),
        };
        if let Some(end) = &f.range_end {
            let ct = self.ctype(g, &declared, f.element.0.span)?;
            let low = self.gen_expr(g, &f.source, Some(&declared))?;
            let high = self.gen_expr(g, end, Some(&declared))?;
            let _ = writeln!(
                head,
                "{pad}for ({ct} l_{element} = {low}, {id}_end = {high}; l_{element} < {id}_end; l_{element}++) {{"
            );
            self.bind_local(&f.element.1, declared, false, None, LocalKind::LoopVar);
        } else {
            let expected = self.loop_source(f, &declared);
            let source_ty = self.ty_of(&f.source, expected.as_ref());
            let elem_ty = match &source_ty {
                Ty::Array(of, _) => (**of).clone(),
                Ty::Slice(p) => p.to.clone(),
                Ty::Str => Ty::Char,
                _ => return unsupported(f.source.span, "a loop over this source"),
            };
            let es = self.layout(&elem_ty).map_or(1, |l| l.size);
            // Each element is read as the source says it is.
            let volatile = match &source_ty {
                Ty::Slice(p) => p.volatile || p.shared,
                Ty::Array(..) => self.gen_place(g, &f.source).is_ok_and(|place| place.volatile),
                _ => false,
            };
            let (ptr, len) = match &source_ty {
                Ty::Array(of, n) => {
                    let view = Ty::slice((**of).clone(), super::ty::Access::In);
                    let s = self.gen_slice(g, &f.source, &source_ty, &view)?;
                    (format!("({s}).ptr"), n.to_string())
                }
                _ => {
                    let s = self.gen_expr(g, &f.source, None)?;
                    let _ = writeln!(head, "{pad}jack_slice {id}_s = {s};");
                    (format!("{id}_s.ptr"), format!("{id}_s.len"))
                }
            };
            let _ = write!(
                head,
                "{pad}uint8_t *{id}_p = {ptr};\n{pad}for (uintptr_t {index_name} = 0; {index_name} < {len}; {index_name}++) {{\n"
            );
            let at = format!("({id}_p + {index_name} * {es})");
            let elem_place = Place {
                align: self.align_of(&elem_ty),
                base: Base::Mem(at.clone()),
                ty: elem_ty.clone(),
                sub: None,
                volatile,
                big: false,
            };
            if let Ty::Pointer(_) = declared {
                let _ = writeln!(first, "{pad}    uint8_t *l_{element} = {at};");
            } else {
                let ct = self.ctype(g, &elem_ty, f.element.0.span)?;
                let value = self.load_place(g, &elem_place, f.source.span)?;
                let _ = writeln!(first, "{pad}    {ct} l_{element} = {value};");
            }
            self.bind_local(&f.element.1, declared, false, None, LocalKind::LoopVar);
        }
        g.loops.push(labels(&id, f.label.as_ref(), g.defers.len()));
        let inner = self.gen_block(g, &f.body, depth + 1);
        g.loops.pop();
        self.ctx.scopes.pop();
        let inner = inner?;
        Ok(format!(
            "{head}{first}{inner}{pad}{id}_continue: __attribute__((unused));\n{pad}}}\n{pad}{id}_break: __attribute__((unused));\n"
        ))
    }

    /// `comptime for`: the body is emitted once per element, with the
    /// element as a comptime value.
    fn gen_comptime_for(&mut self, g: &mut Gen, f: &ast::For, depth: usize) -> R<String> {
        let pad = "    ".repeat(depth);
        let declared = self.resolve_type(&f.element.0);
        let elements = match self.comptime_eval(&f.source, None, "") {
            Const::List(items) => (*items).clone(),
            _ => return unsupported(f.source.span, "a comptime for over values that are not known"),
        };
        let id = g.temp("loop");
        let mut out = String::new();
        for (i, element) in elements.into_iter().enumerate() {
            self.ctx.scopes.push(HashMap::new());
            if let Some((ty, name)) = &f.index {
                let t = self.resolve_type(ty);
                self.bind_local(name, t, false, Some(Const::Int(i as i128)), LocalKind::LoopVar);
            }
            match (&declared, element) {
                (Ty::Type, Const::Type(t)) => {
                    let scope = self.ctx.scopes.last_mut().unwrap();
                    scope.insert(f.element.1.name.clone(), Binding::TypeParam(t));
                }
                (_, v) => self.bind_local(&f.element.1, declared.clone(), false, Some(v), LocalKind::LoopVar),
            }
            let mut target = labels(&id, f.label.as_ref(), g.defers.len());
            target.next = format!("{id}_{i}_continue");
            let next = target.next.clone();
            g.loops.push(target);
            let inner = self.gen_block(g, &f.body, depth + 1);
            g.loops.pop();
            self.ctx.scopes.pop();
            let _ = write!(out, "{pad}{{\n{}{pad}{next}: __attribute__((unused));\n{pad}}}\n", inner?);
        }
        let _ = writeln!(out, "{pad}{id}_break: __attribute__((unused));");
        Ok(out)
    }

    // -------------------------------------------------------------- match

    /// The condition that a pattern matches the scrutinee held in `s`, and
    /// the binding it makes.
    fn pattern_test(
        &mut self,
        g: &mut Gen,
        pattern: &Pattern,
        s: &str,
        place: Option<&Place>,
        ty: &Ty,
    ) -> R<(String, Option<String>)> {
        if let Ty::Named(id) = ty
            && self.types[*id].kind == TypeKind::Union
        {
            let id = *id;
            let (member, binding) = match pattern {
                Pattern::Value(e) => (e, None),
                Pattern::Binding { member, ty: bty, name } => (member, Some((bty, name))),
                Pattern::Range { .. } => return unsupported(Span { start: 0, end: 0 }, "a range on a union"),
            };
            let Const::Member(_, index, None) = self.comptime_eval(member, Some(ty), "") else {
                return unsupported(member.span, "this union pattern");
            };
            if self.optional_pointer(id) {
                let name = self.members(id)[index].name.clone().unwrap_or_default();
                let test = if name == "none" { format!("{s} == 0") } else { format!("{s} != 0") };
                let bind = match binding {
                    Some((bty, n)) => {
                        let t = self.resolve_type(bty);
                        self.bind_local(n, t, false, None, LocalKind::Binding);
                        Some(format!("uint8_t *l_{} = {s};", n.name))
                    }
                    None => None,
                };
                return Ok((test, bind));
            }
            let Some(place) = place else { return unsupported(member.span, "a match on a union value") };
            let tag = self.union_tag(g, place, id)?;
            let value = self.tag_value(id, index);
            let bind = match binding {
                Some((bty, n)) => {
                    let declared = self.resolve_type(bty);
                    let payload = self.union_payload(place, id, index);
                    let code = if let Ty::Pointer(_) = declared {
                        let Base::Mem(ptr) = &payload.base else { return unsupported(n.span, "this binding") };
                        format!("uint8_t *l_{} = {ptr};", n.name)
                    } else {
                        let ct = self.ctype(g, &declared, bty.span)?;
                        let v = self.load_place(g, &payload, bty.span)?;
                        format!("{ct} l_{} = {v};", n.name)
                    };
                    self.bind_local(n, declared, false, None, LocalKind::Binding);
                    Some(code)
                }
                None => None,
            };
            return Ok((format!("{tag} == {value}"), bind));
        }
        match pattern {
            Pattern::Value(e) => {
                let v = self.gen_expr(g, e, Some(ty))?;
                Ok((format!("{s} == {v}"), None))
            }
            Pattern::Range { low, high, inclusive } => {
                let mut tests = Vec::new();
                if let Some(low) = low {
                    tests.push(format!("{s} >= {}", self.gen_expr(g, low, Some(ty))?));
                }
                if let Some(high) = high {
                    let op = if *inclusive { "<=" } else { "<" };
                    tests.push(format!("{s} {op} {}", self.gen_expr(g, high, Some(ty))?));
                }
                Ok((tests.join(" && "), None))
            }
            Pattern::Binding { member, .. } => unsupported(member.span, "a binding on this type"),
        }
    }

    /// Evaluates a match's scrutinee once: its value in a variable, and its
    /// place when it is a union.
    fn scrutinee(&mut self, g: &mut Gen, m: &Match, pad: &str) -> R<(String, String, Ty, Option<Place>)> {
        let ty = self.ty_of(&m.scrutinee, None);
        let s = g.temp("s");
        let mut setup = String::new();
        let place = if self.is_blob(&ty) {
            let place = match self.gen_place(g, &m.scrutinee) {
                // Each arm looks at it: it is found once.
                Ok(p) => {
                    let (pins, place) = pin(g, p);
                    if !pins.is_empty() {
                        let _ = writeln!(setup, "{pad}{pins}");
                    }
                    place
                }
                Err(_) => {
                    let ct = self.ctype(g, &ty, m.scrutinee.span)?;
                    let v = self.gen_expr(g, &m.scrutinee, None)?;
                    let _ = writeln!(setup, "{pad}{ct} {s}_v = {v};");
                    Place {
                        align: self.align_of(&ty),
                        base: Base::Mem(format!("{s}_v.b")),
                        ty: ty.clone(),
                        sub: None,
                        volatile: false,
                        big: false,
                    }
                }
            };
            let _ = writeln!(setup, "{pad}int {s} = 0; (void){s};");
            Some(place)
        } else {
            // An error that `catch` names may be of several sets: it is a
            // code, as in every set.
            let caught = matches!(&m.scrutinee.kind, ExprKind::Name(n) if ty.is_unknown()
                && matches!(self.lookup_binding(n), Some(Binding::Local { kind: LocalKind::Binding, .. })));
            let ct = if caught { "uint16_t".into() } else { self.ctype(g, &ty, m.scrutinee.span)? };
            let v = self.gen_expr(g, &m.scrutinee, None)?;
            let _ = writeln!(setup, "{pad}{ct} {s} = {v};");
            None
        };
        Ok((setup, s, ty, place))
    }

    fn gen_match_stmt(&mut self, g: &mut Gen, m: &Match, depth: usize) -> R<String> {
        let pad = "    ".repeat(depth);
        if m.comptime {
            let Some(arm) = self.comptime_arm(m) else { return unsupported(m.span, "a comptime match not known") };
            return self.gen_arm(g, &m.arms[arm].body, depth, None);
        }
        let (setup, s, ty, place) = self.scrutinee(g, m, &format!("{pad}    "))?;
        let mut out = format!("{pad}{{\n{setup}");
        let mut first = true;
        for arm in &m.arms {
            self.ctx.scopes.push(HashMap::new());
            let mut tests = Vec::new();
            let mut binds = Vec::new();
            for pattern in &arm.patterns {
                let (test, bind) = self.pattern_test(g, pattern, &s, place.as_ref(), &ty)?;
                tests.push(test);
                binds.extend(bind);
            }
            let condition = join_tests(&tests);
            let keyword = if first { "if" } else { "else if" };
            first = false;
            let body = self.gen_arm(g, &arm.body, depth + 2, None)?;
            let binds: String = binds.iter().map(|b| format!("{pad}        {b}\n")).collect();
            let _ = write!(out, "{pad}    {keyword} ({condition}) {{\n{binds}{body}{pad}    }}\n");
            self.ctx.scopes.pop();
        }
        let _ = writeln!(out, "{pad}}}");
        Ok(out)
    }

    /// An arm's body. With `result`, an expression arm assigns its value
    /// to that variable.
    fn gen_arm(&mut self, g: &mut Gen, body: &ArmBody, depth: usize, result: Option<(&str, &Ty)>) -> R<String> {
        let pad = "    ".repeat(depth);
        let stmt = |kind: StmtKind| Stmt { kind, span: Span { start: 0, end: 0 } };
        match body {
            ArmBody::Expr(e) => match result {
                Some((var, ty)) => {
                    let v = self.gen_expr(g, e, Some(ty))?;
                    Ok(format!("{pad}{var} = {v};\n"))
                }
                None => {
                    let v = self.gen_expr(g, e, None)?;
                    Ok(format!("{pad}(void)({v});\n"))
                }
            },
            ArmBody::Block(block) => Ok(format!("{pad}{{\n{}{pad}}}\n", self.gen_block(g, block, depth + 1)?)),
            ArmBody::Fail(e) => self.gen_stmt(g, &Stmt { kind: StmtKind::Fail(e.clone()), span: e.span }, depth),
            ArmBody::Return(v) => self.gen_stmt(g, &stmt(StmtKind::Return(v.clone())), depth),
            ArmBody::Break(l) => self.gen_stmt(g, &stmt(StmtKind::Break(l.clone())), depth),
            ArmBody::Continue(l) => self.gen_stmt(g, &stmt(StmtKind::Continue(l.clone())), depth),
        }
    }

    fn gen_match_expr(&mut self, g: &mut Gen, m: &Match, expected: Option<&Ty>, span: Span) -> R<String> {
        let ty = match expected {
            Some(t) if !t.is_unknown() => t.clone(),
            _ => self.ty_of(&Expr { kind: ExprKind::Match(Box::new(m.clone())), span }, None),
        };
        let ct = self.ctype(g, &ty, span)?;
        let r = g.temp("r");
        let (setup, s, sty, place) = self.scrutinee(g, m, "")?;
        let mut out = format!("({{ {ct} {r}; __builtin_memset(&{r}, 0, sizeof {r}); {setup}");
        let mut first = true;
        for arm in &m.arms {
            self.ctx.scopes.push(HashMap::new());
            let mut tests = Vec::new();
            let mut binds = Vec::new();
            for pattern in &arm.patterns {
                let (test, bind) = self.pattern_test(g, pattern, &s, place.as_ref(), &sty)?;
                tests.push(test);
                binds.extend(bind);
            }
            let condition = join_tests(&tests);
            let keyword = if first { "if" } else { "else if" };
            first = false;
            let body = self.gen_arm(g, &arm.body, 0, Some((&r, &ty)))?;
            let _ = write!(out, "{keyword} ({condition}) {{ {} {body} }} ", binds.join(" "));
            self.ctx.scopes.pop();
        }
        let _ = write!(out, "else {{ __builtin_unreachable(); }} {r}; }})");
        Ok(out)
    }

    // ------------------------------------------------------------- places

    /// Where an assignable expression lives.
    /// The place of what an element or a field is taken from. A value that
    /// has none, such as what a call returns, is kept in a temporary.
    fn gen_base(&mut self, g: &mut Gen, e: &Expr) -> R<Place> {
        let refused = match self.gen_place(g, e) {
            Ok(place) => return Ok(place),
            Err(refused) => refused,
        };
        let ty = self.ty_of(e, None);
        let value = matches!(self.val_of(e), Val::Value(_) | Val::Const(..));
        if !value || !self.is_blob(&ty) {
            return Err(refused);
        }
        let value = self.gen_expr(g, e, None)?;
        let held = self.hold(g, &value, &ty, e.span)?;
        Ok(Place { align: self.align_of(&ty), base: Base::Mem(held), ty, sub: None, volatile: false, big: false })
    }

    fn gen_place(&mut self, g: &mut Gen, e: &Expr) -> R<Place> {
        let ty = self.ty_of(e, None);
        match &e.kind {
            ExprKind::Paren(inner) => self.gen_place(g, inner),
            ExprKind::Name(name) => {
                match self.lookup_binding(name).cloned() {
                    // A comptime value in memory is in read-only memory.
                    Some(Binding::Local { ty, value: Some(v), .. } | Binding::ConstParam(ty, v)) => {
                        let name = self.constant(g, &v, &ty, e.span)?;
                        return Ok(Place {
                            align: self.align_of(&ty),
                            base: Base::Mem(name),
                            ty,
                            sub: None,
                            volatile: false,
                            big: false,
                        });
                    }
                    Some(Binding::Local { ty, .. }) => {
                        if self.is_blob(&ty) {
                            return Ok(Place {
                                align: self.align_of(&ty),
                                base: Base::Mem(format!("l_{name}.b")),
                                ty,
                                sub: None,
                                volatile: false,
                                big: false,
                            });
                        }
                        return Ok(Place {
                            align: self.align_of(&ty),
                            base: Base::Scalar(format!("l_{name}")),
                            ty,
                            sub: None,
                            volatile: false,
                            big: false,
                        });
                    }
                    Some(_) => return unsupported(e.span, "a type as a place"),
                    None => {}
                }
                match self.lookup_item(self.ctx.module, name) {
                    Some(Item::Decl(id)) if matches!(self.decls[id].decl.kind, DeclKind::Var { .. }) => {
                        self.global_place(g, id, e.span)
                    }
                    _ => unsupported(e.span, format!("{name} as a place")),
                }
            }
            // A global of another module: `board.ticks`.
            ExprKind::Member(..) if self.global_named(e).is_some() => {
                let id = self.global_named(e).unwrap();
                self.global_place(g, id, e.span)
            }
            ExprKind::NamedMember(..) => {
                let member = self.plain_member(e)?;
                self.gen_place(g, &member)
            }
            ExprKind::Unary(UnaryOp::Deref, pointer) => {
                let pty = self.ty_of(pointer, None);
                let p = self.gen_expr(g, pointer, None)?;
                let volatile = matches!(&pty, Ty::Pointer(q) if q.volatile || q.shared);
                Ok(Place { align: self.align_of(&ty), base: Base::Mem(p), ty, sub: None, volatile, big: false })
            }
            ExprKind::Member(base, member) => {
                let bty = self.ty_of(base, None);
                let (container, struct_ty, volatile) = match &bty {
                    Ty::Pointer(p) => {
                        let ptr = self.gen_expr(g, base, None)?;
                        let place = Place {
                            align: self.align_of(&p.to),
                            base: Base::Mem(ptr),
                            ty: p.to.clone(),
                            sub: None,
                            volatile: p.volatile || p.shared,
                            big: false,
                        };
                        (place, p.to.clone(), p.volatile || p.shared)
                    }
                    _ => {
                        let place = self.gen_base(g, base)?;
                        let v = place.volatile;
                        (place, bty.clone(), v)
                    }
                };
                let Ty::Named(id) = struct_ty else { return unsupported(e.span, "a member of this type") };
                self.field_place(g, &container, id, &member.name, volatile, e.span)
            }
            ExprKind::Index(base, index) => {
                let bty = self.ty_of(base, None);
                let index_ty = self.index_type(index);
                let i = self.gen_expr(g, index, Some(&index_ty))?;
                match &bty {
                    Ty::Array(of, n) => {
                        let place = self.gen_base(g, base)?;
                        self.element_place(g, &place, of, *n, &i, e.span)
                    }
                    Ty::Slice(p) => {
                        let s = self.gen_expr(g, base, None)?;
                        let es = self.layout(&p.to).map_or(1, |l| l.size);
                        Ok(Place {
                            align: self.align_of(&p.to),
                            base: Base::Mem(format!("(({s}).ptr + (uintptr_t)({i}) * {es})")),
                            ty: p.to.clone(),
                            sub: None,
                            volatile: p.volatile || p.shared,
                            big: false,
                        })
                    }
                    Ty::Str => {
                        let s = self.gen_expr(g, base, None)?;
                        Ok(Place {
                            align: self.align_of(&Ty::Char),
                            base: Base::Mem(format!("(({s}).ptr + (uintptr_t)({i}))")),
                            ty: Ty::Char,
                            sub: None,
                            volatile: false,
                            big: false,
                        })
                    }
                    Ty::Pointer(p) => {
                        let Ty::Array(of, n) = &p.to else { return unsupported(e.span, "indexing this pointer") };
                        let ptr = self.gen_expr(g, base, None)?;
                        let place = Place {
                            align: self.align_of(&p.to),
                            base: Base::Mem(ptr),
                            ty: p.to.clone(),
                            sub: None,
                            volatile: p.volatile || p.shared,
                            big: false,
                        };
                        self.element_place(g, &place, of, *n, &i, e.span)
                    }
                    _ => unsupported(e.span, "indexing this type"),
                }
            }
            _ => unsupported(e.span, "this expression as a place"),
        }
    }

    fn global_place(&mut self, g: &mut Gen, id: DeclId, span: Span) -> R<Place> {
        let global = self.global(g, id, span)?;
        let ty = self.global_type(id);
        // Shared data is accessed as written, never cached: one access for
        // each part that fits in one.
        let packed = matches!(&ty, Ty::Named(t) if self.types[*t].kind == TypeKind::Struct
            && self.struct_notes(*t).align == Some(1));
        let volatile = self.decls[id].decl.qualifiers.shared && !packed;
        Ok(Place { align: self.align_of(&ty), base: Base::Mem(global), ty, sub: None, volatile, big: false })
    }

    /// `x.@(name)` as `x.name`.
    fn plain_member(&mut self, e: &Expr) -> R<Expr> {
        let ExprKind::NamedMember(base, name) = &e.kind else { return Ok(e.clone()) };
        let Const::Str(text) = self.comptime_eval(name, Some(&Ty::Str), "") else {
            return unsupported(name.span, "a member name that is not known");
        };
        let member = ast::Ident { name: String::from_utf8_lossy(&text).into_owned(), span: name.span };
        Ok(Expr { kind: ExprKind::Member(base.clone(), member), span: e.span })
    }

    /// Keeps a value in a temporary that lives as long as the function's
    /// frame; returns the code that fills it and gives its address.
    fn hold(&mut self, g: &mut Gen, value: &str, ty: &Ty, span: Span) -> R<String> {
        let ct = self.ctype(g, ty, span)?;
        let name = g.temp("held");
        let _ = writeln!(g.held, "    JACK_UNUSED {ct} {name};");
        Ok(format!("({{ {name} = {value}; (uint8_t *)&{name}; }})"))
    }

    /// An array as a slice of its elements: where it is, or in read-only
    /// memory for a comptime one, or in a temporary.
    fn gen_slice(&mut self, g: &mut Gen, e: &Expr, array: &Ty, slice: &Ty) -> R<String> {
        let (Ty::Array(_, n), Ty::Slice(view)) = (array, slice) else { return unsupported(e.span, "this slice") };
        let ptr = match self.gen_place(g, e) {
            Ok(place) if self.has_address(&place) => self.address(&place, e.span)?,
            // An array without an address is only read here: from a copy.
            _ => match self.folded(e, Some(array)) {
                Some(v @ (Const::List(_) | Const::Filled(..))) if !view.access.writes() => {
                    self.constant(g, &v, array, e.span)?
                }
                _ => {
                    let value = self.gen_expr(g, e, Some(array))?;
                    self.hold(g, &value, array, e.span)?
                }
            },
        };
        Ok(format!("((jack_slice){{{ptr}, {n}}})"))
    }

    /// An expression's value when it is known at compile time.
    fn folded(&mut self, e: &Expr, expected: Option<&Ty>) -> Option<Const> {
        let saved = self.diags.len();
        let value = self.eval(e, expected, Mode::Fold).ok().map(|tv| tv.value);
        self.diags.truncate(saved);
        value.filter(|v| !matches!(v, Const::Unknown | Const::Undefined))
    }

    fn field_place(
        &mut self,
        _g: &mut Gen,
        container: &Place,
        id: TypeId,
        name: &str,
        volatile: bool,
        span: Span,
    ) -> R<Place> {
        let members = self.members(id);
        let Some(index) = members.iter().position(|m| m.name.as_deref() == Some(name)) else {
            return unsupported(span, format!("the member {name}"));
        };
        let layout = self.type_layout(id);
        let Some(&(offset, width)) = layout.fields.get(index) else { return unsupported(span, "this field's layout") };
        let ty = members[index].ty.clone();
        let Base::Mem(ptr) = &container.base else { return unsupported(span, "a field of a scalar") };
        // A structure keeps its own order inside another one; inside a word,
        // the bits are the word's.
        let big = self.struct_big(id) || (container.sub.is_some() && container.big);
        if let Some((bytes, spare)) = self.backed_word(id) {
            let start = match &container.sub {
                Some(sub) => format!("({} + {offset})", sub.start),
                None => (spare + offset).to_string(),
            };
            let container_bytes = container.sub.as_ref().map_or(bytes, |s| s.container);
            return Ok(Place {
                align: container.align,
                base: Base::Mem(ptr.clone()),
                ty,
                sub: Some(Sub { container: container_bytes, start, width }),
                volatile,
                big,
            });
        }
        if container.sub.is_some() {
            return unsupported(span, "a plain structure inside a backed one");
        }
        if self.stored_whole(&ty, (offset, width)) {
            return Ok(Place {
                align: align_at(container.align, offset / 8),
                base: Base::Mem(format!("({ptr} + {})", offset / 8)),
                ty,
                sub: None,
                volatile,
                big,
            });
        }
        Ok(Place {
            align: align_at(container.align, offset / 8),
            base: Base::Mem(format!("({ptr} + {})", offset / 8)),
            ty,
            sub: Some(Sub { container: 1, start: (offset % 8).to_string(), width }),
            volatile,
            big,
        })
    }

    fn element_place(&mut self, g: &mut Gen, array: &Place, of: &Ty, n: u64, i: &str, span: Span) -> R<Place> {
        let Base::Mem(ptr) = &array.base else { return unsupported(span, "an element of a scalar") };
        let Some(l) = self.layout(of) else { return unsupported(span, "an element without a layout") };
        if let Some(sub) = &array.sub {
            // Inside a byte or a word, an array counts up from the least
            // significant bits.
            let ew = sub.width / n.max(1);
            // Several bytes of elements smaller than one: byte after byte.
            if sub.container == 1 && sub.width > 8 {
                // The byte and the bit in it both need the index.
                let (first, i) = if repeatable(i) {
                    (i.to_string(), i.to_string())
                } else {
                    let name = g.temp("held");
                    let _ = writeln!(g.held, "    JACK_UNUSED uintptr_t {name};");
                    (format!("({name} = (uintptr_t)({i}))"), name)
                };
                let bit = |i: &str| format!("((uintptr_t)({i}) * {ew})");
                let (start, width) = match ew {
                    0..8 => (format!("({} - {} % 8)", 8 - ew, bit(&i)), ew),
                    _ => ("0".into(), ew),
                };
                return Ok(Place {
                    align: 1,
                    base: Base::Mem(format!("({ptr} + {} / 8)", bit(&first))),
                    ty: of.clone(),
                    sub: Some(Sub { container: 1, start, width }),
                    volatile: array.volatile,
                    big: false,
                });
            }
            let start = format!("({} + {} - ((uintptr_t)({i}) + 1) * {ew})", sub.start, sub.width);
            return Ok(Place {
                align: array.align,
                base: Base::Mem(ptr.clone()),
                ty: of.clone(),
                sub: Some(Sub { container: sub.container, start, width: ew }),
                volatile: array.volatile,
                big: array.big,
            });
        }
        Ok(Place {
            align: align_at(array.align, l.size),
            base: Base::Mem(format!("({ptr} + (uintptr_t)({i}) * {})", l.size)),
            ty: of.clone(),
            sub: None,
            volatile: array.volatile,
            big: array.big,
        })
    }

    /// A union's tag, as stored: a member's index, or a backed tag's value.
    fn union_tag(&mut self, g: &mut Gen, place: &Place, id: TypeId) -> R<String> {
        let layout = self.type_layout(id);
        let tag_width = layout.fields.first().map_or(8, |f| f.0);
        let Base::Mem(ptr) = &place.base else { return unsupported(Span { start: 0, end: 0 }, "a union in a scalar") };
        let tag = if tag_width.is_multiple_of(8) {
            Place {
                align: place.align,
                base: Base::Mem(ptr.clone()),
                ty: Ty::Int { signed: false, bits: 64 },
                sub: None,
                volatile: false,
                big: false,
            }
        } else {
            Place {
                align: place.align,
                base: Base::Mem(ptr.clone()),
                ty: Ty::Int { signed: false, bits: 64 },
                sub: Some(Sub { container: 1, start: "0".into(), width: tag_width }),
                volatile: false,
                big: false,
            }
        };
        if tag.sub.is_none() {
            return Ok(format!("jack_ld({ptr}, {}, 0, {})", tag_width / 8, place.align));
        }
        self.load_place(g, &tag, Span { start: 0, end: 0 })
    }

    fn tag_value(&mut self, id: TypeId, index: usize) -> i128 {
        let Some(Ty::Named(tag)) = self.types[id].backing.clone() else { return index as i128 };
        let name = self.members(id)[index].name.clone();
        let position = self.members(tag).iter().position(|m| m.name == name).unwrap_or(index);
        self.enum_values(tag).get(position).copied().flatten().unwrap_or(position as i128)
    }

    fn union_payload(&mut self, place: &Place, id: TypeId, index: usize) -> Place {
        let layout = self.type_layout(id);
        let (tag_width, width) = layout.fields.get(index).copied().unwrap_or((8, 0));
        let ty = self.members(id)[index].ty.clone();
        let Base::Mem(ptr) = &place.base else { unreachable!() };
        if tag_width % 8 == 0 {
            Place {
                align: align_at(place.align, tag_width / 8),
                base: Base::Mem(format!("({ptr} + {})", tag_width / 8)),
                ty,
                sub: None,
                volatile: false,
                big: false,
            }
        } else {
            Place {
                align: place.align,
                base: Base::Mem(ptr.clone()),
                ty,
                sub: Some(Sub { container: 1, start: tag_width.to_string(), width }),
                volatile: false,
                big: false,
            }
        }
    }

    /// Reads a place: a load of exactly its width and byte order.
    /// Whether a value is copied part by part: packed, or made of several
    /// registers or shared values, each of which is one access.
    fn by_parts(&mut self, place: &Place) -> bool {
        let several = |ty: &Ty| match ty {
            Ty::Array(..) => true,
            Ty::Named(id) => self.types[*id].kind == TypeKind::Struct,
            _ => false,
        };
        self.is_blob(&place.ty)
            && (place.sub.is_some()
                || place.volatile
                    && several(&place.ty)
                    && !self.layout(&place.ty).is_some_and(|l| whole_access(place, l.size)))
    }

    fn load_place(&mut self, g: &mut Gen, place: &Place, span: Span) -> R<String> {
        let ptr = match &place.base {
            Base::Scalar(name) => return Ok(name.clone()),
            Base::Mem(ptr) => ptr.clone(),
        };
        let ct = self.ctype(g, &place.ty, span)?;
        // On its own, a packed value takes its usual form.
        if self.by_parts(place) {
            // One inside another: each has its own name.
            let p = g.temp("p");
            let whole = Place {
                align: self.align_of(&place.ty),
                base: Base::Mem(format!("{p}.b")),
                ty: place.ty.clone(),
                sub: None,
                volatile: false,
                big: false,
            };
            let (pins, place) = pin(g, place.clone());
            let copy = self.copy_packed(g, &whole, &place, span)?;
            return Ok(format!("({{ {pins}{ct} {p}; __builtin_memset(&{p}, 0, sizeof {p}); {copy}{p}; }})"));
        }
        if let Some(sub) = &place.sub {
            let c = sub.container;
            let container = raw_load(place, &ptr, c);
            let raw = format!("jack_bits({container}, {c}, {}, {})", sub.start, sub.width);
            return Ok(self.value_of_bits(&place.ty, &ct, &raw));
        }
        if self.is_blob(&place.ty) {
            let size = self.layout(&place.ty).map_or(1, |l| l.size);
            let swap = self.swap_elements(place);
            if whole_access(place, size) {
                return Ok(format!(
                    "({{ {ct} jack_t; jack_st(jack_t.b, {size}, 0, 1, jack_vld({ptr}, {size})); {swap}jack_t; }})"
                ));
            }
            return Ok(format!(
                "({{ {ct} jack_t; jack_copy(&jack_t, 1, {ptr}, {}, {size}); {swap}jack_t; }})",
                place.align
            ));
        }
        let size = self.layout(&place.ty).map_or(8, |l| l.size);
        let raw = raw_load(place, &ptr, size);
        Ok(match &place.ty {
            Ty::Slice(_) | Ty::Str => {
                format!(
                    "({{ jack_slice jack_t; jack_copy(&jack_t, 1, {ptr}, {}, sizeof jack_t); jack_t; }})",
                    place.align
                )
            }
            ty => self.value_of_bits(ty, &ct, &raw),
        })
    }

    /// A value from its bits, the low ones of an integer.
    fn value_of_bits(&self, ty: &Ty, ct: &str, raw: &str) -> String {
        match ty {
            Ty::Bool => format!("((uint8_t)({raw} != 0))"),
            Ty::Int { signed: true, bits } => format!("(({ct})(uint{bits}_t){raw})"),
            ty if soft_format(ty).is_some() => format!("(({ct}){raw})"),
            Ty::Float { exponent: 8, .. } => format!("jack_f32((uint32_t){raw})"),
            Ty::Float { exponent: 5, .. } => format!("jack_f16((uint16_t){raw})"),
            Ty::Float { .. } => format!("jack_f64({raw})"),
            Ty::Pointer(_) => format!("((uint8_t *)(uintptr_t){raw})"),
            Ty::Function(_) => format!("(({ct})(uintptr_t){raw})"),
            Ty::Named(id) if self.optional_pointer(*id) => format!("((uint8_t *)(uintptr_t){raw})"),
            _ => format!("(({ct}){raw})"),
        }
    }

    /// The bits of a value, the reverse of `value_of_bits`.
    fn bits_of_value(&self, ty: &Ty, value: &str) -> String {
        match ty {
            Ty::Pointer(_) | Ty::Function(_) => format!("(uint64_t)(uintptr_t)({value})"),
            ty if soft_format(ty).is_some() => format!("(uint64_t)({value})"),
            Ty::Float { exponent: 5, .. } => format!("jack_f16_bits({value})"),
            Ty::Named(id) if self.optional_pointer(*id) => format!("(uint64_t)(uintptr_t)({value})"),
            Ty::Float { exponent: 8, .. } => format!("jack_f32_bits({value})"),
            Ty::Float { .. } => format!("jack_f64_bits({value})"),
            _ => format!("(uint64_t)({value})"),
        }
    }

    /// Writes a place: a store of exactly its width and byte order; bits
    /// inside a byte or a word are a read-modify-write of their container.
    fn store_place(&mut self, g: &mut Gen, place: &Place, value: &str, span: Span) -> R<String> {
        let ptr = match &place.base {
            Base::Scalar(name) => return Ok(format!("{name} = {value};")),
            Base::Mem(ptr) => ptr.clone(),
        };
        if self.by_parts(place) {
            let ct = self.ctype(g, &place.ty, span)?;
            let p = g.temp("p");
            let whole = Place {
                align: self.align_of(&place.ty),
                base: Base::Mem(format!("{p}.b")),
                ty: place.ty.clone(),
                sub: None,
                volatile: false,
                big: false,
            };
            let copy = self.copy_packed(g, place, &whole, span)?;
            return Ok(format!("{{ {ct} {p} = {value}; {copy}}}"));
        }
        if let Some(sub) = &place.sub {
            let c = sub.container;
            let (ld, st) = (raw_load(place, &ptr, c), raw_store(place, &ptr, c, "jack_c"));
            let bits = self.bits_of_value(&place.ty, value);
            return Ok(format!(
                "{{ uint64_t jack_c = {ld}; jack_c = jack_set_bits(jack_c, {c}, {}, {}, {bits}); {st} }}",
                sub.start, sub.width
            ));
        }
        if self.is_blob(&place.ty) {
            let ct = self.ctype(g, &place.ty, span)?;
            let size = self.layout(&place.ty).map_or(1, |l| l.size);
            let swap = self.swap_elements(place);
            if whole_access(place, size) {
                return Ok(format!(
                    "{{ {ct} jack_t = {value}; {swap}jack_vst({ptr}, {size}, jack_ld(jack_t.b, {size}, 0, 1)); }}"
                ));
            }
            return Ok(format!(
                "{{ {ct} jack_t = {value}; {swap}jack_copy({ptr}, {}, &jack_t, 1, {size}); }}",
                place.align
            ));
        }
        let size = self.layout(&place.ty).map_or(8, |l| l.size);
        if matches!(place.ty, Ty::Slice(_) | Ty::Str) {
            return Ok(format!(
                "{{ jack_slice jack_t = {value}; jack_copy({ptr}, {}, &jack_t, 1, sizeof jack_t); }}",
                place.align
            ));
        }
        let bits = self.bits_of_value(&place.ty, value);
        Ok(raw_store(place, &ptr, size, &bits))
    }

    /// The code that puts the elements of an array in its place's byte
    /// order, or back, once it is copied to `jack_t`.
    fn swap_elements(&mut self, place: &Place) -> String {
        match self.ordered_parts(&place.ty) {
            Some((count, size)) if place.big => format!("jack_swap_each(jack_t.b, {count}, {size}); "),
            _ => String::new(),
        }
    }

    /// Copies an array or a structure part by part, between its packed form
    /// inside a byte or a word and its own.
    fn copy_packed(&mut self, g: &mut Gen, to: &Place, from: &Place, span: Span) -> R<String> {
        let mut out = String::new();
        match to.ty.clone() {
            Ty::Array(of, n) if n > 64 => {
                let i = g.temp("i");
                let a = self.element_place(g, to, &of, n, &i, span)?;
                let b = self.element_place(g, from, &of, n, &i, span)?;
                let value = self.load_place(g, &b, span)?;
                let store = self.store_place(g, &a, &value, span)?;
                let _ = write!(out, "for (uintptr_t {i} = 0; {i} < {n}; {i}++) {{ {store} }} ");
            }
            Ty::Array(of, n) => {
                for i in 0..n {
                    let a = self.element_place(g, to, &of, n, &i.to_string(), span)?;
                    let b = self.element_place(g, from, &of, n, &i.to_string(), span)?;
                    let value = self.load_place(g, &b, span)?;
                    let _ = write!(out, "{} ", self.store_place(g, &a, &value, span)?);
                }
            }
            Ty::Named(id) if self.types[id].kind == TypeKind::Struct => {
                for member in self.members(id) {
                    let Some(name) = &member.name else { continue };
                    let a = self.field_place(g, to, id, name, to.volatile, span)?;
                    let b = self.field_place(g, from, id, name, from.volatile, span)?;
                    let value = self.load_place(g, &b, span)?;
                    let _ = write!(out, "{} ", self.store_place(g, &a, &value, span)?);
                }
            }
            t => return unsupported(span, format!("a packed {}", self.show(&t))),
        }
        Ok(out)
    }

    /// Whether a pointer to a place would read it right.
    fn has_address(&mut self, place: &Place) -> bool {
        place.sub.is_none()
            && place.align >= self.align_of(&place.ty)
            && !(place.big && self.ordered_parts(&place.ty).is_some())
    }

    /// The address of a place, as a `uint8_t*`: what uses it trusts it to
    /// have its type's alignment, which the checker made sure of.
    fn address(&mut self, place: &Place, span: Span) -> R<String> {
        if place.sub.is_some() {
            return unsupported(span, "the address of bits inside a byte");
        }
        if place.align < self.align_of(&place.ty) {
            return unsupported(span, "the address of what is not aligned");
        }
        if place.big && self.ordered_parts(&place.ty).is_some() {
            return unsupported(span, "the address of what has its own byte order");
        }
        Ok(match &place.base {
            Base::Scalar(name) => format!("((uint8_t *)&{name})"),
            Base::Mem(ptr) => ptr.clone(),
        })
    }

    // ------------------------------------------------------------ globals

    /// A global's storage, emitted on first use with its value computed at
    /// compile time.
    fn global(&mut self, g: &mut Gen, id: DeclId, span: Span) -> R<String> {
        if let Some(name) = g.globals.get(&id) {
            return Ok(format!("((uint8_t *){name})"));
        }
        let decl = self.decls[id].decl.clone();
        let DeclKind::Var { name, .. } = &decl.kind else { return unsupported(span, "this global") };
        let ty = self.global_type(id);
        let Some(layout) = self.layout(&ty) else { return unsupported(span, "a global without a layout") };
        let module = mangle_module(&self.modules[self.decls[id].module].name);
        let cname = format!("g_{module}${}", name.name);
        // Defined in C: the symbol, trusted as declared.
        if let Some(symbol) = &decl.qualifiers.external {
            let symbol = symbol.as_ref().map_or(name.name.clone(), |s| String::from_utf8_lossy(s).into_owned());
            let _ = writeln!(g.data, "extern _Alignas({}) uint8_t {symbol}[{}];", layout.align, layout.size.max(1));
            g.globals.insert(id, symbol.clone());
            return Ok(format!("((uint8_t *){symbol})"));
        }
        let q = &decl.qualifiers;
        let constant = !(q.mutable || q.shared);
        let undefined = matches!(&decl.kind, DeclKind::Var { init: Some(Expr { kind: ExprKind::Undefined, .. }), .. });
        let value = self.global_value(id);
        if value.is_none() && !undefined {
            return unsupported(span, format!("{}, whose value the compiler cannot compute", name.name));
        }
        // Named first: two globals can point to each other. A definition that
        // fails takes the name back, so that another use does not trust it.
        g.globals.insert(id, cname.clone());
        let init = match value.map(|value| self.data_of(g, &value, &ty, layout.size, span)).transpose() {
            Ok(init) => init,
            Err(stop) => {
                g.globals.remove(&id);
                return Err(stop);
            }
        };
        let storage = if constant { "static const" } else { "static" };
        let size = layout.size.max(1);
        let ctx = self.decl_ctx(id);
        let declared = self.in_ctx(ctx, |c| c.align_annotation(&decl.qualifiers.annotations));
        let align = layout.align.max(declared.unwrap_or(1));
        let kind = match (&init, constant) {
            (None, _) => "noinit",
            (_, true) => "rodata",
            _ => "data",
        };
        let mut section = self.section_of(g, id, kind);
        match init {
            Some(data) => emit_data(g, storage, align, &cname, &section, &data),
            None => {
                // Startup does not zero it (see "Initialization").
                if g.platform == Platform::BareMetal && section.is_empty() {
                    section = " __attribute__((section(\".noinit\")))".into();
                }
                let _ = writeln!(g.data, "static _Alignas({align}) uint8_t {cname}[{size}]{section};");
            }
        }
        Ok(format!("((uint8_t *){cname})"))
    }

    fn data_of(&mut self, g: &mut Gen, value: &Const, ty: &Ty, size: u64, span: Span) -> R<Data> {
        let mut data = Data { bytes: vec![0u8; size as usize], addresses: Vec::new() };
        self.encode(&mut Some(g), &mut data, 0, None, ty, value, false, span)?;
        Ok(data)
    }

    /// The bytes of a value on the target, when none of them is an address.
    pub fn raw_bytes(&mut self, value: &Const, ty: &Ty) -> Option<Vec<u8>> {
        let size = self.layout(ty)?.size;
        let mut data = Data { bytes: vec![0u8; size as usize], addresses: Vec::new() };
        self.encode(&mut None, &mut data, 0, None, ty, value, false, Span { start: 0, end: 0 }).ok()?;
        data.addresses.is_empty().then_some(data.bytes)
    }

    /// A comptime value in read-only memory, once per value; returns its
    /// address.
    fn constant(&mut self, g: &mut Gen, value: &Const, ty: &Ty, span: Span) -> R<String> {
        let ty = &of_literals(ty.clone());
        let key = (value.clone(), ty.clone());
        if let Some(name) = g.constants.get(&key) {
            return Ok(format!("((uint8_t *){name})"));
        }
        let Some(layout) = self.layout(ty) else { return unsupported(span, "this constant") };
        let data = self.data_of(g, value, ty, layout.size, span)?;
        g.statics += 1;
        let name = format!("jack_const{}", g.statics);
        emit_data(g, "static const", layout.align, &name, "", &data);
        g.constants.insert(key, name.clone());
        Ok(format!("((uint8_t *){name})"))
    }

    /// Writes a comptime value into bytes, as the layout places it.
    #[allow(clippy::too_many_arguments)]
    fn encode(
        &mut self,
        g: &mut Option<&mut Gen>,
        data: &mut Data,
        byte: usize,
        sub: Option<(u64, u64, u64)>,
        ty: &Ty,
        value: &Const,
        big: bool,
        span: Span,
    ) -> R<()> {
        let scalar = |c: &mut Self, raw: u64, data: &mut Data| -> R<()> {
            let buf = &mut data.bytes;
            match sub {
                Some((container, start, width)) => {
                    let n = container as usize;
                    let mut word = 0u64;
                    for i in 0..n {
                        let shift = if big { 8 * (n - 1 - i) } else { 8 * i };
                        word |= (buf[byte + i] as u64) << shift;
                    }
                    // A field that crosses a byte is an error in the structure.
                    let Some(shift) = (8 * container).checked_sub(start + width) else {
                        return unsupported(span, "this field's layout");
                    };
                    let mask = if width == 64 { u64::MAX } else { (1u64 << width) - 1 };
                    word = (word & !(mask << shift)) | ((raw & mask) << shift);
                    for i in 0..n {
                        let shift = if big { 8 * (n - 1 - i) } else { 8 * i };
                        buf[byte + i] = (word >> shift) as u8;
                    }
                }
                None => {
                    let n = c.layout(ty).map_or(0, |l| l.size) as usize;
                    for i in 0..n.min(8) {
                        let shift = if big { 8 * (n - 1 - i) } else { 8 * i };
                        buf[byte + i] = (raw >> shift) as u8;
                    }
                }
            }
            Ok(())
        };
        match value {
            Const::Undefined | Const::Unknown => Ok(()),
            Const::Filled(element, _) if !matches!(ty, Ty::Slice(_)) => {
                let Ty::Array(of, _) = ty else { return unsupported(span, "this array") };
                let of = (**of).clone();
                let size = self.layout(&of).map_or(0, |l| l.size) as usize;
                if sub.is_some() || size == 0 {
                    return unsupported(span, "an array this large of bits");
                }
                self.encode(g, data, byte, None, &of, element, big, span)?;
                // Anything else would take a list of all its bytes in C.
                let element = &data.bytes[byte..byte + size];
                if element.iter().any(|b| *b != 0) || data.addresses.iter().any(|(at, _)| *at >= byte) {
                    return unsupported(span, "an array this large of anything but zeros");
                }
                Ok(())
            }
            Const::Int(_) | Const::Float(_) if matches!(ty, Ty::Float { .. }) => {
                let Ty::Float { exponent, mantissa } = *ty else { unreachable!() };
                let x = match value {
                    Const::Int(v) => *v as f64,
                    Const::Float(bits) => f64::from_bits(*bits),
                    _ => unreachable!(),
                };
                scalar(self, super::ty::format_bits(x, exponent, mantissa), data)
            }
            Const::Int(v) => scalar(self, *v as u64, data),
            Const::Bool(b) => scalar(self, *b as u64, data),
            Const::Float(bits) => scalar(self, *bits, data),
            Const::Pointer(address) => scalar(self, *address, data),
            Const::Member(id, index, payload) => {
                let id = *id;
                match self.types[id].kind {
                    TypeKind::Enum => {
                        let raw = if self.types[id].backing.is_some() {
                            self.enum_values(id).get(*index).copied().flatten().unwrap_or(0)
                        } else {
                            *index as i128
                        };
                        scalar(self, raw as u64, data)
                    }
                    TypeKind::Union if self.optional_pointer(id) => match payload.as_deref() {
                        Some(address) => self.encode(g, data, byte, sub, ty, address, big, span),
                        None => scalar(self, 0, data),
                    },
                    TypeKind::Union => {
                        let layout = self.type_layout(id);
                        let (tag_width, width) = layout.fields.get(*index).copied().unwrap_or((8, 0));
                        let tag = self.tag_value(id, *index) as u64;
                        let tag_ty = Ty::Int { signed: false, bits: 64 };
                        if tag_width % 8 == 0 {
                            let n = (tag_width / 8) as usize;
                            for i in 0..n {
                                data.bytes[byte + i] = (tag >> (8 * i)) as u8;
                            }
                        } else {
                            self.encode(
                                g,
                                data,
                                byte,
                                Some((1, 0, tag_width)),
                                &tag_ty,
                                &Const::Int(tag as i128),
                                big,
                                span,
                            )?;
                        }
                        if let Some(payload) = payload {
                            let member_ty = self.members(id)[*index].ty.clone();
                            if tag_width % 8 == 0 {
                                self.encode(
                                    g,
                                    data,
                                    byte + (tag_width / 8) as usize,
                                    None,
                                    &member_ty,
                                    payload,
                                    big,
                                    span,
                                )?;
                            } else {
                                self.encode(
                                    g,
                                    data,
                                    byte,
                                    Some((1, tag_width, width)),
                                    &member_ty,
                                    payload,
                                    big,
                                    span,
                                )?;
                            }
                        }
                        Ok(())
                    }
                    _ => {
                        let Some(g) = g.as_deref_mut() else { return unsupported(span, "an error's bytes") };
                        let code = self.error_code(g, (id, *index));
                        scalar(self, code as u64, data)
                    }
                }
            }
            Const::Struct(id, fields) => {
                let id = *id;
                let layout = self.type_layout(id);
                let members = self.members(id);
                let big = self.struct_big(id) || (sub.is_some() && big);
                let word = self.backed_word(id);
                for (i, field) in fields.iter().enumerate() {
                    let Some(&(offset, width)) = layout.fields.get(i) else { continue };
                    let fty = members[i].ty.clone();
                    match (word, sub) {
                        (Some((bytes, spare)), None) => {
                            self.encode(g, data, byte, Some((bytes, spare + offset, width)), &fty, field, big, span)?
                        }
                        (Some(_), Some((c, s, _))) => {
                            self.encode(g, data, byte, Some((c, s + offset, width)), &fty, field, big, span)?
                        }
                        (None, _) if self.stored_whole(&fty, (offset, width)) => {
                            self.encode(g, data, byte + (offset / 8) as usize, None, &fty, field, big, span)?
                        }
                        (None, _) => self.encode(
                            g,
                            data,
                            byte + (offset / 8) as usize,
                            Some((1, offset % 8, width)),
                            &fty,
                            field,
                            big,
                            span,
                        )?,
                    }
                }
                Ok(())
            }
            Const::Str(text) if matches!(ty, Ty::StringN(_)) => {
                let Ty::StringN(capacity) = *ty else { unreachable!() };
                if text.len() as u64 > capacity {
                    return unsupported(span, "this text, which is too long");
                }
                data.bytes[byte..byte + text.len()].copy_from_slice(text);
                let (at, p) = (byte + string_length(capacity) as usize, super::ty::pointer_bytes() as usize);
                data.bytes[at..at + p].copy_from_slice(&(text.len() as u64).to_le_bytes()[..p]);
                Ok(())
            }
            // A pointer the linker fills in, and for a slice its length.
            Const::Str(text) => {
                data.addresses.push((byte, c_string(text)));
                let p = super::ty::pointer_bytes() as usize;
                data.bytes[byte + p..byte + 2 * p].copy_from_slice(&(text.len() as u64).to_le_bytes()[..p]);
                Ok(())
            }
            Const::Address(id, offset) => {
                let Some(g) = g.as_deref_mut() else { return unsupported(span, "the bytes of a pointer") };
                let global = self.global(g, *id, span)?;
                data.addresses.push((byte, format!("{global} + {offset}")));
                Ok(())
            }
            Const::Function(decl, instance) => {
                let Some(g) = g.as_deref_mut() else { return unsupported(span, "the bytes of a pointer") };
                let name = self.function_pointer(g, *decl, *instance, ty, span)?;
                data.addresses.push((byte, name));
                Ok(())
            }
            Const::List(_) | Const::Filled(..) if matches!(ty, Ty::Slice(_)) => {
                let count = elements(value);
                let Ty::Slice(view) = ty else { unreachable!() };
                let array = Ty::Array(std::rc::Rc::new(view.to.clone()), count);
                let Some(g) = g.as_deref_mut() else { return unsupported(span, "the bytes of a pointer") };
                let name = self.constant(g, value, &array, span)?;
                data.addresses.push((byte, name));
                let p = super::ty::pointer_bytes() as usize;
                data.bytes[byte + p..byte + 2 * p].copy_from_slice(&count.to_le_bytes()[..p]);
                Ok(())
            }
            Const::List(items) => {
                let Ty::Array(of, n) = ty else { return unsupported(span, "this list in memory") };
                let es = self.layout(of).map_or(1, |l| l.size) as usize;
                for (i, item) in items.iter().enumerate() {
                    match sub {
                        // Elements smaller than a byte, over several bytes.
                        Some((1, _, w)) if w > 8 => {
                            let ew = w / (*n).max(1);
                            let (at, part) = super::layout::packed_element(i as u64, ew);
                            self.encode(g, data, byte + at, Some(part), of, item, false, span)?;
                        }
                        Some((c, s, w)) => {
                            let ew = w / (*n).max(1);
                            let start = s + w - (i as u64 + 1) * ew;
                            self.encode(g, data, byte, Some((c, start, ew)), of, item, big, span)?;
                        }
                        None => self.encode(g, data, byte + i * es, None, of, item, big, span)?,
                    }
                }
                Ok(())
            }
            _ => unsupported(span, "this comptime value in memory"),
        }
    }

    /// A value that comes from bytes or from C, without what its spare bits
    /// hold.
    fn without_spare(&mut self, g: &mut Gen, ty: &Ty, code: &str, span: Span) -> R<String> {
        if self.is_blob(ty) {
            let clear = self.clear_spare(ty, "jack_c.b", 0);
            if clear.is_empty() {
                return Ok(code.to_string());
            }
            return Ok(format!("({{ {} jack_c = {code}; {clear}jack_c; }})", self.ctype(g, ty, span)?));
        }
        match self.value_mask(ty) {
            Some(mask) => Ok(format!("(({})(({code}) & {mask:#x}u))", self.ctype(g, ty, span)?)),
            // C can return a b24 with more bits: it is in a uint32_t.
            None => Ok(match ty {
                Ty::Bits(n) if !matches!(n, 8 | 16 | 32 | 64) => format!("(({code}) & {:#x}u)", (1u64 << n) - 1),
                _ => code.to_string(),
            }),
        }
    }

    /// Clears the spare bits of what is at `at`, a pointer to bytes: the
    /// highest of the last byte of a value. The fields of a plain structure
    /// have none.
    fn clear_spare(&mut self, ty: &Ty, at: &str, depth: usize) -> String {
        let size = self.layout(ty).map_or(0, |l| l.size);
        match ty {
            Ty::Array(of, _) => {
                let i = format!("jack_i{depth}");
                let inner = self.clear_spare(of, &format!("({at} + {i})"), depth + 1);
                let each = self.layout(of).map_or(1, |l| l.size);
                if inner.is_empty() || each == 0 {
                    return String::new();
                }
                format!("for (uintptr_t {i} = 0; {i} < {size}; {i} += {each}) {{ {inner}}} ")
            }
            _ => match self.value_mask(ty) {
                Some(mask) => format!("{at}[{}] &= {:#x}; ", size - 1, mask >> (8 * (size - 1))),
                None => String::new(),
            },
        }
    }

    /// Whether C can call a function: it is exported, or its address is
    /// given to C.
    fn called_by_c(&mut self, decl: DeclId) -> bool {
        self.decls[decl].decl.qualifiers.export.is_some() || self.held_by_c.contains(&decl)
    }

    /// A function as a pointer: one that cannot fail, since function types
    /// have no errors.
    fn function_pointer(
        &mut self,
        g: &mut Gen,
        decl: DeclId,
        instance: Option<TypeId>,
        ty: &Ty,
        span: Span,
    ) -> R<String> {
        let name = self.fn_name(g, FnKey { decl, instance, args: Vec::new() });
        let can_fail = !matches!(self.fn_fails(decl), Fails::Cannot);
        let Ty::Function(sig) = ty else { return Ok(name) };
        if can_fail == sig.fails.is_some() {
            return Ok(name);
        }
        if can_fail {
            return unsupported(span, "a function that can fail where none may");
        }
        // Where functions that can fail are expected: one that returns no
        // error.
        let adapter = format!("{name}$$without_error");
        if g.adapters.insert(adapter.clone()) {
            let mut params = Vec::new();
            for (i, p) in sig.params.iter().enumerate() {
                params.push(format!("{} a{i}", self.ctype(g, p, span)?));
            }
            let args: Vec<String> = (0..params.len()).map(|i| format!("a{i}")).collect();
            let call = format!("{name}({})", args.join(", "));
            let body = match &sig.returns {
                Ty::Void | Ty::Never => format!("{call};"),
                returns => {
                    params.push(format!("{} *result", self.ctype(g, returns, span)?));
                    let call = self.without_spare(g, returns, &call, span)?;
                    format!("*result = {call};")
                }
            };
            let params = if params.is_empty() { "void".to_string() } else { params.join(", ") };
            let _ = writeln!(g.protos, "static uint16_t {adapter}({params});");
            let _ = write!(g.functions, "\nstatic uint16_t {adapter}({params}) {{\n    {body}\n    return 0;\n}}\n");
        }
        Ok(adapter)
    }

    /// A comptime value as C: a literal, or a constant blob.
    fn const_value(&mut self, g: &mut Gen, value: &Const, ty: &Ty, span: Span) -> R<String> {
        let ct = self.ctype(g, ty, span)?;
        Ok(match value {
            // C has no literal for the least one: it negates one that does not fit.
            Const::Int(v) if *v == i64::MIN as i128 => format!("(({ct})({}LL - 1))", v + 1),
            Const::Int(v) => match ty {
                Ty::Int { signed: true, bits: 64 } | Ty::IntLiteral => format!("(({ct}){v}LL)"),
                _ if *v < 0 => format!("(({ct}){v}LL)"),
                _ => format!("(({ct}){v}ULL)"),
            },
            Const::Bool(b) => format!("((uint8_t){})", *b as u8),
            Const::Float(bits) => match soft_format(ty) {
                Some((exponent, mantissa)) => {
                    let raw = super::ty::format_bits(f64::from_bits(*bits), exponent, mantissa);
                    format!("(({ct}){raw:#x}ULL)")
                }
                None => format!("(({ct})jack_f64({bits}ULL))"),
            },
            Const::Address(id, offset) => format!("({} + {offset})", self.global(g, *id, span)?),
            Const::Function(decl, instance) => self.function_pointer(g, *decl, *instance, ty, span)?,
            Const::List(_) | Const::Filled(..) if matches!(ty, Ty::Slice(_)) => {
                let count = elements(value);
                let Ty::Slice(view) = ty else { unreachable!() };
                let array = Ty::Array(std::rc::Rc::new(view.to.clone()), count);
                format!("((jack_slice){{{}, {}}})", self.constant(g, value, &array, span)?, count)
            }
            Const::Str(s) if !matches!(ty, Ty::StringN(_)) => slice_literal(s),
            Const::Pointer(address) => format!("((uint8_t *)(uintptr_t){address}ULL)"),
            Const::Member(id, index, None) if self.types[*id].kind == TypeKind::Errors => {
                self.error_code(g, (*id, *index)).to_string()
            }
            Const::Member(id, index, payload) if self.types[*id].kind == TypeKind::Enum && payload.is_none() => {
                let raw = if self.types[*id].backing.is_some() {
                    self.enum_values(*id).get(*index).copied().flatten().unwrap_or(0)
                } else {
                    *index as i128
                };
                format!("(({ct}){raw})")
            }
            Const::Member(id, _, payload) if self.optional_pointer(*id) => match payload.as_deref() {
                Some(address) => {
                    let pointer = Ty::pointer(Ty::Unknown, super::ty::Access::In);
                    return self.const_value(g, &address.clone(), &pointer, span);
                }
                None => "((uint8_t *)0)".into(),
            },
            Const::Struct(..) | Const::List(..) | Const::Filled(..) | Const::Member(..) | Const::Str(_) => {
                let name = self.constant(g, value, ty, span)?;
                let size = self.layout(ty).map_or(1, |l| l.size);
                format!("({{ {ct} jack_t; __builtin_memcpy(&jack_t, {name}, {size}); jack_t; }})")
            }
            _ => return unsupported(span, "this comptime value"),
        })
    }

    // -------------------------------------------------------- expressions

    /// An expression's value: comptime values become literals.
    fn gen_expr(&mut self, g: &mut Gen, e: &Expr, expected: Option<&Ty>) -> R<String> {
        // An array converts to a slice of its elements.
        if let Some(slice @ Ty::Slice(_)) = expected
            && !matches!(e.kind, ExprKind::Undefined)
        {
            let ty = self.ty_of(e, expected);
            if matches!(ty, Ty::Array(..)) {
                return self.gen_slice(g, e, &ty, slice);
            }
        }
        if !matches!(e.kind, ExprKind::Call(..) | ExprKind::Catch { .. } | ExprKind::Try(_) | ExprKind::Undefined) {
            let saved = self.diags.len();
            let folded = self.eval(e, expected, Mode::Fold);
            self.diags.truncate(saved);
            if let Ok(tv) = folded
                && !matches!(
                    tv.value,
                    Const::Unknown
                        | Const::Undefined
                        | Const::Desc(_)
                        | Const::Type(_)
                        | Const::Module(_)
                        | Const::Symbol(_)
                        | Const::Void
                        | Const::Ref(..)
                        | Const::View(..)
                )
            {
                let ty = match (&tv.ty, expected) {
                    (Ty::IntLiteral | Ty::FloatLiteral | Ty::Unknown, Some(t)) if !t.is_unknown() => t.clone(),
                    (t, _) if !t.is_unknown() => t.clone(),
                    _ => self.ty_of(e, expected),
                };
                if !ty.is_unknown() {
                    return self.const_value(g, &tv.value, &ty, e.span);
                }
            }
        }
        if let Some((id, text, _)) = self.taken_literal(e, expected) {
            return unsupported(e.span, format!("computing the {} {text} at compile time", self.types[id].name));
        }
        match &e.kind {
            ExprKind::Paren(inner) => Ok(format!("({})", self.gen_expr(g, inner, expected)?)),
            ExprKind::Str(s) => Ok(slice_literal(s)),
            ExprKind::CStr(s) => {
                let mut bytes = s.clone();
                bytes.push(0);
                Ok(format!("((uint8_t *){})", c_string(&bytes)))
            }
            ExprKind::NamedMember(..) => {
                let member = self.plain_member(e)?;
                self.gen_expr(g, &member, expected)
            }
            ExprKind::Index(base, index) if let Some(array @ Ty::Array(..)) = self.array_read(base, expected) => {
                let Ty::Array(of, n) = &array else { unreachable!() };
                let index_ty = self.index_type(index);
                let i = self.gen_expr(g, index, Some(&index_ty))?;
                let value = self.gen_expr(g, base, Some(&array))?;
                let base = Base::Mem(self.hold(g, &value, &array, base.span)?);
                let align = self.align_of(&array);
                let whole = Place { align, base, ty: array.clone(), sub: None, volatile: false, big: false };
                let place = self.element_place(g, &whole, of, *n, &i, e.span)?;
                self.load_place(g, &place, e.span)
            }
            ExprKind::Name(_) | ExprKind::Member(..) | ExprKind::Index(..) => self.gen_read(g, e),
            ExprKind::Call(callee, args) => {
                let code = self.gen_call(g, e, callee, args, expected)?;
                match expected {
                    // A call that does not return, such as panic, where a
                    // value is expected: C wants one of that type.
                    Some(t) if !matches!(t, Ty::Void | Ty::Never | Ty::Unknown) && self.ty_of(e, None) == Ty::Never => {
                        let (ct, r) = (self.ctype(g, t, e.span)?, g.temp("never"));
                        Ok(format!("({{ {code}; {ct} {r}; __builtin_memset(&{r}, 0, sizeof {r}); {r}; }})"))
                    }
                    _ => Ok(code),
                }
            }
            ExprKind::Try(inner) => {
                let f = self.gen_fallible(g, inner, expected)?;
                let defers = self.gen_defers(g, 0, true, 0)?;
                let value = f.value.map(|v| format!("{v};")).unwrap_or_default();
                Ok(format!(
                    "({{ {} if ({}) {{ uint16_t jack_error = {}; {defers} return jack_error; }} {value} }})",
                    f.setup, f.error, f.error
                ))
            }
            ExprKind::Catch { expr, binding, handler } => {
                self.gen_catch(g, e, expr, binding.as_ref(), handler, expected)
            }
            ExprKind::Unary(op, inner) => self.gen_unary(g, e, *op, inner, expected),
            ExprKind::Binary(op, l, r) => self.gen_binary(g, e, *op, l, r, expected),
            ExprKind::If { condition, then, otherwise } => {
                let ty = match expected {
                    Some(t) if !t.is_unknown() => t.clone(),
                    _ => self.ty_of(e, expected),
                };
                let c = self.gen_expr(g, condition, Some(&Ty::Bool))?;
                let a = self.gen_expr(g, then, Some(&ty))?;
                let b = self.gen_expr(g, otherwise, Some(&ty))?;
                Ok(format!("(({c}) ? ({a}) : ({b}))"))
            }
            ExprKind::Match(m) => self.gen_match_expr(g, m, expected, e.span),
            ExprKind::StructLiteral { ty, base, entries, elided } => {
                if *elided {
                    return unsupported(e.span, "a structure literal with fields left out");
                }
                let t = self.ty_of(ty, None);
                let t = match self.val_of(ty) {
                    Val::Type(t) => t,
                    _ => t,
                };
                let ct = self.ctype(g, &t, e.span)?;
                let Ty::Named(id) = t else { return unsupported(e.span, "this literal") };
                let size = self.layout(&t).map_or(1, |l| l.size);
                let mut out = format!("({{ {ct} jack_l; ");
                match base {
                    Some(base) => {
                        let b = self.gen_expr(g, base, Some(&t))?;
                        let _ = write!(out, "jack_l = {b}; ");
                    }
                    None => {
                        let _ = write!(out, "__builtin_memset(&jack_l, 0, {size}); ");
                    }
                }
                let whole = Place {
                    align: self.align_of(&t),
                    base: Base::Mem("jack_l.b".into()),
                    ty: t.clone(),
                    sub: None,
                    volatile: false,
                    big: false,
                };
                for entry in entries {
                    let mut place = self.field_place(g, &whole, id, &entry.field.name, false, entry.field.span)?;
                    for index in &entry.indices {
                        let Ty::Array(of, n) = place.ty.clone() else { return unsupported(index.span, "this index") };
                        let index_ty = self.index_type(index);
                        let i = self.gen_expr(g, index, Some(&index_ty))?;
                        place = self.element_place(g, &place, &of, n, &i, index.span)?;
                    }
                    let fty = place.ty.clone();
                    // The indices come first, and once.
                    let (pins, place) = pin(g, place);
                    if is_undefined(&entry.value) {
                        out.push_str(&left_as_is(&pins, &place));
                        continue;
                    }
                    let v = self.gen_expr(g, &entry.value, Some(&fty))?;
                    let store = self.store_place(g, &place, &v, entry.value.span)?;
                    let _ = if pins.is_empty() { write!(out, "{store} ") } else { write!(out, "{{ {pins}{store} }} ") };
                }
                out.push_str("jack_l; })");
                Ok(out)
            }
            ExprKind::ArrayLiteral(elements) if elements.iter().all(is_undefined) && !elements.is_empty() => {
                let t = self.ty_of(e, expected);
                self.gen_expr(g, &Expr { kind: ExprKind::Undefined, span: e.span }, expected.or(Some(&t)))
            }
            ExprKind::Repeat(element, _) if is_undefined(element) => {
                let t = self.ty_of(e, expected);
                self.gen_expr(g, &Expr { kind: ExprKind::Undefined, span: e.span }, expected.or(Some(&t)))
            }
            ExprKind::ArrayLiteral(elements) => {
                let t = match expected {
                    Some(t @ Ty::Array(..)) => t.clone(),
                    _ => self.ty_of(e, expected),
                };
                let Ty::Array(of, n) = &t else { return unsupported(e.span, "this array literal") };
                let ct = self.ctype(g, &t, e.span)?;
                let mut out = format!("({{ {ct} jack_a; ");
                let whole = Place {
                    align: self.align_of(&t),
                    base: Base::Mem("jack_a.b".into()),
                    ty: t.clone(),
                    sub: None,
                    volatile: false,
                    big: false,
                };
                for (i, element) in elements.iter().enumerate().filter(|(_, e)| !is_undefined(e)) {
                    let place = self.element_place(g, &whole, of, *n, &i.to_string(), element.span)?;
                    let v = self.gen_expr(g, element, Some(of))?;
                    let store = self.store_place(g, &place, &v, element.span)?;
                    let _ = write!(out, "{store} ");
                }
                out.push_str("jack_a; })");
                Ok(out)
            }
            ExprKind::Repeat(element, _) => {
                let t = match expected {
                    Some(t @ Ty::Array(..)) => t.clone(),
                    _ => self.ty_of(e, expected),
                };
                let Ty::Array(of, n) = &t else { return unsupported(e.span, "this repeat literal") };
                let ct = self.ctype(g, &t, e.span)?;
                let v = self.gen_expr(g, element, Some(of))?;
                let whole = Place {
                    align: self.align_of(&t),
                    base: Base::Mem("jack_a.b".into()),
                    ty: t.clone(),
                    sub: None,
                    volatile: false,
                    big: false,
                };
                let place = self.element_place(g, &whole, of, *n, "jack_i", element.span)?;
                let store = self.store_place(g, &place, "jack_v", element.span)?;
                let ect = self.ctype(g, of, element.span)?;
                Ok(format!(
                    "({{ {ct} jack_a; {ect} jack_v = {v}; for (uintptr_t jack_i = 0; jack_i < {n}; jack_i++) {store} jack_a; }})"
                ))
            }
            ExprKind::Slice(base, low, high) => {
                let bty = self.ty_of(base, None);
                // What is sliced comes first, and once.
                let whole = g.temp("whole");
                let (slice, len, es) = match &bty {
                    Ty::Array(of, n) => {
                        let view = Ty::slice((**of).clone(), super::ty::Access::In);
                        let s = self.gen_slice(g, base, &bty, &view)?;
                        (s, n.to_string(), self.layout(of).map_or(1, |l| l.size))
                    }
                    Ty::Slice(p) => {
                        let s = self.gen_expr(g, base, None)?;
                        (s, format!("{whole}.len"), self.layout(&p.to).map_or(1, |l| l.size))
                    }
                    Ty::Str => (self.gen_expr(g, base, None)?, format!("{whole}.len"), 1),
                    _ => return unsupported(e.span, "slicing this type"),
                };
                let lo = match low {
                    Some(l) => {
                        let bound = self.index_type(l);
                        self.gen_expr(g, l, Some(&bound))?
                    }
                    None => "0".into(),
                };
                let hi = match high {
                    Some(h) => {
                        let bound = self.index_type(h);
                        self.gen_expr(g, h, Some(&bound))?
                    }
                    None => len,
                };
                Ok(format!(
                    "({{ jack_slice {whole} = {slice}; uintptr_t jack_lo = {lo}; \
                     (jack_slice){{{whole}.ptr + jack_lo * {es}, (uintptr_t)({hi}) - jack_lo}}; }})"
                ))
            }
            ExprKind::Comptime(inner) => {
                let ty = self.ty_of(inner, expected);
                let value = self.comptime_eval(inner, expected, "");
                self.const_value(g, &value, &ty, e.span)
            }
            ExprKind::Undefined => {
                let ty = expected.cloned().unwrap_or(Ty::Unknown);
                let ct = self.ctype(g, &ty, e.span)?;
                // clang rejects reading what nothing wrote; any value will do.
                Ok(format!("({{ {ct} jack_u = {{0}}; jack_u; }})"))
            }
            _ => unsupported(e.span, "this expression"),
        }
    }

    /// What an expression is, or what the pointer it is points to.
    pub fn through_pointer(&mut self, e: &Expr) -> Expr {
        if matches!(self.ty_of(e, None), Ty::Pointer(_)) { super::eval::deref(e) } else { e.clone() }
    }

    /// Reads a name, a member or an element.
    fn gen_read(&mut self, g: &mut Gen, e: &Expr) -> R<String> {
        // Members that are not fields: lengths and slices' parts.
        if let ExprKind::Member(base, member) = &e.kind {
            let bty = self.ty_of(base, None);
            match (&bty, member.name.as_str()) {
                (Ty::Slice(_) | Ty::Str, "length") => return Ok(format!("(({}).len)", self.gen_expr(g, base, None)?)),
                (Ty::StringN(n), "length") => {
                    let place = self.string_place(g, base)?;
                    return Ok(format!(
                        "jack_ld({place} + {}, {p}, 0, {p})",
                        string_length(*n),
                        p = super::ty::pointer_bytes()
                    ));
                }
                (Ty::Slice(_), "pointer") => return Ok(format!("(({}).ptr)", self.gen_expr(g, base, None)?)),
                (Ty::Pointer(p), "length") if matches!(p.to, Ty::StringN(_)) => {
                    let string = super::eval::deref(base);
                    let length = Expr { kind: ExprKind::Member(Box::new(string), member.clone()), span: e.span };
                    return self.gen_read(g, &length);
                }
                _ => {}
            }
            // A field of a value that is not stored: hold it in a temporary.
            if !matches!(bty, Ty::Pointer(_)) && self.gen_place(g, base).is_err() && self.is_blob(&bty) {
                let ct = self.ctype(g, &bty, base.span)?;
                let v = self.gen_expr(g, base, None)?;
                let Ty::Named(id) = bty else { return unsupported(e.span, "this member") };
                let whole = Place {
                    align: self.align_of(&bty),
                    base: Base::Mem("jack_m.b".into()),
                    ty: bty.clone(),
                    sub: None,
                    volatile: false,
                    big: false,
                };
                let place = self.field_place(g, &whole, id, &member.name, false, e.span)?;
                let load = self.load_place(g, &place, e.span)?;
                return Ok(format!("({{ {ct} jack_m = {v}; {load}; }})"));
            }
        }
        if let ExprKind::Name(name) = &e.kind
            && self.lookup_binding(name).is_none()
            && let Some(Item::Decl(id)) = self.lookup_item(self.ctx.module, name)
            && matches!(self.decls[id].decl.kind, DeclKind::Function { .. })
        {
            return unsupported(e.span, "a function as a runtime value");
        }
        let place = self.gen_place(g, e)?;
        self.load_place(g, &place, e.span)
    }

    fn gen_unary(&mut self, g: &mut Gen, e: &Expr, op: UnaryOp, inner: &Expr, expected: Option<&Ty>) -> R<String> {
        match op {
            UnaryOp::AddressOf => {
                let place = self.gen_place(g, inner)?;
                self.address(&place, e.span)
            }
            UnaryOp::Deref => self.gen_read(g, e).or_else(|_| {
                let place = self.gen_place(g, e)?;
                self.load_place(g, &place, e.span)
            }),
            UnaryOp::Not => Ok(format!("((uint8_t)!({}))", self.gen_expr(g, inner, Some(&Ty::Bool))?)),
            UnaryOp::Negate => {
                let ty = self.ty_of(e, expected);
                let v = self.gen_expr(g, inner, Some(&ty))?;
                if let Some(operator) = self.declared_negation(&ty) {
                    return Ok(format!("{}({v})", self.operator_name(g, operator)));
                }
                if let Some((decl, of)) = self.software_operator(&ty, "-", 1) {
                    return Ok(format!("{}({v})", self.software_name(g, decl, of, e.span)?));
                }
                let ct = self.ctype(g, &ty, e.span)?;
                match &ty {
                    Ty::Int { bits, .. } if g.checked => {
                        let w = self.whereabouts(g, e.span);
                        Ok(format!("JACK_CHECKED(sub, {ct}, 0, {v}, {w})"))
                    }
                    Ty::Int { bits, .. } => Ok(format!("(({ct})(uint{bits}_t)(0 - (uint{bits}_t)({v})))")),
                    _ => Ok(format!("(-({v}))")),
                }
            }
            UnaryOp::BitNot => {
                let ty = self.ty_of(e, expected);
                let v = self.gen_expr(g, inner, Some(&ty))?;
                let ct = self.ctype(g, &ty, e.span)?;
                let Ty::Bits(n) = ty else { return unsupported(e.span, "~ on this type") };
                Ok(format!("(({ct})(~({v}) & {}ULL))", mask(n)))
            }
        }
    }

    fn gen_binary(
        &mut self,
        g: &mut Gen,
        e: &Expr,
        op: BinaryOp,
        l: &Expr,
        r: &Expr,
        expected: Option<&Ty>,
    ) -> R<String> {
        use BinaryOp::*;
        if matches!(op, And | Or) {
            // Both operands are always evaluated.
            let a = self.gen_expr(g, l, Some(&Ty::Bool))?;
            let b = self.gen_expr(g, r, Some(&Ty::Bool))?;
            let c = if op == And { "&&" } else { "||" };
            return Ok(format!("({{ uint8_t jack_x = {a}; uint8_t jack_y = {b}; (uint8_t)(jack_x {c} jack_y); }})"));
        }
        let comparison = matches!(op, Eq | Ne | Lt | Le | Gt | Ge);
        // The operands' type: a literal takes the other operand's.
        let lt = self.ty_of(l, None);
        let rt = self.ty_of(r, None);
        let operand = match (&lt, &rt) {
            (Ty::IntLiteral | Ty::FloatLiteral, t) if !matches!(t, Ty::IntLiteral | Ty::FloatLiteral) => rt.clone(),
            _ if matches!(lt, Ty::IntLiteral | Ty::FloatLiteral) => {
                if comparison {
                    lt.clone()
                } else {
                    expected.cloned().unwrap_or(lt.clone())
                }
            }
            _ => lt.clone(),
        };
        let shift = matches!(op, Shl | Shr);
        let a = self.gen_expr(g, l, Some(&operand))?;
        let b = if shift { self.gen_expr(g, r, None)? } else { self.gen_expr(g, r, Some(&operand))? };
        if let Some(operator) = self.declared_operator(op, &operand) {
            return self.operator_call(g, operator, &operand, &a, &b, e.span);
        }
        if comparison && let Some(operator) = self.software_binary(op, &operand) {
            self.software_name(g, operator.decl, operator.of, e.span)?;
            return self.operator_call(g, operator, &operand, &a, &b, e.span);
        }
        if comparison {
            let c = match op {
                Eq => "==",
                Ne => "!=",
                Lt => "<",
                Le => "<=",
                Gt => ">",
                _ => ">=",
            };
            if self.is_blob(&operand) {
                let equal = self.equal_function(g, &operand, e.span)?;
                let ct = self.ctype(g, &operand, e.span)?;
                let not = if op == Ne { "!" } else { "" };
                return Ok(format!(
                    "({{ {ct} jack_x = {a}; {ct} jack_y = {b}; (uint8_t){not}{equal}(jack_x.b, jack_y.b); }})"
                ));
            }
            return Ok(format!("((uint8_t)(({a}) {c} ({b})))"));
        }
        self.arithmetic(g, op, &operand, &a, &b, e.span)
    }

    fn operator_name(&mut self, g: &mut Gen, operator: Operator) -> String {
        self.fn_name(g, FnKey { decl: operator.decl, instance: Some(operator.of), args: Vec::new() })
    }

    /// The call of an operator that a type declares. The left operand is
    /// evaluated first, also in `a > b`, which is `b < a`.
    fn operator_call(&mut self, g: &mut Gen, operator: Operator, ty: &Ty, a: &str, b: &str, span: Span) -> R<String> {
        let ct = self.ctype(g, ty, span)?;
        let name = self.operator_name(g, operator);
        let (first, second) = if operator.swapped { ("jack_y", "jack_x") } else { ("jack_x", "jack_y") };
        let not = if operator.negated { "(uint8_t)!" } else { "" };
        Ok(format!("({{ {ct} jack_x = {a}; {ct} jack_y = {b}; {not}{name}({first}, {second}); }})"))
    }

    /// An arithmetic or bitwise operation on values of one type: wrapping
    /// through unsigned operations, checked in a checked build.
    fn arithmetic(&mut self, g: &mut Gen, op: BinaryOp, ty: &Ty, a: &str, b: &str, span: Span) -> R<String> {
        use BinaryOp::*;
        let ct = self.ctype(g, ty, span)?;
        let w = self.whereabouts(g, span);
        let checked = g.checked as u8;
        Ok(match ty {
            Ty::Int { bits, .. } | Ty::Bits(bits) if matches!(ty, Ty::Bits(_)) => {
                let m = mask(*bits);
                let bits = *bits;
                match op {
                    BitAnd => format!("(({ct})(({a}) & ({b})))"),
                    BitOr => format!("(({ct})(({a}) | ({b})))"),
                    BitXor => format!("(({ct})(({a}) ^ ({b})))"),
                    Shl => format!("(({ct})(JACK_SHL({ct}, {ct}, {a}, {b}, {bits}) & {m}ULL))"),
                    Shr => format!("JACK_SHR({ct}, {a}, {b}, {bits})"),
                    _ => return unsupported(span, "this operator on bits"),
                }
            }
            Ty::Int { bits, signed } => {
                let u = format!("uint{bits}_t");
                let _ = signed;
                match op {
                    Add | Sub | Mul if g.checked => {
                        let name = match op {
                            Add => "add",
                            Sub => "sub",
                            _ => "mul",
                        };
                        format!("JACK_CHECKED({name}, {ct}, {a}, {b}, {w})")
                    }
                    Add | AddWrap => format!("JACK_WRAP(+, {ct}, {u}, {a}, {b})"),
                    Sub | SubWrap => format!("JACK_WRAP(-, {ct}, {u}, {a}, {b})"),
                    Mul | MulWrap => format!("JACK_WRAP(*, {ct}, {u}, {a}, {b})"),
                    Div => format!("JACK_DIV({ct}, {u}, {a}, {b}, {checked}, 0, {w})"),
                    Rem => format!("JACK_DIV({ct}, {u}, {a}, {b}, {checked}, 1, {w})"),
                    Shl => format!("JACK_SHL({ct}, {u}, {a}, {b}, {bits})"),
                    Shr => format!("JACK_SHR({ct}, {a}, {b}, {bits})"),
                    _ => return unsupported(span, "this operator on integers"),
                }
            }
            Ty::IntLiteral => {
                let c = match op {
                    Add | AddWrap => "+",
                    Sub | SubWrap => "-",
                    Mul | MulWrap => "*",
                    Div => "/",
                    Rem => "%",
                    _ => return unsupported(span, "this operator on literals"),
                };
                format!("(({a}) {c} ({b}))")
            }
            Ty::Float { .. } if let Some(operator) = self.software_binary(op, ty) => {
                self.software_name(g, operator.decl, operator.of, span)?;
                return self.operator_call(g, operator, ty, a, b, span);
            }
            Ty::Float { .. } | Ty::FloatLiteral => {
                let c = match op {
                    Add => "+",
                    Sub => "-",
                    Mul => "*",
                    Div => "/",
                    _ => return unsupported(span, "this operator on floats"),
                };
                format!("(({ct})(({a}) {c} ({b})))")
            }
            _ => return unsupported(span, format!("arithmetic on {}", self.show(ty))),
        })
    }

    // -------------------------------------------------------------- calls

    fn gen_call(&mut self, g: &mut Gen, e: &Expr, callee: &Expr, args: &[Expr], expected: Option<&Ty>) -> R<String> {
        if self.std_path(callee).is_some_and(|p| p == ["std", "io", "stdout", "print"]) {
            return self.gen_print(g, e, args);
        }
        let (code, fails) = self.call_code(g, e, callee, args, expected)?;
        if fails {
            return unsupported(e.span, "a call that can fail outside try or catch");
        }
        Ok(code)
    }

    /// The C call, and whether it returns an error code: then its result
    /// goes through a pointer, which `gen_fallible` provides.
    fn call_code(
        &mut self,
        g: &mut Gen,
        e: &Expr,
        callee: &Expr,
        args: &[Expr],
        expected: Option<&Ty>,
    ) -> R<(String, bool)> {
        let (val, args) = self.callee_of(callee, args);
        let (decl, instance, receiver) = match val {
            Val::Func { decl, instance, receiver } => (decl, instance, receiver),
            Val::Builtin(b) => return self.gen_builtin(g, e, b, args, expected).map(|c| (c, false)),
            Val::Value(_) | Val::Const(..) => match &self.candidates(callee)[..] {
                [Const::Function(decl, instance)] => (*decl, *instance, false),
                [] => return unsupported(callee.span, "a call through a runtime function value"),
                targets => {
                    let targets = targets.to_vec();
                    let fails = matches!(self.ty_of(callee, None), Ty::Function(sig) if sig.fails.is_some());
                    return self.gen_table_call(g, callee, args, &targets).map(|c| (c, fails));
                }
            },
            _ => return unsupported(callee.span, "a call to a function the compiler does not know"),
        };
        let (bound, info) = self.bind_arguments(decl, instance, receiver as usize, args);
        let mut cargs = Vec::new();
        if receiver {
            let ExprKind::Member(base, _) = &callee.kind else { return unsupported(callee.span, "this receiver") };
            let first = info.params.first().map(|p| p.ty.clone()).unwrap_or(Ty::Unknown);
            let bty = self.ty_of(base, None);
            let code = match (&first, &bty) {
                (Ty::Pointer(_), Ty::Pointer(_)) => self.gen_expr(g, base, None)?,
                (Ty::Pointer(_), _) => {
                    match self.gen_place(g, base) {
                        Ok(place) => self.address(&place, base.span)?,
                        // A temporary: the receiver reads it there.
                        Err(_) => {
                            let value = self.gen_expr(g, base, None)?;
                            self.hold(g, &value, &bty, base.span)?
                        }
                    }
                }
                // By value: what the pointer points to.
                (_, Ty::Pointer(_)) => self.gen_expr(g, &super::eval::deref(base), Some(&first))?,
                _ => self.gen_expr(g, base, Some(&first))?,
            };
            cargs.push(code);
        }
        for (arg, param) in args.iter().zip(info.params.iter().skip(receiver as usize)) {
            if !param.comptime {
                cargs.push(self.gen_expr(g, arg, Some(&param.ty))?);
            }
        }
        if bound.iter().any(|(_, value)| *value == Const::Unknown) {
            return unsupported(e.span, "a comptime argument the compiler cannot compute");
        }
        let name = self.fn_name(g, FnKey { decl, instance, args: bound });
        let fails = !matches!(self.fn_fails(decl), Fails::Cannot);
        let call = format!("{name}({})", cargs.join(", "));
        if self.decls[decl].decl.qualifiers.external.is_some() {
            return Ok((self.without_spare(g, &info.returns, &call, e.span)?, fails));
        }
        Ok((call, fails))
    }

    /// A call through a comptime table indexed at runtime. The function
    /// keeps its own frame, so that the stack analysis knows what it calls.
    fn gen_table_call(&mut self, g: &mut Gen, callee: &Expr, args: &[Expr], targets: &[Const]) -> R<String> {
        let Ty::Function(sig) = self.ty_of(callee, None) else { return unsupported(callee.span, "this callee") };
        let mut names = Vec::new();
        for target in targets {
            let Const::Function(decl, instance) = target else {
                return unsupported(callee.span, "a table with entries that are not known");
            };
            names.push(self.function_pointer(g, *decl, *instance, &Ty::Function(sig.clone()), callee.span)?);
        }
        g.stack.tables.push((g.current.clone(), names));
        g.through_table = true;
        let pointer = self.gen_expr(g, callee, None)?;
        let mut cargs = Vec::new();
        for (arg, ty) in args.iter().zip(&sig.params) {
            cargs.push(self.gen_expr(g, arg, Some(ty))?);
        }
        let call = format!("({pointer})({})", cargs.join(", "));
        let external =
            |t: &Const| matches!(t, Const::Function(d, _) if self.decls[*d].decl.qualifiers.external.is_some());
        if sig.fails.is_none() && targets.iter().any(external) {
            return self.without_spare(g, &sig.returns, &call, callee.span);
        }
        Ok(call)
    }

    /// Runs an expression that can fail, keeping its error code and value.
    fn gen_fallible(&mut self, g: &mut Gen, e: &Expr, expected: Option<&Ty>) -> R<Fallible> {
        let ty = self.ty_of(e, expected);
        let error = g.temp("e");
        let value = g.temp("v");
        match &e.kind {
            ExprKind::Paren(inner) => self.gen_fallible(g, inner, expected),
            ExprKind::Call(callee, args) => {
                let (val, given) = self.callee_of(callee, args);
                if let Val::Builtin(Builtin::From(target)) = val {
                    return self.gen_failing_conversion(g, &target, args, e.span);
                }
                if let Val::Builtin(Builtin::Math(f)) = val {
                    let Some(errs) = self.math_errors(f) else {
                        return unsupported(e.span, "try or catch on a call that cannot fail");
                    };
                    let code = self.error_code(g, errs.items[0]);
                    let (ct, a, b) = self.math_operands(g, &ty, given, e.span)?;
                    let op = &f[..3];
                    let setup = format!(
                        "{ct} {value}; uint16_t {error}; {{ {ct} jack_x = {a}; {ct} jack_y = {b}; {error} = __builtin_{op}_overflow(jack_x, jack_y, &{value}) ? {code} : 0; }}"
                    );
                    return Ok(Fallible { setup, error, value: Some(value) });
                }
                let (call, fails) = self.call_code(g, e, callee, args, expected)?;
                // The type says that it can fail, and the function given here
                // does not.
                if !fails {
                    if ty == Ty::Void {
                        return Ok(Fallible { setup: format!("{call}; uint16_t {error} = 0;"), error, value: None });
                    }
                    let ct = self.ctype(g, &ty, e.span)?;
                    let setup = format!("{ct} {value} = {call}; uint16_t {error} = 0;");
                    return Ok(Fallible { setup, error, value: Some(value) });
                }
                if ty == Ty::Void {
                    return Ok(Fallible { setup: format!("uint16_t {error} = {call};"), error, value: None });
                }
                let ct = self.ctype(g, &ty, e.span)?;
                let call = if call.ends_with("()") {
                    format!("{}&{value})", &call[..call.len() - 1])
                } else {
                    format!("{}, &{value})", &call[..call.len() - 1])
                };
                Ok(Fallible { setup: format!("{ct} {value}; uint16_t {error} = {call};"), error, value: Some(value) })
            }
            _ => unsupported(e.span, "this expression that can fail"),
        }
    }

    /// `T.from(x)` when the value may not fit: the error is a code.
    fn gen_failing_conversion(&mut self, g: &mut Gen, to: &Ty, args: &[Expr], span: Span) -> R<Fallible> {
        let [arg] = args else { return unsupported(span, "this conversion") };
        let bytes = super::expr::literal_bytes(arg);
        // A literal can be out of range too.
        let from = match self.ty_of(arg, bytes.as_ref()) {
            Ty::IntLiteral => Ty::Int { signed: true, bits: 64 },
            from => from,
        };
        if *to == from && matches!(arg.kind, ExprKind::Int(_)) {
            let (error, value) = (g.temp("e"), g.temp("v"));
            let (ct, x) = (self.ctype(g, to, span)?, self.gen_expr(g, arg, Some(to))?);
            return Ok(Fallible {
                setup: format!("{ct} {value} = {x}; uint16_t {error} = 0;"),
                error,
                value: Some(value),
            });
        }
        let wide = Ty::Int { signed: true, bits: 64 };
        let literal = matches!(arg.kind, ExprKind::Int(_));
        let errs = match self.conversion_errors(to, &from) {
            None if literal => self.conversion_errors(&Ty::Int { signed: true, bits: 32 }, &wide),
            errs => errs,
        };
        let Some(errs) = errs else {
            return unsupported(span, "catch on a conversion that cannot fail");
        };
        let code = self.error_code(g, errs.items[0]);
        let error = g.temp("e");
        let value = g.temp("v");
        let ct = self.ctype(g, to, span)?;
        let sct = self.ctype(g, &from, span)?;
        let mut x = self.gen_expr(g, arg, bytes.as_ref())?;
        // An enum made from bytes.
        let (sct, from) = match to {
            Ty::Named(id) if self.types[*id].kind == TypeKind::Enum && self.is_blob(&from) => {
                let size = self.layout(&from).map_or(1, |l| l.size);
                let big = self.word_is_big(&from) as u8;
                x = format!("({{ {sct} jack_b = {x}; ({ct})jack_ld(jack_b.b, {size}, {big}, 1); }})");
                x = self.without_spare(g, to, &x, span)?;
                let backing = self.types[*id].backing.clone().unwrap_or(from);
                (self.ctype(g, &backing, span)?, backing)
            }
            _ => (sct, from),
        };
        // To an integer, an f64 has every value of the other formats.
        let double = Ty::Float { exponent: 11, mantissa: 52 };
        let (from, x) = match (to, soft_format(&from)) {
            (Ty::Int { .. }, Some(_)) => {
                let x = self.convert_float(g, &double, &from, &x, span)?;
                (double, x)
            }
            _ => (from, x),
        };
        let setup = match (to, &from) {
            (Ty::Int { .. } | Ty::Char, Ty::Int { .. } | Ty::Char) => {
                let range = |t: &Ty| match t {
                    Ty::Int { signed: true, bits } => (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1),
                    Ty::Int { signed: false, bits } => (0, (1i128 << bits) - 1),
                    _ => (0, 255),
                };
                let (low, high) = range(to);
                format!(
                    "{ct} {value} = 0; uint16_t {error} = 0; {{ {sct} jack_x = {x}; if ((__int128)jack_x < (__int128)({}LL - 1) || (__int128)jack_x > (__int128){high}ULL) {error} = {code}; else {value} = ({ct})jack_x; }}",
                    low + 1
                )
            }
            (Ty::Named(id), _) if self.types[*id].kind == TypeKind::Enum => {
                let values = self.enum_values(*id);
                let tests: Vec<String> = values.iter().flatten().map(|v| format!("jack_x == {v}")).collect();
                format!(
                    "{ct} {value} = 0; uint16_t {error} = 0; {{ {sct} jack_x = {x}; if ({}) {value} = ({ct})jack_x; else {error} = {code}; }}",
                    if tests.is_empty() { "0".to_string() } else { tests.join(" || ") }
                )
            }
            // Rounds toward zero; NaN and what does not fit fail.
            (Ty::Int { signed, bits }, Ty::Float { .. } | Ty::FloatLiteral) => {
                let above = |power: u32| format!("0x1p{power}");
                let low = match (*signed, *bits) {
                    (false, _) => "jack_x > -1.0".to_string(),
                    (true, 64) => format!("jack_x >= -{}", above(63)),
                    (true, bits) => format!("jack_x > -{} - 1.0", above(bits - 1)),
                };
                let high = above(if *signed { bits - 1 } else { *bits });
                format!(
                    "{ct} {value} = 0; uint16_t {error} = 0; {{ double jack_x = {x}; if ({low} && jack_x < {high}) {value} = ({ct})jack_x; else {error} = {code}; }}"
                )
            }
            // A copy of bytes, checked where an enum misses a pattern.
            (Ty::Named(_) | Ty::Array(..), _) => {
                let whole = Place {
                    align: self.align_of(to),
                    base: Base::Mem(format!("{value}.b")),
                    ty: to.clone(),
                    sub: None,
                    volatile: false,
                    big: false,
                };
                let mut tests = Vec::new();
                self.enum_tests(g, &whole, &mut tests, span)?;
                let clear = self.clear_spare(to, &format!("{value}.b"), 0);
                let copy = if self.is_blob(&from) {
                    format!("{sct} jack_x = {x}; __builtin_memcpy(&{value}, &jack_x, sizeof {value}); {clear}")
                } else {
                    let size = self.layout(to).map_or(1, |l| l.size);
                    let big = self.word_is_big(to) as u8;
                    format!("jack_st({value}.b, {size}, {big}, 1, (uint64_t)({x})); {clear}")
                };
                format!(
                    "{ct} {value}; uint16_t {error} = 0; {{ {copy} if (!({})) {error} = {code}; }}",
                    tests.join(" && ")
                )
            }
            _ => return unsupported(span, "this conversion that can fail"),
        };
        Ok(Fallible { setup, error, value: Some(value) })
    }

    /// The conditions that every enum inside a value holds one of its
    /// members.
    fn enum_tests(&mut self, g: &mut Gen, place: &Place, tests: &mut Vec<String>, span: Span) -> R<()> {
        if self.rejects_patterns(&place.ty.clone(), false).is_none() {
            return Ok(());
        }
        match place.ty.clone() {
            Ty::Named(id) if self.types[id].kind == TypeKind::Enum => {
                let v = self.load_place(g, place, span)?;
                let values = self.enum_values(id);
                let members: Vec<String> = values.iter().flatten().map(|m| format!("{v} == {m}")).collect();
                tests.push(format!("({})", members.join(" || ")));
            }
            Ty::Named(id) => {
                for member in self.members(id) {
                    if let Some(name) = &member.name {
                        let field = self.field_place(g, place, id, name, false, span)?;
                        self.enum_tests(g, &field, tests, span)?;
                    }
                }
            }
            Ty::Array(of, n) if n <= 256 => {
                for i in 0..n {
                    let element = self.element_place(g, place, &of, n, &i.to_string(), span)?;
                    self.enum_tests(g, &element, tests, span)?;
                }
            }
            _ => return unsupported(span, "checking this many enums"),
        }
        Ok(())
    }

    fn gen_catch(
        &mut self,
        g: &mut Gen,
        e: &Expr,
        expr: &Expr,
        binding: Option<&ast::Ident>,
        handler: &CatchHandler,
        expected: Option<&Ty>,
    ) -> R<String> {
        let ty = match expected {
            Some(t) if !t.is_unknown() => t.clone(),
            _ => self.ty_of(e, expected),
        };
        let f = self.gen_fallible(g, expr, Some(&ty))?;
        let ct = self.ctype(g, &ty, e.span)?;
        let r = g.temp("r");
        self.ctx.scopes.push(HashMap::new());
        let bind = match binding {
            Some(b) => {
                self.bind_local(b, Ty::Unknown, false, None, LocalKind::Binding);
                format!("uint16_t l_{} = {}; (void)l_{};", b.name, f.error, b.name)
            }
            None => String::new(),
        };
        let void = ty == Ty::Void;
        let handled = match handler {
            CatchHandler::Value(fallback) => {
                let v = self.gen_expr(g, fallback, Some(&ty))?;
                if void { format!("(void)({v});") } else { format!("{r} = {v};") }
            }
            CatchHandler::Block(block) => self.gen_block(g, block, 0)?,
            CatchHandler::Match(m) => {
                let mut out = String::new();
                let mut first = true;
                for arm in &m.arms {
                    let mut tests = Vec::new();
                    for pattern in &arm.patterns {
                        let Pattern::Value(p) = pattern else { return unsupported(m.span, "this error pattern") };
                        let Const::Member(set, i, None) = self.comptime_eval(p, None, "") else {
                            return unsupported(p.span, "this error pattern");
                        };
                        let code = self.error_code(g, (set, i));
                        tests.push(format!("{} == {code}", f.error));
                    }
                    let condition = join_tests(&tests);
                    let keyword = if first { "if" } else { "else if" };
                    first = false;
                    let body = self.gen_arm(g, &arm.body, 0, if void { None } else { Some((&r, &ty)) })?;
                    let _ = write!(out, "{keyword} ({condition}) {{ {body} }} ");
                }
                out
            }
        };
        self.ctx.scopes.pop();
        let success = match &f.value {
            Some(v) if !void => format!("{r} = {v};"),
            _ => String::new(),
        };
        let decl = if void { String::new() } else { format!("{ct} {r}; __builtin_memset(&{r}, 0, sizeof {r});") };
        let result = if void { "(void)0;".to_string() } else { format!("{r};") };
        Ok(format!("({{ {decl} {} if ({}) {{ {bind} {handled} }} else {{ {success} }} {result} }})", f.setup, f.error))
    }

    fn gen_builtin(
        &mut self,
        g: &mut Gen,
        e: &Expr,
        builtin: Builtin,
        args: &[Expr],
        expected: Option<&Ty>,
    ) -> R<String> {
        let w = self.whereabouts(g, e.span);
        match builtin {
            Builtin::Assert => {
                let [arg] = args else { return unsupported(e.span, "this assert") };
                // The build checks it once the code exists.
                if !g.assertions || super::expr::reads_stack_size(arg) {
                    return Ok("((void)0)".into());
                }
                let c = self.gen_expr(g, arg, Some(&Ty::Bool))?;
                Ok(format!("((void)(({c}) || (jack_panic(\"the assertion is false\", 22, {w}), 0)))"))
            }
            Builtin::Panic => {
                let [arg] = args else { return unsupported(e.span, "this panic") };
                let m = self.gen_expr(g, arg, Some(&Ty::Str))?;
                let file = c_string(g.file.as_bytes());
                let line = self.line(e.span);
                Ok(format!(
                    "({{ jack_slice jack_m = {m}; jack_panic_at((const char *)jack_m.ptr, jack_m.len, {file}, sizeof({file}) - 1, {line}); }})"
                ))
            }
            Builtin::UnionMember { union, payload } => {
                let [arg] = args else { return unsupported(e.span, "this union member") };
                let t = Ty::Named(union);
                if self.optional_pointer(union) {
                    return self.gen_expr(g, arg, Some(&payload));
                }
                let ExprKind::Call(callee, _) = &e.kind else { return unsupported(e.span, "this union member") };
                let ExprKind::Member(_, member) = &callee.kind else { return unsupported(e.span, "this union member") };
                let index = self
                    .members(union)
                    .iter()
                    .position(|m| m.name.as_deref() == Some(member.name.as_str()))
                    .unwrap_or(0);
                let ct = self.ctype(g, &t, e.span)?;
                let size = self.layout(&t).map_or(1, |l| l.size);
                let whole = Place {
                    align: self.align_of(&t),
                    base: Base::Mem("jack_u.b".into()),
                    ty: t.clone(),
                    sub: None,
                    volatile: false,
                    big: false,
                };
                let tag_width = self.type_layout(union).fields.first().map_or(8, |f| f.0);
                let tag = self.tag_value(union, index);
                let tag_store = if tag_width.is_multiple_of(8) {
                    format!("jack_st(jack_u.b, {}, 0, 1, {tag});", tag_width / 8)
                } else {
                    format!("jack_u.b[0] = (uint8_t)jack_set_bits(jack_u.b[0], 1, 0, {tag_width}, {tag});")
                };
                let payload_place = self.union_payload(&whole, union, index);
                let v = self.gen_expr(g, arg, Some(&payload))?;
                let store = self.store_place(g, &payload_place, &v, arg.span)?;
                Ok(format!("({{ {ct} jack_u; __builtin_memset(&jack_u, 0, {size}); {tag_store} {store} jack_u; }})"))
            }
            Builtin::Literal(to) => {
                let [arg] = args else { return unsupported(e.span, "this literal") };
                self.gen_expr(g, arg, Some(&to))
            }
            Builtin::Truncate(to) => {
                let [arg] = args else { return unsupported(e.span, "this truncate") };
                let ct = self.ctype(g, &to, e.span)?;
                let Ty::Int { bits, .. } = to else { return unsupported(e.span, "this truncate") };
                let v = self.gen_expr(g, arg, None)?;
                Ok(format!("(({ct})(uint{bits}_t)({v}))"))
            }
            Builtin::From(to) => {
                let [arg] = args else { return unsupported(e.span, "this conversion") };
                let literal = super::expr::literal_bytes(arg);
                let from = self.ty_of(arg, literal.as_ref());
                if self.conversion_errors(&to, &from).is_some() {
                    return unsupported(e.span, "a conversion that can fail outside catch");
                }
                // `f32.from(0.5)` gives a literal its type.
                if let (Ty::Float { .. }, Ty::FloatLiteral) = (&to, &from) {
                    return self.gen_expr(g, arg, Some(&to));
                }
                let ct = self.ctype(g, &to, e.span)?;
                // Between bits and a float, the bits stay the same.
                if let (Ty::Bits(n), Ty::Float { .. } | Ty::FloatLiteral) = (&to, &from) {
                    let float = if from == Ty::FloatLiteral { super::ty::float_of_width(*n) } else { Some(from) };
                    let Some(float) = float else { return unsupported(e.span, "this conversion") };
                    let x = self.gen_expr(g, arg, Some(&float))?;
                    if soft_format(&float).is_some() {
                        return Ok(format!("(({ct})({x}))"));
                    }
                    return Ok(format!("(({ct})jack_f{n}_bits({x}))"));
                }
                let x = self.gen_expr(g, arg, literal.as_ref())?;
                if let (Ty::Float { .. }, Ty::Bits(n)) = (&to, &from) {
                    if soft_format(&to).is_some() {
                        return Ok(format!("(({ct})({x}))"));
                    }
                    return Ok(format!("jack_f{n}({x})"));
                }
                // Between bytes and a float too.
                if let Ty::Float { .. } = to
                    && self.is_blob(&from)
                {
                    let n = to.bit_width().unwrap_or(64);
                    let bytes = self.ctype(g, &from, e.span)?;
                    let big = self.word_is_big(&from) as u8;
                    let raw = format!("({{ {bytes} jack_x = {x}; jack_ld(jack_x.b, {}, {big}, 1); }})", n.div_ceil(8));
                    return Ok(if soft_format(&to).is_some() {
                        format!("(({ct})({raw} & {:#x}u))", u64::MAX >> (64 - n))
                    } else {
                        format!("jack_f{n}((uint{n}_t){raw})")
                    });
                }
                if let Ty::Float { .. } = from
                    && self.is_blob(&to)
                {
                    let n = from.bit_width().unwrap_or(64);
                    let bits = if soft_format(&from).is_some() { x } else { format!("jack_f{n}_bits({x})") };
                    let big = self.word_is_big(&to) as u8;
                    return Ok(format!(
                        "({{ {ct} jack_r; jack_st(jack_r.b, {}, {big}, 1, (uint64_t)({bits})); jack_r; }})",
                        n.div_ceil(8)
                    ));
                }
                if in_software(&to) || in_software(&from) && matches!(to, Ty::Float { .. }) {
                    return self.convert_float(g, &to, &from, &x, e.span);
                }
                let _ = expected;
                Ok(match (&to, &from) {
                    (Ty::Pointer(_), _) => format!("((uint8_t *)(uintptr_t)({x}))"),
                    (Ty::Named(id), _) if self.optional_pointer(*id) => {
                        let align = match self.types[*id].args.first() {
                            Some((_, Const::Type(Ty::Pointer(p)))) => self.align_of(&p.to.clone()),
                            _ => 1,
                        };
                        if g.checked && align > 1 {
                            return Ok(format!(
                                "({{ uintptr_t jack_a = (uintptr_t)({x}); if (jack_a % {align}) jack_panic(\"misaligned address\", 18, {w}); (uint8_t *)jack_a; }})"
                            ));
                        }
                        format!("((uint8_t *)(uintptr_t)({x}))")
                    }
                    (_, Ty::Pointer(_)) => format!("(({ct})(uintptr_t)({x}))"),
                    (
                        Ty::Int { .. } | Ty::Bits(_) | Ty::Char | Ty::Float { .. },
                        Ty::Int { .. } | Ty::Bits(_) | Ty::Char | Ty::IntLiteral | Ty::Float { .. },
                    ) => {
                        format!("(({ct})({x}))")
                    }
                    (Ty::Int { .. } | Ty::Bits(_), Ty::Named(_)) | (Ty::Named(_), Ty::Int { .. } | Ty::Bits(_))
                        if !self.is_blob(&to) && !self.is_blob(&from) =>
                    {
                        format!("(({ct})({x}))")
                    }
                    // The same bit: a bool is 0 or 1.
                    (Ty::Bool, Ty::Bool | Ty::Bits(1)) | (Ty::Bits(1), Ty::Bool) => format!("(({ct})({x}))"),
                    (Ty::Str, Ty::Slice(_) | Ty::Str) => x,
                    (Ty::Str, Ty::Array(of, _)) => {
                        let view = Ty::slice((**of).clone(), super::ty::Access::In);
                        self.gen_slice(g, arg, &from, &view)?
                    }
                    (Ty::Slice(p), Ty::Slice(_) | Ty::Str | Ty::Array(..)) => {
                        let from_es = match &from {
                            Ty::Slice(q) => self.layout(&q.to).map_or(1, |l| l.size),
                            Ty::Array(of, _) => self.layout(of).map_or(1, |l| l.size),
                            _ => 1,
                        };
                        let to_es = self.layout(&p.to).map_or(1, |l| l.size);
                        let s = match &from {
                            Ty::Array(of, _) => {
                                let view = Ty::slice((**of).clone(), p.access);
                                self.gen_slice(g, arg, &from, &view)?
                            }
                            _ => x,
                        };
                        format!(
                            "({{ jack_slice jack_s = {s}; jack_s.len = jack_s.len * {from_es} / {to_es}; jack_s; }})"
                        )
                    }
                    _ if self.is_blob(&to) || self.is_blob(&from) => {
                        let size = self.layout(&to).map_or(1, |l| l.size);
                        if self.is_blob(&to) && self.is_blob(&from) {
                            format!(
                                "({{ {} jack_x = {x}; {ct} jack_r; __builtin_memcpy(&jack_r, &jack_x, {size}); {}jack_r; }})",
                                self.ctype(g, &from, e.span)?,
                                self.clear_spare(&to, "jack_r.b", 0)
                            )
                        } else if self.is_blob(&to) {
                            let big = self.word_is_big(&to) as u8;
                            format!(
                                "({{ {ct} jack_r; jack_st(jack_r.b, {size}, {big}, 1, (uint64_t)({x})); {}jack_r; }})",
                                self.clear_spare(&to, "jack_r.b", 0)
                            )
                        } else {
                            let fsize = self.layout(&from).map_or(1, |l| l.size);
                            let value = format!(
                                "({{ {} jack_x = {x}; ({ct})jack_ld(jack_x.b, {fsize}, {}, 1); }})",
                                self.ctype(g, &from, e.span)?,
                                self.word_is_big(&from) as u8
                            );
                            self.without_spare(g, &to, &value, e.span)?
                        }
                    }
                    _ => return unsupported(e.span, format!("{}.from({})", self.show(&to), self.show(&from))),
                })
            }
            Builtin::Format(capacity) => self.gen_format(g, e, capacity, args),
            Builtin::Text => {
                let base = self.through_pointer(receiver(e)?);
                let Ty::StringN(n) = self.ty_of(&base, None) else { return unsupported(e.span, "this text") };
                let place = self.string_place(g, &base)?;
                let p = super::ty::pointer_bytes();
                Ok(format!(
                    "({{ uint8_t *jack_s = {place}; (jack_slice){{jack_s, jack_ld(jack_s + {}, {p}, 0, {p})}}; }})",
                    string_length(n)
                ))
            }
            Builtin::Equals(of) => {
                let base = receiver(e)?;
                let [arg] = args else { return unsupported(e.span, "this equals") };
                let equal = self.equal_function(g, &of, e.span)?;
                let size = self.layout(&of).map_or(1, |l| l.size);
                let of = Ty::slice(of, super::ty::Access::In);
                let a = self.gen_expr(g, base, Some(&of))?;
                let b = self.gen_expr(g, arg, Some(&of))?;
                Ok(format!(
                    "({{ jack_slice jack_x = {a}; jack_slice jack_y = {b}; uint8_t jack_q = jack_x.len == jack_y.len; \
                     for (uintptr_t jack_i = 0; jack_q && jack_i < jack_x.len; jack_i++) \
                     jack_q = {equal}(jack_x.ptr + jack_i * {size}, jack_y.ptr + jack_i * {size}); jack_q; }})"
                ))
            }
            Builtin::SliceInit(_) => {
                let [pointer, length] = args else { return unsupported(e.span, "this init") };
                let p = self.gen_expr(g, pointer, None)?;
                let n = self.gen_expr(g, length, Some(&Ty::usize()))?;
                Ok(format!("((jack_slice){{{p}, {n}}})"))
            }
            Builtin::Arch(f) => Ok(format!("jack_arch_{f}()")),
            Builtin::Atomic(f) => self.gen_atomic(g, e, f, args),
            Builtin::Math(f) => self.gen_math(g, e, f, args, expected),
            Builtin::Aarch64(f) => {
                let barrier = |code: &str| format!("({{ __asm__ volatile(\"{code}\" : : : \"memory\"); }})");
                let name = match (f, args.first()) {
                    ("read_register" | "write_register", Some(name)) => self.register_name(name).unwrap_or_default(),
                    _ => String::new(),
                };
                Ok(match (f, args) {
                    ("read_register", [_]) => format!(
                        "({{ uint64_t jack_v; __asm__ volatile(\"mrs %0, {name}\" : \"=r\"(jack_v) : : \"memory\"); jack_v; }})"
                    ),
                    ("write_register", [_, value]) => {
                        let v = self.gen_expr(g, value, Some(&Ty::Bits(64)))?;
                        format!("({{ __asm__ volatile(\"msr {name}, %0\" : : \"r\"((uint64_t)({v})) : \"memory\"); }})")
                    }
                    ("clean_data" | "invalidate_data", [address]) => {
                        let a = self.gen_expr(g, address, Some(&Ty::usize()))?;
                        let op = if f == "clean_data" { "cvac" } else { "ivac" };
                        format!("({{ __asm__ volatile(\"dc {op}, %0\" : : \"r\"((uint64_t)({a})) : \"memory\"); }})")
                    }
                    ("semihosting_call", [operation, parameter]) => {
                        let o = self.gen_expr(g, operation, Some(&Ty::usize()))?;
                        let p = self.gen_expr(g, parameter, Some(&Ty::usize()))?;
                        format!(
                            "({{ uint64_t jack_o = {o}, jack_p = {p}; register uint64_t jack_x0 __asm__(\"x0\") = jack_o; \
                             register uint64_t jack_x1 __asm__(\"x1\") = jack_p; __asm__ volatile(\"hlt #0xf000\" : \"+r\"(jack_x0) \
                             : \"r\"(jack_x1) : \"memory\"); jack_x0; }})"
                        )
                    }
                    // Arm's calling convention for firmware: the function and
                    // its arguments, then a result, in x0 to x3; the others
                    // up to x17 may change.
                    ("hypervisor_call" | "secure_monitor_call", [_, _, _, _]) => {
                        let mut registers = String::new();
                        for (i, arg) in args.iter().enumerate() {
                            let a = self.gen_expr(g, arg, Some(&Ty::usize()))?;
                            let _ = write!(registers, "uint64_t jack_a{i} = {a}; ");
                        }
                        for i in 0..4 {
                            let _ = write!(registers, "register uint64_t jack_x{i} __asm__(\"x{i}\") = jack_a{i}; ");
                        }
                        let call = if f == "hypervisor_call" { "hvc" } else { "smc" };
                        let changed: Vec<String> = (4..18).map(|i| format!("\"x{i}\"")).collect();
                        format!(
                            "({{ {registers}__asm__ volatile(\"{call} #0\" : \"+r\"(jack_x0), \"+r\"(jack_x1), \"+r\"(jack_x2), \
                             \"+r\"(jack_x3) : : {}, \"memory\"); jack_x0; }})",
                            changed.join(", ")
                        )
                    }
                    ("invalidate_instructions", []) => barrier("ic iallu"),
                    ("invalidate_translations", []) => barrier("tlbi vmalle1"),
                    _ => return unsupported(e.span, "this call"),
                })
            }
        }
    }

    /// The operands of a function of `std.math` on two integers, with their
    /// C type.
    fn math_operands(&mut self, g: &mut Gen, ty: &Ty, args: &[Expr], span: Span) -> R<(String, String, String)> {
        let [a, b] = args else { return unsupported(span, "this call") };
        Ok((self.ctype(g, ty, span)?, self.gen_expr(g, a, Some(ty))?, self.gen_expr(g, b, Some(ty))?))
    }

    /// A function of the declaration of a float that the processor does not
    /// have.
    fn software_name(&mut self, g: &mut Gen, decl: DeclId, of: TypeId, span: Span) -> R<String> {
        if !super::ty::build().soft_float {
            return unsupported(span, "this value of a format that the target does not have");
        }
        Ok(self.fn_name(g, FnKey { decl, instance: Some(of), args: Vec::new() }))
    }

    /// `T.from(x)` to a float from another, or from an integer, when one of
    /// the two is in software.
    fn convert_float(&mut self, g: &mut Gen, to: &Ty, from: &Ty, x: &str, span: Span) -> R<String> {
        if to == from {
            return Ok(x.to_string());
        }
        let source = if *from == Ty::IntLiteral { &Ty::Int { signed: true, bits: 64 } } else { from };
        if let Some((decl, of)) = self.software_conversion(to, source) {
            return Ok(format!("{}({x})", self.software_name(g, decl, of, span)?));
        }
        // Between formats that the types do not declare.
        let (Ty::Float { exponent: e, mantissa: m }, Ty::Float { exponent: f, mantissa: n }) = (from, to) else {
            return unsupported(span, format!("{} from {}", self.show(to), self.show(from)));
        };
        let module = self.modules.iter().position(|m| m.name == "std.types");
        let Some(Item::Decl(decl)) = module.and_then(|m| self.items[m].get("convert")).copied() else {
            return unsupported(span, "software floating point");
        };
        if !super::ty::build().soft_float {
            return unsupported(span, "this value of a format that the target does not have");
        }
        let args = [("E", e), ("M", m), ("F", f), ("N", n)];
        let args = args.map(|(name, bits)| (name.to_string(), Const::Int(*bits as i128))).to_vec();
        Ok(format!("{}({x})", self.fn_name(g, FnKey { decl, instance: None, args })))
    }

    fn gen_math(&mut self, g: &mut Gen, e: &Expr, f: &str, args: &[Expr], expected: Option<&Ty>) -> R<String> {
        let ty = self.ty_of(e, expected);
        if let [x] = args {
            let ct = self.ctype(g, &ty, e.span)?;
            let x = self.gen_expr(g, x, Some(&ty))?;
            // Rounded to a whole number, a value stays one of its format.
            if soft_format(&ty).is_some() {
                let double = Ty::Float { exponent: 11, mantissa: 52 };
                let x = self.convert_float(g, &double, &ty, &x, e.span)?;
                return self.convert_float(g, &ty, &double, &format!("jack_{f}_f64({x})"), e.span);
            }
            let width = if ct == "double" { 64 } else { 32 };
            return Ok(format!("(({ct})jack_{f}_f{width}({x}))"));
        }
        if f.ends_with("_checked") {
            return unsupported(e.span, "a call that can fail outside try or catch");
        }
        let (ct, a, b) = self.math_operands(g, &ty, args, e.span)?;
        let Ty::Int { signed, bits } = ty else { return unsupported(e.span, "this call") };
        let high = if signed { format!("INT{bits}_MAX") } else { format!("UINT{bits}_MAX") };
        let low = if signed { format!("INT{bits}_MIN") } else { "0".to_string() };
        // Which end an overflow is past: for + and -, the sign of the first
        // operand decides.
        let below = match (&f[..3], signed) {
            ("sub", false) => "1",
            (_, false) => "0",
            ("mul", true) => "(jack_x < 0) != (jack_y < 0)",
            (_, true) => "jack_x < 0",
        };
        Ok(format!(
            "({{ {ct} jack_x = {a}; {ct} jack_y = {b}; {ct} jack_r; if (__builtin_{}_overflow(jack_x, jack_y, &jack_r)) jack_r = {below} ? {low} : {high}; jack_r; }})",
            &f[..3]
        ))
    }

    /// `std.atomic`: the target's atomic instructions, in program order for
    /// every context.
    fn gen_atomic(&mut self, g: &mut Gen, e: &Expr, f: &str, args: &[Expr]) -> R<String> {
        let Some(Ty::Pointer(p)) = args.first().map(|a| self.ty_of(a, None)) else {
            return unsupported(e.span, "this atomic operation");
        };
        let of = p.to.clone();
        let size = self.layout(&of).map_or(0, |l| l.size);
        if !one_access(size) {
            return unsupported(e.span, format!("atomic accesses to {}", self.show(&of)));
        }
        let word = format!("uint{}_t", size * 8);
        let ct = self.ctype(g, &of, e.span)?;
        let blob = self.is_blob(&of);
        let pointer = self.gen_expr(g, &args[0], None)?;
        let mut values = Vec::new();
        for arg in &args[1..] {
            let v = self.gen_expr(g, arg, Some(&of))?;
            values.push(if blob {
                format!("({word})({{ {ct} jack_t = {v}; jack_ld(jack_t.b, {size}, 0, 1); }})")
            } else if matches!(of, Ty::Pointer(_) | Ty::Function(_)) || v.starts_with("((uint8_t *)") {
                format!("({word})(uintptr_t)({v})")
            } else if soft_format(&of).is_some() {
                format!("({word})({v})")
            } else if let Ty::Float { exponent, .. } = of {
                format!("({word})jack_f{}_bits({v})", if exponent == 8 { 32 } else { size * 8 })
            } else {
                format!("({word})({v})")
            });
        }
        let at = format!("(({word} *)({pointer}))");
        let raw = match (f, &values[..]) {
            ("load", []) => format!("__atomic_load_n({at}, __ATOMIC_SEQ_CST)"),
            ("store", [v]) => return Ok(format!("__atomic_store_n({at}, {v}, __ATOMIC_SEQ_CST)")),
            ("swap", [v]) => format!("__atomic_exchange_n({at}, {v}, __ATOMIC_SEQ_CST)"),
            ("add" | "sub" | "and" | "or", [v]) => format!("__atomic_fetch_{f}({at}, {v}, __ATOMIC_SEQ_CST)"),
            ("compare_exchange", [old, new]) => {
                return Ok(format!(
                    "({{ {word} jack_o = {old}; (uint8_t)__atomic_compare_exchange_n({at}, &jack_o, {new}, 0, __ATOMIC_SEQ_CST, __ATOMIC_SEQ_CST); }})"
                ));
            }
            _ => return unsupported(e.span, "this atomic operation"),
        };
        // Reads the result as the value in memory would be.
        let held = Place {
            align: self.align_of(&of),
            base: Base::Mem("jack_w".into()),
            ty: of,
            sub: None,
            volatile: false,
            big: false,
        };
        let value = self.load_place(g, &held, e.span)?;
        Ok(format!("({{ {word} jack_v = {raw}; uint8_t *jack_w = (uint8_t *)&jack_v; {value}; }})"))
    }

    /// A C function that compares two values of a type as `==` does: field
    /// by field, without reserved fields and padding.
    fn equal_function(&mut self, g: &mut Gen, ty: &Ty, span: Span) -> R<String> {
        if let Some(name) = g.equals.get(ty) {
            return Ok(name.clone());
        }
        let name = format!("jack_equal_{}", g.equals.len());
        g.equals.insert(ty.clone(), name.clone());
        let align = self.align_of(ty);
        let side = |p: &str| Place {
            align,
            base: Base::Mem(p.into()),
            ty: ty.clone(),
            sub: None,
            volatile: false,
            big: false,
        };
        let body = self.equal_parts(g, &side("a"), &side("b"), 0, span)?;
        let signature = format!("static uint8_t {name}(const uint8_t *a_, const uint8_t *b_)");
        let _ = writeln!(g.protos, "{signature};");
        let _ = write!(
            g.functions,
            "\n{signature} {{\n    uint8_t *a = (uint8_t *)a_, *b = (uint8_t *)b_;\n    (void)a; (void)b;\n{body}    return 1;\n}}\n"
        );
        Ok(name)
    }

    fn equal_parts(&mut self, g: &mut Gen, a: &Place, b: &Place, depth: usize, span: Span) -> R<String> {
        let mut out = String::new();
        if let Some(operator) = self.declared_operator(BinaryOp::Eq, &a.ty) {
            let (x, y) = (self.load_place(g, a, span)?, self.load_place(g, b, span)?);
            let equal = self.operator_call(g, operator, &a.ty, &x, &y, span)?;
            return Ok(format!("    if (!{equal}) return 0;\n"));
        }
        match a.ty.clone() {
            Ty::Array(of, n) => {
                let i = format!("i{depth}");
                let x = self.element_place(g, a, &of, n, &i, span)?;
                let y = self.element_place(g, b, &of, n, &i, span)?;
                let inner = self.equal_parts(g, &x, &y, depth + 1, span)?;
                let _ = write!(out, "    for (uintptr_t {i} = 0; {i} < {n}; {i}++) {{\n{inner}    }}\n");
            }
            Ty::Named(id) if self.types[id].kind == TypeKind::Struct => {
                for member in self.members(id) {
                    let Some(name) = &member.name else { continue };
                    let x = self.field_place(g, a, id, name, false, span)?;
                    let y = self.field_place(g, b, id, name, false, span)?;
                    out.push_str(&self.equal_parts(g, &x, &y, depth, span)?);
                }
            }
            Ty::Named(id) if self.types[id].kind == TypeKind::Union && !self.optional_pointer(id) => {
                let (x, y) = (self.union_tag(g, a, id)?, self.union_tag(g, b, id)?);
                let _ = writeln!(out, "    if ({x} != {y}) return 0;");
                for (i, member) in self.members(id).iter().enumerate() {
                    if member.ty == Ty::Void {
                        continue;
                    }
                    let value = self.tag_value(id, i);
                    let (p, q) = (self.union_payload(a, id, i), self.union_payload(b, id, i));
                    let inner = self.equal_parts(g, &p, &q, depth, span)?;
                    let _ = write!(out, "    if ({x} == {value}) {{\n{inner}    }}\n");
                }
            }
            Ty::StringN(_) | Ty::Slice(_) | Ty::Str => {
                return unsupported(span, format!("== on a value that holds a {}", self.show(&a.ty)));
            }
            _ => {
                let (x, y) = (self.load_place(g, a, span)?, self.load_place(g, b, span)?);
                let test = match self.software_operator(&a.ty, "==", 2) {
                    Some((decl, of)) => format!("!{}({x}, {y})", self.software_name(g, decl, of, span)?),
                    None => format!("{x} != {y}"),
                };
                let _ = writeln!(out, "    if ({test}) return 0;");
            }
        }
        Ok(out)
    }

    /// Where a `string(N)` is: its bytes, then its length.
    fn string_place(&mut self, g: &mut Gen, e: &Expr) -> R<String> {
        match self.gen_place(g, e) {
            Ok(place) => self.address(&place, e.span),
            Err(_) => {
                let ty = self.ty_of(e, None);
                let value = self.gen_expr(g, e, None)?;
                self.hold(g, &value, &ty, e.span)
            }
        }
    }

    /// `string(N).format(...)`: the checker made sure that N holds it.
    fn gen_format(&mut self, g: &mut Gen, e: &Expr, capacity: u64, args: &[Expr]) -> R<String> {
        let [arg] = args else { return unsupported(e.span, "this format") };
        // Every placeholder is known: the result is a constant.
        if let Some(value) = self.folded(e, None) {
            return self.const_value(g, &value, &Ty::StringN(capacity), e.span);
        }
        let ct = self.ctype(g, &Ty::StringN(capacity), e.span)?;
        let pieces = self.gen_pieces(g, arg, "jack_append(&jack_w, ")?;
        Ok(format!(
            "({{ {ct} jack_f; __builtin_memset(&jack_f, 0, sizeof jack_f); jack_slice jack_w = {{jack_f.b, 0}}; {pieces} \
             jack_st(jack_f.b + {}, {}, 0, 1, jack_w.len); jack_f; }})",
            string_length(capacity),
            super::ty::pointer_bytes()
        ))
    }

    /// A formatted string, or a `str`, as calls that each take one slice:
    /// `sink` is the call up to that argument.
    fn gen_pieces(&mut self, g: &mut Gen, arg: &Expr, sink: &str) -> R<String> {
        let ExprKind::Format(pieces) = &arg.kind else {
            let s = self.gen_expr(g, arg, Some(&Ty::Str))?;
            return Ok(format!("{sink}{s});"));
        };
        let mut out = String::new();
        // A placeholder known at compile time is part of the text around it.
        let mut known = Vec::new();
        let write = |out: &mut String, known: &mut Vec<u8>| {
            if !known.is_empty() {
                let _ = write!(out, "{sink}{}); ", slice_literal(known));
                known.clear();
            }
        };
        for piece in pieces {
            match piece {
                FormatPiece::Text(text) => known.extend_from_slice(text.as_bytes()),
                FormatPiece::Placeholder { expr, options } => {
                    let options = options.as_deref().unwrap_or("");
                    let saved = self.diags.len();
                    let text = self.placeholder_text(expr, options, super::eval::Mode::Fold);
                    self.diags.truncate(saved);
                    match text {
                        Ok(text) => known.extend_from_slice(&text),
                        Err(_) => {
                            write(&mut out, &mut known);
                            out.push_str(&self.format_piece(g, expr, Some(options), sink)?);
                        }
                    }
                }
            }
        }
        write(&mut out, &mut known);
        Ok(out)
    }

    /// `std.io.stdout.print`: one call to `stdout_write` per piece.
    fn gen_print(&mut self, g: &mut Gen, e: &Expr, args: &[Expr]) -> R<String> {
        let root = self.root;
        let Some(Item::Decl(hook)) = self.items[root].get("stdout_write").copied() else {
            return unsupported(e.span, "printing without stdout_write");
        };
        let write = self.fn_name(g, FnKey { decl: hook, instance: None, args: Vec::new() });
        let [arg] = args else { return unsupported(e.span, "print with several arguments") };
        Ok(format!("({{ {} (void)0; }})", self.gen_pieces(g, arg, &format!("{write}("))?))
    }

    /// Writes one placeholder: integers in decimal or as the options say,
    /// bits in hexadecimal, bool and enums by name.
    fn format_piece(&mut self, g: &mut Gen, expr: &Expr, options: Option<&str>, sink: &str) -> R<String> {
        let ty = self.ty_of(expr, None);
        let ty = match ty {
            Ty::IntLiteral => Ty::Int { signed: true, bits: 64 },
            Ty::FloatLiteral => Ty::Float { exponent: 11, mantissa: 52 },
            // A description's member, such as a field's name: its value says
            // what it is.
            ty if ty.is_unknown() => match self.folded(expr, None) {
                Some(Const::Str(_)) => Ty::Str,
                Some(Const::Bool(_)) => Ty::Bool,
                Some(Const::Int(_)) => Ty::Int { signed: true, bits: 64 },
                _ => ty,
            },
            ty => ty,
        };
        let v = if matches!(ty, Ty::StringN(_)) { String::new() } else { self.gen_expr(g, expr, Some(&ty))? };
        let text = options.unwrap_or("");
        let Some(options) = super::options::FormatOptions::parse(text) else {
            return unsupported(expr.span, format!("the format option {text}"));
        };
        let (width, zeros) = (options.width, if options.zeros { options.width } else { 0 });
        // The width counts the 0x of bits.
        let after_prefix = zeros.saturating_sub(2);
        // A number goes after its padding, so that digits line up; text
        // before it.
        let number = |digits: String, room: u32| {
            // Zeros leave nothing to complete, except an infinity or a NaN.
            if width == 0 || options.zeros && !matches!(ty, Ty::Float { .. }) {
                return format!("{{ uint8_t jack_d[{room}]; {sink}(jack_slice){{jack_d, {digits}}}); }} ");
            }
            format!(
                "{{ uint8_t jack_d[{room}]; jack_slice jack_n = {{jack_d, {digits}}}; \
                 jack_slice jack_p = jack_padding(jack_n.len, {width}); if (jack_p.len) {sink}jack_p); {sink}jack_n); }} "
            )
        };
        let padded = |text: String| {
            if width == 0 {
                return format!("{sink}{text}); ");
            }
            format!(
                "{{ jack_slice jack_n = {text}; {sink}jack_n); \
                 jack_slice jack_p = jack_padding(jack_n.len, {width}); if (jack_p.len) {sink}jack_p); }} "
            )
        };
        let base = match options.base {
            Some('x') => Some(16),
            Some(_) => Some(2),
            None => None,
        };
        Ok(match &ty {
            Ty::Float { exponent, mantissa } => {
                let decimals = options.decimals.map_or(-1, |d| d as i32);
                let bits = match exponent {
                    _ if soft_format(&ty).is_some() => format!("(uint64_t)({v})"),
                    5 => format!("jack_f16_bits({v})"),
                    8 => format!("jack_f32_bits({v})"),
                    _ => format!("jack_f64_bits({v})"),
                };
                let digits = format!("jack_fmt_float(jack_d, {bits}, {exponent}, {mantissa}, {decimals})");
                number(if zeros == 0 { digits } else { format!("jack_zeros(jack_d, {digits}, {zeros})") }, 440)
            }
            Ty::Int { signed, .. } => {
                let f = if *signed { "jack_fmt_i(jack_d, (int64_t)" } else { "jack_fmt_u(jack_d, (uint64_t)" };
                number(format!("{f}({v}), {}, {zeros})", base.unwrap_or(10)), 72)
            }
            Ty::Bits(_) => match base {
                Some(base) => number(format!("jack_fmt_u(jack_d, (uint64_t)({v}), {base}, {zeros})"), 72),
                None => number(
                    format!(
                        "(jack_d[0] = '0', jack_d[1] = 'x', 2 + jack_fmt_u(jack_d + 2, (uint64_t)({v}), 16, {after_prefix}))"
                    ),
                    72,
                ),
            },
            Ty::Bool => padded(format!("(({v}) ? {} : {})", slice_literal(b"true"), slice_literal(b"false"))),
            Ty::Char => format!("{{ uint8_t jack_c = {v}; {}}} ", padded("(jack_slice){&jack_c, 1}".into())),
            Ty::StringN(_) => {
                let text = ast::Ident { name: "text".into(), span: expr.span };
                let callee = Expr { kind: ExprKind::Member(Box::new(expr.clone()), text), span: expr.span };
                let call = Expr { kind: ExprKind::Call(Box::new(callee), Vec::new()), span: expr.span };
                padded(self.gen_expr(g, &call, None)?)
            }
            Ty::Str => padded(v),
            Ty::Named(id) if self.types[*id].kind == TypeKind::Enum => {
                let id = *id;
                let names: Vec<String> = self.members(id).iter().map(|m| m.name.clone().unwrap_or_default()).collect();
                let values = self.enum_values(id);
                let backed = self.types[id].backing.is_some();
                let mut cases = String::new();
                for (i, name) in names.iter().enumerate() {
                    let raw = if backed { values.get(i).copied().flatten().unwrap_or(0) } else { i as i128 };
                    let _ = write!(cases, "if (jack_x == {raw}) jack_e = {}; ", slice_literal(name.as_bytes()));
                }
                format!(
                    "{{ uint64_t jack_x = (uint64_t)({v}); jack_slice jack_e = {{0, 0}}; {cases}{}}} ",
                    padded("jack_e".into())
                )
            }
            _ => return unsupported(expr.span, format!("formatting {}", self.show(&ty))),
        })
    }
}

/// Patterns' tests, any of which matches.
fn join_tests(tests: &[String]) -> String {
    match tests {
        [] => "1".into(),
        [one] => one.clone(),
        _ => tests.iter().map(|t| format!("({t})")).collect::<Vec<_>>().join(" || "),
    }
}

fn labels(id: &str, label: Option<&ast::Ident>, scopes: usize) -> LoopLabels {
    LoopLabels {
        end: format!("{id}_break"),
        next: format!("{id}_continue"),
        label: label.map(|l| l.name.clone()),
        scopes,
    }
}

/// Where the length of a `string(N)` is, after its bytes.
fn string_length(capacity: u64) -> u64 {
    capacity.next_multiple_of(super::ty::pointer_bytes())
}

/// What a function is called on.
fn receiver(e: &Expr) -> R<&Expr> {
    match &e.kind {
        ExprKind::Call(callee, _) => match &callee.kind {
            ExprKind::Member(base, _) => Ok(base),
            _ => unsupported(e.span, "this call"),
        },
        _ => unsupported(e.span, "this call"),
    }
}

/// The bytes of an array in C, without its long runs of zeros: it can be
/// very large.
fn numbers(bytes: &[u8]) -> String {
    let mut out = Vec::new();
    let (mut at, mut skipped) = (0, false);
    while at < bytes.len() {
        let zeros = bytes[at..].iter().take_while(|b| **b == 0).count();
        if zeros > 64 || (zeros > 0 && at + zeros == bytes.len() && at > 0) {
            at += zeros;
            skipped = true;
            continue;
        }
        let index = if std::mem::take(&mut skipped) { format!("[{at}] = ") } else { String::new() };
        out.push(format!("{index}{}", bytes[at]));
        at += 1;
    }
    if out.is_empty() { "0".into() } else { out.join(", ") }
}

/// Defines a constant or a global from its bytes. One that holds addresses
/// is a C structure, so that the linker can fill them in, and its name a
/// macro for its first byte.
fn emit_data(g: &mut Gen, storage: &str, align: u64, name: &str, section: &str, data: &Data) {
    let size = data.bytes.len().max(1);
    if data.addresses.is_empty() {
        let bytes = numbers(&data.bytes);
        let _ = writeln!(g.data, "{storage} _Alignas({align}) uint8_t {name}[{size}]{section} = {{{bytes}}};");
        return;
    }
    let mut addresses = data.addresses.clone();
    addresses.sort();
    let p = super::ty::pointer_bytes() as usize;
    let (mut fields, mut values, mut at) = (String::new(), Vec::new(), 0);
    for (i, (offset, address)) in addresses.iter().enumerate() {
        if *offset > at {
            let _ = write!(fields, "uint8_t b{i}[{}]; ", offset - at);
            values.push(format!("{{{}}}", numbers(&data.bytes[at..*offset])));
        }
        let _ = write!(fields, "const void *p{i}; ");
        values.push(address.clone());
        at = offset + p;
    }
    if size > at {
        let _ = write!(fields, "uint8_t end[{}]; ", size - at);
        values.push(format!("{{{}}}", numbers(&data.bytes[at..])));
    }
    // Declared before the data: the data it points to can point back.
    let _ = writeln!(
        g.protos,
        "struct __attribute__((packed, aligned({align}))) {name}$type {{ {fields}}};\n{storage} struct {name}$type {name}$data{section};\n#define {name} ((uint8_t *)&{name}$data)"
    );
    let _ = writeln!(g.data, "{storage} struct {name}$type {name}$data{section} = {{{}}};", values.join(", "));
}

/// Whether one load or store reads or writes this many bytes.
fn one_access(size: u64) -> bool {
    matches!(size, 1 | 2 | 4 | 8)
}

/// Whether a place is read and written in one access: it is volatile or
/// shared, and it can be.
fn whole_access(place: &Place, size: u64) -> bool {
    place.volatile && one_access(size) && place.align >= size
}

/// The bytes of a place as an integer, in the place's byte order.
fn raw_load(place: &Place, ptr: &str, size: u64) -> String {
    match (whole_access(place, size), place.big) {
        (true, false) => format!("jack_vld({ptr}, {size})"),
        (true, true) => format!("jack_swap(jack_vld({ptr}, {size}), {size})"),
        (false, big) => format!("jack_ld({ptr}, {size}, {}, {})", big as u8, place.align),
    }
}

fn raw_store(place: &Place, ptr: &str, size: u64, value: &str) -> String {
    match (whole_access(place, size), place.big) {
        (true, false) => format!("jack_vst({ptr}, {size}, {value});"),
        (true, true) => format!("jack_vst({ptr}, {size}, jack_swap({value}, {size}));"),
        (false, big) => format!("jack_st({ptr}, {size}, {}, {}, {value});", big as u8, place.align),
    }
}

fn mask(bits: u32) -> u64 {
    if bits >= 64 { u64::MAX } else { (1u64 << bits) - 1 }
}
