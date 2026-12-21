//! The language server, `jackc lsp`, as an editor uses it: files opened,
//! changed without being saved, and closed, and the errors it shows.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use jackc::json::{Json, number, object, text};

struct Editor {
    child: Child,
    input: ChildStdin,
    messages: Receiver<Json>,
    /// The errors shown, by file: line, character, message.
    shown: BTreeMap<String, Vec<(usize, usize, String)>>,
    version: usize,
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).canonicalize().unwrap()
}

fn uri(path: &Path) -> String {
    format!("file://{}", path.display())
}

impl Editor {
    fn start(folder: &Path) -> Editor {
        let mut child = Command::new(env!("CARGO_BIN_EXE_jackc"))
            .arg("lsp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let (sender, messages) = channel();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        std::thread::spawn(move || {
            loop {
                let mut header = String::new();
                if output.read_line(&mut header).unwrap_or(0) == 0 {
                    return;
                }
                let length = header.trim().strip_prefix("Content-Length: ").unwrap().parse().unwrap();
                output.read_line(&mut header).unwrap();
                let mut body = vec![0; length];
                output.read_exact(&mut body).unwrap();
                sender.send(Json::parse(std::str::from_utf8(&body).unwrap()).unwrap()).unwrap();
            }
        });
        let input = child.stdin.take().unwrap();
        let mut editor = Editor { child, input, messages, shown: BTreeMap::new(), version: 0 };
        let folder = object([("uri", text(uri(folder))), ("name", text("test"))]);
        editor.request("initialize", object([("workspaceFolders", Json::List(vec![folder]))]));
        let answer = editor.messages.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(answer.get("result").get("capabilities").get("textDocumentSync"), &number(1));
        editor.notify("initialized", object([]));
        editor
    }

    fn send(&mut self, message: Json) {
        let body = message.to_string();
        write!(self.input, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    }

    fn request(&mut self, method: &str, params: Json) {
        self.send(object([("id", number(1)), ("method", text(method)), ("params", params)]));
    }

    fn notify(&mut self, method: &str, params: Json) {
        self.send(object([("method", text(method)), ("params", params)]));
    }

    fn open(&mut self, path: &Path, content: &str) {
        let document = object([("uri", text(uri(path))), ("text", text(content))]);
        self.notify("textDocument/didOpen", object([("textDocument", document)]));
    }

    fn change(&mut self, path: &Path, content: &str) {
        self.version += 1;
        let document = object([("uri", text(uri(path))), ("version", number(self.version))]);
        let changes = Json::List(vec![object([("text", text(content))])]);
        self.notify("textDocument/didChange", object([("textDocument", document), ("contentChanges", changes)]));
    }

    fn close(&mut self, path: &Path) {
        let document = object([("uri", text(uri(path)))]);
        self.notify("textDocument/didClose", object([("textDocument", document)]));
    }

    /// The errors shown once the server is quiet.
    fn settle(&mut self) -> Vec<String> {
        let mut wait = Duration::from_secs(5);
        while let Ok(message) = self.messages.recv_timeout(wait) {
            wait = Duration::from_millis(700);
            let params = message.get("params");
            assert_eq!(message.get("method").as_str(), Some("textDocument/publishDiagnostics"), "{message}");
            let uri = params.get("uri").as_str().unwrap();
            let name = uri.rsplit('/').next().unwrap().to_string();
            let place = |p: &Json, key: &str| p.get(key).to_string().parse::<usize>().unwrap();
            let errors = params.get("diagnostics").as_list().iter().map(|d| {
                let start = d.get("range").get("start");
                (place(start, "line") + 1, place(start, "character") + 1, d.get("message").as_str().unwrap().into())
            });
            self.shown.insert(name, errors.collect());
        }
        let shown = self.shown.iter().flat_map(|(file, errors)| {
            errors.iter().map(move |(line, character, message)| format!("{file}:{line}:{character}: {message}"))
        });
        shown.collect()
    }

    fn stop(mut self) {
        self.request("shutdown", Json::Null);
        self.notify("exit", Json::Null);
        assert_eq!(self.child.wait().unwrap().code(), Some(0));
    }
}

fn load(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

const NOTHING: [&str; 0] = [];

/// A program of several modules, with the board and the target of its
/// jack.flags.
#[test]
fn a_program() {
    let shell = root().join("examples/shell");
    let (parse, commands) = (shell.join("parse.jack"), shell.join("commands.jack"));
    let content = load(&parse);
    let mut editor = Editor::start(&root());
    editor.open(&parse, &content);
    assert_eq!(editor.settle(), NOTHING);
    // Not saved, after characters that take several bytes.
    let typed = content.replacen("mut u64 value = 0;", "/*é😀*/", 1);
    let mut wrong = content.replacen("    mut u64 value = 0;", "    // é😀\n    char c = 'é'; mut u64 value = 0;", 1);
    assert_ne!(typed, content);
    editor.change(&parse, &wrong);
    let errors = editor.settle();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains(":14: 'é' takes 2 bytes"), "{errors:?}");
    // What another module gets wrong is shown there, open or not.
    wrong = content.replace("public u64 number(str text)", "public u32 number(str text)");
    editor.change(&parse, &wrong);
    let errors = editor.settle();
    assert!(errors.iter().any(|e| e.starts_with("commands.jack:") && e.contains("found u32")), "{errors:?}");
    // Both files as typed.
    let fixed = load(&commands).replace("return parse.number(", "return 1 + parse.number(");
    editor.open(&commands, &fixed);
    editor.change(&parse, &content);
    let errors = editor.settle();
    assert!(errors.iter().all(|e| e.starts_with("commands.jack:")) && !errors.is_empty(), "{errors:?}");
    // Closed without being saved: the file is what the disk has.
    editor.close(&commands);
    assert_eq!(editor.settle(), NOTHING);
    // Nothing is shown of a program that is not open.
    editor.change(&parse, "u32 x = ;");
    assert_eq!(editor.settle(), ["parse.jack:1:9: expected an expression, found `;`"]);
    editor.close(&parse);
    assert_eq!(editor.settle(), NOTHING);
    editor.stop();
}

/// A file outside a program is checked in one that uses it, or alone.
#[test]
fn libraries() {
    let driver = root().join("drivers/pl011.jack");
    let content = load(&driver);
    let mut editor = Editor::start(&root().join(".."));
    editor.open(&driver, &content.replace("while (uart.flags.tx_full)", "while (uart.flags.tx_ful)"));
    let errors = editor.settle();
    assert!(
        errors.len() == 1 && errors[0].contains("Flags has no field tx_ful: did you mean `tx_full`?"),
        "{errors:?}"
    );
    editor.change(&driver, &content);
    assert_eq!(editor.settle(), NOTHING);
    let board = root().join("boards/lx2160ardb/board.jack");
    editor.open(&board, &format!("{}\nu32 x\n", load(&board)));
    let errors = editor.settle();
    assert!(errors.len() == 1 && errors[0].starts_with("board.jack:"), "{errors:?}");
    editor.stop();
}

/// The reference's examples have errors on purpose, on lines that say so.
#[test]
fn examples_of_the_reference() {
    let file = root().join("../documentation/language_references/arithmetic/overflow.jack").canonicalize().unwrap();
    let mut editor = Editor::start(&root());
    editor.open(&file, &load(&file));
    assert_eq!(editor.settle(), NOTHING);
    editor.change(&file, "u8 a = 300;  // error: too large\nu8 b = 301;\nu8 c = undeclared_is_fine;\n");
    assert_eq!(editor.settle(), ["overflow.jack:2:8: 301 does not fit in u8"]);
    editor.stop();
}

/// What cannot be read is said, and does not stop the server.
#[test]
fn flags_and_unknown_messages() {
    let dir = std::env::temp_dir().join(format!("jackc-lsp-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let main = dir.join("main.jack");
    std::fs::write(&main, "never main() { loop { } }\n").unwrap();
    std::fs::write(dir.join("jack.flags"), "--wth ../board\n").unwrap();
    let mut editor = Editor::start(&dir);
    editor.request("textDocument/hover", Json::Null);
    let answer = editor.messages.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(answer.get("error").get("code"), &Json::Number(-32601.0));
    editor.open(&main, &load(&main));
    let errors = editor.settle();
    assert!(errors[0].contains("jack.flags:1: expected --with PATH"), "{errors:?}");
    std::fs::write(dir.join("jack.flags"), "--with nowhere\n").unwrap();
    editor.notify("workspace/didChangeWatchedFiles", object([]));
    let errors = editor.settle();
    assert!(errors[0].contains("nowhere: --with takes a directory"), "{errors:?}");
    std::fs::write(dir.join("jack.flags"), "").unwrap();
    editor.notify("textDocument/didSave", object([]));
    assert_eq!(editor.settle(), NOTHING);
    editor.stop();
    std::fs::remove_dir_all(&dir).unwrap();
}
