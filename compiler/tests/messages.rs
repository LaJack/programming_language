//! The errors of common mistakes, word for word: tests/messages.txt has the
//! programs and what the compiler says of them. JACKC_BLESS=1 rewrites it.

use std::path::Path;

use jackc::build::errors_of;
use jackc::sema::SourceFile;

fn file(name: &str, text: &str) -> SourceFile {
    SourceFile { name: name.into(), path: format!("{name}.jack"), text: text.into() }
}

#[test]
fn messages() {
    jackc::with_stack(check_messages);
}

fn check_messages() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/messages.txt");
    let text = std::fs::read_to_string(&path).unwrap();
    let mut parts = text.split("=== ");
    let mut blessed = parts.next().unwrap().to_string();
    let mut uart: Option<String> = None;
    let mut wrong = Vec::new();
    let mut count = 0;
    for part in parts {
        let (name, rest) = part.split_once('\n').unwrap();
        let (program, expected) = rest.split_once("\n---\n").unwrap();
        let program = format!("{program}\n");
        if name == "uart.jack" {
            let errors = errors_of(&[file("uart", &program), file("main", "never main() { loop { } }\n")]);
            assert!(errors.is_empty(), "{errors:?}");
            uart = Some(program);
            blessed += &format!("=== {part}");
            continue;
        }
        let mut files = vec![file("main", &program)];
        files.extend(uart.as_ref().map(|text| file("uart", text)));
        let errors = errors_of(&files).join("\n");
        count += 1;
        if errors.is_empty() {
            wrong.push(format!("{name}: no error"));
        } else if errors != expected.trim_end() {
            wrong.push(format!("{name}: expected\n{}\ngot\n{errors}", expected.trim_end()));
        }
        blessed += &format!("=== {name}\n{program}---\n{errors}\n\n");
    }
    assert!(count > 100, "{count} cases only");
    if std::env::var_os("JACKC_BLESS").is_some() {
        std::fs::write(&path, format!("{}\n", blessed.trim_end())).unwrap();
        return;
    }
    assert!(wrong.is_empty(), "\n{}\n", wrong.join("\n\n"));
}
