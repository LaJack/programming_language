//! std/integers.jack says what the built-in integers can do, and the compiler
//! reads it: every operator and conversion that it declares works, at compile
//! time and in the program, and a conversion can fail when some value does not
//! fit. What is expected is computed here, apart from the compiler.

use std::fmt::Write as _;

use jackc::build::run_host_built;
use jackc::sema::SourceFile;
use jackc::sema::ty::Build;

const DECLARATIONS: &str = include_str!("../std/integers.jack");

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
        writeln!(
            self.declarations,
            "{to} one{i}({from} x) {{ return {code}; }}
             {to}[{n}] all{i}({from}[{n}] v) {{ mut {to}[{n}] r = undefined; for (usize i : 0..{n}) {{ r[i] = one{i}(v[i]); }} return r; }}
             mut {from}[{n}] given{i} = [{given}];
             comptime {to}[{n}] known{i} = all{i}([{given}]);
             void show{i}() {{
                 {to}[{n}] found = all{i}(given{i});
                 std.io.stdout.print(f\"{to} {from} {code}:\");
                 for (usize i : 0..{n}) {{ std.io.stdout.print(f\" {{known{i}[i]}} {{found[i]}}\"); }}
                 std.io.stdout.print(f\"\\n\");
             }}"
        )
        .unwrap();
        writeln!(self.body, "    show{i}();").unwrap();
        write!(self.expected, "{to} {from} {code}:").unwrap();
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

/// The compiler does not check these declarations in each program: their
/// shape is checked here.
#[test]
fn shapes() {
    for (name, unary) in [("uint", false), ("int", true)] {
        let start = DECLARATIONS.find(&format!("public builtin struct {name}(comptime usize N) {{")).unwrap();
        let body = &DECLARATIONS[start..start + DECLARATIONS[start..].find("\n}\n").unwrap()];
        let mut found: Vec<&str> =
            body.lines().map(str::trim).filter(|l| l.starts_with("public") && l.contains(" operator ")).collect();
        let mut expected: Vec<String> = ["+", "-", "*", "/", "%", "+%", "-%", "*%"]
            .iter()
            .map(|op| format!("public builtin {name} operator {op}({name} a, {name} b);"))
            .collect();
        expected.extend(["==", "<", "<="].map(|op| format!("public builtin bool operator {op}({name} a, {name} b);")));
        if unary {
            expected.push(format!("public builtin {name} operator -({name} a);"));
        }
        found.sort();
        expected.sort();
        assert_eq!(found, expected);
        for line in body.lines().map(str::trim).filter(|l| l.contains(" from(") || l.contains(" truncate(")) {
            assert!(line.starts_with(&format!("public builtin {name} ")), "{line}");
        }
    }
}
