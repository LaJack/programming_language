"""Differential stage-0/bootstrap checking contracts.

Each case pairs a single-file program with stage 0's static verdict and the
bootstrap `--check-types` contract. Stage 0 is the oracle for language rules;
the bootstrap contract states how far its checker is expected to go:

- `Reject(code)`: the rule belongs to type checking, so status 1 with `code`.
- `Check(pending)`: no diagnostics; status 0, or 3 with exactly these deferral
  reasons. When stage 0 rejects such a program, `later_pass` names the
  stage-0 pass that owns the rule (for example ownership or comptime
  execution), which the bootstrap checker deliberately does not perform.

`gap` marks a known bootstrap defect: its bootstrap test is a strict expected
failure, so fixing the defect fails the suite until the marker is removed.
`decision` marks a disagreement that needs a language decision before either
implementation is changed; its bootstrap test is skipped with that reason.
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


OWNERSHIP = "ownership and borrow dataflow (stage-0 semantic pass)"
COMPTIME_EXECUTION = "comptime execution (stage-0 compile-time pass)"

STEP2 = "Plan step 2: fix concrete rules found by the differential harness."
STEP3 = "Plan step 3: parser recovery and located limit diagnostics."

FWRITE = ('extern "c" type FILE; extern "c" &inout FILE stdout; '
          'extern "c" usize fwrite(&in c_void data, usize size, usize count, '
          '&inout FILE stream); ')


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
        "overlaps live &inout borrow", Check(), later_pass=OWNERSHIP),
    DifferentialCase(
        "possibly_moved_value",
        "void consume(move i32 value) {} void check(bool first) { "
        "i32 value = 1; if (first) { consume(value); } print(value); }",
        "possibly moved", Check(), later_pass=OWNERSHIP),
    DifferentialCase(
        "returned_borrow_of_local",
        "&in i32 bad() { i32 value = 1; return &in value; }",
        "Cannot return borrow of local value", Check(), later_pass=OWNERSHIP),
    DifferentialCase(
        "comptime_extern_without_host_binding",
        "comptime extern i32 host_add(i32 left, i32 right); "
        "comptime i32 result = host_add(2, 3);",
        "No comptime extern binding registered", Check(), later_pass=COMPTIME_EXECUTION),

    # Missed rejections: concrete rules the bootstrap checker must enforce.
    DifferentialCase(
        "borrow_initializer_requires_explicit_borrow",
        "void f() { i32 value = 1; &in i32 borrowed = value; }",
        'Cannot assign value of type "i32" to initializer', Reject("type.incompatible-initializer"),
        gap="Borrow-typed initializers accept a plain value. " + STEP2),
    DifferentialCase(
        "writable_borrow_of_read_only_borrow",
        "void f(&in i32 value) { &inout i32 writer = &inout value; }",
        "Cannot create a writable borrow from a read-only borrow",
        Reject("type.mutable-borrow-required"),
        gap="Explicit writable borrows do not check the place's access. " + STEP2),
    DifferentialCase(
        "writable_borrow_of_constant",
        "const i32 answer = comptime i32(1); &inout i32 value = &inout answer;",
        "Cannot create writable borrow of constant", Reject("type.mutable-borrow-required"),
        gap="Explicit writable borrows do not check the place's access. " + STEP2),
    DifferentialCase(
        "runtime_parameter_as_generic_value_argument",
        "struct Buffer(comptime usize N) { i32[N] items; } void f(usize n) { Buffer(n) b; }",
        'Comptime expression references runtime name "n"', Reject("type.runtime-dependency"),
        gap="Runtime names in comptime positions are deferred as comptime_value. " + STEP2),
    DifferentialCase(
        "runtime_parameter_as_array_extent",
        "void f(usize n) { i32[n] values; }",
        "require a compile-time constant size", Reject("type.runtime-dependency"),
        gap="Runtime names in comptime positions are deferred as comptime_value. " + STEP2),
    DifferentialCase(
        "runtime_global_in_comptime_initializer",
        "i32 add(i32 left, i32 right) { return left + right; } "
        "i32 runtime; comptime i32 result = add(2, runtime);",
        'Comptime expression references runtime name "runtime"', Reject("type.runtime-dependency"),
        gap="Comptime initializers do not check for runtime names. " + STEP2),
    DifferentialCase(
        "runtime_global_in_comptime_block",
        "i32 runtime = 2; comptime { print(runtime); }",
        'Comptime expression references runtime name "runtime"', Reject("type.runtime-dependency"),
        gap="Comptime blocks are deferred without checking for runtime names. " + STEP2),
    DifferentialCase(
        "comptime_extern_called_at_runtime",
        "comptime extern i32 host_add(i32 left, i32 right); i32 y = host_add(2, 3);",
        "cannot be called at runtime", Reject("type.comptime-only-call"),
        gap="Comptime-only callables are not checked in runtime contexts. " + STEP2),
    DifferentialCase(
        "runtime_extern_called_at_comptime",
        "extern i32 host_add(i32 left, i32 right); comptime i32 result = host_add(2, 3);",
        "cannot be called at comptime", Reject("type.runtime-only-call"),
        gap="Runtime-only externs are not checked in comptime contexts. " + STEP2),
    DifferentialCase(
        "comptime_struct_as_runtime_value",
        "struct Point { i32 x; } comptime Point point; Point runtime = point;",
        "as a runtime value", Reject("type.comptime-value-at-runtime"),
        gap="Comptime values are not checked in runtime contexts. " + STEP2),
    DifferentialCase(
        "unmarked_assignment_to_comptime_variable",
        "comptime i32 offset; offset = 2;",
        "must be marked comptime", Reject("type.unmarked-comptime-assignment"),
        gap="Runtime assignments to comptime variables are accepted. " + STEP2),
    DifferentialCase(
        "extern_variable_requires_abi",
        "extern i32 value;",
        "must declare an ABI", Reject("type.invalid-abi"),
        gap="Extern variables without an ABI are accepted. " + STEP2),
    DifferentialCase(
        "function_declared_in_block",
        "{ void nested() { } }",
        "Module-level declarations are not allowed in lexical blocks",
        Reject("resolve.nested-declaration"),
        gap="Module-level declarations inside blocks are accepted. " + STEP2),
    DifferentialCase(
        "struct_declared_in_block",
        "{ struct Nested { } }",
        "Module-level declarations are not allowed in lexical blocks",
        Reject("resolve.nested-declaration"),
        gap="Module-level declarations inside blocks are accepted. " + STEP2),

    # Missed obligations: documented deferrals that report completion instead.
    DifferentialCase(
        "generic_constraint_satisfaction",
        "interface Sized { usize size(&in self); } struct Message { } "
        "void inspect(comptime type T: Sized, &in T value) { } "
        "Message value; inspect(Message, value);",
        'does not implement "Sized"', Check(("interface_obligation",)),
        gap="Constraint satisfaction is neither checked nor recorded as pending. " + STEP2),
    DifferentialCase(
        "implementation_conformance",
        "interface Sized { usize size(&in self); } struct Message { } "
        "Message implements Sized { }",
        'is missing method "size"', Check(("interface_obligation",)),
        gap="Implementation conformance is neither checked nor recorded as pending. " + STEP2),

    # False rejections: programs stage 0 accepts.
    DifferentialCase(
        "endian_builtin_types",
        "be_i32 big = be_i32(1234); le_i32 little = le_i32(1); b32 raw = b32(little);",
        None, Check(),
        gap="Endian builtin types are missing from name resolution. " + STEP2),
    DifferentialCase(
        "comptime_print_of_struct",
        "struct Point { i32 x; } comptime Point point; comptime print(point);",
        None, Check(None),
        gap="Comptime printing uses the runtime printability rule. " + STEP2),
    DifferentialCase(
        "implicit_borrow_to_c_void_parameter",
        FWRITE + "u8[2] message; usize written = fwrite(message[0], 1, len(message), stdout);",
        None, Check(),
        gap="Places do not implicitly borrow as &in c_void extern arguments. " + STEP2),
    DifferentialCase(
        "function_named_use",
        "void use(i32 value) { } i32 value = 1; use(value);",
        None, Check(),
        gap="Contextual keyword `use` produces an invalid syntax tree. " + STEP3),
    DifferentialCase(
        "statement_starting_with_parenthesis",
        "struct R { i32 x; i32 get(&in self) { return self.x; } } "
        "void f() { R r = R { x = 1 }; (r).get(); }",
        None, Check(),
        gap="Statements starting with `(` are parsed as declarations. " + STEP3),
    DifferentialCase(
        "deeply_nested_type",
        nested_box(130),
        None, Check(),
        gap="The parser nesting limit yields an unlocated invalid syntax tree. " + STEP3),

    # Disagreements awaiting a language decision.
    DifferentialCase(
        "formatted_string_outside_print",
        'str name = "can0"; str label = f"driver:{name}";',
        "Runtime formatted strings are only supported directly in print statements",
        Check(), decision=("Stage 0 restricts runtime formatted strings to print; "
                           "the language reference does not state this rule.")),
    DifferentialCase(
        "comptime_method_parameter",
        "struct Offset { i32 value; i32 add(&inout self, comptime i32 delta) "
        "{ return self.value + delta; } }",
        "Comptime method parameters are not implemented yet",
        Check(), decision=("Stage 0 rejects comptime method parameters as unimplemented; "
                           "decide whether this is a language rule or a stage-0 limitation.")),
)
