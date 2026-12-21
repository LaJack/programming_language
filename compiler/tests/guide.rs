//! The getting-started guide (documentation/getting_started.adoc): its
//! programs run and print what it says, and what it quotes from them, or from
//! the compiler, is exact.

use std::path::{Path, PathBuf};
use std::process::Command;

use jackc::build::{build_a72, c_files, errors_of, modules, run_host_files, run_qemu, sources};
use jackc::sema::SourceFile;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn guide() -> String {
    std::fs::read_to_string(root().join("../documentation/getting_started.adoc")).unwrap()
}

fn available(tool: &str) -> bool {
    Command::new(tool).arg("--version").output().is_ok_and(|o| o.status.success())
}

/// The program's files, with those of other directories.
fn with(program: &str, others: &[&str]) -> Vec<SourceFile> {
    let mut files = sources(&root().join("examples/guide").join(program)).unwrap();
    for other in others {
        files.extend(modules(&root().join(other)).unwrap());
    }
    files
}

#[test]
fn programs() {
    let mut programs: Vec<String> = std::fs::read_dir(root().join("examples/guide"))
        .unwrap()
        .map(|e| e.unwrap())
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().into_string().unwrap())
        .collect();
    programs.sort();
    assert_eq!(programs.len(), 5);
    let (clang, qemu) = (available("clang"), available("ld.lld") && available("qemu-system-aarch64"));
    for program in &programs {
        let dir = root().join("examples/guide").join(program);
        let expected = std::fs::read_to_string(dir.join("expected.txt")).unwrap();
        // Interrupts need the target.
        if clang && program != "5_interrupts" {
            let run = run_host_files(&with(program, &["boards/host"]), &c_files(&dir).unwrap()).unwrap();
            assert_eq!(String::from_utf8_lossy(&run.stdout), expected, "{program}");
            assert_eq!(run.status, 0, "{program}");
        }
        if clang && qemu {
            let mut board = modules(&root().join("drivers")).unwrap();
            board.extend(modules(&root().join("boards/qemu_virt")).unwrap());
            let image = build_a72(&dir, board, &[]).unwrap();
            let run = run_qemu(&image.elf, 10).unwrap();
            let output = String::from_utf8_lossy(&run.stdout).replace('\r', "");
            assert_eq!(output, expected, "{program} on QEMU");
        }
    }
}

/// A block with the name of a file above it is a part of that file.
#[test]
fn excerpts() {
    let guide = guide();
    let mut count = 0;
    for part in guide.split("\n.examples/").skip(1) {
        let (file, rest) = part.split_once('\n').unwrap();
        let block = rest.strip_prefix("[source]\n----\n").unwrap_or_else(|| panic!("{file}: no block"));
        let (block, _) = block.split_once("\n----\n").unwrap();
        let text = std::fs::read_to_string(root().join("examples").join(file)).unwrap();
        assert!(text.contains(block), "examples/{file} does not have:\n{block}");
        count += 1;
    }
    assert!(count >= 10, "{count} excerpts only");
}

/// The errors quoted are those of the mistakes the guide suggests.
#[test]
fn mistakes() {
    let guide = guide();
    let board = ["drivers", "boards/qemu_virt"];
    let cases: [(&str, &[&str], &str, &str); 3] = [
        ("2_values", &["boards/host"], "i32.from(raw)", "raw"),
        ("3_errors", &["boards/host"], "try read_sensor(first);", "read_sensor(first);"),
        ("5_interrupts", &board, "critical {", "{"),
    ];
    for (program, others, right, wrong) in cases {
        let mut files = with(program, others);
        let main = files.iter_mut().find(|f| f.name == "main").unwrap();
        assert_eq!(main.text.matches(right).count(), 1, "{program}: {right}");
        main.text = main.text.replace(right, wrong);
        main.path = "main.jack".into();
        let errors = if program == "5_interrupts" {
            jackc::build::files_to_c(&files, jackc::sema::ty::A72).err().unwrap_or_default()
        } else {
            errors_of(&files)
        };
        assert!(!errors.is_empty(), "{program} has no error");
        assert!(guide.contains(&errors[0]), "the guide does not quote:\n{}", errors[0]);
    }
}
