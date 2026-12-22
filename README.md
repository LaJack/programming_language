# Jack

Jack is a programming language for embedded software and bare-metal programming.
It aims to report at build time what usually goes wrong at run time on a small
target:

- **No hidden cost.** No runtime checks, allocation or zero fill that the
  program did not write. Checked builds add checks for overflow and division.
- **Known memory use.** Every size is known at compile time, and the worst-case
  stack, interrupts included, must fit or the build fails.
- **Interrupts checked for races.** The compiler knows which data each handler
  shares with the rest of the program.
- **Registers as written in the datasheet.** Bit fields, reserved bits and byte
  order have an exact layout.
- **Code that runs at compile time**, for tables, generic code and configuration,
  instead of a preprocessor.
- **C interoperability**, in both directions.

For example, `main` and an interrupt handler both change `ticks` here:

```c
shared u32 ticks = 0;

interrupt(1) void tick() {
    ticks += 1;
}

never main() {
    ticks += 1;
    loop { }
}
```

The compiler refuses the one in `main`, which the handler could interrupt halfway:

```
error: tick can preempt this read-modify-write of ticks
```

Inside a `critical { }` block, it is accepted.

## Status

Jack is young, and both the language and the compiler can still change. The
specification is a draft, tagged `spec-v2-draft`.

The compiler, `jackc`, is written in Rust and generates C, which clang compiles.
Programs run on:

| Target | State |
|---|---|
| Your computer | works, for programs without interrupts |
| Cortex-A72, on QEMU | works, with interrupts |
| NXP LX2160A-RDB (Cortex-A72) | builds, not tried on the board yet |

Cortex-M and RISC-V are not supported yet.

## Getting started

You need [Rust](https://rustup.rs), clang, lld and QEMU. On Ubuntu, Debian, or
Windows with WSL:

```console
$ sudo apt install clang lld qemu-system-arm
$ cd compiler
$ cargo install --path .
$ jackc run examples/guide/1_hello
Hello from Jack
```

[Getting Started with Jack](documentation/getting_started.adoc) goes on from
there, up to a command shell driven by interrupts.

## Documentation

- [Getting started](documentation/getting_started.adoc): a guide for people who
  know C.
- [Language reference](documentation/language_references.adoc): the
  specification, through examples.
- [Compiler plan](documentation/compiler_plan.md): the design of the compiler,
  what is done and what is missing.

GitHub does not show the examples that the first two include from other files. To
read them in full, install [Asciidoctor](https://asciidoctor.org) and run:

```console
$ asciidoctor documentation/getting_started.adoc documentation/language_references.adoc
```

This writes an HTML page next to each.

## Repository

- `compiler/`: the compiler, its standard library, drivers, boards and example
  programs.
- `documentation/`: the guide, the reference and its examples.
- `editors/vscode/`: the [VS Code extension](editors/vscode/README.md), with
  colours, errors as you type and a button to run a program.

To run the compiler's tests, which also check the examples of the reference and
of the guide:

```console
$ cd compiler
$ cargo test
```

## License

[MIT](LICENSE)
