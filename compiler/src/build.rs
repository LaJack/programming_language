//! Building programs (milestone 6): from a directory of Jack modules to C,
//! and for the host, to a program that runs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use crate::sema::cgen::StackFacts;
use crate::sema::ty::{self, Build, Setup, Target};
use crate::sema::{SourceFile, build_program};
use crate::stack::{Bounds, Code};
use crate::{elf, link, link::is_object};

pub fn target(name: &str) -> Option<Target> {
    match name {
        "host" => Some(ty::HOST),
        "qemu-a72" => Some(ty::A72),
        _ => None,
    }
}

/// The modules of a program: every `.jack` file under `dir`, named by its
/// path, `drivers/uart.jack` being `drivers.uart`.
pub fn sources(dir: &Path) -> Result<Vec<SourceFile>, Vec<String>> {
    let files = modules(dir)?;
    if !files.iter().any(|f| f.name == "main") {
        return Err(vec![format!("{}: no main.jack, the root module", dir.display())]);
    }
    Ok(files)
}

/// The modules under a directory, such as a board's, which complete a
/// program.
pub fn modules(dir: &Path) -> Result<Vec<SourceFile>, Vec<String>> {
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let entries = std::fs::read_dir(&d).map_err(|e| vec![format!("{}: {e}", d.display())])?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "jack") {
                files.push(path);
            }
        }
    }
    files.sort();
    let mut out = Vec::new();
    for path in files {
        let text = std::fs::read_to_string(&path).map_err(|e| vec![format!("{}: {e}", path.display())])?;
        let relative = path.strip_prefix(dir).unwrap_or(&path);
        let name = relative.with_extension("").to_string_lossy().replace(['/', '\\'], ".");
        out.push(SourceFile { name, path: path.display().to_string(), text });
    }
    Ok(out)
}

/// C, and for a bare-metal target the linker script.
pub struct Generated {
    pub c: String,
    pub linker_script: Option<String>,
    pub stack_facts: StackFacts,
    /// The functions whose stack size assertions read, by C name.
    pub measured: Vec<String>,
}

/// Compiles the program in `dir` to C.
pub fn to_c(dir: &Path, extra: Vec<SourceFile>, setup: impl Into<Setup>) -> Result<Generated, Vec<String>> {
    let mut files = sources(dir)?;
    files.extend(extra);
    files_to_c(&files, setup)
}

/// Compiles a program's files to C.
pub fn files_to_c(files: &[SourceFile], setup: impl Into<Setup>) -> Result<Generated, Vec<String>> {
    generate(files, &setup.into(), &HashMap::new())
}

fn generate(files: &[SourceFile], setup: &Setup, stack_sizes: &HashMap<String, u64>) -> Result<Generated, Vec<String>> {
    distinct(files)?;
    let output = build_program(files, setup, stack_sizes, true);
    match output.c {
        Some(c) if output.errors.is_empty() => Ok(Generated {
            c,
            linker_script: output.linker_script,
            stack_facts: output.stack_facts,
            measured: output.measured,
        }),
        _ => Err(output.errors),
    }
}

/// Two directories of a build cannot have a module of the same name.
pub fn distinct(files: &[SourceFile]) -> Result<(), Vec<String>> {
    for (i, file) in files.iter().enumerate() {
        if let Some(other) = files[..i].iter().find(|other| other.name == file.name) {
            return Err(vec![format!("{}: module {} is also {}", file.path, file.name, other.path)]);
        }
    }
    Ok(())
}

/// Checks the program in `dir`, without generating anything.
pub fn check(dir: &Path, extra: Vec<SourceFile>, setup: &Setup) -> Result<(), Vec<String>> {
    let mut files = sources(dir)?;
    files.extend(extra);
    distinct(&files)?;
    let errors = build_program(&files, setup, &HashMap::new(), false).errors;
    if errors.is_empty() { Ok(()) } else { Err(errors) }
}

/// The errors of a program given as files, checked for this computer.
pub fn errors_of(files: &[SourceFile]) -> Vec<String> {
    build_program(files, &ty::HOST.into(), &HashMap::new(), false).errors
}

/// Each operation rounds, as written: clang would fuse `a * b + c`, which
/// rounds once, where the processor can.
const SEPARATE_FLOATS: &str = "-ffp-contract=off";

/// A fresh directory for a build's files, removed with them.
#[derive(Debug)]
struct WorkDir(PathBuf);

impl WorkDir {
    fn new() -> Result<WorkDir, Vec<String>> {
        let work = std::env::temp_dir().join(format!("jackc-{}-{}", std::process::id(), unique()));
        std::fs::create_dir_all(&work).map_err(|e| vec![e.to_string()])?;
        Ok(WorkDir(work))
    }

    fn join(&self, name: impl AsRef<Path>) -> PathBuf {
        self.0.join(name)
    }

    /// Leaves the files for whoever reads the error, which names one.
    fn keep(self) {
        std::mem::forget(self);
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The error for C of the generator that clang rejects: a defect of the
/// compiler, reported with the file.
fn rejected(work: WorkDir, source: &Path, message: &str) -> Vec<String> {
    work.keep();
    vec![format!("clang rejected the generated C ({}):\n{message}", source.display())]
}

fn tool(command: &mut Command, what: &str) -> Result<(), Vec<String>> {
    let output = run_tool(command, what)?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr).into_owned();
        return Err(vec![format!("{what} failed:\n{message}")]);
    }
    Ok(())
}

fn run_tool(command: &mut Command, what: &str) -> Result<Output, Vec<String>> {
    command.output().map_err(|e| vec![format!("{what}: {e}")])
}

/// A program built for the A72. Its file goes with it.
#[derive(Debug)]
pub struct Image {
    pub elf: PathBuf,
    /// The worst case of its stack, in bytes.
    pub stack: u64,
    _work: WorkDir,
}

/// Builds the program in `dir` for QEMU's Cortex-A72: clang compiles the
/// generated C, the program's own C files and those of `extra_c`, which has
/// objects and libraries too, and ld.lld links
/// them with the generated linker script. The stack's worst case is computed
/// on the code clang gives, and must fit in its region.
pub fn build_a72(dir: &Path, extra: Vec<SourceFile>, extra_c: &[PathBuf]) -> Result<Image, Vec<String>> {
    build_image(dir, extra, extra_c, &Build::default())
}

/// The same, built another way.
pub fn build_image(
    dir: &Path,
    extra: Vec<SourceFile>,
    extra_c: &[PathBuf],
    build: &Build,
) -> Result<Image, Vec<String>> {
    let setup = Setup { target: ty::A72, build: build.clone() };
    let (given, extra_c): (Vec<_>, Vec<_>) = extra_c.iter().cloned().partition(|file| is_object(file));
    link::check_objects(&given, ty::A72)?;
    let mut files = sources(dir)?;
    files.extend(extra);
    let generated = generate(&files, &setup, &HashMap::new())?;
    let work = WorkDir::new()?;
    let write = |path: &Path, text: &str| std::fs::write(path, text).map_err(|e| vec![e.to_string()]);
    let read = |path: &Path| std::fs::read_to_string(path).map_err(|e| vec![format!("{}: {e}", path.display())]);
    let c = work.join("program.c");
    let script = work.join("program.ld");
    write(&c, &generated.c)?;
    write(&script, generated.linker_script.as_deref().unwrap_or_default())?;
    let target = ["--target=aarch64-none-elf", "-mcpu=cortex-a72"];
    // Before the MMU is on, an access that is not aligned is a fault. With
    // that rule, clang's vector loops go through the stack and are slower.
    let flags = [
        "-std=gnu11",
        SEPARATE_FLOATS,
        "-O2",
        "-ffreestanding",
        "-fno-builtin",
        "-mstrict-align",
        "-fno-vectorize",
        "-fno-slp-vectorize",
        "-Wall",
        "-Wextra",
        "-Werror",
        "-fstack-usage",
        "-S",
    ];
    let mut all_c = vec![c];
    all_c.extend(extra_c);
    all_c.extend(c_files(dir)?);
    let mut objects = Vec::new();
    let mut code = Code::default();
    for (i, file) in all_c.iter().enumerate() {
        // The object is assembled from the code that is measured.
        let assembly = work.join(format!("object{i}.s"));
        let object = work.join(format!("object{i}.o"));
        let mut clang = Command::new("clang");
        clang.args(target).args(flags).arg("-o").arg(&assembly).arg(file);
        // The program is the first one.
        if i > 0 {
            tool(&mut clang, "clang")?;
        } else {
            let output = run_tool(&mut clang, "clang")?;
            if !output.status.success() {
                return Err(rejected(work, file, &String::from_utf8_lossy(&output.stderr)));
            }
        }
        // A file without functions has no stack usage.
        let usage = assembly.with_extension("su");
        let usage = if usage.exists() { read(&usage)? } else { String::new() };
        let name = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
        code.add(&read(&assembly)?, &usage, (i > 0).then_some(&name));
        tool(Command::new("clang").args(target).arg("-c").arg("-o").arg(&object).arg(&assembly), "clang")?;
        objects.push(object);
    }
    // An object's stack is known with the file that `-fstack-usage` gives.
    for file in &given {
        let bytes = std::fs::read(file).map_err(|e| vec![format!("{}: {e}", file.display())])?;
        for (member, object) in elf::objects(&bytes) {
            let object_file = member.map_or(file.clone(), |member| file.with_file_name(member));
            if let Ok(usage) = std::fs::read_to_string(object_file.with_extension("su")) {
                code.add_object(object, &usage, &object_file.file_name().unwrap_or_default().to_string_lossy());
            }
        }
    }
    let facts = &generated.stack_facts;
    let mut bounds = Bounds::new(&code, facts);
    let stack = bounds.program().map_err(|e| vec![e])?;
    // The assertions on stack sizes can be checked now.
    if !generated.measured.is_empty() {
        let mut sizes = HashMap::new();
        for name in &generated.measured {
            sizes.insert(name.clone(), bounds.of(name).map_err(|e| vec![e])?);
        }
        generate(&files, &setup, &sizes)?;
    }
    let elf = work.join("program.elf");
    objects.extend(given);
    link::link(&script, &elf, &objects, facts, stack)?;
    Ok(Image { elf, stack, _work: work })
}

/// QEMU's machine with a Cortex-A72 and a GICv3.
const QEMU_MACHINE: [&str; 6] = ["-M", "virt,gic-version=3", "-cpu", "cortex-a72", "-m", "128M"];

/// QEMU's UART and its debugger's console, both on standard output.
pub const QEMU_OUTPUT: [&str; 6] = [
    "-chardev",
    "stdio,id=output,mux=on",
    "-serial",
    "chardev:output",
    "-semihosting-config",
    "enable=on,target=native,chardev=output",
];

/// Runs an image on QEMU's virt machine with a Cortex-A72, its UART on
/// standard output, for at most `seconds`.
pub fn run_qemu(elf: &Path, seconds: u32) -> Result<Run, Vec<String>> {
    let run = Command::new("timeout")
        .arg(seconds.to_string())
        .arg("qemu-system-aarch64")
        .args(QEMU_MACHINE)
        .args(["-display", "none", "-monitor", "none"])
        .args(QEMU_OUTPUT)
        .arg("-kernel")
        .arg(elf)
        .output()
        .map_err(|e| vec![format!("qemu-system-aarch64: {e}")])?;
    Ok(Run { stdout: run.stdout, status: run.status.code().unwrap_or(-1) })
}

pub struct Run {
    pub stdout: Vec<u8>,
    pub status: i32,
}

/// The C files of a program's directory.
pub fn c_files(dir: &Path) -> Result<Vec<PathBuf>, Vec<String>> {
    let entries = std::fs::read_dir(dir).map_err(|e| vec![format!("{}: {e}", dir.display())])?;
    let mut files: Vec<PathBuf> =
        entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "c")).collect();
    files.sort();
    Ok(files)
}

/// Builds a program's files for this computer, with its C files, and runs
/// it.
pub fn run_host_files(files: &[SourceFile], c_files: &[PathBuf]) -> Result<Run, Vec<String>> {
    run_host_built(files, c_files, &Build::default())
}

/// The same, built another way.
pub fn run_host_built(files: &[SourceFile], c_files: &[PathBuf], build: &Build) -> Result<Run, Vec<String>> {
    run_host_setup(files, c_files, &Setup { target: ty::HOST, build: build.clone() })
}

/// The same, as if this computer were another: without `f64`, for example.
pub fn run_host_setup(files: &[SourceFile], c_files: &[PathBuf], setup: &Setup) -> Result<Run, Vec<String>> {
    let (binary, _work) = build_host_files(files, c_files, setup)?;
    let run = Command::new(&binary).output().map_err(|e| vec![e.to_string()])?;
    Ok(Run { stdout: run.stdout, status: run.status.code().unwrap_or(-1) })
}

/// Builds a program's files for this computer, with its C files: the
/// program, alone in a directory of its own.
fn build_host_files(
    files: &[SourceFile],
    c_files: &[PathBuf],
    setup: &Setup,
) -> Result<(PathBuf, WorkDir), Vec<String>> {
    let c = files_to_c(files, setup.clone())?.c;
    let work = WorkDir::new()?;
    let source = work.join("program.c");
    let binary = work.join("program");
    std::fs::write(&source, c).map_err(|e| vec![e.to_string()])?;
    let (objects, c_files): (Vec<_>, Vec<_>) = c_files.iter().cloned().partition(|file| is_object(file));
    link::check_objects(&objects, ty::HOST)?;
    let compiled = Command::new("clang")
        .args(["-std=gnu11", SEPARATE_FLOATS, "-O1", "-Wall", "-Wextra", "-Werror"])
        // The generated C says how each address is aligned: here, it is
        // checked.
        .args(["-fsanitize=alignment", "-fsanitize-trap=alignment", "-o"])
        .arg(&binary)
        .arg(&source)
        .args(c_files)
        // After the code that uses them; one can need another before it.
        .args(["-Wl,--start-group"])
        .args(objects)
        .args(["-Wl,--end-group"])
        .output()
        .map_err(|e| vec![format!("clang: {e}")])?;
    if !compiled.status.success() {
        let message = String::from_utf8_lossy(&compiled.stderr).into_owned();
        if let Some(errors) = link::explain(&message) {
            return Err(errors);
        }
        return Err(rejected(work, &source, &message));
    }
    Ok((binary, work))
}

/// Builds the program in `dir` and runs it in this terminal: on this
/// computer, or on QEMU. Returns its exit status.
pub fn run_here(dir: &Path, extra: Vec<SourceFile>, extra_c: &[PathBuf], setup: &Setup) -> Result<i32, Vec<String>> {
    // A program that runs until it is interrupted leaves nothing behind: its
    // files are removed once it has started.
    let mut open = None;
    let (mut command, work) = if setup.target.is_host() {
        let mut files = sources(dir)?;
        files.extend(extra);
        let mut c = c_files(dir)?;
        c.extend(extra_c.iter().cloned());
        let (binary, work) = build_host_files(&files, &c, setup)?;
        (Command::new(&binary), work)
    } else {
        let image = build_image(dir, extra, extra_c, &setup.build)?;
        let mut qemu = Command::new("qemu-system-aarch64");
        qemu.args(QEMU_MACHINE)
            .args(["-display", "none"])
            .args(QEMU_OUTPUT)
            .arg("-kernel")
            .arg(open_path(&image.elf, &mut open)?);
        (qemu, image._work)
    };
    let name = command.get_program().to_string_lossy().into_owned();
    let failed = |e: std::io::Error| vec![format!("{name}: {e}")];
    let mut child = command.spawn().map_err(failed)?;
    if setup.target.is_host() || open.is_some() {
        drop(work);
        return Ok(child.wait().map_err(failed)?.code().unwrap_or(-1));
    }
    let status = child.wait().map_err(failed)?;
    Ok(status.code().unwrap_or(-1))
}

/// A path to a file that stays good once the file is removed, for as long
/// as `open` holds it; elsewhere than on Linux, the file's own.
fn open_path(file: &Path, open: &mut Option<std::fs::File>) -> Result<PathBuf, Vec<String>> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let handle = std::fs::File::open(file).map_err(|e| vec![format!("{}: {e}", file.display())])?;
        let path = format!("/proc/{}/fd/{}", std::process::id(), handle.as_raw_fd());
        *open = Some(handle);
        Ok(path.into())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = open;
        Ok(file.into())
    }
}

fn unique() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The directory of the test programs.
pub fn programs_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/programs")
}
