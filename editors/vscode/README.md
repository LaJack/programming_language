# Jack for VS Code

- Colours for `.jack` files.
- The compiler's errors, underlined as you type.
- **Jack: Run Program**, also the triangle above the editor: runs the program
  of the open file in a terminal.

## Install

The compiler finds the errors, so it comes first. From the repository:

```
cargo install --path compiler
editors/vscode/package.sh
code --install-extension editors/vscode/jack-lang.vsix
```

If `jackc` is not in the `PATH` of VS Code, give its full path in the setting
`jack.path`. After a change to the compiler, install it again and use
**Jack: Restart Language Server**.

## Which program a file belongs to

The nearest directory above it with a `main.jack`. The libraries and the target
of the program come from the nearest `jack.flags`, one option per line, with
paths relative to that file:

```
# The board, and its drivers.
--with ../../drivers
--with ../../boards/qemu_virt
--target qemu-a72
```

It also takes the options of the build, such as `--option version=12`, which the
program reads as `@build.options.version`, and `--unchecked`. `jackc` without
arguments lists them.

A library's file is checked in a program that uses it. Without one, only its
syntax is checked.

## Tests

```
node test/grammar.js    # the colours
node test/client.js     # the extension, against compiler/target/debug/jackc
```
