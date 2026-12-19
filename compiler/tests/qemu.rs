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
    let generated = jackc::build::files_to_c(&files, jackc::sema::ty::A72).map_err(|e| e.join("\n"))?;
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
    let image = build_a72(dir, library(), &[qemu_dir().join("qemu_virt.c")]).map_err(|e| e.join("\n"))?;
    let run = run_qemu(&image.elf, 10).map_err(|e| e.join("\n"))?;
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

/// The error of building a program made of one main.jack and a C file;
/// empty when it builds.
fn build_error(main: &str, c: &str) -> String {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("jackc-error-{}-{id}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("main.jack"), main).unwrap();
    std::fs::write(dir.join("extra.c"), c).unwrap();
    let result = build_a72(&dir, library(), &[qemu_dir().join("qemu_virt.c")]);
    std::fs::remove_dir_all(&dir).unwrap();
    result.err().map(|e| e.join("\n")).unwrap_or_default()
}

#[test]
fn stack_bounds() {
    if !(available("clang") && available("ld.lld")) {
        eprintln!("clang or ld.lld is missing: stack bounds are not checked");
        return;
    }
    let map = "import qemu_virt; comptime std.layout.Memory memory = qemu_virt.memory_map;";
    let work = "void work() { mut b8[4096] buffer = undefined; qemu_virt.fill(&buffer[0], 4096); }";
    let main = "never main() { work(); loop { } }";
    assert_eq!(build_error(&format!("{map} {work} assert(@work.stack_size >= 4096); {main}"), ""), "");
    let error = build_error(&format!("{map} {work} assert(@work.stack_size < 4096); {main}"), "");
    assert!(error.contains("main.jack:1: error: the assertion is false"), "{error}");
    // The program's whole stack fits in its region.
    let small = "import qemu_virt; comptime std.layout.Memory memory = std.layout.Memory { regions = [ \
        std.layout.Region { name = \"ram\", origin = 0x4010_0000, size = 1024 * 1024, kind = std.layout.RegionKind.read_write }, \
        std.layout.Region { name = \"small\", origin = 0x4030_0000, size = 4096, kind = std.layout.RegionKind.read_write } ], \
        code = \"ram\", data = \"ram\", stack = \"small\", sections = [] };";
    let error = build_error(&format!("{small} {work} {main}"), "");
    assert!(error.starts_with("small: ") && error.contains("4096 available (code and globals 0, stack "), "{error}");
    // stack(N) is checked when the C file is compiled with the program.
    let deep = "void deep(void) { volatile char a[512]; for (int i = 0; i < 512; i++) a[i] = (char)i; }";
    let call = "never main() { deep(); loop { } }";
    assert_eq!(build_error(&format!("{map} extern stack(1024) void deep(); {call}"), deep), "");
    let error = build_error(&format!("{map} extern stack(64) void deep(); {call}"), deep);
    assert!(error.contains("deep declares stack(64), and takes "), "{error}");
}

/// The computed worst case covers what a run really uses: nested handlers,
/// each printing, over a main that has its own buffer.
#[test]
fn stack_bound_covers_a_run() {
    if !(available("clang") && available("ld.lld") && available("qemu-system-aarch64")) {
        eprintln!("clang, ld.lld or QEMU is missing: the stack is not measured");
        return;
    }
    let dir = std::env::temp_dir().join(format!("jackc-stack-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let main = r#"
import qemu_virt;
comptime std.layout.Memory memory = qemu_virt.memory_map;
comptime qemu_virt.Vectors vectors = qemu_virt.Vectors {
    ..qemu_virt.Vectors.default, virtual_timer = low, physical_timer = high,
};
shared bool low_done = false;
shared bool high_done = false;
void stdout_write(in b8[] bytes) { for (b8 byte : bytes) { qemu_virt.put(byte); } }
void work(u32 x) {
    mut b8[256] buffer = undefined;
    qemu_virt.fill(&buffer[0], 256);
    std.io.stdout.print(f"{x} {buffer[3]}\n");
}
interrupt(1) void low() {
    qemu_virt.virtual_timer_stop();
    qemu_virt.physical_timer_start(10);
    while (!high_done) { }
    work(1);
    low_done = true;
}
interrupt(2) void high() {
    qemu_virt.physical_timer_stop();
    work(2);
    high_done = true;
}
never main() {
    qemu_virt.stack_paint();
    qemu_virt.virtual_timer_start(10);
    while (!low_done) { }
    work(0);
    std.io.stdout.print(f"used {qemu_virt.stack_used()}\n");
    qemu_virt.qemu_power_off();
}
"#;
    std::fs::write(dir.join("main.jack"), main).unwrap();
    let image = build_a72(&dir, library(), &[qemu_dir().join("qemu_virt.c")]).map_err(|e| e.join("\n")).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    let run = run_qemu(&image.elf, 10).map_err(|e| e.join("\n")).unwrap();
    let output = String::from_utf8_lossy(&run.stdout).into_owned();
    let used: u64 = output.lines().find_map(|l| l.strip_prefix("used ")).expect(&output).parse().unwrap();
    println!("used {used} of a bound of {}", image.stack);
    // Two entries of 768 bytes and two buffers were live at once.
    assert!(used > 2 * 768 + 2 * 256, "{output}");
    assert!(used <= image.stack, "used {used}, more than the bound {}", image.stack);
}

/// What the MMU refuses stops the program, with what happened.
#[test]
fn forbidden_accesses() {
    if !(available("clang") && available("ld.lld") && available("qemu-system-aarch64")) {
        eprintln!("clang, ld.lld or QEMU is missing: forbidden accesses are not tried");
        return;
    }
    let cases = [
        ("u8* p = u8*.from(0x4010_0000); *p = 0;", "write to read-only memory 0x40100000, by the code at 0x4010"),
        (
            "comptime b8[4] table = [0x01, 0x02, 0x03, 0x04]; usize i = 1; in b8* q = &table[i]; qemu_virt.poke(usize.from(q));",
            "write to read-only memory 0x4010",
        ),
        (
            "mut b8[8] data = [0x00; 8]; qemu_virt.execute(usize.from(&data[0]));",
            "cannot execute memory, by the code at 0x4",
        ),
        ("qemu_virt.execute(0x0900_0000);", "cannot execute memory, by the code at 0x9000000"),
        (
            "volatile u32* p = volatile u32*.from(0x5000_0000); u32 x = *p;",
            "access to memory that does not answer 0x50000000",
        ),
    ];
    std::thread::scope(|scope| {
        for (i, (code, message)) in cases.iter().enumerate() {
            scope.spawn(move || {
                let dir = std::env::temp_dir().join(format!("jackc-forbidden-{}-{i}", std::process::id()));
                std::fs::create_dir_all(&dir).unwrap();
                let main = format!(
                    "import qemu_virt; comptime std.layout.Memory memory = qemu_virt.memory_map;\n\
                     void stdout_write(in b8[] bytes) {{ for (b8 byte : bytes) {{ qemu_virt.put(byte); }} }}\n\
                     never panic_handler(in PanicInfo* info) {{ std.io.stdout.print(info.message); qemu_virt.qemu_power_off(); }}\n\
                     never main() {{ {code} std.io.stdout.print(\"not stopped\"); qemu_virt.qemu_power_off(); }}"
                );
                std::fs::write(dir.join("main.jack"), main).unwrap();
                let image = build_a72(&dir, library(), &[qemu_dir().join("qemu_virt.c")]);
                std::fs::remove_dir_all(&dir).unwrap();
                let image = image.map_err(|e| e.join("\n")).unwrap();
                let run = run_qemu(&image.elf, 10).map_err(|e| e.join("\n")).unwrap();
                let output = String::from_utf8_lossy(&run.stdout).into_owned();
                assert!(output.starts_with(message), "{code}\nexpected {message:?}, got {output:?}");
            });
        }
    });
}
