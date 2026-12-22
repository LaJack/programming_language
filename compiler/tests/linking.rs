//! C objects and libraries, linked with a program for this computer and for
//! QEMU, and what is said when they cannot be.

use std::path::{Path, PathBuf};
use std::process::Command;

use jackc::build::{Image, build_a72, run_host_files, run_qemu};
use jackc::sema::SourceFile;

fn available(tool: &str) -> bool {
    Command::new(tool).arg("--version").output().is_ok()
}

/// A fresh directory, removed at the end.
struct Work(PathBuf);

impl Work {
    fn new(name: &str) -> Work {
        let dir = std::env::temp_dir().join(format!("jackc-linking-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Work(dir)
    }

    /// Compiles C to an object, for the A72 unless `host`.
    fn object(&self, name: &str, c: &str, host: bool, flags: &[&str]) -> PathBuf {
        let source = self.0.join(format!("{name}.source"));
        let object = self.0.join(format!("{name}.o"));
        std::fs::write(&source, c).unwrap();
        let mut clang = Command::new("clang");
        if !host {
            clang.args(["--target=aarch64-none-elf", "-mcpu=cortex-a72", "-ffreestanding", "-mstrict-align"]);
        }
        clang.args(["-O1", "-x", "c", "-c", "-o"]).arg(&object).args(flags).arg(&source);
        let output = clang.output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        object
    }

    /// A library of objects.
    fn library(&self, name: &str, objects: &[&Path]) -> PathBuf {
        let library = self.0.join(name);
        let output = Command::new("ar").arg("rcs").arg(&library).args(objects).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        library
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Initialized, zeroed and constant data, a pointer in each kind of memory,
/// and a call back to Jack.
const HAL: &str = r#"
typedef unsigned int u32;
u32 hal_ticks = 41;
u32 hal_zeroed[4];
static const u32 table[3] = {10, 20, 30};
const u32 *hal_table = table;
extern u32 board_double(u32);
extern u32 helper(u32);
u32 HAL_Compute(u32 x) { hal_zeroed[x & 3] += 1; return board_double(x) + hal_table[1] + helper(x) + hal_zeroed[x & 3]; }
"#;
/// Two libraries that need each other.
const HELPER: &str = "extern unsigned deeper(unsigned); unsigned helper(unsigned x) { return deeper(x) + 1; } unsigned base(void) { return 1000; }";
const DEEPER: &str = "extern unsigned base(void); unsigned deeper(unsigned x) { return base() + x; }";

const MAIN: &str = r#"
extern stack(256) calls(double) u32 HAL_Compute(u32 x);
extern mut u32 hal_ticks;

export("board_double") u32 double(u32 x) {
    return x * 2;
}

void work() {
    hal_ticks += 1;
    std.io.stdout.print(f"{hal_ticks} {HAL_Compute(5)} {HAL_Compute(5)}\n");
}
"#;
// 5 * 2 + 20 + (1000 + 5 + 1) + 1, then one more.
const PRINTED: &str = "42 1037 1038\n";

fn file(name: &str, text: String) -> SourceFile {
    SourceFile { name: name.into(), path: format!("{name}.jack"), text }
}

#[test]
fn on_this_computer() {
    if !(available("clang") && available("ar")) {
        eprintln!("clang or ar is missing: nothing is linked");
        return;
    }
    let work = Work::new("host");
    let hal = work.object("hal", HAL, true, &[]);
    let one = work.library("libone.a", &[&work.object("helper", HELPER, true, &[])]);
    let two = work.library("libtwo.a", &[&work.object("deeper", DEEPER, true, &[])]);
    let host = include_str!("programs/host.jack").to_string();
    let main = format!(
        "import host; void stdout_write(in b8[] bytes) {{ host.write_bytes(bytes); }} {MAIN} \
         never main() {{ work(); host.exit(0); }}"
    );
    let files = [file("main", main), file("host", host)];
    let run = run_host_files(&files, &[hal.clone(), two.clone(), one.clone()]).map_err(|e| e.join("\n")).unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout), PRINTED);
    let error = run_host_files(&files, &[hal, one]).err().unwrap().join("\n");
    assert_eq!(error, "deeper is defined nowhere: add the C file, the object or the library that has it, with --with");
}

fn qemu_c() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/qemu/qemu_virt.c")
}

/// Builds a program for the A72 with these files.
fn build(work: &Work, main: &str, with: &[&Path]) -> Result<Image, String> {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = work.0.join(format!("program{id}"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("main.jack"), main).unwrap();
    let library = file("qemu_virt", include_str!("qemu/qemu_virt.jack").to_string());
    let mut files = vec![qemu_c()];
    files.extend(with.iter().map(|p| p.to_path_buf()));
    build_a72(&dir, vec![library], &files).map_err(|e| e.join("\n"))
}

const MAP: &str = "import qemu_virt; comptime std.layout.Memory memory = qemu_virt.memory_map; \
                   void stdout_write(in b8[] bytes) { for (b8 byte : bytes) { qemu_virt.put(byte); } }";

#[test]
fn on_qemu() {
    if !(available("clang") && available("ld.lld") && available("ar") && available("qemu-system-aarch64")) {
        eprintln!("clang, ld.lld, ar or QEMU is missing: nothing is linked");
        return;
    }
    let work = Work::new("qemu");
    let hal = work.object("hal", HAL, false, &[]);
    let one = work.library("libone.a", &[&work.object("helper", HELPER, false, &[])]);
    let two = work.library("libtwo.a", &[&work.object("deeper", DEEPER, false, &[])]);
    let main = format!("{MAP} {MAIN} never main() {{ work(); qemu_virt.qemu_power_off(); }}");
    let image = build(&work, &main, &[&hal, &two, &one]).unwrap();
    let run = run_qemu(&image.elf, 10).map_err(|e| e.join("\n")).unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout), PRINTED);
    // Code for a shared library, with debugging and unwinding tables.
    let flags = ["-fPIC", "-g", "-funwind-tables", "-fasynchronous-unwind-tables"];
    let hal = work.object("pic", HAL, false, &flags);
    let image = build(&work, &main, &[&hal, &one, &two]).unwrap();
    let run = run_qemu(&image.elf, 10).map_err(|e| e.join("\n")).unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout), PRINTED);

    // A section of its own is placed by the memory map, or refused.
    let fast = "__attribute__((section(\".ramfunc\"))) unsigned fast(unsigned x) { return x + 7; }";
    let fast = work.object("fast", fast, false, &[]);
    let call = "extern stack(16) u32 fast(u32 x); never main() { std.io.stdout.print(f\"{fast(1)}\\n\"); qemu_virt.qemu_power_off(); }";
    let error = build(&work, &format!("{MAP} {call}"), &[&fast]).unwrap_err();
    assert!(error.contains("fast.o: its section .ramfunc is in no region: the memory hook places it"), "{error}");
    let placed = MAP.replace(
        "= qemu_virt.memory_map",
        "= std.layout.Memory { ..qemu_virt.memory_map, sections = [std.layout.Section { name = \".ramfunc\", region = \"ram\" }] }",
    );
    let image = build(&work, &format!("{placed} {call}"), &[&fast]).unwrap();
    let run = run_qemu(&image.elf, 10).map_err(|e| e.join("\n")).unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout), "8\n");
}

#[test]
fn what_cannot_be_linked() {
    if !(available("clang") && available("ld.lld") && available("ar")) {
        eprintln!("clang, ld.lld or ar is missing: nothing is linked");
        return;
    }
    let work = Work::new("wrong");
    let main = |code: &str| format!("{MAP} {code}");
    let f = "extern stack(16) void f(); never main() { f(); loop { } }";
    let error = build(&work, &main(f), &[]).unwrap_err();
    assert_eq!(error, "f is defined nowhere: add the C file, the object or the library that has it, with --with");

    let empty = "void f(void) {}";
    let (one, two) = (work.object("one", empty, false, &[]), work.object("two", empty, false, &[]));
    let error = build(&work, &main(f), &[&one, &two]).unwrap_err();
    assert!(error.starts_with("f is defined twice: in ") && error.ends_with("two.o"), "{error}");

    if cfg!(target_arch = "x86_64") {
        let host = work.library("host.a", &[&work.object("host", empty, true, &[])]);
        let error = build(&work, &main(f), &[&host]).unwrap_err();
        assert!(error.ends_with("host.a: it is compiled for x86-64, and the target is AArch64"), "{error}");
    }
    let text = work.0.join("text.o");
    std::fs::write(&text, "not an object").unwrap();
    let error = build(&work, &main(f), &[&text]).unwrap_err();
    assert!(error.ends_with("text.o: not an object file or a library of them"), "{error}");

    let constructor = "volatile int n; __attribute__((constructor)) void start(void) { n++; } void f(void) { n++; }";
    let constructor = work.object("constructor", constructor, false, &[]);
    let error = build(&work, &main(f), &[&constructor]).unwrap_err();
    assert!(error.contains("which Jack's startup does not call"), "{error}");
}

/// A program that is too large: how much, and what takes the room.
#[test]
fn regions_that_are_too_small() {
    if !(available("clang") && available("ld.lld")) {
        eprintln!("clang or ld.lld is missing: nothing is linked");
        return;
    }
    let work = Work::new("regions");
    let map = |code_kib: u32, ram_kib: u32| {
        format!(
            "import qemu_virt; comptime std.layout.Memory memory = std.layout.Memory {{ regions = [ \
             std.layout.Region {{ name = \"flash\", origin = 0x4010_0000, size = {code_kib} * 1024, kind = std.layout.RegionKind.read_only }}, \
             std.layout.Region {{ name = \"ram\", origin = 0x4100_0000, size = {ram_kib} * 1024, kind = std.layout.RegionKind.read_write }} ], \
             code = \"flash\", data = \"ram\", stack = \"ram\", sections = [] }};"
        )
    };
    let program = "mut u8[200_000] samples = [0; 200_000]; mut u32[1000] small = [1; 1000]; \
                   comptime u32[5000] table = [7; 5000]; \
                   never main() { mut usize i = 5; samples[i] = 3; small[i] = table[i]; loop { } }";
    assert_eq!(build(&work, &format!("{} {program}", map(1024, 1024)), &[]).err(), None);

    let error = build(&work, &format!("{} {program}", map(1024, 128)), &[]).unwrap_err();
    assert!(error.starts_with("ram: ") && error.contains("131072 available: "), "{error}");
    assert!(error.contains("(code and globals ") && error.contains("the largest: main.samples 200000, "), "{error}");
    // needed = available + too many = globals + stack
    let numbers: Vec<u64> = error.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok()).take(5).collect();
    let [needed, available, over, globals, stack] = numbers[..] else { panic!("{error}") };
    assert_eq!((needed, needed), (available + over, globals + stack), "{error}");

    let error = build(&work, &format!("{} {program}", map(20, 1024)), &[]).unwrap_err();
    assert!(error.starts_with("flash: ") && error.contains(" 20480 available: "), "{error}");
    assert!(
        !error.contains("stack ")
            && error.contains("the largest: main.table 20000, ")
            && error.contains(" are the initial values of variables)"),
        "{error}"
    );
    // Both at once.
    let error = build(&work, &format!("{} {program}", map(20, 128)), &[]).unwrap_err();
    assert!(error.contains("flash: ") && error.contains("\nram: "), "{error}");
}

/// The stack that an `extern` declares, against the code of the object: its
/// frames are in the file that `-fstack-usage` writes beside it.
#[test]
fn stack_of_objects() {
    if !(available("clang") && available("ld.lld") && available("ar")) {
        eprintln!("clang, ld.lld or ar is missing: nothing is linked");
        return;
    }
    let work = Work::new("stack");
    let c = "static __attribute__((noinline)) int leaf(int x) { volatile int a[100]; a[x] = x; return a[x & 3]; } \
             int one(int x) { return leaf(x) + 1; }";
    let two = "extern int one(int); __attribute__((section(\".text.two\"))) int two(int x) { return one(x) + one(x + 1); } \
               int back(int (*f)(int), int x) { return f(x) + 1; }";
    let build = |code: &str, with: &[&Path]| build(&work, &format!("{MAP} {code}"), with);
    let program = |one: u32, two: u32| {
        format!(
            "extern stack({one}) i32 one(i32 x); extern stack({two}) i32 two(i32 x); \
             never main() {{ std.io.stdout.print(f\"{{one(1)}} {{two(2)}}\"); loop {{ }} }}"
        )
    };
    // Without the file, the declaration is trusted.
    let (first, second) = (work.object("first", c, false, &[]), work.object("second", two, false, &[]));
    assert_eq!(build(&program(16, 16), &[&first, &second]).err(), None);

    let usage = ["-fstack-usage"];
    let (first, second) = (work.object("first", c, false, &usage), work.object("second", two, false, &usage));
    assert_eq!(build(&program(1024, 2048), &[&first, &second]).err(), None);
    let error = build(&program(64, 2048), &[&first, &second]).unwrap_err();
    assert!(error.starts_with("one declares stack(64), and takes 4"), "{error}");
    // Through a call to the other object, in a library.
    let library = work.library("libboth.a", &[&first, &second]);
    let error = build(&program(1024, 64), &[&library]).unwrap_err();
    assert!(error.starts_with("two declares stack(64), and takes 10"), "{error}");
    // What a pointer calls is what the declaration says.
    let back = "extern stack(64) calls(more) i32 back(fn i32(i32) f, i32 x); i32 more(i32 x) { return x + 1; } \
                never main() { std.io.stdout.print(f\"{back(more, 2)}\"); loop { } }";
    assert_eq!(build(back, &[&library]).err(), None);
}
