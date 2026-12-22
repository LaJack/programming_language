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

/// A function called on shared data, or a slice of it, uses it for as long
/// as the call lasts, or the slice.
#[test]
fn shared_data_borrowed() {
    let types = "padded struct V { u32[4] s; usize n; str[2] names;
            u32[] all(inout V* self) { return self.s[0..self.n]; } in u32[] seen(in V* self) { return self.s[0..self.n]; }
            void push(inout V* self, u32 x) { self.s[self.n] = x; self.n += 1; } usize length(in V* self) { return self.n; }
            str name(in V* self) { return self.names[0]; } }
        shared V q = V { s = [0; 4], n = 0, names = [\"a\", \"b\"] }; u32 sum(in u32[] x) { return x[0]; } interrupt(1) void tick() { q.push(1); }";
    let main = |code: &str| format!("{types} never main() {{ {code} loop {{ }} }}");
    let rejects = |code: &str, message: &str| rejects(&main(code), message);
    let ok = |code: &str| ok(&main(code));
    ok(
        "critical { q.push(2); usize n = q.length(); for (u32 x : q.seen()) { } in u32[] part = q.s[1..]; u32 s = sum(q.s); }",
    );
    rejects("q.push(2);", "tick can preempt this read-modify-write of q");
    rejects("usize n = q.length();", "tick can write q during this read");
    rejects("u32 s = sum(q.s);", "tick can write q during this read");
    rejects("u32 s = sum(q.s[1..]);", "tick can write q during this read");
    rejects(
        "in u32[] w = undefined; critical { w = q.seen(); }",
        "q is shared, and w lives longer than the critical section, through V.seen",
    );
    rejects("in u32[] w = undefined; critical { w = q.s[..]; }", "q is shared, and w lives longer");
    // Nested: the outer section protects it still.
    ok("critical { mut in u32[] w = q.seen(); critical { w = q.s[..]; } u32 x = w[0]; }");
    // A pointer held in shared data points to static memory, not into it.
    ok("str s = undefined; critical { s = q.name(); }");
    // Through a shared pointer, the variable is not known.
    let through = |code: &str| format!("{types} void f(inout shared V* p) {{ {code} }} never main() {{ loop {{ }} }}");
    self::ok(&through("critical { p.push(1); } shared u32* first = &p.s[0]; u32 x = *first;"));
    self::rejects(&through("p.push(1);"), "a read-modify-write through a shared pointer needs critical");
    self::rejects(&through("usize n = p.length();"), "a read of several accesses through a shared pointer");
    self::rejects(
        &through("in u32[] w = undefined; critical { w = p.seen(); }"),
        "what a shared pointer points to is shared, and w lives longer than the critical section",
    );
    // Neither returned nor kept, even where no critical section is needed.
    self::rejects(
        &format!("{types} in u32[] view() {{ return q.seen(); }} never main() {{ loop {{ }} }}"),
        "the result points into q, which is shared, through V.seen",
    );
    self::rejects(
        &format!(
            "{types} mut in u32[] kept = [1]; interrupt(1) void other() {{ kept = q.seen(); }} never main() {{ loop {{ }} }}"
        ),
        "q is shared: an ordinary pointer into it cannot be kept",
    );
}

/// What a pointer held in a structure points to, not the structure.
#[test]
fn pointers_held() {
    let types = "struct S { in u32* p; } in u32* held(in S* s) { return s.p; } u32 g = 1; mut in u32* kept = &g;
        void keep(in S* s) { kept = s.p; } in S* same(in S* s) { return s; }";
    let program = |code: &str| format!("{types} {code} never main() {{ loop {{ }} }}");
    ok(&program("in u32* f() { S s = S { p = &g }; return held(&s); }"));
    ok(&program("in u32* f() { S s = S { p = &g }; in S* t = &s; return t.p; }"));
    ok(&program("void f() { S s = S { p = &g }; keep(&s); }"));
    rejects(&program("in u32* f() { u32 x = 1; S s = S { p = &x }; return held(&s); }"), "the result points into x");
    rejects(&program("in u32* f() { u32 x = 1; S s = S { p = &x }; return same(&s).p; }"), "x ends with f");
    rejects(&program("void f() { u32 x = 1; S s = S { p = &x }; keep(&s); }"), "x would be stored in kept, a global");
    rejects(&program("in S* f() { S s = S { p = &g }; return same(&s); }"), "the result points into s");
}

/// A store through a pointer held behind a parameter reaches what the
/// caller's structure points to.
#[test]
fn stores_through_held_pointers() {
    let types = "struct Deep { in u32* p; } struct H { Deep* inner; } struct Top { H* h; } u32 g = 1;
        void set(in H* h, in u32* v) { h.inner.p = v; } void set2(in Top* t, in u32* v) { set(t.h, v); }
        struct Node { Node* next; in u32* p; }
        void last(in Node* n, in u32* v) { mut in Node* at = n; for (u32 i : 0..9) { at = at.next; } Node* to = at.next; to.p = v; }";
    let start = "mut Deep deep = Deep { p = &g }; mut H h = H { inner = &deep }; Top top = Top { h = &h };";
    let program = |code: &str| format!("{types} void f() {{ {start} {code} }} never main() {{ loop {{ }} }}");
    ok(&program("u32 x = 1; set(&h, &x); set2(&top, &x); h.inner.p = &x;"));
    rejects(&program("{ u32 x = 1; set(&h, &x); }"), "x ends with this block, and deep lives longer, through set");
    rejects(&program("{ u32 x = 1; set2(&top, &x); }"), "deep lives longer, through set2, set");
    rejects(&program("{ u32 x = 1; h.inner.p = &x; }"), "x ends with this block, and deep lives longer");
    // Any number of pointers away.
    let nodes = "mut Node a = Node { next = undefined, p = &g }; a.next = &a; Node b = Node { next = &a, p = &g };";
    ok(&program(&format!("{nodes} u32 x = 1; last(&b, &x);")));
    rejects(&program(&format!("{nodes} {{ u32 x = 1; last(&b, &x); }}")), "x ends with this block, and a lives longer");
}

/// An `out` parameter does not take shared data for its own.
#[test]
fn shared_data_assigned_by_a_call() {
    let program = |mode: &str| {
        format!(
            "shared u32 s = 1; void put({mode} u32* x) {{ *x = 1; }} void f() {{ put(&s); }} never main() {{ loop {{ }} }}"
        )
    };
    ok(&program("out shared"));
    rejects(&program("out"), "expected out u32*, found shared u32*");
}

/// A pointer that may be to static memory, or to a local.
#[test]
fn stores_that_may_be_static() {
    let types = "struct Deep { in u32* p; } struct H { Deep* inner; in u32* n; } struct Top { H* h; } u32 zero = 0;
        mut Deep gd = Deep { p = &zero }; mut H gh = H { inner = &gd, n = &zero }; comptime Deep* fixed = Deep*.from(0x1000);
        void set(in Top* t, in u32* v) { t.h.inner.p = v; } H* pick(bool c, inout H* a) { if (c) { return &gh; } return a; }
        void keep(in u32* v) { fixed.p = v; }";
    let start = "u32 x = 1; mut Deep ld = Deep { p = &zero }; mut H lh = H { inner = &ld, n = &zero }; mut Top t = Top { h = &lh };";
    let program = |code: &str| format!("{types} void f(bool c) {{ {start} {code} }} never main() {{ loop {{ }} }}");
    ok(&program("t.h.inner.p = &x; set(&t, &x); lh.inner.p = &x; keep(&zero);"));
    ok(&program("if (c) { t.h = &gh; } t.h.inner.p = &zero; set(&t, &zero);"));
    let stored = "x would be stored in static memory";
    rejects(&program("if (c) { t.h = &gh; } t.h.inner.p = &x;"), stored);
    rejects(&program("if (c) { t.h = &gh; } set(&t, &x);"), "x would be stored in static memory, through set");
    rejects(&program("pick(c, &lh).inner.p = &x;"), stored);
    rejects(&program("mut Deep* d = &ld; if (c) { d = fixed; } d.p = &x;"), stored);
    rejects(&program("keep(&x);"), "x would be stored in static memory, through keep");
}

/// A value without a name, such as what a call returns, lives as long as
/// a local declared there.
#[test]
fn values_without_a_name() {
    let types = "struct W { u32 v; in u32* p(in W* w) { return &w.v; } } W make(u32 v) { return W { v = v }; }
        u32[2] pair(u32 x) { return [x, x]; } u32 sum(in u32[] s) { return s[0]; } mut str kept = \"\";";
    let program = |code: &str| format!("{types} {code} never main() {{ loop {{ }} }}");
    let ends = "a value without a name ends with f, and the pointer returned outlives it";
    ok(&program(
        "void f(u32 x) { str s = string(10).format(f\"{x}\").text(); in u32* p = make(x).p(); in u32[] t = pair(x); }",
    ));
    ok(&program("u32 f(u32 x) { return *make(x).p() + sum(pair(x)) + sum([x, x]) + make(x).v; }"));
    ok(&program("in u32[] f() { return [1, 2]; }"));
    ok(&program("void f(u32 x) { str s = if (x == 0) \"no\" else string(10).format(f\"{x}\").text(); }"));
    rejects(&program("str f(u32 x) { return string(10).format(f\"{x}\").text(); }"), ends);
    rejects(&program("in u32[] f(u32 x) { return pair(x); }"), ends);
    rejects(&program("in u32[] f(u32 x) { return pair(x)[1..]; }"), ends);
    rejects(&program("in u32[] f(u32 x) { return [x, 1]; }"), ends);
    rejects(&program("in u32* f() { return make(1).p(); }"), "the result points into a value without a name");
    rejects(
        &program("void f(u32 x) { kept = string(10).format(f\"{x}\").text(); }"),
        "a value without a name would be stored in kept, a global",
    );
    rejects(
        &program("void f() { mut str last = \"\"; for (u32 i : 0..3) { last = string(10).format(f\"{i}\").text(); } }"),
        "a value without a name ends with each iteration, and last lives longer",
    );
}

/// A condition's side effects count through the functions it calls.
#[test]
fn conditions_through_calls() {
    let with = |body: &str, condition: &str| {
        format!(
            "struct Uart {{ b8 status; b8 data; }} \
             comptime volatile Uart* uart = volatile Uart*.from(0x1000); \
             mut u32 count = 0; shared u32 flags = 0; \
             extern stack(64) u32 hal(); \
             void add(inout u32* n) {{ *n += 1; }} \
             {body} \
             void f() {{ assert({condition}); }}"
        )
    };
    rejects(
        &with("bool up() { count += 1; return true; }", "up()"),
        "up writes count: a condition has no side effects",
    );
    rejects(
        &with("bool up() { add(&count); return true; } bool two() { return up(); }", "count == 0 || two()"),
        "two calls up, which writes count",
    );
    rejects(&with("bool ready() { return uart.status == 0x01; }", "ready()"), "ready reads or writes a register");
    rejects(&with("bool clear() { uart.data = 0x00; return true; }", "clear()"), "clear reads or writes a register");
    rejects(&with("bool ask() { return hal() == 1; }", "ask()"), "ask calls hal, which is an external function");
    rejects(&with("bool any() { return std.atomic.swap(&flags, 1) == 0; }", "any()"), "any writes flags");
    rejects(
        &with("bool wait() { std.arch.wait_for_interrupt(); return true; }", "wait()"),
        "wait runs wait_for_interrupt",
    );
    // What changes only its own locals, reads, or stops the program.
    ok(&with("bool own() { mut u32 n = 0; add(&n); n += count; return n < 9; }", "own()"));
    ok(&with("bool sure(u32 n) { assert(n < 5); if (n == 4) { panic(\"four\"); } return true; }", "sure(count)"));
    ok(&with("bool any() { return std.atomic.load(&flags) == 0; }", "any()"));
}
