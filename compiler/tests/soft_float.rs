//! Formats of floating point in software: std/types.jack, in a program,
//! gives what the compiler computes, and what the processor does for the
//! formats that it has.

use jackc::build::{files_to_c, run_host_built, run_host_setup};
use jackc::sema::SourceFile;
use jackc::sema::soft;
use jackc::sema::ty::{Build, HOST, Setup, Target, format_bits, value_of_bits};

fn random(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

/// Two values of a format, often close, or at an end of its range.
fn operands(state: &mut u64, i: usize, (e, m): (u32, u32)) -> (u64, u64) {
    let width = 1 + e + m;
    let low = |bits: u64, n: u32| if n == 64 { bits } else { bits & ((1 << n) - 1) };
    let (a, mut b) = (low(random(state), width), low(random(state), width));
    let field = low(u64::MAX, e) << m;
    match i % 8 {
        // The same exponent, or nearly.
        0..=2 => b = b & !field | a & field,
        3 => b = (b & !field | a & field) ^ (1 << m),
        // Subnormal, infinite or NaN, zero.
        4 => b &= !field,
        5 => b |= field,
        6 => b = field & random(state).wrapping_mul(u64::MAX) | (random(state) & 1) << (e + m),
        _ => {}
    }
    (a, b)
}

#[test]
fn library_and_compiler_agree() {
    if std::process::Command::new("clang").arg("--version").output().is_err() {
        eprintln!("clang is not installed: the library is not run");
        return;
    }
    let formats = [(8, 23), (11, 52), (5, 10), (8, 7), (2, 1), (4, 3), (6, 9), (11, 51), (9, 30), (3, 40), (11, 26)];
    // Table by table, so that the compiler reads short programs.
    const COUNT: usize = 1500;
    std::thread::scope(|scope| {
        for (number, format) in formats.into_iter().enumerate() {
            scope.spawn(move || jackc::with_stack(move || check(number as u64, format, COUNT)));
        }
    });
}

fn check(seed: u64, (e, m): (u32, u32), count: usize) {
    let mut state = 0x9e37_79b9_7f4a_7c15 ^ seed.wrapping_mul(0x1234_5678_9abc_def1);
    let pairs: Vec<(u64, u64)> = (0..count).map(|i| operands(&mut state, i, (e, m))).collect();
    let integers: Vec<u64> = (0..count).map(|i| random(&mut state) >> (i % 64)).collect();
    let width = 1 + e + m;
    let list = |values: Vec<u64>| values.iter().map(|v| format!("{v:#x}")).collect::<Vec<_>>().join(", ");
    let main = format!(
        r#"
import host;
type F = float({e}, {m});
type W = bits({width});
void stdout_write(in b8[] bytes) {{ host.write_bytes(bytes); }}
W[{count}] first = [{}];
W[{count}] second = [{}];
u64[{count}] integers = [{}];
never main() {{
    for (usize i : 0..{count}) {{
        F a = F.from(first[i]);
        F b = F.from(second[i]);
        u64 n = integers[i];
        std.io.stdout.print(f"{{W.from(a + b)}} {{W.from(a - b)}} {{W.from(a * b)}} {{W.from(a / b)}} {{W.from(-a)}} ");
        std.io.stdout.print(f"{{a == b}} {{a != b}} {{a < b}} {{a <= b}} {{a > b}} {{a >= b}} ");
        std.io.stdout.print(f"{{W.from(F.from(n))}} {{W.from(F.from(i64.truncate(n)))}} {{W.from(F.from(i8.truncate(n)))}} ");
        std.io.stdout.print(f"{{b20.from(float(7, 12).from(a))}} {{b16.from(f16.from(a))}} {{b32.from(f32.from(a))}} {{b64.from(f64.from(a))}} ");
        std.io.stdout.print(f"{{W.from(F.from(f64.from(b64.from(n))))}} {{W.from(F.from(f32.from(b32.from(u32.truncate(n)))))}}\n");
    }}
    host.exit(0);
}}
"#,
        list(pairs.iter().map(|p| p.0).collect()),
        list(pairs.iter().map(|p| p.1).collect()),
        list(integers.clone()),
    );
    let file =
        |name: &str, text: &str| SourceFile { name: name.into(), path: format!("{name}.jack"), text: text.into() };
    let files = [file("main", &main), file("host", include_str!("programs/host.jack"))];
    // Without floating point at all, so that f32 is in software too.
    let target = Target { has_f32: false, has_f64: false, ..HOST };
    let setup = Setup { target, build: Build { soft_float: true, ..Build::default() } };
    let c = files_to_c(&files, setup.clone()).map_err(|e| e.join("\n")).unwrap().c;
    assert!(c.contains("float$operator$add"), "({e}, {m}) is not in software");
    let run = run_host_setup(&files, &[], &setup).map_err(|e| e.join("\n")).unwrap();
    let output = String::from_utf8_lossy(&run.stdout);
    assert_eq!((output.lines().count(), run.status), (count, 0), "({e}, {m}): {output}");
    // Any NaN: which one an operation gives is not said.
    let bits = |x: f64, e: u32, m: u32| if x.is_nan() { ((2 << e) - 1) << (m - 1) } else { format_bits(x, e, m) };
    // A NaN that a program negates, or converts to its own format, keeps its
    // bits: here, they are those of any NaN.
    let same = |printed: &str, expected: &str, (e, m): (u32, u32)| {
        let nan = |text: &str| {
            let pattern = text.strip_prefix("0x").and_then(|t| u64::from_str_radix(t, 16).ok());
            pattern.is_some_and(|p| value_of_bits(p, e, m).is_nan())
        };
        printed == expected || nan(printed) && nan(expected)
    };
    let mut wrong = Vec::new();
    for ((line, &(a, b)), &n) in output.lines().zip(&pairs).zip(&integers) {
        let (x, y) = (value_of_bits(a, e, m), value_of_bits(b, e, m));
        let own = (e, m);
        let mut expected: Vec<(String, (u32, u32))> = Vec::new();
        let mut value = |x: f64, format: (u32, u32)| {
            expected.push((format!("{:#x}", bits(x, format.0, format.1)), format));
        };
        value(soft::add(x, y, own), own);
        value(soft::add(x, -y, own), own);
        value(soft::mul(x, y, own), own);
        value(soft::div(x, y, own), own);
        value(-x, own);
        for result in [x == y, x != y, x < y, x <= y, x > y, x >= y] {
            expected.push((result.to_string(), own));
        }
        let mut value = |x: f64, format: (u32, u32)| {
            expected.push((format!("{:#x}", bits(x, format.0, format.1)), format));
        };
        for integer in [n as i128, n as i64 as i128, n as i8 as i128] {
            value(soft::from_integer(integer, own), own);
        }
        for format in [(7, 12), (5, 10), (8, 23), (11, 52)] {
            value(x, format);
        }
        value(f64::from_bits(n), own);
        value(f32::from_bits(n as u32) as f64, own);
        let printed: Vec<&str> = line.split(' ').collect();
        assert_eq!(printed.len(), expected.len(), "{line}");
        for (i, (printed, (expected, format))) in printed.iter().zip(&expected).enumerate() {
            if !same(printed, expected, *format) {
                wrong.push(format!("float({e}, {m}) {a:#x} {b:#x} {n:#x}, value {i}: {printed}, not {expected}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong[..wrong.len().min(8)].join("\n"));
}

const LANGUAGE: &str = r#"
import board;
type brain = float(8, 7);
type tiny = float(4, 3);
type wide = float(11, 40);

struct Sample {
    float(3, 2) level;
    b2 kind;
    u8 count;
    brain value;
}

struct Packed : b32 {
    float(5, 6) low;
    float(6, 13) high;
}

// The same function at compile time and in the program.
string(300) work(brain a, tiny b, wide c, i32 n) {
    brain sum = a + 1.5;
    mut brain running = sum * a;
    running /= 3.0;
    running -= -a;
    wide exact = wide.from(a) * c - 0.1;
    f32 single = f32.from(sum) + 1.0;
    brain back = brain.from(single);
    tiny small = tiny.from(c);
    i32 whole = i32.from(running) catch -1;
    u8 over = u8.from(c) catch 77;
    f64 double = f64.from(exact);
    brain counted = brain.from(n);
    wide unsigned = wide.from(u64.from(7));
    b16 raw = b16.from(sum);
    brain again = brain.from(raw);
    mut u32 order = 0;
    if (a < sum) { order += 1; }
    if (sum <= again) { order += 2; }
    if (a > 1.0) { order += 4; }
    if (sum != again) { order += 8; }
    if (b >= small) { order += 16; }
    if (a == 0.75) { order += 32; }
    string(170) first = string(170).format(f"{sum} {running} {back} {small} {whole} {over} {counted} {unsigned}");
    return string(300).format(f"{first} {raw} {order} {std.math.round(brain, running)} {std.math.floor(brain, -a)} {double} {b}");
}

float(E, M) half(comptime usize E, comptime usize M, float(E, M) x) {
    return x / 2.0;
}

Sample changed(Sample sample) {
    mut Sample result = sample;
    result.value = -result.value;
    result.level = result.level + 0.5;
    return result;
}

brain total(in brain[] values) {
    mut brain sum = 0.0;
    for (brain value : values) {
        sum += value;
    }
    return sum;
}

shared brain latest = 0.25;

never main() {
    comptime string(300) known = work(0.75, 1.5, 300.125, 1000);
    std.io.stdout.print(f"{known}\n{work(0.75, 1.5, 300.125, 1000)}\n");
    std.io.stdout.print(f"{@brain.name} {@brain.size} {@Sample.size} {@tiny.size} {half(8, 7, 5.0)} {half(3, 2, 3.0)}\n");
    Sample sample = Sample { level = 1.25, kind = 0b10, count = 9, value = 2.5 };
    Sample other = changed(sample);
    std.io.stdout.print(f"{other.level} {other.kind} {other.value} {other.count} {sample == other} {sample == sample}\n");
    comptime b32 word = b32.from(Packed { low = 1.5, high = -0.25 });
    mut Packed packed = Packed { low = 1.5, high = 0.0 };
    packed.high = -0.25;
    std.io.stdout.print(f"{word} {b32.from(packed)} {packed.low} {packed.high}\n");
    brain[3] values = [1.0, 0.1, 100.0];
    std.io.stdout.print(f"{total(values)} {comptime total([1.0, 0.1, 100.0])}\n");
    std.atomic.store(brain, &latest, 3.0);
    std.io.stdout.print(f"{std.atomic.load(brain, &latest)} {@build.soft_float}\n");
    mut brain huge = 3.0e38;
    huge *= 10.0;
    brain none = huge - huge;
    std.io.stdout.print(f"{huge} {-huge} {none == none} {none != none} {none < 1.0}\n");
    board.power_off();
}
"#;

const PRINTED: &str = "\
2.25 1.31 3.25 inf 1 77 1000 7 0x4010 35 1 -1 224.99375000002328 1.5
2.25 1.31 3.25 inf 1 77 1000 7 0x4010 35 1 -1 224.99375000002328 1.5
float(8, 7) 2 4 1 2.5 1.5
1.8 0x2 -2.5 9 false true
0x3e0ba000 0x3e0ba000 1.5 -0.25
101 101
3 true
inf -inf false true false
";

#[test]
fn in_the_language() {
    if std::process::Command::new("clang").arg("--version").output().is_err() {
        eprintln!("clang is not installed: nothing is run");
        return;
    }
    let file =
        |name: &str, text: &str| SourceFile { name: name.into(), path: format!("{name}.jack"), text: text.into() };
    let hook = "\nvoid stdout_write(in b8[] bytes) { board.write(bytes); }\n";
    let files = [file("main", &format!("{LANGUAGE}{hook}")), file("board", include_str!("../boards/host/board.jack"))];
    let build = Build { soft_float: true, ..Build::default() };
    let run = run_host_built(&files, &[], &build).map_err(|e| e.join("\n")).unwrap();
    let output = String::from_utf8_lossy(&run.stdout);
    assert_eq!(output, PRINTED);
    // Without the option, each format that the target does not have is an error.
    let errors = run_host_built(&files, &[], &Build::default()).err().unwrap().join("\n");
    assert!(errors.contains("the target has no float(8, 7): only software can compute it"), "{errors}");
    assert!(errors.contains("the target has no float(3, 2)"), "{errors}");
}

/// A program that uses, at compile time only, formats that the target does
/// not have, in a build without software floating point.
const AT_COMPILE_TIME: &str = r#"
import std.io;
import board;
void stdout_write(in b8[] bytes) { board.write(bytes); }

bool has(comptime usize E, comptime usize M) {
    comptime if (@target.has_float(E, M)) { return true; } else { return false; }
}
float(8, 7) half(float(8, 7) x) { return x / 2.0; }
comptime float(8, 7) small = 0.3;
comptime float(8, 7)[2] table = [1.0, 2.5];
comptime f32 wide = f32.from(half(table[1]));

never main() {
    bool above = small > 0.5;
    comptime float(3, 2) tiny = 1.25;
    f32 z = comptime f32.from(half(1.0));
    std.io.stdout.print(f"{has(8, 23)} {has(11, 52)} {has(5, 10)} {has(8, 7)} {above} {comptime b16.from(small)} {wide} {z} {comptime f32.from(tiny)}\n");
    board.power_off();
}
"#;

#[test]
fn every_format_at_compile_time() {
    if std::process::Command::new("clang").arg("--version").output().is_err() {
        eprintln!("clang is not installed: nothing is run");
        return;
    }
    let file =
        |name: &str, text: &str| SourceFile { name: name.into(), path: format!("{name}.jack"), text: text.into() };
    let files = [file("main", AT_COMPILE_TIME), file("board", include_str!("../boards/host/board.jack"))];
    let run = run_host_built(&files, &[], &Build::default()).map_err(|e| e.join("\n")).unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout), "true true true false false 0x3e9a 1.25 0.5 1.25\n");
}
