# Jack Design Decisions

This document records the key decisions about the language, its standard
library and its compiler, and why they were made. `language-reference.md`
describes what the language is. This document describes why, and what is still
being decided. `selfhost-type-checking.md` tracks the bootstrap work that
follows from these decisions.

Each decision has an identifier, a status and a date. The status is one of:

- **Accepted**: the decision holds. Its implementation status is noted
  separately.
- **Under review**: the maintainer has questioned it. Code may still follow it
  until the review ends.
- **Superseded**: replaced by the decision named in its entry.

To change a decision, add the new one, mark the old one superseded, and keep
the old entry. Open questions are listed at the end with the options considered.

## Principles

These are stated by the maintainer. Decisions are checked against them.

- **P1. Performance first.** Native code should be as fast as possible. A
  language feature must not add runtime cost the programmer did not write.
  Safety checks with a runtime cost do not belong in normal native builds.
  Static analysis can come later, possibly outside the compiler as a plugin.
  (2026-11-08)
- **P2. A modern, object-oriented C.** This was the original design intent:
  explicit, predictable code that stays close to the machine, with methods,
  interfaces, generics and comptime. (2026-11-08)
- **P3. Comptime and runtime follow the same rules** wherever possible. Code
  should not be valid in one and invalid in the other. (2026-11-08)
- **P4. Long-term quality over delivery speed.** No temporary representations,
  duplicated mechanisms or silent deferrals. See `AGENTS.md`.

`AGENTS.md` also names embedded and critical software as goals. P1 and the
critical-software goal pull in different directions where a check costs time.
The open questions below cover that tension.

## Decisions

### D1. The C backend is removed

Accepted, implemented, 2026-11-02 (`047af51`). LLVM is the only native backend.
Nobody relied on the C backend, and keeping two native backends doubled the
work for every lowering change. `jack/c_runtime/jack_std_io.h` keeps the
layouts the LLVM runtime still needs.

### D2. A declaration without an initializer creates no value

Accepted, implemented for runtime code, 2026-10-28 (`b701c01`), and for comptime
code on 2026-11-15 (D14). `T x;` leaves `x` uninitialized. It must be definitely
assigned before it is read, borrowed or passed. A struct can be assigned one
field at a time; anything else is assigned whole. There are no implicit zero
values.

Globals must have an initializer or use constructor syntax, because nothing can
show that a global is assigned before a function reads it. This part was chosen
during implementation, not by the maintainer, and should be confirmed.

Rationale: zero values hide bugs and cost a store. Under P1 an implicit
zero fill is a cost the programmer did not write.

Definite assignment was first built on the ownership states; since D15 and D17
it is a separate analysis.

### D3. Array list and repeat literals

Accepted, implemented, 2026-10-28 (`4cb4a02`). `[a, b, c]` and `[value; N]`
initialize arrays. A literal has no type of its own and takes the type of the
array it initializes. Comprehensions were considered and deferred.

### D4. `&out` writes an existing value; `&init` initializes one

Superseded by D16 on 2026-11-08. Decided 2026-10-28 and implemented 2026-11-02
(`86e1f7d`). `&out T` is write access to an initialized value, and writing
through it destroys the old value. `&init T` initializes a definitely
uninitialized place, and the callee must initialize it on every normal return.

Why it was superseded: the two modes differed only in whether an old value
had to be destroyed. Without destructors (D15) the difference disappears.

### D5. Constructors are `init(&out self, ...)`

Accepted, implemented, 2026-11-02 (`86e1f7d`) as `init(&init self, ...)`. Since
D16 (2026-11-15) the receiver is `&out self`; the rest holds. `T x(args);` declares and runs `init`; `T x();` runs `init` with no
arguments. An explicit `x.init(...)` call stays as an ordinary call.
`self.method()` is rejected until every field is assigned; partial views may
relax this later.

### D6. Comptime methods, method parameters and fields are unsupported

Accepted, 2026-10-28 (`fbfcea9`). They are an unfinished feature, not a
language rule. Both implementations reject every form, and the bootstrap
reports them in the `unsupported.*` diagnostic family.

### D7. A runtime formatted string must be the whole argument of `print`

Accepted, implemented, 2026-11-04 (`97d3562`). A formatted string whose
placeholders are all literals or comptime values is a constant `str` and can be
used anywhere. Any other formatted string can only be printed, because a
runtime `str` would need storage that nothing owns. Formatting into owned
storage belongs in the standard library, such as `StringBuilder`.

### D8. Constants can size arrays

Accepted, implemented, 2026-11-04 (`97d3562`). A `const` global declared
earlier can be an array extent or a repeat count. Negative extents are rejected.

### D9. Only `c_void` erases the referent type of a borrow

Accepted, implemented, 2026-11-04 (`97d3562`). Any borrow converts to a
`c_void` borrow, as C converts to `void *`. A `c_char` borrow accepts only a
`c_char` borrow.

### D10. Unary minus

Accepted, implemented, 2026-11-04 (`97d3562`). `-x` applies to signed integers
and floats. A minus on a numeric literal forms a negative literal, which takes
its type from context and is range-checked as a whole. Negating an unsigned
value is rejected; `0 - x` says what is meant. It wraps on overflow (D18).

### D11. Integer division rounds toward zero

Accepted, implemented, 2026-11-06 (`72f6e86`). `-7 / 2` is `-3` and `-7 % 2`
is `-1`: the remainder takes the sign of the dividend, as in C and as the
hardware computes it. Float remainder follows the same rule.

### D12. Overflow, division by zero and lossy conversions stop the program

Superseded by D18 on 2026-11-08. Decided and implemented 2026-11-06 (`72f6e86`).
Native code checks every integer `+`, `-`, `*`, `/`, `%`, unary minus and
integer conversion, and traps with `llvm.trap`.

Why it was superseded: these checks run on every operation, which conflicts
with P1. The fixes made in the same commit hold regardless; D11 records them.

### D13. `len` returns `usize`

Accepted, implemented, 2026-11-08. `len` used to return `usize` for `str` but
`i32` for arrays and slices, and native slices stored an `i32` length. Every
length is now `usize`, including the stored length of a slice.

### D14. Comptime code follows the runtime rules

Accepted, 2026-11-08; implemented 2026-11-15 (step 4). This applies P3. In particular,
comptime variables follow D2: no zero fill, and a read before assignment is an
error. Comptime code runs during compilation, so it can check this exactly as it
executes.

Scope, decided 2026-11-15: comptime checks the rules as it executes. Storage
starts unassigned instead of zero-filled, and reading it, writing part of an
unassigned array, returning without assigning an `&out` parameter and writing
through an `&in` borrow are reported when they happen. A path comptime does not
execute is not checked. Stage 0 also never runs its semantic pass on a generic
specialization used only at comptime, because it never reaches the runtime
program; the bootstrap checker checks generic bodies before specialization, so
the self-hosted compiler closes that gap.

### D15. No ownership: resources are released explicitly with `defer` and `errdefer`

Accepted, 2026-11-08. `defer` and `errdefer` are implemented in stage 0 and the
bootstrap; implicit destruction was removed on 2026-11-10 (step 3c), and `move`,
`Copyable` and move tracking were removed after it (step 3d). A by-value match
copies its payloads; there are no custom copy constructors. Resolves OPEN-1
with option B. Values
copy as bytes. Nothing is destroyed implicitly, so there are no moves, move
tracking, drop flags or destructor calls inserted by the compiler. `deinit` is an
ordinary method that code calls explicitly. `defer` schedules a statement to run
when the enclosing scope exits, and `errdefer` schedules one to run only when the
scope exits because of a raised error.

Rules, as in Zig: deferred statements run in reverse order at every exit from
their block, including `return` and a raise. `errdefer` runs only when the block
is left by a raised error, whether or not a handler catches it later. A deferred
statement cannot `return` or let an error escape. On `return`, the return value
is evaluated before deferred statements run. Jack has no `break` or `continue`.

Rationale: implicit destruction adds calls and drop flags the programmer did
not write (P1), it was the main source of recent compiler defects, and it does
not fit a modern C (P2). It also removes the largest remaining phase of the
bootstrap. The cost is that the compiler no longer catches leaks, double
releases or use after release; static analysis may cover these later.

### D16. Borrows are plain pointers with an access mode

Accepted, 2026-11-08; implemented 2026-11-15 (step 3e). Supersedes D4. The modes are `&in`
(read), `&out` (write) and `&inout` (read and write); `&init` is removed. A
borrow is a pointer with no lifetime, escape or aliasing analysis. `&out` takes
over `&init`'s role for definite assignment: the caller may pass an unassigned
place, which is assigned after the call, and the callee must assign it before
every normal return.

Borrowing a temporary (`&in f()`) stays rejected, because the pointer would
dangle at once, as C rejects `&f()`. Returning a borrow of a local is allowed and
dangles, as in C.

Slices, decided 2026-11-15: definite assignment cannot track the elements of a
slice whose length is not known, so `&out T[]` is write-only with no duty. The
callee need not assign it, it never becomes readable, and the caller must pass
assigned storage. A sized `&out T` follows the rule above: it starts unassigned
in the callee and becomes readable once definitely assigned. Partial writers such
as `File.read` keep `&out u8[]`.

Dangling borrows, decided 2026-11-15: the interpreter and comptime do not detect
a use of a borrow or pointer whose storage has ended; they read the stale value.
Native code has undefined behavior. This is a known gap in D19.

### D17. Definite assignment is a separate static check

Accepted, 2026-11-08; implemented 2026-11-15 in `jack/definite_assignment.py`
(step 3f) and in the bootstrap's `selfhost/bootstrap/assignment.jack` (step 3g).
D2's rules stay, checked by their own analysis instead of the ownership states.
It has no runtime cost and catches reads of unassigned variables. Comptime code
is checked as it executes (D14).

### D18. Integer arithmetic is unchecked

Accepted, implemented, 2026-11-08. Supersedes D12. Overflow wraps
(two's complement) and integer conversions truncate; both are defined results.
Division or remainder by zero, `MIN / -1` and `MIN % -1` are undefined
behavior, as are out-of-range indexes. Native code performs no check for any of
them (P1).

### D19. Comptime and the interpreter report only undefined behavior

Accepted, implemented, 2026-11-08 for arithmetic and 2026-11-15 for reads of
unassigned comptime values (D14). Out-of-range indexes were already reported.
Uses of dangling borrows are not detected (D16). Resolves OPEN-4. Comptime and the
interpreter wrap and truncate exactly as native code does (P3). They report
undefined behavior as errors: division by zero, `MIN / -1`, `MIN % -1`,
out-of-range indexes and reads of unassigned values. Implicit conversions are
unaffected: a literal that does not fit its type is still a type error, and only
an explicit conversion such as `u8(300)` truncates.

### D20. Only lossless conversions are implicit; literal operands adapt

Accepted, implemented, 2026-11-08. Resolves OPEN-5 with option B. A value
converts implicitly only when no value can be lost: widening within a signedness,
unsigned to a wider signed type, `f32` to `f64`, and integer to float when exact.
`usize` counts as 32 to 64 bits wide. Endian-explicit and raw byte types never
convert implicitly. A numeric literal in a binary operation takes the other
operand's type when it fits. A literal shift count is a `u32`.

Rationale: since D18 an implicit narrowing conversion silently truncates, while
an explicit one costs nothing to write. Literal adaptation removes the `usize(1)`
noise without hiding a conversion.

### D21. Type aliases are transparent and non-generic

Accepted, implemented, 2026-11-10. `comptime type Name = <type>;` at module level
names an existing type; it is the same type as its target. Initializers keep the
comptime-binding syntax: a type name, a generic instantiation with all arguments,
a fixed array or `T[]` is an alias, while `Union(...)` still computes a new
nominal type. An alias cannot name `void`, `type`, an interface, a bare generic
type, a borrow (modes belong to each use) or a raw pointer type. Visibility
applies to the spelled alias, and a `pub` alias may only name public types.
Conversion calls through any comptime type value (`Index(x)`, `T(x)`) convert
like the primitive they name. There are no generic aliases.

Rationale: the arena migration needs short, single-point spellings such as
`Vector(T, Memory)` (530 allocator spellings in the bootstrap). The reference
already promised aliases, but stage 0 accepted only aliases of other bindings,
while the bootstrap accepted plain names, so the two disagreed. Generic aliases
would be a separate language feature without a demonstrated need once plain
aliases exist. Raw pointer aliases are left out until a use needs them.

### D22. Typed errors with named sets, wider handlers and fatal errors

Accepted, 2026-11-28, and implemented in steps E1 to E7 by 2026-11-29 (see
`docs/selfhost-type-checking.md`). Resolves OPEN-3 with option A, plus fatal
errors proposed by the maintainer. Errors stay typed
values: a struct or union raised with `raise`, declared in `raises`, handled
with `try`/`catch`, and carried in the return value without unwinding.
Additions:

- **Named error sets.** `errors StorageError { CapacityError, LayoutError,
  AllocationError }` names a set once; a set can appear wherever an error type
  is listed: `raises`, `catch` and `fatal`. Decided and implemented 2026-11-28
  (E3): `errors` is a keyword only in `errors Name {` at module level and stays
  a name elsewhere; a set may list other sets, and a list means the union of
  what it names, so lists may overlap while naming the same item twice is an
  error; in a handler a set needs one of its errors to reach it, and cannot be
  bound; a public set lists only public errors and sets, like a public alias,
  and visibility applies to the set where it is used. A set is not a type.
- **Wider handlers.** `catch CapacityError, LayoutError { }` handles several
  types and `catch { }` handles every error the `try` body can raise. Only a
  handler for a single type can bind the value. Implemented 2026-11-28 (E4):
  each error goes to the first handler that catches it, so a catch-all is last;
  every type a handler lists must reach it and a catch-all must receive some
  error, as for any handler; `rethrow` raises one of the errors that reached
  the handler, which with sets may be fewer than it lists.
- **Expression form.** `T v = call() catch E => fallback;` handles errors of one
  call; several arms are separated by commas, and a fallback may also `raise`
  or `return`.
  Decided 2026-11-28 (E5): only a call (function, method or constructor) takes
  `catch`, and it binds to that call, so `1 + f() catch E => 0` is
  `1 + (f() catch E => 0)`; each fallback is a full expression up to the next
  arm or the end. An arm lists error types and sets like a handler, `_ =>` is
  the catch-all arm and comes last, and a single-type arm can bind the error
  (`f() catch IoError error => error.error_code()`). After a comma, another arm
  follows only if an error name or `_` and then `=>` come next, so
  `g(f() catch E => 0, 2)` passes two arguments; inside a match-expression arm
  a comma ends that arm, so a catch expression with several arms there is
  parenthesized. The arms handle the errors raised while the call is
  evaluated, its arguments included, as a `try` around it would, and follow
  the handler rules. Implemented 2026-11-28; that arguments are included was
  chosen while implementing it, as the reading that matches implicit
  propagation, and is open to revision.
- **Fatal errors, per module.** `fatal BoundsError, StorageError;` in a module
  means that an error a function of that module does not list in its `raises`
  clause is fatal instead of a compile error. Listing it still propagates it
  normally, as an interface implementation may need. Inside the function, a
  handler can still catch it. Once fatal, it leaves each frame like an ordinary
  error, running `defer` and `errdefer`, no handler can catch it, and at the top
  the program reports the error's type and where it was raised, then aborts.
  The interpreter reports it as a run-time error and comptime as a compile
  error. Which functions a fatal error can cross is inferred, so they keep the
  error return convention without listing it.
  Decided 2026-11-28 (E6): `fatal` is a keyword only in `fatal Name, ...;` at
  module level; the report gives where the error became fatal, the call or
  `raise` in the function (or top-level code) whose clause does not list it,
  with that function's name, which costs nothing on other paths; an inferred
  `raises` set in the module never includes a fatal error, so the error
  becomes fatal there; and an unhandled fatal error may also leave the
  module's deferred statements and top-level code, which otherwise cannot let
  an error escape. Implemented 2026-11-28: natively a fatal error is its tag
  with bit 30 set, which no handler's tag matches and which a catch-all in the
  source lets pass, while the catch-alls cleanup lowering adds still run;
  `jack_fatal` in the C runtime prints the report and aborts.
  Decided 2026-11-29 while measuring E7: the report names the file by its
  module's path under the module root (`bootstrap/source.jack`, or `main.jack`
  for an entry file named after its stem) instead of its absolute path, which
  every native program then contained, so a binary no longer depends on or
  reveals the directory it was built in, and the site strings are half as
  long. Open to revision, like Swift's choice of `#fileID` for the same
  reasons. Found by the same measurement: a call whose errors all become fatal
  now marks the tag without testing which error it carries, or tests only the
  mark when the callee can return one already fatal. Testing each error, with
  a path for errors that cannot occur, made small accessors too large for LLVM
  to inline and the bootstrap's self-check 18% slower.

For the bootstrap, decided 2026-11-28 (E7): its modules declare fatal the
invariant errors (`ProjectReferenceError`, `FrontendReferenceError`,
`NameReferenceError`, `SourceMapError`, `SyntaxValidationError`,
`ArenaHandleError`), `BoundsError` and the allocation errors, which `std.memory`
names `pub errors StorageError { CapacityError, LayoutError, AllocationError }`
for std's own signatures too. Input errors (`IoError`, `Utf8Error`, the lexer
specification errors) stay recoverable, and an internal failure prints the
fatal report and aborts instead of a diagnostic. Implemented 2026-11-29: the
bootstrap's 758 `raises` clauses became 123 and their 2,905 entries 136, and
107 of the 111 handlers that only translated an error disappeared. The four
left turn a `KeyNotFoundError` from `HashMap.get`, recoverable in `std`, into
an invariant failure where a missing key means one. Tests that checked a
rejection by catching an invariant error now run it as a probe that must end
the program with the expected fatal error, and allocation failures must be
fatal and still release every allocation. Removing clauses removed no code:
the O2 bootstrap grew 3.5%, mostly its 1,498 fatal sites with their report
strings, and its self-check became 7% slower through register spills in a
quadratic member scan that predates E7 (`docs/selfhost-type-checking.md`).

Fixed before the additions, decided the same day: errors travel as a tagged
union sized to each function's own error set instead of one payload covering
every error type in the program (implemented 2026-11-28, E1), and the checker
rejects a handler for an error the `try` body cannot raise and a second handler
for the same error (implemented 2026-11-28, E2). A handler is reachable when a
point in the body that can run raises its error and no inner handler catches it
first; the points are the ones definite assignment (D17) tracks, so code after
`return`, `raise` or `rethrow` reaches nothing. Comptime selection decides, so a
handler for an error raised only in a discarded comptime branch is rejected.
Comptime blocks are checked as they execute (D14), so the rule does not reach a
`try` inside one.

Rationale: in the bootstrap, six invariant errors (`ProjectReferenceError` and
its kind) are 38% of all `raises` entries; with them, `BoundsError` and the
memory errors fatal in its modules, 594 of 712 clauses would be empty, and 93
of 103 handlers that only translate errors would disappear. Fatality is a
property of the code that receives an error, not of its type: `std` must keep
`BoundsError` and allocation failures recoverable for embedded callers. Running
deferred statements was the maintainer's choice over aborting at once; its cost
is the propagation that functions crossed by a fatal error still perform.

Still open: whether error payloads may contain `str`, slices and borrows, as
D16 allows elsewhere (OPEN-3, question 4).

## Open Questions

### OPEN-1. Keep, reduce or drop ownership

Resolved 2026-11-08 by D15 and D16. Kept for the record. Jack currently has automatic ownership. Values with a
`deinit` are destroyed implicitly at scope exit, on reassignment and on error
paths. Moves are tracked, including partial moves of fields and constant
indexes. Drop flags record at run time whether a value still needs destroying.
Borrows carry access modes and some escape checks.

Measured on `72f6e86`:

- **Compiler cost.** Cleanup lowering is 2,144 lines and exists mostly for
  implicit destruction. The semantic pass has 42 methods about ownership,
  moves, borrows or initialization. The bootstrap's next large phase would
  reimplement these rules.
- **Library and bootstrap use.** `jack/std` has 38 uses of `move` and 4
  `deinit`s in 1,547 lines. `selfhost/bootstrap` has 135 uses of `move` and 7
  `deinit`s in 22,645 lines.
- **Bugs.** Recent defects came mostly from implicit destruction: destruction
  on error paths, destruction order on assignment, partial moves, borrow
  rebinding and raw-pointer locals treated as owners.

Options:

- **A. Keep it.** This gives compile-time protection against double frees and
  use after move. The compiler and bootstrap carry the cost, and drop flags add
  runtime work.
- **B. Drop it and use explicit cleanup.** This is the C and Zig model. Values
  copy as bytes and nothing is destroyed implicitly. Resources are released by
  explicit calls, scheduled with `defer` and, on error paths, `errdefer`.
  Borrow modes stay as parameter conventions. Definite assignment (D2) stays as
  a separate check with no runtime cost. `&init` and `&out` merge (D4). This
  loses the compile-time protection against leaks and double frees.
- **C. Reduce it.** Keep non-copyable types and moves, but drop implicit
  destruction in favor of `defer`. This keeps use-after-move checks but still
  needs move tracking in the compiler and the bootstrap.

### OPEN-2. Runtime checks under P1

Resolved 2026-11-08 by D18 (option A, without a division check) for native code
and by D19 for the interpreter and comptime. This covers arithmetic overflow, division by zero, lossy
conversions and array and slice bounds. Native bounds checks were proposed on
2026-11-08 but never adopted; native code checks no bounds today.

Options:

- **A. No checks, and the result is defined.** Overflow wraps, and conversions
  truncate. Out-of-range indexing and division by zero are undefined behavior,
  as in C. This has no runtime cost.
- **B. No checks, and overflow is undefined behavior, as for signed integers
  in C.** This lets LLVM assume overflow never happens, which helps some loops.
  Programs that overflow silently compute anything.
- **C. Checks only in an opt-in checked build.** Normal builds follow A or B.

Whatever the choice, the interpreter and comptime can keep reporting these as
errors at no cost to native code, which makes the interpreter a checked mode.
Some checks are much cheaper than others: a division-by-zero test costs little
next to the division itself, while bounds and overflow checks sit inside hot
loops. Measuring the bootstrap with and without checks would show the actual
cost.

### OPEN-3. Error handling and catch handlers

Raised 2026-11-08. Functions declare `raises`, errors are raised with `raise`,
and they are caught with `try { } catch E e { }` and `rethrow`. Raised errors
travel as return values, not by unwinding. The maintainer wants the catch
handler redesigned.

Deferred 2026-11-08: the maintainer will revisit it once ownership is removed.

Known problems, fixed 2026-11-15 (step 3f): stage 0 decided which values were
assigned in a handler from the states before and after the `try` body, and
judged reachability from the syntax rather than from the analysis. Definite
assignment now starts a handler from the states at the operations that raise
the error it catches, and tracks reachability itself. The redesign of the
handler syntax and semantics remains open.

Resolved 2026-11-28 by D22: option A, plus fatal errors. Question 4 below remains
open. The write-up is kept for the record.

Options written up 2026-11-28 on `68338a4`, for the maintainer's decision.

**Current design.** An error is a value of any struct or union type. A function
lists the errors it may raise (`raises A, B`) or asks for whole-program inference
with a bare `raises`. `raise` raises a value; `try { } catch E e { }` handles
errors by exact type, in order; `rethrow` raises the caught error again. Each
call's errors must be handled or declared, statically. Errors travel in the
return value, without unwinding, and `errdefer` releases partial work. Payloads
cannot contain `str`, slices or borrows.

**Use in the bootstrap and `jack/std`.**

- 803 `raises` clauses, all explicit: 269 list five or more errors and one lists
  19. None uses inference, which the bootstrap checker cannot compute yet: an
  inferred set leaves its checks pending.
- 121 `try` statements, 108 of them with one handler and 81 whose body is one
  statement. Of 153 handlers, 103 only translate the error into another one:

  ```jack
  TypeId flow_error(&in self, usize index) raises ProjectReferenceError {
      try { return self.flow_errors.get(index); }
      catch BoundsError { raise ProjectReferenceError { }; }
  }
  ```

- Three reporting functions in `bootstrap/main.jack` repeat one handler body for
  seven error types each, and entry points list 11 or 12 handlers. Three
  handlers bind the error value, and `rethrow` appears 8 times.
- Every raising function returns `{ ok, tag, payload, value }`, where the payload
  is one struct with a field for each error type in the program. In the
  bootstrap executable that is 19 types and 64 bytes, though no single error
  needs more than 16, and 1,351 of its 2,526 functions return it. Every raise
  writes it whole, so the cost grows with the program rather than with what the
  function raises (P1).

**Problems.**

1. Error sets cannot be named, so long `raises` lists repeat across a module.
   Inference would remove them, but it hides a public function's contract and
   the bootstrap does not implement it.
2. Translating one error into another takes a `try` statement, a handler and a
   `raise`.
3. A handler names one type; nothing handles several types or any error.
4. `try` is a statement, so a fallible call that produces a value assigns a
   variable in each branch.
5. The ABI cost above.
6. A handler for an error the body cannot raise, and a second handler for the
   same type, are accepted silently.
7. The payload restrictions predate D16. Under it, a `str` or borrow in an error
   is a pointer like any other, though one into the raising frame always
   dangles by the time a handler runs.

Problems 5 and 6 can be fixed under any option: errors can travel as a tagged
union sized to each function's own set, with no language change, and the
checker can reject unreachable and duplicate handlers.

**Options.**

- **A. Keep typed errors and add what the code lacks.** Each addition can be
  decided on its own:
  - named error sets, declared once and usable in `raises` and in handlers:

    ```jack
    errors StorageError { CapacityError, LayoutError, AllocationError }
    void push(&inout self, T value) raises StorageError { }
    ```

  - handlers for several types, `catch CapacityError, LayoutError { }`, and for
    any error, `catch { }`, which cannot bind the value since it has no single
    type;
  - an expression form for a single call, whose fallback may also `raise` or
    `return`:

    ```jack
    return self.flow_errors.get(index) catch BoundsError => raise ProjectReferenceError { };
    ```

  Existing code stays valid. The cost is three syntax additions, each in both
  parsers and checkers.
- **B. Error codes, as in Zig.** An error is a name with no payload. Sets are
  named, merged and inferred; `try f()` propagates and `f() catch fallback`
  handles; codes are matched like a fieldless union. The ABI is a 16-bit code
  beside the value, the cheapest possible. Data an error carries today (the code
  in `IoError`, the position in `Utf8Error`, the lexer generator's
  `LexerSpecError`) moves to an explicit out-parameter or a diagnostics object.
  Every error type and handler changes, and typed payloads are gone.
- **C. One error type per function, as in Rust.** A function raises at most one
  type, usually a union of its failures. Handlers are `match` arms, and a
  propagation operator converts between error types through an interface the
  source type implements, dispatched statically. The ABI is one tagged value of
  that type. Each layer needs its own union and conversions from the layers
  below, and all 803 clauses become unions.

All three keep errors as values without unwinding, static checking of what each
call raises, and `errdefer`. The bootstrap must implement whichever is chosen;
B and C also migrate every error declaration and handler in `jack/std` and the
bootstrap.

**Recommendation: A.** Typed payloads carry what the bootstrap needs, such as
I/O codes, UTF-8 positions and lexer specification errors, without a side
channel, which fits P2. The measured problems map onto A's three additions, and
each can be decided and implemented alone. Named sets are preferable to relying
on inference, because a public function's errors stay written where it is
declared.

**Questions for the maintainer.**

1. Which problems motivated the redesign: the ones above, the `try`/`catch`
   syntax itself, or something else?
2. Typed payloads (A or C) or codes (B)?
3. Under A, which additions, and spelled how?
4. Should payloads allow `str`, slices and borrows, as D16 allows elsewhere?
5. May problems 5 and 6 be fixed now, whatever the choice?

### OPEN-4. What the interpreter and comptime report

Resolved 2026-11-08 by D19. D18 makes wrapping and truncation defined results. Under P3,
comptime and the interpreter should produce the same defined results, so they
could not report overflow as an error. They could still report undefined
behavior: division by zero, out-of-range indexes and reads of unassigned values.

### OPEN-5. Implicit numeric conversions and literal typing

Resolved 2026-11-08 by D20. Both implementations convert any numeric value implicitly
where it is stored, passed or returned: `i8 b = a;` with `a: i64` compiles, as
do `u32 b = a;` with `a: i32` and `f32 b = a;` with `a: f64`. Under D18 such a
conversion silently truncates. Binary operators, by contrast, require both
operands to have the same type, and a literal does not take the other operand's
type: `a + 1` with `a: i64` is rejected, so code writes `i + usize(1)`.

Options:

- **A. Keep both rules as they are.**
- **B. Implicit conversions only where no value is lost.** That means widening
  within a signedness, unsigned to a wider signed type, and integer to float when
  exact (such as `i32` to `f64`). Narrowing and sign changes need an explicit
  conversion. Separately, an integer literal in a binary operation takes the other
  operand's type when it fits.
- **C. C's usual arithmetic conversions.** Mixed operands are promoted to a common
  type.
