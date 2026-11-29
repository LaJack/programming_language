# Self-Hosted Type Checking

The bootstrap checker analyzes syntax without executing analyzed comptime code.
It also checks definite assignment after typing (`assignment.jack`). Its
completion status describes these checks, not compilability.
`--check-types` returns 0 for complete checking, 1 for diagnosed errors, 2 for
invalid invocation, and 3 for required work that remains pending without errors.

## Pass Responsibilities

1. Load and resolve names with the existing project pipeline.
2. `collect_project_types` prepares checked file/node and symbol indexes, resolves
   declarations and signatures, and validates known stored layouts.
3. `check_project_bodies` visits bodies with an explicit checking context:
   enclosing signature, expected return, unsafe state, and generic/comptime regions.
   Intrinsic expression types and access categories are recorded once. Repeated
   requests reuse those results; contextual conversions and check failures live
   in separate tables.
4. `validate_typed_tables` verifies identities, source references, direct indexes,
   signature ranges, pending-check indexes, conversions, and issue causes.
5. `check_definite_assignment` (`assignment.jack`) checks definite assignment over
   the typed bodies, and from the same raise points whether each handler can
   run. It reads the tables and adds diagnostics, plus pending obligations for
   handlers that wait on comptime code or inferred errors; `finish_typed_project`
   validates the tables after it.

The tables enforce declaration/body/check completion order and belong to one
project. A required result missing from a supported production is an invariant
failure. `has_result` and `has_signature` express genuinely optional queries;
lookup exceptions must not be converted into speculative generic deferrals.

Borrow and pointer qualifiers carry a `SyntaxAccess` value plus the exact mode
token span. Only the parser decodes spelling. Recovery produces invalid syntax
for invalid qualifiers; syntax validation checks the typed value against source.

## Symbolic Architecture (In Progress)

The symbolic-model migration separates these responsibilities:

- `type_model.jack`: shared type, term, and substitution identities and shapes.
- `symbolic_storage.jack`: checked storage, structural hash interning with
  collision checks, immutable substitution bindings, and separate source origins.
- `type_terms.jack`: symbolic lowering and simultaneous substitution. Each term
  application is recorded once by input/environment/result. Composition never
  expands source origins: shared source occurrences and substitution applications
  remain independently queryable, without a cross-product of their locations.
- `type_support.jack`: shared source/declaration helpers, without body inference.
- `type_resolution.jack`: declared types, generic applications, and signatures.
- `type_relations.jack`: substitution of members, compatibility, storage legality,
  and error-payload rules.
- `typing.jack`: body traversal, contextual checks, flow, and refinement.
- `assignment.jack`: definite assignment (D17) over the typed bodies, mirroring
  `jack/definite_assignment.py`. It reads symbol targets, result types and call
  records, and reports the `assignment.*` diagnostics.

`TypeTables` owns symbolic storage. Value arguments and dependent extents now
refer to checked `TermId` values, not syntax-node identities. Parentheses and
integer spelling do not affect structural identity; arithmetic is not folded or
reordered. Separate source occurrences can share a term. Unevaluated computations
retain syntax and substitution dependencies, but sharing their identity is not
evidence that executing them twice yields equal values.
Computation operands retain their original symbolic dependencies. Applying a
substitution composes the captured environment instead of rewriting that basis;
only bindings needed by its free dependencies are retained. This preserves
composition through nested computations and avoids capturing unrelated receiver
or generic parameters.
Member substitution skips closed types and reuses a checked environment per
nominal type. This cache depends only on immutable canonical arguments and the
owning declaration, not body context, flow, or refinement. The typing benchmark
reports term, substitution, application, and structural-interning reuse counts
alongside its existing phase timings.

Primitive conversions retain their target type and operand without executing the
conversion. Struct literals retain their declaration identity and ordered fields;
each field includes its name and value. Equivalent expressions at different
locations share terms, while different field names or order remain distinct.
Aggregate dumps include the aggregate kind. Focused parsed-source projections
independently compare these representations with stage 0.

Terms are typed by structure, following the language's arithmetic rule: integer
literals are `i32`, operator operands must have exactly the same type, and only
boundaries convert. A binding has its symbol's declared type, a conversion its
target type, and an operator the type of its operands (`bool` for comparisons
and logical operators). `typed_value_argument` makes the boundary conversion of
a value argument explicit: a value bound to a comptime parameter of type `T` is
`conversion(T, value)` unless it already has exactly type `T`, with parameter
types that depend on earlier parameters substituted first. Integer literal terms
carry their type (`integer(value, type)`, `i32` in source). Binding evaluates the
conversion of an integer literal, as stage 0 does for comptime arguments: a
bare literal, or one explicitly converted to the parameter type, becomes a
literal of that type when it fits (`bound_literal`), so `f(3)` and `f(usize(3))`
bind the same value. Substituting a binding therefore never erases the
arithmetic domain of the operators that use it: `N + N` instantiated through a
`u8` and a `usize` parameter yields distinct terms. Only integer literals give
concrete extents (`literal_extent`); conversions written in source types stay
structural, as in stage 0 (`u8[usize(3)]` is not `u8[3]`), and arithmetic is
never folded.

Each successfully resolved call stores one immutable environment for its supplied
comptime arguments in the checked file/node index. Parameters, results, and
explicit error types reuse that environment, alongside the canonical owner
environment for methods. Runtime parameters are not substitution bindings.
`call-substitution` records expose the environment in type dumps. Final validation
checks environment ownership and requires its indexed node to be a call with an
intrinsic expression result. Contextual conversions and refinement are not cached
in this environment.

This foundation is not yet accepted as complete. Remaining work includes the
remaining conversion and aggregate forms, the substitution-limit decision in the
plan, dependency-linked obligation/dump integration,
and complete independent graph and cross-runtime acceptance. The concrete-checker
closure checklist below remains separate; this refactor does not close it.

## Differential Checking And Work Plan

This section is the handoff point between agents. Update the plan status and
findings whenever a step lands, in the same commit as the change.

### Differential Harness

Record-presence audits cannot show that the checker reaches the right verdict:
a missing rule leaves every required record in place. The differential harness
uses stage 0 as the oracle for language rules instead.

- `tests/bootstrap_differential_cases.py` holds curated single-file programs.
  Each states stage 0's static verdict (accept, or a rejection message) and the
  bootstrap contract: `Reject(code)`, or `Check(pending)` with the exact
  deferral reasons. A program stage 0 rejects may only complete in the bootstrap
  checker when `later_pass` names the stage-0 pass that owns the rule, such as
  comptime execution.
- `tests/test_bootstrap_differential.py` generates two tests per case. The
  stage-0 test always runs, through `CompilerDriver.backend_hir`, which performs
  every static stage-0 pass and executes only comptime code. The bootstrap test
  runs `--check-types`. A case with `gap` is a strict expected failure: fixing
  it reports an unexpected success until the marker is removed. A case with
  `decision` is skipped until the maintainer decides the language rule. The
  suite is part of `tests.run_bootstrap_checks fast`.
- `python -m tests.survey_bootstrap_differential REPORT [--executable PATH]`
  replays every single-file program that the stage-0 unit tests validate,
  accepted or rejected, through the bootstrap checker, and lists disagreements.
  It is an investigation tool, not a gate. Classify each disagreement by hand
  before adding a minimized case. It compares exit status only: also check the
  report for rejections that agree for the wrong reason, such as a syntax
  diagnostic on a program stage 0 rejects semantically. An internal failure
  aborts with a fatal-error report (E7) and so counts as a disagreement.

To retire a gap: implement the rule, remove `gap`, run the differential suite,
and add focused regressions to `test_bootstrap_typing.py` for variants the
corpus does not cover. Proposed diagnostic codes in gap cases are design
proposals; change them in the case if implementation shows a better name, since
codes become stable tooling identifiers once released.

### Findings

The first survey (2026-10-24, snapshot `e7bcc86`) replayed 226 accepted and 146
rejected stage-0 programs. Stage 0 accepted 15 programs that the bootstrap
checker rejected, and rejected 60 that the bootstrap checker reported as
complete or pending. Most of the latter are ownership, borrow and
comptime-execution rules owned by later passes. Step 2 closed every concrete
gap the survey found; the rules are summarized in the rule matrix and pinned by
the differential corpus.

No corpus gaps remain open. Step 3 closed the parser defects; see the plan.

Language decisions (2026-10-28), kept as the record; the `&init`, destruction and
zero-fill parts were superseded by D14 to D16 (see the Language Simplification Plan):

- Comptime methods, comptime method parameters and comptime fields are an
  unfinished feature, not a language rule. Both implementations reject every
  form, including comptime parameters on interface requirements; the bootstrap
  reports `unsupported.comptime-method`, `unsupported.comptime-method-parameter`
  and `unsupported.comptime-field`, a diagnostic family distinct from invalid
  programs. The reference lists them under current limitations.
- Declarations without an initializer create no value, for every type: a
  declared place is uninitialized until assigned, must be definitely assigned
  before use, and is destroyed only if initialized. Arrays are initialized with
  a list literal `[a, b, c]` (elements evaluated left to right, count equal to
  the declared length, resources allowed) or a repeat literal `[value; N]`
  (copyable value). Comprehensions were considered and deferred; per-index
  tables use comptime functions and incremental filling uses `MaybeUninit`.
  `u8[16] buffer;` no longer zero-fills.
- `&out T` is write access to an existing, initialized value; writing through it
  destroys the old value. `&init T` is a separate mode for initializing an
  uninitialized place: the callee must definitely initialize it on every normal
  return and destroys any partial initialization if it raises; the caller passes
  a definitely uninitialized place and owns an initialized one afterwards.
  Constructors become `init(&init self, ...)`, including the copy `init`; all
  17 source constructors currently use `init(&inout self, ...)` on zero-filled
  storage and must assign every field.

- Stage 0 no longer has a C backend. It could not treat arrays as values (array
  literals, array call results), nothing relied on it, and every behavioral
  test already ran on LLVM. LLVM is the only native backend; the interpreter
  remains the reference executor. Tests that only checked generated C text were
  deleted; rejection tests now go through `compile_to_hir`. `jack/c_runtime`
  stays: the LLVM backend links its `jack_std_io.c` helpers.

Implementation order (each step: reference, stage 0, bootstrap, parity tests):
1. **Done.** Array list and repeat literals, on the interpreter, LLVM, comptime
   and the bootstrap checker (`tests/test_array_literals.py` and the `array_*`
   corpus cases). A literal has no type of its own: semantic validation types it
   against a known array value target and HIR lowering mirrors those sites with
   `_expression_for_target`, without annotating the AST; the bootstrap infers
   `TypeDeferred.array_literal_context`, `check_array_literal` replaces it with
   the slot's type, and any literal still waiting at the end of checking reports
   `type.array-literal-context`. Fresh values no longer go through custom copies,
   borrowed call results are materialized in HIR, `_stage_effectful_operand`
   serves arguments, fields, payloads and elements, and partial moves check every
   container on the path rather than only the root type. Comptime arrays carry
   `element_type = None` until converted to the type they initialize. Borrowing
   a literal (`f([1, 2])` for `&in u8[2]`) is rejected for now; nothing needs it.
2. **Done.** `&init T` and the constructor migration, in `tests/test_init_parameters.py`
   and the `init_*` corpus cases. Stage 0's semantic pass tracks `&init` parameters in
   the ownership states (`uninitialized`, `possibly-uninitialized`), so field reads,
   partial assignment and returns are checked there; the bootstrap checker owns the
   syntax, the access relation, `type.invalid-constructor` and
   `type.invalid-init-argument`, and leaves definite assignment to its later ownership
   phase. Cleanup lowering gives an `&init` parameter drop flags used only on error
   paths; the interpreter's `_eval_initializing_call` does the same. `T x();` now runs
   `init` (`constructor_args` is `None` without constructor syntax). Decided:
   `x.init(...)` stays as an ordinary `&init` call; `self.method()` is rejected until
   every field is assigned (partial views may relax this later); `MaybeUninit` fields
   need no assignment. Callers are not checked yet: that is step 3, which also replaces
   the `R x;` zero value that `&init` arguments currently start from.
3. **Done.** Definite initialization, in `tests/test_definite_initialization.py` and
   the `local_*` and `global_*` corpus cases. A declaration without an initializer is
   tracked as `uninitialized` by stage 0's semantic pass, field by field for a struct
   without its own `deinit`; globals must be initialized because functions can read
   them at any time (`type.uninitialized-global` in the bootstrap). `&init` arguments
   must be definitely uninitialized, `&out` and `&inout` arguments must be initialized.
   HIR declarations say `initialized=False`; `initialized` no longer zero-fills them.
   Writes through `&inout`, `&out`, slices and dynamic indexes destroy the old value
   (`_hir_writes_live_value`, `_hir_stable_target` evaluates the target once); raw
   pointer writes do not. Catch handlers now start from the join of the states before
   and after the `try` body, which fixes the handler move bug except for a place moved
   and reassigned inside the body. Comptime variables are still zero-filled and their
   reads unchecked. The bootstrap's ownership phase will own the flow rules.

No `decision` cases remain. Resolved 2026-11-04, each with corpus cases and
`tests/test_unary_minus.py`:

- A formatted string with a runtime placeholder must be the whole argument of
  `print`; a constant one is an ordinary `str`. Stage 0's `_apply_expression` is now
  the single owner of the rule, which replaces a dozen call-site checks and a walker
  that missed print operands, nested strings and unary operands. The bootstrap
  reports `type.runtime-formatted-string`, using `constant_placeholder`.
- `const` globals are allowed as array extents and repeat counts; negative extents
  are rejected up front.
- Only `c_void` erases the referent of a borrow. No library code relied on `c_char`
  erasure.
- Stage 0 has unary minus for signed integers and floats. The parser folds a minus
  on a numeric literal into a negative literal, so contextual typing and range checks
  apply as they do in the bootstrap's `numeric_literal_target`. Negating an unsigned
  value is rejected in both implementations; the bootstrap used to accept it.
  Negating the minimum value raises on the interpreter and at comptime and wraps
  natively, the same as subtraction; arithmetic overflow as a whole has no language
  rule yet.

Integer arithmetic follows D18 and D19 in `design-decisions.md` (2026-11-08):
native code is unchecked, overflow wraps and explicit conversions truncate on
every backend, and the interpreter and comptime report only undefined behavior
(division by zero, `MIN / -1`, `MIN % -1`). Shared helpers: `wrap_integer`,
`divide_integers`, and `cast_builtin_value(..., truncate=True)` for explicit
conversions. The bootstrap accepts any integer literal in an explicit conversion
(`truncating_literal_conversion`). Tests: `tests/test_integer_arithmetic.py`. The
checked arithmetic of `72f6e86` was removed; its bug fixes stay (division rounds
toward zero everywhere, signed instructions for endian types, escaped `print`
labels, shift counts compared before narrowing, `-lm` for `frem`).

### Language Simplification Plan (2026-11-08)

Follows D13 to D19 in `design-decisions.md`. Each step lands as its own commit.

1. **Done** (`e7f1d8c`). Unchecked arithmetic: wraps and truncates everywhere; only
   undefined behavior is reported, by the interpreter and comptime.
2. **Done.** `len` returns `usize` for arrays, slices and `str`; slices store a
   `usize` length natively and in the C runtime. HIR lowering no longer re-types the
   `len` argument; it duplicated the semantic pass's result type.
3. Remove ownership (D15 to D17). Reordered 2026-11-08 so definite assignment is
   refactored once moves are gone instead of duplicated beside them:
   (a) **Done** (`690b632`). Shadowing locals get their own HIR names, since cleanup
   code copied to a scope exit refers to locals by name.
   (b) **Done in stage 0.** `defer` and `errdefer`: AST `Defer`, `HIRDefer`, cleanup
   lowering turns it into a `DeferredCleanup` entry copied to every exit (errdefers
   only to error paths); the interpreter keeps deferred statements on the scope's
   cleanup stack and `_raising` tells error exits apart; comptime blocks run them
   before their own value destruction. The semantic pass rejects `return`, escaping
   errors, and ownership or assignment changes inside a deferred statement. Tests:
   `tests/test_scopes.py`. The bootstrap parses `defer_statement` and
   `errdefer_statement` (each opens a lexical scope) and its checker reports
   `type.return-from-defer` and `type.raise-from-defer` through `deferred_context`;
   the rule against assigning outer unassigned variables is checked by its
   definite-assignment pass since (g) (`defer_*` corpus cases).
   (b2) **Done.** Type aliases (D21), a prerequisite for the arena migration.
   Stage 0: `CompileTimePass._type_alias_target` owns type-shaped initializers;
   alias bindings are recorded per scope frame (`declare_type_alias`), and a
   use spelled through one carries a `TypeAliasUse` on its `TypeReference`
   (provenance only, never identity) so `SemanticPass._require_type_visible`
   checks the alias's visibility instead of the target's.
   `_require_alias_names_visible` checks the initializer's names. Both parsers
   read slice, borrow, pointer and `bool` initializers as type syntax
   (`_type_binding_initializer`, `parse_type_binding_initializer`). Conversion
   calls through any type value resolve in `_resolve_type_value_conversion`;
   this fixed `T(x)` for primitive type parameters. A use-site array or slice
   suffix on a type that is already an array or slice is rejected instead of
   silently replacing the extent. Bootstrap: `spells_type` and
   `resolve_alias_target` (cached on the initializer node, so a bad target is
   reported once) in `type_resolution.jack`; `resolve_type_argument` handles
   array extents; `analysis.alias_base` resolves struct-literal fields and
   variants through aliases; `check_public_alias_names` reports
   `type.private-alias-target`. The LSP expands aliases in
   `_GraphIndexBuilder._expand_alias`. Tests: `tests/test_type_aliases.py`,
   `alias_*` corpus cases.
   (b3) **Done.** Shared allocators for the arena migration (option B):
   `AllocatorRef(A)`, `ArenaAllocator` and `CountingAllocator(A)` in
   `std.memory`; tests in `tests/test_allocator_library.py`, including an
   AddressSanitizer leak check. Foundations fixed with it:
   - Visibility follows spelling (`SpelledName`, which replaced the alias-only
     record): a type substituted for a parameter names nothing, and an
     instantiation names its generic and its type arguments. Library generics
     now accept types private to the caller (previously `Vector(Local, A)`
     failed with "Type Local is private" inside std), and a private type
     argument from another module is now rejected; arguments were not checked
     before.
   - Interface dispatch in the compile-time pass follows
     `active_type_constraints`: implementation methods of generic types get
     their field and parameter dispatch, and locals of a constrained parameter
     type dispatch, scoped to their block by `_apply_statements`.
   - The interpreter anchors `MaybeUninit` typed views at the byte offset where
     a pointer is cast, so allocations inside one block need only be aligned,
     not a multiple of the element size.
   - Comptime raw pointer values report "not implemented" instead of crashing.
   Known duplication, not addressed: the interpreter computes type sizes in
   `_interpreter_type_size` while `sizeof` uses the compile-time pass's
   `_layout_of_type`; typed views rely on the two agreeing.
   Until moves are removed (3d), each container receives its own handle.
   (c) **Done.** Implicit destruction is removed. Cleanup lowering only copies
   deferred statements to scope exits (`DeferredCleanup` exit actions; drop
   flags, drop functions, `&init` partial cleanup and destroy-on-assignment are
   gone); the interpreter scopes hold only deferred statements; comptime no
   longer calls `_destroy_value`; LLVM no longer destroys globals at exit.
   `deinit` is an ordinary method in both compilers (no special parse form,
   signature, receiver or call rules); until 3d, declaring it keeps a type
   move-only, which is also why `Allocation` keeps an empty `deinit`. The rules
   that existed only for destruction are gone: partial moves out of types with
   `deinit`, error payloads with `deinit`, whole-only initialization of such
   types. std: `void deinit(&inout self)` on `Vector`, `HashMap`, `Arena`,
   `ByteBuffer`, `StringBuilder`, `String`, `File` and `ArenaAllocator` releases
   only what the type owns. Tests of implicit destruction were deleted or turned
   into `defer` tests (`tests/test_defer_lowering.py` replaces
   `test_drop_functions.py`).
   (c2) **Done, landed with (c).** The bootstrap allocates everything from one
   arena: `bootstrap.memory` defines `Memory = AllocatorRef(ArenaAllocator)`;
   every owning struct (`SourceMap`, `NameInterner`, `Diagnostic`,
   `DiagnosticBag`, `SyntaxBuilder`, `ProjectOptions`, `FrontendProject`,
   `AnalysisState`, `SymbolicTables`, `TypeTables`) stores the handle it was
   constructed with, and code copies the nearest owner's handle; free
   functions without an owner take `Memory` explicitly. `main` and every test
   fixture create the arena and `defer arena.deinit()`, so the release tests
   (every malloc freed, including under injected allocation failures) hold.
   The maintainer chose one arena for everything over classifying scratch
   buffers. Measurements of the bootstrap checking itself, peak RSS: 120 MB
   before 3c (implicit release), 199 MB with a 1 MiB arena chunk, 166 MB once
   the arena frees dedicated chunks on deallocate, 127 MB with the chosen 4 KiB
   chunk (`bootstrap_chunk_size`), at unchanged speed. Found and fixed with it:
   std `canonical_path` leaked its scratch buffer and now takes an allocator;
   `read_to_end`, `read_to_string` and `finish_string` release their buffers
   on error paths; interpreter typed views are created lazily (`LazySlots`)
   and raw pointers compare by address; the bootstrap no longer treats
   untargeted intrinsic calls as mutating every refined place. The lexer
   generator stays on `SystemAllocator` because it runs at comptime.
   (d) **Done.** `move`, `Copyable` and move tracking are gone from both
   compilers. Stage 0: no `MoveExpression`/`HIRMoveExpression`, no
   `passing_mode`, no copy helpers or `_maybe_custom_copy`; definite assignment
   keeps only its own states (`moved`, `conditional` and "partially moved" are
   gone); comptime has no `moved_names` and copies of intrinsic resources alias
   them; a plain `match (value)` lowers to ownership `copy`. The interpreter
   copies every stored value, including `MaybeUninit.write` and union payloads,
   and `MaybeUninit` copies keep empty slots empty. Bootstrap: no
   `move_expression`, consuming flag, `move_flag`, copyability check kind,
   `structural_copyability` or `Copyable`/`move_field` builtins, and the
   diagnostics `type.non-copyable`, `type.match-ownership`,
   `type.explicit-move-argument`, `type.extern-c-move` and
   `type.invalid-parameter-contract` no longer exist. A receiver without a
   borrow type (`reset(self)`) is now a parse error in both compilers; the
   corpus records the former copy rejections as accepted programs. No copy
   restriction remains.
   `tests/test_copies.py` covers copy semantics on every backend;
   `test_ownership.py` was removed (its refinement test moved to
   `test_semantic_pass.py`).
   (e) **Done.** Borrows are plain pointers with an access mode (D16), in both
   compilers. `&init` is gone; `&out` takes its role for sized referents (the
   caller may pass any writable place, assigned or not; the callee starts
   unassigned, must assign before every normal return and may read once
   assigned), while an `&out` slice is write-only with no duty (decided
   2026-11-15). `jack/borrow_modes.py` owns the rule (`borrow_assigns_referent`,
   `borrow_can_read`); the bootstrap mirrors it in `borrow_permits_read`. Stage 0
   lost its borrow tracker (`BorrowAccess`, live borrows, conflict checks,
   return-origin summaries, about 1000 lines). What stays has explicit owners:
   `_require_place_access` (a borrow root or view field grants only its mode),
   `_is_borrowable` (only places and call results), and
   `_reject_temporary_referent` (a stored or returned explicit borrow cannot
   point into a by-value call result; reading a `str` field of a temporary
   copies its pointer). The bootstrap gained the same temporary rule as
   `type.temporary-borrow` and lost `type.invalid-init-argument`. Comptime lost
   its dynamic aliasing and escape checks; dangling uses are not detected
   anywhere (decided 2026-11-15). Fixed on the way: unassigned arrays reached
   through a slice or dynamic index were not checked when borrowed; method
   bodies did not restore the enclosing `&out` obligations; a comptime block
   returning a local crashed on a call left behind by (d). Tests:
   `tests/test_out_parameters.py` (was `test_init_parameters.py`) and
   `tests/test_borrows.py` (was `test_borrow_checker.py`), whose `accepts` cases
   record the analysis D16 removed; the corpus label `OWNERSHIP` became
   `DEFINITE_ASSIGNMENT`.
   (f) **Done.** Definite assignment is its own component (D17),
   `jack/definite_assignment.py`: `AssignmentState` (place states plus
   reachability), joins, the `&out` obligations (`Obligation`) and `TryContext`.
   The semantic pass reports program points and control-flow shape;
   `ownership_states`, `_statements_fall_through`, `_join_ownership_states` and
   the stale loop back-edge check (a move-era rule) are gone. Returns and raises
   end reachability; joins drop unreachable outcomes. Every raising operation
   (call, `raise`, `rethrow`) records its state with the innermost handler that
   catches each of its errors, before a call's `&out` arguments count as
   assigned; a handler starts from the join of those states, or from the state
   before the `try` when nothing reaches it (kept strict, so a missed raise point
   cannot hide an unassigned read). Conditions yield true and false states:
   `&&`/`||` evaluate the right operand on one outcome of the left (this fixed
   `bool b = c && check(x);` leaving `x` assigned), `elif` conditions run where
   earlier ones were false, and loops exit where the condition is false. Return
   obligations are checked after the return value is evaluated. Tests:
   handler, short-circuit and `elif` cases in `tests/test_definite_initialization.py`.
   (g) **Done.** The bootstrap checks definite assignment in
   `selfhost/bootstrap/assignment.jack`, run by `analyze_typed_project` after
   `check_project_bodies`. Same model as stage 0: places are a local or
   parameter, or one field of a struct tracked field by field (`MaybeUninit`
   fields exempt); joins drop unreachable paths; `&&`/`||` keep true and false
   states; `elif` and loop exits use the false state; a raising call, `raise` or
   `rethrow` records its state with the innermost handler catching each error
   (all enclosing handlers when the error is not known), before the call's
   `&out` arguments count as assigned; `len` and `raw` do not read the place
   they name; a call without a call record (typing already reported or
   deferred it) leaves bare places unchanged instead of guessing. Comptime
   regions are skipped (step 4). Diagnostics: `assignment.unassigned-read`,
   `assignment.partial-write`, `assignment.unassigned-out`,
   `assignment.deferred-write`. Every former `later_pass=DEFINITE_ASSIGNMENT`
   corpus case is now a `Reject`, and the label is gone. `has_lifetime` moved to
   `type_relations.jack` and `is_expression_syntax` to `type_support.jack` so
   the pass does not import `typing.jack`. Running it on its own graph found
   `freeze_lexer` filling unassigned arrays element by element (stage 0 never
   checked it because it only runs at comptime); it now assigns each array
   first.
4. **Done.** Comptime follows the runtime rules as it executes (D14; scope
   decided 2026-11-15). `ComptimeUnassigned` marks storage with no value:
   `_unassigned_literal` gives a declaration without an initializer (local or
   global) an unassigned value, a struct one per field (`MaybeUninit` fields
   exempt); `_declared_comptime_value` keeps intrinsic `Vector`/`StringBuilder`
   construction. `_require_assigned` reports reads (variables, members, indexes,
   slices, explicit borrows, by-value receivers); `_assignment_cell`,
   `_member_cell(writing=True)` and `CompileTimeScope.get(writing=True)` reject
   writes to part of an unassigned value; a sized `&out` argument binds without
   a read (`assigning_borrow`) and `_open_for_assignment` lets an unassigned
   struct be assigned field by field; `_require_out_parameters_assigned` checks
   `&out` parameters and `&out self` after a normal return. Methods bind `self`
   as a borrow with their own access mode (`_self_borrow`), and writes through
   read-only borrows are rejected. Stage 0's semantic pass still never sees a
   generic specialization used only at comptime; the bootstrap checker covers
   generic bodies statically. Tests: `tests/test_comptime_assignment.py`; the
   fixtures that relied on zero fill now assign whole values, the opaque-handle
   tests obtain their handle from a registered extern, and the bootstrap lexer
   constructs its comptime allocators.

Next, as of 2026-11-20, in the order proposed to the maintainer:
- Error handling (D22, decided 2026-11-28). Each step lands as its own commit,
  in stage 0 and the bootstrap together where the language changes:
  (E1) **Done.** Per-function error ABI, no language change. A raising
  function's result carries `%jack.error.payload.<size>.<align>`, a union sized
  for the largest error in its own set (`_payload_type`); tags stay
  program-wide. A raise carries the error value itself, and `_convert_payload`
  reinterprets it through a stack slot wherever it crosses into another layout:
  a caller's result, a bound handler variable, or the function's local error
  slot, which uses the union of every error type because it lives in the frame
  and also receives errors from inlined callees. In the bootstrap executable,
  1,208 of 1,351 raising functions now return a 1-byte payload, 24 return 4
  bytes, 113 return 8 and 6 return 16, instead of 64 bytes each; the
  unoptimized IR grew by 3% (17.3 MB) from conversions on error paths. Fixed on
  the way: the interpreter tagged a raised union by its Python class, so no
  handler caught it. Tests: `tests/test_error_abi.py` (every conversion, on the
  interpreter and natively at -O0 and -O2), plus the LLVM emission and
  validation tests.
  (E2) **Done.** A handler that no reachable point in its `try` body raises
  into, and a second handler for the same error, are rejected. Reachability
  comes from the raise points definite assignment already records: in stage 0
  the errors each handler received in its `TryContext` (`_validate_try`), in
  the bootstrap `check_handler_reached` in `assignment.jack`
  (`type.unreachable-handler`), where a raised state now keeps its error;
  duplicates are `report_shadowed_handlers` in `typing.jack`
  (`type.duplicate-handler`).
  The bootstrap waits where stage 0 decides after comptime: a handler reached
  only by an inferred error set defers as `inferred_errors`, and a `try` body
  with a reachable comptime statement defers its unreached handlers as
  `comptime_value`. Catch clauses now carry their own spans, so stage 0 reports
  at the handler. Comptime blocks are checked as they execute (D14), so the
  rule does not reach a `try` inside one. Code fixed: one dead handler in
  `bootstrap/types.jack` (`FrontendProject.name` raises
  `ProjectReferenceError`, not `NameReferenceError`); std, the examples and the
  benchmarks had none. Tests: `HandlerReachabilityTests` in
  `tests/test_error_effects.py` and the differential `handler_*`,
  `second_handler_for_an_error` and `rethrow_reaches_the_outer_handler` cases.
  (E4, done before E3: a named set in a `catch` is a handler for several
  types, so the sets build on it) **Done.** `catch A, B { }` and `catch { }`.
  A catch clause holds a list of error types, empty for the catch-all, in both
  trees (`CatchClause.error_types`, `HIRCatchClause.error_types`, the
  bootstrap's `catch_clause(name, error_types, body)`); only a single type can
  bind (`parse.invalid-catch-binding`). Each error goes to the first handler
  that catches it: `TryContext` in stage 0 and the bootstrap keeps each
  handler's received states and errors, so reachability is checked per listed
  type, a catch-all must receive an error, a handler after it is rejected, and
  `rethrow` raises the errors the handler received (the bootstrap's typing
  pass computes them from the body's flow, `add_received_errors`).
  Stage 0's `HandledErrors` and the bootstrap's `catches_all` let a catch-all
  handle undeclared errors; comptime inference and execution, the interpreter
  and LLVM dispatch (an `or` of tag tests, or an unconditional branch) follow
  the same order. Cleanup lowering now ends a `try` that lets errors escape
  past pending cleanups with one catch-all instead of one handler per error.
  Tests: `tests/test_error_handlers.py` (static rules; dispatch on the
  interpreter, natively at -O0 and -O2, and at comptime) and the differential
  `*catch_all*`, `handler_for_several_errors` and `error_listed_*` cases.
  Found on the way and fixed in its own commit: a bare `comptime try` could
  not catch an error raised inside a function it calls, only one inside a
  `comptime { }` block could (`CompileTimeExecutor.propagates_errors`).
  (E3) **Done.** Named error sets, `errors Name { ... }`, with the
  maintainer's decisions recorded in D22. Stage 0: `jack/error_sets.py`
  expands sets first in the compile-time pass, so later passes see error
  types only; each expanded error is spelled through the set
  (`SpelledName(kind='Error set')`), so visibility applies to the set where it
  is used and to its members where it is declared; a handler keeps what it
  listed as `CatchClause.items` (`CaughtItem`), and `_validate_try` requires
  one error per item. The semantic pass checks a set's errors like any listed
  error and reports a set used as a type; the LSP indexes sets (kind
  `errors`), the emitter writes them, and VS Code highlights them. Bootstrap:
  `error_set_declaration` syntax and `SymbolKind.error_set`;
  `expand_error_set` and `collect_catch_record` in `type_resolution.jack` fill
  new tables (`ErrorSetRecord`, `CatchRecord`, `CatchItem`) during
  declarations; a signature holds the union of its `raises` list, and typing
  and assignment read handlers from their catch records (`item_shadowed`,
  `handler_catches`). Codes: `type.error-set-cycle`, `type.duplicate-error`,
  `type.invalid-error-set-member`, `type.private-error-set-member`,
  `type.invalid-catch-binding`, `parse.empty-error-set`. Found on the way:
  `rethrow` must raise what reached its handler, not everything it lists, now
  in both compilers; the syntax dump writes modifiers through one helper
  instead of eleven copies. Tests: `tests/test_error_sets.py` (declarations,
  uses, dispatch on every backend and at comptime, modules, the LSP) and the
  differential `error_set_*` cases.
  (E5) **Done.** The expression form `call() catch E => fallback`, with the
  decisions recorded in D22. Stage 0: `CatchExpression` and `CatchArm` (an arm
  is a kind of `CatchClause`, so set expansion and the handler rules apply to
  it) through the parser, loader, comptime pass (application, inference and
  execution), semantic pass (`_catch_expression_type`, sharing
  `_require_handlers_reached` with `try`), HIR (`HIRCatchExpression`, whose
  call prelude stays inside so the arms handle its errors), cleanup lowering
  (an arm's `return` runs the pending cleanups; its `raise` is the
  statement's error, which the statement's guard cleans up after), the
  interpreter, LLVM (a handler of its own around the call, with a result
  slot), the emitter, `print` labels and the LSP. An arm's `return` leaves the
  enclosing function from inside an expression as `ArmReturn` in the
  interpreter and `ComptimeArmReturn` at comptime. Bootstrap: `catch_expression`
  and `catch_arm` syntax, arm bindings in analysis, catch records for arms,
  `handled_flow` shared by `try` and catch expressions, `check_catch_fallbacks`
  (`type.incompatible-fallback`, `type.invalid-fallback`), and
  `check_handled` in assignment.jack for both forms. Codes:
  `parse.catch-without-call`. Tests: `tests/test_catch_expressions.py`
  (parsing, rules, every backend, comptime, the LSP) and the differential
  `catch_expression_*` and `catch_arm_*` cases.
  (E6) **Done.** Module-level `fatal`, with the decisions recorded in D22.
  Stage 0: `FatalDeclaration` (contextual `fatal`, sets expanded by
  `jack/error_sets.py`); the semantic pass accepts an unlisted, unhandled
  fatal error of the current module and records where it becomes fatal
  (`fatal_sites`, from the call, constructor, `raise` or `rethrow` being
  checked); inferred sets leave fatal errors out (`_without_fatal`), and at
  comptime a fatal error is a compile error no handler catches. HIR calls,
  raises and rethrows carry `fatal_errors`/`fatal_site`, and
  `fatal_crossings` (a fixed point over the static call graph) gives the
  functions a fatal error can leave, which keep the error return convention;
  cleanup lowering counts them as raising (`FATAL_ERROR`) and marks its own
  catch-alls (`HIRCatchClause.cleanup`). The interpreter raises
  `JackFatalError`, which handlers do not catch but which runs errdefers; LLVM
  marks the tag (`FATAL_TAG`), lets source catch-alls and `_` arms pass it, and
  reports it at the top through `jack_fatal`, also from a `main` it can leave.
  Bootstrap: `fatal_declaration` syntax, the module's fatal errors by file
  (`FatalError`, `is_fatal`), and the rule in `require_error`. Tests:
  `tests/test_fatal_errors.py` (rules, propagation and the report on every
  backend, comptime, modules) and the differential `fatal_*` cases.
  (E7) **Done.** The bootstrap and benchmarks use `fatal` and named sets, with
  the decisions recorded in D22. `std.memory` names
  `pub errors StorageError { CapacityError, LayoutError, AllocationError }`,
  which 32 of std's own clauses now use. Each bootstrap module declares fatal
  the invariant errors it names, `BoundsError` and `StorageError`; `IoError`,
  `Utf8Error`, the lexer specification errors, `ParseFailed`, `ParseIntError`
  and `KeyNotFoundError` stay recoverable. The migration dropped fatal errors
  from clauses outside interface implementations and removed handlers that only
  translated one fatal error into another; a `try` left without handlers was
  inlined unless its body defers work or declares a name the function spells
  elsewhere. Four handlers that used an invariant error to signal absence
  became presence queries (`FrontendProject.declares_symbol` and
  `has_occurrence`, `SymbolicTables.has_original_source`), and `main` no
  longer turns internal errors into locationless diagnostics. Bootstrap
  counts before and after: `raises` clauses 758 and 123, entries 2,905 and
  136 (114 of them `Utf8Error`), `try` statements 127 and 19, handlers 162 and
  24, handlers that only translate 111 and 4, and 795 fewer lines; the
  benchmarks lost 28 of 33 handlers. The four translations left turn a
  `KeyNotFoundError` from `HashMap.get` into an invariant failure. Size
  against 4a6b8db: O0 IR 18,023,343 to 18,216,569 bytes (+1.1%), O0 binary
  6,864,328 to 6,946,552 (+1.2%), O2 IR 24,634,295 to 24,760,523 (+0.5%), O2
  binary 3,018,288 to 3,125,016 (+3.5%). Most of the growth is the 1,498
  fatal sites, each with its report string (about 85 KB at O2), since the
  functions they cross keep the error return convention; clauses cost no code.
  Self-check at O2, pinned to one core, median user time of 15 runs: 1.75 s
  before and 1.88 s after (+7%), on the same input as on each build's own
  sources; peak memory 156.6 and 148.1 MB. The time goes to one loop:
  `legal_storage` scans every inherent member of the project for each nominal
  type (84 million iterations here), and in the new build LLVM spills nine
  registers on that loop's hot path instead of only where a member is found.
  The pressure comes from the loop-carried `TypeCompatibility`, which SROA
  splits into about 35 byte-sized values. Both causes predate E7 (see the
  member-scan item below). The frontend benchmarks agree (`run.py`, pinned,
  each tree on its own sources, since the benchmark programs resolve module
  roots from the working directory): parser 20.0 and 18.4 ms on the same
  `parser.jack` over 25 runs, project phases 0.445 and 0.438 s, and typing
  1.819 and 1.918 s on `bootstrap/main.jack`, all of it in the declare phase
  (0.343 to 0.473 s), which checks storage through `legal_storage`. The
  default typing fixture is too small to measure: every phase rounds to zero.
  Found on the way, fixed in 282fd90: report sites embedded absolute paths,
  and calls whose errors become fatal tested each error, which kept accessors
  from being inlined (see D22). Tests that checked a rejection by catching an
  invariant error now run it as a probe that must end the program with the
  expected error at the expected function (`tests/fatal_probes.py`, with the
  isolated interpreter runner returning a fatal report as a result), on the
  interpreter and natively; allocation-failure tests require the failure to be
  fatal and every allocation released. Negative checks for the removed
  internal diagnostic codes now check that no fatal report appears.
- `MaybeUninit`, deferred until after 3c: decide whether it stays a language
  item now that nothing is destroyed and definite assignment runs everywhere.
- Fixed after the 2026-11-20 documentation pass: `std.io.close` took the file
  by value, so since 3d the caller's copy still said it was open and the
  documented `close` then `deinit` pattern closed the handle twice (glibc
  aborted natively). It now takes `&inout File`, does nothing on a closed
  file, and every caller defers `deinit`
  (`test_close_then_deferred_deinit_releases_the_file_once`). The
  `benchmarks/frontend/*.jack` programs used the pre-3c bootstrap API; they now
  create their arena like the bootstrap entry point, and the typing benchmark
  also times the definite-assignment pass.
- The concrete-checker closure checklist below.

The survey on the step-2 build reports one program stage 0 accepts that the
bootstrap rejects: the `use` parser defect. Re-checking harvested acceptances
through every static stage-0 pass exposed entry-point rules the bootstrap does
enforce: an entry module's `main` must be `i32 main(&in str[] arguments)`
without explicit errors, and a typed `main` cannot coexist with runtime
top-level statements. The step-2 follow-up implements them. The remaining
disagreements are comptime-execution and interface-conformance rules owned by
later phases.

### Plan

Steps are dependency-ordered. Each lands as its own commit with focused
regressions and an update to this section.

1. **Done.** Differential harness, survey tool and initial corpus.
2. **Done.** Concrete rules found by the survey:
   - Runtime dependencies. A per-node comptime region index in `TypeTables`,
     filled once from syntax by `mark_comptime_regions` using
     `opens_comptime_region` and `opens_comptime_child`, is the single source
     for comptime positions: comptime statements, declarations and functions,
     generic arguments and array extents. `CheckingContext.comptime_region`
     derives from it. `symbol_is_runtime_value` treats variables, parameters and
     pattern bindings as runtime unless marked `comptime` or declared in a
     region. Term lowering and `validate_comptime_name` report
     `type.runtime-dependency` instead of deferring as `comptime_value`.
   - Phases. `validate_call_phase` reports `type.comptime-only-call` and
     `type.runtime-only-call`; C externs at comptime remain a comptime-execution
     concern. `validate_comptime_value_use` reports
     `type.comptime-value-at-runtime` for aggregate, opaque and memory comptime
     values read whole in runtime code; projections, assignment targets and
     arguments bound to comptime parameters are exempt through
     `CheckingContext.runtime_value_exempt`. `validate_comptime_assignment`
     reports `type.unmarked-comptime-assignment`. Comptime `print` accepts any
     value.
   - Borrows. Initializers, struct-literal fields and returns of borrow type
     need a value whose intrinsic type is a borrow; only call arguments borrow
     implicitly. Explicit `&inout`/`&out` borrows require a writable place
     (`type.mutable-borrow-required`). `c_void` borrows erase their referent.
   - Declarations. Extern variables must declare the C ABI. Module-level
     declarations, constants and computed types inside function bodies or
     blocks report `resolve.nested-declaration` during indexing. Type bodies are
     blocks in the syntax tree; `body_scope` treats a block directly inside a
     type or implementation as a member body. The endian and raw builtin types
     are registered for name resolution.
   - Interface obligations. Implementations record an `interface_obligation`
     whose dependency is the interface reference, and arguments for constrained
     generic parameters record one at the argument. The complete bootstrap graph
     now reports these (435 at the step-2 commit) instead of completing silently.
   - Entry point (follow-up). `FrontendProject.entry_module()` records the
     module loaded from the requested path, set once by
     `load_module_graph_into` rather than inferred from load order.
     `validate_entry_point` checks that module's `main` signature
     (`type.invalid-entry-point`; a bare `raises` defers as `inferred_errors`)
     and rejects runtime top-level statements beside it
     (`type.entry-runtime-statement`). Other modules may declare `main`.
   Verification of step 2 and its follow-up: the complete acceptance suite
   (343 tests, 55 minutes) reported four failures, all diagnosed. Two fixtures
   expected completion for valid implementations, which now carry a
   conformance obligation; `test_concrete_body_is_complete` declared an invalid
   entry-point `main`; and the full-graph binding comparison exposed a
   pre-existing harness defect, where the stage-0 projection located repeated
   dotted segments such as `next.next` at their first occurrence. The fixtures
   and `bootstrap_binding_normalization.py` were corrected and the affected tests
   re-ran green (133 tests). The full Python discovery run remains outstanding.
3. **Done (parser part).** Parser recovery:
   - `use` is an implementation-body entry only, parsed by the implementation
     entry loop (`parse_guarded_block` with `implementation_entries`); elsewhere
     it is an ordinary identifier, as in stage 0.
   - Statements starting with `(` are assignment or call statements, since no
     type starts with `(`.
   - Recovered nodes stay inside their parents. A missing token has an empty
     `missing_span` immediately after the previous token, with line and column
     computed from the source map; `node_extent` gives nodes that consumed no
     tokens that span, and `expect_identifier` owns the identifier-or-missing
     pattern. Before this, any recovery at end of input after trailing
     whitespace failed tree validation with an unlocated `syntax.invalid-tree`:
     330 of 1,856 truncated prefixes of five checked-in sources, none after.
     The nesting limit therefore reports a located `parse.nesting-limit`.
     `test_truncated_sources_with_trailing_whitespace_recover_with_locations`
     covers this. The bootstrap's 128-level bound is a documented `divergence`
     case: stage 0 has no explicit bound.

   Deferred, with analysis:
   - Substitution limits. The `depth >= 128` checks in `type_terms.jack` raise
     `ProjectReferenceError`, an invariant failure, fatal since E7. With
     default options they are unreachable from source: substitution depth
     tracks syntactic nesting, which the parser bounds first (verified with
     nested generic templates and nested calls in array extents up to the
     parser limit). They become
     reachable only when `ProjectOptions.set_parser_options` raises the parser
     limit above 128, because the two bounds are independent constants. Decide
     between deriving the checker's bound from the configured parser limit and
     reporting `type.substitution-limit` as a recoverable, located diagnostic;
     the latter changes the error contract of every substitution entry point.
   - Member scans. Ten loops in `typing.jack`, `type_relations.jack` and
     `assignment.jack` find one owner's members by scanning every inherent
     member of the project, which is quadratic in the number of declarations.
     In the self-check, `legal_storage` alone runs 84 million iterations, and a
     small code change elsewhere moved register spills onto that loop's hot
     path and made the whole check 7% slower (E7). Members are recorded in
     declaration order (`add_inherent_member`); a range per owner in
     `FrontendProject` would give those loops their owner's members directly.
     Separately, the loop-carried `TypeCompatibility` becomes about 35 byte-sized
     values after SROA, so union values with payloads put pressure on
     registers wherever a loop carries one; that belongs to how stage 0 lays
     out unions and needs its own measurement.
   - Origin index. `add_origin`, `original_source` and `application_source` in
     `symbolic_storage.jack` scan linearly, making origin recording quadratic.
     Measure origin counts and time on the bootstrap graph before replacing them
     with an index keyed by term, node and environment.
4. **Done.** Typed terms. The defect: substituting a typed binding with an
   untyped literal erased the arithmetic domain, so a `u8` and a `usize`
   instantiation of `i32[N + N]` interned as the same type and an assignment
   between them was accepted, while stage 0 rejects the `u8` arithmetic. Storing
   a type in every operator term would have duplicated the checker's expression
   typing; instead, terms are typed by structure and value arguments carry
   explicit boundary conversions (see Symbolic Architecture). Regressions:
   `test_substituted_values_keep_their_parameter_types` and
   `test_bound_literals_give_concrete_extents`. Builtin integer widths now come
   from one table (`integer_width`, `integer_signed`, `integer_raw`) used by
   literal range checks, primitive families and extents.
   Verified with the typing, differential, artifact and cross-runtime typing
   acceptance suites and the symbolic-storage conformance fixture; replaying the
   439 harvested and corpus programs changed only the verdicts of the
   assignment fix below.
   Found on the way and fixed separately: assignment through a writable borrow
   compared the value with the borrow type instead of its referent, rejecting
   `a = b` for `&inout P a` and `&in P b` (differential
   `assignment_through_writable_borrow_*`).
5. **Done.** Dependency-linked obligations. An obligation's dependency is a
   `PendingDependency`: unresolved syntax, an unevaluated term, or a type that
   depends on generic, computed or interface information. Dependent results
   (`TypeDependency.pending`, `TypeCompatibility.dependent`) carry the term or
   type that caused the deferral from the point where it is detected, so
   obligations no longer map terms back to template syntax through
   `source_for`. Previously an initializer waiting on a substituted extent
   recorded itself as its dependency, and layout obligations named the
   template expression shared by every instantiation; now each names its own
   term, which comptime evaluation can later use to resolve exactly the checks
   waiting on a value. Results converted from a deferred `TypeResult` carry no
   link (`unlinked`) and depend on the checked syntax, as before; validation
   rejects unlinked or foreign stored dependencies. Dumps print
   `syntax START END`, `term ID` or `type ID`. Statuses, reasons and
   deferral counts are unchanged on the corpus, the harvested programs and the
   bootstrap graph. Regression: `test_obligations_link_to_the_terms_they_wait_for`.
   `source_for` remains as a tested capability for locating substituted terms.
6. Full acceptance on a frozen snapshot, as described in the closure checklist.

Notes for later steps: interface conformance itself remains outside this
checklist, so the `interface_obligation` count is expected to stay until that
phase exists.

Separate stage-0 defects, deliberately kept out of these commits:

- Fixed in 3f: `_validate_try` started catch handlers from the join of the states
  before and after the `try` body. Handlers now start from the states at the
  raising operations that reach them.
- No longer applicable since 3c (D15): three defects about destroying old values
  on assignment (destruction before evaluating the right-hand side, no
  destruction through borrows or dynamic indexes, and inconsistent destruction
  of zero values). Nothing is destroyed implicitly, and declarations without an
  initializer create no value.
- Fixed in 3f: `_statements_fall_through` judged reachability syntactically and
  treated every `raise` as leaving the function. Reachability is now part of the
  definite-assignment state.

## Rule Matrix

| Rule | Stage 0 contract | Bootstrap coverage | Regression |
| --- | --- | --- | --- |
| Declared names and types | Resolve to original declarations | Primitive/nominal identities; symbolic generic/computed types | `test_invalid_declared_type_takes_precedence`, `test_std_memory_generic_value_arguments` |
| Stored layouts | Reject infinite inline recursion | Substituted concrete struct/union/array cycles; indirection stops traversal; expansion bounded at 128 | `test_concrete_stored_layout_cycles_are_rejected`, `test_instantiated_layouts_substitute_fields_before_cycle_detection` |
| Initializers | Validate destination compatibility and literal range | Variables, fields, constants; declared types survive errors | `test_field_and_constant_initializers_are_checked`, `test_integer_literal_range_boundaries` |
| Calls | Signature fixes arity and borrow contracts | Direct calls and concrete inherent methods; generic substitution remains partial | `test_concrete_call_arguments_and_arity_are_checked`, `test_concrete_methods_check_receiver_and_explicit_arguments` |
| Access | Immutable places cannot be written or mutably borrowed | Assignment, mutating receivers, implicit call borrows and explicit `&inout`/`&out` borrows on known names, fields, indexes and dereferences | `test_immutable_fields_and_constants_reject_assignment`, `test_mutable_methods_and_implicit_borrows_require_writable_places`; differential `writable_borrow_of_*` |
| Explicit borrows | Stored and returned borrows are explicit; calls borrow implicitly | Initializers, struct-literal fields and returns of borrow type need a borrow-typed value; `c_void` borrows erase their referent | Differential `borrow_initializer_requires_explicit_borrow`, `implicit_borrow_to_*_c_void_parameter` |
| Definite assignment (D2, D17) | A read, a part write, a deferred write and a normal return need the places involved assigned | Locals, sized `&out` parameters and `self`, struct fields tracked one by one; control-flow joins, short-circuit outcomes, raise points per handler | Differential `local_*`, `out_*`, `handler_*`, `short_circuit_*`, `loop_exit_*`, `rethrow_after_*`, `defer_assigns_outer_unassigned`, `array_element_of_uninitialized_array` |
| Borrow modes (D16) | A borrow is a pointer with an access mode; no lifetime, escape or aliasing analysis | `&inout` serves `&in` and `&out`; a sized `&out` is readable (definite assignment decides when), an `&out` slice is write-only; constructors declare `&out self`; `&init` is not a mode; a stored or returned explicit borrow cannot point into a by-value call result | `test_receivers_must_be_typed_borrows`; differential `out_*`, `init_*`, `*_borrow_of_temporary`, `str_field_of_temporary_is_copied`, `overlapping_writable_borrows`, `returned_borrow_of_local` |
| Comptime positions | Comptime code and type arguments cannot depend on runtime bindings | Syntactic comptime region index; runtime variables, parameters and pattern bindings report `type.runtime-dependency` in terms and comptime regions | Differential `runtime_*`, `comptime_parameter_as_array_extent`, `local_declared_in_comptime_block` |
| Phases | Comptime-only values and callables stay at comptime, runtime externs at runtime | Comptime extern calls, host extern calls, whole aggregate comptime values and unmarked comptime assignments in the wrong phase | Differential `comptime_*`, `runtime_extern_called_at_comptime`, `unmarked_assignment_to_comptime_variable` |
| Declaration placement | Module-level declarations, constants and computed types only at module level | Indexing reports nested forms in bodies and blocks; member bodies are exempt | Differential `*_declared_in_*`, `constant_declared_in_function` |
| Entry point | An entry module's `main` is `i32 main(&in str[] arguments)` and excludes runtime top-level statements | Signature, explicit errors and top-level statements of the entry module only; inferred errors defer | `test_entry_point_rules_apply_only_to_the_entry_module`; differential `entry_point_*`, `legacy_top_level_program` |
| Interface obligations | Implementations conform; constrained arguments satisfy their interfaces | Recorded as `interface_obligation` deferrals; conformance checking is a later phase | Differential `implementation_conformance`, `*constraint*`, `*constrained_type_application` |
| Numeric context | Intrinsic type is distinct from conversion | Literal range checks and separate initializer/call/assignment/return conversions | `test_contextual_conversions_preserve_intrinsic_literal_types` |
| Statements | Conditions are boolean; returns match signatures | Basic operators, assignments, conditions and conservative return paths, including unsafe blocks | `test_conditions_returns_assignments_and_operators_are_checked`, `test_nonvoid_fallthrough_is_reported`, `test_unsafe_block_preserves_return_flow` |
| Qualifiers | Mode follows syntax, regardless of trivia | Typed modes with exact source spans | `test_qualifier_comments_and_whitespace_do_not_change_access` |
| Analysis effects | Checking does not execute source | Comptime execution remains pending | `test_comptime_body_is_not_executed` |
| Symbolic compatibility | Dependencies are not concrete mismatches | Four-way compatible/incompatible/dependent/invalid checks; independent concrete errors remain visible | `test_symbolic_checks_defer_without_hiding_concrete_errors` |
| Generic members | Supplied owner arguments determine field/method types | Lazy type-argument substitution through nested nominal, array, slice, borrow, and pointer types; no body specialization | `test_generic_field_and_method_types_use_supplied_arguments`, `test_substituted_generic_members_reject_concrete_mismatches` |
| Slices | Result refers to the container's element type | Array and slice receivers, including borrowed receivers; concrete non-containers are errors | `test_slice_uses_element_type_not_container_type`, `test_non_container_slice_is_an_error_not_pending` |
| Index operands | Read integer values through readable borrows | Borrowed integer counts are not mistaken for non-integers | `test_borrowed_integer_index_is_read_as_a_value` |
| Union comparisons | Only fieldless unions support equality | Concrete equality and rejection of payload equality/ordering | `test_fieldless_union_equality_is_concrete`, `test_payload_union_equality_and_fieldless_ordering_are_rejected` |
| Union construction | Variant results have the owning union type | Fieldless values and payload construction with argument count/type checks | `test_union_variant_values_and_construction_are_concrete`, `test_union_variant_construction_checks_payloads` |
| Matches | Concrete matching is exhaustive and typed | Variant lookup, payload bindings, duplicate/unknown/unreachable arms, exhaustiveness, exact expression results, statement return paths | `test_concrete_match_validation`, `test_match_payload_bindings_are_typed_before_arm_bodies`, `test_statement_match_return_paths_are_checked` |
| Bare calls | Inherent members require a receiver | Ordinary functions and builtins retain lexical precedence over inherent fields/methods | `test_bare_calls_do_not_bind_inherent_members`, `test_member_fields_do_not_shadow_bare_function_calls` in `test_bootstrap_analysis.py` |
| Call capabilities | Writable borrows may weaken, never strengthen | `inout` to `in`/`out`, and a sized `out` to `in` (definite assignment decides when); writable slice arguments preserve their storage capability | `test_borrow_capabilities_can_weaken_but_not_upgrade`, `test_writable_slice_arguments_preserve_container_access` |
| Intrinsics | Contracts determine types without executing operations | `len`, `sizeof`, `alignof`, raw pointers and `MaybeUninit`; scalar conversion arity and range checks | `test_builtin_length_contract_and_result_types`, `test_builtin_conversions_validate_arity_categories_and_ranges` |
| Type-query arguments | Layout queries and pointer casts parse type syntax, not ordinary values | Borrow/pointer/array query syntax matches stage 0; reject incomplete generic queries, direct layoutless types and non-value `len` arguments | `test_layout_query_type_syntax_matches_stage0`, `test_layout_queries_reject_values_callables_and_incomplete_types`, `test_length_rejects_types_and_callables_without_generic_deferral` |
| Generic calls | Supplied arguments substitute signatures, not bodies | Type arguments and literal comptime array extents; arithmetic remains symbolic | `test_generic_function_calls_substitute_type_arguments_without_specializing_bodies`, `test_literal_comptime_arguments_substitute_array_extents` |
| Unsafe contexts | Unsafe calls and raw memory operations require permission | Unsafe functions/blocks, dereference, pointer and storage operations | `test_unsafe_calls_and_pointer_reads_require_unsafe_context` |
| Nullability | Nullable pointers require evidence before use | Contextual null; binding/projection-aware branch and short-circuit facts; mutation invalidates facts | `test_nullable_pointer_refinement_is_binding_and_branch_local`, `test_field_refinement_distinguishes_owners_and_mutating_calls` |
| Explicit errors | Calls, raises and rethrows must be handled or propagated | Explicit sets and nested catch contexts; inferred sets remain pending | `test_explicit_errors_are_caught_or_propagated`, `test_generic_bodies_still_check_independent_explicit_error_contracts` |
| Fatal errors (D22) | In a module declaring X fatal, an unhandled, unlisted X needs no handler; it reaches no handler elsewhere | Fatal errors by module file; `require_error` accepts them | Differential `fatal_*`, `listed_fatal_error_propagates`, `other_errors_stay_checked`; `tests/test_fatal_errors.py` |
| Error sets (D22) | A set stands for the union of its members wherever errors are listed; no cycles, repeats or private members of a public set | Lazy expansion with cycle detection; signatures hold the union; catch records keep each listed item | Differential `error_set_*`, `public_error_set_lists_private_error`, `empty_error_set`; `tests/test_error_sets.py` |
| Catch expressions (D22) | A call's errors go to its arms like handlers; a fallback converts to the call's type; an arm may raise or return | Catch records for arms, `handled_flow`, `check_catch_fallbacks`, `check_handled` | Differential `catch_expression_*`, `catch_arm_*`, `catch_needs_a_call`; `tests/test_catch_expressions.py` |
| Handlers (D22) | Each listed type, and one error of each listed set, is reached from a reachable raise point in its body, first handler first; a catch-all is last and receives an error | Raise points from definite assignment; duplicates by known type; inferred sets and comptime statements defer; catch-all rethrow from the body's flow | Differential `handler_*`, `second_handler_for_an_error`, `rethrow_reaches_the_outer_handler`, `catch_all_*`, `error_listed_*`; `tests/test_error_handlers.py` |
| Struct literals | Every field is initialized exactly once with a compatible value | Completeness, duplicates, contextual literal ranges and substituted field types | `test_struct_literal_fields_are_complete_and_contextually_checked`, `test_generic_struct_literals_check_substituted_field_types` |
| Copies (D15) | Every value copies as bytes; there is no copyability check and no `move` | Plain parameters, assignments, union payloads and plain matches accept types declaring `deinit`; receivers must be typed borrows | `test_plain_parameters_and_copies_accept_types_declaring_deinit`, `test_substituted_parameters_accept_types_declaring_deinit`, `test_plain_match_on_an_owned_place_copies_it`, `test_receivers_must_be_typed_borrows`; stage-0 `tests/test_copies.py` |
| Release calls | Nothing is destroyed implicitly; `deinit` is an ordinary method | Explicit calls, including under `defer`, check like any method call | `test_deinit_is_called_explicitly_like_any_method`; stage-0 `test_types_with_deinit_copy_and_release_only_explicitly` |
| Constructors | Initialization obeys the inherent constructor signature | Arity, contextual arguments and explicit error propagation | `test_constructor_contracts_and_explicit_errors` |
| Views | Field modes restrict access without changing intrinsic field types | Concrete structural view compatibility, readable/writable field projections | `test_concrete_views_preserve_field_modes` |
| Symbolic extents | Identity follows resolved names and expression structure | Parentheses ignored; repeated bound names/operators reuse identities; no arithmetic folding or commutativity | `test_symbolic_array_identity_uses_bindings_and_ignores_parentheses`, `test_array_extents_have_intrinsic_integer_types` |
| Contextual receivers | Interface `Self` is symbolic; implementation `Self` names its target | Implicit receivers and explicit `Self` resolve concrete targets or generic patterns, preserving the implementation's parameter identities | `test_interface_receivers_have_contextual_self_types`, `test_implementation_self_resolves_to_its_concrete_target`, `test_implementation_signatures_match_independent_projection` |
| Implementation targets | Patterns declare comptime parameters; targets are owned nominal types | Concrete-target field checking, generic parameter categories, invalid storage targets and self-dependent target rejection; conformance remains deferred | `test_implementation_self_substitutes_generic_target_arguments`, `test_invalid_implementation_targets_are_not_deferred`, `test_implementation_self_is_not_a_valid_recursive_target` |
| Generic arity in concrete positions | Generic templates require arguments before use as stored or error types | Validate implementation targets, nested nominal arguments, qualifiers, arrays, returns, explicit error sets and catches; bare qualifier names remain usable for complete applications | `test_bare_generic_implementation_targets_require_parameters`, `test_stored_types_require_complete_generic_applications`, `test_error_types_require_complete_generic_applications` |

Except where noted, named regressions are in `tests/test_bootstrap_typing.py`. The matrix describes
verified coverage rather than promising every expression form in these families.

Pending reasons retain their existing meanings: `computed_type`, `comptime_value`,
`generic_body`, `inferred_errors`, `interface_obligation`, `dependent_member`,
`dependent_match`, and `dependent_expression`. Each obligation names its source,
check category, and dependency. Resolving a provisional binding removes its
expression obligations and updates the deduplication index. In particular,
non-literal symbolic value substitution, computed members, inferred error sets,
and interface satisfaction remain unfinished. Remaining concrete declaration and
intrinsic gaps are implementation work, not legitimate deferrals.

### Closure Checklist

- Finish non-literal value substitution through nominal applications and array
  extents, preserving symbolic expressions without folding or executing them.
- Finish the concrete contract audit, including nominal generic-parameter
  modifiers, compound layout queries (arrays, views and `MaybeUninit`), and the
  documented intrinsic/call-category matrix. Unsupported concrete checks are
  errors or implementation gaps, never generic deferrals.
- Extend independent projections from focused fixtures to full-project
  signature types, conversions and resolved targets. Establish semantic-check
  coverage beyond record presence and justify every pending category by its
  actual dependency and focused regression.
- Freeze the resulting code and run clean full Python discovery, complete
  bootstrap/runtime acceptance, Node and packaging checks. Refresh measurements
  on that final snapshot. Earlier passing subsets do not close this gate.

Interface conformance, inferred-error computation, comptime execution,
specialization and HIR lowering remain outside this checklist.
Unknown internal state is not a legitimate pending reason.
The bootstrap graph now returns status 3 without type diagnostics. Its computed
and generic dependencies still require later phases. This is a regression gate,
not full acceptance: exhaustive check coverage, remaining declaration contracts,
and independent full-graph type/conversion/target comparisons remain outstanding.
Effective call records and recorded control-flow outcomes
are implemented. Non-null facts remain separate from intrinsic types; branch
joins intersect facts on falling-through paths, including guard-return patterns.
Known nested errors already handled by an inner catch do not make unrelated
outer handlers reachable.
Flow records separately track whether fallthrough itself is dependent. An
inferred error set does not hide an otherwise known missing return. Unknown
handler reachability produces an `inferred_errors` flow obligation; a wildcard
match can establish return coverage even while its scrutinee type remains pending.
See `test_inferred_errors_do_not_hide_known_fallthrough`,
`test_unknown_handler_reachability_has_a_precise_flow_dependency`, and
`test_generic_wildcard_match_has_known_return_coverage`.
Implementation bodies now resolve `Self` to their target rather than keeping it
opaque. Generic target patterns retain their own parameter identities, even when
the parameter names differ from those on the struct. Independent signature
projection distinguishes those instances from symbolic interface requirements.
Direct specialized headers such as `Box(i32) implements ...` are rejected:
stage 0 accepts parameter-declaring patterns, not that syntax. Implementation
targets now require every generic parameter, including when no method mentions
`Self`. Storage and error checks also reject incomplete applications nested
inside other arguments or qualifiers. Bare generic names remain available as
qualifiers for complete applications; this is not a global ban on template names.
Implementation conformance and the broader intrinsic/call-category audit remain
unfinished.

The explicit-error audit also corrected `parse_spec` in the lexer generator to
declare `BoundsError` from vector reads. This was a source contract omission,
not a reason to suppress independently known errors in generic bodies.

## Development And Acceptance

```sh
.venv/bin/python -m tests.run_bootstrap_checks fast
.venv/bin/python -m tests.run_bootstrap_checks acceptance
.venv/bin/python -m unittest discover -s tests
# The same tests with one process per module (13 minutes instead of 34, measured on 16 cores).
# From a clean worktree of a commit, it leaves the working tree free for edits.
git worktree add --detach /tmp/jack-verify HEAD
(cd /tmp/jack-verify && "$OLDPWD/.venv/bin/python" -m tests.run_parallel)
npm --prefix vscode-jack test
npm --prefix vscode-jack run package:vsix
```

The fast suite runs artifact-registry, focused LLVM `-O0` typing cases and the
stage-0 differential corpus.
Acceptance retains complete bootstrap corpus and interpreter/native coverage.
`tests/test_bootstrap_typing_acceptance.py` also exercises required-result
failures, phase misuse, foreign identities, table movement, and obligation
deduplication/removal through the interpreter and the LLVM backend. Focused
concrete and dependent checking also runs the native build at `-O2`.
Builds are reused across test classes within a process, for immutable inputs and
identical entry/root/stub/backend/optimization/debug/toolchain/extern settings.
Fixture files and interpreter snapshots remain isolated. Builds that assert
saved-artifact behavior own their directories and bypass the shared registry.
Failed builds propagate and are never cached; artifacts are deleted at exit.

### Test Cost

The frontend (loading, comptime evaluation, HIR lowering) does not depend on
the backend, optimization level, debug information or toolchain.
`CompilerDriver.compile_frontend` returns it with its comptime dependencies;
`lower_backend_program` and `emit_executable` produce each native build from a
copy, and `compile_executable` composes them. The bootstrap artifact registry,
`test_symbolic_types`, `test_bootstrap_frontend`, `test_hash_map_library` and
`test_cleanup_error_traversal` lower each program once and share it between the
interpreter and every native configuration, removing about a minute of
duplicated frontend work per extra build of a program that imports the
bootstrap stack. Coverage and assertions are unchanged.

Until 3c, implicit destruction dominated native build cost: on 2026-10-24 the
symbolic-storage fixture took 1,355 s to build with LLVM at `-O2`, and the
bootstrap's IR was 32 MB, mostly inline field destruction repeated at every
cleanup site. Generated drop functions and one error-cleanup path per raising
statement (both since removed with implicit destruction) brought `clang -O2` on
the bootstrap from 207 s to 60 s. Since 3c, cleanup lowering only copies deferred
statements to scope exits, so that cost is gone; reconsider only if new
measurements show cleanup dominating again.

Type dumps include `checking` counters and separate `conversion`, `refinement`,
`flow`, and `access` records. `call`, `call-parameter`, and `call-error` expose
effective substituted contracts while retaining the original signature identity.
Type records now include primitive names, structural components, or nominal
declaration locations. Typed occurrences and signatures include result type IDs;
ordered `parameter` records expose type and borrow/comptime contracts, and
`signature-error` records expose declared error types. These IDs
are local to the dump, not persistent semantic identities.
Final validation checks structural type components, nominal argument ranges,
symbol kinds, source references and signature-parameter identities. Type
interning is restricted to the declaration/body builder phases. The native and
interpreter invariant fixture rejects a foreign type embedded inside an array,
not only a foreign top-level lookup.

`tests/bootstrap_type_coverage.py` independently classifies every syntax variant
and audits reachable syntax against required declaration types, intrinsic
expression results, value/place access, callable signatures and statement-flow
records. The complete bootstrap graph passes this presence audit. Namespace
qualifiers are explicitly exempt from runtime value results. A negative fixture
removes intrinsic records to verify that the audit detects missing work.
This is not yet exhaustive semantic-rule coverage or an independent correctness
comparison of the recorded types. Dump-based matching uses source byte spans;
distinct nodes sharing a span cannot be distinguished by this audit. Compiler
table validation checks node identities separately.

The type-query audit found a bootstrap parser defect: `sizeof`, `alignof` and
pointer `cast` arguments used ordinary expression parsing, rejecting compound
types that stage 0 accepts. These calls now parse type syntax. The independent
binding adapter records their arguments as type uses while preserving ordinary
generic-call argument roles. Focused binding comparisons and the full-graph
binding/identifier audit pass with these roles; no language syntax was added.

`tests/bootstrap_type_projection.py` independently validates concrete fixtures
with stage 0 and compares expression types by UTF-8 byte range, including
non-ASCII string literals. It also projects concrete and type-parameter-dependent
signatures without executing bodies, and compares every bootstrap source
signature's parameter contracts, error-set declaration, and unsafe/extern markers.
This contract comparison is not a full symbolic-type comparison: value-dependent
generic arguments and full-graph signature types remain outstanding acceptance work.
Focused concrete fixtures also compare contextual initializer, assignment, return
and plain-call conversions against stage 0's validated compatibility checks.
Source types come from intrinsic results, not destination types. A separate
observer compares concrete function/method/field targets and match-pattern variants
against stage 0's semantic decisions, including chained receivers and intermediate
field projections. Both comparisons use original declaration locations and UTF-8
byte spans; neither executes comptime. They are not yet full-project comparisons.

Two findings of an earlier destructor audit are resolved: explicit `deinit`
calls are ordinary since D15, and stage 0 gained unary minus with D10, so both
parsers accept negative literals.
`test_intrinsic_expression_checks_are_once_per_node` asserts structure, not time.
Use `benchmarks/frontend/run.py --mode typing` for separate loading, indexing,
resolution, declaration, body, and validation measurements. Clocks live in the
benchmark harness, and build time is reported separately. Reports are written
under ignored `benchmarks/results/`; timings are informational.

### Measurements

These predate D1 and step 3 and need refreshing on the frozen snapshot. An
earlier C `-O2` three-run benchmark analyzed 28 bootstrap modules (962,490
source bytes, 108,162 syntax nodes) with zero type diagnostics. It recorded 654
types, 1,045 signatures, 80,926 results, 300 obligations and 7,057 conversions.
There were 62,681 expression checks and 237,597 analysis requests. Median CPU
times were 0.158s loading, 0.064s indexing, 0.121s resolving, 0.524s collecting
declarations, 1.311s checking bodies and 0.018s validating. The separate build
took 89.69s. The report is in ignored
`benchmarks/results/frontend/typing-c.json`. Counts and timings are informational;
they do not justify every obligation or establish milestone completion. The
different backend and source snapshot make this unsuitable for a direct speed
comparison with the previous LLVM measurement below.

The previous optimized Linux benchmark, before the instantiated-call audit,
analyzed 28 bootstrap modules (947,299 source
bytes, 106,755 syntax nodes) with no type diagnostics. It recorded 671 types,
1,040 signatures, 79,864 results and 350 outstanding obligations. Three-run
median CPU times were 0.435s loading, 0.086s indexing, 0.165s resolving,
0.999s collecting declarations, 1.098s checking bodies and 0.030s validating.
These measurements do not establish semantic completion or timing guarantees.
The benchmark executable took 197.16s to build, independently of those analysis
times. Reports are in ignored `benchmarks/results/frontend/typing-llvm.json` and
`typing-graph-llvm.json`.

### Verification Status

On 2026-11-15 the complete suite, run module by module with `tests/run_parallel.py`
from a clean worktree of `5c66cf0`, passed 1,270 tests with no failures or errors
(the LLDB smoke test skips when LLDB is unavailable). The extension's Node tests
passed on 2026-11-20; VSIX and Python packaging were not rerun. The closure
checklist's frozen-snapshot gate also needs those and refreshed measurements.

Earlier, a clean consolidated run passed 388 tests in 245.09s against an unchanged,
previously built LLVM executable: 125 focused typing cases, 261 neighboring
semantic/compiler/editor regressions, and two independent binding tests. It
includes complete bootstrap required-record coverage and the full-graph
binding/identifier comparison. All six runtime acceptance tests also passed in
1,248.39s, including builds: table invariants, 16 contextual fixtures, generic
arity, implementation `Self`, intrinsic categories, and optimized concrete
checking. They retain interpreter/C/LLVM parity at `-O0` and representative
native `-O2` comparisons. Optimized C and LLVM checker builds took 102.51s and
202.44s respectively. A separate four-test parser run passed checked-in
source normalization, focused grammar, deterministic malformed-input mutations
and recovery. Node tests, VSIX packaging and Python source/wheel packaging also
passed, as did the five artifact-registry unit tests. VSIX packaging required
network permission and retains the existing
missing-license warning. These results are not a full Python discovery run.

The preceding clean consolidated run passed 382 tests in 346.20s, including builds:
120 focused typing cases, 261 semantic/compiler/editor regressions, and a
four-fixture generic-arity comparison through interpreter, C and LLVM at `-O0`.
The new storage check was additionally rerun with slice and raw-pointer cases
against both frozen native executables; all three new test methods passed in C.
The preceding 379-test snapshot included six implementation-`Self` parity
fixtures. The bootstrap graph still returns status 3 without type diagnostics.
Independent comparisons cover implementation signatures, concrete targets and
contextual conversions as well as the earlier focused type/signature fixtures.

Before the implementation-`Self` audit, the three broader acceptance tests
passed interpreter/C/LLVM parity and representative native `-O2` cases. The five
new call-contract/comparison tests also passed against a frozen C executable.
Node tests, VSIX packaging and Python source/wheel packaging passed in the
preceding continuation. The previous full-graph name-binding/identifier-coverage comparison
and frontend benchmark passed. Optimized and full acceptance must be rerun on
the final snapshot; these checks do not establish milestone completion.

The long Python discovery run completed 750 tests with one failure and one skip.
It had imported an earlier signature adapter before the variable-expression
type-argument fix. That failure and the subsequent flow regressions pass in
the clean focused runs. The skip was the optional LLDB
smoke test because LLDB was unavailable. Logs are retained under ignored
`benchmarks/results/frontend/`.
