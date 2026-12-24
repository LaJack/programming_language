//! Every use of a name, and giving it another one.
//!
//! A file can be in several programs, and in each a name can refer to another
//! declaration, so all those that have the file are read. A new name is only
//! given when nothing else changes: the programs are read again with it, and
//! each of their names must refer to the same declaration as before.
//!
//! A module has the name of its file: another name for it moves the file, and
//! changes the imports and the uses in the same way.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::examples;
use crate::lexer::lex;
use crate::names::{File, Names, Target, identifiers};
use crate::project::{Move, moved_path};
use crate::sema::ty::Setup;
use crate::sema::{SourceFile, examine};
use crate::source::{Source, Span};
use crate::token::{KEYWORDS, Tok};

/// What is read as a whole: a program, or an example of the reference.
pub struct Unit {
    /// Its directory, or its file.
    pub path: PathBuf,
    pub files: Vec<SourceFile>,
    /// None for an example.
    pub setup: Option<Setup>,
    /// What its jack.flags adds: a file given by itself is a module with the
    /// name of the file, wherever it is.
    pub with: Vec<PathBuf>,
}

/// A place in a file, by its path: relative for the standard library.
pub type Place = (String, Span);

/// The places to change in a file, with their new text.
pub type Places = BTreeMap<(usize, usize), String>;

/// The places to change in each file.
pub type Edits = BTreeMap<String, Places>;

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

    /// The program once these changes are made.
    pub fn changed(&self, edits: &Edits, moves: &[Move]) -> Unit {
        let files = self.files.iter().map(|f| SourceFile {
            name: self.module_after(f, moves).unwrap_or_else(|| f.name.clone()),
            path: path_after(&f.path, moves),
            text: edits.get(&f.path).map_or_else(|| f.text.clone(), |places| apply(&f.text, places)),
        });
        Unit { path: self.path.clone(), files: files.collect(), setup: self.setup.clone(), with: self.with.clone() }
    }

    /// The name of a file's module once files have moved: none when it is not
    /// in the program any more.
    fn module_after(&self, file: &SourceFile, moves: &[Move]) -> Option<String> {
        let path = Path::new(&file.path);
        let Some(to) = moved_path(path, moves).filter(|_| self.setup.is_some()) else { return Some(file.name.clone()) };
        if self.with.iter().any(|w| w == path) {
            return Some(to.file_stem()?.to_string_lossy().into_owned());
        }
        // The directory that the module's name counts from can move too, and
        // the file can go to another one of the program.
        let base = path.ancestors().nth(file.name.split('.').count())?;
        let roots = [base, &self.path].into_iter().chain(self.with.iter().map(PathBuf::as_path));
        let within = |root: &Path| {
            let root = moved_path(root, moves).unwrap_or_else(|| root.to_path_buf());
            to.strip_prefix(root).ok().filter(|name| !name.as_os_str().is_empty()).map(|name| name.with_extension(""))
        };
        let name = roots.into_iter().find_map(within)?;
        Some(name.to_string_lossy().replace(['/', '\\'], "."))
    }
}

fn path_after(path: &str, moves: &[Move]) -> String {
    moved_path(Path::new(path), moves).map_or_else(|| path.to_string(), |to| to.display().to_string())
}

pub fn apply(text: &str, places: &Places) -> String {
    let mut out = String::new();
    let mut last = 0;
    for ((start, end), name) in places {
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

/// An `import`, wherever it is: in a branch that is not taken too.
struct Import {
    path: Vec<(String, Span)>,
    alias: Option<(String, Span)>,
}

impl Import {
    fn module(&self) -> String {
        self.path.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>().join(".")
    }

    /// The name that the file uses.
    fn bound(&self) -> &(String, Span) {
        self.alias.as_ref().unwrap_or(&self.path[self.path.len() - 1])
    }
}

fn imports(text: &str) -> Vec<Import> {
    let mut out = Vec::new();
    let mut tokens = lex(text, 0, text.len(), &mut Vec::new()).into_iter().peekable();
    while let Some(token) = tokens.next() {
        if token.tok != Tok::Kw("import") {
            continue;
        }
        let mut import = Import { path: Vec::new(), alias: None };
        let mut renamed = false;
        while let Some(token) = tokens.next_if(|t| matches!(t.tok, Tok::Ident(_) | Tok::P(".") | Tok::Kw("as"))) {
            match token.tok {
                Tok::Ident(name) if renamed => import.alias = Some((name, token.span)),
                Tok::Ident(name) => import.path.push((name, token.span)),
                Tok::Kw(_) => renamed = true,
                _ => {}
            }
        }
        if !import.path.is_empty() {
            out.push(import);
        }
    }
    out
}

/// Whether a text imports a module whose name ends with this one.
pub fn imports_one(text: &str, name: &str) -> bool {
    imports(text).iter().any(|i| i.path.iter().any(|(n, _)| n == name))
}

/// Where the names of modules are in the imports: those have no scope.
fn in_imports(text: &str) -> HashSet<usize> {
    imports(text).iter().flat_map(|i| i.path.iter().map(|(_, span)| span.start)).collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum What {
    /// Declared at this place.
    Declared(Place),
    /// The name that an import gives to a module, at this place.
    Alias(Place),
    /// A module's file, or a directory of modules.
    Module(PathBuf),
}

/// What can have another name.
#[derive(Debug)]
pub struct Renamed {
    /// The name asked about, and its text.
    pub span: Span,
    pub name: String,
    pub what: What,
    /// Only its own function, or its own file, sees it.
    pub local: bool,
}

/// What to change to give a name.
#[derive(Debug)]
pub struct Change {
    pub edits: Edits,
    pub of: Renamed,
    /// The file or the directory that gets the name, for a module.
    pub moved: Option<Move>,
}

/// The module that an import names, or a directory of its path.
fn module_named(names: &Names, import: &Import, segment: usize) -> Result<Renamed, String> {
    let (name, span) = import.path[segment].clone();
    let full = import.module();
    if import.path[0].0 == "std" {
        let last = segment + 1 == import.path.len();
        let help = if last { ": `as` in its import gives it another name here" } else { "" };
        return Err(format!("{name} is of the standard library{help}"));
    }
    let mut files = names.files.iter().filter(|f| Path::new(&f.path).has_root());
    let file = files.find(|f| f.modules.iter().any(|(_, m)| *m == full));
    let path = file.and_then(|f| Path::new(&f.path).ancestors().nth(import.path.len() - 1 - segment));
    let Some(path) = path else { return Err(format!("there is no module `{full}`")) };
    if path.file_stem().is_none_or(|stem| *stem != *name) {
        return Err(format!("{name} is not the name of a file: an example says it on a line, `// {name}.jack`"));
    }
    Ok(Renamed { span, name, what: What::Module(path.to_path_buf()), local: false })
}

/// The declaration of the name at an offset, when it can have another name, or
/// why it cannot.
pub fn renamed(names: &Names, file: usize, offset: usize) -> Result<Renamed, String> {
    let content = &names.files[file].text;
    let imports = imports(content);
    let inside = |span: Span| span.start <= offset && offset <= span.end;
    let alias = |name: &str, at: Span, of: Span| Renamed {
        span: at,
        name: name.to_string(),
        what: What::Alias((names.files[file].path.clone(), of)),
        local: true,
    };
    for import in &imports {
        if let Some((name, span)) = import.alias.as_ref().filter(|(_, span)| inside(*span)) {
            return Ok(alias(name, *span, *span));
        }
        if let Some(segment) = import.path.iter().position(|(_, span)| inside(*span)) {
            return module_named(names, import, segment);
        }
    }
    let Some((span, targets)) = names.at(file, offset) else { return Err("there is no name to change here".into()) };
    let text = &content[span.start..span.end];
    let [target] = targets else {
        return Err(match targets {
            [] => format!("{text} is provided by the language"),
            _ => format!("{text} refers to several declarations here: rename one where it is declared"),
        });
    };
    let of = &names.files[target.file];
    if is_module(target) {
        let named = |i: &&Import| i.bound().0 == text && of.modules.iter().any(|(_, m)| *m == i.module());
        let import = imports.iter().find(named).ok_or_else(|| format!("no import gives {text} here"))?;
        return match &import.alias {
            Some((name, at)) => Ok(alias(name, span, *at)),
            None => Ok(Renamed { span, ..module_named(names, import, import.path.len() - 1)? }),
        };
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
    Ok(Renamed { span: at, name, what: What::Declared(place(names, *target)), local })
}

/// A module is declared by its whole file: its place is empty.
fn is_module(target: &Target) -> bool {
    target.span.start == target.span.end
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
pub fn rename(units: &[Unit], file: &str, offset: usize, new: &str) -> Result<Change, String> {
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
        let (names, errors) = unit.known()?;
        if let Some(number) = names.files.iter().position(|f| f.path == file) {
            let here = renamed(&names, number, offset)?;
            if let What::Module(path) = &here.what {
                let end = if path.extension().is_some_and(|e| e == "jack") { ".jack" } else { "" };
                let moved = (path.clone(), path.with_file_name(format!("{new}{end}")));
                let edits =
                    if new == here.name { Edits::new() } else { relocate(units, std::slice::from_ref(&moved))? };
                return Ok(Change { edits, moved: (new != here.name).then_some(moved), of: here });
            }
            match &found {
                Some(first) if first.what != here.what => {
                    return Err(format!("{} refers to another declaration in {program}", here.name));
                }
                Some(_) => {}
                None => {
                    if let What::Declared((path, _)) = &here.what {
                        files.insert(path.clone());
                    }
                    found = Some(here);
                }
            }
        }
        let Some(of) = &found else { return Err("this file is not in a program".into()) };
        for f in &names.files {
            let of_modules = in_imports(&f.text);
            for ((start, end), targets) in &f.uses {
                let refers = match &of.what {
                    What::Declared(declared) => targets.iter().any(|t| place(&names, *t) == *declared),
                    What::Alias((path, _)) => {
                        let named = f.path == *path && f.text[*start..*end] == of.name && !of_modules.contains(start);
                        named && targets.iter().any(is_module)
                    }
                    What::Module(_) => false,
                };
                if !refers {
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
                    edits.entry(f.path.clone()).or_default().insert((span.start, span.end), new.to_string());
                    files.insert(f.path.clone());
                }
            }
        }
        if let What::Alias((path, span)) = &of.what
            && unit.has(path)
        {
            edits.entry(path.clone()).or_default().insert((span.start, span.end), new.to_string());
        }
        read.insert(i, (names, errors));
    }
    let Some(of) = found else { return Err("no program has this file".into()) };
    if new == of.name {
        return Ok(Change { edits: Edits::new(), of, moved: None });
    }
    for (i, (names, errors)) in &read {
        let sees = |f: &File| match &of.what {
            What::Alias((path, _)) => f.path == *path,
            _ => units[*i].has(&f.path),
        };
        unknown(names, &of.name, sees)?;
        units[*i].stays(names, errors, &edits, &[], new)?;
    }
    Ok(Change { edits, of, moved: None })
}

/// The changes that keep the programs as they are when files or directories
/// move: in the imports of their modules, and where those are used. Or why
/// nothing can.
pub fn relocate(units: &[Unit], moves: &[Move]) -> Result<Edits, String> {
    let mut edits = Edits::new();
    let mut files: HashSet<String> = HashSet::new();
    let moves_one = |unit: &Unit| unit.files.iter().any(|f| moved_path(Path::new(&f.path), moves).is_some());
    let mut seen = BTreeSet::new();
    // An edit can be in a file that other programs have too.
    while let Some(i) = (0..units.len())
        .find(|i| !seen.contains(i) && (moves_one(&units[*i]) || files.iter().any(|f| units[*i].has(f))))
    {
        seen.insert(i);
        let unit = &units[i];
        let program = unit.path.display();
        // The new name of each module that changes: none when it leaves.
        let mut renamed: HashMap<&str, Option<String>> = HashMap::new();
        let mut taken: HashSet<String> = HashSet::new();
        for file in &unit.files {
            let to = unit.module_after(file, moves);
            if to.as_ref() == Some(&file.name) {
                taken.insert(file.name.clone());
                continue;
            }
            if file.name == "main" {
                return Err(format!("{program} is a program because it has a main.jack"));
            }
            renamed.insert(&file.name, to);
        }
        for name in renamed.values().flatten() {
            if let Some(part) = name.split('.').find(|part| !is_name(part)) {
                return Err(format!("`{part}` cannot name a module: letters, digits and _, and not a keyword"));
            }
            if name == "main" || name.ends_with(".main") {
                return Err("a main.jack is where a program starts".into());
            }
            if name == "std" || name.starts_with("std.") {
                return Err("std is the standard library".into());
            }
            if !taken.insert(name.clone()) {
                return Err(format!("{program} has a module {name} already"));
            }
        }
        let mut names = None;
        for file in &unit.files {
            let mut change = |span: Span, new: &str| {
                let places = edits.entry(file.path.clone()).or_default();
                let known = places.insert((span.start, span.end), new.to_string());
                if known.is_some_and(|k| k != new) {
                    let at = shown(&file.path, &file.text, span.start);
                    return Err(format!("the name at {at} would not be the same in every program"));
                }
                Ok(())
            };
            for import in imports(&file.text) {
                let module = import.module();
                let Some(to) = renamed.get(module.as_str()) else { continue };
                let (last, at) = import.path.last().unwrap();
                let Some(to) = to else {
                    let at = shown(&file.path, &file.text, at.start);
                    return Err(format!("{module} would not be in {program} any more, which imports it at {at}"));
                };
                let parts: Vec<&str> = to.split('.').collect();
                if parts.len() == import.path.len() {
                    for ((_, span), new) in import.path.iter().zip(&parts).filter(|((old, _), new)| old != *new) {
                        change(*span, new)?;
                    }
                } else {
                    // The last name apart, which refers to the module.
                    let before = &to[..to.len() - parts[parts.len() - 1].len()];
                    change(Span::new(import.path[0].1.start, at.start), before)?;
                    if parts[parts.len() - 1] != last {
                        change(*at, parts[parts.len() - 1])?;
                    }
                }
                files.insert(file.path.clone());
                let new = parts[parts.len() - 1];
                if new == last || import.alias.is_some() {
                    continue;
                }
                if names.is_none() {
                    names = Some(unit.known()?.0);
                }
                let names = names.as_ref().unwrap();
                unknown(names, last, |f| f.path == file.path)?;
                let of_modules = in_imports(&file.text);
                for f in names.files.iter().filter(|f| f.path == file.path) {
                    for ((start, end), targets) in &f.uses {
                        let of = |t: &Target| {
                            is_module(t) && names.files[t.file].modules.iter().any(|(_, name)| *name == module)
                        };
                        if f.text[*start..*end] == **last && !of_modules.contains(start) && targets.iter().any(of) {
                            change(Span::new(*start, *end), new)?;
                        }
                    }
                }
            }
        }
    }
    if !edits.is_empty() {
        for unit in seen.iter().map(|i| &units[*i]) {
            let (names, errors) = unit.known()?;
            unit.stays(&names, &errors, &edits, moves, "the new name")?;
        }
    }
    Ok(edits)
}

impl Unit {
    /// Its names and its errors, or why there are none.
    fn known(&self) -> Result<(Names, Vec<String>), String> {
        match self.read() {
            (Some(names), errors) => Ok((names, errors)),
            (None, errors) => {
                let first = errors.into_iter().next().unwrap_or_default();
                Err(format!("{} cannot be read: {first}", self.path.display()))
            }
        }
    }

    /// Refuses the changes when the program has another error with them, or a
    /// name that refers to something else.
    fn stays(&self, names: &Names, errors: &[String], edits: &Edits, moves: &[Move], new: &str) -> Result<(), String> {
        let program = self.path.display();
        let (after, now) = self.changed(edits, moves).read();
        if now.len() > errors.len() || after.is_none() {
            let error = now.iter().find(|e| !errors.contains(e)).or(now.first()).cloned().unwrap_or_default();
            return Err(format!("{new} would be an error in {program}: {error}"));
        }
        same(names, &after.unwrap_or_default(), edits, moves)
            .map_err(|at| format!("with {new}, the name at {at} would refer to something else in {program}"))
    }
}

/// Refuses when the program has this name where nothing says what it is, such
/// as in the branch of a `comptime if` that is not taken.
fn unknown(names: &Names, name: &str, sees: impl Fn(&File) -> bool) -> Result<(), String> {
    for (i, file) in names.files.iter().enumerate().filter(|(_, f)| sees(f)) {
        let of_modules = in_imports(&file.text);
        for (_, span) in identifiers(&file.text).into_iter().filter(|(n, _)| n == name) {
            let annotation = ANNOTATIONS.contains(&name) && !file.text[..span.start].ends_with('.');
            if !annotation && !of_modules.contains(&span.start) && names.at(i, span.start).is_none() {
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
fn same(before: &Names, after: &Names, edits: &Edits, moves: &[Move]) -> Result<(), String> {
    let nothing = Places::new();
    let moved = |path: &str, offset: usize| {
        let past = edits.get(path).unwrap_or(&nothing).iter().filter(|((_, end), _)| *end <= offset);
        past.fold(offset, |at, ((start, end), new)| at + new.len() - (end - start))
    };
    let all = |names: &Names, before: bool| {
        let at = |path: &str, span: Span| match before {
            true => (path_after(path, moves), moved(path, span.start), moved(path, span.end)),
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
