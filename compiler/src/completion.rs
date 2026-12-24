//! What can be written where an editor's cursor is.
//!
//! The name there is typed only in part, and what follows it is not typed yet:
//! the checker reads the program with a name of its own there (`sema::HERE`),
//! and with the least after it that makes the text one the parser accepts.

use std::ops::Range;

use crate::lexer::lex;
use crate::names::{Names, Proposal, Proposed, identifiers};
use crate::parser::{Mode, parse};
use crate::rename::Unit;
use crate::sema::{HERE, SourceFile};
use crate::token::{Tok, Token};

/// What can complete what is being typed, before what closes the parentheses it
/// leaves open, and after: a type has a name, a loop its list...
const INSIDE_OPEN: &[&str] = &["", " = 0", " x", " x : x", "()", ") x", ") 0 else 0"];
const AFTER: &[&str] =
    &["", ";", ",", " {", " {}", " => {}", " => {", " x;", " = 0;", " x = 0;", " else 0;", " 0 else 0;", " x() {}"];

/// How many ways of completing it the checker tries, at most.
const TRIES: usize = 3;

/// What starts a statement, and what a module or a type's body declares.
const STATEMENTS: &[&str] = &[
    "break", "comptime", "continue", "critical", "defer", "errdefer", "fail", "for", "if", "loop", "match", "mut",
    "return", "shared", "try", "volatile", "while",
];
const DECLARATIONS: &[&str] = &[
    "comptime", "enum", "errors", "export", "extern", "fn", "import", "mut", "never", "private", "public", "shared",
    "struct", "type", "union", "void", "volatile",
];
/// What can be inside a statement: values, and types.
const INSIDE: &[&str] = &[
    "comptime",
    "false",
    "fn",
    "if",
    "in",
    "inout",
    "match",
    "out",
    "shared",
    "true",
    "try",
    "undefined",
    "void",
    "volatile",
];

/// What can be written at an offset of a file, with what each is: nothing in a
/// comment, in text, or where a new name is declared.
pub fn complete(unit: &Unit, path: &str, offset: usize) -> Vec<(Proposal, String)> {
    let Some(file) = unit.files.iter().position(|f| f.path == path) else { return Vec::new() };
    let text = &unit.files[file].text;
    let in_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let start = text[..offset].trim_end_matches(in_name).len();
    let end = text.len() - text[offset..].trim_start_matches(in_name).len();
    if text[start..end].starts_with(|c: char| c.is_ascii_digit()) {
        return Vec::new();
    }
    let done = |names: &Names| names.declared || !names.proposals.is_empty();
    let Some(mut names) = read_with(unit, file, text, start..end, HERE, done) else { return Vec::new() };
    if names.declared {
        return Vec::new();
    }
    if names.alone {
        add_keywords(&mut names, &lex(text, 0, start, &mut Vec::new()));
    }
    let described = names.describe_proposals();
    names.proposals.into_iter().zip(described).collect()
}

/// Reads a program with another text for one of its files, where `mark`, a name
/// that can be in parentheses, replaces what is at `place`, and what is not typed yet after it is made up: in the first
/// way that `done` accepts. None when no way does, or in a comment or in text.
pub fn read_with(
    unit: &Unit,
    file: usize,
    text: &str,
    place: Range<usize>,
    mark: &str,
    done: impl Fn(&Names) -> bool,
) -> Option<Names> {
    let Range { start, end } = place;
    let name = mark.trim_matches(['(', ')']);
    let line = end + text[end..].find('\n').unwrap_or(text.len() - end);
    let with =
        |after: &str, last: &str| format!("{}{mark}{after}{}{last}{}", &text[..start], &text[end..line], &text[line..]);
    let is_name = |text: &str| identifiers(text).iter().any(|(n, _)| n == name);
    // A formatted string can be open too, and parentheses in it.
    let line_start = text[..start].rfind('\n').map_or(0, |i| i + 1);
    let quotes = if is_name(&with("", "")) {
        vec![String::new()]
    } else {
        let placeholder = text[line_start..start].rfind('{').map_or(start, |i| line_start + i + 1);
        let tokens = lex(text, placeholder, start, &mut Vec::new());
        closings(&tokens, "", 0).into_iter().map(|c| c + "}\"").filter(|q| is_name(&with(q, ""))).collect()
    };
    if quotes.is_empty() {
        return None;
    }
    let before = lex(text, 0, start, &mut Vec::new());
    let mode = if unit.setup.is_some() { Mode::Module } else { Mode::Snippet };
    // The declaration around the place is enough: up to a `}` that starts a line.
    let around = declaration_start(&before);
    let mut closed = line;
    for l in text[line..].split_inclusive('\n') {
        closed += l.len();
        // Not `} else {`.
        if l.starts_with('}') && !l.contains('{') {
            break;
        }
    }
    let rest = text.len() - closed;
    let read = |text: &str| {
        let mut errors = Vec::new();
        let module = parse(text, around, text.len() - rest, mode, &mut errors);
        (errors.len(), module)
    };
    // The program can have other errors.
    let others = read(&format!("{}{}", &text[..line_start], &text[line..])).0;
    let mut texts: Vec<(usize, String)> = Vec::new();
    let closings = closings(&before, &text[end..line], line_start);
    'found: for (closing, quote) in closings.iter().flat_map(|c| quotes.iter().map(move |q| (c, q))) {
        for last in ["", ";"] {
            for inside in INSIDE_OPEN {
                for after in AFTER {
                    let text = with(&format!("{quote}{inside}{closing}{after}"), last);
                    let (errors, module) = read(&text);
                    // The parser leaves out a statement that it cannot read.
                    if errors <= others + 2 && format!("{module:?}").contains(name) {
                        texts.push((errors, text));
                        if errors <= others {
                            break 'found;
                        }
                    }
                }
            }
        }
    }
    texts.sort_by_key(|(errors, _)| *errors);
    for (_, text) in texts.into_iter().take(TRIES) {
        let files = unit.files.iter().enumerate().map(|(i, f)| SourceFile {
            name: f.name.clone(),
            path: f.path.clone(),
            text: if i == file { text.clone() } else { f.text.clone() },
        });
        let tried = Unit {
            path: unit.path.clone(),
            files: files.collect(),
            setup: unit.setup.clone(),
            with: unit.with.clone(),
        };
        if let Some(names) = tried.read().0.filter(&done) {
            return Some(names);
        }
    }
    None
}

/// Where the declaration of a module that has the last token starts.
fn declaration_start(before: &[Token]) -> usize {
    let (mut depth, mut start) = (0, 0);
    for token in before {
        match token.tok {
            Tok::P("(" | "[" | "{") => depth += 1,
            Tok::P(")" | "]" | "}") => depth -= 1,
            _ => {}
        }
        if depth == 0 && matches!(token.tok, Tok::P(";" | "}")) {
            start = token.span.end;
        }
    }
    start
}

/// What can close the parentheses open before a place, but for those that the
/// rest of its line closes: nothing, the innermost, the two innermost... up to
/// the block it is in, or to the structures that the line starts.
fn closings(before: &[Token], rest: &str, line_start: usize) -> Vec<String> {
    let mut open: Vec<(&str, usize)> = Vec::new();
    for token in before {
        match token.tok {
            Tok::P("(") => open.push((")", token.span.start)),
            Tok::P("[") => open.push(("]", token.span.start)),
            Tok::P("{") => open.push(("}", token.span.start)),
            Tok::P(")" | "]" | "}") => {
                open.pop();
            }
            _ => {}
        }
    }
    let mut depth = 0;
    for token in lex(rest, 0, rest.len(), &mut Vec::new()) {
        match token.tok {
            Tok::P("(" | "[" | "{") => depth += 1,
            Tok::P(")" | "]" | "}") if depth > 0 => depth -= 1,
            Tok::P(")" | "]" | "}") => {
                open.pop();
            }
            _ => {}
        }
    }
    let mut out = vec![String::new()];
    for (close, at) in open.into_iter().rev() {
        if close == "}" && at < line_start {
            break;
        }
        out.push(format!("{}{close}", out[out.len() - 1]));
    }
    out
}

fn add_keywords(names: &mut Names, before: &[Token]) {
    let last = before.iter().rev().find(|t| !matches!(t.tok, Tok::Eof)).map(|t| &t.tok);
    let starts = matches!(last, None | Some(Tok::P("{" | "}" | ";")));
    let list = match (starts, names.in_function) {
        (true, true) => STATEMENTS,
        (true, false) => DECLARATIONS,
        (false, _) => INSIDE,
    };
    // `@` describes a name.
    if matches!(last, Some(Tok::P("@"))) {
        return;
    }
    let mut add = |name: &str| {
        let name = name.to_string();
        names.proposals.push(Proposal { name, kind: Proposed::Keyword, detail: String::new(), rank: 4, target: None })
    };
    list.iter().for_each(|k| add(k));
    if starts && matches!(last, Some(Tok::P("}"))) && names.in_function {
        add("else");
    }
}
