//! What goes into a program besides its directory, and how it is built: the
//! options of the command line, and those a `jack.flags` file keeps for the
//! programs under it.
//!
//! `jack.flags` has one option a line, as on the command line, and comments
//! after `#`. Its paths are relative to its own directory. `--examples` says
//! that each file there is an example of the reference, on its own.

use std::path::{Path, PathBuf};

use crate::build::{c_files, modules, target};
use crate::link::is_object;
use crate::sema::SourceFile;
use crate::sema::ty::{self, Build, Setup};
use crate::source::Span;
use crate::token::KEYWORDS;

pub const FLAGS: &str = "jack.flags";

const EXPECTED: &str = "--with PATH, --target NAME, --option NAME=VALUE, --checked, --unchecked, --assertions, \
                        --no-assertions, --soft-float, --no-soft-float, --comptime-limit N or --examples";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Flags {
    /// Directories, or single files: Jack, C, objects and libraries.
    pub with: Vec<PathBuf>,
    pub setup: Setup,
    pub examples: bool,
}

impl Default for Flags {
    fn default() -> Flags {
        Flags { with: Vec::new(), setup: ty::HOST.into(), examples: false }
    }
}

/// Whether an option is followed by a value.
pub fn takes_value(option: &str) -> bool {
    matches!(option, "--with" | "--target" | "--option" | "--comptime-limit")
}

impl Flags {
    /// The options of the nearest `jack.flags`: in this directory, or in one
    /// above. None without such a file.
    pub fn near(dir: &Path) -> Result<Option<Flags>, String> {
        let Some((file, text)) = Flags::file_near(dir) else { return Ok(None) };
        let above = file.parent().unwrap_or(dir);
        Flags::parse(&text, above).map(Some).map_err(|e| format!("{}:{e}", file.display()))
    }

    /// The nearest `jack.flags`, and its text.
    pub fn file_near(dir: &Path) -> Option<(PathBuf, String)> {
        let dir = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
        let files = dir.ancestors().map(|above| above.join(FLAGS));
        files.into_iter().find_map(|file| std::fs::read_to_string(&file).ok().map(|text| (file, text)))
    }

    fn parse(text: &str, dir: &Path) -> Result<Flags, String> {
        let mut flags = Flags::default();
        let mut named = Vec::new();
        for (i, line) in text.lines().enumerate() {
            let line = without_comment(line).trim();
            if line.is_empty() {
                continue;
            }
            let (option, value) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
            let at = |e: String| format!("{}: {e}", i + 1);
            if option == "--examples" && value.is_empty() {
                flags.examples = true;
                continue;
            }
            let value = value.trim();
            let value = (!value.is_empty()).then_some(value);
            flags.set(option, value, dir, &mut named).map_err(at)?;
        }
        Ok(flags)
    }

    /// Sets one option. `named` has the build options that the same file, or
    /// the command line, gives: each is given once, but the command line's
    /// replace those of the file.
    pub fn set(
        &mut self,
        option: &str,
        value: Option<&str>,
        dir: &Path,
        named: &mut Vec<String>,
    ) -> Result<(), String> {
        let build = &mut self.setup.build;
        match (option, value) {
            ("--with", Some(path)) => self.with.push(normal(&dir.join(path))),
            ("--target", Some(name)) => {
                self.setup.target = target(name).ok_or_else(|| format!("unknown target {name}: host or qemu-a72"))?;
            }
            ("--option", Some(text)) => {
                let (name, value) = text.split_once('=').unwrap_or((text, "true"));
                let (name, value) = (name.trim(), value.trim());
                if !is_name(name) {
                    return Err(format!("--option {name}: an option's name is written like a variable's"));
                }
                if named.iter().any(|n| n == name) {
                    return Err(format!("--option {name} is given twice"));
                }
                named.push(name.to_string());
                build.options.retain(|(n, _)| n != name);
                build.options.push((name.to_string(), Build::read_option(value)));
            }
            ("--checked" | "--unchecked", None) => build.checked = option == "--checked",
            ("--assertions" | "--no-assertions", None) => build.assertions = option == "--assertions",
            ("--soft-float" | "--no-soft-float", None) => build.soft_float = option == "--soft-float",
            ("--comptime-limit", Some(text)) => {
                // `@build.comptime_limit` is a usize, on every target.
                let limit = text.replace('_', "").parse::<u32>().ok().filter(|n| *n > 0);
                build.comptime_limit = limit
                    .ok_or_else(|| format!("--comptime-limit {text}: expected a number of calls, above 0"))?
                    .into();
            }
            (_, Some(_)) if self.clone().set(option, None, dir, &mut Vec::new()).is_ok() => {
                return Err(format!("{option} takes no value"));
            }
            _ => return Err(format!("expected {EXPECTED}")),
        }
        Ok(())
    }

    /// The modules that `--with` adds.
    pub fn modules(&self) -> Result<Vec<SourceFile>, Vec<String>> {
        let mut files = Vec::new();
        for path in &self.with {
            if path.is_dir() {
                files.extend(modules(path)?);
            } else if path.extension().is_some_and(|e| e == "jack") {
                let text = std::fs::read_to_string(path).map_err(|e| vec![format!("{}: {e}", path.display())])?;
                let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                files.push(SourceFile { name, path: path.display().to_string(), text });
            } else if !is_c(path) || !path.exists() {
                let what = "a directory, or a .jack, .c, .o or .a file";
                return Err(vec![format!("{}: --with takes {what}", path.display())]);
            }
        }
        Ok(files)
    }

    /// The C files that `--with` adds, with the objects and the libraries of
    /// C code: those are listed one by one, a directory only has sources.
    pub fn c_files(&self) -> Result<Vec<PathBuf>, Vec<String>> {
        let mut files = Vec::new();
        for path in &self.with {
            if path.is_dir() {
                files.extend(c_files(path)?);
            } else if is_c(path) {
                files.push(path.clone());
            }
        }
        Ok(files)
    }
}

fn is_c(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "c") || is_object(path)
}

/// A line up to its comment; a `#` inside quotes is text.
fn without_comment(line: &str) -> &str {
    let mut quoted = false;
    for (i, c) in line.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '#' if !quoted => return &line[..i],
            _ => {}
        }
    }
    line
}

/// Whether `@build.options.` can be followed by this name.
fn is_name(name: &str) -> bool {
    let start = |c: char| c.is_ascii_alphabetic() || c == '_';
    name.starts_with(start) && name.chars().all(|c| start(c) || c.is_ascii_digit()) && !KEYWORDS.contains(&name)
}

/// A path without `.` and `..`, as errors show it.
fn normal(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir if matches!(out.components().next_back(), Some(Component::Normal(_))) => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}

/// A file or a directory that gets another path: the old one, the new one.
pub type Move = (PathBuf, PathBuf);

/// The new path of what is moved, or is in a directory that is.
pub fn moved_path(path: &Path, moves: &[Move]) -> Option<PathBuf> {
    moves.iter().find_map(|(from, to)| {
        let rest = path.strip_prefix(from).ok()?;
        Some(if rest.as_os_str().is_empty() { to.clone() } else { to.join(rest) })
    })
}

/// The paths of a jack.flags to change when files or directories move, itself
/// among them: where they are in its text, and their new text.
pub fn moved_flags(text: &str, dir: &Path, moves: &[Move]) -> Vec<(Span, String)> {
    let new_dir = moved_path(dir, moves).unwrap_or_else(|| dir.to_path_buf());
    let mut out = Vec::new();
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let at = start;
        start += line.len();
        let Some(value) = without_comment(line).trim().strip_prefix("--with").map(str::trim) else { continue };
        let old = normal(&dir.join(value));
        let new = moved_path(&old, moves).unwrap_or_else(|| old.clone());
        // However it is written, a path that leads to the same place stays.
        let (before, written) = match Path::new(value).is_absolute() {
            true => (old, new),
            false => (relative(dir, &old), relative(&new_dir, &new)),
        };
        if before != written && !value.is_empty() {
            let at = at + line.find(value).unwrap_or(0);
            out.push((Span::new(at, at + value.len()), written.display().to_string()));
        }
    }
    out
}

/// A path from a directory: `../boards/host`.
fn relative(dir: &Path, path: &Path) -> PathBuf {
    let same = dir.components().zip(path.components()).take_while(|(a, b)| a == b).count();
    let up = dir.components().skip(same).map(|_| std::path::Component::ParentDir);
    let out: PathBuf = up.chain(path.components().skip(same)).collect();
    if out.as_os_str().is_empty() { ".".into() } else { out }
}

/// The directory of the program a file belongs to: the nearest one, from the
/// file's, that has a main.jack.
pub fn program_of(file: &Path) -> Option<PathBuf> {
    file.ancestors().skip(1).find(|dir| dir.join("main.jack").is_file()).map(Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sema::ty::Const;

    #[test]
    fn flags() {
        let dir = Path::new("/a/b");
        let flags = Flags::parse("# a board\n--with ../boards/x\n--with y.jack # one\n\n--target qemu-a72\n", dir);
        let with = vec![PathBuf::from("/a/boards/x"), PathBuf::from("/a/b/y.jack")];
        assert_eq!(flags, Ok(Flags { with, setup: ty::A72.into(), examples: false }));
        assert!(Flags::parse("--with\n", dir).unwrap_err().starts_with("1: expected --with PATH"));
        assert!(Flags::parse("\n--target z80", dir).unwrap_err().starts_with("2: unknown target z80"));
    }

    /// Only the paths that lead elsewhere change, however they are written.
    #[test]
    fn moved_paths() {
        let text = "--with ../q/more # x\n--with ../lib/a.jack\n--with /lib/a.jack\n--with .\n--target qemu-a72\n";
        let moved = |from: &str, to: &str| -> Vec<String> {
            let places = moved_flags(text, Path::new("/q"), &[(from.into(), to.into())]);
            places.into_iter().map(|(span, new)| format!("{} -> {new}", &text[span.start..span.end])).collect()
        };
        assert_eq!(moved("/q/other.jack", "/q/another.jack"), Vec::<String>::new());
        assert_eq!(
            moved("/lib/a.jack", "/lib/b.jack"),
            ["../lib/a.jack -> ../lib/b.jack", "/lib/a.jack -> /lib/b.jack"]
        );
        assert_eq!(moved("/q/more", "/more"), ["../q/more -> ../more"]);
        assert_eq!(moved("/q", "/r"), Vec::<String>::new());
        assert_eq!(moved("/q", "/s/q"), ["../lib/a.jack -> ../../lib/a.jack"]);
    }

    #[test]
    fn build_options() {
        let parse = |text: &str| Flags::parse(text, Path::new("/a")).map(|f| f.setup.build);
        let build = parse(
            "--option board=lx2160a\n--option version = 0x10 # sixteen\n--option trace\n--option low=-1\n\
             --option name=\"12 # not a comment\"\n--option empty=\n--unchecked\n--no-assertions\n--comptime-limit 5_000",
        )
        .unwrap();
        let text = |t: &str| Const::Str(t.into());
        assert_eq!(build.option("board"), Some(&text("lx2160a")));
        assert_eq!(build.option("version"), Some(&Const::Int(16)));
        assert_eq!(build.option("trace"), Some(&Const::Bool(true)));
        assert_eq!(build.option("low"), Some(&Const::Int(-1)));
        assert_eq!(build.option("name"), Some(&text("12 # not a comment")));
        assert_eq!(build.option("empty"), Some(&text("")));
        assert_eq!((build.checked, build.assertions, build.comptime_limit), (false, false, 5000));
        for (wrong, message) in [
            ("--option a=1\n--option a=2", "2: --option a is given twice"),
            ("--option 2x=1", "written like a variable's"),
            ("--option in=1", "written like a variable's"),
            ("--unchecked yes", "--unchecked takes no value"),
            ("--comptime-limit 0", "expected a number of calls"),
            ("--option", "expected --with PATH"),
        ] {
            assert!(parse(wrong).unwrap_err().contains(message), "{wrong}");
        }
    }

    /// The command line's options replace those of the file.
    #[test]
    fn options_over_a_file() {
        let mut flags = Flags::parse("--option board=a\n--option level=1\n--unchecked", Path::new("/a")).unwrap();
        let mut named = Vec::new();
        for (option, value) in [("--option", Some("board=b")), ("--checked", None)] {
            flags.set(option, value, Path::new(""), &mut named).unwrap();
        }
        let build = flags.setup.build;
        assert_eq!(build.options, [("level".into(), Const::Int(1)), ("board".into(), Const::Str(b"b".to_vec()))]);
        assert!(build.checked);
    }
}
