# Jack Language Reference

This document describes the current Jack language as implemented by the
Python bootstrap compiler. It is intentionally small and descriptive rather
than a complete formal specification.

Jack is an experimental systems language centered around explicit compile-time
execution. Code marked `comptime` is evaluated by the compile-time pass and is
removed from the runtime program. The resulting runtime program is lowered to
typed HIR for interpretation and backend processing.

## Compiler Pipeline

The bootstrap compiler uses this pipeline:

```text
source -> module loading -> AST -> comptime -> typed HIR -> runtime consumer
                                                    |-> interpreter
                                                    `-> cleanup -> LLVM -> Clang
```

`compile_to_hir` is the canonical source-to-runtime boundary. It consumes all
compile-time constructs, validates the resulting runtime program, and lowers it
to typed HIR. The interpreter executes `HIRProgram` directly.

`CompilerDriver` owns native compilation and hands cleaned HIR to the LLVM
backend, which emits textual opaque-pointer LLVM IR without depending on LLVM
libraries. It is the only native backend (D1).
Source spans retain their canonical module path through this pipeline. Native
builds requested with `-g` emit function and statement locations for Jack
sources through LLVM debug metadata.

`lower_hir_static_cleanups` copies deferred statements to every scope exit,
including error paths, in HIR for native builds; the interpreter executes HIR
before that pass and runs deferred statements from its scopes. Neither consumer uses the source AST as a runtime side
table. HIR records the entry module and ordered module dependencies. Fixed-array extents are normalized to integer metadata during HIR
lowering, so source expressions do not remain attached to runtime types.

## Source Files

Jack source files usually use `.jack` or `.jk`.

Whitespace is insignificant outside tokens. Line comments use `//`; block
comments use `/* ... */`.

Statements end with `;` except block statements and declarations whose syntax
already ends with `}`.

```jack
i32 value = 1;
print(value);
```

## Modules

A file may declare a module name at the top:

```jack
module app.main;
```

Imports must appear before normal declarations:

```jack
import std.io;
import geometry as geo;
import protocol.frame.{Frame, Id};
```

Declarations are private by default. Use `pub` to export a top-level function,
struct, view, variable, or extern declaration from a module.

```jack
pub i32 add(i32 left, i32 right) {
    return left + right;
}
```

Imported modules are flattened internally by the bootstrap compiler, but module
metadata is kept so private declarations remain private.

## Declarations

Variable declarations always require an explicit type:

```jack
i32 count = 0;
u8[16] buffer = [0; 16];
```

A declaration without an initializer creates no value. The variable must be
definitely assigned before it is read, borrowed or passed:

```jack
void layout(bool wide) {
    i32 width;
    if (wide) { width = 80; } else { width = 40; }
    print(width);
}
```

The check follows control flow (D17):

- A path that returns or raises does not reach the code after it, so
  `if (c) { width = 80; } else { return; }` leaves `width` assigned.
- A loop body may run zero times; an assignment inside it does not count after
  the loop.
- The right operand of `&&` and `||` runs on one outcome of the left one. A call
  there that assigns through an `&out` argument counts only where it ran:
  `if (ready && fill(x)) { print(x); }` is accepted, but `x` stays possibly
  unassigned after the `if`.
- A `catch` handler starts from the states at the operations in the `try` body
  that can raise the error it catches: a call, `raise` or `rethrow`, taken
  before the call's `&out` arguments are assigned. An error an inner handler
  does not catch reaches the outer one. A handler no operation can reach starts
  from the state before the `try`.

A struct can also be assigned one field at a time; each field is tracked
separately, and the struct can be used once all are assigned.
Anything else is assigned as a whole, so `u8[4] b; b[0] = 1;` is rejected.
`MaybeUninit(T)` storage is not tracked and needs no assignment. A global
must have an initializer or use constructor syntax, because nothing can show it
is assigned before a function reads it.

Comptime code follows the same rules as it executes (D14): comptime storage
starts unassigned rather than zero-filled, and comptime evaluation reports a
read of an unassigned value, a write to part of an unassigned value other than
a struct field, a normal return that leaves an `&out` parameter unassigned, and
a write through an `&in` borrow when they happen. A comptime global without an
initializer is unassigned until a later `comptime` statement assigns it. A path
comptime does not execute is not checked by it.

Constructed variables use direct construction syntax:

```jack
Widget widget(value);
```

This declares `widget` and runs its constructor on it; it does not create a
temporary object and then copy it.

Functions declare their return type first:

```jack
i32 add(i32 left, i32 right) {
    return left + right;
}

void reset() {
    return;
}
```

`void` is only valid as a return type.

## Primitive Types

Built-in primitive types are explicit about size:

- signed integers: `i64`, `i32`, `i16`, `i8`
- unsigned integers: `usize`, `u64`, `u32`, `u16`, `u8`
- endian-explicit signed integers: `be_i32`, `le_i32`
- raw byte values: `b64`, `b32`, `b16`, `b8`
- floats: `f64`, `f32`
- booleans: `bool`
- strings: `str`
- compile-time type values: `type`

Boolean literals are `true` and `false`.

Raw byte types are storage/transport values. They can be assigned, compared,
printed, and converted explicitly, but integer arithmetic on raw byte types is
rejected.

Unary `-` negates signed integers, including endian-explicit ones, and floats.
Unsigned, raw byte, and other operands are rejected. `-x` behaves like `0 - x`
for integers, so negating the minimum wraps to itself, and float negation also
flips the sign of zero. A minus applied to
a numeric literal forms a negative literal, which takes its type from context
and is range-checked as a whole, so `i8 x = -128;` is valid and `u8 y = -1;` is
not. Unary `~` flips the bits of integers and raw bytes.

Conversions use type-call syntax:

```jack
u8 byte = u8(255);
i64 wide = i64(byte);
f32 ratio = f32(3);
b32 raw = b32(be_i32(45));
```

Explicit integer conversions truncate; see Integer Arithmetic. Converting
endian-explicit integers to raw bytes exposes their byte order.

A conversion is implicit, where a value is stored, passed or returned, only if
it never loses a value:

- to a wider integer of the same signedness, such as `i8` to `i64`;
- from an unsigned integer to a wider signed one, such as `u8` to `i32`;
- from `f32` to `f64`;
- from an integer to a float that represents every value exactly: up to 16
  bits for `f32` and up to 32 bits for `f64`.

`usize` counts as at least 32 and at most 64 bits wide, so `u32` converts to
`usize` and `usize` to `u64`, but `u64` does not convert to `usize`.
Endian-explicit and raw byte types never convert implicitly. Every other
conversion needs a type call, such as `i8(x)`.

Numeric literals take their type from context: `u8 x = 200;` and
`f32 y = 1.5;` are valid when the value fits. In a binary operation, a literal
takes the type of the other operand, so `count + 1` with `count: usize` is a
`usize` addition. The literal must fit that type, and a float literal only takes
a float type. A literal shift count is a `u32`. When both operands are literals,
they keep their own types, `i32` and `f64`.

### Integer Arithmetic

Integer arithmetic is unchecked, so it costs no more than the machine
instruction. Overflow in `+`, `-`, `*` and unary `-` wraps in two's complement,
and an explicit conversion such as `u8(x)` keeps the low bits, so `u8(300)` is
`44`. A literal must still fit the type it initializes: `u8 x = 300;` is an
error.

Division and remainder by zero, `MIN / -1` and `MIN % -1` are undefined
behavior, as is an out-of-range index. Native code does not check them. The
interpreter and comptime report them as errors, and otherwise compute exactly
what native code computes.

Division rounds toward zero, and the remainder takes the sign of the dividend:
`-7 / 2` is `-3` and `-7 % 2` is `-1`. Float remainder follows the same rule.
Shifts are bit operations: a count greater than or equal to the bit width gives
`0`, and bits shifted out are discarded. Floats follow IEEE 754.

See D18 and D19 in `design-decisions.md`.

## Arrays, Slices, And `len`

Fixed arrays are written with a size and initialized with an array literal:

```jack
u8[3] digits = [1, 2, 3];
u8[16] buffer = [0; 16];
buffer[0] = 42;
```

A list literal `[a, b, c]` has one element per array element, evaluated left to
right; if an element raises, no array is produced. A repeat
literal `[value; N]` evaluates `value` once and copies it into every element;
`N` must be a compile-time integer. Array sizes and repeat
counts may be literals, comptime values, or `const` globals declared earlier, and
must be non-negative integers. A trailing comma is
allowed and `[]` initializes a zero-length array.

An array literal has no type of its own. It takes the type of the array value it
initializes: a declaration, an assignment, a return value, a struct field, or a
comptime or constant initializer. Its length must match, and each element is
copied into its slot. Other uses, such as `print([1, 2])`, `[1, 2][0]`, or an
argument to a borrow parameter, are rejected. Array types do not nest, so
neither do literals.

Slices use an empty size:

```jack
&inout u8[] window = &inout buffer[4..8];
```

Fixed arrays are values and copy element by element. Slices are borrows,
so parameters that accept shared array storage use a borrow slice type:

```jack
void fill(&out u8[] dst) {
    dst[0] = 10;
}
```

`len(value)` returns the length of an array, slice or `str` as a `usize`. A
slice stores its length as a `usize`.

## Borrows

A borrow is a pointer with an access mode (D16):

- `&in T` is readable.
- `&out T` is writable. Through a sized referent it is also readable once
  definite assignment proves the place assigned; an `&out` slice and an `out`
  view field are write-only. See [`&out` Parameters](#out-parameters).
- `&inout T` is readable and writable.

An `&in` or `&out` borrow can be made from an `&inout` one, but never the
reverse, and a view field grants only the access its own mode declares.

```jack
void copy(&in u8[] src, &out u8[] dst) {
    dst[0] = src[0];
}
```

Calls use uniform value syntax. The parameter type determines which temporary
borrow is created:

```jack
copy(source[..], destination[..]);
```

There is no lifetime, escape or aliasing analysis. Two writable borrows may
refer to the same place, a place may be read or written while a borrow of it
exists, and a function may return a borrow of one of its locals. Using a borrow
whose storage has ended, or that a collection has moved by growing, is
undefined behavior, as in C; neither the compiler, the interpreter nor comptime
execution reports it.

Only places and call results can be borrowed: `&in 5` and `&in (a + b)` are
rejected. A borrow that outlives its full expression, because it initializes a
variable or is returned, cannot point into a temporary: `&in make()` and
`&in make().field` are rejected there when `make` returns a value, as C rejects
`&f()`. Reading a borrow, slice or `str` value out of a temporary copies its
pointer and is allowed.

### Chained Receivers And Temporaries

Member access, calls, indexing, and slicing compose as postfix expressions.
Methods returning borrows can be used directly as receivers without introducing
an intermediate local:

```jack
project.file(file_id).node(node_id).span();
owner.get_mut().value = replacement();
```

Assignment resolves its target once, before evaluating the replacement. The
replacement may write the place the target was reached through; if it moves the
target's storage, the store is undefined behavior. If target evaluation raises,
the replacement is not evaluated; if replacement evaluation raises, no
assignment takes place. An immutable receiver never permits mutation through a
chain.

Intermediate results live until the end of the full expression. This allows a
temporary to supply a borrow to an enclosing operation:

```jack
print(make_vector().get(0));
```

A temporary ends with its full expression and is not released: a temporary
that owns resources leaks unless the code names it and releases it. An explicit
borrow of a temporary cannot be stored or returned past that boundary. A borrow
that a method returns is not traced to its receiver, so
`&in i32 value = make().borrow_value();` compiles and dangles; introduce a named
owner when the borrow must survive into a later statement. Receivers and arguments are
evaluated exactly once from left to right. Short-circuited operands and
unselected match arms create no temporaries. Calls remain statically resolved:
chaining does not introduce function values or dynamic dispatch.

## Copies

Values copy as bytes (D15). A plain parameter, an assignment, a return, a struct
field and a union payload all receive a copy, whatever the type; a borrow
parameter aliases its argument for the duration of the call:

```jack
void inspect(File file) { }
void update(&inout File file) { }

inspect(file);
update(file);
```

Copying a value copies the pointers it contains, not what they point to: two
copies of a `Vector` or a `File` refer to the same storage or handle, as in C.
Copies are never customized, and nothing tracks which copy still owns a
resource; release it exactly once, through one of them. A deep copy is an
ordinary method that code calls explicitly. There is no `move`.

A borrow has no lifetime of its own (D16): it is valid while the storage it
points to is. Nothing is destroyed implicitly (D15): code releases
resources by calling their `deinit` (or another releasing method) explicitly,
usually through `defer` or `errdefer` (see [Deferred Statements](#deferred-statements)).

## Views

Views describe partial borrow interfaces over a struct. A view is not a value
type; it must be used behind an explicit `&inout` borrow. Individual view fields
carry their own access modes.

```jack
view PacketChecksumView {
    in i32 header;
    out i32 checksum;
}

void refresh(&inout PacketChecksumView packet) {
    i32 header = packet.header;
    packet.checksum = header + 1;
}
```

A view restricts what code may do through it; it does not prevent other
borrows of the same struct.

## Structs And Methods

Struct fields are declared inside `struct` definitions:

```jack
struct Counter {
    i32 value;
}
```

Methods are declared inside a struct. Every method must declare an explicit
`self` borrow as its first parameter:

```jack
struct Counter {
    i32 value;

    init(&out self, i32 value) {
        self.value = value;
    }

    i32 get(&in self) {
        return self.value;
    }

    void add(&inout self, i32 delta) {
        self.value = self.value + delta;
    }
}
```

`&in self`, `&out self`, and `&inout self` are shorthand for borrowing the
owning struct type. A method may also declare `self` as a compatible view:

```jack
void refresh(&inout PacketChecksumView self) {
    self.checksum = self.header + 1;
}
```

Constructors are named `init`, return `void` implicitly and declare `&out self`:

```jack
struct Counter {
    i32 value;
    init(&out self, i32 start) { self.value = start; }
}

struct Clock {
    u64 ticks;
    init(&out self) { self.ticks = 0; }
}

Counter counter(3);
Clock clock();     // runs init with no arguments
```

`x.init(...)` is an ordinary call on `x`, so `Counter c; c.init(3);` also
constructs a value, and calling it on an assigned `c` assigns it again.

### `&out` Parameters

A caller may pass an unassigned place to an `&out T` parameter of sized type.
The place is assigned after a normal return, and the callee must assign it
(D16):

- In the callee the parameter starts unassigned. A field of an unassigned
  struct, or the whole parameter, is assigned by assignment or by passing it to
  another `&out` parameter. Assigning to a part of something still unassigned is
  rejected: assign it as a whole.
- Nothing can be read before it is assigned; once assigned it is readable. A
  method cannot be called on `self` until every field is assigned.
- Every field must be assigned on every path that returns normally. Fields of
  type `MaybeUninit(T)` are exempt.
- The argument may be any writable place, assigned or not: nothing is destroyed
  (D15). A temporary argument is allowed and its new value is discarded.
- If the callee raises, a place that was unassigned before the call stays
  unassigned, and nothing the callee had assigned is released: a constructor
  that owns resources releases what it built with `errdefer`.

Definite assignment cannot track the elements of a slice, so an `&out T[]`
parameter is write-only: the callee need not assign it and cannot read it, and
the caller must pass assigned storage. `File.read` uses one to write only the
bytes it reads.

By convention a type that owns a resource releases it with an ordinary method
named `deinit`, conventionally `void deinit(&inout self)`. Nothing calls it
implicitly; code calls it explicitly, usually through `defer`. It is not
special to the compiler.

## Generic Structs

Generic structs use explicit `comptime` parameters:

```jack
struct Box(comptime type T, comptime usize N) {
    T[N] storage;
}

Box(i32, 4) box = Box(i32, 4) { storage = [0; 4] };
```

The compile-time pass specializes generic struct instances into concrete
runtime struct declarations.

Generic functions with `comptime` parameters can also be specialized:

```jack
i32 add_offset(comptime i32 offset, i32 value) {
    return offset + value;
}

i32 y = add_offset(3, 10);
```

## Type Aliases

A module-level comptime type binding whose initializer spells a type names that
type:

```jack
pub comptime type Index = u32;
pub comptime type Tokens = Vector(Token, SystemAllocator);
comptime type Digest = u8[32];
comptime type Bytes = u8[];

Tokens tokens(allocator, usize(0));
usize count(&in Bytes bytes) { return len(bytes); }
Index first = Index(i64(7));
```

An alias is transparent: it is the same type as its target, so values convert
freely between the two spellings and diagnostics name the target. Aliases work
wherever a type is written: declarations, generic and comptime type arguments,
struct literals, union variants, `sizeof`, and conversion calls. A conversion
call through a type value (`Index(x)`, or `T(x)` for a type parameter bound to a
primitive) converts like the primitive it names; other types have no conversion
call.

An alias may name a primitive, `str`, a struct, a union, a generic instantiation
with every argument given, a fixed array, a slice, or another alias. A slice
alias, like the slice type it names, is used behind a borrow (`&in Bytes`). An
alias cannot name `void`, `type`, an interface, a generic type without
arguments, a borrow (borrow modes belong to each use), or a raw pointer type.
Jack has no nested array or slice types, so an alias that names an array or
slice cannot take another array or slice suffix, and slice types are spelled
`T[]`, never `T[..]`. There are no generic aliases.

Visibility applies to the name a use spells. A `pub` alias can be imported and
used without importing what it names; it may only name public types, so it
cannot export a private one. A private alias stays private to its module.

## Interfaces And Constraints

Interfaces are compile-time contracts with an implicit implementing type named
`Self`. They do not create runtime interface values or use dynamic dispatch:

```jack
pub interface Serializable {
    usize size(&in self);
    void write(&in self, &out u8[] destination);
}
```

Implementations live outside struct declarations. A block may define an
interface-scoped method or forward an exactly matching inherent method with
`use`:

```jack
Message implements Serializable {
    use size;

    void write(&in self, &out u8[] destination) {
        // implementation
    }
}
```

An implementation must be declared by the module owning either the type or the
interface. Every requirement must appear exactly once, and signatures must
match after substituting `Self`, including borrow modes and `raises`.

A type parameter lists the interfaces it requires, joined by `+`. A generic
body may call only what those interfaces declare, and each type argument must
implement every one of them:

```jack
void save(comptime type T: Serializable, &in T value, &out u8[] destination) {
    value.write(destination);
}
```

Stage 0 checks a generic body after specializing it, for each instance its
runtime code uses. The bootstrap checker also checks generic bodies before
specialization.

## Compile-Time Execution

The `comptime` modifier marks declarations or statements that must run during
the compile-time pass:

```jack
comptime i32 offset;
comptime offset = 2;
comptime offset = offset + 5;

i32 y = offset;
```

No `comptime` statement or variable remains in the runtime AST.

`comptime` values may be used to specialize types, specialize functions,
initialize runtime constants, or perform compile-time IO through registered
host bindings.

Comptime structs and arrays can be manipulated during the compile-time pass.
Plain scalar data may cross from compile time to runtime; opaque host values and
comptime memory resources cannot be materialized as runtime values.

```jack
comptime u8[4] buffer = [0; 4];
comptime fill(buffer[..]);

u8 first = buffer[0];
```

### Computed Union Types

A comptime type binding can materialize a nominal union from metadata assembled
by ordinary Jack code:

```jack
comptime str[3] names = ["idle", "running", "failed"];
pub comptime type State = Union(names[..]);
```

`Union` also accepts `UnionVariant` descriptors. `variant` and `field` describe
variants and their payloads as a source-declared union would. The generated type is nominally owned by its binding;
an initializer that spells an existing type creates a [type alias](#type-aliases)
instead.
Bindings are immutable, become visible in source order, and generated variants
cannot be renamed independently.

Ordinary `Vector`, `String`, allocator, and error behavior are available while
constructing metadata. `Vector.as_slice()` provides the
immutable slice accepted by `Union`. Comptime filesystem access is read-only;
successfully opened files become compiler dependencies. Creation, append,
read-write access, and output streams are rejected during comptime evaluation.
Live editor analysis defers host IO until a saved or explicit full analysis.

### Immutable Runtime Constants

`const` materializes a comptime result as an immutable runtime global:

```jack
pub const u16[4] transition = comptime build_transition();
```

The declaration requires an explicit fixed-layout type and a `comptime`
initializer. Numeric and boolean primitives, raw bytes, fixed arrays, structs,
and unions composed from those values may be materialized. Strings, slices,
borrows, pointers, allocator tokens, metadata handles, and resource-owning
values may not escape comptime storage. Constants may be read or borrowed with
`&in`, but cannot be assigned or mutably borrowed. Native backends emit
them in read-only storage.

## Tagged Unions And Matching

Unions are nominal and tagged. Variants are declared in source order and may
be fieldless or carry payload parameters, which are values rather than borrows:

```jack
union Option(comptime type T) {
    none;
    some(T value);
}
```

Fieldless variants are values (`Option(i32).none`), while payload variants are
constructed with calls (`Option(i32).some(42)`); payloads are copies. Payload
borrows, a custom `init`, and recursive by-value layouts are rejected.

A match either borrows its value or copies it:

```jack
match (&in value) { .some(item) { inspect(item); } .none { } }
match (&inout value) { .some(item) { update(item); } .none { } }
i32 result = match (value) {
    .some(item) => item,
    .none => 0,
};
```

Borrowed matches bind payload borrows with the same mode; a match on a value
binds copies of its payloads. Arms must be exhaustive; `_` is permitted only once as the
final catch-all. Statement arms use blocks, expression arms use `=>` and must
all produce exactly the same type.

Fieldless unions support `==` and `!=`. Payload unions must be inspected with
`match`. `std.option` provides generic `Option(T)` with `none`, `some`,
`is_some`, and `is_none`.

## Control Flow

Jack supports `if`, `elif`, and `else`:

```jack
if (value == 0) {
    print(value);
}
elif (value == 1) {
    print(value);
}
else {
    print(value);
}
```

### Lexical Blocks

Standalone braces introduce an unconditional lexical scope:

```jack
i32 value = 1;
{
    &in i32 borrowed = &in value;
    print(borrowed);
}
value = 2;
```

Blocks may be empty or nested and do not take a trailing semicolon. They are
statements, not expressions. Locals end at the closing brace, and the block's
deferred statements run, including on return and error propagation.
Assignments to outer variables remain effective afterward. Blocks inherit, but do not grant, unsafe access.
Module-level declarations remain module-level; a block cannot export declarations
or contain imports, local functions, or local nominal types.

`comptime { ... }` executes the complete body during compilation in a child scope,
without repeating `comptime` on each statement. It emits no runtime statements:

```jack
comptime i32 total = 0;
comptime {
    i32 increment = 3;
    total = total + increment;
}
print(total);
```

Comptime locals do not escape, runtime values cannot be read during comptime
execution, and a comptime block cannot return from an enclosing runtime function.
Existing comptime IO permissions and dependency recording still apply. Ordinary
top-level blocks belong to legacy runtime programs and cannot coexist with typed
`main`; fully comptime blocks may coexist with typed `main`.

Loops use `while` and C-style `for`:

```jack
while (i < limit) {
    i = i + 1;
}

for (usize i = 0; i < len(buffer); i = i + usize(1)) {
    print(buffer[i]);
}
```

When a conditional or loop is marked `comptime`, it is evaluated and unwound
during the compile-time pass:

```jack
comptime usize i = 0;
comptime u8[4] buffer = [0; 4];
comptime while (i < 4) {
    comptime buffer[i] = u8(i);
    comptime i = i + 1;
}
```

## Errors

Errors are raised as struct values:

```jack
struct AccessError {
    i32 code;
}

void write() raises AccessError {
    raise AccessError { code = 1 };
}
```

A function can declare a concrete error set:

```jack
void run() raises AccessError {
    write();
}
```

Or request inference with a bare `raises` clause:

```jack
void run() raises {
    write();
}
```

The compile-time pass resolves inferred `raises` clauses before runtime
validation.

Errors can be caught with `try`/`catch`:

```jack
try {
    write();
}
catch AccessError err {
    print(err.code);
}
```

A handler can list several error types, and `catch { }` handles every error
that no earlier handler catches. Only a handler for a single type can bind the
error:

```jack
try {
    run();
}
catch AccessError err { print(err.code); }
catch ParseError, FormatError { print(1); }
catch { print(2); }
```

Each error goes to the first handler that catches it, so a catch-all comes
last. Inside a catch block, `rethrow;` raises the caught error again: one of
the errors that reached the handler. A handler's body, including a `rethrow`,
raises to the handlers around its `try`, not to the other handlers of the same
`try`.

Every handler must be able to run (D22). Each type a handler lists must be
raised by a point in the `try` body that can run, and neither an inner handler
nor an earlier handler of the same `try` may catch it first; a catch-all must
receive some error. These are compile errors:

```jack
try { print(1); } catch AccessError { }                  // nothing raises it
try { try { write(); } catch AccessError { } }
catch AccessError { }                                    // the inner one catches it
try { write(); } catch AccessError { } catch AccessError { }  // a second handler
try { write(); } catch AccessError { } catch { }         // nothing is left for it
```

Code after a `return`, `raise` or `rethrow` reaches no handler, as for definite
assignment. A comptime branch that is not selected raises nothing, so a handler
for an error raised only there is rejected. Comptime blocks are checked as they
execute (D14), and the rule does not apply to a `try` inside one.

Error types are concrete (non-generic) structs or unions. Their payloads cannot
contain borrows, slices, or `str`; whether they should is still open (D22).

### Catch Expressions

A call can handle its errors in place: `call catch arms` is the call's value,
or the fallback of the arm that handles the error it raised.

```jack
i32 size = parse(text) catch ParseError => 0;
u8 code = read(file) catch IoError error => u8(error.error_code()), _ => u8(255);
&in Entry entry = entries.get(index) catch BoundsError => raise LookupError { };
i32 value = lookup(key) catch MissingKey => return -1;
```

Only a call takes `catch`, and `catch` belongs to that call, so
`1 + f() catch E => 0` is `1 + (f() catch E => 0)`. An arm lists error types
and sets like a handler, `_ =>` handles every other error and comes last, and an
arm for a single error type can bind it. A fallback is a full expression up to
the next arm or the end; it converts to the call's type like an initializer,
and a call with no value takes a fallback with none. An arm may also leave with
`raise` or with `return` from the enclosing function, after its deferred
statements run. The arms handle the errors raised while the call is evaluated,
its arguments included, and follow the rules for handlers.

After a comma, another arm follows only if an error name or `_` and then `=>`
come next, so `g(f() catch E => 0, 2)` passes two arguments. Inside a
match-expression arm a comma ends that arm, so a catch expression with several
arms there is parenthesized.

### Fatal Errors

A module can declare errors fatal. In that module, an error of those types that
no handler catches and that the function's `raises` clause does not list is
fatal instead of a compile error, also in deferred statements and top-level
code:

```jack
module bootstrap.typing;

fatal ProjectReferenceError, StorageError;

TypeId lookup(&in Table table, usize index) {
    return table.get(index);   // a ProjectReferenceError here is fatal
}
```

A fatal error leaves each frame like any error, running `defer` and
`errdefer`, but no handler catches it, not even a catch-all; at the top the
program reports the error and where it became fatal, the call or `raise` and
its function, and aborts:

```text
fatal error: ProjectReferenceError at bootstrap/typing.jack:6:12 in function "lookup"
```

The file is named by its module's path under the module root, or by its own
name for an entry file without a module declaration, so a program does not
carry the directory it was built in. A function that lists the error still
propagates it normally, and a handler in the function can still catch it
before it becomes fatal. An inferred `raises` clause in the module never
includes a fatal error. The functions a fatal error can leave keep the error
return convention without listing it. The interpreter reports a fatal error as
a run-time error; at comptime it is a compile error. `fatal` is a keyword only
in this declaration, and the list may name error sets.

### Error Sets

An error set names a set of errors at module level, and can be used wherever
errors are listed: in a `raises` clause, in a handler and in another set.

```jack
pub errors StorageError { CapacityError, LayoutError, AllocationError }
pub errors FrontendError { StorageError, SourceMapError }

void load() raises FrontendError, BoundsError { ... }

try { load(); }
catch BoundsError { ... }
catch StorageError { ... }
```

A list means the union of what it names, so it may overlap a set it lists, but
naming the same error or set twice is an error, and so is a set that contains
itself. In a handler, a set needs one of its errors to reach it; its other
errors may be caught by earlier handlers or never raised, but a set every one
of whose errors an earlier handler catches is rejected. A handler that names a
set cannot bind the error. A set is not a type, and `errors` is a keyword only
where it declares a set, so it remains usable as a name. A public set may list
only public errors and sets, and a set is visible like any declaration: using
one from another module needs the set, not its members.

### Deferred Statements

`defer` schedules a statement to run when the enclosing block exits, and
`errdefer` schedules one to run only when the block is left by a raised error:

```jack
import std.io;
import std.memory;
import std.string;

struct EmptyFile { }

String(SystemAllocator) load(str path, SystemAllocator allocator)
    raises IoError, Utf8Error, CapacityError, LayoutError, AllocationError, EmptyFile
{
    File file = open_read(path);
    defer file.deinit();
    String(SystemAllocator) text = read_to_string(SystemAllocator, file, allocator);
    errdefer text.deinit();
    if (len(text.as_str()) == 0) { raise EmptyFile { }; }
    return text;
}
```

The file is closed on every exit; the string is released only if `load` raises
after building it, and otherwise belongs to the caller.

Deferred statements run in reverse order at every exit from their block: its
end, a `return`, or a raised error. An `errdefer` runs when an error leaves the
block, whether or not a handler outside catches it later. On `return`, the
return value is evaluated first. A deferred statement reads variables when it
runs, not when it is scheduled.

A deferred statement cannot `return`, and no error can escape it; a `try`
inside it may catch errors. It cannot assign a variable declared outside it
that is not yet assigned. Comptime blocks run deferred
statements the same way, but a `defer` cannot itself be marked `comptime`.

## Strings And Formatting

String literals have type `str`:

```jack
str path = "examples/io.txt";
```

Formatted strings use `f"..."` with `{expression}` placeholders:

```jack
print(f"read {count} byte(s)");
```

A formatted string is a compile-time constant when every placeholder is a
literal, a comptime value or a field or element of one, or another such string.
A constant one can be used like any `str`. Any other is a runtime formatted
string and must be the whole argument of `print`, because a runtime string would
need an allocation that nothing owns. A `const` is a runtime global here, so it
makes the string a runtime one.

`str` is a non-owning immutable UTF-8 view and its length is measured in bytes
as `usize`. `std.string` provides allocator-aware `ByteBuffer`, `StringBuilder`,
and owned `String` types. C ABI functions must not assume that
`str` is a NUL-terminated `char *`.

Executable entry modules may declare `i32 main(&in str[] arguments)`. Such a
module cannot also contain runtime top-level statements, and `main` cannot be
extern, comptime, or raising. Legacy top-level programs remain supported.

## Externs

External declarations describe symbols provided outside Jack:

```jack
extern void host_write(str text);
comptime extern i32 host_env_i32(str name);

extern "c" type FILE;
extern "c" &inout FILE stdout;
extern "c" usize fwrite(&in c_void data, usize size, usize count, &inout FILE stream);
```

Runtime externs are visible to the interpreter through Python bindings and to
the LLVM backend as declarations. `comptime extern` declarations are only callable
during the compile-time pass and require host bindings.

Opaque C types must be used behind explicit borrows or raw pointers. `c_char`
and `c_void` cannot appear as ordinary by-value objects. Any borrow converts to a
`c_void` borrow of a compatible mode, as with C's `void *`. A `c_char` borrow
accepts only another `c_char` borrow; a raw pointer can be cast to reach one.

## Unsafe Memory

Unsafe operations are explicit at both declaration and use sites:

```jack
unsafe extern "c" ?*inout c_void malloc(usize size);
unsafe extern "c" void free(?*inout c_void pointer);

unsafe void inspect(?*in u8 pointer) {
    if (pointer != null) {
        unsafe {
            u8 first = *pointer;
        }
    }
}
```

`*in T` and `*inout T` are non-null raw pointers. Prefixing either with `?`
makes it nullable. A raw pointer does not own its pointee. `raw(&in value)` and
`raw(&inout value)` preserve the provenance of an existing place. Dereference,
typed `offset`, and `cast(T)` require an unsafe context. Nullable pointers must
first be refined by a `null` comparison; the refinement is lexical to the
proven branch. It ends where the refined place may change: when the place, or
a place containing it, is assigned or passed to an `&out` or `&inout`
parameter (including an `&out self` or `&inout self` receiver), when a declaration shadows its
root, and, for a global, at any call. Writes to sibling places keep it, so
`self.used = n;` does not end a refinement of `self.current`.

Unsafe code disables none of Jack's other checks: borrow access modes and
definite assignment still apply. Native code has
undefined behavior when a raw pointer is null, dangling, misaligned,
out-of-bounds, or points at storage that does not contain a live compatible
object. The interpreter diagnoses these cases deterministically where its
tracked provenance can prove them.

Storage allocation, object initialization, borrowing, releasing resources, and
storage deallocation are separate operations, and the compiler performs none of
them implicitly. A type's `deinit` releases what that type owns; releasing the
values inside it, such as a container's elements, is the caller's job.

`MaybeUninit(T)` has exactly `T`'s layout and may hold no value; definite
assignment does not track it. Its unsafe `write`, `take`, `borrow`, and
`borrow_mut` operations are the only way to assert or change slot
initialization. The interpreter checks those transitions; invalid native use is
undefined behavior.

`Allocation` is an opaque token. `Allocator.allocate` grants at
least a requested `Layout`, `Allocation.layout()` reports the actual grant, and
the allocator resolves temporary raw addresses relative to itself. Containers
must not cache those addresses. Read-only resolution uses `address(&in self)`;
writable resolution uses `address_mut(&inout self)`. `StaticAllocator(T, N)` owns inline
`MaybeUninit(T)[N]` storage and permits one live allocation; its first compatible
request grants all `N` slots. `SystemAllocator` uses host `malloc` and `free`.

Containers take their allocator by value. To share one allocator between
containers, give each an `AllocatorRef(A)`: a copy of a raw pointer to an
allocator owned elsewhere, which forwards every `Allocator` operation to it.
`AllocatorRef(A) memory(allocator);` creates one. As with any borrow, the
allocator must outlive every handle to it. Handles are ordinary values, so one
handle can be passed to any number of containers.

`ArenaAllocator` is a bump allocator for values that live as long as the arena.
`ArenaAllocator arena(chunk_size);` carves allocations from `malloc`'d chunks of
`chunk_size` bytes, each starting with a 16-byte header that links the chunks.
An allocation that does not fit in a chunk gets a dedicated chunk and leaves the
current one in use. Deallocating a small allocation does nothing, so a growing
`Vector` leaves its small replaced buffers in the arena; deallocating an
allocation that has a dedicated chunk frees that chunk at once, so large
replaced buffers do not accumulate. The chunk size therefore also sets which
allocations are released early. `arena.deinit()` frees every remaining chunk,
after which nothing allocated from the arena may be used.
Alignments above 16 bytes, which no Jack type requires, raise
`AllocationError`. Comptime code cannot use raw pointers yet, so arenas and
handles are runtime-only for now.

`CountingAllocator(A)` wraps an allocator and counts the allocations made
through it that are not yet deallocated (`live_allocations()`) and in total
(`total_allocations()`), so tests can check that code releases what it
allocates.

`Vector(T, A: Allocator)` owns its allocator and allocation token. `push` is
constant time while capacity remains. When full it requests twice the current
capacity (or one from zero), then relocates elements in index order only after the
replacement allocation succeeds. Heap growth is therefore linear; a bounded
static allocator rejects the growth attempt with `CapacityError`. A failed
`push` leaves the vector unchanged. Capacity
doubling is checked before arithmetic and raises `LayoutError` on overflow.
`get` borrows the vector through `&in self`, while `get_mut` requires
`&inout self`. `pop` returns the last element; `clear` discards every element
without releasing it. `deinit()` returns the storage to the allocator; release
elements that own resources first.

`HashMap(K: HashKey, V, A: Allocator)` owns its keys and values and supports
lookup, insertion/replacement, removal, reservation, clearing, and checked
cursor iteration. It uses open addressing with tombstones; an entry borrow
must not be used after the map changes. See [the hash-map contract](hash-map.md) for
ownership, allocator failures, cursor invalidation, and complexity guarantees.

`Arena(T, A: Allocator)` is a monotonic typed arena built on `Vector`. Insertion
returns an opaque, copyable `ArenaHandle(T)` containing a stable insertion
index. Growth may relocate values, but handles remain valid because they are
resolved through the arena on every access. `get` and `get_mut` report
`ArenaHandleError` for out-of-range handles. Values cannot be removed or the
arena cleared; `deinit()` returns the arena's storage without releasing the
values.

A handle is valid only with the arena instance that created it and while that
arena remains alive. This first implementation does not encode an arena
identity, so using an in-range handle with another arena of the same element
type is a logic error that cannot be detected. A borrow returned by `get` or
`get_mut` must not be used after an insertion, which may relocate values.

## Built-Ins

Built-in functions and forms include:

- `print(expr);`
- `len(value)` for an array, slice or `str`
- `sizeof(type)`
- `alignof(type)`
- explicit type conversions such as `u8(value)` or `b32(value)`

`sizeof` and `alignof` are compile-time layout queries.

## Current Limitations

The current Python compiler is a bootstrap implementation. Important
limitations include:

- no interface inheritance, associated types, default methods, interface
  objects, or dynamic dispatch;
- shrinking containers, insertion and removal in the middle, pinning, and a
  stable allocator ABI are not implemented;
- comptime methods, comptime method parameters (including on interface
  requirements) and comptime fields are not supported yet; they are reported as
  unsupported features rather than invalid programs;
- borrows carry no lifetime, escape or aliasing analysis (D16); static
  analysis for dangling borrows may come later;
- the language reference follows the implementation and may change quickly.
