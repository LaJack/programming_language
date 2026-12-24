//! What an editor asks about a program: what each name refers to, and what is
//! shown about it.

use std::path::{Path, PathBuf};

use jackc::build::sources;
use jackc::examples;
use jackc::lexer::lex;
use jackc::names::{Names, Symbol, Target, outline};
use jackc::project::Flags;
use jackc::sema::examine;
use jackc::source::Source;
use jackc::token::Tok;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn program(dir: &Path) -> Names {
    let flags = Flags::near(dir).unwrap().unwrap_or_default();
    let mut files = sources(dir).unwrap();
    files.extend(flags.modules().unwrap());
    let (errors, names) = examine(&files, &flags.setup);
    assert!(errors.is_empty(), "{errors:?}");
    names.unwrap()
}

fn programs() -> Vec<PathBuf> {
    let dirs = ["examples", "examples/guide", "tests/programs", "tests/qemu"];
    let entries = dirs.iter().flat_map(|dir| std::fs::read_dir(root().join(dir)).unwrap().flatten());
    entries.map(|e| e.path()).filter(|p| p.join("main.jack").is_file()).collect()
}

fn text_at(names: &Names, target: Target) -> &str {
    &names.files[target.file].text[target.span.start..target.span.end]
}

/// The names whose declaration has another: `x.@("name")` aside, those that
/// an import gives, and the short names of the built-in types.
fn misled(names: &Names) -> Vec<String> {
    let mut out = Vec::new();
    for file in &names.files {
        for ((start, end), targets) in &file.uses {
            let used = &file.text[*start..*end];
            for target in targets.iter().filter(|t| t.span.start < t.span.end) {
                let declared = text_at(names, *target);
                let builtin =
                    matches!(declared, "uint" | "int" | "bits" | "float") && (used.len() <= 3 || used == "usize");
                if used != declared && !builtin && used.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                    out.push(format!("{}: {used} is {declared}", file.path));
                }
            }
        }
    }
    out
}

/// Every name of the programs leads to its declaration, but for what has none.
#[test]
fn every_name() {
    // Provided by the language, or by the compiler under `std`.
    let provided = "std io stdout print arch aarch64 target reflect Arch Field host assert panic init length pointer \
                    int long size_t has_option options config fields parameters type size stack_size name offset width \
                    stack align region byte_order big little calls keeps interrupt padded unmaskable build \
                    features member members value returns alignment variants";
    let provided: Vec<&str> = provided.split_whitespace().collect();
    let mut unknown = Vec::new();
    let mut known = 0;
    for dir in programs() {
        let names = program(&dir);
        assert_eq!(misled(&names), [""; 0], "{}", dir.display());
        // Its `comptime if` leave out what is not in the program.
        if dir.ends_with("conditional") {
            continue;
        }
        for (i, file) in names.files.iter().enumerate().filter(|(_, f)| f.path.starts_with('/')) {
            for token in lex(&file.text, 0, file.text.len(), &mut Vec::new()) {
                let Tok::Ident(name) = &token.tok else { continue };
                let line = &file.text[..token.span.start];
                let line = &line[line.rfind('\n').map_or(0, |i| i + 1)..];
                if names.at(i, token.span.start).is_some() {
                    known += 1;
                } else if !provided.contains(&name.as_str())
                    && !line.ends_with("arch.")
                    && !line.ends_with("aarch64.")
                    && !line.contains("@")
                {
                    unknown.push(format!("{}: {line}{name}", file.path));
                }
            }
        }
    }
    unknown.sort();
    unknown.dedup();
    assert!(unknown.is_empty(), "{}", unknown.join("\n"));
    assert!(known > 10_000, "{known}");
}

/// The examples of the reference, and every file's outline: nothing is
/// misled, and nothing stops the compiler.
#[test]
fn every_example() {
    let dir = root().join("../documentation/language_references");
    let mut found = 0;
    for path in examples::collect(&dir) {
        let report = examples::check_path(&dir, &path).unwrap();
        assert_eq!(misled(&report.names), [""; 0], "{}", path.display());
        let own = report.names.files.last().unwrap();
        for ((start, end), targets) in &own.uses {
            // Where the declarations themselves are, in the example.
            for target in targets.iter().filter(|t| (t.span.start, t.span.end) == (*start, *end)) {
                assert!(!report.names.describe(*target).is_empty(), "{}", path.display());
            }
        }
        fn inside(s: &Symbol) -> bool {
            s.span.start <= s.at.start && s.at.end <= s.span.end && s.children.iter().all(inside)
        }
        let outline = outline(&report.source, true);
        assert!(outline.iter().all(inside), "{}: {outline:?}", path.display());
        found += outline.len();
    }
    assert!(found > 500, "{found}");
}

/// What is shown at the `|` of a snippet; each declaration apart.
fn shown(text: &str) -> String {
    let at = text.find('|').unwrap();
    let source = Source::new("example.jack", text.replacen('|', "", 1));
    let names = examples::check(source).names;
    let file = names.files.iter().position(|f| f.path == "example.jack").unwrap();
    if names.at(file, at).is_none() {
        return "nothing".into();
    }
    names.about(file, at).join("\n---\n").replace("```jack", "```")
}

#[test]
fn descriptions() {
    // A local, a parameter, a function with its comment and its errors.
    assert_eq!(shown("mut u32 count = 0;  // so far\n|count += 1;"), "```\nmut u32 count = 0\n```\n\nso far");
    let function = "errors E { a, b }\n// Reads it.\n//\n// Twice.\nu32 read(in u8[] from, u32 at) fails E.a, E.b {\n    return |at;\n}\n";
    assert_eq!(shown(function), "```\nu32 at\n```");
    assert_eq!(
        shown(&(function.replace('|', "") + "u32 x = |read([1], 2) catch 0;")),
        "`main`\n\n```\nu32 read(in u8[] from, u32 at) fails E.a, E.b\n```\n\nReads it.  \n  \nTwice."
    );
    // The errors that are left.
    assert_eq!(
        shown(&(function.replace('|', "") + "u32 x = read([1], 2) catch (e) { fail |e; };")),
        "```\ne\n```\n\nOne of: E.a, E.b"
    );
    // A type, its size, and where a field is.
    let pair =
        "struct Pair {\n    u32 kind;\n    // How many\n    u32 count;\n}\nPair p = Pair { kind = 1, count = 2 };\n";
    let size = "Pair";
    assert_eq!(
        shown(&pair.replace("Pair p", "|Pair p")),
        format!(
            "`main`\n\n```\nstruct {size} {{\n    u32 kind;\n    // How many\n    u32 count;\n}}\n```\n\n8 bytes, aligned to 4"
        )
    );
    let field = "`main.Pair`\n\n```\nu32 count\n```\n\nAt byte 0x4: 4 bytes\n\nHow many";
    assert_eq!(shown(&format!("{pair}u32 n = p.co|unt;")), field);
    assert_eq!(shown(&pair.replace(", count", ", cou|nt")), field);
    // Bits, as datasheets number them: in a register, and in a byte.
    let flags = "struct Flags : b32 {\n    b24;\n    b2 mode;\n    bool full;\n    b5;\n}\nFlags f = undefined;\n";
    assert!(shown(&format!("{flags}bool b = f.fu|ll;")).ends_with("Bit 5"));
    assert!(shown(&format!("{flags}b2 b = f.mo|de;")).ends_with("Bits 6 to 7"));
    let command = "struct Command {\n    u8 kind;\n    b1 start;\n    b7 config;\n}\nCommand c = undefined;\n";
    assert!(shown(&format!("{command}b1 b = c.st|art;")).ends_with("At byte 0x1, bit 7"));
    assert!(shown(&format!("{command}b7 b = c.con|fig;")).ends_with("At byte 0x1, bits 0 to 6"));
    // A comptime value, and its use before the end of the name.
    assert_eq!(shown("comptime u32 size = 4 * 1024;\nu32 x = siz|e;"), "```\ncomptime u32 size = 4 * 1024\n```");
    // A comptime parameter, and a member of an enum.
    assert_eq!(shown("T twice(comptime type T, T x) { return |T.from(x); }"), "```\ncomptime type T\n```");
    assert_eq!(shown("enum Mode { off, on = 3, }\nMode m = Mode.o|n;"), "`main.Mode`\n\n```\non = 3\n```");
    // One of several functions, chosen by the argument.
    let several = "u8 half(u8 x) { return x / 2; }\nu32 half(u32 x) { return x / 2; }\n";
    assert_eq!(shown(&format!("{several}u32 a = 4;\nu32 b = ha|lf(a);")), "`main`\n\n```\nu32 half(u32 x)\n```");
    // The library, which declares u32 as uint(32).
    assert!(
        shown("|u32 x = 1;").starts_with("`std.types`\n\n```\npublic builtin struct uint(comptime usize N) { ... }")
    );
    let from = shown("i32 y = 1;\nu32 x = u32.fr|om(y) catch 0;");
    assert!(from.contains("from(T x) fails ConversionError") && !from.contains("---"), "{from}");
    assert_eq!(shown("|undeclared();"), "nothing");
}

#[test]
fn labels() {
    let loops = "u32[3] list = [1, 2, 3];\n// Each row\nouter: for (u32 x : list) {\n    loop { break out|er; }\n}\n";
    let header = "```\nouter: for (u32 x : list)\n```\n\nEach row";
    assert_eq!(shown(loops), header);
    assert_eq!(shown(&loops.replace('|', "").replace("outer: ", "ou|ter: ")), header);
}

/// What nothing declares.
#[test]
fn provided() {
    let code = |text: &str| shown(text).split("```").nth(1).unwrap_or("").trim().to_string();
    assert_eq!(code("pan|ic(\"no\");"), "never panic(str message)");
    assert_eq!(code("assert|(true);"), "void assert(bool condition)");
    assert_eq!(code("std.io.stdout.pri|nt(\"a\");"), "void print(str text)");
    let module = shown("std.i|o.stdout.print(\"a\");");
    assert!(module.starts_with("module `std.io`"), "{module}");
    assert!(shown("st|d.io.stdout.print(\"a\");").starts_with("module `std`"));
    assert_eq!(code("u8[4] a = [0; 4];\nusize n = a.len|gth;"), "u32 length = 4");
    assert_eq!(code("void f(in u8[] a) { usize n = a.len|gth; }"), "u32 length");
    assert_eq!(code("void f(in u8[] a) { in u8* p = a.point|er; }"), "in u8* pointer");
    assert_eq!(code("void f(in u8[] a) { bool same = a.equ|als(a); }"), "bool equals(in u8[] other)");
    assert_eq!(code("string(9) s = string(9).form|at(f\"{1}\");"), "public builtin string format(str text)");
    assert_eq!(code("comptime usize n = @u32.si|ze;"), "u32 size = 4");
    assert_eq!(code("comptime str n = @u32.na|me;"), "str name = \"uint(32)\"");
    assert_eq!(code("std.arch.wait_for|_interrupt();"), "void wait_for_interrupt()");
    assert_eq!(code("comptime bool c = @build.che|cked;"), "bool checked = true");
    assert_eq!(code("comptime bool c = @target.has_|float(8, 23);"), "bool has_float(usize exponent, usize mantissa)");
    assert!(shown("comptime bool c = @bui|ld.checked;").contains("how the program is built"));
    assert_eq!(
        code("enum Mode : b1 { off = 0, on = 1 }\nb1 raw = 0;\nMode m = Mode.fr|om(raw);"),
        "Mode from(b1 bits)"
    );
    // Another value for each type: none is shown.
    let sizes = "comptime for (type T : [u8, u16]) { u32 n = @T.si|ze; }";
    assert_eq!(code(sizes), "u32 size");
    // What the program declares comes first.
    assert_eq!(code("struct Line { u32 length; }\nLine l = Line { length = 1 };\nu32 n = l.len|gth;"), "u32 length");
}

/// Everything that the compiler provides to the programs says what it is.
#[test]
fn every_provided_name() {
    let mut silent = Vec::new();
    let mut said = 0;
    for dir in programs() {
        let names = program(&dir);
        for (i, file) in names.files.iter().enumerate().filter(|(_, f)| f.path.starts_with('/')) {
            for ((start, end), _) in file.uses.iter().filter(|(_, targets)| targets.is_empty()) {
                if names.about(i, *start).is_empty() {
                    silent.push(format!("{} in {}", &file.text[*start..*end], dir.display()));
                } else {
                    said += 1;
                }
            }
        }
    }
    silent.sort();
    silent.dedup();
    assert!(silent.is_empty(), "{}", silent.join("\n"));
    assert!(said > 500, "{said}");
}
