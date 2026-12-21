//! What goes into a program besides its directory: the options of the command
//! line, or those a `jack.flags` file keeps for the programs under it.
//!
//! `jack.flags` has one option a line, `--with PATH` or `--target NAME`, and
//! comments after `#`. Its paths are relative to its own directory.
//! `--examples` says that each file there is an example of the reference, on
//! its own.

use std::path::{Path, PathBuf};

use crate::build::{c_files, modules, target};
use crate::sema::SourceFile;
use crate::sema::ty::{self, Target};

pub const FLAGS: &str = "jack.flags";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Flags {
    /// Directories, or single `.jack` and `.c` files.
    pub with: Vec<PathBuf>,
    pub target: Target,
    pub examples: bool,
}

impl Default for Flags {
    fn default() -> Flags {
        Flags { with: Vec::new(), target: ty::HOST, examples: false }
    }
}

impl Flags {
    /// The options of the nearest `jack.flags`: in this directory, or in one
    /// above. None without such a file.
    pub fn near(dir: &Path) -> Result<Option<Flags>, String> {
        let dir = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
        for above in dir.ancestors() {
            let file = above.join(FLAGS);
            if let Ok(text) = std::fs::read_to_string(&file) {
                return Flags::parse(&text, above).map(Some).map_err(|e| format!("{}:{e}", file.display()));
            }
        }
        Ok(None)
    }

    fn parse(text: &str, dir: &Path) -> Result<Flags, String> {
        let mut flags = Flags::default();
        for (i, line) in text.lines().enumerate() {
            let line = line.split('#').next().unwrap_or_default().trim();
            let (option, value) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
            let value = value.trim();
            match option {
                "" => {}
                "--with" if !value.is_empty() => flags.with.push(normal(&dir.join(value))),
                "--target" => {
                    flags.target =
                        target(value).ok_or_else(|| format!("{}: unknown target {value}: host or qemu-a72", i + 1))?;
                }
                "--examples" if value.is_empty() => flags.examples = true,
                _ => return Err(format!("{}: expected --with PATH, --target NAME or --examples", i + 1)),
            }
        }
        Ok(flags)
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
            } else if !path.extension().is_some_and(|e| e == "c") || !path.exists() {
                return Err(vec![format!("{}: --with takes a directory, a .jack or a .c file", path.display())]);
            }
        }
        Ok(files)
    }

    /// The C files that `--with` adds.
    pub fn c_files(&self) -> Result<Vec<PathBuf>, Vec<String>> {
        let mut files = Vec::new();
        for path in &self.with {
            if path.is_dir() {
                files.extend(c_files(path)?);
            } else if path.extension().is_some_and(|e| e == "c") {
                files.push(path.clone());
            }
        }
        Ok(files)
    }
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

/// The directory of the program a file belongs to: the nearest one, from the
/// file's, that has a main.jack.
pub fn program_of(file: &Path) -> Option<PathBuf> {
    file.ancestors().skip(1).find(|dir| dir.join("main.jack").is_file()).map(Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags() {
        let dir = Path::new("/a/b");
        let flags = Flags::parse("# a board\n--with ../boards/x\n--with y.jack # one\n\n--target qemu-a72\n", dir);
        let with = vec![PathBuf::from("/a/boards/x"), PathBuf::from("/a/b/y.jack")];
        assert_eq!(flags, Ok(Flags { with, target: ty::A72, examples: false }));
        assert_eq!(Flags::parse("--with\n", dir).unwrap_err(), "1: expected --with PATH, --target NAME or --examples");
        assert!(Flags::parse("\n--target z80", dir).unwrap_err().starts_with("2: unknown target z80"));
    }
}
