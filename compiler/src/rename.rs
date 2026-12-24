//! Every use of a name, and giving it another one.
//!
//! A file can be in several programs, and in each a name can refer to another
//! declaration, so all those that have the file are read. A new name is only
//! given when nothing else changes: the programs are read again with it, and
//! each of their names must refer to the same declaration as before.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use crate::examples;
use crate::names::{Names, Target, identifiers};
use crate::sema::ty::Setup;
use crate::sema::{SourceFile, examine};
use crate::source::{Source, Span};
use crate::token::KEYWORDS;

/// What is read as a whole: a program, or an example of the reference.
pub struct Unit {
    /// Its directory, or its file.
    pub path: PathBuf,
    pub files: Vec<SourceFile>,
    /// None for an example.
    pub setup: Option<Setup>,
}

/// A place in a file, by its path: relative for the standard library.
pub type Place = (String, Span);

/// The places to change in each file, all to the same text.
pub type Edits = BTreeMap<String, BTreeSet<(usize, usize)>>;

/// Words that are an annotation before a declaration, and names elsewhere.
const ANNOTATIONS: &[&str] =
    &["align", "big", "byte_order", "calls", "interrupt", "keeps", "little", "padded", "region", "stack", "unmaskable"];

impl Unit {
    pub fn has(&self, path: &str) -> bool {
        self.files.iter().any(|f| f.path == path)
    }

    /// Its names, unless it has an error of syntax, and all its errors.
    pub fn read(&self) -> (Option<Names>, Vec<String>) {
        let Some(setup) = &self.setup else {
            let file = &self.files[0];
            let (diags, _, names) = examples::diagnose(&Source::new(file.path.clone(), file.text.clone()));
            return (Some(names), diags.into_iter().map(|d| d.message).collect());
        };
        let (errors, names) = examine(&self.files, setup);
        let shown = |path: &str| Path::new(path).file_name().unwrap_or_default().to_string_lossy().into_owned();
        (names, errors.iter().map(|e| format!("{}:{}: {}", shown(&e.path), e.start.0 + 1, e.message)).collect())
    }

    fn renamed(&self, edits: &Edits, name: &str) -> Unit {
        let files = self.files.iter().map(|f| SourceFile {
            name: f.name.clone(),
            path: f.path.clone(),
            text: edits.get(&f.path).map_or_else(|| f.text.clone(), |places| apply(&f.text, places, name)),
        });
        Unit { path: self.path.clone(), files: files.collect(), setup: self.setup.clone() }
    }
}

pub fn apply(text: &str, places: &BTreeSet<(usize, usize)>, name: &str) -> String {
    let mut out = String::new();
    let mut last = 0;
    for (start, end) in places {
        out += &text[last..*start];
        out += name;
        last = *end;
    }
    out + &text[last..]
}

fn place(names: &Names, target: Target) -> Place {
    (names.files[target.file].path.clone(), target.span)
}

/// A place for a message: `board.jack:12`.
fn shown(path: &str, text: &str, offset: usize) -> String {
    let line = text[..offset].bytes().filter(|b| *b == b'\n').count() + 1;
    format!("{}:{line}", Path::new(path).file_name().unwrap_or_default().to_string_lossy())
}

/// Every place that refers to one of these declarations.
pub fn uses(names: &Names, of: &[Place]) -> Vec<Place> {
    let mut out = Vec::new();
    for file in &names.files {
        for ((start, end), targets) in &file.uses {
            if targets.iter().any(|t| of.contains(&place(names, *t))) {
                out.push((file.path.clone(), Span::new(*start, *end)));
            }
        }
    }
    out
}

/// What can have another name.
pub struct Renamed {
    /// The name asked about, and its text.
    pub span: Span,
    pub name: String,
    pub declared: Place,
    /// Only its own function sees it.
    pub local: bool,
}

/// The declaration of the name at an offset, when it can have another name, or
/// why it cannot.
pub fn renamed(names: &Names, file: usize, offset: usize) -> Result<Renamed, String> {
    let Some((span, targets)) = names.at(file, offset) else { return Err("there is no name to change here".into()) };
    let text = &names.files[file].text[span.start..span.end];
    let [target] = targets else {
        return Err(match targets {
            [] => format!("{text} is provided by the language"),
            _ => format!("{text} refers to several declarations here: rename one where it is declared"),
        });
    };
    let of = &names.files[target.file];
    if target.span.start == target.span.end {
        return Err("a module has the name of its file: rename the file, and its imports".into());
    }
    if !Path::new(&of.path).has_root() {
        return Err(format!("{text} is declared by the standard library"));
    }
    if let Some(why) = of.fixed.get(&target.span.start) {
        return Err(why.clone());
    }
    let name = of.text[target.span.start..target.span.end].to_string();
    let Some(at) = part(text, span, &name) else {
        return Err(if is_name(&name) {
            format!("{text} is computed: rename {name} where it is written")
        } else {
            format!("{name} is not a name that can change")
        });
    };
    let local = !of.paths.contains_key(&target.span.start);
    Ok(Renamed { span: at, name, declared: place(names, *target), local })
}

/// Where a use has the name itself: all of it, or what is between the quotes of
/// `x.@("name")`. None when it computes it.
fn part(text: &str, span: Span, name: &str) -> Option<Span> {
    if !is_name(name) {
        return None;
    }
    if text == name {
        return Some(span);
    }
    (text.strip_prefix('"')?.strip_suffix('"')? == name).then(|| Span::new(span.start + 1, span.end - 1))
}

pub fn is_name(text: &str) -> bool {
    let start = |c: char| c.is_ascii_alphabetic() || c == '_';
    text.starts_with(start)
        && text.chars().all(|c| start(c) || c.is_ascii_digit())
        && text != "_"
        && !KEYWORDS.contains(&text)
}

/// The changes that give the name at a place another one, in every program that
/// has it, or why it cannot be done.
pub fn rename(units: &[Unit], file: &str, offset: usize, new: &str) -> Result<(Edits, Renamed), String> {
    if !is_name(new) {
        return Err(format!("`{new}` is not a name: letters, digits and _, and not a keyword"));
    }
    let mut read: BTreeMap<usize, (Names, Vec<String>)> = BTreeMap::new();
    let mut found: Option<Renamed> = None;
    let mut edits = Edits::new();
    let mut files = HashSet::from([file.to_string()]);
    // An edit can be in a file that other programs have too.
    while let Some(i) = (0..units.len()).find(|i| !read.contains_key(i) && files.iter().any(|f| units[*i].has(f))) {
        let unit = &units[i];
        let program = unit.path.display();
        let (Some(names), errors) = unit.read() else {
            let first = unit.read().1.into_iter().next().unwrap_or_default();
            return Err(format!("{program} cannot be read: {first}"));
        };
        if let Some(number) = names.files.iter().position(|f| f.path == file) {
            let here = renamed(&names, number, offset)?;
            match &found {
                Some(first) if first.declared != here.declared => {
                    return Err(format!("{} refers to another declaration in {program}", here.name));
                }
                Some(_) => {}
                None => {
                    files.insert(here.declared.0.clone());
                    found = Some(here);
                }
            }
        }
        let Some(of) = &found else { return Err("this file is not in a program".into()) };
        for f in &names.files {
            for ((start, end), targets) in &f.uses {
                if !targets.iter().any(|t| place(&names, *t) == of.declared) {
                    continue;
                }
                let at = shown(&f.path, &f.text, *start);
                if targets.len() > 1 {
                    return Err(format!("at {at}, {} can be another declaration too", of.name));
                }
                if !Path::new(&f.path).has_root() {
                    return Err(format!("the standard library uses {}, at {at}", of.name));
                }
                if let Some(span) = part(&f.text[*start..*end], Span::new(*start, *end), &of.name) {
                    edits.entry(f.path.clone()).or_default().insert((span.start, span.end));
                    files.insert(f.path.clone());
                }
            }
        }
        read.insert(i, (names, errors));
    }
    let Some(of) = found else { return Err("no program has this file".into()) };
    if new == of.name {
        return Ok((Edits::new(), of));
    }
    for (i, (names, _)) in &read {
        unknown(names, &of.name, &units[*i])?;
    }
    for (i, (names, errors)) in &read {
        let unit = units[*i].renamed(&edits, new);
        let program = unit.path.display();
        let (after, now) = unit.read();
        if now.len() > errors.len() || after.is_none() {
            let error = now.iter().find(|e| !errors.contains(e)).or(now.first()).cloned().unwrap_or_default();
            return Err(format!("{new} would be an error in {program}: {error}"));
        }
        same(names, &after.unwrap_or_default(), &edits, new)
            .map_err(|at| format!("with {new}, the name at {at} would refer to something else in {program}"))?;
    }
    Ok((edits, of))
}

/// Refuses when the program has this name where nothing says what it is, such
/// as in the branch of a `comptime if` that is not taken.
fn unknown(names: &Names, name: &str, unit: &Unit) -> Result<(), String> {
    for (i, file) in names.files.iter().enumerate().filter(|(_, f)| unit.has(&f.path)) {
        for (_, span) in identifiers(&file.text).into_iter().filter(|(n, _)| n == name) {
            let annotation = ANNOTATIONS.contains(&name) && !file.text[..span.start].ends_with('.');
            if !annotation && names.at(i, span.start).is_none() {
                let at = shown(&file.path, &file.text, span.start);
                return Err(format!(
                    "{name} is also at {at}, where the compiler does not know what it is: the code is not in this \
                     program, or has an error"
                ));
            }
        }
    }
    Ok(())
}

/// Whether each name refers to the same declaration in both: if not, where.
fn same(before: &Names, after: &Names, edits: &Edits, new: &str) -> Result<(), String> {
    let nothing = BTreeSet::new();
    let moved = |path: &str, offset: usize, ends: bool| {
        let places = edits.get(path).unwrap_or(&nothing);
        // An edit that ends here has moved an end, not a start.
        let past = places.iter().filter(|(_, end)| *end < offset || *end == offset && ends);
        past.fold(offset, |at, (start, end)| at + new.len() - (end - start))
    };
    let all = |names: &Names, moves: bool| {
        let at = |path: &str, span: Span| match moves {
            true => (path.to_string(), moved(path, span.start, false), moved(path, span.end, span.end > span.start)),
            false => (path.to_string(), span.start, span.end),
        };
        let mut out = BTreeMap::new();
        for file in &names.files {
            for ((start, end), targets) in &file.uses {
                let targets: BTreeSet<_> = targets.iter().map(|t| at(&names.files[t.file].path, t.span)).collect();
                out.insert(at(&file.path, Span::new(*start, *end)), targets);
            }
        }
        out
    };
    let (expected, found) = (all(before, true), all(after, false));
    let different = expected.iter().find(|(at, targets)| found.get(*at) != Some(targets)).map(|(at, _)| at);
    match different.or_else(|| found.keys().find(|at| !expected.contains_key(*at))) {
        None => Ok(()),
        Some((path, start, _)) => {
            let text = after.files.iter().find(|f| f.path == *path).map_or("", |f| &f.text);
            Err(shown(path, text, (*start).min(text.len())))
        }
    }
}
