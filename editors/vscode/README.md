# Jack for VS Code

- Colours for `.jack` files.
- The compiler's errors, underlined as you type.
- **Completion**: what can follow a `.`, the names in scope, the members of the enum
  that is expected, the labels after `break` or `continue`, and the modules after
  `import`. Ctrl+Space asks for it.
- **Signature help**: what a function takes, and the errors it can fail with, as
  its arguments are typed. Ctrl+Shift+Space asks for it.
- **Go to Definition** (F12, or Ctrl and a click), also into the standard
  library: into `compiler/std` when it is in the folder that is open, or else into
  a copy that can only be read.
- **Find All References** (Shift+F12), in all the programs of the folders that are
  open.
- **Rename Symbol** (F2), in all of them too. It is refused, with the reason, when
  something else would change. On a module, it renames the file, and in an import, a
  directory before it. A file or a directory that is renamed or moved in the explorer
  changes the imports in the same way.
- On hover, the declaration of a name and the comment above it, with the size of a
  type, the offset of a field, or the value of a constant. What the compiler provides,
  such as `panic`, `length` or `@T.size`, says what it is, and its value when it has
  only one.
- The outline of a file, also as Go to Symbol (Ctrl+Shift+O).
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

## What a rename does

The programs that have the name are checked again with the new one, before any
file changes. Each name must refer to the same declaration as before, and there
must be no new error. It is refused too when:

- the program has an error of syntax;
- the same name is where the compiler does not look, such as a branch of a
  `comptime if` that is not taken;
- something else looks for the name: `main`, the program hooks, or C, unless the
  declaration gives the symbol, as in `extern("name")`.

A module has the name of its file, so both change together, with the imports, the
uses and the paths of the `jack.flags` files. A name given by `as` changes alone. The
explorer moves a file in any case: when the imports cannot follow, a message says why.

Comments keep the old name, and so does text, but for `x.@("name")`. A program is
known by its `main.jack` and its `jack.flags`: when a file that no program has
contains the name, a message says where.

## What completion proposes

The program is checked with each name that could be there, and those that would be
an error are left out: what is private to another module, or a function without a
receiver after a value. So it knows only what the compiler reads: there is nothing
in a branch of a `comptime if` that is not taken, nor in a file that no program
uses. It proposes the names of a module that is imported, not those of the others.

## What has no answer

- For a definition or a rename, what the compiler provides without a declaration, such as `panic`,
  `std.io.stdout.print` or the `length` of a slice.
- The branches of a `comptime if` that the program does not take.
- The insides of `std/types.jack`, which the compiler does not check again for
  each program.

While a file has a syntax error, the answers are those of its last version
without one, for the names outside what changed since.

## Tests

```
node test/grammar.js    # the colours
node test/client.js     # the extension, against compiler/target/debug/jackc
```
