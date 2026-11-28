"""Differential stage-0/bootstrap checking contracts.

Each case pairs a single-file program with stage 0's static verdict and the
bootstrap `--check-types` contract. Stage 0 is the oracle for language rules;
the bootstrap contract states how far its checker is expected to go:

- `Reject(code)`: the rule belongs to the bootstrap checker (types or definite
  assignment), so status 1 with `code`.
- `Check(pending)`: no diagnostics; status 0, or 3 with exactly these deferral
  reasons. When stage 0 rejects such a program, `later_pass` names the
  stage-0 pass that owns the rule (for example comptime
  execution), which the bootstrap checker deliberately does not perform.

`gap` marks a known bootstrap defect: its bootstrap test is a strict expected
failure, so fixing the defect fails the suite until the marker is removed.
`decision` marks a disagreement that needs a language decision before either
implementation is changed; its bootstrap test is skipped with that reason.
`divergence` documents an intended difference from stage 0, such as a resource
bound stage 0 lacks; its bootstrap contract is enforced like any other.
Stage-0 verdicts are always enforced, including for gaps and decisions.

New candidates come from `python -m tests.survey_bootstrap_differential`.
"""

from dataclasses import dataclass


@dataclass(frozen=True)
class Reject:
    code: str


@dataclass(frozen=True)
class Check:
    # None leaves deferrals unspecified; only allowed while a gap is open.
    pending: tuple[str, ...] | None = ()


@dataclass(frozen=True)
class DifferentialCase:
    name: str
    source: str
    stage0: str | None
    bootstrap: Reject | Check
    later_pass: str | None = None
    gap: str | None = None
    decision: str | None = None
    divergence: str | None = None


COMPTIME_EXECUTION = "comptime execution (stage-0 compile-time pass)"

FWRITE = ('extern "c" type FILE; extern "c" &inout FILE stdout; '
          'extern "c" usize fwrite(&in c_void data, usize size, usize count, '
          '&inout FILE stream); ')


HANDLER_ERRORS = ("struct A {} struct B {} void fa() raises A { raise A {}; } "
                  "void fb() raises B { raise B {}; } ")


ERROR_SETS = (HANDLER_ERRORS + "struct C {} errors S { A, B } errors T { S, C } ")


CATCH_ERRORS = ("struct A { i32 code; } struct B {} "
                "i32 fv(i32 v) raises A { if (v > 0) { raise A { code = v }; } return 5; } "
                "i32 fab(i32 v) raises A, B { if (v > 5) { raise B { }; } return fv(v); } ")


def nested_box(depth: int) -> str:
    text = "i32"
    for _ in range(depth):
        text = f"Box({text})"
    return ("struct Box(comptime type T) { *in T value; }\n"
            f"void f(&in {text} value) {{ }}\n")


CASES = (
    # Agreement anchors: both implementations own and enforce these rules.
    DifferentialCase(
        "bitwise_operands_must_match",
        "u8 a = u8(1); u16 b = u16(2); u16 c = a | b;",
        "requires operands of the same integer type", Reject("type.invalid-operator")),
    DifferentialCase(
        "call_arity",
        "i32 add(i32 left, i32 right) { return left + right; } i32 x = add(1);",
        "expects 2 argument(s), got 1", Reject("type.call-arity")),
    DifferentialCase(
        "write_through_read_only_borrow",
        "struct Packet { i32 header; } void f(&in Packet packet) { packet.header = 1; }",
        "Cannot create &out access through &in borrow", Reject("type.invalid-assignment-target")),
    DifferentialCase(
        "assignment_to_constant",
        "const i32 answer = comptime i32(1); void f() { answer = 2; }",
        "constant", Reject("type.invalid-assignment-target")),

    # Scope boundaries: stage 0 rejects in passes the bootstrap checker leaves to later phases.
    DifferentialCase(
        "overlapping_writable_borrows",
        "i32 value = 1; &inout i32 first = &inout value; "
        "&inout i32 second = &inout value; first = 2;",
        None, Check()),
    DifferentialCase(
        "copied_argument_stays_usable",
        "void consume(i32 value) {} void check(bool first) { "
        "i32 value = 1; if (first) { consume(value); } print(value); }",
        None, Check()),
    DifferentialCase(
        "returned_borrow_of_local",
        "&in i32 dangling() { i32 value = 1; return &in value; }",
        None, Check()),
    DifferentialCase(
        "returned_borrow_of_temporary",
        "i32 make() { return 1; } &in i32 f() { return &in make(); }",
        "borrow of a temporary", Reject("type.temporary-borrow")),
    DifferentialCase(
        "stored_borrow_of_temporary",
        "i32 make() { return 1; } void f() { &in i32 r = &in make(); }",
        "owned temporary", Reject("type.temporary-borrow")),
    DifferentialCase(
        "stored_projection_borrow_of_temporary",
        "struct R { i32[2] v; } R make() { return R { v = [1, 2] }; } "
        "void f() { &in i32[] s = &in make().v[..]; }",
        "owned temporary", Reject("type.temporary-borrow")),
    DifferentialCase(
        "str_field_of_temporary_is_copied",
        'struct R { str text; } R make() { return R { text = "a" }; } '
        "str f() { str s = make().text; return make().text; }",
        None, Check()),
    DifferentialCase(
        "comptime_extern_without_host_binding",
        "comptime extern i32 host_add(i32 left, i32 right); "
        "comptime i32 result = host_add(2, 3);",
        "No comptime extern binding registered", Check(), later_pass=COMPTIME_EXECUTION),

    # Concrete rules: runtime dependencies, comptime/runtime phases, explicit borrows,
    # access, extern ABIs and declaration placement, with accepted neighbours.
    DifferentialCase(
        "borrow_initializer_requires_explicit_borrow",
        "void f() { i32 value = 1; &in i32 borrowed = value; }",
        'Cannot assign value of type "i32" to initializer', Reject("type.incompatible-initializer")),
    DifferentialCase(
        "writable_borrow_of_read_only_borrow",
        "void f(&in i32 value) { &inout i32 writer = &inout value; }",
        "Cannot create a writable borrow from a read-only borrow",
        Reject("type.mutable-borrow-required")),
    DifferentialCase(
        "writable_borrow_of_constant",
        "const i32 answer = comptime i32(1); &inout i32 value = &inout answer;",
        "Cannot create writable borrow of constant", Reject("type.mutable-borrow-required")),
    DifferentialCase(
        "runtime_parameter_as_generic_value_argument",
        "struct Buffer(comptime usize N) { i32[N] items; } void f(usize n) { Buffer(n) b; }",
        'Comptime expression references runtime name "n"', Reject("type.runtime-dependency")),
    DifferentialCase(
        "runtime_parameter_as_array_extent",
        "void f(usize n) { i32[n] values; }",
        "require a compile-time constant size", Reject("type.runtime-dependency")),
    DifferentialCase(
        "runtime_global_in_comptime_initializer",
        "i32 add(i32 left, i32 right) { return left + right; } "
        "i32 runtime; comptime i32 result = add(2, runtime);",
        'Comptime expression references runtime name "runtime"', Reject("type.runtime-dependency")),
    DifferentialCase(
        "runtime_global_in_comptime_block",
        "i32 runtime = 2; comptime { print(runtime); }",
        'Comptime expression references runtime name "runtime"', Reject("type.runtime-dependency")),
    DifferentialCase(
        "runtime_name_in_compound_array_extent",
        "void f(usize n) { i32[n + usize(1)] values; }",
        "require a compile-time constant size", Reject("type.runtime-dependency")),
    DifferentialCase(
        "runtime_name_as_comptime_call_argument",
        "void make(comptime usize N) { } void f(usize n) { make(n); }",
        'Comptime expression references runtime name "n"', Reject("type.runtime-dependency")),
    DifferentialCase(
        "runtime_global_assigned_in_comptime_block",
        "i32 g = 1; comptime { g = 2; }",
        'Comptime assignment targets unknown variable "g"', Reject("type.runtime-dependency")),
    DifferentialCase(
        "comptime_parameter_as_array_extent",
        "void f(comptime usize N) { i32[N] values; } void g() { f(usize(2)); }",
        None, Check(("comptime_value",))),
    DifferentialCase(
        "comptime_local_as_array_extent",
        "void f() { comptime usize n = usize(3); i32[n] values; }",
        None, Check(("comptime_value",))),
    DifferentialCase(
        "local_declared_in_comptime_block",
        "comptime { usize n = usize(3); print(n); }",
        None, Check(("comptime_value",))),
    DifferentialCase(
        "constant_in_comptime_initializer",
        "const i32 answer = comptime i32(42); comptime i32 next = answer + 1;",
        None, Check()),
    DifferentialCase(
        "constant_as_generic_value_argument",
        "struct Box(comptime i32 N) { i32 v; } const i32 answer = comptime i32(42); Box(answer) b = Box(answer) { v = 0 };",
        None, Check(("comptime_value",))),
    DifferentialCase(
        "comptime_extern_called_at_runtime",
        "comptime extern i32 host_add(i32 left, i32 right); i32 y = host_add(2, 3);",
        "cannot be called at runtime", Reject("type.comptime-only-call")),
    DifferentialCase(
        "runtime_extern_called_at_comptime",
        "extern i32 host_add(i32 left, i32 right); comptime i32 result = host_add(2, 3);",
        "cannot be called at comptime", Reject("type.runtime-only-call")),
    DifferentialCase(
        "comptime_struct_as_runtime_value",
        "struct Point { i32 x; } comptime Point point = Point { x = 1 }; Point runtime = point;",
        "as a runtime value", Reject("type.comptime-value-at-runtime")),
    DifferentialCase(
        "unmarked_assignment_to_comptime_variable",
        "comptime i32 offset; offset = 2;",
        "must be marked comptime", Reject("type.unmarked-comptime-assignment")),
    DifferentialCase(
        "extern_variable_requires_abi",
        "extern i32 value;",
        "must declare an ABI", Reject("type.invalid-abi")),
    DifferentialCase(
        "function_declared_in_block",
        "{ void nested() { } }",
        "Module-level declarations are not allowed in lexical blocks",
        Reject("resolve.nested-declaration")),
    DifferentialCase(
        "struct_declared_in_block",
        "{ struct Nested { } }",
        "Module-level declarations are not allowed in lexical blocks",
        Reject("resolve.nested-declaration")),

    DifferentialCase(
        "comptime_scalar_read_at_runtime",
        "comptime i32 n = 3; i32 y = n;", None, Check()),
    DifferentialCase(
        "comptime_struct_field_read_at_runtime",
        "struct P { i32 x; } comptime P p = P { x = 1 }; i32 y = p.x;", None, Check()),
    DifferentialCase(
        "comptime_array_element_read_at_runtime",
        "comptime i32[2] a = [1, 2]; i32 y = a[0];", None, Check()),
    # Comptime storage starts unassigned and comptime reports a read as it runs (D14).
    DifferentialCase(
        "comptime_unassigned_read",
        "comptime i32 g; i32 y = g;",
        "because it is uninitialized", Check(), later_pass=COMPTIME_EXECUTION),
    DifferentialCase(
        "comptime_union_value_at_runtime",
        "union U { a; b; } comptime U u = U.a; U v = u;", None, Check()),
    DifferentialCase(
        "marked_assignment_to_comptime_variable",
        "comptime i32 offset; comptime offset = 2;", None, Check(("comptime_value",))),
    DifferentialCase(
        "comptime_struct_passed_to_runtime_call",
        "struct P { i32 x; } comptime P p = P { x = 1 }; void show(&in P q) { } show(p);",
        "cannot receive a comptime st", Reject("type.comptime-value-at-runtime")),
    DifferentialCase(
        "comptime_struct_as_generic_value_argument",
        "struct P { i32 x; } struct D(comptime P cfg) { i32 v; } comptime P p = P { x = 1 }; D(p) d = D(p) { v = 0 };",
        None, Check(("comptime_value",))),
    DifferentialCase(
        "comptime_struct_for_comptime_parameter",
        "struct P { i32 x; } void configure(comptime P cfg) { } comptime P p = P { x = 1 }; configure(p);",
        None, Check()),
    DifferentialCase(
        "comptime_struct_for_runtime_parameter",
        "struct P { i32 x; } void configure(comptime P cfg, &in P other) { } "
        "comptime P p = P { x = 1 }; configure(p, p);",
        "cannot rec", Reject("type.comptime-value-at-runtime")),
    DifferentialCase(
        "constant_declared_in_function",
        "void f() { const i32 x = comptime i32(1); }",
        "Const declarations must be top-level", Reject("resolve.nested-declaration")),
    DifferentialCase(
        "assignment_through_writable_borrow_from_read_borrow",
        "struct P { i32 v; } void f(&inout P a, &in P b) { a = b; }", None, Check()),
    DifferentialCase(
        "assignment_through_writable_borrow_of_generic_struct",
        "struct W(comptime usize N) { i32 v; } void f(&inout W(3) a, &in W(3) b) { a = b; }",
        None, Check()),
    DifferentialCase(
        "assignment_between_different_generic_arguments",
        "struct W(comptime usize N) { i32 v; } void f(&in W(4) b) { W(3) a = b; }",
        "Cannot assign value of type", Reject("type.incompatible-initializer")),
    DifferentialCase(
        "writable_borrow_of_writable_borrow",
        "void f(&inout i32 p) { &inout i32 w = &inout p; }", None, Check()),
    DifferentialCase(
        "implicit_borrow_to_inout_c_void_parameter",
        'extern "c" void fill(&inout c_void d); u8[2] m = [0; 2]; fill(m);', None, Check()),

    DifferentialCase(
        "entry_point_signature",
        "void main() { }",
        'Program entry point must have signature', Reject("type.invalid-entry-point")),
    DifferentialCase(
        "entry_point_with_explicit_raises",
        "struct Fault { } i32 main(&in str[] arguments) raises Fault { return 0; }",
        'Program entry point must have signature', Reject("type.invalid-entry-point")),
    DifferentialCase(
        "entry_point_with_runtime_statement",
        "{} i32 main(&in str[] arguments) { return 0; }",
        "A typed main cannot coexist with runtime top-level statements",
        Reject("type.entry-runtime-statement")),
    DifferentialCase(
        "entry_point_with_inferred_raises",
        "i32 main(&in str[] arguments) raises { return 0; }",
        None, Check(("inferred_errors",))),
    DifferentialCase(
        "entry_point_with_global",
        "i32 g = 1; i32 main(&in str[] arguments) { return g; }", None, Check()),
    DifferentialCase(
        "entry_point_with_comptime_block",
        "comptime { print(1); } i32 main(&in str[] arguments) { return 0; }",
        None, Check(("comptime_value",))),
    DifferentialCase(
        "legacy_top_level_program",
        "print(1);", None, Check()),

    # Interface obligations: conformance and constraint satisfaction are deferred.
    DifferentialCase(
        "generic_constraint_satisfaction",
        "interface Sized { usize size(&in self); } struct Message { } "
        "void inspect(comptime type T: Sized, &in T value) { } "
        "Message value = Message { }; inspect(Message, value);",
        'does not implement "Sized"', Check(("interface_obligation",))),
    DifferentialCase(
        "implementation_conformance",
        "interface Sized { usize size(&in self); } struct Message { } "
        "Message implements Sized { }",
        'is missing method "size"', Check(("interface_obligation",))),

    DifferentialCase(
        "constrained_type_application",
        "interface Sized { usize size(&in self); } struct M { } "
        "struct Box(comptime type T: Sized) { usize n; } Box(M) b = Box(M) { n = usize(0) };",
        'does not implement "Sized"', Check(("interface_obligation",))),
    DifferentialCase(
        "conforming_constrained_type_application",
        "interface Sized { usize size(&in self); } struct M { } "
        "M implements Sized { usize size(&in self) { return usize(1); } } "
        "struct Box(comptime type T: Sized) { usize n; } Box(M) b = Box(M) { n = usize(0) };",
        None, Check(("interface_obligation",))),

    # Programs stage 0 accepts that the bootstrap once rejected; parser gaps remain open.
    DifferentialCase(
        "endian_builtin_types",
        "be_i32 big = be_i32(1234); le_i32 little = le_i32(1); b32 raw = b32(little);",
        None, Check()),
    DifferentialCase(
        "comptime_print_of_struct",
        "struct Point { i32 x; } comptime Point point = Point { x = 1 }; comptime print(point);",
        None, Check(("comptime_value",))),
    DifferentialCase(
        "implicit_borrow_to_c_void_parameter",
        FWRITE + "u8[2] message = [0; 2]; usize written = fwrite(message[0], 1, len(message), stdout);",
        None, Check()),
    DifferentialCase(
        "function_named_use",
        "void use(i32 value) { } i32 value = 1; use(value);",
        None, Check()),
    DifferentialCase(
        "statement_starting_with_parenthesis",
        "struct R { i32 x; i32 get(&in self) { return self.x; } } "
        "void f() { R r = R { x = 1 }; (r).get(); }",
        None, Check()),
    DifferentialCase(
        "deeply_nested_type",
        nested_box(130),
        None, Reject("parse.nesting-limit"), divergence=(
            "The bootstrap parser bounds recursion at 128 levels (ParserOptions) and "
            "reports the limit at its source location; stage 0 has no explicit bound.")),

    # Formatted strings: only a constant one is a value.
    DifferentialCase(
        "formatted_string_outside_print",
        'str name = "can0"; str label = f"driver:{name}";',
        "Runtime formatted strings are only supported directly in print statements",
        Reject("type.runtime-formatted-string")),
    DifferentialCase(
        "formatted_string_in_print_operand",
        'void f(str n) { print(f"{n}" == "b"); }',
        "Runtime formatted strings are only supported directly in print statements",
        Reject("type.runtime-formatted-string")),
    DifferentialCase(
        "formatted_string_nested_in_print",
        'void f(str n) { print(f"{f"{n}"}"); }',
        "Runtime formatted strings are only supported directly in print statements",
        Reject("type.runtime-formatted-string")),
    DifferentialCase(
        "formatted_string_under_unary",
        'void f(str n) { i32 c = ~(f"{n}" == "b"); }',
        "Runtime formatted strings are only supported directly in print statements",
        Reject("type.runtime-formatted-string")),
    DifferentialCase(
        "formatted_string_with_runtime_call",
        'i32 g() { return 1; } void f() { str s = f"{g()}"; }',
        "Runtime formatted strings are only supported directly in print statements",
        Reject("type.runtime-formatted-string")),
    DifferentialCase(
        "formatted_string_of_constant",
        'const i32 k = comptime i32(2); void f() { str s = f"{k}"; }',
        "Runtime formatted strings are only supported directly in print statements",
        Reject("type.runtime-formatted-string")),
    DifferentialCase(
        "formatted_string_print_argument",
        'void f(str n) { print(f"{n}"); print((f"{n}")); }', None, Check(())),
    DifferentialCase(
        "formatted_string_of_comptime_values",
        'struct P { i32 x; } comptime P p = P { x = 2 }; comptime i32 k = 2; '
        'void f() { str s = f"{k} {p.x} {1} {-1} {f"a"}"; }',
        None, Check(())),
    DifferentialCase(
        "formatted_string_of_comptime_parameter",
        'void f(comptime i32 k) { str s = f"{k}"; } void g() { f(1); }',
        None, Check()),

    # Constants are compile-time integers in an array extent.
    DifferentialCase(
        "constant_as_array_extent",
        "const usize N = comptime usize(4); void f() { i32[N] values; }",
        None, Check(("comptime_value",))),
    DifferentialCase(
        "constant_as_field_array_extent",
        "const usize N = comptime usize(4); struct S { i32[N] values; }",
        None, Check(("comptime_value",))),
    DifferentialCase(
        "constant_as_repeat_count",
        "const usize N = comptime usize(4); void f() { i32[N] values = [1; N]; }",
        None, Check(("comptime_value",))),
    DifferentialCase(
        "runtime_global_as_array_extent",
        "usize n = 4; void f() { i32[n] values; }",
        "require a compile-time constant size", Reject("type.runtime-dependency")),

    # Explicit integer conversions truncate (D18); a literal that does not fit
    # its declared type is still a type error.
    DifferentialCase(
        "explicit_conversion_truncates_literal",
        "u8 a = u8(300); u32 b = u32(-1); i8 c = i8(200);", None, Check(())),
    DifferentialCase(
        "implicit_literal_out_of_range",
        "u8 a = 300;", "Cannot assign value", Reject("type.literal-out-of-range")),

    # Only conversions that lose no value are implicit, and a literal operand takes
    # the other operand's type (D20).
    DifferentialCase(
        "implicit_widening",
        "void f(i8 a, u8 b, u32 c, usize d, f32 e, i32 g, u16 h) { i64 w = a; i32 x = b; "
        "usize y = c; u64 z = d; f64 v = e; f64 u = g; f32 t = h; }",
        None, Check(())),
    DifferentialCase(
        "implicit_narrowing", "void f(i64 a) { i8 b = a; }",
        "Cannot assign value", Reject("type.incompatible-initializer")),
    DifferentialCase(
        "implicit_sign_change", "void f(i32 a) { u32 b = a; }",
        "Cannot assign value", Reject("type.incompatible-initializer")),
    DifferentialCase(
        "implicit_usize_from_u64", "void f(u64 a) { usize b = a; }",
        "Cannot assign value", Reject("type.incompatible-initializer")),
    DifferentialCase(
        "implicit_inexact_float", "void f(i32 a) { f32 b = a; }",
        "Cannot assign value", Reject("type.incompatible-initializer")),
    DifferentialCase(
        "implicit_narrowing_argument", "void g(u8 x) { } void f(i64 a) { g(a); }",
        "to parameter", Reject("type.incompatible-argument")),
    DifferentialCase(
        "explicit_narrowing", "void f(i64 a, i32 b, f64 c) { i8 x = i8(a); u32 y = u32(b); f32 z = f32(c); }",
        None, Check(())),
    DifferentialCase(
        "literal_operands_take_the_other_type",
        "void f(i64 a, usize i, f32 x, u64 m) { i64 b = a + 1; bool c = a < -1; i64 d = 2 * a; "
        "usize j = i + 1; f32 y = x * 2; f32 z = x + 1.5; u64 n = m << 3; }",
        None, Check(())),
    DifferentialCase(
        "literal_operand_out_of_range", "void f(u8 a) { u8 b = a + 300; }",
        "does not fit", Reject("type.literal-out-of-range")),
    DifferentialCase(
        "negative_literal_operand_for_unsigned", "void f(u32 a) { bool b = a == -1; }",
        "does not fit", Reject("type.literal-out-of-range")),
    DifferentialCase(
        "float_literal_with_integer", "void f(i32 a) { i32 b = a + 1.5; }",
        "Cannot combine", Reject("type.invalid-operator")),

    # defer and errdefer (D15): a deferred statement cannot leave its block.
    DifferentialCase(
        "defer_and_errdefer",
        "struct Fault { i32 code; } void step() raises Fault { } "
        "void f() raises Fault { defer print(1); errdefer { print(2); } step(); "
        "defer { try { step(); } catch Fault e { print(e.code); } } }",
        None, Check(())),
    DifferentialCase(
        "defer_is_reserved", "void f() { i32 defer = 1; }",
        "cannot be used as a name", Reject("parse.expected-token")),
    DifferentialCase(
        "defer_return", "void f() { defer return; }",
        "cannot return", Reject("type.return-from-defer")),
    DifferentialCase(
        "defer_escaping_error",
        "struct Fault { i32 code; } void step() raises Fault { } void f() raises Fault { defer step(); }",
        "deferred statement cannot raise", Reject("type.raise-from-defer")),
    DifferentialCase(
        "defer_escaping_raise",
        "struct Fault { i32 code; } void f() raises Fault { defer raise Fault { code = 1 }; }",
        "deferred statement cannot raise", Reject("type.raise-from-defer")),
    DifferentialCase(
        "defer_rethrow",
        "struct Fault { i32 code; } void step() raises Fault { } "
        "void f() raises Fault { try { step(); } catch Fault e { defer rethrow; } }",
        "rethrow outside of a catch block", Reject("type.rethrow-outside-catch")),
    DifferentialCase(
        "defer_assigns_outer_unassigned",
        "void f() { i32 x; defer x = 1; print(x); }",
        "cannot assign a variable declared outside it", Reject("assignment.deferred-write")),

    # A null refinement lasts until its place, or a place containing it, may change.
    DifferentialCase(
        "refinement_survives_sibling_write",
        "struct S { ?*inout u8 p; usize n; void g(&inout self) { unsafe { "
        "if (self.p != null) { self.n = 1; *inout u8 q = self.p.offset(1); } } } }",
        None, Check(())),
    DifferentialCase(
        "refinement_ends_at_assignment",
        "void g(?*inout u8 p) { unsafe { if (p != null) { p = null; *inout u8 q = p.offset(1); } } }",
        "non-null raw pointer", Reject("type.nullable-pointer")),
    DifferentialCase(
        "refinement_ends_at_field_assignment",
        "struct S { ?*inout u8 p; void g(&inout self) { unsafe { "
        "if (self.p != null) { self.p = null; *inout u8 q = self.p.offset(1); } } } }",
        "non-null raw pointer", Reject("type.nullable-pointer")),
    DifferentialCase(
        "refinement_ends_at_mutating_receiver",
        "struct S { ?*inout u8 p; void reset(&inout self) { self.p = null; } void g(&inout self) { "
        "unsafe { if (self.p != null) { self.reset(); *inout u8 q = self.p.offset(1); } } } }",
        "non-null raw pointer", Reject("type.nullable-pointer")),
    DifferentialCase(
        "refinement_survives_pointer_intrinsic",
        "void w(*inout u8 c) { } void f(?*inout u8 chunk) { unsafe { "
        "if (chunk != null) { *inout u8 o = chunk.offset(1); w(chunk); } } }",
        None, Check(())),
    DifferentialCase(
        "refinement_survives_unrelated_borrow",
        "struct S { ?*inout u8 p; void bump(&inout self) { } } void g(&inout S s, &inout S t) { "
        "unsafe { if (s.p != null) { t.bump(); *inout u8 q = s.p.offset(1); } } }",
        None, Check(())),

    # D15: deinit is an ordinary method, called explicitly.
    DifferentialCase(
        "deinit_called_explicitly",
        "struct R { i32 id; void deinit(&inout self) { } } "
        "void f() { R r = R { id = 1 }; defer r.deinit(); }",
        None, Check(())),
    DifferentialCase(
        "deinit_with_parameters_and_errors",
        "struct E { i32 code; } struct R { void deinit(&inout self, i32 reason) raises E { "
        "raise E { code = reason }; } }",
        None, Check(())),
    DifferentialCase(
        "error_payload_with_deinit",
        "struct E { i32 c; void deinit(&inout self) { } } void f() raises E { raise E { c = 1 }; }",
        None, Check(())),
    DifferentialCase(
        "untyped_self_receiver", "struct R { void reset(self) { } }",
        "Expected parameter name", Reject("parse.expected-token")),

    # Type aliases (D21): a type-shaped binding names its target transparently.
    DifferentialCase(
        "alias_primitive", "comptime type Int = i32; i32 f() { Int x = 3; i32 y = x; return y; }",
        None, Check(())),
    DifferentialCase(
        "alias_chain", "comptime type A = i64; comptime type B = A; i32 f() { B a = 1; return a; }",
        "to return value", Reject("type.incompatible-return")),
    DifferentialCase(
        "alias_generic_instantiation",
        "struct Box(comptime type T) { T value; } comptime type IntBox = Box(i32); "
        "comptime type Same = Box(i32); i32 f() { IntBox b = IntBox { value = 3 }; Same c = b; "
        "return c.value; }",
        None, Check(("generic_body",))),
    DifferentialCase(
        "alias_generic_field_type",
        "struct Box(comptime type T) { T value; } comptime type IntBox = Box(i32); "
        "void f() { IntBox b = IntBox { value = true }; }",
        "Cannot", Reject("type.incompatible-field")),
    DifferentialCase(
        "alias_struct_members",
        "struct P { i32 x; i32 get(&in self) { return self.x; } } comptime type Q = P; "
        "i32 f() { Q q = Q { x = 1 }; return q.get(); }",
        None, Check(())),
    DifferentialCase(
        "alias_union_variants",
        "union O(comptime type T) { none; some(T v); } comptime type OI = O(i32); "
        "void f() { OI x = OI.some(true); }",
        "Cannot", Reject("type.incompatible-argument")),
    DifferentialCase(
        "alias_array", "comptime type Digest = u8[4]; u8 f() { Digest d = [u8(1), u8(2), u8(3), u8(4)]; return d[2]; }",
        None, Check(())),
    DifferentialCase(
        "alias_slice_needs_borrow", "comptime type Bytes = u8[]; void f(Bytes b) { }",
        "Bare slice type", Reject("type.invalid-storage")),
    DifferentialCase(
        "alias_nested_array", "comptime type Digest = u8[4]; void f() { Digest[2] d; }",
        "nested array and slice types are not supported", Reject("type.nested-sequence")),
    DifferentialCase(
        "alias_conversion", "comptime type I = i32; i32 f() { return I(i64(5)) + I(true); }",
        "Cannot convert", Reject("type.invalid-conversion")),
    DifferentialCase(
        "alias_struct_conversion", "struct P { i32 x; } comptime type Q = P; void f() { Q q = Q(1); }",
        "has no conversion call", Reject("type.invalid-conversion")),
    DifferentialCase(
        "alias_slice", "comptime type Bytes = u8[]; usize f(&in Bytes b) { return len(b); }",
        None, Check(())),
    DifferentialCase(
        "alias_slice_spelling", "comptime type Bytes = u8[..];",
        "Slice types are spelled", Reject("type.slice-spelling")),
    DifferentialCase(
        "alias_borrow", "comptime type B = &in u8;", "cannot name a borrow", Reject("type.invalid-alias")),
    DifferentialCase(
        "alias_raw_pointer", "comptime type P = *inout u8;",
        "cannot name a raw pointer", Reject("type.invalid-alias")),
    DifferentialCase(
        "alias_bool_array", "comptime type Flags = bool[2]; Flags f() { return [true, false]; }",
        None, Check(())),
    DifferentialCase(
        "alias_bare_generic", "struct Box(comptime type T) { T value; } comptime type X = Box;",
        "without arguments", Reject("type.generic-arity")),
    DifferentialCase(
        "alias_void", "comptime type X = void;", "cannot name", Reject("type.invalid-alias")),
    DifferentialCase(
        "alias_interface", "interface I { } comptime type X = I;",
        "cannot name interface", Reject("type.invalid-alias")),
    DifferentialCase(
        "public_alias_private_target", "struct P { i32 x; } comptime type Q = P; pub comptime type R = Q;",
        "cannot name private type", Reject("type.private-alias-target")),
    DifferentialCase(
        "public_alias_public_target", "pub struct P { i32 x; } pub comptime type Q = P;",
        None, Check(())),

    # Only c_void erases the referent of a borrow.
    DifferentialCase(
        "c_char_borrow_erasure",
        'extern "c" void put(&in c_char c); i64 v = 1; put(v);',
        "Cannot pass value", Reject("type.incompatible-argument")),
    DifferentialCase(
        "c_char_borrow_from_bytes",
        'extern "c" void put(&in c_char c); void f(u8 v) { put(v); }',
        "Cannot pass value", Reject("type.incompatible-argument")),
    DifferentialCase(
        "c_void_borrow_erasure",
        'extern "c" void put(&in c_void c); void f(i64 v) { put(v); }', None, Check(())),
    DifferentialCase(
        "c_char_borrow_of_c_char",
        'extern "c" void put(&in c_char c); void f(*in c_char p) { unsafe { put(*p); } }',
        None, Check(())),

    # Unary minus: signed integers and floats; a negated literal is range-checked whole.
    DifferentialCase(
        "unary_minus_expression",
        'extern "c" i32 abs(i32 v); i32 y = abs(-3);', None, Check(())),
    DifferentialCase(
        "unary_minus_operand_forms",
        "struct P { i32 x; } i32 g() { return 1; } "
        "void f(i32 x, f64 d, P p) { i32 a = -x; f64 b = -d; i32 c = -p.x; i32 e = -g(); "
        "i32 h = x - -1; i32 i = - - x; i32 j = -x + -x * -x; bool k = x == -1; }",
        None, Check(())),
    DifferentialCase(
        "negative_literal_targets",
        "void f() { i64 a = -3; i8 b = -128; i32 c = -2147483648; f64 d = -1.5; f32 e = -1.5; "
        "f64 g = -1; i8 h = i8(-1); }", None, Check(())),
    DifferentialCase(
        "negative_literal_below_range",
        "void f() { i8 b = -129; }", "Cannot assign value", Reject("type.literal-out-of-range")),
    DifferentialCase(
        "negative_literal_for_unsigned",
        "void f() { u8 b = -1; }", "Cannot assign value", Reject("type.literal-out-of-range")),
    DifferentialCase(
        "negate_unsigned",
        "void f(u32 x) { u32 y = -x; }", "requires a signed integer",
        Reject("type.invalid-unary-operator")),
    DifferentialCase(
        "negate_raw_byte",
        "void f(b8 x) { b8 y = -x; }", "requires a signed integer",
        Reject("type.invalid-unary-operator")),
    DifferentialCase(
        "negate_bool",
        "void f(bool x) { bool y = -x; }", "requires a signed integer",
        Reject("type.invalid-unary-operator")),
    DifferentialCase(
        "negative_array_extent",
        "void f() { i32[-1] values; }", "must be non-negative", Reject("type.invalid-extent")),
)

# Features no implementation supports yet. They are reported as unsupported
# (`unsupported.*` in the bootstrap), not as invalid programs.
CASES += (
    DifferentialCase(
        "comptime_method_parameter",
        "struct Offset { i32 value; i32 add(&inout self, comptime i32 delta) "
        "{ return self.value + delta; } }",
        "Comptime method parameters are not implemented yet",
        Reject("unsupported.comptime-method-parameter")),
    DifferentialCase(
        "comptime_interface_requirement_parameter",
        "interface Shift { i32 add(&in self, comptime i32 delta); }",
        "Comptime method parameters are not implemented yet",
        Reject("unsupported.comptime-method-parameter")),
    DifferentialCase(
        "comptime_method",
        "struct Offset { i32 value; comptime i32 get(&in self) { return self.value; } }",
        "Comptime methods are not implemented yet",
        Reject("unsupported.comptime-method")),
    DifferentialCase(
        "comptime_field",
        "struct Offset { comptime i32 base; i32 value; }",
        "Comptime fields are not implemented yet",
        Reject("unsupported.comptime-field")),
)

ARRAY_RESOURCE = ("struct R { i32 id; void deinit(&inout self) { } } "
                  "R make() { return R { id = 1 }; } ")

# Array list and repeat literals take their type from the slot they initialize.
CASES += (
    DifferentialCase("array_list_literal", "u8[3] a = [1, 2, 3];", None, Check()),
    DifferentialCase("array_repeat_literal", "u8[3] a = [1; 3];", None, Check()),
    DifferentialCase("array_empty_literal", "u8[0] a = [];", None, Check()),
    DifferentialCase("array_literal_trailing_comma", "u8[2] a = [1, 2,];", None, Check()),
    DifferentialCase("array_literal_parenthesized", "u8[2] a = ([1, 2]);", None, Check()),
    DifferentialCase("array_literal_assignment",
                     "i32[2] a = [1, 2]; a = [a[1], a[0]];", None, Check()),
    DifferentialCase("array_literal_return", "i32[2] f() { return [1, 2]; }", None, Check()),
    DifferentialCase("array_literal_field",
                     "struct S { i32[2] c; } S s = S { c = [1, 2] };", None, Check()),
    DifferentialCase("array_literal_resources",
                     ARRAY_RESOURCE + "R[2] a = [make(), make()];", None, Check()),
    DifferentialCase("array_literal_moved_element",
                     ARRAY_RESOURCE + "void f() { R r = make(); R[1] a = [r]; }", None, Check()),
    DifferentialCase("array_element_partial_move",
                     ARRAY_RESOURCE + "void f() { R[2] a = [make(), make()]; R b = a[0]; }",
                     None, Check()),
    DifferentialCase("array_repeat_comptime_extent",
                     "comptime usize N = 2; u8[N] a = [1; N];", None, Check(("comptime_value",))),
    DifferentialCase("array_literal_constant",
                     "const u8[2] F = comptime [7, 8];", None, Check()),
    DifferentialCase("array_literal_comptime", "comptime u8[2] c = [1, 2];", None, Check()),
    DifferentialCase("array_literal_too_long", "u8[2] a = [1, 2, 3];",
                     "Array literal has 3 elements", Reject("type.array-literal-length")),
    DifferentialCase("array_repeat_count_mismatch", "u8[2] a = [1; 3];",
                     "Array repeat count 3", Reject("type.array-literal-length")),
    DifferentialCase("array_element_out_of_range", "u8[2] a = [1, 256];",
                     "Cannot assign", Reject("type.literal-out-of-range")),
    DifferentialCase("array_element_wrong_type", "u8[2] a = [1, true];",
                     "Cannot assign", Reject("type.incompatible-array-element")),
    DifferentialCase("array_literal_for_scalar", "i32 a = [1];",
                     "cannot initialize", Reject("type.invalid-array-literal")),
    DifferentialCase("array_literal_nested", "u8[2] a = [[1], [2]];",
                     "cannot initialize", Reject("type.invalid-array-literal")),
    DifferentialCase("array_literal_for_borrow", "&in u8[2] a = [1, 2];",
                     "cannot initialize", Reject("type.invalid-array-literal")),
    DifferentialCase("array_literal_printed", "print([1, 2]);",
                     "known array type", Reject("type.array-literal-context")),
    DifferentialCase("array_literal_indexed", "i32 a = [1, 2][0];",
                     "known array type", Reject("type.array-literal-context")),
    DifferentialCase("array_literal_borrowed_argument",
                     "void f(&in u8[2] v) { } f([1, 2]);",
                     "known array type", Reject("type.array-literal-context")),
    DifferentialCase("array_repeat_runtime_count", "i32 n = 2; u8[2] a = [1; n];",
                     "compile-time integer", Reject("type.runtime-dependency")),
    DifferentialCase("array_repeat_copies_resource",
                     ARRAY_RESOURCE + "R[2] a = [make(); 2];", None, Check()),
    DifferentialCase("array_element_copies_resource_place",
                     ARRAY_RESOURCE + "R r = make(); R[1] a = [r];", None, Check()),
    DifferentialCase("array_literal_unterminated", "u8[2] a = [1, 2;",
                     "Expected ]", Reject("parse.expected-token")),
    DifferentialCase("union_payload_by_value_array", "union U { a(u8[2] v); }",
                     "must be an explicit", Reject("type.invalid-parameter")),
    DifferentialCase("partial_move_out_of_deinit_element",
                     ARRAY_RESOURCE + "void f() { R[1] a = [make()]; i32 x = a[0].id; }",
                     None, Check()),
    DifferentialCase("whole_array_assignment_through_borrow",
                     "void f(&inout u8[2] b) { u8[2] o = [1, 2]; b = o; }", None, Check()),
)

# `&out T` parameters (D16). Definite assignment belongs to a later stage-0 pass;
# the checker owns the syntax, the access relation and where the mode may appear.
CASES += (
    DifferentialCase("out_constructor",
                     "struct P { i32 a; init(&out self) { self.a = 1; } }", None, Check()),
    DifferentialCase("out_constructor_reads_assigned_field",
                     "struct P { i32 a; i32 b; init(&out self) { self.a = 1; self.b = self.a; } }",
                     None, Check()),
    DifferentialCase("out_constructor_calls_method_when_complete",
                     "struct P { i32 a; i32 get(&in self) { return self.a; } "
                     "init(&out self) { self.a = 1; i32 x = self.get(); } }", None, Check()),
    DifferentialCase("out_field_constructor",
                     "struct Q { i32 v; init(&out self) { self.v = 1; } } "
                     "struct P { Q q; init(&out self) { self.q.init(); } }", None, Check()),
    DifferentialCase("out_explicit_call_on_local",
                     "struct Q { i32 v; init(&out self) { self.v = 1; } } "
                     "void f() { Q q; q.init(); }", None, Check()),
    DifferentialCase("out_explicit_call_on_assigned_local",
                     "struct Q { i32 v; init(&out self) { self.v = 1; } } "
                     "void f() { Q q(); q.init(); }", None, Check()),
    DifferentialCase("out_empty_constructor_syntax",
                     "struct Q { i32 v; init(&out self) { self.v = 1; } } Q q();", None, Check()),
    DifferentialCase("out_function_parameter",
                     "void set(&out i32 value) { value = 1; } void f() { i32 x; set(x); i32 y = x; }",
                     None, Check()),
    DifferentialCase("out_parameter_forwarded",
                     "void set(&out i32 value) { value = 1; } "
                     "void forward(&out i32 value) { set(value); }", None, Check()),
    DifferentialCase("out_argument_already_assigned",
                     "void set(&out i32 v) { v = 1; } void f() { i32 x = 0; set(x); }", None, Check()),
    DifferentialCase("out_argument_possibly_assigned",
                     "void set(&out i32 v) { v = 1; } "
                     "void f(bool c) { i32 x; if (c) { x = 1; } set(x); i32 y = x; }", None, Check()),
    DifferentialCase("out_argument_through_borrow",
                     "void set(&out i32 value) { value = 1; } void f(&inout i32 x) { set(x); }",
                     None, Check()),
    DifferentialCase("out_argument_temporary",
                     "void set(&out i32 value) { value = 1; } i32 get() { return 1; } "
                     "void f() { set(get()); }", None, Check()),
    DifferentialCase("out_parameter_read_after_assignment",
                     "void set(&out i32 v) { v = 1; i32 copy = v; &in i32 again = &in v; }",
                     None, Check()),
    DifferentialCase("out_passed_to_in_before_assignment",
                     "void accept(&in i32 value) {} void caller(&out i32 value) { accept(value); }",
                     "because it is uninitialized", Reject("assignment.unassigned-read")),
    DifferentialCase("out_slice_passed_to_in",
                     "void accept(&in i32[] value) {} void caller(&out i32[] value) { accept(value); }",
                     "readable borrow from a write-only borrow", Reject("type.unreadable-value")),
    DifferentialCase("out_slice_needs_no_assignment",
                     "void fill(&out u8[] d) { }", None, Check()),
    DifferentialCase("out_slice_is_write_only",
                     "void fill(&out u8[] d) { u8 x = d[0]; }",
                     "write-only", Reject("type.unreadable-value")),
    DifferentialCase("out_constructor_requires_out_self",
                     "struct P { i32 a; init(&inout self) { self.a = 1; } }",
                     "must declare `&out self`", Reject("type.invalid-constructor")),
    DifferentialCase("out_constructor_rejects_in_self",
                     "struct P { i32 a; init(&in self) { } }",
                     "must declare `&out self`", Reject("type.invalid-constructor")),
    # `&init` is not a borrow mode (D16) anywhere.
    DifferentialCase("init_parameter", "void f(&init i32 x) { }",
                     "Expected in, out, or inout", Reject("parse.invalid-type")),
    DifferentialCase("init_self", "struct P { i32 a; init(&init self) { self.a = 1; } }",
                     "Expected in, out, or inout", Reject("parse.invalid-type")),
    DifferentialCase("init_local_variable", "i32 y = 1; &init i32 x = y;",
                     "Expected expression", Reject("parse.invalid-type")),
    DifferentialCase("init_struct_field", "struct P { &init i32 x; }",
                     "Expected in, out, or inout", Reject("parse.invalid-type")),
    DifferentialCase("init_return_type", "&init i32 f() { }",
                     "Expected expression", Reject("parse.invalid-type")),
    DifferentialCase("init_generic_argument",
                     "struct B(comptime type T) { i32 x; } void f(&in B(&init i32) b) { }",
                     "Expected in, out, or inout", Reject("parse.invalid-type")),
    DifferentialCase("init_borrow_expression", "i32 y = 1; void f() { g(&init y); }",
                     "Expected in, out, or inout", Reject("parse.expected-token")),
    DifferentialCase("out_field_never_assigned",
                     "struct P { i32 a; init(&out self) { } }",
                     "must be initialized", Reject("assignment.unassigned-out")),
    DifferentialCase("out_field_read_before_assignment",
                     "struct P { i32 a; i32 b; init(&out self) { self.b = self.a; self.a = 1; } }",
                     "because it is uninitialized", Reject("assignment.unassigned-read")),
    DifferentialCase("out_method_call_before_complete",
                     "struct P { i32 a; i32 b; i32 get(&in self) { return self.a; } "
                     "init(&out self) { self.a = 1; self.b = self.get(); } }",
                     "partially initialized", Reject("assignment.unassigned-read")),
    DifferentialCase("out_part_of_uninitialized_field",
                     "struct Q { i32 v; } struct P { Q q; init(&out self) { self.q.v = 1; } }",
                     "initialize it as a whole", Reject("assignment.partial-write")),
    DifferentialCase("out_parameter_conditionally_assigned",
                     "void set(&out i32 value, bool c) { if (c) { value = 1; } }",
                     "must be initialized", Reject("assignment.unassigned-out")),
    DifferentialCase("out_parameter_read_before_assignment",
                     "void set(&out i32 v) { i32 copy = v; v = 1; }",
                     "because it is uninitialized", Reject("assignment.unassigned-read")),
)

# Declarations without an initializer create no value. Tracking them is the
# definite-assignment pass; a global cannot be tracked, so it must be initialized.
CASES += (
    DifferentialCase("local_assigned_before_use", "void f() { i32 x; x = 1; i32 y = x; }", None, Check()),
    DifferentialCase("local_read_before_assignment", "void f() { i32 x; i32 y = x; }",
                     "because it is uninitialized", Reject("assignment.unassigned-read")),
    DifferentialCase("local_possibly_uninitialized",
                     "void f(bool c) { i32 x; if (c) { x = 1; } i32 y = x; }",
                     "possibly uninitialized", Reject("assignment.unassigned-read")),
    DifferentialCase("array_element_of_uninitialized_array", "void f() { u8[2] b; b[0] = 1; }",
                     "initialize it as a whole", Reject("assignment.partial-write")),
    DifferentialCase("handler_starts_from_raise_point",
                     "struct F {} void fail() raises F { raise F {}; } "
                     "void f() raises F { i32 x; try { x = 1; fail(); } catch F { i32 y = x; } }",
                     None, Check()),
    DifferentialCase("handler_reached_before_assignment",
                     "struct F {} void fail() raises F { raise F {}; } "
                     "void f() raises F { i32 x; try { fail(); x = 1; } catch F { i32 y = x; } }",
                     "because it is uninitialized", Reject("assignment.unassigned-read")),
    DifferentialCase("short_circuit_assignment_is_conditional",
                     "bool check(&out i32 v) { v = 1; return true; } "
                     "void f(bool c) { i32 x; bool b = c && check(x); i32 y = x; }",
                     "possibly uninitialized", Reject("assignment.unassigned-read")),
    DifferentialCase("handler_reached_from_uncaught_inner_error",
                     "struct F {} struct G {} void fail() raises F { raise F {}; } "
                     "void other() raises G { raise G {}; } "
                     "void f() raises F { i32 x; try { try { other(); fail(); } catch G { } x = 1; fail(); } "
                     "catch F { i32 y = x; } }",
                     "possibly uninitialized", Reject("assignment.unassigned-read")),
    DifferentialCase("rethrow_after_assignment_reaches_outer_handler",
                     "struct F {} void fail() raises F { raise F {}; } "
                     "void f() raises F { i32 x; try { x = 1; try { fail(); } catch F { rethrow; } } "
                     "catch F { } i32 y = x; }",
                     None, Check()),
    DifferentialCase("maybe_uninit_field_needs_no_assignment",
                     "struct P { MaybeUninit(i32) slot; i32 a; init(&out self) { self.a = 1; } }",
                     None, Check()),
    DifferentialCase("loop_exit_where_condition_is_false",
                     "bool check(&out i32 v) { v = 1; return true; } "
                     "void f(bool c) { i32 x; while (c || check(x)) { } i32 y = x; }",
                     "possibly uninitialized", Reject("assignment.unassigned-read")),
    DifferentialCase("short_circuit_true_branch_is_assigned",
                     "bool check(&out i32 v) { v = 1; return true; } "
                     "void f(bool c) { i32 x; if (c && check(x)) { i32 y = x; } }",
                     None, Check()),
    # Handlers (D22): a handler that no reachable point in its `try` body raises
    # into, or a second handler for the same error, can never run. The
    # bootstrap waits where comptime code or an inferred error set decides.
    DifferentialCase("handler_nothing_raises",
                     "struct F {} void f() { try { i32 x = 1; } catch F { } }",
                     "is unreachable", Reject("type.unreachable-handler")),
    DifferentialCase("handler_for_error_an_inner_handler_catches",
                     "struct F {} void fail() raises F { raise F {}; } "
                     "void f() { try { try { fail(); } catch F { } } catch F { } }",
                     "is unreachable", Reject("type.unreachable-handler")),
    DifferentialCase("handler_after_return",
                     "struct F {} void fail() raises F { raise F {}; } "
                     "void f() { try { return; fail(); } catch F { } }",
                     "is unreachable", Reject("type.unreachable-handler")),
    DifferentialCase("second_handler_for_an_error",
                     "struct F {} void fail() raises F { raise F {}; } "
                     "void f() { try { fail(); } catch F { } catch F { } }",
                     "can never run", Reject("type.duplicate-handler")),
    DifferentialCase("handler_before_the_function_propagates",
                     "struct F {} void fail() raises F { raise F {}; } "
                     "void f() raises F { try { fail(); } catch F { } }",
                     None, Check()),
    DifferentialCase("rethrow_reaches_the_outer_handler",
                     "struct F {} void fail() raises F { raise F {}; } "
                     "void f() { try { try { fail(); } catch F { rethrow; } } catch F { } }",
                     None, Check()),
    DifferentialCase("handler_reached_through_inferred_errors",
                     "struct F {} void fail() raises { raise F {}; } "
                     "void f() { try { fail(); } catch F { } }",
                     None, Check(("inferred_errors",))),
    DifferentialCase("handler_unreached_through_inferred_errors",
                     "struct F {} struct G {} void fail() raises { raise F {}; } "
                     "void f() { try { fail(); } catch F { } catch G { } }",
                     "is unreachable", Check(("inferred_errors",))),
    DifferentialCase("handler_reached_from_selected_comptime_branch",
                     "struct F {} void fail() raises F { raise F {}; } "
                     "void f() { try { comptime if (true) { fail(); } } catch F { } }",
                     None, Check(("comptime_value",))),
    DifferentialCase("handler_unreached_from_discarded_comptime_branch",
                     "struct F {} void fail() raises F { raise F {}; } "
                     "void f() { try { comptime if (false) { fail(); } } catch F { } }",
                     "is unreachable", Check(("comptime_value",))),
    # Wider handlers (D22): `catch A, B { }` and the catch-all `catch { }`.
    DifferentialCase("handler_for_several_errors",
                     HANDLER_ERRORS + "void f() { try { fa(); fb(); } catch A, B { } }",
                     None, Check()),
    DifferentialCase("handler_lists_an_error_nothing_raises",
                     HANDLER_ERRORS + "void f() { try { fa(); } catch A, B { } }",
                     "is unreachable", Reject("type.unreachable-handler")),
    DifferentialCase("error_listed_twice_in_a_handler",
                     HANDLER_ERRORS + "void f() { try { fa(); } catch A, A { } }",
                     'lists "A" twice', Reject("type.duplicate-handler")),
    DifferentialCase("error_listed_by_an_earlier_handler",
                     HANDLER_ERRORS + "void f() { try { fa(); fb(); } catch A { } catch B, A { } }",
                     "can never run", Reject("type.duplicate-handler")),
    DifferentialCase("binding_a_handler_for_several_errors",
                     HANDLER_ERRORS + "void f() { try { fa(); fb(); } catch A, B e { } }",
                     "single error type can bind", Reject("parse.invalid-catch-binding")),
    DifferentialCase("catch_all_catches_undeclared_errors",
                     HANDLER_ERRORS + "void f() { try { fa(); fb(); } catch { } }",
                     None, Check()),
    DifferentialCase("catch_all_nothing_raises",
                     HANDLER_ERRORS + "void f() { try { print(1); } catch { } }",
                     "catch-all handler is unreachable", Reject("type.unreachable-handler")),
    DifferentialCase("catch_all_after_every_error_is_caught",
                     HANDLER_ERRORS + "void f() { try { fa(); } catch A { } catch { } }",
                     "caught before it", Reject("type.unreachable-handler")),
    DifferentialCase("handler_after_catch_all",
                     HANDLER_ERRORS + "void f() { try { fa(); fb(); } catch { } catch A { } }",
                     "after a catch-all", Reject("type.unreachable-handler")),
    DifferentialCase("catch_all_rethrows_what_it_received",
                     HANDLER_ERRORS + "void f() raises B { try { fa(); fb(); } catch A { } catch { rethrow; } }",
                     None, Check()),
    DifferentialCase("catch_all_rethrow_needs_a_declared_error",
                     HANDLER_ERRORS + "void f() raises A { try { fa(); fb(); } catch { rethrow; } }",
                     "does not declare it", Reject("type.unhandled-error")),
    DifferentialCase("catch_all_starts_from_its_raise_points",
                     HANDLER_ERRORS + "void f() { i32 x; try { fa(); x = 1; fb(); } "
                     "catch A { } catch { x = 3; } i32 y = x; }",
                     "possibly uninitialized", Reject("assignment.unassigned-read")),
    DifferentialCase("catch_all_reached_through_inferred_errors",
                     HANDLER_ERRORS + "void fi() raises { raise A {}; } void f() { try { fi(); } catch { } }",
                     None, Check(("inferred_errors",))),
    # Named error sets (D22): a set stands for the union of its members wherever
    # errors are listed; in a handler it needs one of its errors.
    DifferentialCase("error_set_in_raises",
                     ERROR_SETS + "void f() raises S { fa(); fb(); }", None, Check()),
    DifferentialCase("error_set_lists_overlap",
                     ERROR_SETS + "void f() raises S, A, T { fa(); }", None, Check()),
    DifferentialCase("error_set_listed_twice_in_raises",
                     ERROR_SETS + "void f() raises S, S { fa(); }",
                     "more than once", Reject("type.duplicate-error")),
    DifferentialCase("error_set_handler",
                     ERROR_SETS + "void f() { try { fa(); } catch S { } }", None, Check()),
    DifferentialCase("error_set_handler_after_one_member",
                     ERROR_SETS + "void f() { try { fa(); fb(); } catch A { } catch S { } }",
                     None, Check()),
    DifferentialCase("error_set_handler_nothing_raises",
                     ERROR_SETS + "void f() { try { print(1); } catch S { } }",
                     "none of its errors", Reject("type.unreachable-handler")),
    DifferentialCase("error_set_handler_after_all_members",
                     ERROR_SETS + "void f() { try { fa(); fb(); } catch A, B { } catch S { } }",
                     "caught by an earlier handler", Reject("type.duplicate-handler")),
    DifferentialCase("handler_after_an_error_set_handler",
                     ERROR_SETS + "void f() { try { fa(); fb(); } catch S { } catch B { } }",
                     "can never run", Reject("type.duplicate-handler")),
    DifferentialCase("error_set_listed_twice_in_a_handler",
                     ERROR_SETS + "void f() { try { fa(); } catch S, S { } }",
                     'lists "S" twice', Reject("type.duplicate-handler")),
    DifferentialCase("error_set_handler_cannot_bind",
                     ERROR_SETS + "void f() { try { fa(); } catch S e { } }",
                     "single error type can bind", Reject("type.invalid-catch-binding")),
    DifferentialCase("error_set_rethrow_raises_what_reached_it",
                     ERROR_SETS + "void f() raises B { try { fa(); fb(); } catch A { } catch S { rethrow; } }",
                     None, Check()),
    DifferentialCase("error_set_is_not_a_type",
                     ERROR_SETS + "void f() { S x; }", "is not a type", Reject("type.not-a-type")),
    DifferentialCase("error_set_contains_itself",
                     "struct A {} errors S { R } errors R { S, A }",
                     "contains itself", Reject("type.error-set-cycle")),
    DifferentialCase("error_set_lists_a_member_twice",
                     "struct A {} errors S { A, A }", 'lists "A" twice', Reject("type.duplicate-error")),
    DifferentialCase("error_set_member_payload",
                     "struct A { str text; } errors S { A }",
                     'Error payload type "str"', Reject("type.invalid-error-payload")),
    DifferentialCase("error_set_member_is_not_a_name",
                     "struct A {} errors S { &in A }",
                     "only error types and error sets", Reject("type.invalid-error-set-member")),
    DifferentialCase("public_error_set_lists_private_error",
                     "struct A {} pub errors S { A }",
                     "cannot list private", Reject("type.private-error-set-member")),
    DifferentialCase("error_set_declared_in_a_body",
                     "struct A {} void f() { errors S { A } }",
                     "declared at module level", Reject("resolve.nested-declaration")),
    DifferentialCase("empty_error_set", "errors S { }",
                     "at least one error", Reject("parse.empty-error-set")),
    DifferentialCase("errors_is_still_a_name",
                     "struct errors { i32 count; } void f() { i32 errors = 1; print(errors); }",
                     None, Check()),
    # Catch expressions (D22): `call catch E => fallback`; the arms follow the
    # handler rules and may leave with raise or return.
    DifferentialCase("catch_expression_fallback",
                     CATCH_ERRORS + "i32 f(i32 v) { return fv(v) catch A => 0; }", None, Check()),
    DifferentialCase("catch_expression_binding",
                     CATCH_ERRORS + "i32 f(i32 v) { return fv(v) catch A error => error.code; }",
                     None, Check()),
    DifferentialCase("catch_expression_binds_to_the_call",
                     CATCH_ERRORS + "i32 f(i32 v) { return 1 + fv(v) catch A => 2 + 3; }", None, Check()),
    DifferentialCase("catch_expression_arms",
                     CATCH_ERRORS + "i32 f(i32 v) { return fab(v) catch A => 0, B => 1; }", None, Check()),
    DifferentialCase("catch_expression_catch_all",
                     CATCH_ERRORS + "i32 f(i32 v) { return fab(v) catch A => 0, _ => 1; }", None, Check()),
    DifferentialCase("catch_expression_error_set",
                     CATCH_ERRORS + "errors S { A, B } i32 f(i32 v) { return fab(v) catch S => 0; }",
                     None, Check()),
    DifferentialCase("catch_expression_arm_raises",
                     CATCH_ERRORS + "i32 f(i32 v) raises B { return fv(v) catch A => raise B { }; }",
                     None, Check()),
    DifferentialCase("catch_expression_arm_raise_needs_a_declared_error",
                     CATCH_ERRORS + "i32 f(i32 v) { return fv(v) catch A => raise B { }; }",
                     "does not declare it", Reject("type.unhandled-error")),
    DifferentialCase("catch_expression_arm_returns",
                     CATCH_ERRORS + "i32 f(i32 v) { i32 x = fv(v) catch A => return 9; return x; }",
                     None, Check()),
    DifferentialCase("catch_expression_uncaught_error",
                     CATCH_ERRORS + "i32 f(i32 v) { return fab(v) catch A => 0; }",
                     "does not declare it", Reject("type.unhandled-error")),
    DifferentialCase("catch_expression_unreachable_arm",
                     CATCH_ERRORS + "i32 f(i32 v) { return fv(v) catch A => 0, B => 1; }",
                     "is unreachable", Reject("type.unreachable-handler")),
    DifferentialCase("catch_expression_arm_after_catch_all",
                     CATCH_ERRORS + "i32 f(i32 v) { return fab(v) catch _ => 0, A => 1; }",
                     "after a catch-all", Reject("type.unreachable-handler")),
    DifferentialCase("catch_expression_second_arm_for_an_error",
                     CATCH_ERRORS + "i32 f(i32 v) { return fv(v) catch A => 0, A => 1; }",
                     "can never run", Reject("type.duplicate-handler")),
    DifferentialCase("catch_expression_fallback_type",
                     CATCH_ERRORS + "i32 f(i32 v) { return fv(v) catch A => true; }",
                     "catch fallback", Reject("type.incompatible-fallback")),
    DifferentialCase("catch_expression_without_value",
                     CATCH_ERRORS + "void quiet() { } void fail() raises A { raise A { code = 1 }; } "
                     "void f() { fail() catch A => quiet(); }", None, Check()),
    DifferentialCase("catch_expression_without_value_takes_no_value",
                     CATCH_ERRORS + "void fail() raises A { raise A { code = 1 }; } "
                     "void f() { fail() catch A => 1; }",
                     "call with no value", Reject("type.invalid-fallback")),
    DifferentialCase("catch_expression_arm_starts_at_the_call",
                     CATCH_ERRORS + "i32 f(i32 v) { i32 x; i32 y = fv(v) catch A => x; return y; }",
                     "because it is uninitialized", Reject("assignment.unassigned-read")),
    DifferentialCase("catch_expression_arguments_are_part_of_the_call",
                     CATCH_ERRORS + "i32 f(i32 v) { return fv(fv(v)) catch A => 0; }", None, Check()),
    DifferentialCase("catch_expression_set_arm_cannot_bind",
                     CATCH_ERRORS + "errors S { A } i32 f(i32 v) { return fv(v) catch S e => 0; }",
                     "single error type can bind", Reject("type.invalid-catch-binding")),
    DifferentialCase("catch_needs_a_call",
                     CATCH_ERRORS + "struct P { i32 x; } i32 f(P p) { return p.x catch A => 0; }",
                     "Only a call can take catch", Reject("parse.catch-without-call")),
    DifferentialCase("catch_arm_comma_in_arguments",
                     CATCH_ERRORS + "i32 add(i32 a, i32 b) { return a + b; } "
                     "i32 f(i32 v) { return add(fv(v) catch A => 0, 2); }", None, Check()),
    DifferentialCase("catch_arm_comma_ends_a_match_arm",
                     CATCH_ERRORS + "union U { a; b; } i32 f(U u, i32 v) "
                     "{ return match (u) { .a => fv(v) catch A => 0, _ => 1, }; }", None, Check()),
    # Fatal errors (D22): in a module that declares an error fatal, an error no
    # handler catches and no clause lists needs no handler.
    DifferentialCase("fatal_error_needs_no_handler",
                     HANDLER_ERRORS + "fatal A; void f() { fa(); raise A {}; }", None, Check()),
    DifferentialCase("fatal_error_in_deferred_statement",
                     HANDLER_ERRORS + "fatal A; void f() { defer fa(); }", None, Check()),
    DifferentialCase("fatal_error_in_top_level_code",
                     HANDLER_ERRORS + "fatal A; fa();", None, Check()),
    DifferentialCase("fatal_error_rethrown",
                     HANDLER_ERRORS + "fatal A; void f() { try { fa(); } catch A { rethrow; } }",
                     None, Check()),
    DifferentialCase("fatal_set",
                     HANDLER_ERRORS + "errors S { A, B } fatal S; void f() { fa(); fb(); }", None, Check()),
    DifferentialCase("other_errors_stay_checked",
                     HANDLER_ERRORS + "fatal A; void f() { fb(); }",
                     "does not declare it", Reject("type.unhandled-error")),
    DifferentialCase("listed_fatal_error_propagates",
                     HANDLER_ERRORS + "fatal A; void f() raises A { fa(); } void g() { try { f(); } catch A { } }",
                     None, Check()),
    DifferentialCase("fatal_error_reaches_no_handler",
                     HANDLER_ERRORS + "fatal A; void f() { fa(); } void g() { try { f(); } catch A { } }",
                     "is unreachable", Reject("type.unreachable-handler")),
    DifferentialCase("fatal_declaration_lists_an_error_twice",
                     "struct A {} fatal A, A;", 'lists "A" twice', Reject("type.duplicate-error")),
    DifferentialCase("fatal_declaration_payload",
                     "struct A { str text; } fatal A;", 'Error payload type "str"',
                     Reject("type.invalid-error-payload")),
    DifferentialCase("fatal_declaration_in_a_body",
                     "struct A {} void f() { fatal A; }", "at module level",
                     Reject("resolve.nested-declaration")),
    DifferentialCase("fatal_declaration_modifiers",
                     "struct A {} pub fatal A;", "cannot have modifiers", Reject("parse.invalid-modifier")),
    DifferentialCase("fatal_is_still_a_name",
                     "void f() { i32 fatal = 1; print(fatal); }", None, Check()),
    DifferentialCase("global_without_initializer", "i32 g;",
                     'Global "g" needs an initializer', Reject("type.uninitialized-global")),
    DifferentialCase("global_array_without_initializer", "u8[4] g;",
                     'Global "g" needs an initializer', Reject("type.uninitialized-global")),
    DifferentialCase("global_struct_without_initializer", "struct P { i32 x; } P g;",
                     'Global "g" needs an initializer', Reject("type.uninitialized-global")),
    DifferentialCase("global_with_constructor",
                     "struct P { i32 x; init(&out self) { self.x = 1; } } P g();", None, Check()),
    DifferentialCase("global_maybe_uninit", "MaybeUninit(i32) g;", None, Check()),
    DifferentialCase("global_comptime_without_initializer", "comptime i32 g;", None, Check()),
)

CASES += (
    DifferentialCase("local_empty_constructor_syntax",
                     "struct Q { i32 v; init(&out self) { self.v = 1; } } void f() { Q q(); }",
                     None, Check()),
)
