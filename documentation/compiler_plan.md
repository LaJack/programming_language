# Jack compiler: plan for a first version

This file is the shared work plan for the first Jack compiler, `jackc`. Keep the
**Status** section current in the same change as the work, so that anyone,
person or agent, can pick up where the last one stopped.

The specification is `documentation/language_references.adoc`, tagged
`spec-v1-draft`. When the compiler and the spec disagree, one of them has a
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
milestone 6 has to settle, and possibly feed back into the spec:

- the exception vector table is code (16 entries at `VBAR_EL1`), and
  interrupts arrive through the GIC: the `vectors` hook becomes the GIC's
  dispatch table, behind std entry stubs;
- priorities map to GIC priority registers;
- startup sets the stack pointer itself, chooses the exception level (EL3 on
  the board, EL1 or EL2 under QEMU), and parks the secondary cores until
  multi-core is specified;
- there is no flash: code and immutable globals live in DRAM, read-only only
  once the MMU is on;
- with the MMU off, memory is Device memory: unaligned accesses fault, and
  exclusive accesses (`std.atomic`) may not work, so a minimal MMU setup is
  likely part of startup.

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
   values, `@build.comptime_limit`. Settle the open issue below before
   starting.
5. **Checks within a function.** Mutability, definite assignment, pointer
   modes, results, errors and `fails`, match exhaustiveness, overflow and
   bounds on comptime values.
6. **C generation.** First a host program that prints through
   `stdout_write`; then `never main()` blinking an LED on the QEMU target,
   with the std startup, the memory map and the vector table.
7. **Whole-program analyses.** Call graph, recursion, stack bound,
   concurrency (`shared`, `critical`), pointer lifetimes, and the C call graph
   (`stack`, `calls`, `keeps`).

## Open issue to settle before milestone 4

`@f.stack_size` is a comptime value, but the real stack size is known only
after code generation. If comptime code reads it and changes the program, for
example by choosing a buffer size from it, the result depends on itself. Two
ways out:

- restrict its uses to assertions and the final stack check, which cannot
  change the code;
- or compute it from the compiler's own conservative estimate before
  generating code, and check the C compiler's figure against it.

## Toolchain

- Rust through `rustup` (stable).
- clang, and `ld.lld` for linking bare-metal AArch64 images.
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

## Status

- Specification tagged `spec-v1-draft`.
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
    errors wait for specialization (milestone 4).
  - "Accepts every bit pattern" serves volatile pointers (with the register
    sizes), views, `.from` copies, and values received from C.
  - Through a volatile pointer, a write inside a register is rejected.
  - Reflection gives descriptions as comptime values (`Const::Desc`);
    `stack_size` waits for the open issue above, `@build` and most of
    `@target` for milestone 4. A comptime `assert` is checked.
  - The compiler chose what the spec leaves open; to settle in the spec:
    `string(N)` is laid out as its N bytes, then a `usize` length, padded;
    `char` accepts every bit pattern; an error set is laid out like a plain
    enum; the generics of pointers, arrays and slices have no name, and
    `float`'s arguments no parameter names.
- Next: milestone 4, the comptime interpreter. Settle the `@f.stack_size`
  issue first.

`JACKC_PENDING=1 cargo run -- examples` lists the pending error lines, and
`JACKC_VERBOSE=1` the message reported on each marked line, to compare with
its marker.
