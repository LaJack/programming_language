# Jack compiler: plan for a first version

This file is the shared work plan for the first Jack compiler, `jackc`. Keep the
**Status** section current in the same change as the work, so that anyone,
person or agent, can pick up where the last one stopped.

The specification is `documentation/language_references.adoc`, tagged
`spec-v2-draft`. When the compiler and the spec disagree, one of them has a
bug: fix the spec in its own commit, with the reason.

## Decisions

- **Written in Rust**, in `compiler/` (one Cargo package, `jackc`, with no
  dependencies for now). This compiler is a
  bootstrap: a compiler written in Jack is listed under "Later" in the spec.
- **Generates C** (C11), compiled by clang: `--target=aarch64-none-elf
  -ffreestanding` for the target, and the host's target for tests. Jack's semantics are spelled out in the generated
  C rather than borrowed from it:
  - arithmetic wraps through unsigned operations, and checked builds call
    `panic` on overflow;
  - every volatile access is one explicit load or store of the register's
    width;
  - layouts (backed structures, `byte_order`, sub-byte fields) are written out
    as shifts and masks, never C bitfields;
  - stack sizes come from the C compiler's `-fstack-usage`, as the spec
    already does for C objects.
- **First target: Cortex-A72 (AArch64) under QEMU**, `qemu-system-aarch64 -M
  virt,gic-version=3 -cpu cortex-a72`, then an NXP LX2160A board. Both have a
  PL011 UART and a GICv3, so the QEMU target is close to the board. A host
  build runs the tests.

## Target notes: Cortex-A72

The spec's program layout examples are written for a Cortex-M. On the A72,
milestone 6 settled:

- the exception vector table is code (16 entries at `VBAR_EL1`), and
  interrupts arrive through the GIC: the `vectors` hook is the GIC's
  dispatch table, behind entry stubs (in the spec's "Vector table");
- priorities map to GIC priority registers, level n being 0xF0 - 16n, and
  unmaskable handlers 0, the highest. All are in the GIC's group 1, since a
  firmware such as TF-A keeps group 0, the fast interrupts. `critical` raises
  the GIC's priority mask (`ICC_PMR_EL1`) to 0x10;
- startup sets the stack pointer itself and parks the secondary cores until
  multi-core is specified. It runs at EL1, entered at EL1 (QEMU) or at EL2
  (U-Boot), whose MMU and caches it turns off first. It does not run as the
  firmware, at EL3.

Still open, for the board and for later milestones:

- there is no flash: code and immutable globals live in DRAM, read-only only
  once the MMU is on;
- `SMPEN` in `CPUECTLR_EL1`, which the A72 needs set for its caches: startup
  trusts the firmware to have set it, as TF-A does;
- memory shared with a DMA engine is cached: whether the LX2160A keeps it
  coherent, or the memory map needs an uncached kind of region, is to settle.

## The test suite

The examples in `documentation/language_references/` are the test suite.

- A file is a module example or a snippet, as specified in "How to read this
  reference". The runner implements exactly that rule.
- A line ending in `// error: ...` must produce at least one error on that
  line, and no other line may produce one. Messages are not compared at first;
  they can be once they settle.
- A declaration whose comment starts with a literal, followed by nothing, `:`
  or `,`, states its value: `comptime usize size = @Packet.size;  // 8`. When
  the compiler can compute the initializer, it must match; a comment such as
  `// 5 bytes` states nothing. Values the compiler cannot compute yet are
  counted apart.
- `*.expanded.jack` files are illustrative and are not compiled.
- Names that an example leaves undeclared, such as `Position` or
  `read_sensor()`, are left out on purpose. The runner reports "undeclared"
  errors separately, so that they do not hide real failures. Each milestone
  says whether they count.
- `compiler/tests/expected.txt` lists the examples that are complete (every
  error line reported, no other error), with the milestone they became
  complete at. The list only grows; a regression fails the tests.

## Milestones

Each milestone ends when its examples pass. They follow the order in which the
compiler needs each part.

1. **Runner, lexer, parser.** Every example parses under the grammar appendix,
   except the lines whose error the parser itself must report (comments,
   literals, statements). Exit: all ~115 examples parse.
2. **Names, modules and types.** Imports, visibility, the prelude, shadowing,
   type checking without inference, literals taking their context's type.
3. **Layout and reflection.** Sizes, offsets, alignment, plain, backed and
   padded structures, unions, byte order, and the reflection table.
4. **Comptime interpreter.** Compile-time contexts, specialization, function
   values, `comptime if` and `match`, global initializers, addresses as opaque
   values, `@build.comptime_limit`.
5. **Checks within a function.** Mutability, definite assignment, pointer
   modes, results, errors and `fails`, match exhaustiveness, overflow and
   bounds on comptime values.
6. **C generation.** First a host program that prints through
   `stdout_write`; then `never main()` blinking an LED on the QEMU target,
   with the std startup, the memory map and the vector table.
7. **Whole-program analyses.** Call graph, recursion, stack bound,
   concurrency (`shared`, `critical`), pointer lifetimes, and the C call graph
   (`stack`, `calls`, `keeps`).

## Settled: `@f.stack_size`

`@f.stack_size` is known only after code generation: if comptime code could
choose a buffer size from it, the result would depend on itself. It is read
in assertions only, which the compiler checks after generating the code,
with the stack region (decided 2026-12-18; see "Stack" in the spec).

## Toolchain

- Rust through `rustup` (stable).
- clang, and `ld.lld` (Ubuntu package `lld`) for linking bare-metal AArch64
  images. Without `ld.lld`, `tests/qemu` only compiles the generated C.
- `qemu-system-aarch64`.

## Running

From `compiler/`:

- `cargo test`: the parser's tests, and the examples against
  `tests/expected.txt`. The test prints examples that became complete, to
  add to the list.
- `cargo run -- examples`: every example, with each unexpected error, each
  wrong stated value, and a summary. `JACKC_VERBOSE=1` also lists the error
  lines reported, `JACKC_PENDING=1` the pending error lines and the values
  not computed yet, and `JACKC_LIST_COMPLETE=1` the complete examples.
- `cargo run -- check FILE...`: parses Jack modules and reports errors.
- `cargo run -- build DIR [--target host|qemu-a72] [-o out.c]`: compiles
  the program in DIR (every `.jack` file, `main.jack` being the root) to C,
  and for `qemu-a72` writes the linker script next to it (`out.ld`). With
  `-o program.elf`, it links the image and checks the stack.
- `cargo run -- run DIR`: builds for this computer with clang and runs.
- `node ../editors/vscode/test/grammar.js` and `client.js`: the VS Code
  extension's tests; the second uses `target/debug/jackc`.
- `tests/programs/*`: programs run on this computer, each with the output
  it prints (`expected.txt`) and its exit status when not 0 (`status.txt`);
  `tests/programs/host.jack` gives them C's `write` and `exit`.
  `tests/qemu/*`: programs run on QEMU's virt machine with a Cortex-A72.

## Status

- Specification tagged `spec-v2-draft`; version 3 is written in the reference, on
  `v3_draft`, and in the compiler: see "Version 3" below.
- **Milestone 1 done** (2026-12-15): lexer and parser. Every example parses;
  the parser reports the grammar's own errors, and that only `extern` leaves
  out a function body or an initializer. A mutation check (deleting a `)` or
  a `;` from 237 unmarked lines) found no accepted error.
- **Milestone 2 done** (2026-12-15): names, modules and types, in
  `src/sema/`. 124 examples, no unexpected error, 61 complete; 109 error
  lines pending for later milestones.
  - The checker is error-tolerant: a name nothing declares has the type
    `Unknown`, which accepts everything. These are reported as "undeclared",
    which the example runner counts apart and never fails on
    (`JACKC_UNDECLARED=1` lists them; all were reviewed).
  - The standard library is `Unknown` too, except the prelude, written in
    Jack in `std/prelude.jack`.
  - Bodies of generic code are checked with their type parameters
    permissive; specialization checks them for real (milestone 4).
  - The minimal compile-time evaluation for types (literals, constants,
    integer arithmetic) lives in `sema/resolve.rs`, until the interpreter.
  - Running the checker found four mistakes in the examples, now fixed:
    escape.jack declared a local `window` in a module with a function
    `window`; vectors.jack and entry.jack used modules without importing
    them.
  - A comptime pointer parameter, such as `comptime volatile Gpio* port` in
    registers.jack, takes no mode: pointer_parameters.jack now says so, and
    the checker exempts it.
- **Milestone 3 done** (2026-12-15): layout and reflection, in
  `sema/layout.rs` and `sema/reflect.rs`. 71 examples complete, no
  unexpected error, 85 error lines pending; 72 stated values, none wrong,
  22 not computed yet (they need the interpreter).
  - The examples are checked against a reference target, the 32-bit
    little-endian Cortex-M4 they are written for (`ty::POINTER_BYTES`,
    `ty::REFERENCE_CPU`). `std.c`'s types are its C types (`c.int` is
    `i32`). The real target only matters from milestone 6 on.
  - Layout covers plain, packed, padded, backed and aligned structures,
    unions and their tags, `Optional(T*)`, enums, arrays and their element
    rule. Errors are reported on the declaration; a generic structure's
    layout errors are not reported per specialization yet.
  - "Accepts every bit pattern" serves volatile pointers (with the register
    sizes), views, `.from` copies, and values received from C.
  - Through a volatile pointer, a write inside a register is rejected.
  - Reflection gives descriptions as comptime values (`Const::Desc`);
    `stack_size` waits for code generation, `@build` and most of
    `@target` for milestone 4. A comptime `assert` is checked.
  - Settled in the spec since (2026-12-19): `string(N)`'s layout, `char`
    accepting every bit pattern, and the generics of pointers, arrays and
    slices having no name. The spec already said how errors are numbered
    (one code for the whole program) and named `float(E, M)`'s parameters:
    the compiler now follows it.
- `@f.stack_size` settled (2026-12-18): read in assertions only.
- **Milestone 4 done** (2026-12-18): the comptime interpreter, in
  `sema/eval.rs`. 88 examples complete, no unexpected error, 65 error lines
  pending; 72 stated values, none wrong, 19 not computed (runtime values,
  or the standard library).
  - One evaluator, two modes: compile-time contexts (comptime and global
    initializers, `comptime` calls, comptime arguments, conditions, array
    sizes, annotations, module-level assertions), where a runtime value is
    an error naming the chain of calls; and runtime code, where operations
    on comptime values are still evaluated, so overflow, division by zero
    and shift amounts are checked when known. Values carry their type.
  - Functions run at compile time with locals, loops, `match`, structures,
    unions, errors and `catch`, `defer`, and `inout` receivers (pointers to
    the evaluation's locals). Addresses of globals are opaque values;
    `@build.comptime_limit` bounds calls and iterations.
  - `comptime if` and `comptime match` analyze the taken branch only, in
    functions and at module level; `comptime for` checks its body once per
    element; `x.@(name)` reads a member by name.
  - Specializations: a call to generic code checks the specialization it
    reaches, once, and reports what the generic check does not, "needed by"
    the specialization.
  - A global's evaluation errors and a type's layout errors belong to its
    declaration, which reports them, so a quiet re-check cannot lose them.
  - The reference build: `checked` and `assertions` on, `soft_float` off,
    options `board = "nucleo_f401"` and `version = 1` (`ty.rs`).
    `@target.arch` is `std.target.Arch.arm`, with every feature.
  - Still pending here, because the examples leave names out:
    duck_typing.jack (the structure's fields are elided), comptime_if.jack
    and globals.jack (`hal_ready`, `hal_get_tick` undeclared). At module
    level, every branch of a `comptime if` is still declared; only the
    analysis follows the taken one.
- **Milestone 5 done** (2026-12-18): checks within a function. 101 examples
  complete, no unexpected error, 36 error lines pending.
  - Definite assignment and reachability (`sema/flow.rs`): a flow
    analysis run as the checker walks a body. Locals declared `undefined`
    are tracked, structures field by field and arrays not at all, and so
    is what an `out` parameter points to. Branches merge by prefixing their
    condition, which gives "partial is not assigned when counter != 0".
    `never` functions, functions that end without a value, and `out`
    parameters are checked at the end of a body and at each `return`.
  - Mutability (`sema/mutability.rs`): `mut`, parameters, loop variables,
    `in` pointers and slices, slice fields, and the mode of a receiver.
  - Errors (`sema/failures.rs`): a call that can fail registers a pending
    failure, which `try` or `catch` takes; one left at the end of its
    statement is not handled. Conversions that may not fit fail. `try`
    checks the declared set; a caught error is narrowed in each arm.
  - `match` (`sema/coverage.rs`): overlapping and missing arms, by intervals
    for integers, bits and char, by members otherwise.
  - Also: `string(N).format` bounds, side effects in assertions, an import
    that names a declaration instead of a module.
  - Tolerance: a call to a function the compiler does not know may never
    return, and an address passed to one may be an `out` parameter.
  - The check found a mistake in escape_calls.jack, fixed in its own commit.
  - Pending here because the examples leave names out: equality.jack,
    struct_literals.jack, value_calls.jack:13, mutability.jack:17,
    error_sets.jack:21, match.jack:20, assert.jack:26 and 29, results.jack.
- **Milestone 6 done** (2026-12-18): C generation, in
  `sema/cgen.rs`, with the runtime in `runtime/jack.h` and the build steps
  in `src/build.rs`. Done: the host program (7 programs in tests/programs),
  and `never main()` blinking an LED on QEMU's Cortex-A72
  (tests/qemu/blink): PL011 output, PL061 GPIO written and read back
  through volatile registers, power-off through PSCI.
  - Scalars are C scalars; structures, unions, arrays and `string(N)` are
    byte blobs of their exact size and alignment, and every field access
    is a load or a store that names its offset, width and byte order, with
    shifts and masks for sub-byte fields and backed structures: Jack's
    layout, never C's. A volatile access is one load or store of the
    register's width (checked in the A72 disassembly).
  - Arithmetic wraps through unsigned operations; the build is checked
    (`@build.checked`), so overflow and division by zero panic. Failing
    functions return a 16-bit error code, every error of the program
    numbered once, and their result goes through a pointer. Comptime values
    become literals or constant blobs, encoded from the layout; each
    specialization of generic code is emitted once.
  - The C is compiled with `-Wall -Wextra -Werror`.
  - Targets: the checker's target is now a setting (`ty::Target`): the
    reference target for the examples, the host (64-bit) and the A72.
    `std.c`'s `long` and pointer-sized types follow it.
  - `std.layout` is a standard library module written in Jack
    (`std/layout.jack`); the linker script is generated from the root's
    `memory` hook. `undefined` globals go to `.noinit`.
  - Interrupts on the A72 (decided 2026-12-18, in the spec's "Vector
    table"): the `vectors` hook is the GICv3's table, one field per
    interrupt number. The generated exception vector table saves the
    registers a C function may change and the return state; the dispatch
    acknowledges, runs the handler with higher priorities enabled, and
    ends the interrupt. Level n is GIC priority 0xF0 - 16n; unmaskable
    handlers are group 0, the fast interrupts (changed since: see below). Startup configures each
    line from the table, with the GIC's addresses from the chip support
    library (`gic_distributor`, `gic_redistributor`). `critical` masks IRQ
    and restores DAIF on every exit; `shared` scalars are accessed as
    written. The checker enforces that every entry of the table is an
    interrupt handler and every handler is in the table.
  - tests/qemu: blink, interrupts (an unmaskable handler runs inside
    `critical`, a maskable one waits for its end; checked to fail when
    `critical` does not mask) and preemption (a level 2 handler preempts a
    level 1 one). The chip support library is tests/qemu/qemu_virt.jack,
    with C for the PSCI call and the timers' system registers.
  - The generator reports, as a compile error, what it does not support yet
    (most of it done since, see "Generator gaps").
- **Milestone 7 done** (2026-12-19): whole-program analyses, in
  `sema/program.rs`, and stack bounds in `src/stack.rs`. 110 examples
  complete, no unexpected error, 17 error lines pending, all of them
  depending on names the examples leave out.
  - Each function, or specialization, is walked once and summarized: its
    calls, its uses of globals (inside `critical` or not), the parameters
    its result points into and those it stores. The other analyses follow
    the calls from the contexts, through C by `calls`.
  - Recursion is an error when runtime code reaches it, reported in the
    function entered first. Shared data follows the priorities; accesses
    through a `shared` pointer are checked where they are.
  - Lifetimes: every pointer value carries the locals, parameters and
    globals it may point into; what a local holds does not depend on the
    order of the code, so a loop cannot hide an assignment. A body left
    out with `...` may return any of its pointers.
  - The stack is measured on the code clang gives: frames from
    `-fstack-usage`, calls from the assembly that becomes the object.
    Worst case: startup or main, the largest handler of each level, every
    unmaskable one, and an unexpected exception. It must fit in the stack's
    region above what the region holds; `stack(N)` is checked when the C
    file is compiled with the program; assertions on `@f.stack_size` are
    checked by a second pass. tests/qemu measures a real run against it.
  - Choices written into the spec since (2026-12-19): unmaskable handlers can interrupt each
    other; an `extern shared` global can be written by a C interrupt at any
    maskable level; a `mut` global in a read-only region is an error;
    implicit panics (overflow in a checked build) count for the stack but
    not for the shared data rules.
  - An example without `main` leaves it out: main may call any function.
  - Fixed in the generator on the way, each of which gave wrong programs
    silently: `region` and `align` were ignored, `early_init` was never
    called, fields of `shared` structures could be cached, and volatile
    accesses ignored `byte_order(big)`. A panic inside a panic now stops.
- **Generator gaps** (2026-12-19). 111 examples complete, 16 error lines
  pending. Now supported, each with a program in tests/programs or
  tests/qemu:
  - `std.atomic`, typed and checked, with the target's atomic instructions;
    `std.arch`'s barriers and waiting.
  - `comptime for` (unrolled, with `break` and `continue`) and `x.@(name)`;
    comptime tables of functions and of structures holding functions,
    indexed at runtime: the stack analysis knows what each can reach.
  - `string(N).format`, `text()`, float formatting (shortest form, or a
    number of decimals, exact; compared with Python's on 19,000 values),
    and every format option in the bound check.
  - `==` on structures, arrays and unions; `equals` on `str` and slices;
    the functions of `char`; `T[].init`; arrays passed as slices; constants
    and globals that hold addresses, text or functions; conversions from
    floats and from bytes to structures with partial enums; `f16`.
  - External globals, functions passed to C, and exported functions that
    only C calls.
  - Fixed: temporaries used as receivers were in static memory, which an
    interrupt could overwrite; labels of `for` loops; `fn u32(u32)[2]` did
    not parse; a loop over a literal rejected its elements.
- Not supported yet: software floating
  point and other `float(E, M)`, atomic accesses of unusual types.
- **MMU** (2026-12-19): startup maps the memory map's regions as normal
  cached memory, with code and constants read-only and data never executed,
  and everything else as strictly ordered device memory; then it turns on
  the MMU and the caches, after `early_init` and memory initialization. The
  linker script gives the ranges, page by page; the compiler counts the page
  tables they can take, in `.jack_tables`. An exception that is not an
  interrupt now says what it was: "write to read-only memory 0x40100000, by
  the code at ...". tests/qemu/mmu asks the MMU how each kind of address is
  mapped, and forbidden accesses are tried one by one. QEMU does not model
  caches: their maintenance is tested on the board only.
- **`std.math`** (2026-12-19): `add`, `sub` and `mul` with `_saturate` and
  `_checked`, and `round`, `floor`, `ceil`, `trunc`. The compiler provides the
  functions (`Builtin::Math`), since they work on every number type;
  std/math.jack declares `ArithmeticError`. Rounding is one instruction on
  the A72 and portable code elsewhere, compared with the C library's on 900
  million values; tests/programs/math tries every pair of 8-bit integers.
  - Fixed on the way: comptime floats had the precision of `f64` whatever
    their type; `f16` constants in memory, and float tables written with
    integer literals, had wrong bytes; modules of `std` the compiler provides
    were not recognized through an import (`import std.atomic;`), and
    `std.atomic` accepted names it does not have.
- **Startup in Jack** (2026-12-19): memory initialization, the MMU, the GIC,
  the dispatch and the report of exceptions are std/startup_a72.jack, module
  `std.startup`, compiled into programs for the A72. runtime/a72.h keeps what
  cannot be Jack: the entry point, up to a stack at EL1, and saving the
  registers at an exception. The linker script gives the addresses
  (`__jack_image`), the generator the lines of the vectors hook
  (`jack_interrupts`) and the only call of the handlers (`jack_run_handler`).
  - `std.arch.aarch64`: system registers and cache maintenance. The timers of
    tests/qemu/qemu_virt.jack use it instead of C.
  - Each program of tests/qemu runs twice: started by QEMU at EL1, and by
    tests/firmware, which does what TF-A and U-Boot do: EL3, then the program
    at EL2 with the MMU and caches on, group 0 kept, a timer running, and
    garbage in memory. QEMU does not model the caches themselves.
  - boards/lx2160ardb: memory map and console, and a first program for the
    LX2160A-RDB (rev 2, U-Boot, console on UART1). Built by the tests, its
    logic tried on QEMU, not on the board.
- **Aligned accesses** (2026-12-20): the generator read and wrote integers in
  memory byte by byte. Places now carry the alignment their address is known
  to have, and loads, stores and copies use it. On the A72, in instructions: a
  sort takes 6.4 times fewer, a loop over structures 2 times; a copy takes as many as
  before. The functions of the tests/qemu programs are about half the size.
  - The rule that makes it sound, now in the spec: pointers and slices are
    always aligned, and none is made to a field that may not be
    (`Checker::misaligned`). The host programs are compiled with clang's
    alignment sanitizer, which stops on a wrong claim.
  - Fixed on the way: a field that is not aligned counted as a single access
    for shared data, and was read in several; structures with `align(N)` below
    their fields' alignment were accepted as registers.
  - Vector loops are off on the A72: with `-mstrict-align`, needed before the
    MMU is on, clang makes them slower than plain ones. Compiling what runs
    before the MMU apart would allow them (a copy would take 2.8 times fewer
    instructions).
- **Unmaskable handlers after a firmware** (2026-12-20): `critical` masks by
  priority in the GIC, as Linux does for its pseudo-NMI, instead of in the
  processor; the fast interrupts are not used any more.
  - The GIC does not signal what its mask holds back, so `wfi` would sleep
    through it: `wait_for_interrupt` opens the mask meanwhile, with interrupts
    masked in the processor.
  - Leaving `critical` needs no barrier as long as `ICC_CTLR_EL1.PMHE` is
    clear: startup clears it, and panics if the firmware holds it set.
  - Priorities outside 1 to 14 are an error: they were clamped, so 14 and 15
    did not preempt each other, and 0 preempted `main`.
- **`std.collections.Vector`** (2026-12-20): std/collections.jack, ordinary
  Jack with no help from the compiler. tests/qemu/queue shares one with an
  interrupt handler.
  - Fixed on the way, a hole in the analysis of shared data: calling a
    function on it, or slicing it, was not a use, so races through them were
    not reported, and a slice could leave its critical section. Such a borrow
    is now a use of several accesses (`walk_borrow`), and what it gives ends
    with the section (`Root::Shared`).
  - The lifetime analysis tells a pointer into memory from a pointer held in
    it (`Root::Held`): taking a pointer out of a vector does not tie it to the
    vector.
  - `&` of a part of a shared variable is now a shared pointer too.
  - The interpreter evaluates slices (`Const::View`, which refers to the array
    where it is), and calls on a comptime constant.
- **Error messages** (2026-12-20): builds show the column, the line and a
  caret; `jackc check DIR` checks a program without building it. The parser
  knows the habits of other languages (`i++`, `->`, casts, `u32 a[4]`,
  `const`, ...) and says how Jack writes them (`foreign_word`,
  `foreign_operator`, `almost_a_declaration`); `sema/hints.rs` has the close
  names, the conversions and the rest.
  - tests/messages.txt has each mistake with the errors it gives, word for
    word; JACKC_BLESS=1 rewrites them, to be read before they are kept.
  - Fixed on the way, found by breaking the test programs at random: a type
    that names itself overflowed the stack; types, modules and functions used
    as values, unknown members of built-in types, bad format options and
    loops over a number reached the generator unreported; clang rejected
    valid programs such as `x == x`.
  - Examples state undeclared names on purpose, so those errors are kept apart
    (`Diagnostic::undeclared`).
- **C strings and semihosting** (2026-12-20): `str.from_c` and
  `std.c.terminate` are Jack, in std/c.jack, and so is
  `std.io.semihosting.write`, on one new primitive,
  `std.arch.aarch64.semihosting_call`. It exists on the A72 only.
  - The reference passed `&buffer` to `terminate`: it takes a slice, which an
    array becomes by itself, so that it is an ordinary function.
  - It gives the debugger 64 bytes at a time: each call stops the processor.
- **A command shell** (2026-12-20): examples/shell, the first program that is
  not a test: seven modules, received bytes queued by an interrupt, a clock, a
  table of commands that can fail. Same sources for QEMU and the LX2160A-RDB;
  the tests type a session at it, started by QEMU and after a firmware.
  - `jackc ... --with DIR` adds the modules of another directory: drivers/ has
    the UART, boards/ a board.jack for each board, examples/ the programs.
  - Added to the language, from what it made awkward: a function type says
    what the function fails with (`fn void(u8) fails E`), which the checker
    dropped silently; a function that cannot fail fits too, through an
    adapter in the C. A loop's variable, or an immutable local, that holds an
    element of a comptime table can be called (`keep_functions`).
  - Interrupts left as in the `default` table are not enabled: one raised by
    what a firmware left running would fire forever.
  - `hypervisor_call` and `secure_monitor_call`, to reset the board.
  - Placeholders take a width, for text too (`{name:10}`): spaces after text
    and before numbers, zeros with `08` (`sema/options.rs`). `{x:8}` padded
    with zeros before. tests/programs/widths compares with Python.
  - Reading an address where nothing answers stops the program, as any fault
    does; kept so for now.
- **A getting-started guide** (2026-12-20): documentation/getting_started.adoc,
  from the tools to the shell. Its programs are in examples/guide, and
  tests/guide.rs runs them and checks every excerpt and error it quotes.
  - boards/host, and the same `board.write` and `board.power_off` everywhere:
    one program runs on the computer, on QEMU and on a board. `jackc run` takes
    `--target qemu-a72`, and shows the output as it comes.
  - A pattern can leave out the start of a range (`..18`), as a slice can:
    without it, "below 18" had to be `else`.
- **VS Code** (2026-12-21): `jackc lsp` (src/lsp.rs, src/json.rs) is a language
  server that gives the errors of the programs open in an editor, with the text
  not saved yet.
  - A `jack.flags` file (src/project.rs) holds the `--with` and `--target` of
    the programs below it, for the editor and the command line. Its format is
    provisional.
  - A library's file is checked in one program that uses it; the reference's
    examples as `jackc examples` does (`--examples`).
  - editors/vscode: the extension, with no dependency; its README says how to
    package it. It has the same identifier as the one for the language before
    the reboot (0.1.0), which it replaces.
  - tests/lsp.rs drives the server. The extension's own tests need node, and
    `cargo test` does not run them: editors/vscode/test.
  - 0.3.0 (2026-12-24) colours what version 3 adds: `builtin`, operators
    declared with `operator +`, and `uint` or `float` without arguments.
  - 0.4.0 (2026-12-24): go to definition, hover and the outline. The checker
    records what each name refers to while it resolves it (sema/index.rs), when
    a program is checked and not built. src/names.rs answers from that and from
    the text, since a declaration in Jack says its whole type. tests/names.rs
    checks that every name of the programs leads to a declaration of that name.
  - 0.5.0 (2026-12-24): find references, and rename, in every program of the
    editor's folders (src/rename.rs). A rename reads the programs again with the
    new name before it answers: each name must refer to the same declaration as
    before, without a new error. tests/rename.rs renames one declaration in six of
    every program, all with `JACKC_EVERY=1`, and compares the C.
  - 0.6.0 (2026-12-24): completion. src/completion.rs puts a name of its own
    (`sema::HERE`) where the cursor is, with the least after it that the parser
    accepts. Where the checker meets it, sema/complete.rs checks each name that
    could be there, and keeps those that are no error: a rule of the language is
    not written twice. A new member of descriptions, or a new function of `std`
    that the compiler provides, needs its name in the lists there.
    tests/completion.rs removes one name in 40 from every program, all with
    `JACKC_EVERY=1` (a minute), and looks for it in what is proposed.
  - 0.7.0 (2026-12-24): the parameters of the function being called.
    src/signature.rs finds the call around the cursor, and replaces its arguments
    with a name (`sema::CALLED`), which completion's repair of the text handles;
    sema/signature.rs says what the callee can be. What `std` functions that the
    compiler provides take is written there. tests/signature.rs asks at one call
    in 20 of every program, all with `JACKC_EVERY=1`. All the overloads are
    shown: the arguments already typed choose none.
  - 0.8.0 (2026-12-24): the labels of loops, for all of these, and on hover what
    the compiler provides without a declaration (`panic`, `length`, `@T.size`).
    sema/provided.rs has a sentence for each: a new one needs its own, and
    tests/names.rs fails when a program uses a name that has none.
  - 0.9.0 (2026-12-24): renaming a module, which has the name of its file: from
    the name, or by moving a file or a directory in the explorer
    (`workspace/willRenameFiles`). `rename::relocate` finds the imports in the
    tokens, so in the branches that are not taken too, and proves itself like any
    rename; `project::moved_flags` changes the paths of jack.flags.
    tests/rename.rs renames every module of the programs and compares the C.
  - 0.9.1 (2026-12-24): what a review found. A library's file that is closed
    without being saved leaves no error; a rename also reads the programs that
    are checked outside the editor's folders, those under another program, and the
    folders added since; `jack.flags` is sent as it is typed, so that a move asked
    twice is done once. In the compiler, an index, a bound or an array's size has
    any integer type, whatever it is made of (`index_type` in sema/literals.rs).
  - 0.9.2 (2026-12-24): a second pass. A file's errors are those of every
    program known to have it, which are all checked when it changes.
- **Audit against the specification** (2026-12-21): about 150 small programs,
  one per rule, run on the host and on QEMU. The bugs it found are fixed:
  - `from` between bits and floats keeps the bits, in the program and at
    compile time (`ty::value_of_bits`); it converted the number.
  - An assignment to a `comptime mut` variable was ignored. The compiler now
    does it as it goes through the code, in the checker, the whole-program
    walk and the generator alike (`sema/comptime_vars.rs`). It is an error
    where it may not run exactly once: the specification now says so.
  - `panic` can stand where a value is expected (`catch panic("...")`); a
    receiver taken by value can be called through a pointer; two globals can
    point to each other. The first two failed in clang, the last one
    overflowed the compiler's stack.
  - The condition of an `assert` cannot read a register, nor do so, write a
    global or call C through the functions it calls (`Summary::effects`).
- **Comptime parameters in types** (2026-12-21): `u32[N] values`, `bits(N) x`,
  `in Pair(T)* p`, and results too.
  - `signature_of` resolves a signature with the comptime arguments in scope,
    and `bind_arguments` finds those of a call; both replace the substitution
    of type parameters in a type already resolved. `FnKey::args` holds them all.
  - A body is checked for each value it is specialized by, as it was for each
    type. Without its arguments a type that depends on them is `Unknown`, and
    `can_be_same` accepts `Pair(T)` for `Pair(u8)`.
  - Fixed on the way: `length` and `text()` of a `string(N)` through a
    pointer; specializations that never end took a minute to report.
- **Bytes and text at compile time** (2026-12-21): `string(N).format`,
  `str.from`, `T[].from`, and `from` between structures and bytes or bits.
  - A value goes through its bytes on the target: `encode` writes them for the
    generator and the interpreter alike, and `sema/bytes.rs` reads them back.
  - `sema/text.rs` formats as runtime/jack.h does; tests/formats.rs compares
    them, on every `f16` and on samples of `f32` and `f64`.
  - A `string(N)` is a `Const::Str` whose type is `StringN`.
  - `T[].from` of a local gives a view of it (`Const::View`), so that later
    changes show. Of a `mut` array, only between types that hold the same
    number, such as `u8` and `b8`: `i8[].from` is not computed.
  - A placeholder known at compile time is now part of the text around it in
    the program: fewer calls, and no formatting code when all are known.
  - The tag of a plain union is an enum named `Command.tag` (`tag_enum`).
- **Build options** (2026-12-21): `--option NAME=VALUE`, `--unchecked`,
  `--no-assertions` and `--comptime-limit N`, on the command or in jack.flags,
  whose options the command's replace.
  - `ty::Build` holds what `@build` describes, `ty::Setup` that and the target.
    `Flags::set` reads an option for the file and the command alike. The
    reference's examples have their own build, `Build::reference`.
  - An option that is not defined was the reference's in every program.
  - Found on the way: at module level, every branch of a `comptime if` was
    declared, and the first one used. `Checker::collect` now declares the
    branch that is taken, once the names its condition uses are known.
  - tests/options.rs runs the command.
- **C objects and libraries** (2026-12-21): `--with FILE.o` or `FILE.a`, for the
  host and for QEMU, in any order (`src/link.rs`, tests/linking.rs).
  - `stack(N)` and `calls(...)` are trusted for them. A C file of the program
    that calls one needs its `extern` in Jack too, for its stack.
  - Refused, with the reason: an object for another processor, a name that is
    defined nowhere or twice, a C section that no region holds (the linker
    placed it anywhere), constructors, which startup does not call.
  - A region that is too small: the message has the bytes needed, those
    available, and the largest functions and variables, by their names in
    Jack. The program is linked again with enough room to find them.
  - `src/elf.rs` reads what this needs of ELF files.
- **Every format of floating point** (2026-12-21): with `--soft-float`,
  `float(E, M)` for E from 2 to 11 and M from 1 to 52.
  - `float` in `std/types.jack` has the operations, for the formats that
    `ty::processor_has` refuses, and the generator calls them. A value of a format
    that C does not have (`ty::has_format`) is its bits, as a `bits(N)`.
  - At compile time `sema/soft.rs` computes exactly, then rounds once. Through
    an `f64`, formats of more than 24 bits would be rounded twice, and so would
    a decimal literal.
  - tests/soft_float.rs compares both, on 11 formats, `f32` and `f64` among
    them; unit tests compare the Rust side with the processor.
  - For a target without an FPU, `has_format` will depend on the target;
    conversions to integers and `std.math` still go through an `f64`.
- **The whole reference is built** (2026-12-21): tests/reference.rs makes a
  program of each example, with what it does not declare in
  tests/reference.txt, and builds it for the A72. 126 of 127 are built; the
  last one is the vector table of a Cortex-M. A new example needs an entry
  there when it uses names of its own.
  - The 16 error lines that `jackc examples` calls pending were checked by hand
    as whole programs, on that day: all are reported. They stay pending there
    because their examples use names they do not declare.
  - Found: a literal could not give two elements of one array.
- **The stack of compiled C** (2026-12-21): for an object or a library with the
  `.su` file of `-fstack-usage` beside it, `Image::calls` reads the calls from
  its instructions and relocations, and `stack(N)` is checked as for a C file.
- **Review of the specification by its author** (2026-12-21): 12 remarks, each
  reproduced, then fixed in the text, and in the compiler where it was wrong.
  - Wrong values, silently, before: a pointer, a slice or a pointer loop on a
    field of several bytes under `byte_order(big)`; a copy of such an array; a
    nested structure copied, pointed to or used as a receiver, which took the
    outer order. `Checker::no_address` now refuses such addresses, and those of
    bits; a structure keeps its own order everywhere, and must declare it inside
    a structure that declares one.
  - Arrays of elements smaller than a byte over several bytes, such as `b1[16]`
    or `bool[8]` in a plain structure, were written outside their field.
    `layout::packed_element` places them.
  - An immutable variable could be assigned at each turn of a loop.
  - Now accepted: `fn void(u8) f = table[i];` and `{ratio:08.3}`. Now refused:
    `out` and `inout` on a comptime pointer. A width counts the `0x` of bits.
  - tests/programs/byte_order compares compile time and the program.
  - Second pass, the same day: a structure inside a backed one must be backed,
    and declares no byte order. A float in a backed structure was converted as
    a number, not kept as its bits: `Gen` reads and writes every value through
    `value_of_bits` and `bits_of_value` now.
  - Third pass (2026-12-22): `from` between a backed structure and its bits
    keeps the value of the word, so it swaps bytes under `byte_order(big)`
    (`Checker::word_is_big`). To and from a byte array, it copies memory.
- **Review of the compiler's code** (2026-12-22): 10 bugs and 5 smaller ones,
  all real, all fixed.
  - What an expression does ran twice where the generated C, or the evaluation
    at compile time, needed it twice: `v[next()] += 1`, writes of bits, `match`
    on a union, shifts, `s[a..]`. The generator finds a place once, before the
    value (`pin` in cgen.rs); the interpreter names the results of the calls in
    a place (`with_calls_done` in eval.rs).
  - Through a volatile or shared pointer, a `for` and a copy of a structure of
    several registers are one access for each (`by_parts`).
  - Floats: clang fused `a * b + c`; `-ffp-contract=off` in both builds.
  - Names in C are joined by `$` (`j_main$S$f`), which no Jack name has.
  - Lifetimes: a value without a name is a local of its block
    (`walk_unnamed`); a store through a pointer held behind a parameter reaches
    what the caller's structure points to (`Dest::Held`, which counts the
    pointers followed).
  - Conversions keep `in`, `volatile` and `shared` (`keep_qualifiers`), and a
    pointer to another type is checked as a view of an array is.
  - An array computed at compile time has at most 2^24 elements. A global of
    zeros can be larger (`Const::Filled`).
  - A build's directory is removed with it (`WorkDir`), or once the program it
    runs has started. It stays when clang rejects the generated C.
  - tests/programs/evaluation_order and tests/generated.rs.
  - Second pass, the same day: the indices of a `..base` literal were still
    evaluated twice. A pointer that may be to static memory now has a root of
    its own (`Root::Static`), so that a local stored through it is refused, also
    through calls. `Optional(T*).from` refuses a pointer. Elements of what a
    call returns are read from a temporary (`gen_base`).
  - Third pass, the same day: a value without a name cannot be assigned, nor
    have its address taken (`unnamed_value` in mutability.rs). Found next to it:
    `x.@(name) = ...` and the argument of an `out` parameter did not check that
    what they write is mutable, so an immutable global could be written.
  - Fourth pass, the same day: the compiler refused valid code.
    - `t.@(f.name)` in a generic body: the loop variable of a `comptime for`
      whose elements are not known is now an unknown comptime value, not a
      runtime one. A structure can be filled that way: the copies of a
      `comptime for` run once each (`check_comptime_loop` in stmt.rs), and an
      assignment to a field that is not known counts for all of them until the
      specialization is checked (`flow_assign_some`).
    - Assigning `undefined` generates nothing but the calls of the place, and
      does not count as assigning a local. For what an `out` parameter points
      to, it does.
    - `x.@(name)` is a place at compile time too.
    - Kept: `f()[..][0] = 4` compiles and may lose the write, since a slice is
      something the value points to.
    - tests/programs/reflected_fields.
- **Known gaps**:
  - A global of more than 2^24 elements that are not zeros.
  - Targets: Cortex-M, which the reference's program layout is written for, and
    RISC-V.
  - At compile time, a view with another sign of an array that is `mut`, such as
    `i8[].from` on a `mut u8[4]`, is not computed.
- No other architecture before the board has run (decided 2026-12-21).
- Next, from 2027-01-04: the first run on the LX2160A. To check there with U-Boot's `bdinfo`:
  that 0x9000_0000 to 0x9400_0000 is free.

## Version 3

The reference describes it all; `proposals/v3_library_types.md` has the reasons.
Until a step is done, the examples that need it fail.

First, bugs of version 2. **Done** (2026-12-23):

1. A float made from bytes, and the bytes of a float, keep the bits.
2. In a `padded` structure, each field is stored as it is on its own, and so is
   the payload of a union that does not fit in the byte of its tag. A field is
   packed when its width is not that of its size (`stored_whole` in layout.rs).
3. A `match` anywhere in a `catch (e) { ... }` block. `e` can be of several sets:
   the generator uses its code.
4. The functions of `char` are computed at compile time. At module level, an
   assertion whose condition the compiler cannot compute is an error, where it
   passed without a word.

tests/programs/small_fields has them. The examples that wait for a step are in
tests/v3.txt: the tests skip them, and fail when one of them passes, so that it
leaves the list.

Then, in order:

5. Spare bits. **Done** (2026-12-23): `value_mask` in layout.rs says which types have
   some. The generator clears them in `T.from` of bytes (`without_spare`,
   `clear_elements`), in what an external function returns, and at the start of a
   function that C can call. No type that has some is viewed, nor seen as another.
   - Found next to it: an array made from bytes checked neither its size nor its
     enums, and an enum with a missing member made from bytes gave C that clang
     rejects. An array of such enums can now fail, like a structure.
   - tests/programs/spare_bits, and the C side in tests/programs/interop.
6. Backed structures of any width; `assert` in the body of a type. **Done**
   (2026-12-23). On its own, the word of a backed structure starts after its spare
   bits (`backed_word`); reflection still counts offsets from the word's first
   bit. The assertions of a generic type, and the errors of its layout, which
   were lost before, are reported where the program names the specialization
   (`check_specialized_types`), at the end of the check. Fixed on the way:
   conversions between structures, or from one to an enum or a number, were
   accepted without checking sizes or patterns, and are now errors; a union no
   longer converts to an integer or bits, nor an enum to another.
7. Overloading. **Done** (2026-12-23), in `sema/overload.rs`. `callee` chooses what a
   call calls and reports; `callee_of` is the same without reporting, for the
   generator and the analyses, and the interpreter's `chosen` gives it the types of
   its locals. A name alone is a `Val::Overloaded` until a function type chooses.
   - `check_overloads` runs first: no call may fit two functions, so a call that
     fits several is about a literal, or its declarations have an error already.
   - `std/math.jack` and `std/atomic.jack` are declared with `comptime for`. Their
     functions are `builtin`: the compiler keeps its code for them, so the machine
     code is the same. `builtin` is a keyword, refused outside `std`.
   - `comptime` blocks at module level and in the body of a type are the `layers` of
     a declaration. In a type, a condition is evaluated for each specialization
     (`is_declared`).
   - The second function of a name has `$1` after its C name, and so on.
   - Functions that are not public in the body of a type are now private to their
     module, as modules/visibility.jack says; nothing checked it.
   - A program changes when it gave two literals to `std.math`, as in
     `add_saturate(200, 100)`, or an enum or another float to `std.atomic`.
   - tests/programs/overloading compares compile time and runtime.
8. Operators, then number literals of user types, with `Q16` as the test.
   - Operators: **done** (2026-12-23), in `sema/operators.rs`. An operator is a
     function named `operator +`, which no call can write; its C name is
     `Q16$operator$add`. `declared_operator` says what an operator calls, for the
     checker, the interpreter, the generator and the analyses, so recursion, races,
     lifetimes and conditions go through it like any call.
   - `equality_error` says why `==` does not apply. It now looks inside: a structure
     that holds a slice, or a type of another module with private fields and no
     `==`, was compared before, or failed in the generator.
   - tests/programs/operators compares compile time and runtime.
   - Number literals: **done** (2026-12-23), in `sema/literals.rs`. `taken_literal`
     says when a type takes a literal: the checker, the interpreter and the analyses
     ask it before anything else. `literal_value` calls `from(str)` once for each
     type and text, and the generator emits the result as a constant, so no literal
     is converted at runtime. `Q16.from(0.25)` is a `Builtin::Literal`, which cannot
     fail.
   - Found next to it: `match` on a structure, a `str` or an array gave C that clang
     rejects, and on a `bool` or a float it passed; the reference allows none of
     them. `~` on what is not bits was not an error either.
   - Open: `1 catch 2`, where nothing can fail, is accepted.
   - From the review (2026-12-23): `T.from` of a number literal is that literal with
     the type `T`, everywhere: `f(u8.from(300))` passed 44. A `catch` on it is an error.
     A private `from` of another module does not count when one is chosen.
     What is made of literals without being written as one (`if (b) 300 else 1`,
     `comptime 300`, `[300, 1][n]`, an arm of a `match`) is checked in the same way, and
     takes the type of the operand, arm or element that it meets: `Checker::is_literal`.
     tests/programs/literals has them at runtime.
     The result of an operator cannot be dropped, like that of a call: `x == 5;` is an
     error, also in an arm of a `match`, or with a `catch`. A plain read is allowed.
     A `match` that is an arm of a statement is a statement: the parser says so.
     Third pass, the same day: an integer and a floating-point literal that nothing
     gives a type are an error in an `if`, a `match` and an array, as in `1.5 + 2`:
     `f"{if (b) 1.5 else 2}"` printed 1. `Checker::own_type` finds the type that a part
     of an expression has on its own once, and a sum asks its operands: a sum of 20
     literals after an `if` took 10 s to check, and nested arrays more. A read through a
     pointer or a slice that a function returns is a plain read: `ps().status;`.
     Fourth pass, the same day: a literal in the first branch of an `if` was not compared
     with the type expected (`u32* p = if (b) 77 else &g;` compiled); both branches are
     now. Mixed literals take the type of an operand, a branch or an arm after them: what
     is said of them waits until it is known that none has one. A `comptime for` over
     types runs at compile time too. Found next to it: what one branch of an `if`
     expression assigns counted as assigned after it.
     Then `&&` and `||`, which can leave their second operand out: `b && put(&v)` counted
     `v` as assigned after it. `Checker::check_condition` gives two states, where a
     condition holds and where it does not, to `if`, `while` and `if` expressions.
     Each turn of a `while` goes through its condition too, before it leaves.
     Fifth pass (2026-12-24): when the first branch of an `if` is not of the type
     expected, the second one is still compared with that type, not with the first.
     `_ = [1];` passed the check only: a discarded constant generates nothing, and other
     literals that nothing gives a type are `i64` or `f64` in C. `_ = [];` is an error.
     Open: an element of a slice of such an array, `_ = [1, 2][..][n];`.
   - tests/programs/number_literals compares compile time and runtime.
9. `builtin` declarations: integers first, then `bits`, `bool`, `char` and the text
   types, and floats last, which replaced `std/soft_float.jack`.
   - `@target.has_float`: **done** (2026-12-23). `processor_has` in ty.rs answers, from
     the `Target`. `f16` counts as one that a processor with `f32` has: it is computed
     as an `f32`, then rounded. `has_format` is another question, whether C has the
     format, which says whether a value is a `float` of C or its bits.
   - A format that the target does not have is an error in code that runs only:
     **done** (2026-12-23), in `sema/formats.rs`. The whole-program walk notes each
     format that a function uses, and `check_formats` reports those of the functions
     that run, once in each, and those of globals that are not `comptime`. A
     structure that holds such a format counts. A function that nothing calls, or
     that only compile time calls, is free to use them.
   - Integers: **done** (2026-12-23). `std/types.jack` declares `uint` and `int`, and
     `sema/declared.rs` reads it: the operators, and what `from` and `truncate` take
     and whether they fail. An integer has nothing that is not there. The type stays
     `Ty::Int`, so the interpreter and the generator did not change, and the messages
     are the compiler's own.
     - Against the version before: the same C for the 36 test programs, and the same
       messages for some 7000 functions, one for each operator and conversion between
       each integer and every kind of type. Checking takes 0.4 to 0.9 ms more, on
       7 to 14 ms.
     - The declarations are not checked in each program, for the time it takes:
       tests/declared.rs does it, and runs all of them against values computed apart.
     - Conversions from the floats of other formats, such as `float(8, 7)`, are still
       the language's: `float` can declare them.
   - `bits`, `bool` and `char`: **done** (2026-12-23), in the same file. The functions
     of `char` (`is_digit`, `to_upper`...) are ordinary Jack there, so the interpreter
     and runtime/jack.h no longer have their own; `char.is_digit(c)` works too.
     - The same C for 34 of the 36 test programs. The other two call these functions:
       one has the same code size at -O2, the other 92 bytes more on the A72, because
       `{'7'.digit_value()}` on a constant is no longer computed by the compiler, like
       any call outside a compile-time context. Checking takes 0 to 1.4 ms more, on 10
       to 18 ms.
     - Now errors, where the compiler gave a wrong value or failed in the generator:
       a literal that is not one of the type (`b8.from(300)`, `b8.from(5)`,
       `char.from(1.5)`); `bool` and `char` from what they do not declare
       (`char.from` of an `f32`); an enum member to what its backing type does not
       convert to, or could fail to (`i8.from` of an `E : u8`); a pointer to anything
       but `usize`; `truncate` to anything but an integer; a function of a value
       named without its call (`bool b = p.ok;`), for any type.
     - Now supported: `bool.from(b1)`, `b1.from(bool)`, `bool.from(bool)`, and
       `b8.from(char)` at compile time.
   - `str` and `string(N)`: **done** (2026-12-23), in the same file, with their `length`.
     `equals` and `from_c` are ordinary Jack, the second moved from `std/c.jack`;
     `text` and `format` are `builtin`. `equals` on slices is still the language's.
     - The same C for 32 of the 36 test programs. The code of the other four is as
       small at -O2 on the A72 or smaller (6% on `formats`), but for 16 bytes more on
       `comptime_bytes`. Checking takes no more than 0.5 ms more, on 9 to 20 ms.
     - Now errors, where the program was wrong or C was rejected: `str.from` of
       elements that are not 8 bits wide, or of a `bool`, an enum or a structure (go
       through `b8[]`), of a pointer and of a `string(N)`; `string(N).from` of anything
       else; `T[].from` of a `string(N)`, or of a `str` for wider elements; writing to
       the `length` of a `string(N)`.
     - Now supported: `str.from` of an array, viewed where it is as by `T[].from`;
       `str.equals(a, b)`; `equals` through a pointer.
   - `float`: **declared** (2026-12-23), in the same file, with nothing changed in how it
     is computed. A type cannot list every other format, so the conversions between
     `float(8, 7)` and `float(4, 3)`, or an integer, are the language's: only those from
     `f16`, `f32` and `f64` are declared.
     - The same C for the 36 test programs, and the same check time.
     - Now errors, where nothing was said: an enum from a float, and a union from or to
       one. `f32 has no Rem` is now `f32 has no operator %`.
   - Software floats: **done** (2026-12-23). `std/soft_float.jack` is gone: `float` has
     the operators and conversions in Jack where `@target.has_float(E, M)` is false, and
     `software_operator` and `software_conversion` give them to the generator. They need
     `--soft-float`, as before. The compiler still computes them itself at compile time.
     - tests/soft_float.rs builds 11 formats for a host without floating point, so `f16`,
       `f32` and `f64` are in software there too, and compares every operator and
       conversion with `sema/soft.rs`. An `f64` on a Cortex-M4 would use the same code,
       except to convert it to an integer and in `std.math`, which still use C's `double`.
     - The same C for the 36 test programs (apart from a line number), and software floats
       as fast as before, with slightly less code. Checking takes about 2 ms less,
       on 10 to 18 ms: the bodies are not checked in each program, tests/soft_float.rs
       builds them all.
     - The functions that are not `public` in a built-in type do not exist for a program.

Step 9 is kept only if nothing gets worse. Otherwise, the declarations can stay as
documentation, with a test that they agree with the compiler, or the reference goes
back to types without declarations. No program changes.

- the same results, compared as `tests/soft_float.rs` does;
- the same machine code for integers, and for `f32` and `f64` where the processor
  has them;
- error messages that still say `f32` and `u32`;
- no noticeable increase in compile time, measured on the test programs and the
  shell.
