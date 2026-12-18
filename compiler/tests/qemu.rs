//! Programs built for the Cortex-A72 and run on QEMU's virt machine
//! (milestone 6). Each directory of tests/qemu is a program, with the
//! output its UART prints in expected.txt; the chip support library
//! tests/qemu/qemu_virt.jack, and its C part, are added to each. Without
//! ld.lld or QEMU, the generated C is only compiled.

use std::path::Path;
use std::process::Command;

use jackc::build::{build_a72, run_qemu, sources};
use jackc::sema::SourceFile;

/// The chip support library every program uses.
fn library() -> Vec<SourceFile> {
    let path = qemu_dir().join("qemu_virt.jack");
    let text = std::fs::read_to_string(&path).unwrap();
    vec![SourceFile { name: "qemu_virt".into(), path: path.display().to_string(), text }]
}

fn available(tool: &str) -> bool {
    Command::new(tool).arg("--version").output().is_ok_and(|o| o.status.success())
}

fn qemu_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/qemu")
}

/// Compiles the generated C for the A72, without linking.
fn compile_only(dir: &Path) -> Result<(), String> {
    let mut files = sources(dir).map_err(|e| e.join("\n"))?;
    files.extend(library());
    let generated = jackc::build::files_to_c(files, jackc::sema::ty::A72).map_err(|e| e.join("\n"))?;
    let c = std::env::temp_dir().join(format!("jackc-qemu-{}.c", std::process::id()));
    std::fs::write(&c, generated.c).map_err(|e| e.to_string())?;
    let output = Command::new("clang")
        .args(["--target=aarch64-none-elf", "-mcpu=cortex-a72", "-std=gnu11", "-O2", "-ffreestanding"])
        .args(["-fno-builtin", "-mstrict-align", "-Wall", "-Wextra", "-Werror", "-c", "-o", "/dev/null"])
        .arg(&c)
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    Ok(())
}

fn run(dir: &Path) -> Result<(), String> {
    let elf = build_a72(dir, library(), &[qemu_dir().join("qemu_virt.c")]).map_err(|e| e.join("\n"))?;
    let run = run_qemu(&elf, 10).map_err(|e| e.join("\n"))?;
    let expected = std::fs::read_to_string(dir.join("expected.txt")).unwrap_or_default();
    let output = String::from_utf8_lossy(&run.stdout);
    if output != expected || run.status != 0 {
        return Err(format!("expected:\n{expected}\ngot (status {}):\n{output}", run.status));
    }
    Ok(())
}

#[test]
fn qemu_programs() {
    if !available("clang") {
        eprintln!("clang is not installed: the QEMU programs are not built");
        return;
    }
    let full = available("ld.lld") && available("qemu-system-aarch64");
    if !full {
        eprintln!("ld.lld or qemu-system-aarch64 is missing: the QEMU programs are compiled, not run");
    }
    let mut dirs: Vec<_> =
        std::fs::read_dir(qemu_dir()).unwrap().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    let failures: Vec<String> = dirs
        .iter()
        .filter_map(|dir| {
            let result = if full { run(dir) } else { compile_only(dir) };
            result.err().map(|e| format!("{}:\n{e}", dir.file_name().unwrap().to_string_lossy()))
        })
        .collect();
    assert!(failures.is_empty(), "\n{}\n", failures.join("\n\n"));
}
