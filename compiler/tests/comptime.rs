//! The comptime interpreter (milestone 4): evaluation, compile-time
//! contexts, and specialization.

use jackc::parser::{Mode, parse};
use jackc::sema::ty::Const;
use jackc::sema::{ModuleInput, check_program};

/// Checks a program: its error messages, undeclared names apart, and the
/// values of its initializers known at compile time, in order.
fn check(text: &str, snippet: bool) -> (Vec<String>, Vec<Const>) {
    let mut diags = Vec::new();
    let mode = if snippet { Mode::Snippet } else { Mode::Module };
    let ast = parse(text, 0, text.len(), mode, &mut diags);
    let values = check_program(vec![ModuleInput { name: "main".into(), ast, snippet }], &mut diags);
    let errors = diags.into_iter().filter(|d| !d.undeclared).map(|d| d.message).collect();
    (errors, values.into_iter().map(|v| v.value).collect())
}

/// The last value of a snippet that must check.
fn value(text: &str) -> Const {
    let (errors, values) = check(text, true);
    assert!(errors.is_empty(), "unexpected errors in {text:?}: {errors:?}");
    values.last().cloned().unwrap_or_else(|| panic!("no value in {text:?}"))
}

/// Each turn of a `comptime for` over types is in a type of its own.
#[test]
fn loops_over_types() {
    let functions = "u32 w(u8 a) { return 1; } u32 w(u16 a) { return 10; } u32 w(b8 a) { return 100; }
        u32 q() { mut u32 s = 0; comptime for (u32 i, type T : [u8, u16, b8]) {
            mut T y = 0x2; T[2] z = [y, 0x3]; s += w(y) + w(T.from(0x1)) + w(z[1]) * i;
        } return s; }
        usize r() { mut usize s = 0; comptime for (type T : [u8, u16]) { comptime for (type U : [u8, u32]) {
            s = s * 10 + @T.size + @U.size; if (s > 2000) { break; }
        } } return s; }";
    assert_eq!(int(&format!("{functions} comptime u32 k = q();")), 432);
    assert_eq!(int(&format!("{functions} comptime usize k = r();")), 2536);
    let (errors, _) = check(
        "u32 q() { comptime for (type T : [u8, u16]) { mut T y = 255; y += 1; } return 1; } comptime u32 k = q();",
        true,
    );
    assert_eq!(errors, ["256 does not fit in u8, in q"]);
}

fn int(text: &str) -> i128 {
    match value(text) {
        Const::Int(n) => n,
        other => panic!("not an integer: {other:?}"),
    }
}

fn rejects_in(text: &str, snippet: bool, needle: &str) {
    let (errors, _) = check(text, snippet);
    assert!(
        errors.iter().any(|e| e.contains(needle)),
        "expected an error containing {needle:?} in {text:?}, got {errors:?}"
    );
}

fn ok(text: &str) {
    let (errors, _) = check(text, true);
    assert!(errors.is_empty(), "unexpected errors in {text:?}: {errors:?}");
}

fn rejects(text: &str, needle: &str) {
    rejects_in(text, true, needle);
}

fn module_ok(text: &str) {
    let (errors, _) = check(text, false);
    assert!(errors.is_empty(), "unexpected errors in {text:?}: {errors:?}");
}

#[test]
fn functions_run_at_compile_time() {
    assert_eq!(
        int(
            "u32 sum(u32 n) { mut u32 total = 0; for (u32 i : 0..n) { total += i; } return total; } comptime u32 s = sum(10);"
        ),
        45
    );
    // Recursion is allowed when only comptime code reaches it.
    assert_eq!(
        int("u64 fact(u64 n) { if (n == 0) { return 1; } return n * fact(n - 1); } comptime u64 f = fact(10);"),
        3628800
    );
    assert_eq!(int("u8 pick(bool b) { u8 x = if (b) 1 else 2; return x; } comptime u8 p = pick(false);"), 2);
    assert_eq!(
        int(
            "u32 f(u32 n) { mut u32 i = 0; while (true) { i += 1; if (i == n) { break; } } return i; } comptime u32 v = f(7);"
        ),
        7
    );
    assert_eq!(int("i32 add(i32 x, i32 y) { return x + y; } i32 b = comptime add(5, 6);"), 11);
}

#[test]
fn values_of_every_kind() {
    let source = "struct P { i16 x; i16 y; }
                  P make(i16 v) { mut P p = P { x = 0, y = 0 }; p.y = v; return p; }
                  comptime P q = make(7); comptime i16 y = q.y;";
    assert_eq!(int(source), 7);
    let source = "u8 sum(in u8[4] a) { mut u8 t = 0; for (u8 v : a) { t += v; } return t; }
                  comptime u8[4] data = [1, 2, 3, 4]; comptime u8 total = sum(data); ";
    assert_eq!(int(source), 10);
    let source = "enum Color { red, green } u8 code(Color c) { return match (c) { Color.red => 1, Color.green => 2 }; }
                  comptime u8 g = code(Color.green);";
    assert_eq!(int(source), 2);
    let source = "union Shape { void none; u16 side; }
                  u16 side(Shape s) { return match (s) { Shape.side(u16 n) => n, else => 0 }; }
                  comptime u16 n = side(Shape.side(9));";
    assert_eq!(int(source), 9);
    // A method with an inout receiver changes the local it is called on.
    let source = "struct Counter { u32 n; public void bump(inout Counter* self) { self.n += 1; } }
                  u32 twice() { mut Counter c = Counter { n = 0 }; c.bump(); c.bump(); return c.n; }
                  comptime u32 t = twice();";
    assert_eq!(int(source), 2);
    assert_eq!(value("comptime str s = \"abc\"; comptime bool same = s.equals(\"abc\");"), Const::Bool(true));
}

#[test]
fn conversions_and_errors() {
    assert_eq!(int("comptime u8 a = u8.from(b8.from(0xF0));"), 240);
    assert_eq!(int("comptime i8 a = i8.from(b8.from(0xA0));"), -96);
    assert_eq!(int("comptime u32 n = 300; comptime u8 a = u8.from(n) catch 7;"), 7);
    rejects("comptime u8 a = u8.from(300) catch 7;", "300 does not fit in u8");
    assert_eq!(int("enum S : b2 { a = 0b00, b = 0b01 } comptime b2 v = b2.from(S.b);"), 1);
    let source = "enum S : b2 { a = 0b00 } u8 f() { S s = S.from(0b11) catch S.a; return 1; } comptime u8 v = f();";
    assert_eq!(int(source), 1);
    rejects("comptime u8 a = u8.from(300);", "300 does not fit in u8");
    rejects(
        "comptime u32 n = 300; comptime u8 a = u8.from(n);",
        "the evaluation fails with ConversionError.out_of_range",
    );
    let source = "errors E { bad } u8 f(bool b) fails E { if (b) { fail E.bad; } return 1; }
                  comptime u8 v = f(true) catch 5;";
    assert_eq!(int(source), 5);
}

#[test]
fn arithmetic_is_checked_at_its_width() {
    rejects("comptime u8 c = 200 + 100;", "300 does not fit in u8");
    assert_eq!(int("comptime u8 e = 200 +% 100;"), 44);
    assert_eq!(int("comptime i8 e = -128 -% 1;"), 127);
    rejects("comptime i8 a = -128; comptime i8 b = a / -1;", "128 does not fit in i8");
    rejects("comptime u32 bad = 10 % 0;", "division by zero");
    rejects("u32 x = 1; u32 y = x / 0;", "division by zero");
    rejects("comptime usize a = 1 << 200;", "shift amount 200");
    rejects("comptime u32 a = 1 << -1;", "shift amount -1 is negative");
    rejects("mut u32 x = 1; x <<= 32;", "shift amount 32 is not smaller than the width 32");
    rejects("mut u32 x = 1; x /= 0;", "division by zero");
    let large = "is too large to compute: at most 16777216";
    module_ok("mut u8[33_177_600] frame = [0; 33_177_600]; comptime u8 first = [0; 33_177_600][5];");
    rejects("u32 f() { mut u8[33_177_600] a = [0; 33_177_600]; return 1; } comptime u32 x = f();", large);
    rejects("u16 big = 1 << 16;", "shift amount 16 is not smaller than the width 16");
    rejects("u8 f(u8 x) { return x + 100; } comptime u8 v = f(200);", "300 does not fit in u8, in f");
    // A runtime operand leaves the operation to runtime.
    let (errors, _) = check("u8 a = 200; u8 b = a + 100;", true);
    assert!(errors.is_empty(), "{errors:?}");
}

/// What a statement calls runs once, and a place before the value.
#[test]
fn places_are_evaluated_once() {
    let next = "usize next(inout usize* n) { *n += 1; return *n; }
        struct P { u32[4] v; u32 get(in P* p, usize i) { return p.v[i]; } } P* same(inout P* p, inout usize* n) { *n += 1; return p; }";
    let run = |code: &str| int(&format!("{next} u32 f() {{ mut usize n = 0; {code} }} comptime u32 r = f();"));
    assert_eq!(
        run("mut u32[4] v = [1, 2, 3, 4]; v[next(&n)] += 10; return v[1] * 100 + v[2] + u32.from(n) * 10_000;"),
        11203
    );
    assert_eq!(run("mut u32[4] v = [0; 4]; v[n] = u32.from(next(&n)); return v[0] * 10 + v[1];"), 10);
    assert_eq!(
        run(
            "mut P[4] p = [P { v = [1, 2, 3, 4] }; 4]; p[next(&n)].v[next(&n)] = 7; return p[1].v[2] * 10 + u32.from(n);"
        ),
        72
    );
    assert_eq!(
        run("mut P[4] p = [P { v = [1, 2, 3, 4] }; 4]; return p[next(&n)].get(next(&n)) * 10 + u32.from(n);"),
        32
    );
    assert_eq!(run("mut P p = P { v = [1, 2, 3, 4] }; same(&p, &n).v[0] += 4; return p.v[0] * 10 + u32.from(n);"), 51);
}

#[test]
fn compile_time_contexts_need_known_values() {
    rejects("void f(u32 x) { comptime u32 y = x + 1; }", "x is not known at compile time");
    rejects("void f(usize n) { b8[n] buffer = undefined; }", "array size must be known at compile time");
    rejects("u32 g(comptime u32 n) { return n; } void f(u32 x) { u32 y = g(x); }", "x is not known at compile time");
    rejects("extern stack(8) u32 tick(); comptime u32 t = tick();", "tick is an external function");
    rejects(
        "runtime u32 read() { return 1; } u32 middle() { return read(); } u32 outer() { return middle(); } comptime u32 v = outer();",
        "outer calls middle, which calls read, a runtime function",
    );
    rejects("void blink() { } fn void() f = blink;", "a function value must be known at compile time");
    rejects("u32 forever() { loop { } } comptime u32 v = forever();", "@build.comptime_limit");
    rejects_in("mut u32 count = 0; assert(count == 0);", false, "count is not known at compile time");
    rejects_in(
        "extern stack(8) u32 tick(); u32 started = tick();",
        false,
        "a global's initializer is evaluated at compile time",
    );
    rejects_in(
        "u8[4] table = [1, 2, 3, 4]; usize at = usize.from(&table[0]);",
        false,
        "an address is not known at compile time",
    );
    module_ok("u8[4] table = [1, 2, 3, 4]; in u8* first = &table[0]; u8 limit = 200; u8 quarter = limit / 4;");
    rejects_in("u8 limit = 200; u8 over = limit + 100;", false, "300 does not fit in u8");
}

#[test]
fn comptime_branches_and_loops() {
    // Only the taken branch is analyzed.
    module_ok(
        "comptime if (@build.options.board.equals(\"nucleo_f401\")) { u8 a = 1; } else { u8 a = undeclared_thing + true; }",
    );
    module_ok(
        "comptime match (@target.arch) { std.target.Arch.arm => { u8 a = 1; }, else => { comptime panic(\"no\"); }, }",
    );
    rejects_in(
        "comptime if (@target.features.fpu) { comptime panic(\"no FPU support\"); }",
        false,
        "comptime panic: no FPU support",
    );
    // A comptime for checks its body once per element.
    let (errors, _) = check("comptime for (type T : [u8, bool]) { T x = undefined; T y = x + x; }", true);
    assert!(errors.iter().any(|e| e.contains("bool has no arithmetic")), "{errors:?}");
    assert!(!errors.iter().any(|e| e.contains("u8")), "{errors:?}");
    rejects(
        "struct P { u8 kind; } void f(in P* p) { u8 k = p.@(\"kind\"); u8 m = p.@(\"missing\"); }",
        "P has no field missing",
    );
    assert_eq!(value("comptime bool t = @build.has_option(\"trace\");"), Const::Bool(false));
    rejects("comptime u32 v = @build.options.missing;", "the build defines no option missing");
}

#[test]
fn registers_and_addresses_are_runtime() {
    let source = "struct R : b32 { b32 bits; } struct Block { R r; }
                  comptime volatile Block* block = volatile Block*.from(0x4000_0000);
                  comptime R at_build = block.r;";
    rejects(source, "a volatile access is runtime");
    assert_eq!(int("comptime u32* flag = u32*.from(0x2000_0000); usize a = usize.from(flag);"), 0x2000_0000);
}

#[test]
fn specializations_are_checked() {
    rejects(
        "T add(comptime type T, T x, T y) { return x + y; } bool b = add(bool, true, false);",
        "bool has no arithmetic, needed by add(bool)",
    );
    let (errors, _) = check("T add(comptime type T, T x, T y) { return x + y; } u8 a = add(u8, 1, 2);", true);
    assert!(errors.is_empty(), "{errors:?}");
    let source =
        "struct Box(comptime type T) { T item; public T twice(in Box* self) { return self.item + self.item; } }
                  Box(bool) b = undefined; bool t = b.twice();";
    rejects(source, "bool has no arithmetic, needed by Box(bool).twice");
    let source = "struct Arena { u8 used; }
                  struct Pool(comptime type A) { A allocator; public void release(inout Pool* self) { self.allocator.free(); } }
                  mut Pool(Arena) pool = undefined; pool.release();";
    rejects(source, "Arena has no function free, needed by Pool(Arena).release");
}

#[test]
fn math() {
    assert_eq!(int("comptime u8 a = std.math.add_saturate(u8.from(200), 100);"), 255);
    assert_eq!(int("comptime i8 a = std.math.sub_saturate(i8.from(-100), 100);"), -128);
    assert_eq!(int("comptime i8 a = std.math.mul_saturate(-100, i8.from(-2));"), 127);
    let source = "comptime u64 m = 0xFFFF_FFFF_FFFF_FFFF; comptime u64 a = std.math.mul_saturate(m, m);";
    assert_eq!(int(source), u64::MAX as i128);
    assert_eq!(int("comptime u8 a = std.math.add_checked(u8.from(200), 55) catch 1;"), 255);
    assert_eq!(int("comptime u8 a = std.math.add_checked(200, u8.from(56)) catch 1;"), 1);
    assert_eq!(int("comptime i32 a = i32.from(std.math.round(f32.from(-2.5))) catch 0;"), -3);
    assert_eq!(int("comptime i32 a = i32.from(std.math.floor(f64.from(-2.5))) catch 0;"), -3);
    assert_eq!(int("comptime i32 a = i32.from(std.math.ceil(f16.from(-2.5))) catch 0;"), -2);
    // The operand has the precision of its type: here, exactly 0.5.
    assert_eq!(int("comptime f32 x = 0.499_999_99; comptime i32 a = i32.from(std.math.round(x)) catch 9;"), 1);
    assert_eq!(int("comptime f64 x = 0.499_999_99; comptime i32 a = i32.from(std.math.round(x)) catch 9;"), 0);
    let source = "u8 f(u8 x) fails std.math.ArithmeticError { return try std.math.mul_checked(x, 2); }
                  comptime u8 a = f(200) catch 3;";
    assert_eq!(int(source), 3);
    rejects("comptime u8 a = std.math.add_saturate(u8.from(200), 300);", "300 does not fit in u8");
}

/// A slice refers to the array, at compile time too: what is written through
/// it is in the array.
#[test]
fn slices() {
    let functions = "u32 sum(in u32[] v) { mut u32 t = 0; for (u32 x : v) { t += x; } return t; }
        void double(inout u32[] v) { for (u32* x : v) { *x *= 2; } } void set(inout u32[] v, usize i, u32 x) { v[i] = x; }
        u32[] tail(inout u32[] v) { return v[1..]; }";
    let run = |body: &str| int(&format!("{functions} u32 f() {{ {body} }} comptime u32 r = f();"));
    assert_eq!(run("u32[4] a = [1, 2, 3, 4]; return sum(a) * 1000 + sum(a[1..3]) * 10 + sum(a[..1]);"), 10_051);
    assert_eq!(run("mut u32[3] a = [1, 2, 3]; double(a[1..]); return a[0] * 100 + a[1] * 10 + a[2];"), 146);
    assert_eq!(run("mut u32[3] a = [1, 2, 3]; set(a, 2, 9); return a[2];"), 9);
    assert_eq!(run("mut u32[3] a = [1, 2, 3]; tail(tail(a))[0] = 7; return a[2];"), 7);
    assert_eq!(run("mut u32[3] a = [1, 2, 3]; u32[] v = a; a[0] = 5; return v[0];"), 5);
    assert_eq!(
        run(
            "mut u32[3] a = [1, 1, 1]; mut u32 t = 0; for (usize i, u32 x : a) { if (i == 0) { a[2] = 8; } t += x; } return t;"
        ),
        10
    );
    assert_eq!(
        run(
            "u32[3] a = [1, 2, 3]; in u32[] v = a[1..]; if (v.equals([2, 3])) { return u32.truncate(u64.from(v.length)); } return 0;"
        ),
        2
    );
    let rejects = |body: &str, needle: &str| {
        rejects(&format!("{functions} u32 f(usize n) {{ {body} }} comptime u32 r = f(3);"), needle)
    };
    rejects("u32[3] a = [1, 2, 3]; return a[0..2][n - 1];", "index 2 is out of bounds for an array of 2");
    rejects("u32[3] a = [1, 2, 3]; return sum(a[0..n + 1]);", "4 is out of bounds for an array of 3");
    rejects("u32[3] a = [1, 2, 3]; return sum(a[n..1]);", "the slice ends at 1, before it starts at 3");
}

#[test]
fn vectors() {
    let line = "type V = std.collections.Vector(u32, 3);";
    let source = format!(
        "{line} V make() {{ mut V v = V.init(); v.push(4) catch panic(\"\"); v.append([5, 6]) catch panic(\"\"); v.set(0, 1);
             v.mutable_items()[1] = 9; v.push(7) catch (e) {{ return v; }}; return V.init(); }}
         comptime V made = make(); comptime u32 r = made.get(0) * 100 + made.get(1) * 10 + made.items()[2];"
    );
    assert_eq!(int(&source), 196);
    rejects(
        &format!(
            "{line} V make() {{ mut V v = V.init(); v.push(4) catch panic(\"\"); return v; }} comptime u32 r = make().get(1);"
        ),
        "the assertion is false",
    );
}

/// `from` at compile time where it keeps the bytes, and text.
#[test]
fn bytes_and_text() {
    ok(
        "struct R : b16 { b4 m; b12 r; } comptime R r = R.from(0xA123); assert(r.m == 0xA); assert(b16.from(r) == 0xA123);",
    );
    ok(
        "byte_order(big) struct W { u16 a; } comptime b8[2] w = b8[2].from(W { a = 258 }); assert(w[0] == 0x01); assert(W.from(w).a == 258);",
    );
    ok(
        "struct F { f32 x; } comptime b8[4] b = b8[4].from(F { x = 1.0 }); assert(b[3] == 0x3F); assert(F.from(b).x == 1.0);",
    );
    ok("comptime str s = str.from([0x68, 0x69]); assert(s.equals(\"hi\")); assert(b8[].from(s)[1] == 0x69);");
    ok("comptime in i8[] a = i8[].from([255, 1]); assert(a[0] == -1);");
    ok("comptime string(8) s = string(8).format(f\"{7:03}|{0x1F:x}\"); assert(s.text().equals(\"007|1f\"));");
    ok("union C { void a; u8 b; } assert(@C.tag.members.length == 2); assert(@C.tag.members[1].name.equals(\"b\"));");
    // The errors the program would have.
    rejects(
        "enum E : b2 { a = 0b00 } struct S : b8 { E e; b6 r; } comptime S s = S.from(0xC0);",
        "EnumError.no_member",
    );
    ok(
        "enum E : b2 { a = 0b00 } struct S : b8 { E e; b6 r; } comptime S s = S.from(0x05) catch panic(\"none\"); assert(s.r == 0b000101);",
    );
    rejects("comptime string(4) s = string(4).format(\"hello\");", "string(4) holds 4");
    // A structure that is wrong is reported, and its bytes are not looked at.
    rejects(
        "struct W { b4 a; b12 b; } comptime b8[2] w = b8[2].from(W { a = 0x1, b = 0x234 });",
        "does not fit in one",
    );
}

/// At module level, a `comptime if` declares what its taken branch does.
#[test]
fn conditional_declarations() {
    let program = |items: &str| format!("{items} never main() {{ loop {{ }} }}");
    module_ok(&program(
        "comptime if (false) { u32 a = 1; } else { u8 a = 2; } comptime if (@a.type.size == 1) { u8 b = a; }",
    ));
    let rejects = |items: &str, needle: &str| rejects_in(&program(items), false, needle);
    // A name of the other branch does not exist.
    module_ok(&program("comptime if (false) { u32 a = 1; } u8 a = 2; assert(@a.type.size == 1);"));
    rejects("u32 a = 1; comptime if (true) { u32 a = 2; }", "`a` is already declared in this module");
    rejects("mut u32 n = 0; comptime if (n == 0) { u32 a = 2; }", "n is not known at compile time");
    rejects("comptime if (true) { comptime panic(\"stop\"); }", "comptime panic: stop");
    rejects("comptime if (3) { u32 a = 2; }", "integers do not convert to bool");
    module_ok(&program("comptime if (false) { comptime panic(\"stop\"); u32 a = true; }"));
}

/// A place that names a member by `x.@(name)`, and `undefined`, which leaves
/// what is there.
#[test]
fn places_named_and_left() {
    let program = |body: &str, n: u32| {
        format!(
            "struct P {{ u32 a; u32[2] v; }} u32 f() {{ mut P p = P {{ a = 1, v = [2, 3] }}; {body} }} assert(f() == {n}); never main() {{ loop {{ }} }}"
        )
    };
    module_ok(&program("p.@(\"a\") = 5; p.@(\"v\")[1] += 4; return p.a * 10 + p.v[1];", 57));
    module_ok(&program("inout u32* q = &p.@(\"a\"); *q = 6; return p.a;", 6));
    module_ok(&program("p = undefined; p.v = undefined; p.v[0] = undefined; return p.a + p.v[0];", 3));
}

/// The functions of `char`, and an assertion that cannot be checked.
#[test]
fn functions_of_char() {
    let program = |items: &str| format!("{items} never main() {{ loop {{ }} }}");
    module_ok(&program("assert('7'.is_digit() && !'a'.is_digit()); assert('7'.digit_value() == 7);"));
    module_ok(&program(
        "assert('a'.is_alpha() && !'1'.is_alpha()); assert('a'.to_upper() == 'A' && 'A'.to_lower() == 'a');",
    ));
    rejects_in(&program("assert('7'.digit_value() == 8);"), false, "the assertion is false");
}

/// A padded structure and a union store a small value as it is on its own.
#[test]
fn small_values_on_their_own() {
    let program = |items: &str| format!("{items} never main() {{ loop {{ }} }}");
    module_ok(&program(
        "padded struct F { bool a; bool b; b14 c; b1[3] d; } assert(@F.size == 8 && @F.fields[1].offset == 8 && @F.fields[1].width == 8 && @F.fields[3].width == 24);",
    ));
    module_ok(&program(
        "union G { void n; b14 v; } assert(@G.size == 4); union H { bool a; b3 b; } assert(@H.size == 1);",
    ));
    // A plain structure still packs them.
    module_ok(&program("struct P { bool a; bool b; b6; b1[16] c; } assert(@P.size == 3 && @P.fields[1].width == 1);"));
    module_ok(&program(
        "assert(b8[4].from(f32.from(b8[4].from(b32.from(0x3FC0_0000)))) == b8[4].from(b32.from(0x3FC0_0000)));",
    ));
}
