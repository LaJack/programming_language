//! `jackc lsp`: the compiler as a language server, which an editor starts and
//! speaks to on its standard input and output. It checks the program an open
//! file belongs to, with what is typed and not saved yet, and reports the
//! errors where they are.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::Duration;

use crate::build::{distinct, sources};
use crate::diag::Diagnostic;
use crate::examples;
use crate::json::{Json, number, object, text};
use crate::parser::{Mode, parse};
use crate::project::{Flags, program_of};
use crate::sema::{Located, located_errors};
use crate::source::Source;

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
    /// The directories the editor has open.
    folders: Vec<PathBuf>,
    /// The programs checked, by directory, with their files.
    programs: HashMap<PathBuf, HashSet<PathBuf>>,
    /// The files with errors shown, for each program or file checked alone.
    shown: HashMap<PathBuf, Vec<PathBuf>>,
    /// The open files to check once nothing is typed.
    changed: Vec<PathBuf>,
    stopping: bool,
}

impl<W: Write> Server<W> {
    fn new(output: W) -> Server<W> {
        Server {
            output,
            open: HashMap::new(),
            folders: Vec::new(),
            programs: HashMap::new(),
            shown: HashMap::new(),
            changed: Vec::new(),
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
        match message.get("method").as_str().unwrap_or_default() {
            "initialize" => {
                let folders = params.get("workspaceFolders").as_list().iter().map(|f| f.get("uri"));
                self.folders =
                    folders.chain([params.get("rootUri")]).filter_map(|uri| path_of_uri(uri.as_str()?)).collect();
                self.folders.dedup();
                // The whole text comes with each change.
                let capabilities = object([("textDocumentSync", number(1))]);
                let version = object([("name", text("jackc")), ("version", text(env!("CARGO_PKG_VERSION")))]);
                result = Some(object([("capabilities", capabilities), ("serverInfo", version)]));
            }
            "shutdown" => self.stopping = true,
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
            "textDocument/didSave" | "workspace/didChangeWatchedFiles" => {
                for file in self.open.keys().cloned().collect::<Vec<_>>() {
                    self.change(file);
                }
            }
            _ => result = None,
        }
        // A request has an identifier, and waits for its answer.
        let id = message.get("id").clone();
        if id == Json::Null || message.get("method") == &Json::Null {
            return;
        }
        let answer = match result {
            Some(result) => ("result", result),
            None => ("error", object([("code", Json::Number(-32601.0)), ("message", text("not supported"))])),
        };
        self.send(object([("jsonrpc", text("2.0")), ("id", id), answer]));
    }

    fn change(&mut self, file: PathBuf) {
        if !self.changed.contains(&file) {
            self.changed.push(file);
        }
    }

    /// After a file is closed: what it showed goes, unless another open file
    /// belongs to the same program.
    fn close(&mut self, file: &Path) {
        self.changed.retain(|f| f != file);
        let alone = program_of(file).unwrap_or_else(|| file.to_path_buf());
        match self.open.keys().find(|open| program_of(open).as_ref() == Some(&alone)).cloned() {
            Some(other) => self.change(other),
            None => {
                self.programs.remove(&alone);
                self.publish(alone, BTreeMap::new());
            }
        }
    }

    fn check_changed(&mut self) {
        let mut done = HashSet::new();
        for file in std::mem::take(&mut self.changed) {
            // In this order: a file's errors can move from one owner to the
            // next.
            let mut found = Vec::new();
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                found = self.check(&file, &mut done);
            }));
            if result.is_err() {
                self.log(format!(
                    "the compiler stopped while it checked {}: this is a defect of jackc",
                    file.display()
                ));
            }
            for (owner, errors) in found {
                self.publish(owner, errors);
            }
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
            return only(locate(&report.source, &report.unexpected));
        }
        // A library's file is checked in the programs that use it.
        let programs: Vec<PathBuf> = match program_of(file) {
            Some(program) => vec![program],
            None => {
                let users: Vec<PathBuf> = self
                    .programs
                    .iter()
                    .filter(|(program, files)| files.contains(file) && self.is_open(program))
                    .map(|(program, _)| program.clone())
                    .collect();
                if users.is_empty() { self.user_of(file).into_iter().collect() } else { users }
            }
        };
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
        let files = sources(dir).and_then(|mut files| {
            files.extend(flags.modules()?);
            distinct(&files)?;
            Ok(files)
        });
        let mut files = match files {
            Ok(files) => files,
            Err(errors) => return wrong(errors.join("\n")),
        };
        for file in &mut files {
            if let Some(content) = self.open.get(Path::new(&file.path)) {
                file.text = content.clone();
            }
        }
        self.programs.insert(dir.to_path_buf(), files.iter().map(|f| PathBuf::from(&f.path)).collect());
        let mut out: Errors = BTreeMap::new();
        for mut error in located_errors(&files, &flags.setup) {
            // The standard library is in the compiler: no file to show.
            if !Path::new(&error.path).is_absolute() {
                error = Located::start(&main, format!("in {}: {}", error.path, error.message));
            }
            out.entry(PathBuf::from(&error.path)).or_default().push(error);
        }
        out
    }

    /// A program of the editor's directories that uses a library's file.
    fn user_of(&self, file: &Path) -> Option<PathBuf> {
        let mut dirs = self.folders.clone();
        let mut seen = 0;
        while let Some(dir) = dirs.pop() {
            seen += 1;
            if seen > 5_000 {
                return None;
            }
            if dir.join("main.jack").is_file() {
                let uses = |flags: Flags| flags.with.iter().any(|w| file == w || file.starts_with(w));
                if Flags::near(&dir).ok().flatten().is_some_and(uses) {
                    return Some(dir);
                }
                continue;
            }
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let skipped = name.starts_with('.') || matches!(name.as_str(), "target" | "node_modules");
                if !skipped && entry.file_type().is_ok_and(|t| t.is_dir()) {
                    dirs.push(entry.path());
                }
            }
        }
        None
    }

    /// Shows a program's errors, and removes those it does not have any more.
    fn publish(&mut self, owner: PathBuf, errors: Errors) {
        let before = self.shown.remove(&owner).unwrap_or_default();
        let gone: Vec<PathBuf> = before.into_iter().filter(|file| !errors.contains_key(file)).collect();
        let with_errors: Vec<PathBuf> =
            errors.iter().filter(|(_, list)| !list.is_empty()).map(|(file, _)| file.clone()).collect();
        if !with_errors.is_empty() {
            self.shown.insert(owner, with_errors);
        }
        for (file, list) in errors.into_iter().chain(gone.into_iter().map(|file| (file, Vec::new()))) {
            let position =
                |(line, character): (usize, usize)| object([("line", number(line)), ("character", number(character))]);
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
    fn uris() {
        let path = Path::new("/home/a b/é#.jack");
        assert_eq!(uri_of_path(path), "file:///home/a%20b/%C3%A9%23.jack");
        assert_eq!(path_of_uri(&uri_of_path(path)).as_deref(), Some(path));
        assert_eq!(path_of_uri("untitled:x"), None);
    }
}
