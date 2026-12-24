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
        let operations = object([("resourceOperations", Json::List(vec![text("rename")]))]);
        let capabilities = object([("workspace", object([("workspaceEdit", operations)]))]);
        let params = [("workspaceFolders", Json::List(vec![folder])), ("capabilities", capabilities)];
        editor.request("initialize", object(params));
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

/// The place of `name` in a file, after `before`.
fn place(content: &str, before: &str, name: &str) -> (usize, usize) {
    let at = content.find(before).unwrap() + before.len();
    let at = at + content[at..].find(name).unwrap();
    let line = content[..at].matches('\n').count();
    (line, content[content[..at].rfind('\n').map_or(0, |i| i + 1)..at].encode_utf16().count())
}

impl Editor {
    fn ask(&mut self, method: &str, file: &Path, (line, character): (usize, usize)) -> Json {
        let document = object([("uri", text(uri(file)))]);
        let position = object([("line", number(line)), ("character", number(character))]);
        self.request(method, object([("textDocument", document), ("position", position)]));
        loop {
            let message = self.messages.recv_timeout(Duration::from_secs(5)).unwrap();
            if message.get("id") == &number(1) {
                return message.get("result").clone();
            }
        }
    }

    /// Where a definition is: the end of its path, and what the place holds.
    fn definition(&mut self, file: &Path, at: (usize, usize)) -> Vec<(String, String)> {
        let answer = self.ask("textDocument/definition", file, at);
        let one = |l: &Json| {
            let path = l.get("uri").as_str().unwrap().strip_prefix("file://").unwrap().to_string();
            let (start, end) = (l.get("range").get("start"), l.get("range").get("end"));
            let line = load(Path::new(&path)).lines().nth(start.get("line").as_index().unwrap()).unwrap().to_string();
            let columns = start.get("character").as_index().unwrap()..end.get("character").as_index().unwrap();
            (path, line[columns].to_string())
        };
        answer.as_list().iter().map(one).collect()
    }
}

/// Where names are declared, in this file, in another or in the library, and
/// while the text cannot be read.
#[test]
fn definitions() {
    let shell = root().join("examples/shell");
    let commands = shell.join("commands.jack");
    let content = load(&commands);
    let mut editor = Editor::start(&root());
    editor.open(&commands, &content);
    // Before any check: the answer waits for one.
    let at = place(&content, "return parse.", "number");
    let number_of = (shell.join("parse.jack").display().to_string(), "number".to_string());
    assert_eq!(editor.definition(&commands, at), std::slice::from_ref(&number_of));
    // A module is the start of its file.
    let at = place(&content, "return ", "parse");
    assert_eq!(editor.definition(&commands, at), [(number_of.0.clone(), String::new())]);
    // The library's source is there; elsewhere it is a copy.
    let at = place(&content, "\n", "u64");
    let library = root().join("std/types.jack").display().to_string();
    assert_eq!(editor.definition(&commands, at), [(library, "uint".into())]);
    // Lines above, and an error of syntax below: what was known is moved.
    let typed = format!("// é\n\n{}\nu32 x = ;", content);
    editor.change(&commands, &typed);
    let at = place(&typed, "return parse.", "number");
    // Both at once are one change, from the first to the last.
    assert_eq!(editor.definition(&commands, at), []);
    let typed = format!("{}\nu32 x = ;", content);
    editor.change(&commands, &typed);
    let at = place(&typed, "return parse.", "number");
    assert_eq!(editor.definition(&commands, at), [number_of]);
    let hover = editor.ask("textDocument/hover", &commands, at);
    let shown = hover.get("contents").get("value").as_str().unwrap();
    assert!(shown.contains("public u64 number(str text) fails"), "{shown}");
    assert_eq!(hover.get("range").get("start").get("character").as_index(), Some(at.1));
    // Nothing between two names, nor in a file nobody knows.
    assert_eq!(editor.ask("textDocument/hover", &commands, (0, 0)), Json::Null);
    assert_eq!(editor.ask("textDocument/definition", &shell.join("none.jack"), (0, 0)), Json::Null);
    editor.stop();
}

/// The uses of a driver's function are in the programs that have it, open or
/// not; what no program has is said.
#[test]
fn completion() {
    let mut editor = Editor::start(&root());
    let labels = |list: &Json| -> Vec<String> {
        list.as_list().iter().map(|i| i.get("label").as_str().unwrap().to_string()).collect()
    };
    // In a program, without waiting for its check.
    let main = root().join("examples/shell/main.jack");
    let content = load(&main);
    let text_typed = content.replacen("never main() {", "never main() {\n    board.", 1);
    let at = place(&text_typed, "    ", "board.\n");
    let at = (at.0, at.1 + "board.".len());
    editor.open(&main, &text_typed);
    let list = editor.ask("textDocument/completion", &main, at);
    assert!(labels(&list).contains(&"write".into()), "{list}");
    let write = list.as_list().iter().find(|i| i.get("label").as_str() == Some("write")).unwrap();
    assert_eq!(write.get("kind"), &number(3));
    assert!(write.get("documentation").get("value").as_str().unwrap().contains("void write("), "{write}");
    // Then what it takes.
    editor.change(&main, &text_typed.replacen("board.\n", "board.write(1, \n", 1));
    let help = editor.ask("textDocument/signatureHelp", &main, (at.0, at.1 + "write(1, ".len()));
    let label = help.get("signatures").as_list()[0].get("label").as_str().unwrap().to_string();
    assert_eq!((label.as_str(), help.get("activeParameter")), ("void write(in b8[] bytes)", &number(1)));
    // In a library, by a program that uses it, and in an example.
    let driver = root().join("drivers/pl011.jack");
    let content = load(&driver);
    editor.open(&driver, &content);
    let list = editor.ask("textDocument/completion", &driver, place(&content, "public void ", "write("));
    assert_eq!(list, Json::List(Vec::new()));
    let at = place(&content, "public void write(", "Pl011*");
    let list = editor.ask("textDocument/completion", &driver, at);
    assert!(labels(&list).contains(&"Pl011".into()), "{list}");
    let example =
        root().join("../documentation/language_references/data_types/backed_enums.jack").canonicalize().unwrap();
    let content = load(&example);
    editor.open(&example, &content);
    let list = editor.ask("textDocument/completion", &example, place(&content, "= PinMode.", "from(raw_mode)"));
    assert!(labels(&list).contains(&"from".into()) && labels(&list).contains(&"output".into()), "{list}");
}

#[test]
fn references_and_rename() {
    let driver = root().join("drivers/pl011.jack");
    let content = load(&driver);
    let mut editor = Editor::start(&root());
    editor.open(&driver, &content);
    let at = place(&content, "public void ", "write");
    let list = editor.ask("textDocument/references", &driver, at);
    let mut files: Vec<String> = list
        .as_list()
        .iter()
        .map(|l| l.get("uri").as_str().unwrap().rsplit("/compiler/").next().unwrap().to_string())
        .collect();
    files.dedup();
    assert!(
        files.contains(&"drivers/pl011.jack".into()) && files.contains(&"boards/qemu_virt/board.jack".into()),
        "{files:?}"
    );
    let answer = editor.ask("textDocument/prepareRename", &driver, at);
    assert_eq!(answer.get("placeholder").as_str(), Some("write"));
    // The same places, but for the board that no jack.flags has.
    let document = object([("uri", text(uri(&driver)))]);
    let position = object([("line", number(at.0)), ("character", number(at.1))]);
    let rename = |name: &str| {
        object([("textDocument", document.clone()), ("position", position.clone()), ("newName", text(name))])
    };
    editor.request("textDocument/rename", rename("send"));
    let mut warning = None;
    let answer = loop {
        let message = editor.messages.recv_timeout(Duration::from_secs(20)).unwrap();
        if message.get("method").as_str() == Some("window/showMessage") {
            warning = message.get("params").get("message").as_str().map(String::from);
        } else if message.get("id") == &number(1) {
            break message.get("result").clone();
        }
    };
    let Json::Object(changes) = answer.get("changes") else { panic!("{answer}") };
    let edits: usize = changes.iter().map(|(_, edits)| edits.as_list().len()).sum();
    assert_eq!(edits, list.as_list().len());
    assert!(warning.as_ref().is_some_and(|w| w.contains("boards/lx2160ardb/board.jack:")), "{warning:?}");
    // Refused, with the reason.
    editor.request("textDocument/rename", rename("Data"));
    let answer = editor.messages.recv_timeout(Duration::from_secs(20)).unwrap();
    let message = answer.get("error").get("message").as_str().unwrap().to_string();
    assert!(message.contains("Data"), "{message}");
    // An example of the reference is alone.
    let file = root().join("../documentation/language_references/functions/operators.jack").canonicalize().unwrap();
    let content = load(&file);
    editor.open(&file, &content);
    let at = place(&content, "mut Q16 ", "sum");
    assert_eq!(editor.ask("textDocument/references", &file, at).as_list().len(), 2);
    editor.stop();
}

/// The library is a copy to read when its source is not in the editor.
#[test]
fn a_copy_of_the_library() {
    let dir = std::env::temp_dir().join(format!("jackc-copy-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let main = dir.join("main.jack");
    let content = "never main() {\n    u32 x = 1;\n    assert(x == 1);\n    loop { }\n}\n";
    std::fs::write(&main, content).unwrap();
    let mut editor = Editor::start(&dir);
    editor.open(&main, content);
    let found = editor.definition(&main, (1, 5));
    let [(path, name)] = &found[..] else { panic!("{found:?}") };
    assert!(path.ends_with("/std/types.jack") && path.contains("/jackc/") && name == "uint", "{found:?}");
    let copy = Path::new(path);
    assert!(std::fs::metadata(copy).unwrap().permissions().readonly());
    editor.stop();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn an_outline() {
    let file = root().join("drivers/pl011.jack");
    let mut editor = Editor::start(&root());
    editor.open(&file, "struct A {\n    u32 b;\n    u32 c() { return 1; }\n}\nu32 x = ;\nenum E { f, g }\n");
    let outline = editor.ask("textDocument/documentSymbol", &file, (0, 0));
    fn names(list: &Json) -> String {
        let one = |s: &Json| format!("{}[{}]", s.get("name").as_str().unwrap(), names(s.get("children")));
        list.as_list().iter().map(one).collect::<Vec<_>>().join(" ")
    }
    assert_eq!(names(&outline), "A[b[] c[]] E[f[] g[]]");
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
    editor.request("textDocument/documentLink", Json::Null);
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

/// The name of a module is that of its file: either changes the other, and the
/// jack.flags that has its path.
#[test]
fn modules() {
    let dir = std::env::temp_dir().join(format!("jackc-modules-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("app")).unwrap();
    std::fs::create_dir_all(dir.join("boards/one")).unwrap();
    let dir = dir.canonicalize().unwrap();
    let content = "import board;\nimport led;\nnever main() { board.on(); led.on(); loop { } }\n";
    let flags = "# the board\n--with ../boards/one # é\n--with ../led.jack\n";
    let files = [
        ("app/main.jack", content),
        ("app/jack.flags", flags),
        ("boards/one/board.jack", "public void on() { }\n"),
        ("led.jack", "public void on() { }\n"),
        ("spare.jack", "import board;\n"),
    ];
    for (path, content) in files {
        std::fs::write(dir.join(path), content).unwrap();
    }
    let main = dir.join("app/main.jack");
    let mut editor = Editor::start(&dir);
    editor.open(&main, content);
    // Each edit as `file:line:character-character text`.
    let shown = |uri: &Json, edits: &Json| {
        let file = uri.as_str().unwrap().rsplit('/').next().unwrap().to_string();
        let edit = |e: &Json| {
            let (start, end) = (e.get("range").get("start"), e.get("range").get("end"));
            let (line, from, to) = (start.get("line"), start.get("character"), end.get("character"));
            format!("{file}:{line}:{from}-{to} {}", e.get("newText").as_str().unwrap())
        };
        edits.as_list().iter().map(edit).collect::<Vec<_>>()
    };
    let at = place(content, "import ", "led");
    let mut rename = |name: &str| {
        let position = object([("line", number(at.0)), ("character", number(at.1))]);
        let document = object([("uri", text(uri(&main)))]);
        let params = [("textDocument", document), ("position", position), ("newName", text(name))];
        editor.request("textDocument/rename", object(params));
        loop {
            let answer = editor.messages.recv_timeout(Duration::from_secs(20)).unwrap();
            if answer.get("id") == &number(1) {
                return answer;
            }
        }
    };
    let answer = rename("lamp");
    let [first, second, last] = answer.get("result").get("documentChanges").as_list() else { panic!("{answer}") };
    let edits = |c: &Json| shown(c.get("textDocument").get("uri"), c.get("edits"));
    assert_eq!(edits(first), ["jack.flags:2:7-18 ../lamp.jack"]);
    assert_eq!(edits(second), ["main.jack:1:7-10 lamp", "main.jack:2:27-30 lamp"]);
    assert_eq!(last.get("kind").as_str(), Some("rename"));
    assert_eq!(last.get("newUri").as_str(), Some(&*uri(&dir.join("lamp.jack"))));
    let answer = rename("board");
    assert!(answer.get("error").get("message").as_str().unwrap().contains("a module board already"), "{answer}");
    // Files and directories that the editor is about to move.
    let mut moving = |from: &str, to: &str| {
        let file = object([("oldUri", text(uri(&dir.join(from)))), ("newUri", text(uri(&dir.join(to))))]);
        editor.request("workspace/willRenameFiles", object([("files", Json::List(vec![file]))]));
        let mut warning = None;
        loop {
            let message = editor.messages.recv_timeout(Duration::from_secs(20)).unwrap();
            if message.get("method").as_str() == Some("window/showMessage") {
                warning = message.get("params").get("message").as_str().map(String::from);
            } else if message.get("id") == &number(1) {
                let changes = match message.get("result").get("changes") {
                    Json::Object(changes) => changes.clone(),
                    _ => Vec::new(),
                };
                return (changes.iter().flat_map(|(uri, edits)| shown(&text(uri), edits)).collect::<Vec<_>>(), warning);
            }
        }
    };
    let expected = ["jack.flags:1:7-20 ../boards/two"].map(String::from).to_vec();
    assert_eq!(moving("boards/one", "boards/two"), (expected, None));
    let expected = ["main.jack:0:7-12 panel", "main.jack:2:15-20 panel"].map(String::from).to_vec();
    let (edits, warning) = moving("boards/one/board.jack", "boards/one/panel.jack");
    assert_eq!(edits, expected);
    assert!(warning.as_ref().is_some_and(|w| w.ends_with("not changed: spare.jack:1")), "{warning:?}");
    let expected =
        ["jack.flags:1:7-20 ../../boards/one", "jack.flags:2:7-18 ../../led.jack"].map(String::from).to_vec();
    assert_eq!(moving("app", "apps/first"), (expected, None));
    assert_eq!(moving("notes.txt", "other.txt"), (Vec::new(), None));
    let (none, warning) = moving("led.jack", "my-led.jack");
    assert!(none.is_empty() && warning.unwrap().contains("the imports are not changed: `my-led` cannot name"));
    editor.stop();
    for (path, _) in files {
        std::fs::remove_file(dir.join(path)).unwrap();
    }
    for path in ["boards/one", "boards", "app", ""] {
        std::fs::remove_dir(dir.join(path)).unwrap();
    }
}

const SEND: &str = "public void send(u8 x) { u8 y = x; }\n";
const SENDS: &str = "import lib;\nnever main() { lib.send(1); loop { } }\n";

/// Files in a new directory, removed with it.
struct Files(PathBuf);

impl Files {
    fn new(name: &str, files: &[(&str, &str)]) -> Files {
        let dir = std::env::temp_dir().join(format!("jackc-{name}-{}", std::process::id()));
        for (path, content) in files {
            std::fs::create_dir_all(dir.join(path).parent().unwrap()).unwrap();
            std::fs::write(dir.join(path), content).unwrap();
        }
        Files(dir.canonicalize().unwrap())
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A library's file closed without being saved: what it caused goes.
#[test]
fn a_library_closed() {
    let files = [("app/main.jack", SENDS), ("app/jack.flags", "--with ../lib\n"), ("lib/lib.jack", SEND)];
    let dir = Files::new("closed", &files);
    let (lib, main) = (dir.0.join("lib/lib.jack"), dir.0.join("app/main.jack"));
    let mut editor = Editor::start(&dir.0);
    // Alone, and with the program open.
    for with_program in [false, true] {
        if with_program {
            editor.open(&main, SENDS);
        }
        editor.open(&lib, &SEND.replace("send", "sent"));
        let errors = editor.settle();
        assert!(errors.len() == 1 && errors[0].contains("lib has no declaration send"), "{errors:?}");
        editor.close(&lib);
        assert_eq!(editor.settle(), NOTHING);
        editor.open(&lib, &SEND.replace("u8 y = x", "u8 y = true"));
        assert_eq!(editor.settle().len(), 1);
        editor.close(&lib);
        assert_eq!(editor.settle(), NOTHING);
    }
    // The program closed: the library that is still open keeps its errors.
    editor.open(&lib, &SEND.replace("u8 y = x", "u8 y = true"));
    editor.settle();
    editor.close(&main);
    assert_eq!(editor.settle().len(), 1);
    editor.stop();
}

/// A rename changes the programs that are not in the editor's directories, once
/// they are known, and those that are under another. A directory open twice is
/// read once.
#[test]
fn renames_in_every_program() {
    let flags = "--with ../lib\n";
    let dir = Files::new(
        "programs",
        &[
            ("app/main.jack", SENDS),
            ("app/jack.flags", flags),
            ("out/main.jack", SENDS),
            ("out/jack.flags", flags),
            ("lib/lib.jack", SEND),
            ("notes/spare/loose.jack", "void f() { send(); }\n"),
            ("outer/main.jack", "never main() { loop { } }\n"),
            ("outer/nested/main.jack", SENDS),
            ("outer/nested/jack.flags", "--with ../../lib\n"),
        ],
    );
    let path = |name: &str| dir.0.join(name);
    let rename = |editor: &mut Editor| {
        let position = object([("line", number(0)), ("character", number(13))]);
        let document = object([("uri", text(uri(&path("lib/lib.jack"))))]);
        let params = [("textDocument", document), ("position", position), ("newName", text("put"))];
        editor.request("textDocument/rename", object(params));
        let mut warnings = Vec::new();
        loop {
            let message = editor.messages.recv_timeout(Duration::from_secs(20)).unwrap();
            if message.get("method").as_str() == Some("window/showMessage") {
                warnings.push(message.get("params").get("message").as_str().unwrap().to_string());
            } else if message.get("id") == &number(1) {
                let Json::Object(changes) = message.get("result").get("changes") else {
                    return (vec![message.get("error").get("message").as_str().unwrap().to_string()], warnings);
                };
                let short = |uri: &String| uri.split_once(&*dir.0.to_string_lossy()).unwrap().1.to_string();
                return (changes.iter().map(|(uri, _)| short(uri)).collect::<Vec<_>>(), warnings);
            }
        }
    };
    let folder = |name: &str| object([("uri", text(uri(&path(name)))), ("name", text(name))]);
    let folders =
        |added: Vec<Json>| object([("event", object([("added", Json::List(added)), ("removed", Json::List(vec![]))]))]);
    let two = ["/app/main.jack", "/lib/lib.jack"].map(String::from).to_vec();
    let three = ["/app/main.jack", "/lib/lib.jack", "/out/main.jack"].map(String::from).to_vec();
    // Another program is open, or its directory is.
    for by_folder in [false, true] {
        let mut editor = Editor::start(&path("app"));
        editor.open(&path("app/main.jack"), SENDS);
        editor.settle();
        assert_eq!(rename(&mut editor).0, two);
        if by_folder {
            editor.notify("workspace/didChangeWorkspaceFolders", folders(vec![folder("out")]));
        } else {
            editor.open(&path("out/main.jack"), SENDS);
        }
        editor.settle();
        assert_eq!(rename(&mut editor).0, three);
        editor.stop();
    }
    let mut editor = Editor::start(&path("lib"));
    editor.notify(
        "workspace/didChangeWorkspaceFolders",
        folders(vec![folder("notes"), folder("notes/spare"), folder("app")]),
    );
    editor.open(&path("app/main.jack"), SENDS);
    editor.settle();
    let (_, warnings) = rename(&mut editor);
    assert!(warnings.len() == 1 && warnings[0].matches("loose.jack").count() == 1, "{warnings:?}");
    // The program above has the one under it, without what that one uses.
    editor.notify("workspace/didChangeWorkspaceFolders", folders(vec![folder("outer")]));
    let refused = rename(&mut editor).0;
    assert!(refused[0].contains("send is also at main.jack:2"), "{refused:?}");
    editor.stop();
}

/// The errors of every program that has a file, whichever is checked last, and
/// none of a program that has it no more.
#[test]
fn a_library_of_two_programs() {
    let lib = format!("{SEND}comptime if (@build.checked) {{ u8 z = true; }}\n");
    let files = [
        ("a/main.jack", SENDS),
        ("a/jack.flags", "--with ../lib\n--checked\n"),
        ("b/main.jack", SENDS),
        ("b/jack.flags", "--with ../lib\n--unchecked\n"),
        ("lib/lib.jack", &lib),
    ];
    let dir = Files::new("shared", &files);
    let path = |name: &str| dir.0.join(name);
    // The programs are in no order: once could be luck.
    for _ in 0..4 {
        let mut editor = Editor::start(&dir.0);
        for file in ["a/main.jack", "b/main.jack"] {
            editor.open(&path(file), SENDS);
        }
        editor.open(&path("lib/lib.jack"), &lib);
        let shown = editor.settle();
        assert!(shown.len() == 1 && shown[0].starts_with("lib.jack:2:"), "{shown:?}");
        editor.change(&path("lib/lib.jack"), &format!("{lib}// typed\n"));
        assert_eq!(editor.settle(), shown);
        // An error in both is shown once.
        editor.change(&path("lib/lib.jack"), &lib.replace("u8 y = x", "u8 y = true"));
        assert_eq!(editor.settle().len(), 2);
        editor.change(&path("lib/lib.jack"), &lib);
        assert_eq!(editor.settle(), shown);
        // Only the other program is left.
        editor.close(&path("lib/lib.jack"));
        editor.close(&path("a/main.jack"));
        assert_eq!(editor.settle(), NOTHING);
        editor.stop();
    }
}

/// A program checked for its library only is still checked once another one is
/// open: its errors are not those of an older text.
#[test]
fn errors_of_a_program_that_is_not_open() {
    let flags = "--with ../lib\n";
    let files = [
        ("a/main.jack", SENDS),
        ("a/jack.flags", flags),
        ("b/main.jack", SENDS),
        ("b/jack.flags", flags),
        ("lib/lib.jack", SEND),
    ];
    let dir = Files::new("unopened", &files);
    let lib = dir.0.join("lib/lib.jack");
    let wrong = SEND.replace("u8 y = x", "u8 y = true");
    for program in ["a", "b"] {
        let mut editor = Editor::start(&dir.0);
        editor.open(&lib, &wrong);
        assert_eq!(editor.settle().len(), 1);
        editor.open(&dir.0.join(program).join("main.jack"), SENDS);
        assert_eq!(editor.settle().len(), 1);
        editor.change(&lib, SEND);
        assert_eq!(editor.settle(), NOTHING);
        editor.stop();
    }
}
