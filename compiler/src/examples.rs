//! The reference's examples as a test suite (see "How to read this
//! reference"): splitting module examples, finding `// error:` lines, and
//! matching them with the compiler's diagnostics.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::diag::Diagnostic;
use crate::parser::{Mode, parse};
use crate::source::Source;

/// What an example says about a line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    /// `// error: ...`: the compiler must report an error on this line.
    Required,
    /// `// error on <target>: ...`: an error on some targets only.
    Conditional,
}

/// The outcome of checking one example.
pub struct Report {
    pub source: Source,
    /// Errors reported on lines that expect none.
    pub unexpected: Vec<Diagnostic>,
    /// Required error lines that nothing reported yet.
    pub pending: Vec<usize>,
    /// Required error lines that were reported.
    pub covered: Vec<usize>,
}

impl Report {
    pub fn is_complete(&self) -> bool {
        self.unexpected.is_empty() && self.pending.is_empty()
    }
}

/// Every example under `dir`, sorted, without the illustrative
/// `*.expanded.jack` files.
pub fn collect(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if path.is_dir() {
                stack.push(path);
            } else if name.ends_with(".jack") && !name.ends_with(".expanded.jack") {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// Whether a line starts a module: `// name.jack`, which may go on after a
/// comma or a colon.
pub fn is_module_marker(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("// ") else { return false };
    let end = rest.find([',', ':']).unwrap_or(rest.len());
    let path = &rest[..end];
    path.ends_with(".jack")
        && path.len() > ".jack".len()
        && path.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'/' | b'.'))
}

/// The byte ranges of the modules of a module example, or None for a
/// snippet.
pub fn module_ranges(source: &Source) -> Option<Vec<(usize, usize)>> {
    let starts: Vec<usize> = (1..=source.line_count())
        .filter(|&line| is_module_marker(source.line_text(line)))
        .map(|line| source.line_start(line))
        .collect();
    if starts.is_empty() {
        return None;
    }
    let ends = starts.iter().skip(1).copied().chain([source.text.len()]);
    Some(starts.iter().copied().zip(ends).collect())
}

/// The lines that end in `// error: ...` or `// error on ...: ...`.
pub fn marked_lines(source: &Source) -> BTreeMap<usize, Mark> {
    let mut marks = BTreeMap::new();
    for line in 1..=source.line_count() {
        let text = source.line_text(line);
        let Some(at) = text.find("// error") else { continue };
        if text[..at].trim().is_empty() {
            continue;
        }
        let rest = &text[at + "// error".len()..];
        if rest.starts_with(':') {
            marks.insert(line, Mark::Required);
        } else if rest.starts_with(" on ") {
            marks.insert(line, Mark::Conditional);
        }
    }
    marks
}

/// Compiles an example as far as the compiler goes, and returns its
/// diagnostics.
pub fn diagnose(source: &Source) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    match module_ranges(source) {
        Some(ranges) => {
            for (start, end) in ranges {
                parse(&source.text, start, end, Mode::Module, &mut diags);
            }
        }
        None => {
            parse(&source.text, 0, source.text.len(), Mode::Snippet, &mut diags);
        }
    }
    diags
}

/// Checks an example: every diagnostic must fall on a marked line, and each
/// required line is either covered or pending.
pub fn check(source: Source) -> Report {
    let marks = marked_lines(&source);
    let diags = diagnose(&source);
    let mut covered = std::collections::BTreeSet::new();
    let mut unexpected = Vec::new();
    for diag in diags {
        let (first, last) = source.lines_of(diag.span);
        let hits: Vec<usize> = marks.range(first..=last).map(|(&line, _)| line).collect();
        if hits.is_empty() {
            unexpected.push(diag);
        } else {
            covered.extend(hits);
        }
    }
    let required = marks.iter().filter(|(_, mark)| **mark == Mark::Required).map(|(&line, _)| line);
    let (covered_lines, pending): (Vec<usize>, Vec<usize>) = required.partition(|line| covered.contains(line));
    Report { source, unexpected, pending, covered: covered_lines }
}

/// Reads and checks one example; its name is relative to `root`.
pub fn check_path(root: &Path, path: &Path) -> std::io::Result<Report> {
    let text = std::fs::read_to_string(path)?;
    let name = path.strip_prefix(root).unwrap_or(path).to_string_lossy().into_owned();
    Ok(check(Source::new(name, text)))
}
