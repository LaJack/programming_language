//! What the call around an editor's cursor takes, and which argument the cursor
//! is in.
//!
//! The arguments are typed only in part, so they are left out: the checker reads
//! the program with a name of its own in their place (`sema::CALLED`), and says
//! what the function called there is.

use crate::completion::read_with;
use crate::lexer::lex;
use crate::names::Signature;
use crate::rename::Unit;
use crate::sema::CALLED;
use crate::token::{FormatPart, Tok, Token};

pub struct Called {
    /// Each function that the name can be, with what its comment says.
    pub signatures: Vec<(Signature, String)>,
    /// The one that has as many parameters as there are arguments.
    pub chosen: usize,
    pub argument: usize,
}

pub fn called(unit: &Unit, path: &str, offset: usize) -> Option<Called> {
    let file = unit.files.iter().position(|f| f.path == path)?;
    let text = &unit.files[file].text;
    let Call { open, end, argument } = call_around(text, 0, text.len(), offset)?;
    let mark = format!("({CALLED})");
    let names = read_with(unit, file, text, open..end, &mark, |names| !names.signatures.is_empty())?;
    let described: Vec<String> =
        names.signatures.iter().map(|s| s.target.map_or(String::new(), |t| names.comment(t))).collect();
    let signatures: Vec<(Signature, String)> = names.signatures.into_iter().zip(described).collect();
    let chosen = signatures.iter().position(|(s, _)| s.parameters.len() > argument).unwrap_or(0);
    Some(Called { signatures, chosen, argument })
}

/// The parenthesis that opens a call, one past the one that closes it, or what
/// is not finished after the cursor, and how many arguments come before.
struct Call {
    open: usize,
    end: usize,
    argument: usize,
}

fn call_around(text: &str, from: usize, to: usize, offset: usize) -> Option<Call> {
    let tokens = lex(text, from, to, &mut Vec::new());
    let before = tokens.iter().take_while(|t| t.span.start < offset && !matches!(t.tok, Tok::Eof)).count();
    let line = offset + text[offset..to].find('\n').unwrap_or(to - offset);
    // What a formatted string shows is code.
    if let Some(Token { tok: Tok::FStr(parts), span }) = tokens[..before].last()
        && offset <= span.end
    {
        let inside = parts.iter().find_map(|part| match part {
            FormatPart::Placeholder { expr, .. } if (expr.start..=expr.end).contains(&offset) => Some(*expr),
            _ => None,
        });
        let shown = &text[span.start..offset];
        let found = match inside {
            Some(expr) => call_around(text, expr.start, expr.end, offset),
            // One that is not closed yet.
            None => match shown.rfind('{') {
                Some(at) if !shown[at..].contains('}') && !shown[..at].ends_with('{') => {
                    call_around(text, span.start + at + 1, line, offset)
                }
                _ => None,
            },
        };
        if found.is_some() {
            return found;
        }
    }
    // What is open at the cursor: where, whether it is a call, and the commas.
    let mut open: Vec<(usize, bool, usize)> = Vec::new();
    for (i, token) in tokens[..before].iter().enumerate() {
        match token.tok {
            Tok::P("(") => {
                let after_name = match i.checked_sub(1).map(|p| &tokens[p].tok) {
                    Some(Tok::Ident(_) | Tok::P(")" | "]")) => true,
                    // A member can have the name of a keyword.
                    Some(Tok::Kw(_)) => i > 1 && matches!(tokens[i - 2].tok, Tok::P(".")),
                    _ => false,
                };
                open.push((i, after_name, 0));
            }
            Tok::P("[" | "{") => open.push((i, false, 0)),
            Tok::P(")" | "]" | "}") => {
                open.pop();
            }
            Tok::P(",") => {
                if let Some((.., commas)) = open.last_mut() {
                    *commas += 1;
                }
            }
            // A statement that was left open has ended.
            Tok::P(";") => {
                while open.last().is_some_and(|(i, ..)| matches!(tokens[*i].tok, Tok::P("("))) {
                    open.pop();
                }
            }
            _ => {}
        }
    }
    let at = open.iter().rposition(|(_, call, _)| *call)?;
    let (index, _, argument) = open[at];
    let open_at = tokens[index].span.start;
    // Then where it is closed, if it is.
    let mut left: Vec<&Tok> = open[at..].iter().map(|(i, ..)| &tokens[*i].tok).collect();
    let mut end = line;
    for token in &tokens[before..] {
        match token.tok {
            Tok::P("(" | "[" | "{") => left.push(&token.tok),
            Tok::P(close @ (")" | "]" | "}")) => {
                let matches = matches!(
                    (left.pop(), close),
                    (Some(Tok::P("(")), ")") | (Some(Tok::P("[")), "]") | (Some(Tok::P("{")), "}")
                );
                if !matches {
                    end = line.min(token.span.start);
                    break;
                }
                if left.is_empty() {
                    end = token.span.end;
                    break;
                }
            }
            Tok::P(";") if !matches!(left.last(), Some(Tok::P("["))) => {
                end = line.min(token.span.start);
                break;
            }
            Tok::Eof => break,
            _ => {}
        }
    }
    Some(Call { open: open_at, end, argument })
}
