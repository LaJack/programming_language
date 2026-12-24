//! `jackc lsp`: the compiler as a language server, which an editor starts and
//! speaks to on its standard input and output. It checks the program an open
//! file belongs to, with what is typed and not saved yet, and reports the
//! errors where they are. It also says where a name is declared, what its
//! declaration is, what a file declares, what can be written at a place,
//! and what the function called there takes.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::Duration;

use crate::build::{distinct, sources};
use crate::completion::complete;
use crate::diag::Diagnostic;
use crate::examples;
use crate::json::{Json, number, object, text};
use crate::names::{Names, Proposal, Signature, Symbol, Target, identifiers, outline};
use crate::parser::{Mode, parse};
use crate::project::{FLAGS, Flags, Move, moved_flags, moved_path, program_of};
use crate::rename::{self, Change, Edits, Place, Unit};
use crate::sema::{Located, SourceFile, examine, is_library};
use crate::signature::called;
use crate::source::{Source, Span};

/// How long nothing must be typed before a check.
const QUIET: Duration = Duration::from_millis(150);

/// Serves until the editor says to exit; returns the exit status.
pub fn serve(input: impl Read + Send + 'static, output: impl Write + Send + 'static) -> i32 {
    // Checking goes deep in nested code.
    let server = std::thread::Builder::new().stack_size(crate::STACK).spawn(move || {
        let (sender, messages) = channel();
        std::thread::spawn(move || {
            let mut input = std::io::BufReader::new(input);
            while let Some(message) = read(&mut input) {
                if sender.send(message).is_err() {
                    break;
                }
            }
        });
        Server::new(output).run(messages)
    });
    server.ok().and_then(|s| s.join().ok()).unwrap_or(1)
}

/// A message: a header with its length, an empty line, and JSON.
fn read(input: &mut impl BufRead) -> Option<Json> {
    loop {
        let mut length = None;
        loop {
            let mut line = String::new();
            if input.read_line(&mut line).ok()? == 0 {
                return None;
            }
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse::<usize>().ok();
            }
        }
        let mut body = vec![0; length?];
        input.read_exact(&mut body).ok()?;
        if let Some(message) = std::str::from_utf8(&body).ok().and_then(Json::parse) {
            return Some(message);
        }
    }
}

struct Server<W> {
    output: W,
    /// The text of each open file, as the editor has it.
    open: HashMap<PathBuf, String>,
    /// And of each open jack.flags.
    flags: HashMap<PathBuf, String>,
    /// The directories the editor has open.
    folders: Vec<PathBuf>,
    /// The programs checked, by directory, with their files.
    programs: HashMap<PathBuf, HashSet<PathBuf>>,
    /// The files with errors shown, for each program or file checked alone.
    shown: BTreeMap<PathBuf, Errors>,
    /// What the names of each program refer to, or of each example, when it was
    /// last read without a syntax error.
    names: BTreeMap<PathBuf, Names>,
    /// The open files to check once nothing is typed.
    changed: Vec<PathBuf>,
    /// Whether the editor can rename a file when the server asks.
    moves_files: bool,
    /// The last file that it was asked to: it then says that it moves it.
    asked: Option<Move>,
    stopping: bool,
}

impl<W: Write> Server<W> {
    fn new(output: W) -> Server<W> {
        Server {
            output,
            open: HashMap::new(),
            flags: HashMap::new(),
            folders: Vec::new(),
            programs: HashMap::new(),
            shown: BTreeMap::new(),
            names: BTreeMap::new(),
            changed: Vec::new(),
            moves_files: false,
            asked: None,
            stopping: false,
        }
    }

    fn run(&mut self, messages: Receiver<Json>) -> i32 {
        loop {
            let message = if self.changed.is_empty() {
                messages.recv().map_err(|_| RecvTimeoutError::Disconnected)
            } else {
                messages.recv_timeout(QUIET)
            };
            match message {
                Ok(message) => {
                    if message.get("method").as_str() == Some("exit") {
                        return !self.stopping as i32;
                    }
                    self.handle(&message);
                }
                Err(RecvTimeoutError::Timeout) => self.check_changed(),
                Err(RecvTimeoutError::Disconnected) => return 1,
            }
        }
    }

    fn send(&mut self, message: Json) {
        let body = message.to_string();
        let _ = write!(self.output, "Content-Length: {}\r\n\r\n{body}", body.len());
        let _ = self.output.flush();
    }

    fn log(&mut self, message: String) {
        let params = object([("type", number(3)), ("message", text(message))]);
        self.send(object([("jsonrpc", text("2.0")), ("method", text("window/logMessage")), ("params", params)]));
    }

    fn handle(&mut self, message: &Json) {
        let params = message.get("params");
        let document = params.get("textDocument");
        let file = document.get("uri").as_str().and_then(path_of_uri);
        let mut result = Some(Json::Null);
        let mut refused = None;
        match message.get("method").as_str().unwrap_or_default() {
            "initialize" => {
                let folders = params.get("workspaceFolders").as_list().iter().map(|f| f.get("uri"));
                self.folders =
                    folders.chain([params.get("rootUri")]).filter_map(|uri| path_of_uri(uri.as_str()?)).collect();
                self.folders.dedup();
                let operations =
                    params.get("capabilities").get("workspace").get("workspaceEdit").get("resourceOperations");
                self.moves_files = operations.as_list().iter().any(|o| o.as_str() == Some("rename"));
                let of = |glob: &str, kind: &str| {
                    let pattern = object([("glob", text(glob)), ("matches", text(kind))]);
                    object([("scheme", text("file")), ("pattern", pattern)])
                };
                let filters = Json::List(vec![of("**/*.jack", "file"), of("**", "folder")]);
                let files = object([("willRename", object([("filters", filters)]))]);
                let folders = object([("supported", Json::Bool(true)), ("changeNotifications", Json::Bool(true))]);
                // The whole text comes with each change.
                let capabilities = object([
                    ("textDocumentSync", number(1)),
                    ("definitionProvider", Json::Bool(true)),
                    ("hoverProvider", Json::Bool(true)),
                    ("documentSymbolProvider", Json::Bool(true)),
                    ("referencesProvider", Json::Bool(true)),
                    ("signatureHelpProvider", object([("triggerCharacters", Json::List(vec![text("("), text(",")]))])),
                    ("completionProvider", object([("triggerCharacters", Json::List(vec![text("."), text("@")]))])),
                    ("renameProvider", object([("prepareProvider", Json::Bool(true))])),
                    ("workspace", object([("fileOperations", files), ("workspaceFolders", folders)])),
                ]);
                let version = object([("name", text("jackc")), ("version", text(env!("CARGO_PKG_VERSION")))]);
                result = Some(object([("capabilities", capabilities), ("serverInfo", version)]));
            }
            "shutdown" => self.stopping = true,
            // It is not a program's text: only a rename reads what is typed there.
            method if method.starts_with("textDocument/did") && file.as_ref().is_some_and(|f| f.ends_with(FLAGS)) => {
                let changed = params.get("contentChanges").as_list().last().and_then(|c| c.get("text").as_str());
                let content = document.get("text").as_str().or(changed);
                match (method, file, content) {
                    ("textDocument/didClose", Some(file), _) => _ = self.flags.remove(&file),
                    ("textDocument/didSave", ..) => self.change_all(),
                    (_, Some(file), Some(content)) => _ = self.flags.insert(file, content.to_string()),
                    _ => {}
                }
            }
            "workspace/didChangeWorkspaceFolders" => {
                let paths = |list: &Json| -> Vec<PathBuf> {
                    list.as_list().iter().filter_map(|f| path_of_uri(f.get("uri").as_str()?)).collect()
                };
                let event = params.get("event");
                let (added, removed) = (paths(event.get("added")), paths(event.get("removed")));
                self.folders.retain(|f| !removed.contains(f) && !added.contains(f));
                self.folders.extend(added);
                self.change_all();
            }
            "textDocument/didOpen" => {
                if let (Some(file), Some(content)) = (file, document.get("text").as_str()) {
                    self.open.insert(file.clone(), content.to_string());
                    self.change(file);
                }
            }
            "textDocument/didChange" => {
                let content = params.get("contentChanges").as_list().last().and_then(|c| c.get("text").as_str());
                if let (Some(file), Some(content)) = (file, content) {
                    self.open.insert(file.clone(), content.to_string());
                    self.change(file);
                }
            }
            "textDocument/didClose" => {
                if let Some(file) = file {
                    self.open.remove(&file);
                    self.close(&file);
                }
            }
            // Files changed on disk, which any program may use.
            "textDocument/didSave" | "workspace/didChangeWatchedFiles" => self.change_all(),
            "textDocument/definition" | "textDocument/hover" => {
                // What is typed counts, even a moment ago.
                self.check_changed();
                let place = place_in(params);
                let hover = message.get("method").as_str() == Some("textDocument/hover");
                if let (Some(file), Some(place)) = (file, place) {
                    result = Some(self.answer(&file, place, hover).unwrap_or(Json::Null));
                }
            }
            // Not checked first: what is being typed is no error yet.
            "textDocument/completion" => {
                if let (Some(file), Some(place)) = (file, place_in(params)) {
                    let found = guarded(|| Ok(self.complete(&file, place)));
                    result = Some(found.unwrap_or(Json::List(Vec::new())));
                }
            }
            "textDocument/signatureHelp" => {
                if let (Some(file), Some(place)) = (file, place_in(params)) {
                    let found = guarded(|| Ok(self.signatures(&file, place).unwrap_or(Json::Null)));
                    result = Some(found.unwrap_or(Json::Null));
                }
            }
            "textDocument/references" => {
                self.check_changed();
                if let (Some(file), Some(place)) = (file, place_in(params)) {
                    let declaration = params.get("context").get("includeDeclaration") != &Json::Bool(false);
                    let found = guarded(|| Ok(self.references(&file, place, declaration).unwrap_or(Json::Null)));
                    result = Some(found.unwrap_or(Json::Null));
                }
            }
            "textDocument/prepareRename" | "textDocument/rename" => {
                self.check_changed();
                if let (Some(file), Some(place)) = (file, place_in(params)) {
                    let answer = guarded(|| match params.get("newName").as_str() {
                        Some(new) => self.rename(&file, place, new),
                        None => self.renamed(&file, place),
                    });
                    match answer {
                        Ok(answer) => result = Some(answer),
                        Err(message) => refused = Some(message),
                    }
                }
            }
            // The editor renames files in any case: it is told when what uses
            // them stays as it was.
            "workspace/willRenameFiles" => {
                let path = |f: &Json, key: &str| path_of_uri(f.get(key).as_str()?);
                let files = params.get("files").as_list().iter();
                let moves: Vec<Move> = files.filter_map(|f| Some((path(f, "oldUri")?, path(f, "newUri")?))).collect();
                let mut said = Vec::new();
                match guarded(|| self.moving(&moves, &mut said)) {
                    Ok(answer) => {
                        result = Some(answer);
                        said.into_iter().for_each(|message| self.warn(message));
                    }
                    Err(message) => self.warn(format!("the imports are not changed: {message}")),
                }
            }
            "textDocument/documentSymbol" => {
                if let Some(content) = file.as_ref().and_then(|f| self.text_of(f)) {
                    let flags = file.as_deref().and_then(Path::parent).and_then(|dir| Flags::near(dir).ok().flatten());
                    let source = Source::new("", content);
                    let symbols = outline(&source, flags.is_some_and(|f| f.examples));
                    result = Some(Json::List(symbols.iter().map(|s| symbol(&source, s)).collect()));
                }
            }
            _ => result = None,
        }
        // A request has an identifier, and waits for its answer.
        let id = message.get("id").clone();
        if id == Json::Null || message.get("method") == &Json::Null {
            return;
        }
        let error =
            |code: f64, message: String| ("error", object([("code", Json::Number(code)), ("message", text(message))]));
        let answer = match (result, refused) {
            (_, Some(message)) => error(-32803.0, message),
            (Some(result), None) => ("result", result),
            (None, None) => error(-32601.0, "not supported".into()),
        };
        self.send(object([("jsonrpc", text("2.0")), ("id", id), answer]));
    }

    fn change(&mut self, file: PathBuf) {
        if !self.changed.contains(&file) {
            self.changed.push(file);
        }
    }

    fn change_all(&mut self) {
        for file in self.open.keys().cloned().collect::<Vec<_>>() {
            self.change(file);
        }
    }

    /// After a file is closed: what it showed goes, and what the programs that
    /// have it showed, but for those that another open file is in. Those are
    /// checked with the file as the disk has it.
    fn close(&mut self, file: &Path) {
        self.changed.retain(|f| f != file);
        let alone = program_of(file).unwrap_or_else(|| file.to_path_buf());
        let users = self.programs.iter().filter(|(_, files)| files.contains(file)).map(|(program, _)| program.clone());
        for owner in users.chain([alone]).collect::<BTreeSet<_>>() {
            let known = self.programs.get(&owner);
            let in_it = |open: &PathBuf| known.is_some_and(|files| files.contains(open));
            if self.is_open(&owner) || self.open.keys().any(in_it) {
                self.publishes(&owner, |server| vec![(owner.clone(), server.check_program(&owner))]);
            } else {
                self.forget(owner);
            }
        }
    }

    fn forget(&mut self, owner: PathBuf) {
        self.programs.remove(&owner);
        self.names.remove(&owner);
        self.publish(owner, BTreeMap::new());
    }

    /// Shows the errors that a check finds: a defect of the compiler does not
    /// stop the server.
    fn publishes(&mut self, checked: &Path, check: impl FnOnce(&mut Self) -> Vec<(PathBuf, Errors)>) {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| check(self))) {
            // In this order: a file's errors can move from one owner to the
            // next.
            Ok(found) => found.into_iter().for_each(|(owner, errors)| self.publish(owner, errors)),
            Err(_) => self
                .log(format!("the compiler stopped while it checked {}: this is a defect of jackc", checked.display())),
        }
    }

    fn check_changed(&mut self) {
        if self.changed.is_empty() {
            return;
        }
        let gone = self.programs.keys().filter(|dir| !dir.join("main.jack").is_file()).cloned();
        gone.collect::<Vec<_>>().into_iter().for_each(|program| self.forget(program));
        let mut done = HashSet::new();
        for file in std::mem::take(&mut self.changed) {
            self.publishes(&file, |server| server.check(&file, &mut done));
        }
    }

    /// Checks what a file belongs to, unless it is done: the errors by file,
    /// for each program, or for the file alone.
    fn check(&mut self, file: &Path, done: &mut HashSet<PathBuf>) -> Vec<(PathBuf, Errors)> {
        let content = self.open.get(file).cloned().unwrap_or_default();
        let only = |errors: Vec<Located>| vec![(file.to_path_buf(), BTreeMap::from([(file.to_path_buf(), errors)]))];
        let dir = file.parent().unwrap_or(file);
        let flags = match Flags::near(dir) {
            Ok(flags) => flags.unwrap_or_default(),
            Err(message) => return only(vec![Located::start(file, message)]),
        };
        if flags.examples {
            // An expanded example only shows what the compiler does.
            if file.to_string_lossy().ends_with(".expanded.jack") {
                return only(Vec::new());
            }
            let source = Source::new(file.display().to_string(), content);
            let report = examples::check(source);
            self.names.insert(file.to_path_buf(), report.names);
            return only(locate(&report.source, &report.unexpected));
        }
        // A file is checked in every program known to have it: the errors of
        // each are shown together, so none can be of an older text.
        let users = self.programs.iter().filter(|(_, files)| files.contains(file)).map(|(program, _)| program.clone());
        let mut programs: BTreeSet<PathBuf> = users.chain(program_of(file)).collect();
        if programs.is_empty() {
            programs.extend(self.user_of(file));
        }
        if programs.is_empty() {
            let source = Source::new(file.display().to_string(), content);
            let mut diags = Vec::new();
            parse(&source.text, 0, source.text.len(), Mode::Module, &mut diags);
            return only(locate(&source, &diags));
        }
        let mut out = Vec::new();
        for program in programs {
            if done.insert(program.clone()) {
                let mut errors = self.check_program(&program);
                // That it has none is said too.
                errors.entry(file.to_path_buf()).or_default();
                // What the file showed alone, before a program used it.
                if self.shown.contains_key(file) && program != file {
                    out.push((file.to_path_buf(), BTreeMap::new()));
                }
                out.push((program, errors));
            }
        }
        out
    }

    fn is_open(&self, program: &Path) -> bool {
        self.open.keys().any(|file| program_of(file).as_deref() == Some(program))
    }

    fn check_program(&mut self, dir: &Path) -> Errors {
        let main = dir.join("main.jack");
        let wrong = |message: String| BTreeMap::from([(main.clone(), vec![Located::start(&main, message)])]);
        let flags = match Flags::near(dir) {
            Ok(flags) => flags.unwrap_or_default(),
            Err(message) => return wrong(message),
        };
        let files = match self.files_of(dir, &flags) {
            Ok(files) => files,
            Err(message) => return wrong(message),
        };
        self.programs.insert(dir.to_path_buf(), files.iter().map(|f| PathBuf::from(&f.path)).collect());
        let mut out: Errors = BTreeMap::new();
        let (errors, names) = examine(&files, &flags.setup);
        // While the text cannot be read, what was known of it still helps.
        if let Some(names) = names {
            self.names.insert(dir.to_path_buf(), names);
        }
        for mut error in errors {
            // The standard library is in the compiler: no file to show.
            if !Path::new(&error.path).is_absolute() {
                error = Located::start(&main, format!("in {}: {}", error.path, error.message));
            }
            out.entry(PathBuf::from(&error.path)).or_default().push(error);
        }
        out
    }

    /// A program's files, as the editor has them.
    fn files_of(&self, dir: &Path, flags: &Flags) -> Result<Vec<SourceFile>, String> {
        let files = sources(dir).and_then(|mut files| {
            files.extend(flags.modules()?);
            distinct(&files)?;
            Ok(files)
        });
        let mut files = files.map_err(|errors| errors.join("\n"))?;
        for file in &mut files {
            if let Some(content) = self.open.get(Path::new(&file.path)) {
                file.text = content.clone();
            }
        }
        Ok(files)
    }

    /// The programs that can have a file: those of the editor's directories, and
    /// its own; an example is alone. With the files that no program has, and why
    /// some programs are not there.
    fn units(&self, file: &Path) -> (Vec<Unit>, Vec<PathBuf>, Vec<String>) {
        let mut wrong = Vec::new();
        let flags = file.parent().and_then(|dir| Flags::near(dir).ok().flatten());
        if flags.is_some_and(|f| f.examples)
            && let Some(content) = self.text_of(file)
        {
            let source = SourceFile { name: "main".into(), path: file.display().to_string(), text: content };
            return (
                vec![Unit { path: file.to_path_buf(), files: vec![source], setup: None, with: Vec::new() }],
                Vec::new(),
                wrong,
            );
        }
        let (mut dirs, mut loose, whole) = self.walk();
        if !whole {
            wrong.push("the editor's directories have too many others to read them all".into());
        }
        dirs.extend(program_of(file));
        // Those checked can be outside the editor's directories.
        dirs.extend(self.programs.keys().filter(|dir| dir.join("main.jack").is_file()).cloned());
        dirs.sort();
        dirs.dedup();
        let mut units = Vec::new();
        for dir in dirs {
            let flags = Flags::near(&dir).map(Option::unwrap_or_default);
            match flags.and_then(|flags| Ok((self.files_of(&dir, &flags)?, flags))) {
                Ok((files, flags)) => units.push(Unit { path: dir, files, setup: Some(flags.setup), with: flags.with }),
                Err(message) => wrong.push(format!("{} cannot be read: {message}", dir.display())),
            }
        }
        let used: HashSet<&Path> = units.iter().flat_map(|u| u.files.iter().map(|f| Path::new(&f.path))).collect();
        loose.retain(|f| !used.contains(f.as_path()));
        (units, loose, wrong)
    }

    /// The program that a file is checked in: its own, one that uses it, or an
    /// example alone.
    fn unit_of(&self, file: &Path) -> Option<Unit> {
        let flags = Flags::near(file.parent()?).ok()?.unwrap_or_default();
        if flags.examples {
            let source =
                SourceFile { name: "main".into(), path: file.display().to_string(), text: self.text_of(file)? };
            return Some(Unit { path: file.to_path_buf(), files: vec![source], setup: None, with: Vec::new() });
        }
        let known = || self.programs.iter().find(|(_, files)| files.contains(file)).map(|(program, _)| program.clone());
        let dir = program_of(file).or_else(known).or_else(|| self.user_of(file))?;
        let flags = Flags::near(&dir).ok()?.unwrap_or_default();
        Some(Unit { files: self.files_of(&dir, &flags).ok()?, path: dir, setup: Some(flags.setup), with: flags.with })
    }

    /// What the function called around a place takes.
    fn signatures(&self, file: &Path, at: (usize, usize)) -> Option<Json> {
        let unit = self.unit_of(file)?;
        let path = file.display().to_string();
        let content = unit.files.iter().find(|f| f.path == path)?.text.clone();
        let found = called(&unit, &path, Source::new("", content).offset(at))?;
        let signature = |(signature, comment): (Signature, String)| {
            // All is in ASCII, so that a byte is a UTF-16 unit.
            let parameter =
                |(start, end): &(usize, usize)| object([("label", Json::List(vec![number(*start), number(*end)]))]);
            let parameters = signature.parameters.iter().map(parameter).collect();
            object([
                ("label", text(signature.label)),
                ("documentation", object([("kind", text("markdown")), ("value", text(comment))])),
                ("parameters", Json::List(parameters)),
            ])
        };
        Some(object([
            ("signatures", Json::List(found.signatures.into_iter().map(signature).collect())),
            ("activeSignature", number(found.chosen)),
            ("activeParameter", number(found.argument)),
        ]))
    }

    /// What can be written at a place.
    fn complete(&self, file: &Path, at: (usize, usize)) -> Json {
        let Some(unit) = self.unit_of(file) else { return Json::List(Vec::new()) };
        let path = file.display().to_string();
        let content = unit.files.iter().find(|f| f.path == path).map(|f| f.text.clone()).unwrap_or_default();
        let found = complete(&unit, &path, Source::new("", content).offset(at));
        let item = |(proposal, described): (Proposal, String)| {
            let mut fields = vec![
                ("label", text(&proposal.name)),
                ("kind", number(proposal.kind as usize)),
                ("sortText", text(format!("{:02}{}", proposal.rank, proposal.name))),
            ];
            if !proposal.detail.is_empty() {
                fields.push(("detail", text(proposal.detail)));
            }
            if !described.is_empty() {
                fields.push(("documentation", object([("kind", text("markdown")), ("value", text(described))])));
            }
            Json::Object(fields.into_iter().map(|(name, value)| (name.to_string(), value)).collect())
        };
        Json::List(found.into_iter().map(item).collect())
    }

    fn references(&self, file: &Path, at: (usize, usize), declaration: bool) -> Option<Json> {
        let source = Source::new("", self.text_of(file)?);
        let (names, number) = self.names_of(file, &source.text)?;
        let offset = moved(&source.text, &names.files[number].text, source.offset(at))?;
        // The declarations as the texts are now.
        let now = |names: &Names, (path, span): Place| -> Option<Place> {
            let known = &names.files.iter().find(|f| f.path == path)?.text;
            let text = if Path::new(&path).has_root() { self.text_of(Path::new(&path))? } else { known.clone() };
            Some((path, Span::new(moved(known, &text, span.start)?, moved(known, &text, span.end)?)))
        };
        let of = names.at(number, offset)?.1;
        let of: Vec<Place> = of.iter().filter_map(|t| now(names, (names.files[t.file].path.clone(), t.span))).collect();
        let library = of.iter().any(|(path, _)| !Path::new(path).has_root());
        let mut found = BTreeMap::new();
        for unit in self.units(file).0 {
            if !library && !of.iter().any(|(path, _)| unit.has(path)) {
                continue;
            }
            // While it cannot be read, what was known of it.
            let read = unit.read().0;
            let Some(names) = read.as_ref().or_else(|| self.names.get(&unit.path)) else { continue };
            let known: Vec<Place> = names
                .files
                .iter()
                .flat_map(|f| f.uses.values().flatten())
                .map(|t| (names.files[t.file].path.clone(), t.span))
                .collect::<HashSet<_>>()
                .into_iter()
                .filter(|p| now(names, p.clone()).is_some_and(|p| of.contains(&p)))
                .collect();
            for (path, span) in rename::uses(names, &known) {
                let Some(place) = now(names, (path.clone(), span)) else { continue };
                if !declaration && of.contains(&place) {
                    continue;
                }
                let key = (path.clone(), place.1.start, place.1.end);
                if !found.contains_key(&key)
                    && let Some(file) = names.files.iter().position(|f| f.path == path)
                    && let Some(location) = self.location(names, Target { file, span })
                {
                    found.insert(key, location);
                }
            }
        }
        Some(Json::List(found.into_values().collect()))
    }

    /// The name at a place, when it can have another one.
    fn renamed(&self, file: &Path, at: (usize, usize)) -> Result<Json, String> {
        let source = Source::new("", self.text_of(file).ok_or("this file cannot be read")?);
        let (names, number) = self.names_of(file, &source.text).ok_or("this file is not in a program")?;
        if names.files[number].text != source.text {
            return Err("the program has an error of syntax: a name can change once it is corrected".into());
        }
        let found = rename::renamed(names, number, source.offset(at))?;
        Ok(object([("range", range(&source, found.span)), ("placeholder", text(found.name))]))
    }

    fn rename(&mut self, file: &Path, at: (usize, usize), new: &str) -> Result<Json, String> {
        // Says first what no program would change.
        self.renamed(file, at)?;
        let source = Source::new("", self.text_of(file).unwrap_or_default());
        let (units, loose, wrong) = self.units(file);
        let Change { mut edits, of, moved } =
            rename::rename(&units, &file.display().to_string(), source.offset(at), new)?;
        // Another program could have it.
        if let Some(message) = wrong.first().filter(|_| !of.local) {
            return Err(message.clone());
        }
        if let Some((from, to)) = &moved {
            if !self.moves_files {
                return Err(format!("this editor does not rename files: rename {}", self.short(from)));
            }
            if to.exists() {
                return Err(format!("{} exists already", self.short(to)));
            }
            edits.extend(self.flags_edits(&units, &[(from.clone(), to.clone())]));
            self.asked = moved.clone();
        }
        if !of.local && (!edits.is_empty() || moved.is_some()) {
            let moves: Vec<Move> = moved.iter().cloned().collect();
            if let Some(message) = self.elsewhere(&loose, &of.name, &moves) {
                self.warn(message);
            }
        }
        let changes = self.changes(&edits);
        let Some((from, to)) = moved else { return Ok(object([("changes", Json::Object(changes))])) };
        // The texts first: they are known by their paths before the move.
        let edit = |(uri, edits): (String, Json)| {
            let document = object([("uri", text(uri)), ("version", Json::Null)]);
            object([("textDocument", document), ("edits", edits)])
        };
        let moves = object([
            ("kind", text("rename")),
            ("oldUri", text(uri_of_path(&from))),
            ("newUri", text(uri_of_path(&to))),
        ]);
        let all = changes.into_iter().map(edit).chain([moves]).collect();
        Ok(object([("documentChanges", Json::List(all))]))
    }

    /// Says where files that no program has contain a name: in their imports,
    /// for a module that moves.
    fn elsewhere(&self, loose: &[PathBuf], name: &str, moves: &[Move]) -> Option<String> {
        let has = |f: &PathBuf| {
            let content = self.text_of(f).filter(|t| !is_library(t) && moved_path(f, moves).is_none())?;
            if !moves.is_empty() && !rename::imports_one(&content, name) {
                return None;
            }
            let (_, span) = identifiers(&content).into_iter().find(|(n, _)| n == name)?;
            let place = Source::new("", content).line_of(span.start);
            Some(format!("{}:{place}", self.short(f)))
        };
        let others: Vec<String> = loose.iter().filter_map(has).collect();
        (!others.is_empty()).then(|| {
            format!(
                "{name} is also in files that no program with a jack.flags has, which are not changed: {}",
                others.join(", ")
            )
        })
    }

    /// What to change before the editor moves files or directories: nothing
    /// for those that no program has.
    fn moving(&self, moves: &[Move], said: &mut Vec<String>) -> Result<Json, String> {
        let Some((first, _)) =
            moves.iter().find(|(from, _)| from.is_dir() || from.extension().is_some_and(|e| e == "jack"))
        else {
            return Ok(Json::Null);
        };
        let (units, loose, wrong) = self.units(first);
        said.extend(wrong.into_iter().map(|why| format!("a program is not changed: {why}")));
        let mut edits = rename::relocate(&units, moves)?;
        edits.extend(self.flags_edits(&units, moves));
        let names = moves.iter().filter_map(|(from, _)| from.file_stem()?.to_str());
        // Said already, when the server asked for it.
        if self.asked.as_ref().is_none_or(|asked| moves != std::slice::from_ref(asked)) {
            said.extend(names.filter_map(|name| self.elsewhere(&loose, name, moves)));
        }
        Ok(if edits.is_empty() { Json::Null } else { object([("changes", Json::Object(self.changes(&edits)))]) })
    }

    /// The changes to the jack.flags of the programs, whose paths can be those
    /// that move.
    fn flags_edits(&self, units: &[Unit], moves: &[Move]) -> Edits {
        let mut edits = Edits::new();
        for (file, on_disk) in units.iter().filter_map(|unit| Flags::file_near(&unit.path)) {
            let content = self.flags.get(&file).unwrap_or(&on_disk);
            let places = moved_flags(content, file.parent().unwrap_or(&file), moves);
            if !places.is_empty() {
                let places = places.into_iter().map(|(span, new)| ((span.start, span.end), new)).collect();
                edits.insert(file.display().to_string(), places);
            }
        }
        edits
    }

    /// Edits as the protocol has them, by file.
    fn changes(&self, edits: &Edits) -> Vec<(String, Json)> {
        let of_file = |(path, places): (&String, &rename::Places)| {
            let path = Path::new(path);
            let flags = self.flags.get(path).cloned();
            let source = Source::new("", flags.or_else(|| self.text_of(path)).unwrap_or_default());
            let edit = |((start, end), new): (&(usize, usize), &String)| {
                object([("range", range(&source, Span::new(*start, *end))), ("newText", text(new))])
            };
            (uri_of_path(path), Json::List(places.iter().map(edit).collect()))
        };
        edits.iter().map(of_file).collect()
    }

    fn warn(&mut self, message: String) {
        let params = object([("type", number(2)), ("message", text(message))]);
        self.send(object([("jsonrpc", text("2.0")), ("method", text("window/showMessage")), ("params", params)]));
    }

    /// A path as the editor shows it.
    fn short(&self, file: &Path) -> String {
        let inside = self.folders.iter().find_map(|f| file.strip_prefix(f).ok());
        inside.unwrap_or(file).display().to_string()
    }

    /// A file's text: as the editor has it, or else as the disk does.
    fn text_of(&self, file: &Path) -> Option<String> {
        self.open.get(file).cloned().or_else(|| std::fs::read_to_string(file).ok())
    }

    /// Where the name at a place is declared, or what to show about it.
    fn answer(&self, file: &Path, place: (usize, usize), hover: bool) -> Option<Json> {
        let source = Source::new("", self.text_of(file)?);
        let (names, number) = self.names_of(file, &source.text)?;
        let known = &names.files[number].text;
        // The text can have changed since: a name inside what is new has no
        // answer.
        let offset = moved(&source.text, known, source.offset(place))?;
        let (span, targets) = names.at(number, offset)?;
        if hover {
            let shown = names.about(number, offset);
            let span = Span::new(moved(known, &source.text, span.start)?, moved(known, &source.text, span.end)?);
            let contents = object([("kind", text("markdown")), ("value", text(shown.join("\n\n---\n\n")))]);
            return (!shown.is_empty()).then(|| object([("contents", contents), ("range", range(&source, span))]));
        }
        Some(Json::List(targets.iter().filter_map(|t| self.location(names, *t)).collect()))
    }

    /// What is known of a file's names, and its number there: from its own
    /// program, or from another that uses it.
    fn names_of(&self, file: &Path, content: &str) -> Option<(&Names, usize)> {
        let find = |names: &Names| names.files.iter().position(|f| Path::new(&f.path) == file);
        if let Some(own) = program_of(file).and_then(|p| self.names.get(&p))
            && let Some(number) = find(own)
        {
            return Some((own, number));
        }
        // A file of the standard library is the compiler's: the one open is a
        // copy of it, or its source.
        let library = |names: &Names| {
            names
                .files
                .iter()
                .position(|f| file.ends_with(&f.path) && f.text == content && !Path::new(&f.path).has_root())
        };
        self.names.values().find_map(|names| Some((names, find(names).or_else(|| library(names))?)))
    }

    fn location(&self, names: &Names, target: Target) -> Option<Json> {
        let file = &names.files[target.file];
        let path = Path::new(&file.path);
        let (path, now) = if path.has_root() {
            (path.to_path_buf(), self.text_of(path)?)
        } else {
            (self.library_file(path, &file.text)?, file.text.clone())
        };
        let place = |at| moved(&file.text, &now, at);
        let span = Span::new(place(target.span.start)?, place(target.span.end)?);
        Some(object([("uri", text(uri_of_path(&path))), ("range", range(&Source::new("", now), span))]))
    }

    /// A file of the standard library, which is in the compiler: its source
    /// when the editor has it open, or else a copy to read.
    fn library_file(&self, path: &Path, content: &str) -> Option<PathBuf> {
        let same = |file: &PathBuf| std::fs::read_to_string(file).is_ok_and(|t| t == content);
        let sources = self.folders.iter().flat_map(|f| [f.join(path), f.join("compiler").join(path)]);
        if let Some(source) = sources.into_iter().find(same) {
            return Some(source);
        }
        let cache = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
        let cache = cache.or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".cache")))?;
        // Another version of the compiler has other files.
        let mut hasher = std::hash::DefaultHasher::new();
        std::hash::Hash::hash(content, &mut hasher);
        let version = format!("{:016x}", std::hash::Hasher::finish(&hasher));
        let file = cache.join("jackc").join(version).join(path);
        if !same(&file) {
            std::fs::create_dir_all(file.parent()?).ok()?;
            std::fs::write(&file, content).ok()?;
            // A change to it would do nothing.
            let mut permissions = std::fs::metadata(&file).ok()?.permissions();
            permissions.set_readonly(true);
            let _ = std::fs::set_permissions(&file, permissions);
        }
        Some(file)
    }

    /// A program of the editor's directories that uses a library's file.
    fn user_of(&self, file: &Path) -> Option<PathBuf> {
        let uses = |flags: Flags| flags.with.iter().any(|w| file == w || file.starts_with(w));
        self.walk().0.into_iter().find(|dir| Flags::near(dir).ok().flatten().is_some_and(uses))
    }

    /// The programs of the editor's directories, the Jack files there,
    /// but the reference's examples, and whether that is all.
    fn walk(&self) -> (Vec<PathBuf>, Vec<PathBuf>, bool) {
        let (mut programs, mut files) = (Vec::new(), Vec::new());
        let mut dirs = self.folders.clone();
        let mut seen = HashSet::new();
        while let Some(dir) = dirs.pop() {
            // A directory that is open can be in another.
            if !seen.insert(dir.clone()) {
                continue;
            }
            if seen.len() > 5_000 {
                return (programs, files, false);
            }
            // Another program can be under one.
            if dir.join("main.jack").is_file() {
                programs.push(dir.clone());
            }
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            let mut own = Vec::new();
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let skipped = name.starts_with('.') || matches!(name.as_str(), "target" | "node_modules");
                if !skipped && entry.file_type().is_ok_and(|t| t.is_dir()) {
                    dirs.push(entry.path());
                } else if name.ends_with(".jack") {
                    own.push(entry.path());
                }
            }
            if !own.is_empty() && !Flags::near(&dir).ok().flatten().is_some_and(|f| f.examples) {
                files.extend(own);
            }
        }
        files.sort();
        (programs, files, true)
    }

    /// Shows a program's errors, and removes those it does not have any more. The
    /// editor keeps one list for each file: it has the errors of every program.
    fn publish(&mut self, owner: PathBuf, errors: Errors) {
        let mut files: BTreeSet<PathBuf> = errors.keys().cloned().collect();
        files.extend(self.shown.remove(&owner).unwrap_or_default().into_keys());
        let errors: Errors = errors.into_iter().filter(|(_, list)| !list.is_empty()).collect();
        if !errors.is_empty() {
            self.shown.insert(owner, errors);
        }
        for file in files {
            let mut list: Vec<Located> = Vec::new();
            for error in self.shown.values().filter_map(|errors| errors.get(&file)).flatten() {
                if !list.contains(error) {
                    list.push(error.clone());
                }
            }
            let diagnostics = list.into_iter().map(|error| {
                object([
                    ("range", object([("start", position(error.start)), ("end", position(error.end))])),
                    ("severity", number(1)),
                    ("source", text("jackc")),
                    ("message", text(error.message)),
                ])
            });
            let params =
                object([("uri", text(uri_of_path(&file))), ("diagnostics", Json::List(diagnostics.collect()))]);
            self.send(object([
                ("jsonrpc", text("2.0")),
                ("method", text("textDocument/publishDiagnostics")),
                ("params", params),
            ]));
        }
    }
}

/// The answer of `f`, which reads programs: a defect of the compiler does not
/// stop the server.
fn guarded(f: impl FnOnce() -> Result<Json, String>) -> Result<Json, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .unwrap_or_else(|_| Err("the compiler stopped while it read the programs: this is a defect of jackc".into()))
}

/// The place that a request asks about.
fn place_in(params: &Json) -> Option<(usize, usize)> {
    let place = params.get("position");
    place.get("line").as_index().zip(place.get("character").as_index())
}

fn position((line, character): (usize, usize)) -> Json {
    object([("line", number(line)), ("character", number(character))])
}

fn range(source: &Source, span: Span) -> Json {
    object([("start", position(source.position(span.start))), ("end", position(source.position(span.end)))])
}

fn symbol(source: &Source, s: &Symbol) -> Json {
    object([
        ("name", text(&s.name)),
        ("detail", text(&s.detail)),
        ("kind", number(s.kind as usize)),
        ("range", range(source, s.span)),
        ("selectionRange", range(source, s.at)),
        ("children", Json::List(s.children.iter().map(|c| symbol(source, c)).collect())),
    ])
}

/// Where an offset of a text is in another version of it: none inside what
/// changed, taken as one piece.
fn moved(from: &str, to: &str, offset: usize) -> Option<usize> {
    let same = |a: &mut dyn Iterator<Item = (u8, u8)>| a.take_while(|(x, y)| x == y).count();
    let before = same(&mut from.bytes().zip(to.bytes()));
    if offset <= before {
        return Some(offset);
    }
    let after = same(&mut from.bytes().rev().zip(to.bytes().rev())).min(from.len().min(to.len()) - before);
    (offset >= from.len() - after).then(|| offset + to.len() - from.len())
}

type Errors = BTreeMap<PathBuf, Vec<Located>>;

fn locate(source: &Source, diags: &[Diagnostic]) -> Vec<Located> {
    diags.iter().map(|d| Located::new(source, d)).collect()
}

/// The path of a `file:` URI, with what `%` stands for.
fn path_of_uri(uri: &str) -> Option<PathBuf> {
    let encoded = uri.strip_prefix("file://")?.as_bytes();
    let mut path = Vec::new();
    let mut i = 0;
    while i < encoded.len() {
        let hex = encoded.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
        match (encoded[i], hex.and_then(|h| u8::from_str_radix(h, 16).ok())) {
            (b'%', Some(byte)) => {
                path.push(byte);
                i += 3;
            }
            (byte, _) => {
                path.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8(path).ok().map(|p| PathBuf::from(if p.len() > 1 { p.trim_end_matches('/') } else { &p }))
}

fn uri_of_path(path: &Path) -> String {
    let mut uri = String::from("file://");
    for byte in path.to_string_lossy().bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            uri.push(byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_in_another_version() {
        let (old, new) = ("u32 a = 1; b", "u32 a = 100; b");
        assert_eq!(moved(old, new, 4), Some(4));
        assert_eq!(moved(old, new, 11), Some(13));
        assert_eq!(moved(new, old, 13), Some(11));
        assert_eq!(moved(new, old, 10), None);
        assert_eq!(moved("aa", "aaa", 2), Some(2));
        assert_eq!(moved("", "a", 0), Some(0));
    }

    #[test]
    fn uris() {
        let path = Path::new("/home/a b/é#.jack");
        assert_eq!(uri_of_path(path), "file:///home/a%20b/%C3%A9%23.jack");
        assert_eq!(path_of_uri(&uri_of_path(path)).as_deref(), Some(path));
        assert_eq!(path_of_uri("untitled:x"), None);
    }
}
