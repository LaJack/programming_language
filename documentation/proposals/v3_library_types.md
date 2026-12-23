# Proposal for v3: types written in Jack

Status: every decision is accepted. Parts 1 to 4 are in the reference, not in the
compiler yet. Part 5 is in neither. It builds on the specification tagged
`spec-v2-draft`.

## Goal

Every type with a name has a declaration in Jack, in the standard library. It lists
what the type can do. What Jack can express has a body there; the rest is marked
`builtin`, and the compiler provides it.

This serves two needs:

- **Users can write number types as good as the library's**: fixed point, complex
  numbers, the custom formats of an ASIC.
- **The library documents the language.** The declaration of `==` on a float says
  what happens with NaN.

There are five parts. Each is useful without the ones after it, except that
literals (4) and the declarations of built-in types (5) need overloading (2).

## The example

A fixed-point number, 16 bits before the point and 16 after. Today:

```c
Q16 level = Q16.add(Q16.multiply(gain, sample), offset);
```

With this proposal:

```c
struct Q16 {
    i32 raw;

    public Q16 operator +(Q16 a, Q16 b) {
        return Q16 { raw = a.raw + b.raw };
    }

    public Q16 operator *(Q16 a, Q16 b) {
        return Q16 { raw = i32.truncate(i64.from(a.raw) * i64.from(b.raw) >> 16) };
    }

    public bool operator <(Q16 a, Q16 b) {
        return a.raw < b.raw;
    }

    public Q16 from(i16 x) {
        return Q16 { raw = i32.from(x) * 65_536 };
    }

    public Q16 from(str text) fails ParseError { ... }
}

Q16 gain = 0.5;
Q16 level = gain * sample + offset;
```

## 1. Backed structures of any width

Today a backed structure is a `b8`, `b16`, `b32` or `b64`. A 14-bit format inside
a register can be a `float(5, 8)`, but not a structure with names for its parts.

**Decision 1. The backing type is any `bits(N)`**, and `N` can depend on comptime
parameters. The fields still fill it exactly, the first one in the most
significant bits.

```c
struct Sample : b14 {
    b1 sign;
    b5 exponent;
    b8 fraction;
}

struct Channels : b32 {
    b4;
    Sample left;
    Sample right;
}
```

It is stored as `bits(N)` is: whole bytes on its own, `N` bits inside a backed
structure. In a plain structure, the usual rule applies: a field fits in a byte
or takes whole bytes, so a `Sample` there is an error.

**Decision 2. Spare bits are always 0 in memory.** On its own,
a `b14` takes 2 bytes, with 2 spare bits: the most significant ones of the value.
The specification says nothing about them, and the compiler gets it wrong today:
`b14.from(bytes)`, with `b8[2] bytes` full of ones, gives `0xffff`, which is not
equal to `0x3fff`. The rule applies to `bits(N)`, floats, `bool`, backed enums and these
structures, so this decision is needed even without the rest.

They are cleared once, where a value is made from bytes or received from C by copy,
so reading memory stays free. Memory reached through a pointer from C or from a
fixed address is trusted to hold zeros there. Types with spare bits have no view.

To store such values, a `padded` structure gives each field its size on its own: a
`b14` takes 2 bytes, and a `bool` takes 1, as in C. A union does the same for a
payload that does not fit in the byte of its tag.

**Decision 3. Two limits stay.** A declared `byte_order` needs a whole number of
bytes. A register accessed directly through a volatile pointer has exactly 8, 16,
32 or 64 bits: spare bits, written as 0, would clear bits that no code names.

## 2. Function overloading

A type needs several `from`: a `Q16` can be made from an `i16`, and from text.
Letting only `from` have several versions would give the language a rule that
users' functions do not have. Such exceptions exist already:
`std.math.add_saturate(a, b)` and `std.atomic.add(&ticks, 1)` work on several
types without naming one, and nobody can write a function like them in Jack. So
overloading is for every function, and these become ordinary ones.

Two families accept types that no list can give: `std.atomic` works on users'
enums, and `std.math.round` on every `float(E, M)`. For these types, the call
states the type, as for any comptime parameter:
`std.atomic.load(State, &state)`. The short form stays for the types that the
library lists. So their signatures are ordinary too; the bodies of `std.atomic`
still need the compiler's instructions.

**Decision 4. Functions of one module, or of one type, can share a name**, under
these rules:

1. **Their parameters differ**, in number or in types. The type of the result
   does not count.
2. **No call could fit two of them**: at least one parameter tells them apart, so
   `f(u8, u8)` and `f(u8, u16)` are fine. This is checked where they are declared,
   with the implicit conversions: `u8[4]` and `in u8[]` cannot be told apart, nor
   can `T*` and `in T*`, a receiver by value and one by pointer, or a parameter of
   type `T` with `T` a comptime parameter and any other type. So adding a function
   never changes silently which one a call uses.
3. **A call matches exactly one.** A literal has no type of its own: it fits every
   type it could initialize, whatever its value. If that leaves several, the call
   is an error, which a typed literal fixes (decision 11).
4. **Each has its own `fails`.** Supporting a new type never makes the others fail.
5. **Where a name must mean one function, an overloaded one is an error**: `@f`,
   `calls(f)`, `keeps`, a function value. A function type chooses:
   `comptime fn void(u8) set_byte = set;`. Then `@set_byte` describes that
   function, and `calls(set_byte)` names it.
6. **A C symbol is one function**: exported functions cannot share one. A program
   hook is not overloaded either.

```c
void set(u32 x) { ... }
void set(u8 x) { ... }

set(count);        // the type of count chooses
set(1);            // error: set(u32) and set(u8) both fit
set(u8.from(1));   // ok
```

Fields, members, constants and functions of a type still cannot share a name with
each other. `from` is no longer reserved, but the conversions that the language
provides cannot be declared again: a backed structure from its bits, a plain one
from its bytes.

**The cost.** To know which function `set(x)` calls, a reader needs the type of
`x`. Jack always writes it, so it is nearby, and an editor can show it. Adding a
function can make a call with a literal ambiguous: this is a compile error, never
a change of meaning.

**Decision 5. The body of a type can declare a function of another type, if one of
its parameters is of the type being declared.** This is how `Q16` says what
`i32.from(q)` does:

```c
struct Q16 {
    i32 raw;

    public i32 i32.from(Q16 x) {
        return x.raw >> 16;
    }
}
```

A call finds it through the type of its argument, so no import can change what it
means. It must not conflict with any function the call could find, also one that a
third type declares. A literal never finds one, since it has no type. Declaring a
function of another type anywhere else stays an error.

**Decision 6. `comptime for`, `comptime if` and `comptime match` can declare
functions at module level and in the body of a type.** `comptime if` and `match`
already do at module level. `comptime for` avoids writing eight versions of a
function by hand, and lists the accepted types above it:

```c
comptime for (type T : [u8, u16, u32, u64, i8, i16, i32, i64]) {
    public T add_saturate(T a, T b) { ... }
}
```

A `comptime for` can declare only functions this way: anything else would be
declared several times under one name.

### Alternatives considered

- **A generic `from(comptime type S, S x)`**, with the type stated by the caller
  or filled in by the compiler. One name stays one function. But whether it fails
  would depend on `S`, so supporting a type could change what callers of the others
  must handle, and its signature would not say which types it accepts.
- **A separate `to` for conversions to other types.** Its versions would differ
  only by their result, against rule 1. Decision 5 does the job.

## 3. Operators

**Decision 7. A type can declare these operators, and no others:**

- `+`, `-`, `*`, `/` and unary `-`;
- `==`, `<` and `<=`.

`!=`, `>` and `>=` come from these: `a > b` is `b < a`. `<` and `<=` are separate
because with NaN, `a <= b` is not the opposite of `b < a`. Compound assignment
follows too: `a += b` is `a = a + b`, with the place evaluated once. In `a > b`, `a`
is still evaluated first.

The rest keep one meaning everywhere: `%`, the shifts, the bitwise and logical
operators, `+%`, `-%` and `*%`, `=`, `[]`, `&` and unary `*`.

**Decision 8. Their shape is fixed.** They are declared in the body of the type.
Operands are of that type, passed by value. Arithmetic gives the same type, and
comparisons give a `bool`. They cannot fail. There are no mixed operands: a
`Q16` times an `i32` is a named function or a conversion. So each operator has
one version on a type.

**Decision 9. The syntax is `operator` before the symbol**, a new keyword. One
operand declares the unary `-`, two the binary one. An operator is not a function
value; a named function can wrap it.

**Decision 10. A declared `==` replaces the comparison field by field**, also
where the type is inside a structure, an array or a union. It is allowed on a type
with private fields, which has no `==` today.

Otherwise, an operator is an ordinary function. It counts for the stack bound and
the race checks, it runs at compile time, and an overflow inside it panics in a
checked build. Generic code accepts these types without a change: `T add(comptime
type T, T x, T y)` works with a `Q16`.

**The cost.** Today, `+` never runs code that a user wrote. After this, a reader
has to know the type to know what `a + b` costs. This is already so for floats in
software, and for `/` on a Cortex-M0. The limits above are there to keep it
contained.

## 4. Number literals

**Decision 11. A number literal can initialize a type that declares
`from(str)`.** The compiler calls it at compile time with the text of the literal:

```c
Q16 gain = 0.5;        // comptime Q16.from("0.5")
Q16 twice = gain * 2;  // the literal takes the type of the other operand
```

`T.from(literal)` means the same, for built-in number types too: `u8.from(1)` is the
literal 1, as a `u8`. It is how a literal states its type, for example to choose
between overloaded functions. It is an error when another `from` takes the literal
as well: for a type backed by `b14` that declares `from(str)`, `0x3C0` could be bits
or text.

If it fails, this is a compile error, as for any error that leaves compile-time
evaluation. The same function converts text at runtime:
`Q16.from(text) catch gain`.

**Decision 12. The text is the literal as written, without its `_`**, and with
the `-` before it if there is one. `0x10` arrives as `"0x10"`, so a type can
refuse it.

**Decision 13. Only number literals do this.** `Name n = "abc";` stays an error,
and a number literal is not a `str`: `f(1)` never calls `f(str text)`.
Declaring `from(str)` is enough to accept them: `Version v = 1.2;` becomes valid
if `Version` parses text. The alternative is a mark on the function, which seems
heavier than the problem.

## 5. Declarations for the built-in types

Today, what a `u32` or an `f32` can do is written in the reference only. The names
do not change: `u32` stays an alias of `uint(32)`, and `f32` of `float(8, 23)`.

**Decision 14. `builtin` marks a function or a type that the compiler provides.**
Such a function has no body, like an `extern` one. Only the standard library can
use it. It can declare operators that users cannot: `%`, `&`, `|`, `^`, `~`, and
`+%`, `-%` and `*%`. The shifts stay in the reference, since their amount can be any
unsigned integer, and so do `&&`, `||` and `!`.

```c
public type u32 = uint(32);

/// Unsigned integers. An overflow of + - * is a bug: it wraps, and panics in a
/// checked build.
public builtin struct uint(comptime usize N) {
    assert(N == 8 || N == 16 || N == 32 || N == 64);

    public builtin uint operator +(uint a, uint b);
    public builtin uint operator %(uint a, uint b);
    public builtin bool operator <(uint a, uint b);
    ...

    // From every integer, with an error when a value may not fit
    comptime for (type T : integers) {
        comptime if (holds_all_of(N, T)) {
            public builtin uint from(T x);
        } else {
            public builtin uint from(T x) fails ConversionError;
        }
    }
}
```

**Decision 15. Every built-in type with a name is declared this way**: `bits(N)`,
`uint(N)`, `int(N)`, `float(E, M)`, `bool`, `char`, `str` and `string(N)`. The
compiler takes their members and operators from the declarations, so they cannot
disagree with it. A function that Jack can express has a body, such as
`char.is_digit` or `str.equals`.

The library cannot list the conversions from the types of a program, such as
`u8.from(my_enum)` or `b32.from(my_register)`. The language gives them to each enum
and structure, as if its body declared them (decision 5). `usize.from(pointer)` is
the language's too: a pointer has no body to declare it.

`T*`, `T[N]` and `T[]` are written with a suffix and have no name to declare. The
reference stays their documentation.

These types refer to each other: `uint(N)` takes a `usize`, which is a `uint`. So
the compiler knows that they exist before it reads their declarations.

**Decision 16. `float(E, M)` chooses between the processor and Jack:**

```c
public builtin struct float(comptime usize E, comptime usize M) {
    assert(E >= 2 && E <= 11 && M >= 1 && M <= 52);

    comptime if (@target.has_float(E, M)) {
        public builtin float operator +(float a, float b);
        ...
    } else {
        public float operator +(float a, float b) {
            Parts(E, M) x = Parts(E, M).from(bits(1 + E + M).from(a));
            ...
        }
        ...
    }
}

// Private to the library
struct Parts(comptime usize E, comptime usize M) : bits(1 + E + M) {
    b1 sign;
    bits(E) exponent;
    bits(M) fraction;
}
```

A float has no fields, so code that goes through the fields of a type by reflection
does not enter it.

`builtin` is what makes this possible: without it, `a + b` in the body of `+` would
call itself. An integer division on a Cortex-M0, which has no instruction for it,
can be written the same way.

The software versions still need a build that allows them (`@build.soft_float`):
they cost tens of cycles for each operation and several kilobytes, which `+` does
not show.

**Decision 17. `@target.has_float(E, M)` says whether the processor computes a
format.** The `fpu` flag of today is not enough: a Cortex-M4F has instructions for
`f32` and not for `f64`. Like `@build.has_option(name)`, it is a comptime function
value.

**Decision 18. The body of a type can contain `assert`**, checked for each
specialization. A type can then refuse its arguments, as `uint(12)` is refused
today.

What stays special in the compiler: number literals of these types, which it
converts itself; the shifts, `&&`, `||` and `!`; `f32` and `f64` as C's `float` and
`double`; and the text of a value in `f"{x}"`. Formatting a user's type is a separate subject, listed under
"Later" in the reference.

### Conditions

Part 5 is kept only if nothing gets worse:

- the same results, compared as `tests/soft_float.rs` does;
- the same machine code for integers, and for `f32` and `f64` where the processor
  has them;
- error messages that still say `f32` and `u32`;
- no noticeable increase in compile time, measured on the test programs and the
  shell.

### Alternatives considered

- **`f16`, `f32` and `f64` built in, apart from a library `Float(E, M)`.** This is
  simpler for the compiler. But the same format would have two types, and
  `float(8, 7)` in existing programs would change.
- **Everything in Jack, with the compiler replacing calls by instructions.** The
  choice would be hidden in the compiler, and adding integers bit by bit in Jack
  would explain nothing.

## A custom format

`float(E, M)` follows IEEE 754. Hardware formats often do not: this one is
invented, with no sign, no infinity and no NaN, and it truncates. Parts 1 to 4 are
enough for it, and it would be wrong to use a `float(4, 10)`:

```c
struct Intensity : b14 {
    b4 exponent;
    b10 fraction;

    public Intensity operator *(Intensity a, Intensity b) { ... }  // truncates
    public Intensity from(f32 x) fails ConversionError { ... }     // refuses x < 0
    public f32 f32.from(Intensity x) { ... }                       // always exact
    public Intensity from(str text) fails ConversionError { ... }
}
```

A real format would be a better test than this one.

## Not proposed

- **Mixed operands**, such as `Q16 * i32`. Overloading would allow them,
  but which conversion happens would no longer be written.

## Order of work

1. Part 1, with a register format as the test.
2. Part 2, with `std.math` and the signatures of `std.atomic` declared in Jack as the
   test.
3. Parts 3 and 4, with `Q16` as the test.
4. Part 5, integers first: they are the simplest test of `builtin`. Then `bits`,
   `bool`, `char` and the text types. Floats come last, and replace
   `soft_float.jack`.

Decision 2 fixes a wrong value, so it can be done now, on its own.

What changes in the reference: Reflection, Bits, Structures, Floating-point
numbers, Operators, Equality, Conversions, Functions named on a type, Comptime
loops, The call graph through C, Target and build, Integers, and the grammar
(`operator` and `builtin` become keywords).
