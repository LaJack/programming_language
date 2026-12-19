//! The checker (milestone 2): names, modules and types. Each test gives the
//! errors a program must produce, apart from undeclared names.

use jackc::parser::{Mode, parse};
use jackc::sema::{ModuleInput, check_program};

/// Checks a snippet; returns its error messages, undeclared names apart.
fn snippet(text: &str) -> Vec<String> {
    program(&[("main", text)], true)
}

/// Checks modules given as (name, text); the first one named main is root.
fn program(modules: &[(&str, &str)], snippet: bool) -> Vec<String> {
    let mut diags = Vec::new();
    let inputs = modules
        .iter()
        .map(|(name, text)| {
            let mode = if snippet { Mode::Snippet } else { Mode::Module };
            let ast = parse(text, 0, text.len(), mode, &mut diags);
            ModuleInput { name: name.to_string(), ast, snippet }
        })
        .collect();
    check_program(inputs, &mut diags);
    diags.into_iter().filter(|d| !d.undeclared).map(|d| d.message).collect()
}

fn ok(text: &str) {
    let errors = snippet(text);
    assert!(errors.is_empty(), "unexpected errors in {text:?}: {errors:?}");
}

fn rejects(text: &str, needle: &str) {
    let errors = snippet(text);
    assert!(
        errors.iter().any(|e| e.contains(needle)),
        "expected an error containing {needle:?} in {text:?}, got {errors:?}"
    );
}

#[test]
fn literals_take_their_context_type() {
    ok("u8 a = 255; i8 b = -128; u32 c = 0xFFFF_FFFF; f32 d = 0.5; b4 e = 0b1010;");
    ok("u8 x = 10; u8 y = x + 1; bool z = 0 < x;");
    rejects("u8 a = 256;", "256 does not fit in u8");
    rejects("i8 a = -129;", "does not fit in i8");
    rejects("u8 x = 1; u8 y = x + 300;", "300 does not fit in u8");
    rejects("b8 a = 160;", "binary or hexadecimal");
    rejects("b4 a = 0x1F;", "does not fit in 4 bits");
    rejects("bool a = 0;", "integers do not convert to bool");
}

#[test]
fn operators_follow_their_types() {
    rejects("u8 x = 1; u16 y = 2; u16 z = x + y;", "u8 and u16 are different types");
    rejects("u32 f = 1; u32 m = f & 3;", "integers have no bitwise operators");
    rejects("b8 f = 0x01; b8 g = f + f;", "bits have no arithmetic");
    rejects("u8 x = 1; u8 y = -x;", "u8 has no negation");
    rejects("char c = 'a'; char d = c + 1;", "char has no arithmetic");
    rejects("str s = \"a\"; bool b = s == \"a\";", "strings have no ==");
    rejects("u8 x = 1; if (x) { }", "expected bool");
    ok("b8 f = 0x01; b8 g = f | (f >> 4); i32 h = -7 >> 1; u8 n = 3; i32 k = h >> n;");
}

#[test]
fn enums_and_unions() {
    let program = "enum Color { red, green }
        union Command { void reset; u16 set_speed; }";
    rejects(&format!("{program} Color c = Color.red; bool b = c < Color.green;"), "enums have no ordering");
    rejects(&format!("{program} Command c = Command.set_speed(1); u16 s = c.set_speed;"), "read through match");
    rejects(&format!("{program} Color c = Color.red; u8 n = u8.from(c);"), "Color has no backing type");
    ok(&format!(
        "{program} Command c = Command.set_speed(1200);
        u16 s = match (c) {{ Command.set_speed(u16 v) => v, Command.reset => 0 }};"
    ));
    rejects("enum E : b2 { a = 0b00, b }", "b does not state its value");
    rejects("enum E : b2 { a = 0b00, b = 0b00 }", "a and b have the same value");
    rejects("enum E : b2 { a = 0b100 }", "does not fit");
}

#[test]
fn structure_literals() {
    let p = "struct P { i16 x; i16 y; }";
    ok(&format!("{p} P a = P {{ x = 1, y = -2 }}; P b = P {{ ..a, y = 5 }};"));
    rejects(&format!("{p} P a = P {{ x = 1 }};"), "y is not given");
    rejects(&format!("{p} P a = P {{ y = 2, x = 1 }};"), "x comes before y");
    rejects(&format!("{p} P a = P {{ x = 1, y = 2, z = 3 }};"), "has no field z");
}

#[test]
fn generic_types_specialize() {
    ok("padded struct V(comptime type T, comptime usize n) {
            T[n] items;
            usize length;
            public V init() { V v = undefined; v.length = 0; return v; }
            public T get(in V* self, usize i) { return self.items[i]; }
        }
        type Line = V(u8, 4);
        mut Line l = Line.init();
        u8 first = l.get(0);
        Optional(u16) o = Optional(u16).some(42);");
    rejects("struct A(comptime usize n) { u8[n] d; } A(2) a = undefined; u16 x = a.d[0];", "expected u16, found u8");
    rejects("int(12) x = 0;", "integer width must be 8, 16, 32 or 64");
}

#[test]
fn conversions() {
    ok("b8 f = 0xA0; u8 v = u8.from(f); i8 s = i8.from(f); u32 w = u32.from(v); u8 t = u8.truncate(w);");
    rejects("b8 f = 0xA0; u32 w = u32.from(f);", "b8 and u32 have different widths");
    rejects("u8 b = 1; u32 g = u32.truncate(b);", "truncate cannot widen");
    rejects("u8[4] s = [1, 2, 3, 4]; in u16[] w = u16[].from(s);", "u8 and u16 have different widths");
}

#[test]
fn arrays_and_slices() {
    rejects("i32[4] v = [1, 2, 3];", "3 elements for an array of 4");
    rejects("i32[4] v = [1, 2, 3, 4]; i32 x = v[4];", "index 4 is out of bounds");
    rejects("u8[4] h = [1, 2, 3, 4]; u8[] w = h[..];", "read-only");
    ok("mut u8[4] h = [1, 2, 3, 4]; u8[] w = h[..]; in u8[] r = h[1..3]; usize n = h.length;");
}

#[test]
fn pointers() {
    ok("mut u32 c = 0; u32* p = &c; in u32* q = p; u32 l = 1; in u32* r = &l;");
    rejects("u32 l = 1; u32* r = &l;", "expected u32*, found in u32*");
    rejects("comptime i32 a = 1; in i32* p = &a;", "no runtime address");
    rejects("u8* p = 0;", "an integer is not a pointer");
    ok("void read(out u32* v) { *v = 1; } u32 x = undefined; read(&x);");
}

#[test]
fn addresses_and_atomics() {
    rejects("in u32* p = &(1 + 2);", "only a variable has an address");
    rejects("mut u32 n = 0; _ = std.atomic.add(&n, 1);", "std.atomic takes a pointer to shared data");
    rejects("extern shared u32 n; std.atomic.add(&n, 1);", "the result is not used");
    rejects("extern shared bool n; _ = std.atomic.add(&n, true);", "add works on integers, not bool");
    rejects("extern shared u64 n; _ = std.atomic.load(&n);", "the target has no atomic access to u64");
    rejects("extern shared u32 n; u32 x = std.atomic.swap(&n);", "swap takes 2 arguments, found 1");
    ok("extern shared u32 n; std.atomic.store(&n, 1); bool b = std.atomic.compare_exchange(&n, 1, 2);");
    ok(
        "u8[4] a = [1, 2, 3, 4]; in u8[] s = u8[].init(&a[0], 4); for (u32 x : [1, 2]) { } std.arch.wait_for_interrupt();",
    );
    rejects("u8[4] a = [1, 2, 3, 4]; u8[] s = u8[].init(&a[0], 4);", "it is read-only");
    ok("comptime fn u32(u32)[1] table = [f]; u32 f(u32 x) { return x; } u32 y = table[0](3);");
}

#[test]
fn formats_fit_their_string() {
    rejects("u8 x = 1; string(8) s = string(8).format(f\"{x:b} \");", "needs up to 9 bytes");
    rejects("f32 x = 1.0; string(20) s = string(20).format(f\"{x}\");", "needs up to 24 bytes");
    rejects("b16 x = 0x1; string(5) s = string(5).format(f\"{x}\");", "needs up to 6 bytes");
    ok("b16 x = 0x1; string(6) s = string(6).format(f\"{x}\"); str t = s.text(); usize n = s.length;");
    rejects("string(2) s = string(2).format(\"abc\");", "needs up to 3 bytes");
}

#[test]
fn shadowing() {
    rejects("u32 count = 1; void f() { for (u32 i : 0..4) { u32 i = 0; } }", "i is already declared");
    rejects("u8 bits = 0;", "bits is provided by the language");
    rejects("comptime if (true) { u32 m = 0; } u32 c = m;", "declared in a block that has ended");
    let errors = program(&[("main", "u32 count = 10;\nvoid reset(u32 count) { }")], false);
    assert!(errors.iter().any(|e| e.contains("already declared in this module")), "{errors:?}");
}

#[test]
fn modules_and_visibility() {
    let uart =
        "public void send(str t) { } void wait_ready() { } public struct Config { u16 divider; private u8 secret; }";
    let errors = program(
        &[
            ("drivers.uart", uart),
            ("main", "import drivers.uart;\nnever main() { uart.send(\"hi\"); uart.wait_ready(); loop { } }"),
        ],
        false,
    );
    assert_eq!(errors, ["wait_ready is private to drivers.uart"]);
    let errors = program(
        &[
            ("drivers.uart", uart),
            (
                "main",
                "import drivers.uart;\nvoid read(in uart.Config* c) { u8 s = c.secret; }\nnever main() { loop { } }",
            ),
        ],
        false,
    );
    assert_eq!(errors, ["secret is private to drivers.uart"]);
}

#[test]
fn declarations_at_the_boundaries() {
    rejects("void reset(Packet* p) { }", "a pointer parameter needs in, out or inout");
    rejects("extern void delay(u32 ms);", "declares its stack");
    rejects("extern stack(16) u8* buffer();", "C may return 0");
    rejects("export void on(inout u32* e) { }", "C may pass 0");
    rejects("export void f(u32 v) fails E { }", "C cannot receive an error");
    rejects("interrupt(1) void bad(u8 c) { }", "no parameters");
    rejects("interrupt(1) void h() { } void f() { h(); }", "called by the hardware only");
    rejects("shared mut u32 t = 0;", "shared already implies mut");
    ok("void set(comptime volatile Gpio* port, b16 pins) { }");
}

#[test]
fn the_root_module() {
    let errors = program(&[("main", "void main() { }")], false);
    assert_eq!(errors, ["the entry point returns never"]);
    let errors = program(
        &[("main", "never main() { loop { } }"), ("drivers.uart", "never panic_handler(in PanicInfo* i) { loop { } }")],
        false,
    );
    assert_eq!(errors, ["program hooks are declared in the root module"]);
    let errors = program(&[("main", "never main() { std.io.stdout.print(\"x\"); loop { } }")], false);
    assert_eq!(errors, ["the root module declares no stdout_write"]);
    assert!(snippet("std.io.stdout.print(\"x\");").is_empty());
}

#[test]
fn unknown_names_do_not_cascade() {
    let mut diags = Vec::new();
    let text = "u32 a = read_sensor() + 1; Position p = Position { x = 1 }; bool b = p.x < a;";
    let ast = parse(text, 0, text.len(), Mode::Snippet, &mut diags);
    check_program(vec![ModuleInput { name: "main".into(), ast, snippet: true }], &mut diags);
    assert!(diags.iter().all(|d| d.undeclared), "{diags:?}");
    assert_eq!(diags.len(), 3, "read_sensor, and Position twice");
}

#[test]
fn the_vector_table() {
    let table = "interrupt(1) void fallback() { }
                 struct Vectors { fn void() timer; fn void() uart; }";
    let ok = format!(
        "{table}\ninterrupt(2) void tick() {{ }}\n\
         comptime Vectors vectors = Vectors {{ timer = tick, uart = fallback }};\nnever main() {{ loop {{ }} }}"
    );
    assert_eq!(program(&[("main", &ok)], false), Vec::<String>::new());
    let helper = format!(
        "{table}\nvoid helper() {{ }}\n\
         comptime Vectors vectors = Vectors {{ timer = helper, uart = fallback }};\nnever main() {{ loop {{ }} }}"
    );
    assert_eq!(program(&[("main", &helper)], false), ["helper is not an interrupt handler"]);
    let missing = format!(
        "{table}\ninterrupt(1) void adc() {{ }}\n\
         comptime Vectors vectors = Vectors {{ timer = fallback, uart = fallback }};\nnever main() {{ loop {{ }} }}"
    );
    assert_eq!(program(&[("main", &missing)], false), ["adc is in no vector"]);
}
