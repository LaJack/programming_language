//! Programs built for the Cortex-A72 and run on QEMU's virt machine
//! (milestone 6). Each directory of tests/qemu is a program, with the
//! output its UART prints in expected.txt; the chip support library
//! tests/qemu/qemu_virt.jack, and its C part, are added to each. Without
//! ld.lld or QEMU, the generated C is only compiled.

use std::path::{Path, PathBuf};
use std::process::Command;

use jackc::build::{Image, QEMU_OUTPUT, Run, build_a72, modules, run_qemu, sources};
use jackc::elf::Image as Elf;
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

/// Runs a program twice: started by QEMU at EL1, then by a firmware at EL2.
fn run(dir: &Path, firmware: &Path) -> Result<(), String> {
    let build = |extra| build_a72(dir, extra, &[qemu_dir().join("qemu_virt.c")]).map_err(|e| e.join("\n"));
    let expected = std::fs::read_to_string(dir.join("expected.txt")).unwrap_or_default();
    let check = |how: &str, expected: &str, run: Run| {
        let output = String::from_utf8_lossy(&run.stdout);
        if output != expected || run.status != 0 {
            return Err(format!("{how}: expected:\n{expected}\ngot (status {}):\n{output}", run.status));
        }
        Ok(())
    };
    let image = build(library())?;
    check("at EL1", &expected, run_qemu(&image.elf, 10).map_err(|e| e.join("\n"))?)?;
    check("after a firmware", &expected, run_after_firmware(&image.elf, firmware))
}

/// Builds tests/firmware, which does what a board's firmware does before it
/// starts a program.
fn firmware(dir: &Path) -> PathBuf {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/firmware/firmware.c");
    let (object, elf) = (dir.join("firmware.o"), dir.join("firmware.elf"));
    let compiled = Command::new("clang")
        .args(["--target=aarch64-none-elf", "-mcpu=cortex-a72", "-O2", "-ffreestanding", "-fno-builtin"])
        .args(["-mstrict-align", "-Wall", "-Wextra", "-Werror", "-c", "-o"])
        .args([&object, &source])
        .status();
    assert!(compiled.unwrap().success());
    let linked = Command::new("ld.lld").args(["-Ttext=0x46000000", "-o"]).args([&elf, &object]).status();
    assert!(linked.unwrap().success());
    elf
}

/// Runs an image after the firmware, on a machine with EL3 and EL2. What
/// startup must zero or write, the firmware fills with garbage.
fn run_after_firmware(elf: &Path, firmware: &Path) -> Run {
    let output = after_firmware(elf, firmware).output().unwrap();
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(errors.is_empty(), "{errors}");
    Run { stdout: output.stdout, status: output.status.code().unwrap_or(-1) }
}

fn after_firmware(elf: &Path, firmware: &Path) -> Command {
    let image = std::fs::read(elf).unwrap();
    let symbol = |name: &str| Elf::new(&image).unwrap().symbol(name).unwrap();
    let (start, end) = (symbol("__bss_start"), symbol("__tables_end"));
    let mut command = Command::new("timeout");
    command
        .args(["10", "qemu-system-aarch64", "-M", "virt,gic-version=3,secure=on,virtualization=on"])
        .args(["-cpu", "cortex-a72", "-m", "128M", "-display", "none", "-monitor", "none"])
        .args(QEMU_OUTPUT)
        .args(["-device", &format!("loader,file={}", elf.display())])
        .args(["-device", &format!("loader,addr=0x45ff0000,data={start:#x},data-len=8")])
        .args(["-device", &format!("loader,addr=0x45ff0008,data={end:#x},data-len=8")])
        .args(["-device", &format!("loader,file={},cpu-num=0", firmware.display())]);
    command
}

/// A directory for a test's files, removed with it.
struct Work(PathBuf);

impl Work {
    fn new(name: &str) -> Work {
        let dir = std::env::temp_dir().join(format!("jackc-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Work(dir)
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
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
    let work = Work::new("firmware");
    let firmware = if full { firmware(&work.0) } else { PathBuf::new() };
    let failures: Vec<String> = std::thread::scope(|scope| {
        let runs: Vec<_> = dirs
            .iter()
            .map(|dir| {
                let firmware = &firmware;
                let name = dir.file_name().unwrap().to_string_lossy();
                (name, scope.spawn(move || if full { run(dir, firmware) } else { compile_only(dir) }))
            })
            .collect();
        runs.into_iter().filter_map(|(name, run)| run.join().unwrap().err().map(|e| format!("{name}:\n{e}"))).collect()
    });
    assert!(failures.is_empty(), "\n{}\n", failures.join("\n\n"));
}

/// The LX2160A's programs are built here, and run on the board only.
#[test]
fn board_programs() {
    if !(available("clang") && available("ld.lld")) {
        eprintln!("clang or ld.lld is missing: the board's programs are not built");
        return;
    }
    for example in ["hello", "shell"] {
        let image = build_example(example, "lx2160ardb");
        // U-Boot enters the image at its first byte.
        assert_eq!(Elf::new(&std::fs::read(image.elf).unwrap()).unwrap().symbol("_start"), Some(0x9000_0000));
    }
}

/// Builds a program of examples/ for a board of boards/.
fn build_example(name: &str, board: &str) -> Image {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = modules(&root.join("drivers")).unwrap();
    files.extend(modules(&root.join("boards").join(board)).unwrap());
    build_a72(&root.join("examples").join(name), files, &[]).map_err(|e| e.join("\n")).unwrap()
}

/// A session with the shell, typed faster than it answers: started by QEMU,
/// and after a firmware.
#[test]
fn shell_session() {
    if !(available("clang") && available("ld.lld") && available("qemu-system-aarch64")) {
        eprintln!("clang, ld.lld or QEMU is missing: the shell is not tried");
        return;
    }
    let image = build_example("shell", "qemu_virt");
    let work = Work::new("shell");
    let firmware = firmware(&work.0);
    let lines: Vec<String> = (0..100).map(|i| format!("echo line {i}")).collect();
    let typed = format!(
        "\r  help\recho a  b\rnope\rsleep\rsleep x1\rsleep 99999999999999999999\rread 3\recx\x7fho {}\r\
         write 0x42000000 0xDEADBEEF\rread 0x41fffffc 2\r{}\ruptime\roff\r",
        "x".repeat(100),
        lines.join("\r")
    );
    let check = |run: Run| {
        let output = String::from_utf8_lossy(&run.stdout).replace('\r', "");
        let mut rest = &output[..];
        let long = format!("{} \n", "x".repeat(75));
        let expected = [
            "Jack shell",
            "help                      list",
            "off                       turn",
            "a b \n",
            "nope is not a command",
            "usage: sleep MS",
            "that is not a number",
            "the number is too large",
            "not a multiple of 4",
            "\u{8} \u{8}",
            &long,
            "deadbeef\n",
        ];
        for text in expected.into_iter().map(String::from).chain((0..100).map(|i| format!("\nline {i} \n"))) {
            let Some(at) = rest.find(&text) else { panic!("no {text:?} in order in\n{output}") };
            rest = &rest[at + text.len() - 1..];
        }
        assert!(rest.contains(" 0 overruns\n") && rest.ends_with("bye\n"), "{output}");
        assert_eq!(run.status, 0);
    };
    let mut qemu = Command::new("timeout");
    qemu.args(["10", "qemu-system-aarch64", "-M", "virt,gic-version=3", "-cpu", "cortex-a72", "-m", "128M"]);
    qemu.args(["-display", "none", "-monitor", "none"]).args(QEMU_OUTPUT).arg("-kernel").arg(&image.elf);
    check(type_at(qemu, &typed));
    check(type_at(after_firmware(&image.elf, &firmware), &typed));
}

/// Runs QEMU with this typed on its UART.
fn type_at(mut qemu: Command, typed: &str) -> Run {
    use std::io::Write;
    let pipe = std::process::Stdio::piped;
    let mut child = qemu.stdin(pipe()).stdout(pipe()).spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    let typed = typed.to_string();
    let writer = std::thread::spawn(move || {
        let _ = input.write_all(typed.as_bytes());
        input
    });
    let output = child.wait_with_output().unwrap();
    drop(writer.join());
    Run { stdout: output.stdout, status: output.status.code().unwrap_or(-1) }
}

/// The GIC's priorities, between the entry point's and the unmaskable
/// handlers'.
#[test]
fn interrupt_priorities() {
    if !(available("clang") && available("ld.lld")) {
        eprintln!("clang or ld.lld is missing: priorities are not checked");
        return;
    }
    let program = |priority: u32| {
        let main = format!(
            "import qemu_virt; comptime std.layout.Memory memory = qemu_virt.memory_map;
             comptime qemu_virt.Vectors vectors = qemu_virt.Vectors {{ ..qemu_virt.Vectors.default, uart0 = f }};
             interrupt({priority}) void f() {{ }} never main() {{ loop {{ }} }}"
        );
        build_error(&main, "")
    };
    assert_eq!(program(14), "");
    for wrong in [0, 15] {
        let error = program(wrong);
        assert!(error.contains(&format!("this target has priorities 1 to 14, not {wrong}")), "{error}");
    }
}

/// The functions of `std.arch.aarch64`, as the checker sees them.
#[test]
fn system_registers() {
    let map = "import qemu_virt; import std.arch.aarch64; comptime std.layout.Memory memory = qemu_virt.memory_map;";
    let cases = [
        ("_ = aarch64.read_register(\"Vbar\");", "a register's name is in lowercase"),
        ("aarch64.read_register(\"vbar_el1\");", "the result is not used"),
        ("aarch64.write_register(\"vbar_el1\");", "write_register takes 2 arguments, found 1"),
        ("aarch64.write_register(\"vbar_el1\", true);", "expected b64, found bool"),
        ("aarch64.flush();", "std.arch.aarch64 has no declaration flush"),
    ];
    for (code, message) in cases {
        let error = build_error(&format!("{map} never main() {{ {code} loop {{ }} }}"), "");
        assert!(error.contains(message), "{code}\nexpected {message:?}, got {error:?}");
    }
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
    assert!(error.contains("main.jack:1:167: error: the assertion is false"), "{error}");
    // The program's whole stack fits in its region.
    let small = "import qemu_virt; comptime std.layout.Memory memory = std.layout.Memory { regions = [ \
        std.layout.Region { name = \"ram\", origin = 0x4010_0000, size = 1024 * 1024, kind = std.layout.RegionKind.read_write }, \
        std.layout.Region { name = \"small\", origin = 0x4030_0000, size = 4096, kind = std.layout.RegionKind.read_write } ], \
        code = \"ram\", data = \"ram\", stack = \"small\", sections = [] };";
    let error = build_error(&format!("{small} {work} {main}"), "");
    assert!(
        error.starts_with("small: ")
            && error.contains("4096 available: ")
            && error.contains("(code and globals 0, stack "),
        "{error}"
    );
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

/// Without a debugger, a semihosting call says what is missing.
#[test]
fn semihosting_without_a_debugger() {
    if !(available("clang") && available("ld.lld") && available("qemu-system-aarch64")) {
        eprintln!("clang, ld.lld or QEMU is missing: semihosting is not tried");
        return;
    }
    let work = Work::new("semihosting");
    let main = "import qemu_virt; comptime std.layout.Memory memory = qemu_virt.memory_map;
        void stdout_write(in b8[] bytes) { for (b8 byte : bytes) { qemu_virt.put(byte); } }
        never panic_handler(in PanicInfo* info) { std.io.stdout.print(info.message); qemu_virt.qemu_power_off(); }
        never main() { std.io.semihosting.write([0x61]); loop { } }";
    std::fs::write(work.0.join("main.jack"), main).unwrap();
    let image = build_a72(&work.0, library(), &[qemu_dir().join("qemu_virt.c")]).map_err(|e| e.join("\n")).unwrap();
    let output = Command::new("timeout")
        .args(["10", "qemu-system-aarch64", "-M", "virt,gic-version=3", "-cpu", "cortex-a72", "-m", "128M"])
        .args(["-display", "none", "-monitor", "none", "-serial", "stdio", "-kernel"])
        .arg(&image.elf)
        .output()
        .unwrap();
    let output = String::from_utf8_lossy(&output.stdout);
    assert!(output.starts_with("no debugger answers a semihosting call, by the code at 0x401"), "{output}");
}
