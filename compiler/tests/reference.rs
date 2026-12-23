//! The reference's examples as programs: declarations at module level, the
//! rest in a function, and the lines marked as errors left out.
//! tests/reference.txt has what they use without declaring it. Each is built
//! for the A72, not run: the compiler must have all that the reference shows.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use jackc::ast::{Annotation, DeclKind, Stmt, StmtKind};
use jackc::build::build_image;
use jackc::examples::{collect, is_module_marker, module_ranges};
use jackc::parser::{Mode, parse};
use jackc::sema::ty::Build;
use jackc::sema::{SourceFile, decl_name};
use jackc::source::Source;

/// An example without what is wrong on purpose, and without `...`.
fn without_errors(text: &str) -> String {
    let mut diags = Vec::new();
    let ast = parse(text, 0, text.len(), Mode::Snippet, &mut diags);
    let mut out = String::new();
    for item in &ast.items {
        // Its last line, to the end, for the comment.
        let start = text[..item.span.start].rfind('\n').map_or(0, |i| i + 1);
        let end = text[item.span.end..].find('\n').map_or(text.len(), |i| item.span.end + i);
        let lines: Vec<&str> = text[start..end].lines().collect();
        let marked = |line: &&str| line.contains("// error");
        // The item itself is wrong, and not a line inside it.
        if lines.first().is_some_and(marked) || lines.last().is_some_and(marked) {
            continue;
        }
        for line in lines.into_iter().filter(|l| !marked(l)) {
            out += line.split("//").next().filter(|_| !line.contains('"')).unwrap_or(line);
            out.push('\n');
        }
    }
    out.replace("= ...;", "= undefined;").replace("{ ... }", "{ panic(\"left out\"); }")
}

fn word_in(text: &str, name: &str) -> bool {
    let part = |c: char| c.is_ascii_alphanumeric() || c == '_';
    text.match_indices(name).any(|(at, _)| !text[..at].ends_with(part) && !text[at + name.len()..].starts_with(part))
}

/// What tests/reference.txt adds to an example.
#[derive(Default)]
struct Added {
    /// What the text says, and what it becomes: `s OLD ==> NEW`.
    changes: Vec<(String, String)>,
    /// Lines left out, from one to another: `cut FIRST ... LAST`.
    cuts: Vec<(String, String)>,
    /// Declarations left out: `- name`.
    dropped: Vec<String>,
    module: String,
    body: String,
    modules: Vec<(String, String)>,
}

fn added(name: &str) -> Added {
    let mut out = Added::default();
    let all = include_str!("reference.txt");
    let Some(part) = all.split("\n=== ").skip(1).find(|p| p.lines().next() == Some(name)) else { return out };
    let mut to = 0;
    for line in part.lines().skip(1) {
        match line.strip_prefix("--- ") {
            Some(module) => {
                out.modules.push((module.to_string(), String::new()));
                to = 2;
            }
            None if line == "+++" => to = 1,
            None if line.starts_with("- ") => out.dropped.push(line[2..].to_string()),
            None if line.starts_with("cut ") => {
                let (first, last) = line[4..].split_once(" ... ").expect(line);
                out.cuts.push((first.to_string(), last.to_string()));
            }
            None if line.starts_with("s ") => {
                let (old, new) = line[2..].split_once(" ==> ").expect(line);
                out.changes.push((old.to_string(), new.to_string()));
            }
            None => {
                let text = match to {
                    0 => &mut out.module,
                    1 => &mut out.body,
                    _ => &mut out.modules.last_mut().unwrap().1,
                };
                *text += &format!("{line}\n");
            }
        }
    }
    out
}

/// The program an example makes. `fails`: its statements can fail.
fn program(text: &str, added: &Added, fails: bool) -> Result<String, String> {
    let mut text = text.to_string();
    for (first, last) in &added.cuts {
        let start = text.find(first.as_str()).unwrap_or_else(|| panic!("no {first}"));
        let start = text[..start].rfind('\n').map_or(0, |i| i + 1);
        let end = start + text[start..].find(last.as_str()).unwrap_or_else(|| panic!("no {last}"));
        let end = text[end..].find('\n').map_or(text.len(), |i| end + i);
        text.replace_range(start..end, "");
    }
    let mut text = without_errors(&text);
    for (old, new) in &added.changes {
        text = text.replace(old, new);
    }
    let mut diags = Vec::new();
    let ast = parse(&text, 0, text.len(), Mode::Snippet, &mut diags);
    if let Some(diag) = diags.first() {
        return Err(diag.render(&Source::new("main.jack", text.clone())));
    }
    let dropped = |item: &&Stmt| match &item.kind {
        StmtKind::Decl(d) => !decl_name(d).is_some_and(|n| added.dropped.contains(&n.name)),
        _ => true,
    };
    let (mut module, mut body) = (added.module.clone(), added.body.clone());
    let declared = |kind: &StmtKind| matches!(kind, StmtKind::Decl(d) if !matches!(d.kind, DeclKind::Var { .. }));
    let functions: String = ast
        .items
        .iter()
        .filter(dropped)
        .filter(|i| declared(&i.kind))
        .map(|i| &text[i.span.start..i.span.end])
        .collect();
    let functions = format!("{functions}{}", added.module);
    // Variables that functions use, and what those use, are the module's.
    let mut globals: Vec<String> = Vec::new();
    let mut used = functions;
    loop {
        let found = ast.items.iter().filter(dropped).find_map(|item| match &item.kind {
            StmtKind::Decl(d) => match &d.kind {
                DeclKind::Var { name, .. } if !globals.contains(&name.name) && word_in(&used, &name.name) => {
                    Some((name.name.clone(), &text[item.span.start..item.span.end]))
                }
                _ => None,
            },
            _ => None,
        });
        let Some((name, code)) = found else { break };
        globals.push(name);
        used += code;
    }
    let mut hooks = Vec::new();
    let mut handlers = Vec::new();
    for item in ast.items.iter().filter(dropped) {
        let code = &text[item.span.start..item.span.end];
        let global = match &item.kind {
            StmtKind::Decl(d) => match &d.kind {
                DeclKind::Var { name, .. } => {
                    let q = &d.qualifiers;
                    hooks.push(name.name.clone());
                    let hook = matches!(name.name.as_str(), "memory" | "vectors");
                    hook || q.shared || q.external.is_some() || q.public || globals.contains(&name.name)
                }
                DeclKind::Function { name, .. } => {
                    hooks.push(name.name.clone());
                    if d.qualifiers.annotations.iter().any(|(a, _)| matches!(a, Annotation::Interrupt(_))) {
                        handlers.push(name.name.clone());
                    }
                    true
                }
                _ => true,
            },
            _ => false,
        };
        *(if global { &mut module } else { &mut body }) += &format!("{code}\n");
    }
    // Code left out: the function never returns.
    let module = module.replace("    ...\n", "    panic(\"left out\");\n");
    let has = |hook: &str| hooks.iter().any(|h| h == hook);
    let mut out = module;
    if !out.contains("import qemu_virt;") {
        out = format!("import qemu_virt;\n{out}");
    }
    if !has("memory") {
        out = format!("comptime std.layout.Memory memory = qemu_virt.memory_map;\n{out}");
    }
    if !handlers.is_empty() && !has("vectors") {
        let lines: Vec<String> = ["virtual_timer", "physical_timer", "uart0"]
            .iter()
            .zip(&handlers)
            .map(|(line, handler)| format!("{line} = {handler}"))
            .collect();
        let lines = lines.join(", ");
        out += &format!(
            "comptime qemu_virt.Vectors vectors = qemu_virt.Vectors {{ ..qemu_virt.Vectors.default, {lines} }};\n"
        );
    }
    if !has("stdout_write") {
        out += "void stdout_write(in b8[] bytes) { for (b8 byte : bytes) { qemu_virt.put(byte); } }\n";
    }
    if !has("main") {
        out += &match fails {
            true => format!(
                "void example() fails {{\n{body}}}\nnever main() {{ example() catch panic(\"failed\"); loop {{ }} }}\n"
            ),
            false => format!("void example() {{\n{body}}}\nnever main() {{ example(); loop {{ }} }}\n"),
        };
    }
    Ok(out)
}

#[test]
fn examples_are_built() {
    if std::process::Command::new("clang").arg("--version").output().is_err() {
        eprintln!("clang is not installed: the examples are not built");
        return;
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let files: Vec<PathBuf> = collect(&root.join("../documentation/language_references"));
    let (next, results) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                jackc::with_stack(|| {
                    while let Some(path) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let name = path.strip_prefix(root.join("../documentation/language_references")).unwrap();
                        let name = name.display().to_string();
                        // It waits for a step of version 3.
                        let waits = |line: &str| line.split_once(' ').is_some_and(|(_, path)| path == name);
                        if include_str!("v3.txt").lines().any(waits) {
                            continue;
                        }
                        let result = build(&name, &std::fs::read_to_string(path).unwrap());
                        results.lock().unwrap().push((name, result));
                    }
                });
            });
        }
    });
    let mut results = results.into_inner().unwrap();
    results.sort();
    let built = results.iter().filter(|(_, r)| r.is_ok()).count();
    let mut wrong = Vec::new();
    for (name, result) in &results {
        if let Err(error) = result
            && !ELSEWHERE.contains(&name.as_str())
        {
            wrong.push(format!("{name}: {error}"));
        }
    }
    println!("{built} of {} examples are built", results.len());
    assert!(wrong.is_empty(), "\n{}\n", wrong.join("\n"));
}

/// Examples for a target that the compiler does not have: the vector table of
/// a Cortex-M.
const ELSEWHERE: [&str; 1] = ["layout/vectors.jack"];

/// Builds each program of an example.
fn build(name: &str, text: &str) -> Result<(), String> {
    let added = added(name);
    let file =
        |name: &str, text: &str| SourceFile { name: name.into(), path: format!("{name}.jack"), text: text.into() };
    let source = Source::new(name, text);
    let mut programs: Vec<Vec<SourceFile>> = vec![Vec::new()];
    for (start, end) in module_ranges(&source).unwrap_or(vec![(0, text.len())]) {
        let line = source.line_text(source.line_of(start));
        let module = match is_module_marker(line) {
            true => line[3..].split(".jack").next().unwrap().replace('/', "."),
            false => "main".into(),
        };
        if programs.last().unwrap().iter().any(|f| f.name == module) {
            programs.push(Vec::new());
        }
        programs.last_mut().unwrap().push(file(&module, &text[start..end]));
    }
    for modules in programs {
        if modules.iter().any(|m| m.name == "main") {
            build_modules(name, &added, modules)?;
        }
    }
    Ok(())
}

fn build_modules(name: &str, added: &Added, modules: Vec<SourceFile>) -> Result<(), String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let file =
        |name: &str, text: &str| SourceFile { name: name.into(), path: format!("{name}.jack"), text: text.into() };
    let text = &modules.iter().find(|m| m.name == "main").unwrap().text;
    let others = &modules;
    let mut first = None;
    for fails in [false, true] {
        let main = program(text, added, fails)?;
        let dir = std::env::temp_dir().join(format!(
            "jackc-reference-{}-{}-{fails}",
            std::process::id(),
            name.replace(['/', '.'], "_")
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("main.jack"), &main).unwrap();
        let mut modules = vec![file("qemu_virt", include_str!("qemu/qemu_virt.jack"))];
        for module in others.iter().filter(|m| m.name != "main") {
            let mut text = without_errors(&module.text);
            for (old, new) in &added.changes {
                text = text.replace(old, new);
            }
            modules.push(file(&module.name, &text));
        }
        modules.extend(added.modules.iter().map(|(name, text)| file(name, text)));
        let result = build_image(&dir, modules, &[root.join("tests/qemu/qemu_virt.c")], &Build::reference());
        let _ = std::fs::remove_dir_all(&dir);
        match result {
            Ok(_) => return Ok(()),
            Err(errors) => {
                let errors = errors.join("\n").replace(&format!("{}/", dir.display()), "");
                // The C that an example declares is nowhere: all the rest is done.
                if errors.lines().all(|l| l.contains("is defined nowhere")) {
                    return Ok(());
                }
                // The errors of the second way only matter if it is the one.
                if first.as_ref().is_none_or(|e: &String| e.contains("does not declare fails")) {
                    first = Some(errors);
                }
            }
        }
    }
    Err(first.unwrap())
}
