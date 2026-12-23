//! Layout and reflection (milestone 3), beyond what the examples state.
//! Values are read through reflection, as a program would.

use jackc::parser::{Mode, parse};
use jackc::sema::ty::Const;
use jackc::sema::{ModuleInput, check_program};

/// Checks a snippet: its error messages, undeclared names apart, and the
/// values of its initializers known at compile time, in order.
fn check(text: &str) -> (Vec<String>, Vec<Const>) {
    let mut diags = Vec::new();
    let ast = parse(text, 0, text.len(), Mode::Snippet, &mut diags);
    let values = check_program(vec![ModuleInput { name: "main".into(), ast, snippet: true }], &mut diags);
    let errors = diags.into_iter().filter(|d| !d.undeclared).map(|d| d.message).collect();
    (errors, values.into_iter().map(|v| v.value).collect())
}

/// The integer values of a snippet's initializers, which must check.
fn ints(text: &str) -> Vec<i128> {
    let (errors, values) = check(text);
    assert!(errors.is_empty(), "unexpected errors in {text:?}: {errors:?}");
    values
        .into_iter()
        .map(|v| match v {
            Const::Int(n) => n,
            other => panic!("not an integer: {other:?}"),
        })
        .collect()
}

fn text(text: &str) -> String {
    let (errors, values) = check(text);
    assert!(errors.is_empty(), "unexpected errors in {text:?}: {errors:?}");
    match values.last() {
        Some(Const::Str(s)) => String::from_utf8(s.clone()).unwrap(),
        other => panic!("not a string: {other:?}"),
    }
}

fn rejects(source: &str, needle: &str) {
    let (errors, _) = check(source);
    assert!(
        errors.iter().any(|e| e.contains(needle)),
        "expected an error containing {needle:?} in {source:?}, got {errors:?}"
    );
}

#[test]
fn scalars_and_references() {
    let sizes = "comptime usize a = @u8.size; comptime usize b = @f64.size; comptime usize c = @b12.size; \
                 comptime usize d = @(u8*).size; comptime usize e = @str.size; comptime usize f = @(u32[]).size; \
                 comptime usize g = @(string(10)).size; comptime usize h = @(fn void(u8)).size;";
    assert_eq!(ints(sizes), [1, 8, 2, 4, 8, 8, 16, 4]);
    let alignments = "comptime usize a = @b24.alignment; comptime usize b = @u64.alignment; \
                      comptime usize c = @str.alignment; comptime usize d = @(u16[3]).alignment;";
    assert_eq!(ints(alignments), [1, 8, 4, 2]);
}

#[test]
fn plain_structures_pack_and_align() {
    let source = "struct S { b3 a; b5 b; u8 c; u16 d; }
                  comptime usize size = @S.size; comptime usize align = @S.alignment;
                  comptime usize b = @S.fields[1].offset; comptime usize d = @S.fields[3].offset;";
    assert_eq!(ints(source), [4, 2, 3, 16]);
    // Packed fields, arrays and enums inside one byte.
    let source = "enum E { a, b, c, d, e }
                  struct P { E kind; bool on; b2[2] pair; }
                  comptime usize size = @P.size; comptime usize pair = @P.fields[2].offset;
                  comptime usize width = @P.fields[2].width; comptime usize alone = @E.size;";
    assert_eq!(ints(source), [1, 4, 4, 1]);
    // align(N) on a field and on the structure.
    let source = "struct W { align(4) b8[4] raw; } align(8) struct A { u8 x; b8[7]; }
                  comptime usize w = @W.alignment; comptime usize a = @A.alignment;";
    assert_eq!(ints(source), [4, 8]);
    rejects("struct S { u8 a; u16 b; b8; }", "b is at offset 1, and u16 needs a multiple of 2");
    rejects("struct S { b4 a; b8 b; b4 c; }", "b starts in the middle of a byte");
    rejects("struct S { b6 a; b4 b; b6 c; }", "b is not whole bytes and does not fit in one");
    rejects("struct S { u8 a; b3 b; }", "S ends in the middle of a byte; add a reserved b5");
    // align(1) declares a wire format: its fields need no alignment.
    ints("align(1) struct R { u8 kind; u32 time; } comptime usize size = @R.size;");
}

#[test]
fn padded_structures() {
    let source = "padded struct P { u8 a; u32 b; u8 c; }
                  comptime usize size = @P.size; comptime usize b = @P.fields[1].offset;
                  comptime usize c = @P.fields[2].offset;";
    assert_eq!(ints(source), [12, 32, 64]);
    rejects("padded struct P { u8 a; u32 b; } b8[8] raw = undefined; P p = P.from(raw);", "P is padded");
    rejects("padded byte_order(little) struct P { u8 a; }", "a padded structure has no byte order");
}

#[test]
fn byte_order() {
    let wire =
        "byte_order(big) struct W { u16 a; u8 b; u8 c; u16[2] d; } void read(in u16* p) { } void see(in u16[] s) { }
                mut W w = W { a = 1, b = 2, c = 3, d = [4, 5] };";
    let no = "is stored in the byte order W declares, so it has no address: copy it to a variable first";
    rejects(&format!("{wire} in u16* p = &w.a;"), &format!("w.a {no}"));
    rejects(&format!("{wire} read(&w.a);"), &format!("w.a {no}"));
    rejects(&format!("{wire} W* p = &w; read(&p.a);"), &format!("p.a {no}"));
    rejects(&format!("{wire} read(&w.d[1]);"), &format!("w.d[1] {no}"));
    rejects(&format!("{wire} see(w.d);"), &format!("w.d {no}"));
    rejects(&format!("{wire} in u16[] s = w.d[0..1];"), &format!("w.d {no}"));
    rejects(&format!("{wire} for (in u16* p : w.d) {{ }}"), &format!("w.d {no}"));
    let (errors, _) = check(&format!(
        "{wire} in u8* b = &w.b; in W* p = &w; for (u16 v : w.d) {{ }} u16 a = w.a; read(&a); u16[2] d = w.d; see(d);"
    ));
    assert!(errors.is_empty(), "{errors:?}");
    // The target's order, declared.
    rejects(
        "byte_order(little) struct L { u16 a; } L l = L { a = 1 }; in u16* p = &l.a;",
        "is stored in the byte order L",
    );

    // A structure keeps its own order in another one, so it states it.
    let own = "I has fields of several bytes: it declares its own byte order";
    rejects("struct I { u16 a; } byte_order(big) struct W { I i; }", own);
    rejects("struct I : b16 { u16 a; } byte_order(big) struct W { I[2] i; }", own);
    ints("byte_order(big) struct W { u8[6] mac; b16; Optional(u8*) next; } comptime usize n = @W.size;");

    // A register is one word.
    let word = "struct R : b32 { I i; b16 rest; }";
    let ordered = "I declares a byte order: in R it is bits of one word";
    rejects(&format!("byte_order(big) struct I : b16 {{ b8 a; b8 b; }} {word}"), ordered);
    rejects(&format!("byte_order(big) struct I {{ b8 a; b8 b; }} {word}"), ordered);
    rejects(&format!("struct I {{ b8 a; b8 b; }} {word}"), "I is not backed: only a backed structure can be bits of R");
    ints(&format!("struct I : b16 {{ b8 a; b8 b; }} {word} comptime usize n = @R.size;"));
    rejects("byte_order(big) struct W { string(8) text; }", "string(8) has no byte order");
    ints(
        "struct I { u8 a; } byte_order(big) struct J { u16 a; } byte_order(big) struct W { J j; I i; u8 b; } comptime usize n = @W.size;",
    );
}

#[test]
fn bits_have_no_address() {
    let source = "struct P { b4 a; b4 b; b1[16] c; bool d; b7; } struct R : b16 { u8 high; b8 low; }
                  mut P p = undefined; mut R r = R { high = 1, low = 0x02 };";
    for (code, what) in [
        ("in b4* x = &p.a;", "p.a is bits inside a byte"),
        ("in bool* x = &p.d;", "p.d is bits inside a byte"),
        ("in b1* x = &p.c[3];", "p.c[3] is bits inside a byte"),
        ("in b1[] x = p.c;", "p.c is bits inside a byte"),
        ("in u8* x = &r.high;", "r.high is bits of a b16"),
    ] {
        rejects(&format!("{source} {code}"), what);
    }
    rejects("struct P { b3[8] a; }", "the elements of a do not fit whole in bytes");
}

#[test]
fn backed_structures() {
    let source = "struct R : b16 { b4 mode; b12 reload; }
                  comptime usize size = @R.size; comptime usize reload = @R.fields[1].offset;";
    assert_eq!(ints(source), [2, 4]);
    rejects("struct R : b16 { b4 mode; b4 reload; }", "the fields take 8 bits, not 16");
    rejects("struct R : u32 { b32 all; }", "a backed structure is backed by bits, such as b32 or bits(N)");
}

#[test]
fn unions() {
    // The tag takes the payload's alignment: 4, then 5 bytes of payload.
    let source = "union U { u32 word; b8[5] bytes; }
                  comptime usize size = @U.size; comptime usize align = @U.alignment;";
    assert_eq!(ints(source), [9, 4]);
    // Only void members: the tag alone.
    assert_eq!(ints("union F { void a; void b; void c; } comptime usize size = @F.size;"), [1]);
    // Optional(T*) is a pointer; other optionals are unions.
    let source = "comptime usize p = @(Optional(u8*)).size; comptime usize v = @(Optional(u16)).size;";
    assert_eq!(ints(source), [4, 4]);
    rejects(
        "enum K : b4 { a = 0x0, b = 0x1 } union M : K { void a; u8 b; }",
        "the payload is at offset 0.5, and u8 needs a multiple of 1",
    );
}

#[test]
fn arrays_need_whole_alignments() {
    rejects("struct S { u32 t; u8 c; } S[2] many = undefined;", "S takes 5 bytes, not a multiple of 4");
    ints("struct S { u32 t; u8 c; b8[3]; } S[2] many = undefined; comptime usize size = @(S[2]).size;");
}

#[test]
fn reflection_names() {
    assert_eq!(text("comptime str n = @(in u8*).name;"), "in uint(8)*");
    assert_eq!(text("comptime str n = @(i16[4]).name;"), "int(16)[4]");
    assert_eq!(
        text("struct V(comptime type T, comptime usize n) { T[n] items; } comptime str n = @(V(b8, 3)).name;"),
        "V(bits(8), 3)"
    );
    assert_eq!(text("struct V(comptime type T) { T item; } comptime str n = @(V(u8)).generic.name;"), "V");
    assert_eq!(text("comptime str n = @(u8[]).arguments.T.generic.name;"), "uint");
    assert_eq!(text("errors E { a, b } void f() fails E { } comptime str n = @f.errors[1].name;"), "b");
    assert_eq!(text("comptime str n = @target.cpu;"), "cortex-m4");
    rejects("struct S { u8 a; } comptime usize n = @S.fields[1].offset;", "index 1 is out of bounds for a list of 1");
    rejects("comptime usize n = @u8.fields;", "u8 has no description member fields");
    rejects("enum C { a } comptime usize n = @C.backing.size;", "C has no backing type");
}

#[test]
fn reflection_values_drive_checks() {
    ints("assert(@(u8[4]).size == @u32.size); comptime usize n = @(u8[4]).arguments.N;");
    rejects("assert(@u16.alignment == 1);", "the assertion is false");
    // A type description stands where a type is expected.
    ints("u32 x = 1; @x.type y = x; comptime usize n = @y.type.size;");
}

#[test]
fn bit_patterns() {
    rejects(
        "enum S : b3 { a = 0b000, b = 0b001, c = 0b010 } comptime volatile S* s = volatile S*.from(0x4000_0000);",
        "S has no member for 0b011",
    );
    rejects(
        "comptime volatile bool* b = volatile bool*.from(0x4000_0000);",
        "a register has 8, 16, 32 or 64 bits; bool has 1",
    );
    rejects("union U { void a; u8 b; } comptime volatile U* u = volatile U*.from(0x4000_0000);", "U is a union");
    // An array of registers is several registers.
    ints("comptime volatile u8[3]* r = volatile u8[3]*.from(0x4000_0000); comptime usize n = 1;");
    rejects("comptime volatile b24[2]* r = volatile b24[2]*.from(0x4000_0000);", "b24 has 24");
    rejects("comptime u32* p = u32*.from(0);", "address 0 is not a pointer");
    // A block's fields are registers; a block with a b24 field is not one.
    rejects(
        "struct Block { u32 control; b24 odd; b8; } comptime volatile Block* b = volatile Block*.from(0x4000_0000);",
        "a register has 8, 16, 32 or 64 bits; b24 has 24",
    );
    // A .from copy checks backed enums; a view cannot.
    ints(
        "enum K : b8 { a = 0x00 } struct M { K kind; } b8[1] raw = undefined; M m = M.from(raw) catch M { kind = K.a }; comptime usize n = 1;",
    );
    rejects(
        "enum K : b8 { a = 0x00 } struct M { K kind; } mut b8[1] raw = undefined; M* m = M*.from(&raw);",
        "K has no member for 0x01",
    );
    rejects("struct M { u16 a; } b8[3] raw = undefined; M m = M.from(raw);", "3 bytes, M takes 2");
}

#[test]
fn values_from_c() {
    rejects("enum S : i32 { ok = 0, error = 1 } extern stack(8) S status();", "S does not accept every i32");
    ints("extern stack(8) void read(out bool* ready); extern stack(8) bool ready(); comptime usize n = 1;");
    rejects("extern struct Handle; Handle h = undefined;", "Handle has no size");
    ints("import std.c; extern stack(8) c.int status(); comptime usize n = @(c.long).size;");
}

#[test]
fn registers_are_written_whole() {
    let blocks = "enum M : b2 { a = 0b00, b = 0b01, c = 0b10, d = 0b11 }
                  struct Moder : b32 { M[16] pins; }
                  struct Gpio { Moder moder; b32[2] data; }
                  comptime volatile Gpio* gpio = volatile Gpio*.from(0x4800_0000);";
    rejects(&format!("{blocks} gpio.moder.pins[5] = M.b;"), "pins is inside the register moder");
    let (errors, _) =
        check(&format!("{blocks} gpio.moder = Moder {{ ..gpio.moder, pins[5] = M.b }}; gpio.data[1] = 0x00;"));
    assert!(errors.is_empty(), "{errors:?}");
    // Through an ordinary pointer, field writes are allowed.
    let (errors, _) = check(&format!("{blocks} mut Moder local = gpio.moder; Moder* p = &local; p.pins[5] = M.b;"));
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn spare_bits() {
    let raw = "mut align(4) b8[2] raw = undefined;";
    let view = "has spare bits, which a view cannot clear";
    rejects(&format!("{raw} b14* p = b14*.from(&raw);"), view);
    rejects(&format!("{raw} bool[2]* p = bool[2]*.from(&raw);"), view);
    rejects(&format!("{raw} in bool[] p = bool[].from(raw[..]);"), view);
    rejects("mut bool[2] on = [true; 2]; in b8[] p = b8[].from(on[..]);", "bool has spare bits");
    // A copy clears them.
    ints(&format!("{raw} b14 a = b14.from(raw); bool[2] b = bool[2].from(raw); comptime usize n = 1;"));
    rejects("b8[3] raw = undefined; b14[2] a = b14[2].from(raw);", "3 bytes, b14[2] takes 4");
    rejects("b8[3] raw = undefined; b14 a = b14.from(raw);", "3 bytes, b14 takes 2");
    let three = "enum T : b2 { a = 0b00, b = 0b01, c = 0b10 } b8[2] raw = undefined;";
    rejects(&format!("{three} T[2] a = T[2].from(raw);"), "this conversion can fail");
    ints(&format!("{three} T[2] a = T[2].from(raw) catch [T.a; 2]; comptime usize n = 1;"));
}

#[test]
fn structures_convert_to_bits_or_bytes() {
    let types = "struct L : b32 { b16 x; b16 y; } struct P { b8 x; b8 y; } enum T : b2 { a = 0b00 } \
                 enum V : b2 { a = 0b01 } union U { u8 a; b8 b; } mut P p = P { x = 0x00, y = 0x00 }; mut L l = L { x = 0x0000, y = 0x0000 }; \
                 mut T t = T.a; mut U u = U.a(1);";
    let rejects = |text: &str, needle: &str| rejects(&format!("{types} {text}"), needle);
    rejects("P q = P.from(l);", "L does not convert to P: go through bits or bytes");
    rejects("L m = L.from(p);", "P does not convert to L: go through bits or bytes");
    rejects("f32 f = f32.from(l);", "L does not convert to f32: go through bits or bytes");
    rejects("b32 b = b32.from(p);", "P and b32 have different widths");
    rejects("b16 b = b16.from(l);", "L and b16 have different widths");
    rejects("V v = V.from(t);", "T does not convert to V");
    rejects("b16 b = b16.from(u);", "U does not convert to b16");
    ints(&format!(
        "{types} b32 a = b32.from(l); P q = P.from(b16.from(p)); L m = L.from(b8[4].from(l)); comptime usize n = 1;"
    ));
}

#[test]
fn backed_structures_of_any_width() {
    let sample = "struct Sample : b14 { b1 sign; b5 exponent; b8 fraction; } struct Four : b4 { b4 all; }";
    let sizes = "assert(@Sample.size == 2 && @Sample.fields[1].offset == 1 && @Four.size == 1); comptime usize n = 1;";
    ints(&format!("{sample} struct Two {{ Four a; Four b; Four[2] more; }} assert(@Two.size == 2); {sizes}"));
    let from = "comptime b14 word = b14.from(Sample { sign = 0b1, exponent = 0b00001, fraction = 0x80 }); \
                comptime b8[2] bytes = b8[2].from(Sample.from(word)); assert(word == 0x2180 && bytes[1] == 0x21);";
    ints(&format!("{sample} {from} comptime usize n = 1;"));
    rejects(&format!("{sample} struct Loose {{ Sample s; b2; }}"), "s is not whole bytes and does not fit in one");
    rejects("struct S : b14 { b1 a; b5 b; }", "the fields take 6 bits, not 14");
    rejects("byte_order(big) struct S : b14 { b14 a; }", "a b14 is not whole bytes, so it has no byte order");
    rejects(&format!("{sample} volatile Sample* p = volatile Sample*.from(0x4000_0000);"), "Sample has 14");
    // A specialization's errors are where it is named.
    let tagged = "struct Tagged(comptime usize N) : bits(N + 2) { b2 tag; b8 rest; } \
                  byte_order(big) struct Big(comptime usize N) : bits(N) { bits(N) all; }";
    ints(&format!("{tagged} Tagged(8) a = undefined; Big(24) b = undefined; comptime usize n = 1;"));
    rejects(&format!("{tagged} Tagged(9) a = undefined;"), "the fields take 10 bits, not 11, in Tagged(9)");
    rejects(&format!("{tagged} Big(12) a = undefined;"), "so it has no byte order, in Big(12)");
}

#[test]
fn assertions_in_types() {
    let ring = "struct Ring(comptime usize n) { assert(n > 0 && n % 2 == 0); assert(100 / n > 1); u8[n] items; }";
    ints(&format!("{ring} Ring(16) even = undefined; comptime usize n = 1;"));
    rejects(&format!("{ring} Ring(3) odd = undefined;"), "the assertion is false, in Ring(3)");
    rejects(&format!("{ring} Ring(0) none = undefined;"), "the assertion is false, in Ring(0)");
    rejects(&format!("{ring} comptime usize s = @(Ring(5)).size;"), "the assertion is false, in Ring(5)");
    rejects(&format!("{ring} struct Outer(comptime usize m) {{ Ring(m) r; }} Outer(7) o = undefined;"), "in Ring(7)");
    rejects("struct Small(comptime type T) { assert(@T.size <= 4); T x; } Small(u64) s = undefined;", "in Small(u64)");
    rejects("struct P { u32 a; assert(@P.size == 8); }", "the assertion is false");
    rejects("union U { u8 a; u16 b; assert(@U.size == 3); }", "the assertion is false");
    rejects("enum E : u8 { a = 1, b = 2, assert(@E.members.length == 3); }", "the assertion is false");
    rejects("struct P { u32 a; assert(3); }", "integers do not convert to bool");
}
