//! What can be written at a place: a name removed from a correct program is
//! among what is proposed there.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use jackc::build::sources;
use jackc::completion::complete;
use jackc::project::Flags;
use jackc::rename::Unit;
use jackc::sema::SourceFile;
use jackc::sema::ty;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn unit(dir: &Path) -> Unit {
    let flags = Flags::near(dir).unwrap().unwrap_or_default();
    let mut files = sources(dir).unwrap();
    files.extend(flags.modules().unwrap());
    Unit { path: dir.to_path_buf(), files, setup: Some(flags.setup), with: flags.with }
}

/// The names proposed at `|` in the last file.
fn at(files: &[(&str, &str)]) -> Vec<String> {
    let mut place = None;
    let files = files.iter().map(|(name, text)| {
        let path = format!("/{name}.jack");
        if let Some(offset) = text.find('|') {
            place = Some((path.clone(), offset));
        }
        SourceFile { name: name.to_string(), path, text: text.replacen('|', "", 1) }
    });
    let unit = Unit { path: "/".into(), files: files.collect(), setup: Some(ty::HOST.into()), with: Vec::new() };
    let (path, offset) = place.unwrap();
    complete(&unit, &path, offset).into_iter().map(|(p, _)| p.name).collect()
}

/// The same in the body of a function, after some declarations.
fn inside(statements: &str) -> Vec<String> {
    let text = format!(
        "enum Color {{ red, green }}\n\
         struct Point {{ i32 x; i32 y; i32 sum(in Point* p) {{ return p.x; }} Point zero() {{ return Point {{ x = 0, y = 0 }}; }} }}\n\
         void draw(Color c, u32 times) {{ }}\n\
         never main() {{\n    Point point = Point.zero();\n    u8[4] bytes = [0; 4];\n    Color color = Color.red;\n    {statements}\n    loop {{ }}\n}}\n"
    );
    at(&[("main", &text)])
}

fn has(found: &[String], names: &[&str]) {
    names.iter().for_each(|n| assert!(found.iter().any(|f| f == n), "{n} is not in {found:?}"));
}

/// Removes a name where it is used: it is always proposed. With what follows it
/// on its line, nearly always: the end of a block can be there. One use in some;
/// `JACKC_EVERY=1` takes all.
#[test]
fn programs() {
    let every: usize = std::env::var("JACKC_EVERY").map_or(40, |e| e.parse().unwrap());
    let dirs = ["examples", "examples/guide", "tests/programs", "tests/qemu"];
    let entries = dirs.iter().flat_map(|dir| std::fs::read_dir(root().join(dir)).unwrap().flatten());
    let dirs: Vec<PathBuf> = entries.map(|e| e.path()).filter(|p| p.join("main.jack").is_file()).collect();
    let (work, results) = (Mutex::new(dirs), Mutex::new((0, 0, Vec::new())));
    std::thread::scope(|scope| {
        for _ in 0..std::thread::available_parallelism().map_or(4, |n| n.get()) {
            let work = || {
                loop {
                    let Some(dir) = work.lock().unwrap().pop() else { return };
                    let (seen, cut, missing) = uses(&dir, every);
                    let mut all = results.lock().unwrap();
                    all.0 += seen;
                    all.1 += cut;
                    all.2.extend(missing);
                }
            };
            std::thread::Builder::new().stack_size(jackc::STACK).spawn_scoped(scope, work).unwrap();
        }
    });
    let (seen, cut, mut missing) = results.into_inner().unwrap();
    missing.sort();
    let (unfinished, missing): (Vec<String>, Vec<String>) = missing.into_iter().partition(|m| m.contains(CUT));
    println!("{seen} names removed; {} of {cut} not proposed without the rest of the line", unfinished.len());
    unfinished.iter().chain(&missing).for_each(|m| println!("{m}"));
    assert!(seen > 100);
    assert!(missing.is_empty(), "{missing:?}");
    assert!(unfinished.len() * 20 < cut, "{unfinished:?}");
}

const CUT: &str = ", without the rest of the line";

fn uses(dir: &Path, every: usize) -> (usize, usize, Vec<String>) {
    let mut unit = unit(dir);
    let names = unit.read().0.unwrap();
    let (mut seen, mut done, mut cut, mut missing) = (dir.as_os_str().len(), 0, 0, Vec::new());
    for file in names.files.iter().filter(|f| Path::new(&f.path).starts_with(dir)) {
        for ((start, end), targets) in &file.uses {
            let itself = targets.iter().any(|t| t.span.start == *start && names.files[t.file].path == file.path);
            let name = &file.text[*start..*end];
            if itself || name.contains(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
                continue;
            }
            seen += 1;
            if !seen.is_multiple_of(every) {
                continue;
            }
            done += 1;
            let line = file.text[*end..].find('\n').map_or(file.text.len(), |i| end + i);
            for rest in [*end, line] {
                if rest == line {
                    cut += 1;
                }
                let text = format!("{}{}", &file.text[..*start], &file.text[rest..]);
                let index = unit.files.iter().position(|f| f.path == file.path).unwrap();
                let whole = std::mem::replace(&mut unit.files[index].text, text);
                let found = complete(&unit, &file.path, *start);
                unit.files[index].text = whole;
                if !found.iter().any(|(p, _)| p.name == name) {
                    let number = file.text[..*start].matches('\n').count() + 1;
                    let how = if rest == *end { "" } else { CUT };
                    let first = file.text[..*start].rfind('\n').map_or(0, |i| i + 1);
                    let (path, before) = (dir.file_name().unwrap().to_string_lossy(), &file.text[first..*start]);
                    let shown = format!("{}|{}", before.trim_start(), &file.text[*end..line]);
                    missing.push(format!("{path}:{number}: {name} in `{shown}`{how} ({} proposed)", found.len()));
                }
            }
        }
    }
    (done, cut, missing)
}

#[test]
fn members() {
    assert_eq!(inside("point.|"), ["sum", "x", "y"]);
    assert_eq!(inside("point.x|;"), ["sum", "x", "y"]);
    assert_eq!(inside("i32 a = point.|"), ["sum", "x", "y"]);
    assert_eq!(inside("if (point.|"), ["sum", "x", "y"]);
    assert_eq!(inside("draw(Color.|"), ["green", "red"]);
    assert_eq!(inside("draw(Color.|);"), ["green", "red"]);
    has(&inside("Point.|"), &["zero", "sum"]);
    has(&inside("usize n = bytes.|"), &["length"]);
    has(&inside("usize n = @Point.|"), &["size", "alignment", "fields", "name"]);
    has(&inside("std.|"), &["math", "atomic", "io"]);
    has(&inside("std.io.|"), &["stdout"]);
    assert_eq!(inside("std.io.stdout.|"), ["print"]);
    has(&inside("std.io.stdout.print(f\"{point.|}\");"), &["x", "y"]);
}

#[test]
fn names() {
    let found = inside("|");
    has(&found, &["point", "color", "draw", "Point", "u32", "std", "assert", "return", "while", "Optional"]);
    assert!(!found.iter().any(|n| n == "struct" || n == "later"), "{found:?}");
    has(&inside("u32 a = |"), &["point", "true", "match"]);
    // Where the type is known, its members first.
    has(&inside("draw(|"), &["Color.red", "color"]);
    has(&inside("match (color) { | }"), &["Color.red", "Color.green"]);
    assert_eq!(inside("point = Point { x = 1, | };"), ["y"]);
    assert_eq!(inside("point = Point { | }"), ["x", "y"]);
    has(&at(&[("main", "never main() { loop { } }\nstruct S { u| }\n")]), &["u32", "S"]);
    has(&at(&[("main", "never main() { loop { } }\nvoid f(u|) { }\n")]), &["u32"]);
    has(&at(&[("main", "|\nnever main() { loop { } }\n")]), &["import", "struct", "u32"]);
}

/// Trying a name can lead back to the place where it is tried.
#[test]
fn around_itself() {
    let after = "\nnever main() { loop { } }\n";
    has(&at(&[("main", &format!("u32 a = |;\nu32 b = a;{after}"))]), &["b"]);
    has(&at(&[("main", &format!("comptime u32 a = |;\ncomptime u32 b = a;{after}"))]), &["b"]);
    has(&at(&[("main", &format!("struct A {{ |[2] b; }}\nstruct B {{ A a; }}{after}"))]), &["B"]);
    has(&at(&[("main", &format!("type A = |;\ntype B = A;{after}"))]), &["B"]);
    let types = "comptime for (| i, type T : [u8, u16]) {\n    u32 size(T x) { return 1; }\n}";
    has(&at(&[("main", &format!("{types}{after}"))]), &["usize", "size"]);
}

#[test]
fn labels() {
    let loops = |last: &str| format!("rows: for (u8 r : bytes) {{ cells: loop {{ {last} }} }}");
    assert_eq!(inside(&loops("break |")), ["cells", "rows"]);
    assert_eq!(inside(&loops("continue r|;")), ["cells", "rows"]);
    let none: [String; 0] = [];
    assert_eq!(inside("done: loop { break; } loop { break |; }"), none);
}

#[test]
fn nothing() {
    let none: [String; 0] = [];
    for text in ["u32 a|", "// point.|", "str s = \"point.|\";", "u32 a = 1|", "for (u32 i|"] {
        assert_eq!(inside(text), none, "{text}");
    }
    assert_eq!(at(&[("main", "never main() { loop { } }\nvoid f|\n")]), none);
}

#[test]
fn modules() {
    let led = "public void on() { }\nvoid secret() { }\npublic struct Led { private u32 pin; u32 level; }\n";
    let main = |text: &str| at(&[("drivers.led", led), ("main", &format!("{text}\nnever main() {{ loop {{ }} }}\n"))]);
    assert_eq!(main("import drivers.|;"), ["led"]);
    assert_eq!(main("import drivers.|"), ["led"]);
    has(&main("import |"), &["drivers", "std"]);
    // What is private is not proposed.
    assert_eq!(main("import drivers.led;\nvoid f() { led.| }"), ["Led", "on"]);
    assert_eq!(main("import drivers.led;\nvoid f(in led.Led* l) { l.| }"), ["level"]);
}
