//! The whole-program analyses (milestone 7): recursion, data shared between
//! contexts, what runs before `main`, pointer lifetimes, and the call graph
//! through C. Code that must be accepted matters as much as errors.

use jackc::parser::{Mode, parse};
use jackc::sema::{ModuleInput, check_program};

fn errors(text: &str) -> Vec<String> {
    let mut diags = Vec::new();
    let ast = parse(text, 0, text.len(), Mode::Module, &mut diags);
    check_program(vec![ModuleInput { name: "main".into(), ast, snippet: false }], &mut diags);
    diags.into_iter().map(|d| d.message).collect()
}

fn ok(text: &str) {
    let errors = errors(text);
    assert!(errors.is_empty(), "unexpected errors in {text:?}: {errors:?}");
}

/// The program has exactly this error.
fn rejects(text: &str, message: &str) {
    let errors = errors(text);
    assert!(errors.len() == 1 && errors[0].contains(message), "expected only {message:?} in {text:?}, got {errors:?}");
}

#[test]
fn recursion() {
    let main = "never main() { u32 x = f(3); loop { } }";
    rejects(&format!("u32 f(u32 n) {{ if (n == 0) {{ return 0; }} return f(n - 1); }} {main}"), "f calls itself, and");
    rejects(
        &format!(
            "u32 f(u32 n) {{ return g(n); }} u32 g(u32 n) {{ return h(n); }} \
             u32 h(u32 n) {{ if (n == 0) {{ return 0; }} return f(n - 1); }} {main}"
        ),
        "f calls itself through g, h, and",
    );
    // Only comptime code reaches the cycle.
    ok("u32 f(u32 n) { if (n == 0) { return 0; } return f(n - 1); } comptime u32 x = f(3); never main() { loop { } }");
    // The branch not taken is not called; a specialization is another function.
    ok("u32 f(comptime u32 n) { comptime if (n == 0) { return 0; } else { return f(n - 1) + 1; } } \
        never main() { u32 x = f(3); loop { } }");
    // A method, and a cycle through C.
    rejects(
        "struct S { u32 n; public void run(inout S* self) { self.run(); } } \
         never main() { mut S s = S { n = 0 }; s.run(); loop { } }",
        "S.run calls itself, and",
    );
    rejects(
        "extern stack(8) calls(back) void c_run(); export(\"back\") void back() { c_run(); } never main() { c_run(); loop { } }",
        "calls itself through",
    );
}

#[test]
fn unshared_data() {
    let tick = "interrupt(1) void tick() { n += 1; }";
    rejects(&format!("mut u32 n = 0; {tick} never main() {{ u32 x = n; loop {{ }} }}"), "n is used by main and tick");
    ok(&format!("mut u32 n = 0; {tick} never main() {{ loop {{ }} }}"));
    ok("u32 n = 3; mut u32 m = 0; interrupt(1) void tick() { m = n; } never main() { u32 x = n; loop { } }");
    // Through calls, methods and pointers.
    rejects(
        &format!("mut u32 n = 0; void set(out u32* p) {{ *p = 1; }} {tick} never main() {{ set(&n); loop {{ }} }}"),
        "n is used by main and tick",
    );
    rejects(
        "struct C { u32 n; public void bump(inout C* self) { self.n += 1; } } mut C c = C { n = 0 }; \
         interrupt(1) void tick() { c.bump(); } void run() { c.bump(); } never main() { run(); loop { } }",
        "c is used by main and tick",
    );
    // critical does not replace shared, and two handlers are two contexts.
    rejects(
        &format!("mut u32 n = 0; {tick} never main() {{ critical {{ n = 0; }} loop {{ }} }}"),
        "n is used by main and tick",
    );
    rejects(
        &format!("mut u32 n = 0; {tick} interrupt(1) void tock() {{ n = 0; }} never main() {{ loop {{ }} }}"),
        "n is used by tick and tock",
    );
}

#[test]
fn shared_data() {
    let tick = "shared u32 n = 0; interrupt(1) void tick() { n += 1; }";
    ok(&format!("{tick} never main() {{ while (n < 3) {{ }} n = 0; critical {{ n += 1; }} loop {{ }} }}"));
    rejects(&format!("{tick} never main() {{ n += 1; loop {{ }} }}"), "tick can preempt this read-modify-write of n");
    // Critical sections cover what they call; a call outside does not.
    let bump = "void bump() { n += 1; }";
    ok(&format!("{tick} {bump} never main() {{ critical {{ bump(); }} loop {{ }} }}"));
    rejects(&format!("{tick} {bump} never main() {{ critical {{ bump(); }} bump(); loop {{ }} }}"), "tick can preempt");
    // Priorities: an equal one never preempts, a higher one does.
    let shared = "shared u32 n = 0; interrupt(2) void high() { n += 1; }";
    ok(&format!("{shared} interrupt(2) void other() {{ n += 1; }} never main() {{ loop {{ }} }}"));
    rejects(
        &format!("{shared} interrupt(1) void low() {{ n += 1; }} never main() {{ loop {{ }} }}"),
        "high can preempt",
    );
    // A u64 takes two accesses on a 32-bit target, a structure several; a
    // register-like structure one.
    rejects(
        "shared u64 n = 0; interrupt(1) void tick() { n = 1; } never main() { u64 x = n; loop { } }",
        "tick can write n during this read",
    );
    rejects(
        "shared u64 n = 0; interrupt(1) void tick() { u64 x = n; } never main() { n = 1; loop { } }",
        "tick can use n during this write",
    );
    ok("struct R : b32 { b16 a; b16 b; } shared R r = R { a = 0x0, b = 0x0 }; \
        interrupt(1) void tick() { r = R { a = 0x1, b = 0x1 }; } never main() { R x = r; loop { } }");
    // Nobody writes it: reading it whole is fine.
    ok("shared u64 n = 0; interrupt(1) void tick() { u64 x = n; } never main() { u64 x = n; loop { } }");
    // Bits inside a byte are written by reading the byte.
    rejects(
        "struct F { bool a; bool b; b6; } shared F f = F { a = false, b = false }; \
         interrupt(1) void tick() { f.a = true; } never main() { f.b = true; loop { } }",
        "tick can preempt this read-modify-write of f",
    );
    // critical does not mask an unmaskable handler.
    rejects(
        "shared u64 n = 0; interrupt(unmaskable) void nmi() { n = 1; } \
         never main() { critical { u64 x = n; } loop { } }",
        "nmi is unmaskable and writes n",
    );
    // What is not aligned takes several accesses, whatever its size.
    let packed =
        "align(1) struct R { u8 tag; u32 word; } shared R r = R { tag = 0, word = 0 }; interrupt(1) void tick()";
    rejects(
        &format!("{packed} {{ r.word = 1; }} never main() {{ u32 x = r.word; loop {{ }} }}"),
        "tick can write r during this read",
    );
    ok(&format!("{packed} {{ r.tag = 1; }} never main() {{ u8 x = r.tag; loop {{ }} }}"));
    // Through a shared pointer, the variable is not known.
    rejects(
        "void bump(inout shared u32* p) { *p += 1; } never main() { loop { } }",
        "through a shared pointer needs critical",
    );
    ok("void bump(inout shared u32* p) { critical { *p += 1; } } never main() { loop { } }");
}

#[test]
fn lifetimes() {
    let main = "never main() { loop { } }";
    let good = |text: &str| ok(&format!("{text} {main}"));
    let bad = |text: &str, message: &str| rejects(&format!("{text} {main}"), message);
    bad("in u32* f() { u32 x = 1; in u32* p = &x; return p; }", "x ends with f");
    bad("in u32* f(u32 x) { return &x; }", "x ends with f");
    good("in u32* f(in u32* p) { return p; }");
    good("u32 g = 1; in u32* f() { return &g; }");
    good("str f() { return \"text\"; } u32* h() { return u32*.from(0x2000_0000); }");
    // Values that hold a pointer, and values that do not.
    bad("struct H { in u32* p; } H f() { u32 x = 1; return H { p = &x }; }", "x ends with f");
    bad("Optional(in u32*) f() { u32 x = 1; return Optional(in u32*).some(&x); }", "x ends with f");
    good("struct P { u32 a; } u32 f() { P p = P { a = 1 }; in P* q = &p; return q.a; }");
    // Through calls, and through the branches of an expression.
    bad(
        "in u32* same(in u32* p) { return p; } in u32* f() { u32 x = 1; return same(&x); }",
        "the result points into x, a local of f, through same",
    );
    bad("u32 g = 1; in u32* f(bool c) { u32 x = 1; return if (c) &g else &x; }", "x ends with f");
    // A chain of two functions ends in a global.
    bad(
        "mut in u32* g = &c; u32 c = 1; void a(in u32* p) { g = p; } void b(in u32* q) { a(q); } \
         void f() { u32 x = 1; b(&x); }",
        "x would be stored in g, a global, through b, a",
    );
    // A later assignment comes back with the loop.
    bad(
        "u32 c = 1; mut in u32* g = &c; void f() { u32 x = 1; mut in u32* p = &c; \
         for (u32 i : 0..2) { g = p; p = &x; } }",
        "x would be stored in g, a global",
    );
    // Through a parameter, into memory the function does not know.
    bad(
        "struct H { in u32* p; } void f(inout H* h) { u32 x = 1; h.p = &x; }",
        "x would be stored through h, which outlives f",
    );
    good("struct H { in u32* p; } void f(inout H* h, in u32* v) { h.p = v; }");
    // Slices of locals, strings, and match bindings.
    bad("in u8[] f() { u8[4] a = [0; 4]; in u8[] s = a; return s[1..]; }", "a ends with f");
    bad(
        "union U { void none; u32 n; } in u32* f() { U u = U.n(1); return match (u) { U.n(in u32* p) => p, U.none => panic(\"\"), }; }",
        "u ends with f",
    );
    good("u32 sum(in u32[] s) { mut u32 t = 0; for (in u32* p : s) { t += *p; } return t; }");
}

#[test]
fn through_c() {
    let main = "never main() { loop { } }";
    let keeps = "extern stack(8) keeps(buffer) void dma(out u8* buffer);";
    ok(&format!("{keeps} mut u8 g = 0; void f() {{ dma(&g); }} {main}"));
    rejects(&format!("{keeps} void f() {{ mut u8 x = 0; dma(&x); }} {main}"), "dma keeps buffer, and x ends with f");
    rejects(
        &format!("{keeps} void start(out u8* b) {{ dma(b); }} void f() {{ mut u8 x = 0; start(&x); }} {main}"),
        "dma keeps buffer, and x ends with f, through start",
    );
    rejects(&format!("extern stack(8) keeps(b) void dma(out u8* buffer); {main}"), "dma has no parameter b");
    rejects(&format!("export(\"f\") void f() {{ }} {main}"), "no external function calls f");
    // A callback runs in the context that calls C.
    rejects(
        "mut u32 n = 0; extern stack(8) calls(done) void irq(); export(\"done\") void done() { n += 1; } \
         interrupt(1) void handler() { irq(); } never main() { u32 x = n; loop { } }",
        "n is used by main and handler",
    );
}

#[test]
fn before_main() {
    let main = "never main() { loop { } }";
    ok(&format!("u32 limit = 3; void early_init() {{ u32 x = limit; }} {main}"));
    rejects(&format!("mut u32 n = 0; void early_init() {{ n = 1; }} {main}"), "n is not initialized before main");
    rejects(
        &format!("mut u32 n = 0; void set() {{ n = 1; }} void early_init() {{ set(); }} {main}"),
        "n is not initialized before main, through set",
    );
    let map = |code: &str| {
        format!(
            "comptime std.layout.Memory memory = std.layout.Memory {{ regions = [ \
             std.layout.Region {{ name = \"flash\", origin = 0x0800_0000, size = 1024, kind = std.layout.RegionKind.read_only }}, \
             std.layout.Region {{ name = \"ram\", origin = 0x2000_0000, size = 1024, kind = std.layout.RegionKind.read_write }} ], \
             code = \"flash\", data = \"ram\", stack = \"ram\", sections = [] }}; {code} {main}"
        )
    };
    rejects(&map("region(\"sram3\") mut u32 n = 0;"), "the memory map has no region sram3");
    ok(&map("region(\"flash\") void f() { } void early_init() { f(); }"));
    rejects(&map("region(\"ram\") void f() { } void early_init() { f(); }"), "f is placed in RAM");
}
