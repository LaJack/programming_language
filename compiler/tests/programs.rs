//! Programs compiled to C and run on this computer (milestone 6). Each
//! directory of tests/programs is a program, with the output it prints in
//! expected.txt, and the exit status in status.txt when it is not 0.
//! tests/programs/host.jack, the module `host`, is added to each.

use std::path::Path;

use jackc::build::{c_files, programs_dir, run_host_files, sources};
use jackc::sema::SourceFile;

fn clang_available() -> bool {
    std::process::Command::new("clang").arg("--version").output().is_ok()
}

fn run(dir: &Path) -> Result<(), String> {
    let mut files = sources(dir).map_err(|e| e.join("\n"))?;
    let host = programs_dir().join("host.jack");
    files.push(SourceFile {
        name: "host".into(),
        path: host.display().to_string(),
        text: std::fs::read_to_string(&host).map_err(|e| e.to_string())?,
    });
    let run = run_host_files(&files, &c_files(dir).map_err(|e| e.join("\n"))?).map_err(|e| e.join("\n"))?;
    let expected = std::fs::read_to_string(dir.join("expected.txt")).unwrap_or_default();
    let status: i32 = std::fs::read_to_string(dir.join("status.txt")).map_or(0, |s| s.trim().parse().unwrap_or(0));
    let output = String::from_utf8_lossy(&run.stdout);
    if output != expected || run.status != status {
        return Err(format!("expected (status {status}):\n{expected}\ngot (status {}):\n{output}", run.status));
    }
    Ok(())
}

#[test]
fn programs() {
    if !clang_available() {
        eprintln!("clang is not installed: the programs are not run");
        return;
    }
    let mut dirs: Vec<_> =
        std::fs::read_dir(programs_dir()).unwrap().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    assert!(!dirs.is_empty());
    let failures: Vec<String> = dirs
        .iter()
        .filter_map(|dir| run(dir).err().map(|e| format!("{}:\n{e}", dir.file_name().unwrap().to_string_lossy())))
        .collect();
    assert!(failures.is_empty(), "\n{}\n", failures.join("\n\n"));
}
