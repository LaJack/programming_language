//! How a program is built: `@build`, from the options of the command line
//! and of jack.flags.

use std::path::{Path, PathBuf};
use std::process::Command;

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str, main: &str, flags: &str) -> Dir {
        let dir = std::env::temp_dir().join(format!("jackc-options-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let host = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/programs/host.jack");
        let hook = "import host;\nvoid stdout_write(in b8[] bytes) { host.write_bytes(bytes); }\n";
        std::fs::write(dir.join("main.jack"), format!("{hook}{main}")).unwrap();
        std::fs::write(dir.join("jack.flags"), format!("--with {}\n{flags}", host.display())).unwrap();
        Dir(dir)
    }

    /// What `jackc COMMAND` prints on both outputs, and its exit status.
    fn jackc(&self, command: &str, options: &[&str]) -> (String, i32) {
        let mut jackc = Command::new(env!("CARGO_BIN_EXE_jackc"));
        let run = jackc.arg(command).arg(&self.0).args(options).output().unwrap();
        let text = [run.stdout, run.stderr].concat();
        (String::from_utf8_lossy(&text).into_owned(), run.status.code().unwrap_or(-1))
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn clang_available() -> bool {
    Command::new("clang").arg("--version").output().is_ok()
}

const READS: &str = r#"
comptime str board = @build.options.board;
comptime u8 level = @build.options.level;

comptime if (@build.options.board.equals("small")) {
    u32 size() { return 1; }
} else {
    u32 size() { return 100; }
}

never main() {
    std.io.stdout.print(f"{board} {level} {size()} {@build.has_option("trace")}\n");
    comptime if (@build.has_option("trace")) {
        std.io.stdout.print(f"trace {@build.options.trace}\n");
    }
    host.exit(0);
}
"#;

#[test]
fn options_reach_the_program() {
    if !clang_available() {
        eprintln!("clang is not installed: nothing is run");
        return;
    }
    let dir = Dir::new("reads", READS, "--option board=small # the default\n--option level=3\n");
    assert_eq!(dir.jackc("run", &[]), ("small 3 1 false\n".into(), 0));
    // The command's replace the file's, and the others stay.
    let traced = dir.jackc("run", &["--option", "board=lx2160a", "--option", "trace"]);
    assert_eq!(traced, ("lx2160a 3 100 true\ntrace true\n".into(), 0));
    assert_eq!(dir.jackc("run", &["--option", "board=\"7\""]).0, "7 3 100 false\n");
}

#[test]
fn options_that_are_wrong() {
    let dir = Dir::new("wrong", READS, "--option bord=small\n--option level=3\n");
    let (text, status) = dir.jackc("check", &[]);
    assert!(text.contains("the build defines no option board: did you mean `bord`?"), "{text}");
    assert_eq!(status, 1);
    let (text, _) = dir.jackc("check", &["--option", "board=x", "--option", "level=300"]);
    assert!(text.contains("300 does not fit in u8"), "{text}");
    let (text, _) = dir.jackc("check", &["--option", "board=1"]);
    assert!(text.contains("expected str"), "{text}");
    let (text, _) = dir.jackc("check", &["--option", "board=x", "--option", "board=y"]);
    assert!(text.contains("--option board is given twice"), "{text}");
    let (text, status) = dir.jackc("check", &["--optoin", "board=x"]);
    assert!(text.contains("unknown option --optoin") && text.contains("usage:"), "{text}");
    assert_eq!(status, 2);
}

/// Without checks, overflow wraps; without assertions, their conditions are
/// not evaluated. What is known at compile time is checked in every build.
#[test]
fn checks_and_assertions_can_be_removed() {
    if !clang_available() {
        eprintln!("clang is not installed: nothing is run");
        return;
    }
    let main = r#"
u8 add(u8 a, u8 b) { return a + b; }
i32 negate(i32 a) { return -a; }
bool small(u8 a) { return a < 50; }
never main() {
    comptime bool both = @build.checked && @build.assertions;
    mut u8 x = 200;
    std.io.stdout.print(f"{@build.checked} {@build.assertions} {both}\n");
    std.io.stdout.print(f"{add(x, 100)} {negate(-2147483647 - 1)}\n");
    assert(small(x));
    std.io.stdout.print("end\n");
    host.exit(0);
}
"#;
    let dir = Dir::new("checks", main, "");
    let (text, status) = dir.jackc("run", &[]);
    assert!(text.starts_with("true true true\n") && text.contains("integer overflow"), "{text}");
    assert_eq!(status, 101);
    let (text, status) = dir.jackc("run", &["--unchecked"]);
    assert!(text.contains("44 -2147483648\n") && text.contains("the assertion is false"), "{text}");
    assert_eq!(status, 101);
    let both = dir.jackc("run", &["--unchecked", "--no-assertions"]);
    assert_eq!(both, ("false false false\n44 -2147483648\nend\n".into(), 0));

    let known = "never main() { assert(@u32.size == 8); u8 a = 200 + 100; loop { } }";
    let (text, _) = Dir::new("known", known, "--unchecked\n--no-assertions\n").jackc("check", &[]);
    assert!(text.contains("the assertion is false") && text.contains("300 does not fit in u8"), "{text}");
}

#[test]
fn comptime_limit() {
    let main = r#"
u32 count(u32 n) { mut u32 sum = 0; for (u32 i : 0..n) { sum += 1; } return sum; }
comptime u32 total = count(2000);
never main() { std.io.stdout.print(f"{total} {@build.comptime_limit}\n"); host.exit(0); }
"#;
    let dir = Dir::new("limit", main, "--comptime-limit 1_000\n");
    let (text, _) = dir.jackc("check", &[]);
    assert!(text.contains("@build.comptime_limit"), "{text}");
    assert_eq!(dir.jackc("check", &["--comptime-limit", "3000"]), (String::new(), 0));
}
