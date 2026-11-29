# Jack Self-Hosting Sources

This directory contains compiler components written in Jack. The Python
compiler remains the stage-0 bootstrap compiler while these modules are brought
up and checked against it.

`bootstrap.lexer` is the first differential component. It tokenizes a borrowed
byte slice into `Vector(Token, A)` and records byte offsets plus line and column
provenance in `bootstrap.source.SourceSpan`. The allocator is supplied by the
caller. Like every bootstrap module, the lexer declares storage failures fatal
(D22): a failed allocation ends the compiler with a fatal-error report.
Its token kinds and scanner tables are generated at compile time from
`bootstrap/jack.tokens`. Ordinary Jack code reads and parses the specification,
constructs a Thompson NFA, determinizes it, and freezes dense immutable DFA
tables. The runtime scanner uses maximal munch and declaration order to break
equal-length ties. String and comment rules dispatch to small handwritten
stateful handlers.

`bootstrap.main` is a separately compiled executable. It reads a UTF-8 Jack
source file, prints the numeric token stream to stdout, and writes deterministic
diagnostics to stderr. Build and run it from the repository root with:

```sh
jack --backend llvm -O2 selfhost/bootstrap/main.jack --module-root selfhost -o jack-bootstrap
./jack-bootstrap examples/vector.jack
```

Human diagnostics are the default. Differential tools can request the stable,
escaped record format without changing token stdout:

```sh
./jack-bootstrap --diagnostic-format stable examples/vector.jack
```

`bootstrap.source.SourceMap` owns source paths, UTF-8 contents, and line-start
tables. Its opaque IDs remain stable while the map is alive, including across
internal growth and movement. Spans and displayed positions are byte-oriented;
tabs expand to four spaces only while rendering excerpts.

`bootstrap.diagnostics.DiagnosticBag` owns diagnostics, labels, and notes. It
preserves insertion order, deduplicates matching code/source/offset tuples, and
reports entries omitted by its configured cap. Labels may refer to different
source files. Dotted lowercase diagnostic codes are stable tooling identifiers;
human wording is not part of the compatibility contract. The stable renderer
emits indexed `diagnostic`, `label`, `note`, and `omitted` tab-separated records
and escapes backslash, tab, carriage return, and newline in all text fields.

The token dump remains numeric for stable differential testing and lexemes
remain in the source buffer. Comptime table construction uses ordinary Jack
code and word-based DFA state sets. The parser consumes the same tokens and
reports recovery through the structured diagnostic bag.

## Compact syntax tree

`bootstrap.parser` targets the current Python parser grammar. The typed syntax
representation in `bootstrap.syntax` covers declarations, types, borrow
contracts, control flow, matches, and expressions, including embedded formatted
string expressions. This is a compiler AST, not a lossless formatting tree or
a semantic model.

`bootstrap.frontend.FrontendContext` owns both the shared `SourceMap` and all
completed `ParsedFile` values. Construct it with `frontend_context(memory)`; standalone
source maps use `source_map(memory)`. These factories allocate checked process-local
identities; storage obtained any other way, such as raw zeroed memory, is not a
valid source map.

Each file owns its tokens, one heterogeneous node arena, a flat child-link
table, and roots. `SyntaxData` has node-specific payloads: binary nodes name
their operator, left, and right children; functions name parameters, return
type, raises types, and body. Kinds are derived from payload variants rather
than stored independently. Optional children use explicit absent/present
links. Names and literal spellings remain source-backed; operators and
declaration modifiers have typed values.

The context returns opaque `ParsedFileId` and file-qualified `NodeRef` values.
Public context lookups check their identity and bounds. Copying the context
preserves references; reparsing appends a new file identity and retains old
trees for the life of the context. References do not own storage: access always
requires the live owning context. Completed files expose only read operations;
the separate builder API is used during parsing.

The frontend `parse_recovering(context, source, tokens, diagnostics)` entrypoint
returns a `ParsedFileId`, registering a structurally validated partial tree with
category-specific invalid nodes alongside later valid declarations.
`parse_strict` raises `ParseFailed` without registering a file when parsing
encounters errors, even if the diagnostic bag is full or deduplicates them.
Unrelated diagnostics already in the bag do not reject a valid file.
An allocation failure ends the compiler, so no partially built tree is ever
registered.

Recovery preserves owner delimiters and guarantees progress. Recursive parser
entrypoints share a nesting limit of 128; the `_with_options` APIs accept
`ParserOptions(limit)` to change it. Formatted-string subparses use bounded
token streams with absolute byte spans. List construction shares a single
scratch vector with nested checkpoints instead of allocating each list.

Before registration, a structural validator checks source bounds, named child
categories, required children, list ranges, reference validity, and reachable
tree ordering/acyclicity. Parser error state is independent of diagnostic
capacity. Compiler semantic resolution and HIR lowering are deferred.

Request a deterministic syntax dump with:

```sh
./jack-bootstrap --dump syntax examples/vector.jack
```

Syntax output uses preorder IDs independent of arena indexes. `root`, `node`,
`field`, `value`, and `child` records describe source ranges and named edges
such as `left`, `parameters`, and `body`. Child indexes are local to their role.
The default remains `--dump tokens`, preserving existing lexer differential
workflows. Diagnostic and dump options may appear in either order.

## Project Analysis Foundations (In Progress)

`bootstrap.names` provides an owned insertion-ordered name interner. Its private
open-addressed hash index never determines public iteration order. `NameId`
values survive growth and movement; lookups reject default, out-of-range, and
foreign-interner identities. Names are copied into owned UTF-8 storage, and
failed insertion leaves existing IDs and text valid. Construct the interner
with `name_interner(memory)`.

`std.path.canonical_path(A, path, allocator)` resolves an existing path,
including symlinks, into a UTF-8 string allocated from `allocator`; its scratch
buffer is released before it returns. Relative paths use the process working directory. The
lower-level `canonical_path_into` accepts caller-owned byte storage and returns
the required length; undersized buffers are left untouched. Neither API scans
directories or invokes a shell. Empty or NUL-containing paths are rejected.

All bootstrap storage comes from one arena (`bootstrap.memory.Memory`, an
`AllocatorRef(ArenaAllocator)`): the entry point creates it, hands the handle to
the factories above, and releases everything with `arena.deinit()`.

`bootstrap.project` now owns checked project storage. `project_options(memory)` sets
ordered roots/stubs, parser options, and a default diagnostic maximum of 100.
`project_builder(memory)` constructs a `ProjectBuilder` owning its frontend context,
interner, modules, import edges, symbols, scopes, and reference occurrences.
Builder insertion checks identities and source ranges before modifying tables.
`finish_project` takes the builder, which must not be used afterwards, and returns a
read-only `FrontendProject`; copying the project preserves all IDs. Public lookups reject foreign and out-of-range IDs.

Import edges distinguish requested names, effective stub replacements, aliases,
and pending/resolved/invalid targets. Scopes retain parent, module, symbol owner,
and source locations. Symbols retain source contracts and support poisoning;
occurrences retain checked syntax references, spans, roles, and explicit
resolved/deferred/invalid states. Error state is independent of diagnostic-bag
capacity, and rebinding maintains the deferred count.

Invalid references carry a checked `IssueId` into project-owned diagnostic
records. Failed aliases and selective imports reuse their originating issue,
while unrelated unknown names still receive separate diagnostics. Issue records
survive diagnostic omission and project movement. Loading, parsing, indexing,
and resolution share the project's diagnostic budget; the caller's bag may
impose a smaller display limit. Repeated issues do not increase omitted counts.

`bootstrap.modules.load_module_graph(memory, entry, options, diagnostics)` builds the
recovering transitive import graph without executing comptime code. Search uses
the canonical entry directory followed by explicit roots, trying `.jack` before
`.jk` in each root. The self-hosted loader does not add a standard-library root;
callers must supply `jack` when importing `std.*`. Stub replacement is one-step,
and the last override for a requested name wins.

Files are deduplicated by canonical path and named modules by effective name.
Cycles, missing files, mismatched identities, and header/import ordering errors
produce diagnostics without stopping independent branches. Malformed headers
retain unnamed, incomplete module records; malformed imports retain unresolved
edges and never supply guessed paths. Dotted names are reconstructed from tokens
so whitespace and comments do not change their identity. Parsing and graph errors
remain recorded even when the caller's diagnostic bag is full.

`bootstrap.analysis.analyze_project(memory, entry, options, diagnostics)` composes the
loader with declaration indexing, import binding, lexical scopes, and source-name
resolution. It indexes declarations in intact regions of recovered files and
continues through independent modules after errors. Builtins have non-source
symbols; inherent, interface, and implementation members remain distinct.
Resolved uses point to the original declaration, including selective imports.
Receiver-dependent and computed members carry explicit deferral reasons instead
of guessed bindings. This pass does not execute comptime code.

The executable exposes the recovering project analysis separately from its
unchanged token and syntax dump modes:

```sh
./jack-bootstrap --check-names --module-root selfhost --module-root jack selfhost/bootstrap/main.jack
./jack-bootstrap --check-types --module-root selfhost --module-root jack selfhost/bootstrap/main.jack
./jack-bootstrap --dump modules --module-root selfhost --module-root jack selfhost/bootstrap/main.jack
./jack-bootstrap --dump symbols --module-root selfhost --module-root jack selfhost/bootstrap/main.jack
./jack-bootstrap --dump types --module-root selfhost --module-root jack selfhost/bootstrap/main.jack
```

`--module-root` and `--stub REQUESTED=REPLACEMENT` are repeatable in project
modes. The symbol dump uses traversal-ordered IDs, not process identities.
It includes escaped `issue ID CODE PATH START END MESSAGE` records; invalid
`reference` records end with the corresponding issue ID. Locationless issues
use `-` for the path and zero offsets.
`issue_label ISSUE_ID LABEL_INDEX PATH START END` records retain related locations.
Exit status 0 from `--check-names` means no authoritative module or name errors;
it does not mean the program type-checks or compiles. The initial `--check-types`
pass interns canonical primitive and nominal identities, records generic
arguments and callable signatures, and checks concrete field access,
initializers for variables, fields, and constants, direct call arity and
arguments, numeric literal ranges in initializers/calls/assignments/returns,
assignment and return compatibility, boolean conditions, basic operators,
integer indexes, concrete matches and payload bindings, and straight-line/branch/match
return paths. Type and callable identifiers are not
misreported as deferred value expressions. A concrete typed function can
therefore return status 0. Some concrete rules are still missing, so status 0
does not yet prove that stage 0 would accept the program; the known cases are
listed in `tests/bootstrap_differential_cases.py`. Status 3 means diagnosed-error-free work is genuinely
pending, such as generic/computed dependencies, dependent members and match
payloads, inferred error sets, or comptime execution. Unsupported concrete rules
are remaining implementation gaps, not legitimate reasons for deferral.
Comptime statements are recorded as pending and are never executed.
`--dump types` emits deterministic type, signature, source-backed occurrence,
pending-obligation, and check-error records. Occurrences distinguish values,
places, type names, and callables. Each pending record includes its check kind,
source range, deferral reason and dependency: a syntax range
(`syntax START END`), an unevaluated term (`term ID`) or a dependent type
(`type ID`), with IDs referring to the dump's `term` and `type` records. A deferred expression is
represented by one deduplicated obligation; completeness is computed from that
obligation table rather than separately recounting deferred occurrences.
Stable diagnostics include deferred-work counts grouped by reason.

This remains a partial type checker, not proof of compilation validity. Concrete
by-value recursion through struct fields, union payloads, and fixed arrays is
rejected; pointer, borrow, and slice edges stop layout traversal. Layouts that
depend on unevaluated generic arguments remain pending. Concrete instantiated
fields use lazy substitution during layout checking. Nullable pointers use
binding- and projection-aware non-null facts in branches and short-circuit
conditions; mutation invalidates those facts. Unrefined concrete dereferences
and incompatible returns are errors, not pending work. Field access works for known struct receivers;
concrete inherent method calls are checked. Supplied owner type arguments are
lazily substituted into field, method and function types; supplied literal
comptime values also substitute array extents without arithmetic evaluation.
Struct literals check field completeness, duplicates and substituted types.
Unsafe calls and unchecked memory operations require an unsafe context; known
explicit error sets are checked against callers and active handlers.
Constructors validate arity, substituted arguments and explicit errors. Values
copy as bytes (D15), so there is no copyability check and no `move`. Effective
generic function, constructor and variant parameters are checked again after
substitution. `deinit` is an ordinary method (D15):
explicit calls are accepted, and only constructors keep a special signature.
Interface receivers retain symbolic `Self`; implementation receivers
and explicit `Self` types resolve to their target, including parameter-declaring
generic patterns. Invalid and self-dependent targets are diagnosed. Implementation
conformance remains deferred. Flow records account for falling-through paths and
reachable handlers; non-null facts are intersected at branch joins.
Stored types, error payloads and implementation targets require complete generic
applications, including nested arguments and borrowed or pointer-qualified types.
Remaining declaration rules, interface coherence, dependent match checking and
other expression forms remain unfinished.
Definite assignment runs after typing (`bootstrap.assignment`); from the same
raise points it rejects a handler nothing in its `try` body can reach, and the
typing pass rejects a second handler for the same error and a handler after a
catch-all (D22). Named error sets expand during declarations: a signature holds
the union of its `raises` list and each handler keeps a record of what it lists
(`CatchRecord`). A catch expression is checked like a `try` around its call,
and its fallbacks convert to the call's type. In a module with `fatal X;`, an
unhandled, unlisted X needs no handler. Comptime
execution, specialization, and HIR lowering are later passes; borrows have no
lifetime or alias validation (D16). Status 1 means diagnosed
errors, and 2 means invalid invocation. An internal failure (a broken
invariant, an index out of bounds or a failed allocation) is fatal in the
bootstrap's modules: it aborts with a report naming the error and where it
became fatal (D22). `--diagnostic-format stable` is available for
machine-readable diagnostics.

The checker now uses typed syntax qualifiers, direct file/node result indexes,
symbol-indexed signatures, and a single contextual body traversal. Intrinsic
expression results are reused; contextual conversions remain separate. Pending
checks are deduplicated with the standard-library hash map while ordered vectors
keep dumps deterministic. See [the rule matrix and development workflow](../docs/selfhost-type-checking.md)
for verified coverage, pass invariants, and fast versus complete test commands.
The complete bootstrap graph now returns status 3 from `--check-types` without
type diagnostics. This regression gate does not establish full type acceptance:
exhaustive check coverage and independent full-graph type/conversion/target comparison
remain outstanding, along with the remaining concrete rules.
An independent syntax-classification audit now verifies required declaration,
expression, access, signature and statement-flow records across the full graph.
That audit proves record presence, not complete semantic-rule correctness.
Layout queries and pointer casts now parse compound type arguments consistently
with stage 0; their name occurrences are recorded as type uses.
Concrete match checking now validates variants, payload arity, duplicate and
unreachable arms, exhaustive coverage, and expression-arm types before completion.
Provisional payload-binding obligations are removed once their types resolve.
Focused independent stage-0 comparisons verify concrete expression types and
concrete/type-parameter-dependent signatures using canonical declaration locations
and UTF-8 byte spans. A separate original-source projection compares every
bootstrap callable's parameter contracts, declared error-set shape and
unsafe/extern markers. Full-graph symbolic signature types and full type acceptance
remain outstanding. Symbolic array extents now use checked structural `TermId`
values, with separate source origins and immutable substitution environments.
Arithmetic remains unfurled and parentheses do not change identity. The symbolic
architecture migration is still in progress; its remaining gates are listed in
the type-checking document rather than counted as concrete-checker completion.

## Verification And Measurements

`tests/test_bootstrap_lexer.py` compares independently normalized Python ASTs
and bootstrap dumps for checked-in examples, standard modules, bootstrap
sources, and focused grammar fixtures. It compares structure, names, types,
contracts, modifiers, and operators, with UTF-8 conversion for root ranges and
direct absolute-span assertions for embedded expressions. Parentheses and
stage-0 representation differences are normalized explicitly.

Malformed fixtures and deterministic token deletions check rejection,
retained declarations, bounded diagnostics, and termination. Focused syntax
and recovery cases compare interpreter and LLVM output at `-O0` and native
`-O2`. Frontend API tests exercise context movement, cross-context rejection,
reparsing, strict failure with full diagnostic bags, and injected allocation
failures. Each rejection of an invalid handle or tree is a probe that must end
the program with the expected fatal error, raised where expected
(`tests/fatal_probes.py`); an injected allocation failure must be fatal and
still release every allocation. These tests establish structural parity on the
tested corpus, not semantic correctness or equivalence for every possible
malformed input.

`tests/test_bootstrap_analysis.py` compares source-level bindings against an
independent stage-0 AST projection that reparses original files without running
comptime. Its complete bootstrap-graph check matches every reference by
canonical declaration location, role, and UTF-8 byte span. An exhaustive syntax
classification accounts for identifier tokens across all loaded modules,
including formatted expressions; recovered invalid regions are classified
individually. Focused cases test each deferral reason, poisoned dependencies,
visibility, and comptime non-execution. The interpreter and LLVM agree on
focused valid and malformed project dumps at `-O0` and native `-O2`.

In a local three-run LLVM `-O2` measurement recorded on 2026-10-14
(`f2c8dbc`), the graph contained 27 modules,
83,010 syntax nodes, 7,262 symbols, and 46,148 occurrences, with no authoritative
name errors. Median CPU times were 0.304 s loading, 0.056 s indexing, 0.088 s
resolving, and 0.022 s validating; the separate compiler build took 91.5 s
alongside acceptance work.
Deferred occurrences included 6,133 receiver-dependent members, 16
computed-type members, and 1,835 pattern variants. The corpus contains no
generic-type or comptime-selection deferrals; focused fixtures verify both.
The graph has grown since. These measurements are informational, not frozen
counts or proof of type correctness. Neither `--check-names` nor `--check-types` executes comptime code.

See [the frontend benchmark](../benchmarks/frontend/README.md) for parser-only
throughput, node layout, retained storage, and scratch high-water measurements.
Cold comptime lexer generation is measured separately.
