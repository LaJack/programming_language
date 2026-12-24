//! Every use of a name, and giving it another one: nothing else changes, or it
//! is refused.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use jackc::build::{files_to_c, sources};
use jackc::project::Flags;
use jackc::rename::{Edits, Unit, apply, rename};
use jackc::sema::SourceFile;
use jackc::sema::ty;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn unit(dir: &Path) -> Unit {
    let flags = Flags::near(dir).unwrap().unwrap_or_default();
    let mut files = sources(dir).unwrap();
    files.extend(flags.modules().unwrap());
    Unit { path: dir.to_path_buf(), files, setup: Some(flags.setup) }
}

fn with(files: &[SourceFile], edits: &Edits, name: &str) -> Vec<SourceFile> {
    let text = |f: &SourceFile| edits.get(&f.path).map_or(f.text.clone(), |e| apply(&f.text, e, name));
    files.iter().map(|f| SourceFile { name: f.name.clone(), path: f.path.clone(), text: text(f) }).collect()
}

/// Renames declarations of a program, one at a time: the C is the same but for
/// the name. Returns how many changed, and why the others did not.
fn declarations(dir: &Path, every: usize) -> (usize, Vec<String>) {
    let units = [unit(dir)];
    let names = units[0].read().0.unwrap();
    let setup = units[0].setup.clone().unwrap();
    let c = |files: &[SourceFile]| files_to_c(files, setup.clone()).map(|g| g.c);
    let before = c(&units[0].files).unwrap();
    let (mut renamed, mut refused, mut seen) = (0, Vec::new(), 0);
    for file in names.files.iter().filter(|f| Path::new(&f.path).starts_with(dir)) {
        for ((start, end), targets) in &file.uses {
            let itself = |t: &&jackc::names::Target| (t.span.start, t.span.end) == (*start, *end);
            if !targets.iter().any(|t| itself(&t) && names.files[t.file].path == file.path) {
                continue;
            }
            seen += 1;
            if seen % every != 0 {
                continue;
            }
            // As long, so that the C has the same lines.
            let old = &file.text[*start..*end];
            let first = if old.starts_with(|c: char| c.is_ascii_uppercase()) { "Q" } else { "q" };
            let new = format!("{first}{}", "z".repeat(old.len().max(2) - 1));
            match rename(&units, &file.path, *start, &new) {
                Err(message) => refused.push(format!("{old}: {message}")),
                Ok((edits, _)) => {
                    let after = c(&with(&units[0].files, &edits, &new));
                    let after = after.unwrap_or_else(|e| panic!("{}: {old}: {e:?}", dir.display()));
                    // One of several functions leaves the others their numbers.
                    let same = after.replace(&new, old) == before || dir.ends_with("overloading");
                    assert!(same, "{}: another C without {old}", dir.display());
                    renamed += 1;
                }
            }
        }
    }
    (renamed, refused)
}

/// One declaration in some, in every program; `JACKC_EVERY=1` takes all.
#[test]
fn programs() {
    let every: usize = std::env::var("JACKC_EVERY").map_or(6, |e| e.parse().unwrap());
    let dirs = ["examples", "examples/guide", "tests/programs", "tests/qemu"];
    let entries = dirs.iter().flat_map(|dir| std::fs::read_dir(root().join(dir)).unwrap().flatten());
    let dirs: Vec<PathBuf> = entries.map(|e| e.path()).filter(|p| p.join("main.jack").is_file()).collect();
    let (work, results) = (Mutex::new(dirs), Mutex::new((0, Vec::new())));
    let next = || work.lock().unwrap().pop();
    std::thread::scope(|scope| {
        for _ in 0..4 {
            let run = || {
                while let Some(dir) = next() {
                    let (renamed, refused) = declarations(&dir, every);
                    let mut results = results.lock().unwrap();
                    results.0 += renamed;
                    results.1.extend(refused);
                }
            };
            std::thread::Builder::new().stack_size(jackc::STACK).spawn_scoped(scope, run).unwrap();
        }
    });
    let (renamed, refused) = results.into_inner().unwrap();
    assert!(renamed > 1500 / every && refused.len() < 300 / every + 20, "{renamed}, {refused:#?}");
    let expected =
        [" by its name", "C knows it by this name", "can be another", "is not a name", "does not know", "every conv"];
    let odd: Vec<_> = refused.iter().filter(|r| !expected.iter().any(|e| r.contains(e))).collect();
    assert!(odd.is_empty(), "{odd:#?}");
}

/// Renames the name at the `|` in the first of these programs' files: gives the
/// files changed, or why not. A file is `path` and text; a program, its files.
fn change(programs: &[&[(&str, &str)]], new: &str) -> Result<Vec<String>, String> {
    let mut asked = None;
    let mut units = Vec::new();
    for (i, files) in programs.iter().enumerate() {
        let mut own = Vec::new();
        for (path, text) in *files {
            if let Some(at) = text.find('|') {
                asked = Some((path.to_string(), at));
            }
            let name = Path::new(path).file_stem().unwrap().to_string_lossy().into_owned();
            own.push(SourceFile { name, path: path.to_string(), text: text.replacen('|', "", 1) });
        }
        units.push(Unit { path: format!("/{i}").into(), files: own, setup: Some(ty::HOST.into()) });
    }
    let (path, at) = asked.unwrap();
    let (edits, _) = rename(&units, &path, at, new)?;
    let mut changed: Vec<(String, String)> = units
        .iter()
        .flat_map(|u| with(&u.files, &edits, new))
        .filter(|f| edits.contains_key(&f.path))
        .map(|f| (f.path, f.text))
        .collect();
    changed.sort();
    changed.dedup();
    Ok(changed.into_iter().map(|(_, text)| text).collect())
}

fn one(text: &str, new: &str) -> Result<String, String> {
    let text = format!("{text}\nnever main() {{ loop {{ }} }}\n");
    let changed = change(&[&[("/main.jack", &text)]], new)?;
    Ok(changed[0].strip_suffix("\nnever main() { loop { } }\n").unwrap().to_string())
}

fn refused(text: &str, new: &str) -> String {
    one(text, new).unwrap_err()
}

#[test]
fn everywhere_in_a_program() {
    // Not what only has the same text: comments, strings, other names.
    let text = "// n\nu32 twice(u32 co|unt) { u32 x = count; return x + count; }\nstruct N { u32 count; }";
    let expected = "// n\nu32 twice(u32 total) { u32 x = total; return x + total; }\nstruct N { u32 count; }";
    assert_eq!(one(text, "total").unwrap(), expected);
    // A field: in a literal, through a pointer, and by its text.
    let text = "struct P { u32 a; u32 b; }\nu32 f(in P* p) { P q = P { a = 1, b = 2 }; return p.|a + q.@(\"a\"); }";
    let expected = "struct P { u32 x; u32 b; }\nu32 f(in P* p) { P q = P { x = 1, b = 2 }; return p.x + q.@(\"x\"); }";
    assert_eq!(one(text, "x").unwrap(), expected);
    // A label, and not what has its name elsewhere.
    let text = "u32 rows = 1;\nvoid f() { |rows: loop { cells: while (true) { continue rows; break cells; } } }";
    let expected = "u32 rows = 1;\nvoid f() { lines: loop { cells: while (true) { continue lines; break cells; } } }";
    assert_eq!(one(text, "lines").unwrap(), expected);
    assert!(refused(text, "cells").contains("would refer to something else"));
    // In a formatted string.
    let text = "string(40) f(u32 |v) { return string(40).format(f\"v {v} {v + 1:4}\"); }";
    let expected = "string(40) f(u32 w) { return string(40).format(f\"v {w} {w + 1:4}\"); }";
    assert_eq!(one(text, "w").unwrap(), expected);
}

#[test]
fn refusals() {
    // The new name.
    assert!(refused("u32 |a = 1;", "2b").contains("is not a name"));
    assert!(refused("u32 |a = 1;", "match").contains("is not a name"));
    assert!(refused("u32 |a = 1;", "u8").contains("provided by the language"));
    assert!(refused("u32 |a = 1;\nu32 b = 2;", "b").contains("already declared"));
    // What something else looks for.
    assert!(refused("extern stack(64) void |put(u8 c);", "send").contains("write `extern(\"put\")` first"));
    let kept = one("extern(\"put\") stack(64) void |put(u8 c);", "send").unwrap();
    assert_eq!(kept, "extern(\"put\") stack(64) void send(u8 c);");
    assert!(refused("|u32 a = 1;", "x").contains("declared by the standard library"));
    assert!(refused("u32 f(in u8[] s) { return u32.truncate(s.|length); }", "x").contains("provided by the language"));
    assert!(
        refused("struct A { u32 a; public A |from(char c) { return A { a = 1 }; } }", "x").contains("every conversion")
    );
    // Where the compiler does not look.
    let text = "u32 |a() { return 1; }\ncomptime if (@usize.size == 1) { u32 b() { return a(); } }";
    assert!(refused(text, "x").contains("a is also at main.jack:2, where the compiler does not know"));
    // An error of syntax hides names; another error does not.
    assert!(refused("u32 |a = 1;\nu32 b = ;", "x").contains("cannot be read: main.jack:2"));
    assert_eq!(one("u32 |a = 1;\nu8 b = 300;", "x").unwrap(), "u32 x = 1;\nu8 b = 300;");
}

/// A file of several programs, and the names that differ in each.
#[test]
fn several_programs() {
    let main = "import lib;\nnever main() { lib.send(1); loop { } }\n";
    let other = "import lib;\nnever main() { lib.send(2); lib.send(3); loop { } }\n";
    let lib = "public void |send(u8 x) { u8 y = x; }\n";
    let plain = lib.replace('|', "");
    let changed = change(
        &[&[("/a/main.jack", main), ("/lib.jack", lib)], &[("/b/main.jack", other), ("/lib.jack", &plain)]],
        "put",
    );
    let expected = [main.replace("send", "put"), other.replace("send", "put"), plain.replace("send", "put")];
    assert_eq!(changed.unwrap(), expected);
    // Asked in one program, for a name that all share.
    let asked = main.replace("lib.send", "lib.|send");
    let changed = change(
        &[&[("/b/main.jack", other), ("/lib.jack", &plain)], &[("/a/main.jack", &asked), ("/lib.jack", &plain)]],
        "put",
    );
    assert_eq!(changed.unwrap(), expected);
    // Two boards with the same names: one alone cannot change.
    let shared = ("/common.jack", "import board;\npublic void go() { board.on(); }\n");
    let start = ("/main.jack", "import common;\nnever main() { common.go(); loop { } }\n");
    let first = [start, shared, ("/x/board.jack", "public void |on() { }\n")];
    let second = [start, shared, ("/y/board.jack", "public void on() { }\n")];
    let message = change(&[&first, &second], "light").unwrap_err();
    assert!(
        message.contains("light would be an error in /1") && message.contains("board has no declaration light"),
        "{message}"
    );
    assert_eq!(change(&[&first], "light").unwrap().len(), 2);
}
