//! The checker (milestone 2): names, modules and types. Each test gives the
//! errors a program must produce, apart from undeclared names.

use jackc::parser::{Mode, parse};
use jackc::sema::ty::{A72, Target};
use jackc::sema::{ModuleInput, SourceFile, check_program, located_errors};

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
    rejects(&format!("{p} P a = P {{ x = 1 }};"), "the field y of P is not given");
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

/// What a conversion makes from a pointer reads and writes as it does.
#[test]
fn conversions_keep_access() {
    let with = |code: &str| {
        format!("mut u32 n = 1; mut u8[4] s = [0; 4]; comptime volatile u32* reg = volatile u32*.from(0x1000); {code}")
    };
    ok(&with(
        "u32* p = u32*.from(&n); b8[] b = b8[].from(s); volatile u32[] r = u32[].init(reg, 4); in b32* q = b32*.from(&n);",
    ));
    rejects(&with("in u32* i = &n; u32* p = u32*.from(i);"), "expected u32*, found in u32*");
    rejects(
        &with("in u32* i = &n; Optional(u32*) o = Optional(u32*).from(i);"),
        "Optional(u32*).from takes an address",
    );
    rejects(&with("in u32* i = &n; Optional(u32*) o = Optional(u32*).some(i);"), "expected u32*, found in u32*");
    ok(&with("Optional(u32*) o = Optional(u32*).from(usize.from(&n)); Optional(u32*) p = Optional(u32*).some(&n);"));
    rejects(&with("in u8[] i = s; u8[] p = u8[].from(i);"), "read-only");
    rejects(&with("in u8* i = &s[0]; u8[] p = u8[].init(i, 4);"), "read-only");
    rejects(&with("u8[4] i = [1; 4]; u8[] p = u8[].from(i);"), "read-only");
    rejects(&with("u32[] p = u32[].init(reg, 4);"), "expected u32[], found volatile u32[]");
    rejects(&with("u8* b = &s[0]; u64* p = u64*.from(b);"), "1 byte, u64 takes 8");
    rejects(&with("b8[4]* b = b8[4]*.from(&n); u32* p = u32*.from(b);"), "b8[4] is aligned to 1, u32 needs 4");
}

/// What a call returns is a value: only what it points to can be written.
#[test]
fn values_are_not_assigned() {
    let types = "struct C { u32 a; u32[3] v; C* p; void set(inout C* c) { c.a = 2; } u32 get(in C* c) { return c.a; } }
        C mk() { ... } u32[3] ar() { return [1, 2, 3]; } C* ptr() { ... } u32[] view() { ... }
        void inc(inout u32* x) { *x += 1; } void read(in u32* x) { } mut bool b = true;";
    let with = |code: &str| format!("{types} {code}");
    let value = "the result of mk is a value: it cannot be assigned";
    for code in ["mk().a = 1;", "mk().v[1] = 4;", "mk().a += 1;", "(mk()).a = 1;", "mk() = mk();", "mk().@(\"a\") = 1;"]
    {
        rejects(&with(code), value);
    }
    rejects(&with("ar()[1] += 4;"), "the result of ar is a value");
    rejects(&with("(if (b) mk() else mk()).a = 1;"), "a value without a name cannot be assigned");
    for code in ["inc(&mk().a);", "read(&mk().v[0]);", "in u32* p = &ar()[1];"] {
        rejects(&with(code), "only a variable has an address");
    }
    ok(&with(
        "mk().p.a = 4; ptr().a = 3; *ptr() = mk(); (*ptr()).v[0] = 1; view()[0] = 1; inc(&ptr().a); inc(&view()[1]);",
    ));
    ok(&with("mk().set(); u32 x = mk().get() + mk().v[1]; u32[] s = ar();"));
}

/// Every way to write follows the same rules.
#[test]
fn immutable_values_stay() {
    let types = "struct C { u32 a; u32 b; } void put(out u32* x) { *x = 1; } C g = C { a = 1, b = 2 };";
    let with = |code: &str| format!("{types} {code}");
    rejects(&with("C c = g; c.@(\"a\") = 3;"), "c is not mut");
    rejects(&with("void f(in C* p) { p.@(\"a\") = 3; }"), "p is an in parameter");
    ok(&with(
        "C c = undefined; c.@(\"a\") = 1; put(&c.@(\"b\")); u32 x = c.@(\"a\") + c.b; mut C d = g; d.@(\"a\") = 1;",
    ));
    rejects(&with("C c = undefined; u32 x = c.@(\"a\");"), "c.a is not assigned");
    for code in
        ["C c = g; put(&c.a);", "put(&g.a);", "void f(in C* p) { put(&p.a); }", "u32[2] v = [1, 2]; put(&v[1]);"]
    {
        rejects(&with(code), "expected out u32*, found in u32*");
    }
    ok(&with(
        "mut C c = g; put(&c.a); u32 x = undefined; put(&x); void f(out u32* x, inout C* c) { put(x); put(&c.a); }",
    ));
}

/// A compound assignment is its operator.
#[test]
fn compound_assignments() {
    ok("mut u32 a = 1; mut b8 b = 0x1; u32 n = 2; a <<= 3; b >>= n;");
    rejects("mut bool b = true; b <<= 1;", "bool cannot be shifted");
    rejects("mut f32 f = 1.0; f <<= 1;", "f32 cannot be shifted");
    rejects("mut u32 a = 1; i32 n = 1; a <<= n;", "a shift amount is an unsigned integer, not i32");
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
    assert_eq!(errors, ["the entry point returns never: `never main()`"]);
    let errors = program(
        &[("main", "never main() { loop { } }"), ("drivers.uart", "never panic_handler(in PanicInfo* i) { loop { } }")],
        false,
    );
    assert_eq!(errors, ["program hooks are declared in the root module"]);
    let errors = program(&[("main", "never main() { std.io.stdout.print(\"x\"); loop { } }")], false);
    assert!(errors.len() == 1 && errors[0].starts_with("the root module declares no stdout_write"), "{errors:?}");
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

#[test]
fn math() {
    ok("u8 a = 200; u8 b = std.math.add_saturate(a, 100); u8 c = std.math.sub_saturate(5, a);");
    ok("u8 a = 200; u8 b = std.math.add_checked(a, 100) catch 255;");
    rejects("u8 a = std.math.add_saturate(200, 100);", "both are literals");
    ok("u8 a = std.math.add_saturate(u8.from(200), 100);");
    ok(
        "f32 a = 2.5; f32 b = std.math.round(a); f64 c = std.math.floor(f64.from(2.5)); i32 d = i32.from(std.math.ceil(a)) catch 0;",
    );
    ok("import std.math; import std.math as m; u8 a = 1; u8 b = math.add_saturate(a, 1); u8 c = m.sub_saturate(a, 1);");
    ok(
        "u32 area(u32 w, u32 h) fails std.math.ArithmeticError { return try std.math.mul_checked(w, h); } u32 a = area(1, 2) catch 0;",
    );
    rejects("u8 a = 1; u8 b = std.math.add_saturate(a, 300);", "300 does not fit in u8");
    rejects("u8 a = 1; u16 b = 2; u16 c = std.math.add_saturate(a, b);", "u8 and u16 are different types");
    rejects("u16 a = 1; u8 c = std.math.add_saturate(a, 1);", "expected u8, found u16");
    rejects("b8 a = 0x01; b8 b = std.math.add_saturate(a, a);", "add_saturate works on integers, not b8");
    rejects("f32 a = 1.0; f32 b = std.math.mul_saturate(a, a);", "mul_saturate works on integers, not f32");
    rejects("u8 a = 1; u8 b = std.math.round(a);", "round works on floats, not u8");
    rejects("u8 a = 1; u8 b = std.math.add_saturate(a);", "add_saturate takes 2 arguments, found 1");
    rejects("f32 b = std.math.round(1.0, 2.0);", "round takes 1 argument, found 2");
    rejects("_ = std.math.add_saturate(1, 2);", "both are literals");
    rejects("u8 a = 1; u8 b = std.math.add_checked(a, 1);", "the error of add_checked is not handled");
    rejects(
        "errors E { x } u8 f(u8 a) fails E { return try std.math.add_checked(a, 1); }",
        "ArithmeticError.overflow is not in the declared set",
    );
    rejects("void f(u8 a) { std.math.add_saturate(a, 1); }", "the result is not used");
    rejects("f32 a = std.math.sqrt(2.0);", "std.math has no declaration sqrt");
}

/// Functions that share a name (see "Overloading").
#[test]
fn overloading() {
    let set = "void set(u32 x) { } void set(u8 x) { } ";
    let with = |rest: &str| format!("{set}{rest}");
    ok(&with("u8 a = 1; set(a); set(u32.from(a)); set(u8.from(1)); comptime fn void(u8) f = set; f(1);"));
    rejects(&with("set(1);"), "set(u32) and set(u8) both fit");
    rejects(&with("set(300);"), "set(u32) and set(u8) both fit");
    rejects(&with("set(undefined);"), "both fit");
    rejects(&with("set(true);"), "no set takes (bool): there are set(u32) and set(u8)");
    rejects(&with("set(1, 2);"), "no set takes (an integer literal, an integer literal)");
    rejects(&with("comptime usize n = @set.parameters.length;"), "set is several functions");
    rejects(&with("comptime fn void(u64) f = set;"), "no set has the type fn void(u64)");
    rejects(&with("extern stack(16) calls(set) void run();"), "set is several functions");
    ok(&with("comptime fn void(u8) f = set; extern stack(16) calls(f) void run();"));
    ok(&with("comptime fn void(u8) f = set; comptime str s = @f.parameters[0].type.name;"));
    // The result does not count, nor does a name for a type.
    rejects("u8 f(u8 a) { return 1; } u16 f(u8 b) { return 1; }", "f(u8) is already declared");
    rejects("type Speed = u32; void f(u32 a) { } void f(Speed b) { }", "f(u32) is already declared");
    // What converts by itself fits both.
    rejects("void f(in u8[] a) { } void f(u8[4] a) { }", "a u8[4] fits f(in u8[]) too");
    rejects("void f(in u8* a) { } void f(inout u8* a) { }", "fits f(in u8*) too");
    ok("void f(in u8* a) { } void f(inout shared u8* a) { }");
    ok("void f(in u8[] a) { } void f(in u16[] a) { } void f(str a) { } void f(b8 a) { }");
    rejects("struct A { u8 x; void f(A self) { } void f(in A* self) { } }", "an A fits f(A) too");
    // One that depends on a comptime parameter can be any type.
    rejects("void f(comptime type T, T a) { } void f(comptime type T, u8 a) { }", "a u8 fits the other f too");
    rejects(
        "void f(comptime usize N, u8[N] a) { } void f(comptime usize N, u8[4] a) { }",
        "a u8[4] fits the other f too",
    );
    ok("void f(comptime type T, T a) { } void f(u8 a) { } void f(u8 a, u8 b) { }");
    // Each has its own errors.
    let get =
        "errors E { bad } u8 get(u8 a) fails E { fail E.bad; } u16 get(u16 a) { return a; } u16 b = 1; u8 c = 1; ";
    ok(&format!("{get} u16 d = get(b); u8 e = get(c) catch 0;"));
    rejects(&format!("{get} u8 e = get(c);"), "the error of get is not handled");
    rejects(&format!("{get} u16 d = get(b) catch 0;"), "get cannot fail");
    // The C symbol of each.
    rejects("export void f(u8 a) { } export void f(u16 a) { }", "another f has the C symbol f");
    let callbacks = "extern stack(8) calls(g) void run(); comptime fn void(u8) g = f;
                     export(\"f8\") void f(u8 a) { } void f(u16 a) { } never main() { loop { } }";
    assert_eq!(program(&[("main", callbacks)], false), [""; 0]);
    let callbacks = callbacks.replace("calls(g)", "calls(f)");
    let errors = program(&[("main", &callbacks)], false);
    assert_eq!(errors, ["f is several functions; name one with a function type", "no external function calls f"]);
}

/// Choosing checks the arguments, which can be such calls too: each is chosen
/// once, or this would never end.
#[test]
fn nested_overloads() {
    let nested = (0..40).fold("a".to_string(), |inner, _| format!("std.math.add_saturate({inner}, 1)"));
    ok(&format!("u8 a = 1; u8 b = {nested};"));
    rejects(&format!("u8 a = 1; u8 b = {};", nested.replacen(", 1", ", true", 1)), "u8 and bool are different types");
}

/// `from`, functions of another type and `comptime` blocks in a type's body.
#[test]
fn functions_of_types() {
    rejects("struct A : b8 { u8 x; A from(b8 b) { return A { x = 1 }; } }", "the language provides A.from(b8)");
    rejects(
        "struct A { u8 x; u8 y; A from(in b8[] b) { return A { x = 1, y = 1 }; } }",
        "a b8[2] fits A.from(b8[2]) too",
    );
    ok("padded struct A { u8 x; u16 y; A from(in b8[] b) { return A { x = 1, y = 1 }; } }");
    rejects("struct A { u8 x; A truncate(u8 b) { return A { x = b }; } }", "truncate is provided by the language");
    let a = "struct A { u8 x; A from(u16 b) { return A { x = 1 }; } i32 i32.from(A a) { return 1; } u8 u8.half(in A* a) { return 1; } } ";
    ok(&format!("{a} u16 b = 1; A c = A.from(b); i32 d = i32.from(c); u8 e = u8.half(&c); i32 f = i32.from(2);"));
    rejects(&format!("{a} A c = A.from(true);"), "no A.from takes (bool): there are A.from(u16)");
    rejects(&format!("{a} u8 c = u8.half(1);"), "u8 has no function half");
    rejects("struct A { u8 x; i32 i32.from(u8 a) { return 1; } }", "a function of another type takes an A");
    rejects(
        "struct A { u8 x; i32 i32.from(A a) { return 1; } i32 i32.from(A b) { return 2; } }",
        "i32.from(A) is already declared",
    );
    rejects("struct A : b8 { u8 x; b8 b8.from(A a) { return 0x1; } }", "the language provides b8.from(A)");
    rejects("u32 u32.f(u32 a) { return a; }", "functions are declared in their type's body");
    // A loop declares one function for each element, a condition some.
    let m = "struct M { u32 v; comptime for (type T : [u8, u16]) { M from(T x) { return M { v = u32.from(x) }; } } } ";
    ok(&format!("{m} M a = M.from(u8.from(1)); M b = M.from(u16.from(1));"));
    rejects(&format!("{m} M a = M.from(1);"), "M.from(u8) and M.from(u16) both fit");
    rejects("comptime for (type T : [u8, u8]) { void f(T x) { } }", "f(u8) is already declared");
    rejects("comptime for (type T : [u8, 3]) { void f(T x) { } }", "the list holds types");
    rejects("struct A { u8 x; comptime if (true) { u8 y; } }", "declares functions only");
    let p = "struct P(comptime usize N) { u8 x; comptime if (N > 2) { u8 big(P self) { return 1; } } } ";
    ok(&format!("{p} P(3) a = P(3) {{ x = 1 }}; u8 b = a.big();"));
    rejects(
        &format!("{p} P(1) a = P(1) {{ x = 1 }}; u8 b = a.big();"),
        "P(1) has no function big: a comptime condition in the type leaves it out",
    );
    rejects("struct P(comptime usize N) { u8 x; comptime if (N) { u8 f() { return 1; } } }", "expected bool");
}

/// From another module, only the public functions count.
#[test]
fn overloading_across_modules() {
    let other = "public void f(u8 a) { } void f(u16 a) { } void g(u8 a) { } void g(u16 a) { }
                 public struct S { u8 x; public S make() { return S { x = 1 }; } void hidden(S self) { } }
                 public builtin u8 b(u8 x);";
    let main = "import other;
                void run() { other.f(1); other.g(1); other.S s = other.S.make(); s.hidden(); }";
    let errors = program(&[("main", main), ("other", other)], false);
    for needle in ["g is private to other", "hidden is private to other", "builtin is for the standard library"] {
        assert!(errors.iter().any(|e| e.contains(needle)), "expected {needle:?}, got {errors:?}");
    }
    assert_eq!(errors.len(), 3, "{errors:?}");
}

/// The private `from` of another module do not count either.
#[test]
fn conversions_across_modules() {
    let other = "public struct T { u8 x; public T from(u8 a) { return T { x = 1 }; } T from(u16 a) { return T { x = 2 }; } }
                 public struct M { u8 x; public M from(u8 a) { return M { x = 1 }; } M from(str t) { return M { x = 2 }; } }
                 public struct L { u8 x; L from(str t) { return L { x = 1 }; } }
                 public struct W : b32 { b32 x; W from(u8 a) { return W { x = 0x1 }; } }
                 public u8 f(L a) { return 1; } public u8 f(u8 a) { return 2; }";
    let main = |code: &str| format!("import other; void run() {{ {code} }}");
    let errors = |code: &str| program(&[("main", &main(code)), ("other", other)], false);
    let fine = "other.T a = other.T.from(5); other.M b = other.M.from(5); u8 c = other.f(1);
                b32 raw = 0x1; other.W d = other.W.from(raw); other.W e = other.W.from(0x1);";
    assert_eq!(errors(fine), Vec::<String>::new());
    assert_eq!(errors("other.L a = other.L.from(5);"), ["from is private to other"]);
    assert_eq!(errors("other.L a = 5;"), ["from(str) of L is private to other"]);
    assert_eq!(errors("u8 x = 1; other.W a = other.W.from(x);"), ["from is private to other"]);
    let wrong = errors("u16 x = 1; other.T a = other.T.from(x);");
    assert!(wrong.len() == 1 && wrong[0].starts_with("no T.from takes (u16): there are T.from(u8), "), "{wrong:?}");
}

/// What is made of literals has a type too, however it is written, and one
/// that is too large is one error.
#[test]
fn literals_in_expressions() {
    let main = |code: &str| {
        format!(
            "u8 id(u8 a) {{ return a; }} void g(bool yes, u32 n) {{ mut u8 x = 1; mut u16 w = 1; mut bool b = true; {code} }}"
        )
    };
    for code in [
        "x = id(u8.from(if (yes) 300 else 1));",
        "u8 y = u8.from(if (yes) 300 else 1);",
        "x = id(u8.from(comptime 300));",
        "x = id([300, 1][0]);",
        "x = [[1, 300], [2, 3]][n][1];",
        "x = [300; 4][n];",
        "x = u8.from([300, 1][n]) catch 9;",
        "x = u8.from(match (n) { 0 => 300, else => 1 });",
        "w = u16.from(if (yes) 300 else x);",
        "w = u16.from(match (n) { 0 => 300, else => x });",
        "w = u16.from([300, x][n]);",
        "b = (if (yes) 300 else 1) == x;",
        "b = [300, 1][0] == x;",
        "x = x + [300, 1][0];",
        "comptime u8 y = u8.from(300);",
        "comptime u8 y = u8.from(if (true) 300 else 1);",
        "assert(u8.from(300) == 1);",
    ] {
        assert_eq!(snippet(&main(code)), ["300 does not fit in u8"], "{code}");
    }
    for code in ["comptime u8 a = u8.from(300);", "mut u8 a = 300;", "comptime u8 a = if (true) 300 else 1;"] {
        assert_eq!(program(&[("main", code)], false), ["300 does not fit in u8"], "{code}");
    }
    assert_eq!(snippet(&main("char c = char.from(if (yes) 300 else 65);")), ["300 does not fit in char"]);
    assert_eq!(program(&[("main", "comptime b8 a = 0x1FF;")], false), ["0x1FF does not fit in 8 bits"]);
    // The elements of an array have one type.
    rejects(&main("b = [x, w][1] == x;"), "expected u8, found u16");
}

/// Nothing drops a result silently (see "Results").
#[test]
fn unused_results() {
    let with = |code: &str| {
        format!(
            "errors E {{ bad }} u8 one() {{ return 1; }} void none() {{ }} u8 may() fails E {{ return 1; }} u8[2] two() {{ return [1, 2]; }}
             struct Q {{ u8 v; Q operator +(Q a, Q b) {{ return a; }} }}
             mut Q shared_q = Q {{ v = 1 }}; Q one_q() {{ return shared_q; }}
             Q* to_q() {{ return &shared_q; }} in u8[] some() {{ return fixed[..]; }} u8[2] fixed = [1, 2];
             void g(in volatile u32* reg, Q q) {{ mut u8 x = 1; bool b = true; {code} }}"
        )
    };
    ok(&with(
        "*reg; x; q.v; (x); to_q().v; *to_q(); some()[0]; none(); _ = x + 1; _ = q + q; _ = one(); _ = may() catch 0; x += 1;",
    ));
    ok(&with("match (x) { 1 => none(), else => { x = 2; } }"));
    for code in [
        "x == 5;",
        "x + 1;",
        "(x + 1);",
        "q + q;",
        "-x;",
        "!b;",
        "&x;",
        "one();",
        "may() catch 0;",
        "match (x) { 1 => one(), else => none() }",
        "match (x) { 1 => match (x) { 1 => one(), else => none() }, else => none() }",
        "5;",
        "\"a\";",
        "[1, 2];",
        "E.bad;",
        "two()[0];",
        "one_q().v;",
        "defer x == 5;",
    ] {
        let code = code.replace("-x", "-1.5");
        assert_eq!(snippet(&with(&code)), ["the result is not used: use it, or discard it with `_ =`"], "{code}");
    }
    // One mistake is one error.
    assert_eq!(snippet(&with("b + b;")), ["bool has no arithmetic"]);
}

/// An integer literal and a floating-point one have no type in common, but
/// each takes the type that is expected.
#[test]
fn mixed_literals() {
    let with = |code: &str| {
        format!(
            "import std.io; void stdout_write(in b8[] b) {{ }} mut bool y = true; mut u32 n = 0;
             void g(f32 a) {{ }} void g(bool a) {{ }} void f() {{ {code} }}"
        )
    };
    let float_first = ["1.5 + 2", "1.5 < 2", "if (y) 1.5 else 2", "[1.5, 2][n]", "match (n) { 0 => 1.5, else => 2 }"];
    let int_first = [
        "1 + 2.5",
        "if (y) 1 else 2.5",
        "[1, 2.5][n]",
        "match (n) { 0 => 1, else => 2.5 }",
        "(if (y) 1 else 2) + 2.5",
        "[if (y) 1 else 2.5, 3][n]",
        "if (y) (if (y) 1 else 2.5) else 3",
    ];
    let (int, float) = ("an integer literal", "a floating-point literal");
    let float_first = float_first.map(|e| (e, format!("{float} and {int} are different types")));
    let int_first = int_first.map(|e| (e, format!("{int} and {float} are different types")));
    for (e, message) in float_first.into_iter().chain(int_first) {
        assert_eq!(snippet(&with(&format!("io.stdout.print(f\"{{{e}}}\");"))), [message], "{e}");
        if !e.contains('<') {
            ok(&with(&format!("f32 a = {e}; f32 b = f32.from({e}); f32 c = ({e}) + a; f32 d = a + ({e}); g({e});")));
        }
    }
}

/// An operand, a branch or an arm that comes later gives mixed literals a type.
#[test]
fn mixed_literals_typed_later() {
    let with = |code: &str| {
        format!(
            "import std.io; void stdout_write(in b8[] b) {{ }} 
             void f(bool y, u32 n, f32 a, u8 x) {{ io.stdout.print(f\"{{{code}}}\"); }}"
        )
    };
    for e in [
        "(if (y) 2 else 1.5) + a",
        "[1.5, 2][n] + a",
        "if (y) (if (y) 1.5 else 2) else a",
        "match (n) { 0 => (if (y) 1.5 else 2), else => a }",
        "[[1.5, 2][n], a][n]",
        "1.5 + 2 < a",
    ] {
        ok(&with(e));
    }
    // One mistake is one error; `snippet` leaves out the undeclared names.
    let mixed = "a floating-point literal and an integer literal are different types";
    assert_eq!(snippet(&with("1.5 + 2 + 2")), [mixed]);
    assert_eq!(snippet(&with("if (y) (if (y) 1.5 else 2) else 3")), [mixed]);
    assert_eq!(snippet(&with("(if (nope) 2 else 1.5) + a")), [""; 0]);
    assert_eq!(snippet(&with("[[1.5, 2][n], nope][n]")), [""; 0]);
    assert_eq!(snippet(&with("[1.5, 2][n] + nope")), [""; 0]);
    assert_eq!(snippet(&with("(1.5 + 2) + nope")), [""; 0]);
    ok("comptime f32 a = 0.5; comptime f32 b = (if (true) 2 else 1.5) + a; comptime bool c = [2, 1.5][0] == b - a;");
    assert_eq!(snippet(&with("if (y) (if (y) 1.5 else 2) else x")), ["expected u8, found a floating-point literal"]);
}

/// Each branch of an `if` is checked with the type expected.
#[test]
fn branches_of_an_if() {
    let main = |code: &str| {
        format!(
            "enum K {{ a, b }} struct Q {{ u8 v; }} mut bool y = true; mut u32 g = 0; u32 fixed = 1; mut u8[2] two = [1, 2];
             void f() {{ {code} }}"
        )
    };
    for (code, message) in [
        ("u32* p = if (y) 77 else &g;", "an integer is not a pointer"),
        ("K k = if (y) 77 else K.a;", "expected K, found an integer literal"),
        ("bool b = if (y) 1 else true;", "integers do not convert to bool"),
        ("u8 x = if (y) 1.5 else 2;", "expected u8, found a floating-point literal"),
        ("str s = if (y) 1 else \"a\";", "expected str, found an integer literal"),
        ("Q q = if (y) 1 else Q { v = 1 };", "Q does not declare from(str)"),
        ("u8 x = if (y) (if (y) 1.5 else 2) else 2;", "expected u8, found a floating-point literal"),
    ] {
        assert_eq!(snippet(&main(code)), [message], "{code}");
    }
    // Each branch is compared with that type, not with the other one.
    let numbers = |code: &str| snippet(&format!("void f(bool y, u32 b, u8 c, u16 h) {{ {code} }}"));
    let widen = "expected u32, found u8: convert it with `u32.from`";
    let narrow = |from: &str| {
        format!(
            "expected u8, found {from}: convert it with `u8.from`, which can fail, or keep its low bits with `u8.truncate`"
        )
    };
    assert_eq!(numbers("u32 x = if (y) c else b;"), [widen]);
    assert_eq!(numbers("u32 x = if (y) b else c;"), [widen]);
    assert_eq!(numbers("u32 x = if (y) (if (y) c else c) else b;"), [widen]);
    assert_eq!(numbers("u8 x = if (y) h else b;"), [narrow("u16"), narrow("u32")]);
    assert_eq!(numbers("u8 x = if (y) h else h;"), [narrow("u16")]);
    assert_eq!(numbers("u8 x = if (y) h else 1;"), [narrow("u16")]);
    // Nothing gives a type to an empty array.
    assert_eq!(numbers("_ = [];"), ["nothing gives the type of []"]);
    assert_eq!(numbers("u8[0] a = []; in u8[] s = [];"), [""; 0]);
    // What one branch assigns is not assigned after the `if`.
    let assigns = |code: &str| {
        let put = "bool put(out u8* v) { *v = 1; return true; }";
        format!("{put} mut bool y = true; void f() {{ mut u8 v = undefined; bool w = {code}; u8 q = v; }}")
    };
    assert_eq!(snippet(&assigns("if (y) put(&v) else false")), ["v is not assigned when y is false"]);
    assert_eq!(snippet(&assigns("if (y) false else put(&v)")), ["v is not assigned when y is true"]);
    ok(&assigns("if (y) put(&v) else put(&v)"));
    ok(&assigns("if (y) put(&v) else panic(\"no\")"));
    // Two types that both convert to the one expected.
    ok(&main("in u32* p = if (y) &g else &fixed; in u8[] s = if (y) two else two[..];"));
}

/// `&&` and `||` can leave their second operand out, and what it assigns.
#[test]
fn assigned_by_conditions() {
    let with = |mutable: &str, code: &str| {
        let put = "bool put(out u8* v) { *v = 1; return true; } void use(u8 v) { }";
        format!("{put} void f(bool y, u32 n) {{ {mutable} u8 v = undefined; {code} }}")
    };
    for code in [
        "bool w = put(&v) && y; use(v);",
        "bool w = y && put(&v) && v == 1;",
        "if (y && put(&v)) { use(v); }",
        "if (!y || !(put(&v))) { return; } use(v);",
        "if (!(y && put(&v)) || v == 0) { return; } use(v);",
        "u8 q = if (y && put(&v)) v else 0;",
        "while (y && put(&v)) { use(v); }",
        "while (put(&v) && n < 2) { } use(v);",
        // Each turn goes through the condition before it leaves.
        "while (!y || !put(&v)) { if (n == 1) { continue; } } use(v);",
    ] {
        ok(&with("mut", code));
    }
    let fails = "v is not assigned when not (y && put(&v))";
    for (code, message) in [
        ("bool w = y && put(&v); use(v);", fails),
        ("bool w = y || put(&v); use(v);", "v is not assigned when y || put(&v)"),
        ("bool w = y && (n == 1 || put(&v)) && v == 1;", "v is not assigned"),
        ("if (y && put(&v)) { } use(v);", fails),
        ("if (y && put(&v)) { } else { use(v); }", "v is not assigned"),
        ("u8 q = if (y && put(&v)) 0 else v;", "v is not assigned"),
        ("while (y && put(&v)) { } use(v);", fails),
        ("while (!y || !put(&v)) { if (n == 2) { break; } } use(v);", "v is not assigned"),
    ] {
        rejects(&with("mut", code), message);
    }
    // An immutable variable is assigned once.
    ok(&with("", "while (put(&v)) { break; } use(v);"));
    rejects(&with("", "while (y && put(&v)) { }"), "the loop can assign v again");
    rejects(&with("", "if (y && put(&v)) { } v = 2;"), "v is already assigned");
}

/// What literals are made of is asked at each level: it is found once, or this
/// would never end.
#[test]
fn nested_literals() {
    let nest = |inner: &str, before: &str, after: &str| format!("{}{inner}{}", before.repeat(20), after.repeat(20));
    for e in [
        format!("(if (y) 1 else 2){}", " + 1".repeat(20)),
        nest("(if (y) 1 else 2)", "1 + (", ")"),
        nest("1", "((if (y) ", " else 2) + 1)"),
        nest("1", "[", ", 2][n]"),
        nest("x", "[1, ", "][n]"),
        nest("x", "(match (n) { 0 => 1, else => ", " })"),
    ] {
        ok(&format!("mut bool y = true; mut u32 n = 0; mut u8 x = 1; void f() {{ u8 a = {e}; bool b = x == {e}; }}"));
    }
}

/// `T.from` of a number literal is that literal with the type `T`.
#[test]
fn a_literal_with_a_type() {
    let with = |code: &str| {
        format!("u8 f(u8 x) {{ return x; }} void g() {{ mut u8 y = 1; mut i8 i = 1; mut char c = 'a'; {code} }}")
    };
    ok(&with("y = u8.from(255); i = i8.from(-128); c = char.from(255); y = f(u8.from(0x10)); f32 r = f32.from(300);"));
    ok(&with("comptime u32 n = 300; y = u8.from(n) catch 7;"));
    for (code, message) in [
        ("y = u8.from(-1);", "-1 does not fit in u8"),
        ("y = f(u8.from(300));", "300 does not fit in u8"),
        ("y = u8.from(300) catch 7;", "300 does not fit in u8"),
        ("y = u8.from(200 + 100);", "300 does not fit in u8"),
        ("y = u8.from(1.5) catch 7;", "a floating-point literal does not convert to u8"),
        ("i = i8.from(128);", "128 does not fit in i8"),
        ("c = char.from(300);", "300 does not fit in char"),
        ("y = u8.from(1) catch 7;", "u8.from cannot fail here: there is nothing to catch"),
        ("c = char.from(65) catch 'b';", "char.from cannot fail here: there is nothing to catch"),
        ("b8 b = b8.from(0x1) catch 0x2;", "b8.from cannot fail here: there is nothing to catch"),
    ] {
        assert_eq!(snippet(&with(code)), [message], "{code}");
    }
    rejects("u8 f() { return u8.from(256); }", "256 does not fit in u8");
}

/// Number literals of a type that declares `from(str)` (see "Number literals
/// of a type").
#[test]
fn number_literals_of_a_type() {
    let with = |code: &str| {
        format!(
            "errors E {{ too_long }} struct A {{ usize n;
             A from(str t) fails E {{ if (t.length > 4) {{ fail E.too_long; }} return A {{ n = t.length }}; }}
             A from(i16 x) {{ return A {{ n = 0 }}; }}
             A operator +(A a, A b) {{ return A {{ n = a.n + b.n }}; }} }}
             struct B {{ u8 x; }} {code}"
        )
    };
    ok(&with("A a = 1; A b = -2.5; A c = 1_000; A d = a + 1 + 0x10; A[2] e = [1, 2.5]; A f = A.from(1.5);"));
    ok(&with("void f(A a) { } void g() { mut A a = if (true) 1 else 2.5; a += 1; f(3); f(-1.5); }"));
    // The text is the literal's, without `_`: computed here, not at runtime.
    ok(&with(
        "assert(A.from(-1.5).n == 4); comptime A a = 1_0; assert(a.n == 2); comptime A b = 0x1F; assert(b.n == 4);",
    ));
    ok(&with("comptime A a = 1 + 22; assert(a.n == 3);"));
    rejects(&with("A a = 40_000;"), "E.too_long: A cannot hold 40000");
    rejects(&with("void f() { A a = -2.55; }"), "E.too_long: A cannot hold -2.55");
    rejects(&with("void f(A a) { } void g() { f(12345); }"), "E.too_long: A cannot hold 12345");
    // Two `from` can take it, and only number literals convert.
    rejects(&with("A a = A.from(2);"), "from(str) and from(i16) both take 2; write `A x = 2`");
    rejects(&with("A a = \"1\";"), "expected A, found str");
    rejects(&with("B b = 1;"), "B does not declare from(str)");
    rejects(&with("B b = -1.5;"), "B does not declare from(str)");
    rejects(&with("A a = A.from(1.5) catch A { n = 0 };"), "there is nothing to catch");
    // Overloading counts it.
    ok(&with("u8 f(A a) { return 1; } u8 f(bool b) { return 2; } u8 x = f(1);"));
    rejects(&with("u8 f(A a) { return 1; } u8 f(u8 b) { return 2; } u8 x = f(1);"), "both fit");
    ok(&with("u8 f(A a) { return 1; } u8 f(u8 b) { return 2; } u8 x = f(1.5);"));
    // What the function does has to be possible at compile time.
    let other = |body: &str| format!("struct A {{ usize n; A from(str t) {{ {body} }} }} A a = 1;");
    let errors = program(&[("main", &format!("mut usize now = 1; {}", other("return A { n = now };")))], false);
    assert!(errors.iter().any(|e| e.contains("A 1: now is not known at compile time")), "{errors:?}");
    rejects(&other("panic(\"no\");"), "comptime panic: no");
    rejects(&other("A b = 1; return b;"), "A.from(str) needs the A 1 to compute it");
    // The backing type is a `from` too.
    rejects(
        "struct A : b8 { u8 x; A from(str t) { return A { x = 1 }; } } A a = A.from(0x10);",
        "from(str) and from(b8)",
    );
    let module = "public struct A { u8 x; A from(str t) { return A { x = 1 }; } }";
    let errors = program(&[("main", "import m; m.A a = 1;"), ("m", module)], false);
    assert!(errors.iter().any(|e| e == "from(str) of A is private to m"), "{errors:?}");
}

/// Formats that the target does not have (see "Floating-point numbers"): an
/// error in code that runs only. The target here has no f64, like a Cortex-M4.
#[test]
fn formats_the_target_does_not_have() {
    let target = Target { name: "without f64", has_f64: false, ..A72 };
    let errors = |text: &str| -> Vec<String> {
        let file = SourceFile { name: "main".into(), path: "main.jack".into(), text: text.into() };
        located_errors(&[file], &target.into()).into_iter().map(|e| e.message).collect()
    };
    let fine = |text: &str| assert_eq!(errors(text), Vec::<String>::new(), "{text}");
    let refused = |text: &str, format: &str, by: &str| {
        let found = errors(text);
        let needle = format!("the target has no {format}: only software can compute it");
        assert!(found.iter().any(|e| e.starts_with(&needle) && e.ends_with(by)), "{text}: {found:?}");
    };
    fine(
        "assert(@target.has_float(8, 23)); assert(!@target.has_float(11, 52)); assert(!@target.has_float(8, 7)); never main() { loop { } }",
    );
    fine("comptime f64 pi = 3.25; comptime f32 half = f32.from(pi / 2.0); never main() { f32 x = half; loop { } }");
    fine("f64 f(f64 x) { return x * 2.0; } comptime f32 y = f32.from(f(1.0)); never main() { loop { } }");
    fine("comptime f64 pi = 3.25; never main() { bool b = pi > 3.0; f32 x = comptime f32.from(pi); loop { } }");
    let main = "never main() { f(); loop { } }";
    let by = "--soft-float";
    refused("never main() { f64 x = 1.0; loop { } }", "f64", by);
    refused("f64 level = 1.0; never main() { loop { } }", "f64", by);
    refused("struct S { f64 x; } mut S s = S { x = 1.0 }; never main() { loop { } }", "f64", by);
    refused(
        "struct S { f64 x; } void g(in S* s) { f32 y = f32.from(s.x); } S s = S { x = 1.0 }; never main() { g(&s); loop { } }",
        "f64",
        by,
    );
    refused(&format!("f64 g() {{ return 1.0; }} void f() {{ _ = g(); }} {main}"), "f64", by);
    refused(&format!("void f() {{ b64 x = b64.from(f64.from(f32.from(1))); }} {main}"), "f64", by);
    let generic = "void g(comptime usize M) { float(8, M) x = 1.0; } void f() { g(23); g(7); }";
    refused(&format!("{generic} {main}"), "float(8, 7)", "needed by g(7)");
    // An interrupt runs too.
    refused("interrupt(1) void tick() { f64 x = 1.0; } never main() { loop { } }", "f64", by);
    rejects("comptime bool a = @target.has_float(8);", "@target.has_float takes the bits");
}

/// What `match` works on (see "Match"), and the prefix `~`.
#[test]
fn match_and_not_follow_their_types() {
    let with = |ty: &str, pattern: &str| {
        format!(
            "struct A {{ u8 x; A from(str t) {{ return A {{ x = 1 }}; }} }}
             u8 f({ty} v) {{ return match (v) {{ {pattern} => 1, else => 2 }}; }}"
        )
    };
    ok(&with("u8", "1"));
    ok(&with("char", "'a'"));
    ok(&with("b8", "0x01"));
    rejects(&with("bool", "true"), "match does not work on bool: use `if`");
    rejects(&with("f32", "1.5"), "match does not work on f32");
    rejects(&with("str", "\"a\""), "match does not work on str");
    rejects(&with("A", "1"), "match does not work on A");
    ok("b8 a = ~0x01;");
    rejects("bool a = ~true;", "bool has no operator ~");
    rejects("f32 a = ~1.5;", "f32 has no operator ~");
    rejects("struct A { u8 x; } A a = A { x = 1 }; A b = ~a;", "A has no operator ~");
}

/// Operators that a type declares (see "Declared operators").
#[test]
fn declared_operators() {
    let with = |inside: &str, code: &str| format!("struct A {{ i32 x; {inside} }} A a = A {{ x = 1 }}; {code}");
    let add = "A operator +(A a, A b) { return A { x = a.x + b.x }; }";
    let less = "bool operator <(A a, A b) { return a.x < b.x; }";
    ok(&with(add, "A b = a + a; mut A c = a; c += b;"));
    ok(&with(less, "bool b = a < a; bool c = a > a;"));
    ok(&with("A operator -(A a) { return a; } A operator -(A a, A b) { return a; }", "A b = -a - a;"));
    // Those of the language follow from the declared ones, and no others.
    rejects(&with(add, "A b = a - a;"), "A does not declare -");
    rejects(&with(add, "A b = -a;"), "A does not declare the unary -");
    rejects(&with(add, "A b = a +% a;"), "A has no operator +%");
    rejects(&with(add, "mut A b = a; b -= a;"), "A does not declare -");
    rejects(&with(less, "bool b = a <= a;"), "A does not declare <=");
    rejects(&with(less, "bool b = a >= a;"), "A does not declare <=, which >= uses");
    rejects(&with("", "bool b = a > a;"), "A does not declare <, which > uses");
    rejects(&with(add, "A b = a << 1;"), "A has no operator <<");
    rejects(&with(add, "A b = a + 1;"), "A does not declare from(str)");
    // Their shape is fixed.
    rejects(&with("A operator %(A a, A b) { return a; }", ""), "% cannot be declared");
    rejects(&with("A operator +(A a, i32 b) { return a; }", ""), "both operands of an operator are A");
    rejects(&with("A operator +(in A* a, in A* b) { return *a; }", ""), "both operands of an operator are A");
    rejects(&with("A operator -(i32 a) { return A { x = a }; }", ""), "the operand of the unary - is an A");
    rejects(&with("A operator *(A a) { return a; }", ""), "* has two operands");
    rejects(&with("i32 operator +(A a, A b) { return 1; }", ""), "+ returns an A");
    rejects(&with("A operator <(A a, A b) { return a; }", ""), "< returns a bool");
    rejects(&with("A operator +(A a, A b) fails { return a; }", ""), "an operator cannot fail");
    rejects(&with(&format!("{add} {add}"), ""), "operator +(A, A) is already declared");
    rejects(
        "enum C { a, bool operator <(C a, C b) { return true; } }",
        "only a structure or a union declares operators",
    );
    rejects(
        "struct A { i32 x; } A operator +(A a, A b) { return a; }",
        "an operator is declared in the body of its type",
    );
    // Generic code needs those that it uses.
    let twice = "T twice(comptime type T, T x) { return x + x; } A b = twice(A, a);";
    ok(&with(add, twice));
    rejects(&with("", twice), "A does not declare +, needed by twice(A)");
}

/// What `==` compares, and the operators of another module.
#[test]
fn declared_equality() {
    let other = "public struct Ticks { private u32 n; bool operator ==(Ticks a, Ticks b) { return true; }
                                       Ticks operator -(Ticks a) { return a; } }
                 public struct Closed { private u32 n; }
                 public struct Open { private u32 n; public bool operator ==(Open a, Open b) { return true; } }";
    let check = |code: &str| {
        let main = format!(
            "import other; struct H {{ other.Ticks t; }} struct K {{ other.Closed c; }} struct O {{ other.Open o; }}
             struct S {{ str s; }} void f(H h, K k, O o, S s, other.Ticks t) {{ {code} }}"
        );
        program(&[("main", &main), ("other", other)], false)
    };
    assert_eq!(check("_ = o == o; _ = [o, o] != [o, o];"), [""; 0]);
    assert_eq!(check("_ = t != t;"), ["the == of Ticks is private to other"]);
    assert_eq!(check("_ = -t;"), ["the - of Ticks is private to other"]);
    assert_eq!(check("_ = h == h;"), ["H has no ==, for its field t: the == of Ticks is private to other"]);
    assert_eq!(check("_ = k == k;"), ["K has no ==, for its field c: Closed has private fields, and declares no =="]);
    assert_eq!(
        check("_ = s == s;"),
        ["S has no ==, for its field s: strings have no ==; compare them with `a.equals(b)`"]
    );
}

/// An operator counts like any function: recursion, lifetimes, conditions.
#[test]
fn operators_in_the_whole_program() {
    let check = |types: &str, code: &str| {
        let main = format!("shared u32 count = 0; {types} void f() {{ {code} }} never main() {{ f(); loop {{ }} }}");
        program(&[("main", &main)], false)
    };
    let types = "struct A { u32 x; A operator +(A a, A b) { return a + b; } }";
    assert_eq!(check(types, "A a = A { x = 1 }; _ = a + a;"), ["A.operator + calls itself, and runtime code calls it"]);
    let types = "struct A { u32 x; bool operator ==(A a, A b) { count = 1; return true; } } struct B { A a; }";
    let code = "B b = B { a = A { x = 1 } }; assert(b == b);";
    assert_eq!(check(types, code), ["A.operator == writes count: a condition has no side effects"]);
    let types = "struct P { in u32* p; P operator +(P a, P b) { return b; } }
                 P leak(P a) { u32 here = 1; return a + P { p = &here }; }";
    assert_eq!(check(types, ""), ["the result points into here, a local of leak, through P.operator +"]);
}

/// An imported module of `std` is the one its full path names.
#[test]
fn imported_std_modules() {
    let rejects = |text: &str, needle: &str| {
        let errors = program(&[("main", text)], false);
        assert!(errors.iter().any(|e| e.contains(needle)), "expected {needle:?} in {text:?}, got {errors:?}");
    };
    rejects("import std.atomic; shared u32 n = 0; void f() { _ = atomic.add(&n, true); }", "expected u32, found bool");
    rejects("import std.atomic as a; shared u32 n = 0; void f() { a.add(&n, 1); }", "the result is not used");
    rejects("import std.arch; void f() { arch.wait_for_interrupt(1); }", "takes no argument");
    rejects(
        "void f() { std.arch.aarch64.invalidate_instructions(); }",
        "std.arch.aarch64 does not exist on this target",
    );
    rejects("shared u32 n = 0; void f() { _ = std.atomic.ad(&n, 1); }", "std.atomic has no declaration ad");
}

/// A pointer or a slice is trusted to be aligned: none is made to a field
/// that may not be.
#[test]
fn alignment_of_addresses() {
    let types = "align(1) struct R { u8 tag; u32 word; u16[2] list; } align(4) struct F { u64 long; u32 word; }
                 struct N { u32 word; } align(1) struct O { b8 tag; N inner; } void take(in u16[] s) { } void set(out u32* p) { *p = 1; }";
    let rejects = |code: &str, needle: &str| rejects(&format!("{types} {code}"), needle);
    let ok = |code: &str| ok(&format!("{types} {code}"));
    ok(
        "R r = R { tag = 1, word = 2, list = [3, 4] }; u32 a = r.word; u16[2] b = r.list; in u8* t = &r.tag; for (u16 x : r.list) { }",
    );
    ok(
        "F f = F { long = 1, word = 2 }; in u32* a = &f.word; R[4] many = [R { tag = 1, word = 2, list = [3, 4] }; 4]; in R* p = &many[1];",
    );
    rejects(
        "R r = undefined; in u32* p = &r.word;",
        "r.word is aligned to 1, u32 needs 4: copy it to a variable first",
    );
    rejects("F f = undefined; in u64* p = &f.long;", "f.long is aligned to 4, u64 needs 8");
    rejects("O o = undefined; in u32* p = &o.inner.word;", "o.inner.word is aligned to 1, u32 needs 4");
    rejects("O o = undefined; in N* p = &o.inner;", "o.inner is aligned to 1, N needs 4");
    rejects("R[4] many = undefined; in R* p = &many[1]; in u32* q = &p.word;", "p.word is aligned to 1");
    rejects("mut R r = undefined; set(&r.word);", "r.word is aligned to 1");
    rejects("R r = undefined; take(r.list);", "r.list is aligned to 1, u16[2] needs 2");
    rejects("R r = undefined; in u16[] s = r.list[..];", "r.list is aligned to 1");
    rejects("R r = undefined; for (in u16* x : r.list) { }", "r.list is aligned to 1");
    rejects("comptime u32* p = u32*.from(0x2000_0002);", "0x20000002 is not a multiple of 4, the alignment of u32");
    rejects(
        "comptime volatile F* p = volatile F*.from(0x2000_0000);",
        "F is align(4): its fields are not aligned registers",
    );
}

/// The compiler does the assignments to a comptime mut variable, in the
/// order of the text: each must run once.
#[test]
fn comptime_variables_that_change() {
    let branch = "only code that runs once can assign it";
    ok("comptime mut u8 a = 1; a += 1; { a = 3; } u8[a] b = [1, 2, 3];");
    rejects("comptime mut u8 a = 1; a += 1; u8[a] b = [1, 2, 3];", "3 elements");
    rejects("void f(bool c) { comptime mut u8 a = 1; if (c) { a = 2; } }", branch);
    rejects("void f(bool c) { comptime mut u8 a = 1; if (c) { } else { a = 2; } }", branch);
    rejects("void f(bool c) { comptime mut u8 a = 1; while (c) { a += 1; } }", branch);
    rejects("void f() { comptime mut u8 a = 1; for (u8 i : 0..4) { a += 1; } }", branch);
    rejects("void f() { comptime mut u8 a = 1; defer a = 2; }", branch);
    rejects("void f(u8 x) { comptime mut u8 a = 1; match (x) { 1 => { a = 2; }, else => { } } }", branch);
    rejects("void f(u8 x) { comptime mut u8 a = 1; a = x; }", "x is not known at compile time");
    rejects("void f() { comptime mut u8 a = 255; a += 1; }", "does not fit in u8");
    // Declared inside, it starts again each time.
    ok("void f(bool c) { while (c) { comptime mut u8 a = 1; a += 1; u8[a] b = [1, 2]; } }");
    // What a comptime pointer points to is not comptime.
    ok("void f() { comptime mut volatile u32* r = volatile u32*.from(0x1000); if (*r == 1) { *r = 2; } }");
    // At module level, nothing says when it changes.
    let errors = program(&[("main", "comptime mut u8 a = 1; never main() { loop { } }")], false);
    assert!(errors.iter().any(|e| e.contains("declared in a function")), "{errors:?}");
    // A comptime branch is decided first; in a generic function it is not.
    ok("void f() { comptime mut u8 a = 1; comptime if (a == 1) { a = 2; } u8[a] b = [1, 2]; }");
    ok("void f(comptime u8 n) { comptime mut u8 a = 1; comptime if (n == 1) { a = 2; } a += 1; }");
}

/// A jump of an unrolled loop can skip the assignments after it.
#[test]
fn comptime_variables_after_a_jump() {
    let body = |body: &str| {
        format!(
            "void f(bool c) {{ comptime mut u8 a = 0; comptime for (u8 x : [1, 2]) {{ {body} }} a += 1; u8[a] b = [1]; }}"
        )
    };
    rejects(&body("a += 1; if (c) { break; }"), "a break before this may skip the assignment");
    rejects(&body("if (c) { continue; } a += 1;"), "a continue before this may skip the assignment");
    // The next copy still runs, and what follows the loop.
    ok(&body("a = 0; if (c) { continue; }"));
    ok(&body("if (c) { break; }"));
    // A jump of a loop inside.
    ok(&body("for (u8 i : 0..3) { if (c) { break; } } a = 0;"));
}

#[test]
fn bits_of_floats() {
    ok("comptime b32 a = b32.from(1.0); assert(a == 0x3F80_0000); assert(f32.from(a) == 1.0);");
    ok("assert(b64.from(1.0) == 0x3FF0_0000_0000_0000); assert(b16.from(1.0) == 0x3C00);");
    rejects("b8 a = b8.from(1.5);", "no floating-point literal has 8 bits");
    rejects("f64 x = 1.5; b32 a = b32.from(x);", "f64 and b32 have different widths");
}

#[test]
fn conditions_do_not_read_registers() {
    let with = |code: &str| {
        format!(
            "struct Status : b8 {{ b7 rest; bool ready; }} \
             struct Uart {{ Status status; b8 data; bool full(in volatile Uart* self) {{ return self.status.ready; }} }} \
             struct Count {{ u32 n; bool next(inout Count* self) {{ self.n += 1; return true; }} \
             bool low(in Count* self) {{ return self.n < 3; }} }} \
             void f(inout volatile Uart* uart, inout Count* count, in u32* p) {{ {code} }}"
        )
    };
    let register = "the condition reads a register";
    rejects(&with("assert(!uart.status.ready);"), register);
    rejects(&with("assert(count.n == 1 && uart.data == 0x00);"), register);
    rejects(&with("assert((*uart).data == 0x00);"), register);
    rejects(&with("assert(if (count.n == 1) true else uart.status.ready);"), register);
    rejects(&with("assert(uart.full());"), register);
    rejects(&with("assert(count.next());"), "next writes through count");
    ok(&with("assert(count.low()); assert(count.n < 4 && *p == 3);"));
    ok(&with("b8 data = uart.data; assert(data == 0x00);"));
}

/// Entries that name elements of an array.
#[test]
fn elements_in_a_literal() {
    let with = |code: &str| {
        format!(
            "struct R : b8 {{ b2[4] pins; }} struct S {{ u8 a; u8[2][3] grid; }} R r = R {{ pins = [0b00; 4] }}; mut usize i = 1; {code}"
        )
    };
    ok(&with("R x = R { ..r, pins[0] = 0b01, pins[1] = 0b10 }; R y = R { ..r, pins[i] = 0b01, pins[3] = 0b10 };"));
    ok(&with("S s = S { a = 1, grid = [[0; 2]; 3] }; S t = S { ..s, grid[0][1] = 5, grid[2][0] = 6 };"));
    rejects(&with("R x = R { ..r, pins[0] = 0b01, pins[0] = 0b10 };"), "pins[0] is given twice");
    rejects(&with("R x = R { ..r, pins = [0b00; 4], pins[0] = 0b10 };"), "pins[0] is given twice");
    rejects(&with("R x = R { ..r, pins[4] = 0b01 };"), "index 4 is out of bounds for an array of 4");
    rejects(&with("R x = R { pins[0] = 0b01 };"), "without `..base`, the other elements of pins have no value");
    rejects(&with("S s = S { a = 1, a = 2, grid = [[0; 2]; 3] };"), "a is given twice");
}

/// `t.@(f.name)` in a generic function, whose fields are not known there.
#[test]
fn members_named_in_a_generic_body() {
    let with = |code: &str| format!("struct P {{ u32 a; u32 b; }} {code}");
    let each = |body: &str| format!("comptime for (std.reflect.Field f : @T.fields) {{ {body} }}");
    ok(&with(&format!("void go(comptime type T, in T* t) {{ {} }}", each("u32 x = t.@(f.name);"))));
    ok(&with(&format!("void go(comptime type T, out T* t) {{ {} }}", each("t.@(f.name) = 0;"))));
    ok(&with(&format!("void go(comptime type T, inout T* t) {{ {} }}", each("t.@(f.name) += 1;"))));
    let fill =
        |body: &str| format!("T go(comptime type T) {{ T t = undefined; {} return t; }} P p = go(P);", each(body));
    ok(&with(&fill("t.@(f.name) = 0;")));
    // The specialization sees which fields are assigned.
    rejects(&with(&fill("t.@(\"a\") = 0;")), "t.a is already assigned, needed by go(P)");
    rejects(&with(&fill("")), "t is not assigned");
    rejects(
        &with(&format!("void go(comptime type T, in T* t) {{ {} }}", each("t.@(f.name) = 0;"))),
        "t is an in parameter",
    );
    // A name of the program itself is still refused.
    let errors = snippet(&with("void go(comptime type T, in T* t, str name) { u32 x = t.@(name); }"));
    assert_eq!(errors, ["name is not known at compile time"]);
}

/// A `comptime for` runs each copy once, in order.
#[test]
fn assigned_by_a_comptime_for() {
    let with = |declared: &str, body: &str| {
        format!(
            "struct P {{ u32 a; u32 b; }} P go(bool c) {{ {declared} t = undefined; comptime for (std.reflect.Field f : @P.fields) {{ {body} }} return t; }}"
        )
    };
    ok(&with("P", "t.@(f.name) = 1;"));
    ok(&with("mut P", "t.@(f.name) = 1; if (c) { continue; } t.@(f.name) = 2;"));
    rejects(&with("P", "t.@(\"a\") = 1;"), "t.a is already assigned");
    rejects(&with("mut P", "if (c) { continue; } t.@(f.name) = 1;"), "t is not assigned when c is false");
    rejects(&with("mut P", "t.@(f.name) = 1; if (c) { break; }"), "t is not assigned");
}

/// `undefined` writes nothing: what was not assigned still is not.
#[test]
fn assigning_undefined() {
    ok("mut u32 x = 1; x = undefined; u32 y = x; mut u32[4] v = [1; 4]; v = undefined; u32 z = v[0];");
    rejects("mut u32 x = undefined; x = undefined; u32 y = x;", "x is not assigned");
    rejects("u32 x = 1; x = undefined;", "x is not mut");
    rejects("u32 x = undefined; x = 1; x = undefined;", "x is already assigned");
    ok("void f(out u32[4]* o) { *o = undefined; }");
}

/// The address of a small field: a padded structure stores it whole.
#[test]
fn address_of_a_small_field() {
    ok("padded struct F { bool a; b1[4] b; } mut F f = F { a = true, b = [0b0; 4] }; bool* p = &f.a; b1* q = &f.b[2];");
    rejects("struct F { bool a; b7; } mut F f = F { a = true }; bool* p = &f.a;", "f.a is bits inside a byte");
}

/// What `bits`, `bool` and `char` convert from, as `std/types.jack` declares.
#[test]
fn conversions_of_bits_bool_and_char() {
    // A literal has the type itself, as in `b8 x = 0x10`.
    ok("b8 a = b8.from(0x10); b1 b = b1.from(0b1); b32 c = b32.from(1.5); char d = char.from(65);");
    rejects("b8 a = b8.from(0x1FF);", "0x1FF does not fit in 8 bits");
    rejects("b8 a = b8.from(5);", "bits take binary or hexadecimal literals only");
    rejects("b8 a = b8.from(-1);", "bits take binary or hexadecimal literals only");
    rejects("char c = char.from(1.5);", "a floating-point literal does not convert to char");
    // Between a bool and its bit, and nothing else.
    ok("bool x = true; b1 a = b1.from(x); bool b = bool.from(a); bool c = bool.from(x);");
    rejects("bool x = true; b8 a = b8.from(x);", "bool and b8 have different widths");
    rejects("b8 x = 0x1; bool a = bool.from(x);", "b8 and bool have different widths");
    rejects("u8 x = 1; bool a = bool.from(x);", "u8 does not convert to bool");
    rejects("char x = 'a'; bool a = bool.from(x);", "char does not convert to bool");
    rejects("f32 x = 1.0; char a = char.from(x);", "f32 does not convert to char");
    rejects("float(8, 7) x = 1.0; bool a = bool.from(x);", "does not convert to bool");
    rejects("bool x = true; char a = char.from(x);", "bool does not convert to char");
    rejects("u16 x = 1; char a = char.from(x);", "not handled");
    // `truncate` is only for integers.
    rejects("u32 x = 1; b8 a = b8.truncate(x);", "truncate gives an integer, not b8");
    rejects("u32 x = 1; char a = char.truncate(x);", "truncate gives an integer, not char");
}

/// A member converts as a value of its backing type does.
#[test]
fn conversions_of_members_and_addresses() {
    let with = |code: &str| format!("enum E : u8 {{ a = 1, b = 200 }} E e = E.b; mut u32 n = 1; u32* p = &n; {code}");
    ok(&with(
        "u8 a = u8.from(e); b8 b = b8.from(e); u16 c = u16.from(e); char d = char.from(e); usize f = usize.from(p);",
    ));
    rejects(&with("i8 a = i8.from(e);"), "E does not convert to i8: go through u8, its backing type");
    rejects(&with("b1 a = b1.from(e);"), "E does not convert to b1: go through u8, its backing type");
    rejects(&with("bool a = bool.from(e);"), "E does not convert to bool");
    rejects(&with("u8 a = u8.from(p);"), "u32* does not convert to u8: `usize.from` gives its address");
    rejects(&with("bool a = bool.from(p);"), "u32* does not convert to bool");
}

/// What `float(E, M)` has, as `std/types.jack` declares.
#[test]
fn operators_and_conversions_of_floats() {
    let with = |code: &str| {
        format!(
            "enum E : b16 {{ a = 0x1, b = 0x2 }} union U {{ u16 a; b16 b; }} E e = E.b; U u = U.a(1); \
             f32 x = 1.5; f64 y = 2.5; float(8, 7) z = 0.5; {code}"
        )
    };
    ok(&with("f32 a = -x * x / x - x + 1.0; bool b = x < 2.0 && x >= a && x != a; f32 c = f32.from(x);"));
    ok(&with(
        "f32 a = f32.from(y); f32 b = f32.from(z); f64 c = f64.from(x); f32 d = f32.from('a'); f32 f = f32.from(3);",
    ));
    ok(&with("float(8, 7) a = float(8, 7).from(z); float(4, 3) b = float(4, 3).from(z); b16 c = b16.from(z);"));
    ok(&with("u8 a = u8.from(z) catch 0; float(8, 7) b = float(8, 7).from(a);"));
    rejects(&with("f32 a = x % x;"), "f32 has no operator %");
    rejects(&with("f32 a = x +% 1.0;"), "f32 has no operator +%");
    rejects(&with("float(8, 7) a = z & z;"), "float(8, 7) has no operator &");
    rejects(&with("f32 a = ~x;"), "f32 has no operator ~");
    // What its body uses to compute in software is not for programs.
    rejects(&with("u64 a = f32.word(x);"), "f32 has no function word");
    rejects(&with("u64 a = z.word();"), "float(8, 7) has no function word");
    rejects(&with("f32 a = f32.from(true);"), "bool does not convert to f32");
    rejects(&with("b16 a = 0x1; f32 b = f32.from(a);"), "b16 and f32 have different widths");
    rejects(&with("f16 a = 1.5; f16 b = f16.from(e);"), "E does not convert to f16: go through b16, its backing type");
    rejects(&with("f16 a = 1.5; E b = E.from(a) catch E.a;"), "f16 does not convert to E");
    rejects(&with("f16 a = f16.from(u);"), "U does not convert to f16");
    rejects(&with("f16 a = 1.5; U b = U.from(a);"), "f16 does not convert to U");
    rejects(&with("f32 a = f32.from(y) catch 1.0;"), "f32.from cannot fail here");
    rejects(&with("f32 a = f32.from(z) catch 1.0;"), "f32.from cannot fail here");
}

/// The functions of `char` are ordinary functions of a type.
#[test]
fn functions_of_char() {
    ok("mut char c = 'a'; char* p = &c; bool a = c.is_digit(); bool b = char.is_digit(c); bool d = p.is_alpha();");
    rejects("char c = 'a'; bool a = c.is_digit(c);", "is_digit takes 0 arguments, found 1");
    rejects("char c = 'a'; bool a = c.is_space();", "char has no function is_space");
    rejects("char c = 'a'; bool a = char.is_space(c);", "char has no function is_space");
    // Without its call, it is no value; nor is one of a program's own type.
    rejects("char c = 'a'; bool a = c.is_digit;", "c.is_digit is a function called on a value");
    rejects("struct P { u8 a; bool ok(P p) { return true; } } P p = P { a = 1 }; bool a = p.ok;", "write `p.ok(...)`");
}

/// What `str` and `string(N)` have, as `std/types.jack` declares.
#[test]
fn members_of_text() {
    let with = |code: &str| format!("mut string(8) g = string(8).format(\"a\"); str s = \"abc\"; {code}");
    ok(&with(
        "bool a = s.equals(\"abc\"); bool b = str.equals(s, \"b\"); usize n = s.length + g.length; str t = g.text();",
    ));
    ok("str a = str.from_c(c\"abc\"); string(4) b = string(4).format(\"abc\"); string(4) c = string(4).from(b);");
    rejects(&with("bool a = g.equals(\"a\");"), "string(8) has no function equals");
    rejects(&with("bool a = s.equals();"), "equals takes 1 argument, found 0");
    rejects(&with("g.length = 3;"), "length cannot be written");
    rejects(&with("str a = s.from_c();"), "from_c has no receiver: it is called on the type, `str.from_c`");
    rejects(&with("string(8) a = g.format(\"a\");"), "format has no receiver");
    rejects(&with("str a = string(8).text(&g);"), "text is called on a value, as in `x.text()`");
    rejects("str a = str.truncate(5);", "truncate gives an integer, not str");
}

#[test]
fn conversions_of_text() {
    ok("mut u8[2] a = [65, 66]; str b = str.from(a); str c = str.from(a[0..1]); str d = str.from([0x41]);");
    ok("mut char[2] a = ['a', 'b']; str b = str.from(a); in b8[] c = b8[].from(b); str d = str.from(c);");
    rejects("mut u16[2] a = [65, 66]; str b = str.from(a[..]);", "u16 and char have different widths");
    rejects("str a = \"ab\"; in u16[] b = u16[].from(a);", "char and u16 have different widths");
    rejects("bool[2] a = [true, false]; str b = str.from(a);", "bool[2] does not convert to str: go through `b8[]`");
    rejects("mut u8 a = 1; str b = str.from(&a);", "u8* does not convert to str");
    rejects("str a = str.from(c\"abc\");", "`str.from_c` reads text from C");
    rejects("string(8) a = string(8).format(\"a\"); str b = str.from(a);", "`.text()` gives its text");
    rejects("string(8) a = string(8).format(\"a\"); in u8[] b = u8[].from(a);", "`.text()` gives its text");
    rejects("string(8) a = string(8).from(\"abc\");", "`string(8).format` builds it");
    rejects("u32 n = 1; string(8) a = string(8).from(n);", "u32 does not convert to string(8)");
    rejects("str a = \"b\"; str b = str.from(a) catch \"c\";", "cannot fail here");
}

/// One mistake in a conversion is one error.
#[test]
fn one_error_for_a_conversion() {
    assert_eq!(snippet("str a = \"b\"; b8 b = b8.from(a) catch 0x1;"), ["str does not convert to b8"]);
    assert_eq!(snippet("b8 a = 0x1; f32 b = f32.from(a) catch 1.0;"), ["b8 and f32 have different widths"]);
    assert_eq!(snippet("f32 a = 1.0; char b = char.from(a) catch 'b';"), ["f32 does not convert to char"]);
    assert_eq!(snippet("b8 a = 0x1; str b = str.truncate(a);"), ["truncate gives an integer, not str"]);
    assert_eq!(snippet("f32 a = 1.0; b8 b = b8.truncate(a);"), ["truncate gives an integer, not b8"]);
}

/// Any integer is an index, or a bound: `usize` is only for a literal.
#[test]
fn a_choice_as_an_index() {
    let with = |index: &str| {
        format!("mut u8[4] a = [1; 4]; bool b = true; u8 c = 1; i32 i = 1; usize n = 1; u8 x = a[{index}]; u32 y = 0;")
    };
    for index in [
        "if (b) c else 0",
        "(if (b) c else 0)",
        "if (b) 0 else c",
        "if (b) i else 2",
        "if (b) n else 0",
        "if (b) 1 else 0",
        "if (b) c else if (b) 2 else c",
        "match (c) { 1 => 0, else => c }",
        "match (c) { 1 => 0, else => 1 }",
        "(if (b) c else 0) + 1",
        "1 + (if (b) c else 0)",
        "(if (b) c else 0) << 1",
        "(if (b) c else 0) + c",
        "-(if (b) i else 0)",
        "((if (b) c else 0) + 1) * 2",
        "(match (c) { 1 => c, else => 0 }) + 1",
        "(if (b) 1 else 0) + n",
        "a[(if (b) c else 0) + 1] + 1",
    ] {
        ok(&with(index));
        ok(&with(index).replace("u8 x = ", "in u8[] x = ").replace(&format!("[{index}]"), &format!("[..({index})]")));
        ok(&with(index).replace("u8 x = ", "in u8[] x = ").replace(&format!("[{index}]"), &format!("[({index})..]")));
        ok(&with(index).replace("u8 x = ", "a[1] = 2; ").replace("; u32 y", " = 3; u32 y"));
    }
    assert_eq!(snippet(&with("if (b) c else n")).len(), 1);
    rejects(&with("if (b) b else b"), "an index is an integer, not bool");
    rejects(&with("if (b) c else 300"), "300 does not fit in u8");
    rejects(&with("(if (b) c else 0) + n"), "u8");
    for size in ["n", "if (y) n else 1", "(if (y) n else 1) + 0", "match (n) { 3 => n, else => 1 }"] {
        let constants = "comptime u8 n = 3; comptime bool y = true;";
        ok(&format!("{constants} mut u8[({size})] a = [0; 3]; mut u8[3] b = [0; {size}];"));
        rejects(&format!("{constants} mut u8[({size})] a = [0; 4];"), "4 elements");
    }
}
