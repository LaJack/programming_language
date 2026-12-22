//! What the generated C must say, where running a program cannot show it.

use jackc::build::files_to_c;
use jackc::sema::{SourceFile, ty};

fn generated(modules: &[(&str, &str)]) -> String {
    let files: Vec<SourceFile> = modules
        .iter()
        .map(|(name, text)| SourceFile {
            name: name.to_string(),
            path: format!("{}.jack", name.replace('.', "/")),
            text: text.to_string(),
        })
        .collect();
    files_to_c(&files, ty::HOST).map_err(|e| e.join("\n")).unwrap().c
}

/// The body of a function of the generated C.
fn body<'a>(c: &'a str, name: &str) -> &'a str {
    let start = c.rfind(&format!("{name}(")).unwrap_or_else(|| panic!("no {name} in\n{c}"));
    let end = c[start..].find("\n}").map_or(c.len(), |i| start + i);
    &c[start..end]
}

/// Every read of a register is one access, which clang cannot leave out:
/// in a loop over an array of them, and in a copy of several.
#[test]
fn registers_are_read_as_written() {
    let c = generated(&[(
        "main",
        "struct R { b32[2] d; b32 e; }
         void each(in volatile R* r) { mut bool wait = true; while (wait) { for (b32 x : r.d) { wait = x == 0x0; } } }
         void view(in volatile b32[] d) { mut bool wait = true; while (wait) { for (b32 x : d) { wait = x == 0x0; } } }
         void copy(in volatile R* r) { mut bool wait = true; while (wait) { R x = *r; wait = x.e == 0x0; } }
         void plain(in R* r) { mut bool wait = true; while (wait) { for (b32 x : r.d) { wait = x == 0x0; } } }
         never main() { R r = R { d = [0x1; 2], e = 0x1 }; plain(&r);
             each(in volatile R*.from(0x1000)); copy(in volatile R*.from(0x1000));
             view(b32[].init(in volatile b32*.from(0x1000), 2)); loop { } }",
    )]);
    for (function, reads) in [("each", 1), ("view", 1), ("copy", 3), ("plain", 0)] {
        let body = body(&c, &format!("j_main${function}"));
        assert_eq!(body.matches("jack_vld(").count(), reads, "{body}");
    }
}

/// No two functions or globals have one name in C.
#[test]
fn names_in_c() {
    let c = generated(&[
        (
            "main",
            "import a.b; import a_b; struct S { u32 v; u32 f(in S* s) { return s.v; } } u32 S_f(u32 x) { return x; }
             mut u32 r = 0; mut str t = \"a\"; mut u32 t_data = 1;
             never main() { S s = S { v = 1 }; t = \"b\"; r = t_data + s.f() + S_f(2) + b.g() + a_b.g(); r = b.n + a_b.n; loop { } }",
        ),
        ("a.b", "public mut u32 n = 0; public u32 g() { return 1; }"),
        ("a_b", "public mut u32 n = 0; public u32 g() { return 2; }"),
    ]);
    for name in ["j_main$S$f(", "j_main$S_f(", "j_a$$b$g(", "j_a_b$g(", "g_a$$b$n", "g_a_b$n", "g_main$t$data "] {
        assert!(c.contains(name), "no {name} in\n{c}");
    }
}
