//! Checks within a function (milestone 5): definite assignment,
//! mutability, pointer modes, functions that never return, errors and
//! exhaustive match. Code that must be accepted matters as much as errors.

use jackc::parser::{Mode, parse};
use jackc::sema::{ModuleInput, check_program};

fn errors(text: &str) -> Vec<String> {
    let mut diags = Vec::new();
    let ast = parse(text, 0, text.len(), Mode::Snippet, &mut diags);
    check_program(vec![ModuleInput { name: "main".into(), ast, snippet: true }], &mut diags);
    diags.into_iter().filter(|d| !d.undeclared).map(|d| d.message).collect()
}

fn ok(text: &str) {
    let errors = errors(text);
    assert!(errors.is_empty(), "unexpected errors in {text:?}: {errors:?}");
}

fn rejects(text: &str, needle: &str) {
    let errors = errors(text);
    assert!(
        errors.iter().any(|e| e.contains(needle)),
        "expected an error containing {needle:?} in {text:?}, got {errors:?}"
    );
}

#[test]
fn definite_assignment() {
    ok("bool c = true; u32 x = undefined; if (c) { x = 1; } else { x = 2; } u32 y = x;");
    rejects("bool c = true; u32 x = undefined; if (c) { x = 1; } u32 y = x;", "x is not assigned when c is false");
    rejects(
        "u8 a = 1; u8 b = 2; u32 x = undefined; if (a == 1) { if (b < 3) { x = 1; } } else { x = 2; } u32 y = x;",
        "x is not assigned when a == 1 and b >= 3",
    );
    rejects("u32 x = undefined; u32 y = x;", "x is not assigned");
    // A path that leaves does not need to assign.
    ok("void f(bool c) { u32 x = undefined; if (c) { x = 1; } else { return; } u32 y = x; }");
    ok("void f(u8 v) { u32 x = undefined; match (v) { 0 => { x = 1; }, else => { x = 2; }, } u32 y = x; }");
    rejects(
        "void f(u8 v) { u32 x = undefined; match (v) { 0 => { x = 1; }, 1 => { }, else => { x = 2; }, } u32 y = x; }",
        "x is not assigned when v is 1",
    );
    // Loops may run zero times; loop leaves through break only.
    rejects(
        "void f(u32 n) { mut u32 x = undefined; for (u32 i : 0..n) { x = i; } u32 y = x; }",
        "x is not assigned when the loop does not run",
    );
    ok("void f() { mut u32 x = undefined; loop { x = 1; break; } u32 y = x; }");
    ok("void f(bool c) { mut u32 x = undefined; while (true) { if (c) { x = 1; break; } } u32 y = x; }");
    // Structures field by field, arrays not at all.
    ok("struct P { u8 x; u8 y; } P p = undefined; p.x = 1; p.y = 2; P q = p;");
    rejects("struct P { u8 x; u8 y; } P p = undefined; p.x = 1; P q = p;", "is not assigned");
    rejects("struct P { u8 x; u8 y; } P p = undefined; p.x = 1; u8 v = p.y;", "p.y is not assigned");
    ok("struct B { b8[4] data; u8 n; } B b = undefined; b.n = 0; B c = b;");
    ok("b8[4] raw = undefined; b8[4] copy = raw;");
    // The address of a mut local counts as assigning it.
    ok("mut u32 t = undefined; u32* p = &t; u32 v = t;");
}

#[test]
fn pointer_parameters() {
    ok("void get(out u32* v) { *v = 1; } u32 x = undefined; get(&x); u32 y = x;");
    rejects("void get(out u32* v, bool c) { if (c) { *v = 1; } }", "v is not assigned when c is false");
    rejects("void get(out u32* v) { u32 w = *v; *v = 1; }", "v is read before it is assigned");
    rejects("void get(out u32* v, bool c) { if (c) { return; } *v = 1; }", "v is not assigned when c is true");
    // A path that fails does not assign it.
    ok("errors E { bad } void get(out u32* v, bool c) fails E { if (c) { fail E.bad; } *v = 1; }");
    ok("struct P { u8 x; u8 y; } void get(out P* p) { p.x = 1; p.y = 2; }");
    rejects("struct P { u8 x; u8 y; } void get(out P* p) { p.x = 1; }", "p is not assigned");
    // An out parameter passed on is assigned by the callee.
    ok("void inner(out u32* v) { *v = 1; } void outer(out u32* v) { inner(v); }");
    rejects(
        "void bump(inout u32* v) { *v = *v + 1; } mut u32 x = undefined; bump(&x);",
        "x is not assigned, and bump reads it through inout",
    );
    rejects("void read(in u32* v) { *v = 1; }", "v is an in parameter");
    rejects("void read(in u8[] d) { d[0] = 1; }", "d is an in parameter");
    rejects("u32 limit = 1; in u32* q = &limit; *q = 2;", "q only reads");
}

#[test]
fn mutability() {
    rejects("u32 x = 1; x = 2;", "x is not mut");
    ok("mut u32 x = 1; x = 2; x += 1;");
    rejects("u32 x = undefined; x = 1; x = 2;", "x is already assigned");
    rejects("bool c = true; u32 x = undefined; if (c) { x = 1; } x = 2;", "x is already assigned");
    rejects("void f(comptime inout u32* p) { }", "a comptime pointer takes no mode");
    ok("void f(comptime in u32* p) { u32 x = *p; }");
    let again = "the loop can assign x again: declare it mut";
    rejects("u32 x = undefined; loop { x = 1; }", again);
    rejects("u32 x = undefined; for (u32 i : 0..3) { x = i; }", again);
    rejects("u32 x = undefined; for (u32 i : 0..3) { if (i == 1) { x = i; continue; } }", again);
    rejects(
        "void set(out u32* p) { *p = 1; } mut u32 n = 0; u32 x = undefined; while (n < 3) { n += 1; set(&x); }",
        again,
    );
    ok("u32 x = undefined; loop { x = 1; break; }");
    ok("loop { u32 x = undefined; x = 1; }");
    ok("mut u32 x = undefined; loop { x = 1; }");
    ok("mut u32 n = 0; u32 x = undefined; loop { n += 1; if (n == 3) { x = n; break; } }");
    rejects("void f(u32 v) { v = 1; }", "a parameter is immutable");
    rejects("u8[2] a = [1, 2]; for (u8 v : a) { v = 3; }", "v is a loop variable");
    rejects("b8[4] raw = undefined; raw[0] = 0x01;", "raw is not mut");
    rejects("void f(in u8[] d) { d.length = 0; }", "length cannot be written");
    rejects(
        "struct C { u8 n; public void bump(inout C* self) { self.n += 1; } } C c = C { n = 0 }; c.bump();",
        "bump takes inout, and c is not mut",
    );
    rejects(
        "struct C { u8 n; public void bump(inout C* self) { self.n += 1; } } comptime C c = C { n = 0 }; c.bump();",
        "bump takes inout, and c is read-only",
    );
    ok("struct C { u8 n; public void bump(inout C* self) { self.n += 1; } } mut C c = C { n = 0 }; c.bump();");
    rejects(
        "struct C { u8 n; public u8 get(in C* self) { return self.n; } } C c = undefined; u8 v = c.get();",
        "get reads c, which is not assigned",
    );
}

#[test]
fn bodies_end_well() {
    ok("never halt() { loop { } }");
    ok("never stop() { panic(\"stop\"); }");
    rejects("extern stack(8) never reset(); never f(bool c) { if (c) { reset(); } }", "f returns when c is false");
    ok("u8 f(bool c) { if (c) { return 1; } else { return 2; } }");
    rejects("u8 f(bool c) { if (c) { return 1; } }", "f ends without returning a value when c is false");
    ok("enum E { a, b } u8 f(E e) { match (e) { E.a => { return 1; }, E.b => { return 2; }, } }");
    // Code left out may return anywhere.
    ok("u8 f() { ... }");
}

#[test]
fn errors_are_handled() {
    let set = "errors E { a, b } errors F { c } u8 get() fails E { return 1; } u8 other() fails F { return 2; }";
    rejects(&format!("{set} void f() {{ u8 v = get(); }}"), "the error of get is not handled");
    rejects(&format!("{set} void f() {{ u8 v = try get(); }}"), "f does not declare fails");
    ok(&format!("{set} u8 f() fails E {{ return try get(); }}"));
    rejects(&format!("{set} u8 f() fails E {{ return try other(); }}"), "F.c is not in the declared set");
    ok(&format!("{set} u8 f() fails E, F {{ u8 x = try get(); return try other(); }}"));
    ok(&format!("{set} u8 f() fails {{ u8 x = try get(); return try other(); }}"));
    ok(&format!("{set} u8 f() fails E.a {{ return get() catch (e) match (e) {{ E.a => fail e, E.b => 0, }}; }}"));
    // In an arm, the caught error is one of the arm's errors.
    ok(&format!("{set} u8 f() fails E.a {{ return get() catch (e) match (e) {{ E.b => 0, else => fail e, }}; }}"));
    rejects(
        &format!("{set} u8 f() fails E.a {{ return get() catch (e) match (e) {{ E.a => 0, else => fail e, }}; }}"),
        "E.b is not in the declared set",
    );
    rejects(&format!("{set} void f() {{ u8 v = get() catch (e) match (e) {{ E.a => 0, }}; }}"), "E.b is not covered");
    rejects(&format!("{set} void f() {{ u8 v = get() catch (e) {{ }}; }}"), "a catch block leaves the scope");
    ok(&format!("{set} void f() {{ u8 v = get() catch 0; u8 w = get() catch (e) {{ return; }}; }}"));
    rejects(&format!("{set} u8 f() fails E {{ defer try get(); return 0; }}"), "a deferred statement cannot fail");
    // Conversions that may not fit fail; others cannot.
    rejects("u16 w = 300; u8 b = u8.from(w);", "the error is not handled");
    ok("u8 b = 3; u16 w = u16.from(b); i16 s = i16.from(b); u8 back = u8.from(w) catch 0;");
    rejects("enum S : b2 { a = 0b00 } b2 raw = 0b01; S s = S.from(raw);", "the error is not handled");
    ok("enum S : b1 { a = 0b0, b = 0b1 } b1 raw = 0b1; S s = S.from(raw);");
}

#[test]
fn match_covers_every_value() {
    rejects("u8 v = 1; u8 r = match (v) { 0..128 => 0, };", "128.. is not covered");
    rejects("u8 v = 1; u8 r = match (v) { 0..10 => 0, 5..20 => 1, else => 2, };", "5..10 is already covered");
    rejects("u8 v = 1; u8 r = match (v) { 0..10 => 0, 11.. => 1, };", "10 is not covered");
    ok("u8 v = 1; u8 r = match (v) { 0..128 => 0, 128.. => 1, };");
    ok("b2 v = 0b01; u8 r = match (v) { 0b00 => 0, 0b01 => 1, 0b10, 0b11 => 2, };");
    rejects("b2 v = 0b01; u8 r = match (v) { 0b00 => 0, 0b01 => 1, 0b11 => 2, };", "0b10 is not covered");
    rejects(
        "char c = 'a'; bool l = match (c) { 'a'..='z' => true, 'b' => false, else => false, };",
        "'b' is already covered",
    );
    rejects("enum C { r, g, b } C c = C.r; u8 v = match (c) { C.r => 0, C.g => 1, };", "C.b is not covered");
    rejects("enum C { r, g } C c = C.r; u8 v = match (c) { C.r => 0, C.r, C.g => 1, };", "C.r is already covered");
    rejects("bool b = true; u8 v = match (b) { true => 1, };", "false is not covered");
    ok("enum C { r, g } C c = C.r; u8 v = match (c) { C.r => 0, else => 1, };");
}

#[test]
fn assertions_and_formats() {
    rejects(
        "bool next(inout u32* c) { *c += 1; return true; } mut u32 n = 0; assert(next(&n));",
        "next writes through n",
    );
    rejects("u32 count = 42; string(8) s = string(8).format(f\"count = {count}\");", "needs up to 18 bytes");
    ok("u32 count = 42; string(18) s = string(18).format(f\"count = {count}\");");
    rejects(
        "str name = \"x\"; string(32) s = string(32).format(f\"name = {name}\");",
        "the length of name has no bound",
    );
}

/// The types of the parameters after a comptime parameter can use it.
#[test]
fn comptime_parameters_in_types() {
    let pair = "struct Pair(comptime type T) { T a; T b; } void bytes(in Pair(u8)* p) { }";
    // Open, generic code accepts what some argument makes right.
    ok(&format!("{pair} void f(comptime type T, comptime usize N, in Pair(T)[N]* p) {{ bytes(&(*p)[0]); }}"));
    ok(&format!(
        "{pair} void f(comptime type T, in Pair(T)* p) {{ bytes(p); }} Pair(u8) p = Pair(u8) {{ a = 1, b = 2 }}; f(u8, &p);"
    ));
    rejects(
        &format!(
            "{pair} void f(comptime type T, in Pair(T)* p) {{ bytes(p); }} Pair(u16) p = Pair(u16) {{ a = 1, b = 2 }}; f(u16, &p);"
        ),
        "expected in Pair(u8)*, found in Pair(u16)*, needed by f(u16)",
    );
    ok("u8[N] f(comptime usize N) { return [1; N]; } u8[3] a = f(3); comptime u8[2] b = f(2);");
    rejects("u8[N] f(comptime usize N) { return [1; N]; } u8[2] b = f(3);", "expected u8[2], found u8[3]");
    rejects("void f(comptime type T, comptime T n) { } f(u8, 300);", "300 does not fit in u8");
    ok("string(N) f(comptime usize N, u8 x) { return string(N).format(f\"{x}\"); } string(3) a = f(3, 9);");
    rejects(
        "string(N) f(comptime usize N, u8 x) { return string(N).format(f\"{x}\"); } string(2) a = f(2, 9);",
        "needed by f(2)",
    );
    rejects("u32 f(u32[N] v, comptime usize N) { return 1; }", "N is declared after this");
}

/// C has the formats of the target only.
#[test]
fn formats_and_c() {
    rejects("extern stack(8) void f(float(8, 7) x);", "C has no float(8, 7): pass its bits, as a b16");
    rejects("extern stack(8) float(4, 3) f();", "C has no float(4, 3): pass its bits, as a b8");
    ok("extern stack(8) f64 f(f32 x);");
}
