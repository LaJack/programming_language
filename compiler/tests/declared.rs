//! std/types.jack says what the built-in types can do, and the compiler
//! reads it: every operator and conversion that it declares works, at compile
//! time and in the program, and a conversion can fail when some value does not
//! fit. What is expected is computed here, apart from the compiler.

use std::fmt::Write as _;

use jackc::build::run_host_built;
use jackc::sema::SourceFile;
use jackc::sema::ty::{Build, format_bits};

const DECLARATIONS: &str = include_str!("../std/types.jack");

const HEAD: &str = r#"
import std.io;
import board;
void stdout_write(in b8[] bytes) { board.write(bytes); }
"#;

#[derive(Clone, Copy)]
struct Int {
    signed: bool,
    bits: u32,
}

impl Int {
    fn all() -> Vec<Int> {
        [false, true].into_iter().flat_map(|signed| [8, 16, 32, 64].map(|bits| Int { signed, bits })).collect()
    }

    fn name(self) -> String {
        format!("{}{}", if self.signed { 'i' } else { 'u' }, self.bits)
    }

    fn low(self) -> i128 {
        if self.signed { -(1 << (self.bits - 1)) } else { 0 }
    }

    fn high(self) -> i128 {
        (1 << (self.bits - self.signed as u32)) - 1
    }

    fn holds(self, x: i128) -> bool {
        (self.low()..=self.high()).contains(&x)
    }

    fn wrap(self, x: i128) -> i128 {
        let low = x.rem_euclid(1 << self.bits);
        if low > self.high() { low - (1 << self.bits) } else { low }
    }
}

/// A program that prints each case on a line, twice, and what it must print.
#[derive(Default)]
struct Cases {
    declarations: String,
    body: String,
    expected: String,
    count: usize,
}

impl Cases {
    /// `code` gives a `to` from `x`, a `from`; it is run on each value.
    fn add(&mut self, to: &str, from: &str, code: &str, values: &[(String, String)]) {
        let (i, n) = (self.count, values.len());
        self.count += 1;
        let given: Vec<&str> = values.iter().map(|(x, _)| x.as_str()).collect();
        let given = given.join(", ");
        // The code again, inside a text.
        let shown = code.replace('"', "'");
        writeln!(
            self.declarations,
            "{to} one{i}({from} x) {{ return {code}; }}
             {to}[{n}] all{i}({from}[{n}] v) {{ mut {to}[{n}] r = undefined; for (usize i : 0..{n}) {{ r[i] = one{i}(v[i]); }} return r; }}
             mut {from}[{n}] given{i} = [{given}];
             comptime {to}[{n}] known{i} = all{i}([{given}]);
             void show{i}() {{
                 {to}[{n}] found = all{i}(given{i});
                 std.io.stdout.print(f\"{to} {from} {shown}:\");
                 for (usize i : 0..{n}) {{ std.io.stdout.print(f\" {{known{i}[i]}} {{found[i]}}\"); }}
                 std.io.stdout.print(f\"\\n\");
             }}"
        )
        .unwrap();
        writeln!(self.body, "    show{i}();").unwrap();
        write!(self.expected, "{to} {from} {shown}:").unwrap();
        for (_, result) in values {
            write!(self.expected, " {result} {result}").unwrap();
        }
        self.expected.push('\n');
    }

    fn run(&self) {
        let file =
            |name: &str, text: &str| SourceFile { name: name.into(), path: format!("{name}.jack"), text: text.into() };
        let main = format!("{HEAD}{}never main() {{\n{}    board.power_off();\n}}\n", self.declarations, self.body);
        let files = [file("main", &main), file("board", include_str!("../boards/host/board.jack"))];
        let run = run_host_built(&files, &[], &Build::default()).map_err(|e| e.join("\n")).unwrap();
        let printed = String::from_utf8_lossy(&run.stdout);
        for (line, expected) in printed.lines().zip(self.expected.lines()) {
            assert_eq!(line, expected);
        }
        assert_eq!(printed.lines().count(), self.expected.lines().count());
    }
}

fn has_clang() -> bool {
    let found = std::process::Command::new("clang").arg("--version").output().is_ok();
    if !found {
        eprintln!("clang is not installed: nothing is run");
    }
    found
}

/// What a conversion that fails gives here.
const FAILED: i128 = 77;

#[test]
fn conversions() {
    if !has_clang() {
        return;
    }
    let mut cases = Cases::default();
    for to in Int::all() {
        let name = to.name();
        // `catch` on a conversion that cannot fail is an error, and so is
        // one that can fail without it.
        let mut from = |source: &str, values: Vec<(String, i128)>, can_fail: bool| {
            let code = format!("{name}.from(x){}", if can_fail { " catch 77" } else { "" });
            let result = |x: i128| if to.holds(x) { x } else { FAILED };
            let values: Vec<_> = values.into_iter().map(|(text, x)| (text, result(x).to_string())).collect();
            cases.add(&name, source, &code, &values);
        };
        for source in Int::all() {
            let values = [source.low(), source.high(), 0, 5, source.high().min(to.high())];
            let can_fail = !to.holds(source.low()) || !to.holds(source.high());
            from(&source.name(), values.map(|x| (x.to_string(), x)).to_vec(), can_fail);
        }
        for source in ["f16", "f32", "f64"] {
            // Toward zero.
            let values = [("0.0", 0), ("2.75", 2), ("-2.75", -2), ("300.0", 300), ("-300.0", -300), ("60000.0", 60000)];
            from(source, values.map(|(text, x)| (text.to_string(), x)).to_vec(), true);
        }
        from("char", vec![("'a'".into(), 97), ("'\\xFF'".into(), 255)], !to.holds(255));
        let ones = (1i128 << to.bits) - 1;
        let bits = [0x1, 0x55, ones].map(|x: i128| (format!("{x:#x}"), to.wrap(x).to_string()));
        cases.add(&name, &format!("b{}", to.bits), &format!("{name}.from(x)"), &bits);
        for source in Int::all().into_iter().filter(|s| s.bits >= to.bits) {
            let values = [source.low(), source.high(), 1, source.high() / 3];
            let values = values.map(|x| (x.to_string(), to.wrap(x).to_string()));
            cases.add(&name, &source.name(), &format!("{name}.truncate(x)"), &values);
        }
    }
    cases.run();
}

#[test]
fn operators() {
    if !has_clang() {
        return;
    }
    let mut cases = Cases::default();
    for ty in Int::all() {
        let name = ty.name();
        let mut each = |to: &str, code: &str, values: &[i128], result: &dyn Fn(i128) -> String| {
            let values: Vec<_> = values.iter().map(|x| (x.to_string(), result(*x))).collect();
            cases.add(to, &name, code, &values);
        };
        let small: &[i128] = if ty.signed { &[-15, -7, 0, 7, 15] } else { &[7, 8, 15] };
        each(&name, "x + 7", small, &|x| (x + 7).to_string());
        each(&name, "x - 7", small, &|x| (x - 7).to_string());
        each(&name, "x * 7", small, &|x| (x * 7).to_string());
        each(&name, "x / 7", small, &|x| (x / 7).to_string());
        each(&name, "x % 7", small, &|x| (x % 7).to_string());
        let ends = &[ty.low(), 1, ty.high()];
        each(&name, "x +% 100", ends, &|x| ty.wrap(x + 100).to_string());
        each(&name, "x -% 100", ends, &|x| ty.wrap(x - 100).to_string());
        each(&name, "x *% 100", ends, &|x| ty.wrap(x * 100).to_string());
        if ty.signed {
            each(&name, "-x", small, &|x| (-x).to_string());
        }
        each("bool", "x == 7", small, &|x| (x == 7).to_string());
        each("bool", "x != 7", small, &|x| (x != 7).to_string());
        each("bool", "x < 7", small, &|x| (x < 7).to_string());
        each("bool", "x <= 7", small, &|x| (x <= 7).to_string());
        each("bool", "x > 7", small, &|x| (x > 7).to_string());
        each("bool", "x >= 7", small, &|x| (x >= 7).to_string());
    }
    cases.run();
}

/// A pattern, as `b8` is written and printed.
fn pattern(x: u64) -> String {
    format!("{x:#x}")
}

#[test]
fn bits() {
    if !has_clang() {
        return;
    }
    let mut cases = Cases::default();
    for width in [1, 7, 8, 16, 24, 32, 63, 64] {
        let name = format!("b{width}");
        let ones = u64::MAX >> (64 - width);
        let given = [0, 1, ones, ones / 3];
        let mask = ones / 5;
        let mut each = |to: &str, code: &str, result: &dyn Fn(u64) -> String| {
            cases.add(to, &name, code, &given.map(|x| (pattern(x), result(x))));
        };
        each(&name, &format!("x & {mask:#x}"), &|x| pattern(x & mask));
        each(&name, &format!("x | {mask:#x}"), &|x| pattern(x | mask));
        each(&name, &format!("x ^ {mask:#x}"), &|x| pattern(x ^ mask));
        each(&name, "~x", &|x| pattern(!x & ones));
        each("bool", "x == 0x1", &|x| (x == 1).to_string());
        each("bool", "x != 0x1", &|x| (x != 1).to_string());
        each(&name, &format!("{name}.from(x)"), &|x| pattern(x));
    }
    for int in Int::all() {
        let name = format!("b{}", int.bits);
        let given = [int.low(), int.high(), 1, int.high() / 3];
        let given = given.map(|x| (x.to_string(), pattern(x.rem_euclid(1 << int.bits) as u64)));
        cases.add(&name, &int.name(), &format!("{name}.from(x)"), &given);
    }
    let floats = [
        (16, [("1.5", 0x3E00), ("-2.0", 0xC000)]),
        (32, [("1.5", 0x3FC0_0000), ("-2.0", 0xC000_0000)]),
        (64, [("1.5", 0x3FF8_0000_0000_0000), ("-2.0", 0xC000_0000_0000_0000)]),
    ];
    for (width, given) in floats {
        let given = given.map(|(text, x)| (text.to_string(), pattern(x)));
        cases.add(&format!("b{width}"), &format!("f{width}"), &format!("b{width}.from(x)"), &given);
    }
    cases.add("b8", "char", "b8.from(x)", &[("'a'".into(), pattern(0x61)), ("'\\xFF'".into(), pattern(0xFF))]);
    cases.run();
}

#[test]
fn booleans_and_characters() {
    if !has_clang() {
        return;
    }
    let mut cases = Cases::default();
    let given =
        |results: [&str; 2]| [("false".to_string(), results[0].into()), ("true".to_string(), results[1].into())];
    cases.add("bool", "bool", "x == true", &given(["false", "true"]));
    cases.add("bool", "bool", "x != true", &given(["true", "false"]));
    cases.add("bool", "bool", "bool.from(x)", &given(["false", "true"]));
    cases.add("b1", "bool", "b1.from(x)", &given(["0x0", "0x1"]));
    let given = [("0x0".to_string(), "false".to_string()), ("0x1".to_string(), "true".to_string())];
    cases.add("bool", "b1", "bool.from(x)", &given);

    // Every character, seen as a number: not all of them print.
    let mut each = |to: &str, code: &str, result: &dyn Fn(u8) -> String| {
        let values: Vec<_> = (0..=255).map(|c: u8| (format!("'\\x{c:02X}'"), result(c))).collect();
        cases.add(to, "char", code, &values);
    };
    each("bool", "x == 'M'", &|c| (c == b'M').to_string());
    each("bool", "x != 'M'", &|c| (c != b'M').to_string());
    each("bool", "x < 'M'", &|c| (c < b'M').to_string());
    each("bool", "x <= 'M'", &|c| (c <= b'M').to_string());
    each("bool", "x > 'M'", &|c| (c > b'M').to_string());
    each("bool", "x >= 'M'", &|c| (c >= b'M').to_string());
    each("bool", "x.is_digit()", &|c| c.is_ascii_digit().to_string());
    each("bool", "x.is_alpha()", &|c| c.is_ascii_alphabetic().to_string());
    each("u8", "x.digit_value()", &|c| c.wrapping_sub(b'0').to_string());
    each("u8", "u8.from(x.to_upper())", &|c| c.to_ascii_uppercase().to_string());
    each("u8", "u8.from(x.to_lower())", &|c| c.to_ascii_lowercase().to_string());
    each("u8", "u8.from(char.from(x))", &|c| c.to_string());

    for source in Int::all() {
        let can_fail = source.low() < 0 || source.high() > 255;
        let code = if can_fail { "u8.from(char.from(x) catch '!')" } else { "u8.from(char.from(x))" };
        let result = |x: i128| if (0..=255).contains(&x) { x } else { b'!' as i128 };
        let values = [source.low(), source.high(), 0, 65, 127].map(|x| (x.to_string(), result(x).to_string()));
        cases.add("u8", &source.name(), code, &values);
    }
    cases.add("u8", "b8", "u8.from(char.from(x))", &[(pattern(0x41), "65".into()), (pattern(0xFF), "255".into())]);
    cases.run();
}

/// The formats of the processor, compared by their bits: it computes what is
/// expected too.
#[test]
fn floats() {
    if !has_clang() {
        return;
    }
    let mut cases = Cases::default();
    for (width, e, m) in [(16, 5, 10), (32, 8, 23), (64, 11, 52)] {
        let (name, raw) = (format!("f{width}"), format!("b{width}"));
        // Rounded once: an f64 has more than twice the bits of the others.
        let shown = |x: f64| pattern(format_bits(x, e, m));
        let given = [0.0, 0.75, -2.5, 7.5, 1000.0];
        let mut each = |to: &str, code: &str, result: &dyn Fn(f64) -> String| {
            cases.add(to, &name, code, &given.map(|x| (format!("{x:?}"), result(x))));
        };
        each(&raw, &format!("{raw}.from(x + 7.5)"), &|x| shown(x + 7.5));
        each(&raw, &format!("{raw}.from(x - 7.5)"), &|x| shown(x - 7.5));
        each(&raw, &format!("{raw}.from(x * 7.5)"), &|x| shown(x * 7.5));
        each(&raw, &format!("{raw}.from(x / 7.0)"), &|x| shown(x / 7.0));
        each(&raw, &format!("{raw}.from(1.0 / (x - 7.5))"), &|x| shown(1.0 / (x - 7.5)));
        each(&raw, &format!("{raw}.from(-x)"), &|x| shown(-x));
        each("bool", "x == 7.5", &|x| (x == 7.5).to_string());
        each("bool", "x != 7.5", &|x| (x != 7.5).to_string());
        each("bool", "x < 7.5", &|x| (x < 7.5).to_string());
        each("bool", "x <= 7.5", &|x| (x <= 7.5).to_string());
        each("bool", "x > 7.5", &|x| (x > 7.5).to_string());
        each("bool", "x >= 7.5", &|x| (x >= 7.5).to_string());
        // 0 / 0 is not equal to itself.
        each("bool", "x / 0.0 == x / 0.0", &|x| (x != 0.0).to_string());
        each("bool", "x / 0.0 <= x / 0.0", &|x| (x != 0.0).to_string());
        for to in ["f16", "f32", "f64"] {
            each(&raw, &format!("{raw}.from({name}.from({to}.from(x)))"), &shown);
        }
        each(&raw, &format!("{raw}.from({name}.from({raw}.from(x)))"), &shown);
        for source in Int::all() {
            let values = [source.low(), source.high(), 0, 77, source.high() / 3];
            let values = values.map(|x| (x.to_string(), pattern(rounded(x, width))));
            cases.add(&raw, &source.name(), &format!("{raw}.from({name}.from(x))"), &values);
        }
        cases.add(&raw, "char", &format!("{raw}.from({name}.from(x))"), &[("'a'".into(), shown(97.0))]);
        // From the widest: too large, too small, and halfway.
        let values = [1e300, -1e300, 1e-300, 1.0 + 0.5f64.powi(24), 1.0009765625 / 3.0];
        let nearest = |x: f64| if width == 32 { (x as f32).to_bits() as u64 } else { format_bits(x, e, m) };
        let values = values.map(|x| (format!("{x:?}"), pattern(nearest(x))));
        cases.add(&raw, "f64", &format!("{raw}.from({name}.from(x))"), &values);
    }
    cases.run();
}

/// The bits of the float nearest to an integer.
fn rounded(x: i128, width: u32) -> u64 {
    match width {
        // An integer that an f64 rounds is too large for an f16.
        16 => format_bits(x as f64, 5, 10),
        32 => (x as f32).to_bits() as u64,
        _ => (x as f64).to_bits(),
    }
}

/// Text as `str` and in a `string(N)`: each value is a text and what it gives.
#[test]
fn text() {
    if !has_clang() {
        return;
    }
    let mut cases = Cases::default();
    let texts = ["", "a", "jack", "jacK", "jack ", "caf\u{e9}"];
    let mut each =
        |to: &str, from: &str, code: &str, given: &dyn Fn(&str) -> String, result: &dyn Fn(&str) -> String| {
            cases.add(to, from, code, &texts.map(|t| (given(t), result(t))));
        };
    let quoted = |t: &str| format!("\"{t}\"");
    each("bool", "str", "x.equals(\"jack\")", &quoted, &|t| (t == "jack").to_string());
    each("bool", "str", "str.equals(\"jack\", x)", &quoted, &|t| (t == "jack").to_string());
    each("bool", "str", "x.equals(\"\")", &quoted, &|t| t.is_empty().to_string());
    each("usize", "str", "x.length", &quoted, &|t| t.len().to_string());
    each("str", "str", "str.from(x)", &quoted, &|t| t.into());
    for element in ["char", "b8", "u8", "i8"] {
        each("str", "str", &format!("str.from({element}[].from(x))"), &quoted, &|t| t.into());
    }
    let built = |t: &str| format!("string(8).format(\"{t}\")");
    each("usize", "string(8)", "x.length", &built, &|t| t.len().to_string());
    each("bool", "string(8)", "x.text().equals(\"jack\")", &built, &|t| (t == "jack").to_string());
    each("bool", "string(8)", "string(8).from(x).text().equals(\"jack\")", &built, &|t| (t == "jack").to_string());
    cases.run();
}

/// The name of a type and its operators: with two operands, those that
/// compare, and with one.
type Shape = (&'static str, &'static [&'static str], &'static [&'static str], &'static [&'static str]);

/// The compiler does not check these declarations in each program: their
/// shape is checked here.
#[test]
fn shapes() {
    const NUMBERS: &[&str] = &["+", "-", "*", "/", "%", "+%", "-%", "*%"];
    let types: [Shape; 8] = [
        ("uint", NUMBERS, &["==", "<", "<="], &[]),
        ("int", NUMBERS, &["==", "<", "<="], &["-"]),
        ("bits", &["&", "|", "^"], &["=="], &["~"]),
        ("float", &["+", "-", "*", "/"], &["==", "<", "<="], &["-"]),
        ("bool", &[], &["=="], &[]),
        ("char", &[], &["==", "<", "<="], &[]),
        ("str", &[], &[], &[]),
        ("string", &[], &[], &[]),
    ];
    for (name, binary, compared, unary) in types {
        let start = DECLARATIONS.find(&format!("public builtin struct {name}")).unwrap();
        let mut body = &DECLARATIONS[start..start + DECLARATIONS[start..].find("\n}\n").unwrap()];
        // In software, a float has what it has in the processor.
        if let Some((processor, software)) = body.split_once("\n    } else {\n") {
            let signatures = |part: &str, builtin: &str| {
                let lines =
                    part.lines().map(str::trim).filter_map(|l| l.strip_prefix("public ")?.strip_prefix(builtin));
                let mut found: Vec<String> =
                    lines.map(|l| l.split([';', '{']).next().unwrap().trim().to_string()).collect();
                // One loop there is two here.
                found.sort();
                found.dedup();
                found
            };
            let (_, processor_only) = processor.split_once("comptime if (@target").unwrap();
            let software = software.split_once("\n    }\n").unwrap().0;
            assert_eq!(signatures(processor_only, "builtin "), signatures(software, ""));
            body = processor;
        }
        let mut found: Vec<&str> =
            body.lines().map(str::trim).filter(|l| l.starts_with("public") && l.contains(" operator ")).collect();
        let mut expected: Vec<String> =
            binary.iter().map(|op| format!("public builtin {name} operator {op}({name} a, {name} b);")).collect();
        expected.extend(compared.iter().map(|op| format!("public builtin bool operator {op}({name} a, {name} b);")));
        expected.extend(unary.iter().map(|op| format!("public builtin {name} operator {op}({name} a);")));
        found.sort();
        expected.sort();
        assert_eq!(found, expected);
        for line in body.lines().map(str::trim).filter(|l| l.contains(" from(") || l.contains(" truncate(")) {
            assert!(line.starts_with(&format!("public builtin {name} ")), "{line}");
        }
    }
}
