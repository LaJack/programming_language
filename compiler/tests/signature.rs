//! What the function called around a place takes, and which argument is there.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use jackc::build::sources;
use jackc::project::Flags;
use jackc::rename::Unit;
use jackc::sema::SourceFile;
use jackc::sema::ty;
use jackc::signature::called;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn unit(dir: &Path) -> Unit {
    let flags = Flags::near(dir).unwrap().unwrap_or_default();
    let mut files = sources(dir).unwrap();
    files.extend(flags.modules().unwrap());
    Unit { path: dir.to_path_buf(), files, setup: Some(flags.setup), with: flags.with }
}

/// The signatures at `|`, each with the parameter there between `<` and `>`; the
/// one chosen first.
fn at(text: &str) -> Vec<String> {
    let offset = text.find('|').unwrap();
    let file = SourceFile { name: "main".into(), path: "/main.jack".into(), text: text.replacen('|', "", 1) };
    let unit = Unit { path: "/".into(), files: vec![file], setup: Some(ty::HOST.into()), with: Vec::new() };
    let Some(mut found) = called(&unit, "/main.jack", offset) else { return Vec::new() };
    let chosen = found.signatures.remove(found.chosen);
    found.signatures.insert(0, chosen);
    let shown = found.signatures.into_iter().map(|(s, _)| match s.parameters.get(found.argument) {
        Some((start, end)) => {
            format!("{}<{}>{}", &s.label[..*start], &s.label[*start..*end], &s.label[*end..])
        }
        None => s.label,
    });
    shown.collect()
}

fn inside(statement: &str) -> Vec<String> {
    at(&format!(
        "import std.math;\n\
         enum Color : b2 {{ red = 0, green = 1 }}\n\
         errors Late {{ late }}\n\
         union Command {{ void stop; u32 go; }}\n\
         struct Pair(comptime type T, comptime usize N) {{ T[N] all; public T first(in Pair* self, usize from) {{ return self.all[from]; }} }}\n\
         struct Point {{ i32 x; i32 y; }}\n\
         void draw(in Point* where, Color c, u32 times) fails Late {{ }}\n\
         T most(comptime type T, T a, T b) {{ return a; }}\n\
         void show(u32 x) {{ }}\n\
         void show(bool x, u32 width) {{ }}\n\
         never main() {{\n    Pair(u8, 2) pair = Pair(u8, 2) {{ all = [1, 2] }};\n    fn void(u32) f = show;\n    {statement}\n    loop {{ }}\n}}\n"
    ))
}

#[test]
fn arguments() {
    let draw = |n: usize| {
        let mut parameters = ["in Point* where", "Color c", "u32 times"].map(String::from);
        parameters[n] = format!("<{}>", parameters[n]);
        vec![format!("void draw({}) fails Late.late", parameters.join(", "))]
    };
    for text in ["draw(|", "draw(|);", "draw(|)", "draw(|&p, Color.red, 1);", "try draw(|);", "if (true) { draw(| }"] {
        assert_eq!(inside(text), draw(0), "{text}");
    }
    for text in ["draw(&p, |", "draw(&p, |);", "draw(&p, Col|or.red, 1);", "draw(&Point { x = 1, y = 2 }, |"] {
        assert_eq!(inside(text), draw(1), "{text}");
    }
    for text in
        ["draw(&p, most(u8, 1, 2), 1 + |", "draw(&p, Color.red, (1 + |) * 2);", "draw(&p,\n        c, [1, 2, |][0]);"]
    {
        assert_eq!(inside(text), draw(2), "{text}");
    }
    // Around a string, and after what is closed.
    assert_eq!(inside("draw(\"a, (|b\");"), draw(0));
    assert_eq!(inside("draw(&p, most(u8, 1, 2)|);"), draw(1));
}

#[test]
fn callees() {
    assert_eq!(inside("most(u8, |"), ["T most(comptime type T, <T a>, T b)"]);
    // Called on a value, or on the type.
    assert_eq!(inside("u8 x = pair.first(|"), ["u8 first(<u64 from>)"]);
    assert_eq!(inside("u8 x = Pair(u8, 2).first(&pair, |"), ["u8 first(in Pair(u8, 2)* self, <u64 from>)"]);
    assert_eq!(inside("Pair(u8, |"), ["struct Pair(comptime type T, <comptime u64 N>)"]);
    assert_eq!(inside("show(|"), ["void show(<u32 x>)", "void show(<bool x>, u32 width)"]);
    assert_eq!(inside("show(true, |"), ["void show(bool x, <u32 width>)", "void show(u32 x)"]);
    assert_eq!(inside("f(|"), ["void f(<u32>)"]);
    assert_eq!(inside("Command c = Command.go(|"), ["Command go(<u32>)"]);
    assert_eq!(inside("assert(|"), ["void assert(<bool condition>)"]);
    assert_eq!(inside("std.io.stdout.print(|"), ["void print(<str text>)"]);
    assert_eq!(inside("Color c = Color.from(|"), ["Color from(<b2 bits>) fails EnumError.no_member"]);
    assert_eq!(inside("u32* p = u32*.from(|"), ["u32* from(<u64 address>)"]);
    assert_eq!(inside("u8[] s = u8[].init(p, |"), ["u8[] init(u8* pointer, <u64 length>)"]);
    let from = inside("u8 x = u8.from(|");
    let has = |label: &str| assert!(from.iter().any(|s| s == label), "{label} is not in {from:?}");
    has("u8 from(<b8 x>)");
    has("u8 from(<u32 x>) fails ConversionError.out_of_range");
    // In a formatted string, or around it.
    assert_eq!(inside("std.io.stdout.print(f\"{most(u8, 1, |)}\");"), ["T most(comptime type T, T a, <T b>)"]);
    assert_eq!(inside("std.io.stdout.print(f\"{most(u8, |"), ["T most(comptime type T, <T a>, T b)"]);
    assert_eq!(inside("std.io.stdout.print(f\"{f} a, |\");"), ["void print(<str text>)"]);
}

#[test]
fn nothing() {
    let none: [String; 0] = [];
    for text in ["|", "u32 x = (|", "if (|", "while (f == |) { }", "show(1); |", "nowhere(|", "u32 x = 1 * (2 + |);"] {
        assert_eq!(inside(text), none, "{text}");
    }
    assert_eq!(at("never main() { loop { } }\nvoid f(u32 |) { }\n"), none);
}

/// Every call shows its function. Without what follows on its line, nearly every
/// one: the end of a block can be there. One in some; `JACKC_EVERY=1` takes all.
#[test]
fn programs() {
    let every: usize = std::env::var("JACKC_EVERY").map_or(20, |e| e.parse().unwrap());
    let dirs = ["examples", "examples/guide", "tests/programs", "tests/qemu"];
    let entries = dirs.iter().flat_map(|dir| std::fs::read_dir(root().join(dir)).unwrap().flatten());
    let dirs: Vec<PathBuf> = entries.map(|e| e.path()).filter(|p| p.join("main.jack").is_file()).collect();
    let (work, results) = (Mutex::new(dirs), Mutex::new((0, Vec::new())));
    std::thread::scope(|scope| {
        for _ in 0..std::thread::available_parallelism().map_or(4, |n| n.get()) {
            let work = || {
                loop {
                    let Some(dir) = work.lock().unwrap().pop() else { return };
                    let (seen, missing) = calls(&dir, every);
                    let mut all = results.lock().unwrap();
                    all.0 += seen;
                    all.1.extend(missing);
                }
            };
            std::thread::Builder::new().stack_size(jackc::STACK).spawn_scoped(scope, work).unwrap();
        }
    });
    let (seen, mut missing) = results.into_inner().unwrap();
    missing.sort();
    let (unfinished, missing): (Vec<String>, Vec<String>) = missing.into_iter().partition(|m| m.contains(CUT));
    println!("{seen} calls; {} without a signature when the rest of the line is missing", unfinished.len());
    unfinished.iter().chain(&missing).for_each(|m| println!("{m}"));
    assert!(seen > 50);
    assert!(missing.is_empty(), "{missing:?}");
    assert!(unfinished.len() * 20 < seen, "{unfinished:?}");
}

const CUT: &str = ", without the rest of the line";

fn calls(dir: &Path, every: usize) -> (usize, Vec<String>) {
    let mut unit = unit(dir);
    let names = unit.read().0.unwrap();
    let (mut seen, mut done, mut missing) = (dir.as_os_str().len(), 0, Vec::new());
    for file in names.files.iter().filter(|f| Path::new(&f.path).starts_with(dir)) {
        for ((start, end), targets) in &file.uses {
            let itself = targets.iter().any(|t| t.span.start == *start && names.files[t.file].path == file.path);
            let name = &file.text[*start..*end];
            // What `fn` starts is a type.
            let of_type = file.text[..*start].ends_with("fn ");
            if itself || of_type || !file.text[*end..].starts_with('(') || name.ends_with(')') {
                continue;
            }
            seen += 1;
            if !seen.is_multiple_of(every) {
                continue;
            }
            done += 1;
            let line = file.text[*end..].find('\n').map_or(file.text.len(), |i| end + i);
            for cut in [false, true] {
                let index = unit.files.iter().position(|f| f.path == file.path).unwrap();
                let text = format!("{}{}", &file.text[..*end + 1], &file.text[line..]);
                let whole = unit.files[index].text.clone();
                if cut {
                    unit.files[index].text = text;
                }
                let found = called(&unit, &file.path, end + 1);
                unit.files[index].text = whole;
                let shown = found.map_or(Vec::new(), |f| f.signatures);
                if !shown.iter().any(|(s, _)| s.label.contains(&format!("{name}("))) {
                    let number = file.text[..*start].matches('\n').count() + 1;
                    let first = file.text[..*start].rfind('\n').map_or(0, |i| i + 1);
                    let program = dir.file_name().unwrap().to_string_lossy();
                    missing.push(format!(
                        "{program}:{number}: {name}{} in `{}`",
                        if cut { CUT } else { "" },
                        file.text[first..line].trim()
                    ));
                }
            }
        }
    }
    (done, missing)
}
