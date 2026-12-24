//! What an editor asks about a program: where a name is declared, what its
//! declaration says, and what a file declares. The checker finds what each name
//! refers to (`sema/index.rs`); the rest is in the text, since a declaration in
//! Jack says its whole type.

use std::collections::BTreeMap;

use crate::ast::{Decl, DeclKind, Ident, Member, Module, Stmt, StmtKind};
use crate::examples::module_ranges;
use crate::lexer::lex;
use crate::parser::{Mode, parse};
use crate::source::{Source, Span};
use crate::token::{FormatPart, Tok, Token};

/// The longest declaration of a type that is shown whole, in lines.
const SHOWN_LINES: usize = 12;

/// A place in one of the files. A module's own is empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub file: usize,
    pub span: Span,
}

/// The names of a program, by file.
#[derive(Default)]
pub struct Names {
    pub files: Vec<File>,
    /// What can be written where the text has `sema::HERE`; whether that is a
    /// name being declared; and whether it is one on its own, not after a `.`.
    pub proposals: Vec<Proposal>,
    pub declared: bool,
    pub alone: bool,
    /// Whether it is in a function's body.
    pub in_function: bool,
    /// What the function called with `sema::CALLED` can be.
    pub signatures: Vec<Signature>,
}

/// What a function takes, as an editor shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Signature {
    pub label: String,
    /// Where each parameter is in it.
    pub parameters: Vec<(usize, usize)>,
    pub target: Option<Target>,
}

/// A name that can be written at a place.
#[derive(Clone, Debug)]
pub struct Proposal {
    pub name: String,
    pub kind: Proposed,
    /// Its type, or what a function takes.
    pub detail: String,
    /// The nearest come first, from 0.
    pub rank: u8,
    pub target: Option<Target>,
}

/// What a proposal is, as the protocol numbers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Proposed {
    Method = 2,
    Function = 3,
    Field = 5,
    Variable = 6,
    Module = 9,
    Enum = 13,
    Keyword = 14,
    EnumMember = 20,
    Constant = 21,
    Struct = 22,
    Label = 18,
}

pub struct File {
    pub path: String,
    pub text: String,
    /// Where its modules start, with their names: one, but in the examples of
    /// the reference.
    pub modules: Vec<(usize, String)>,
    /// What each name refers to, by its start and its end. A declaration's
    /// refers to itself, and what the compiler provides to nothing.
    pub uses: BTreeMap<(usize, usize), Vec<Target>>,
    /// By the start of a name that is declared: the module and the types it is
    /// in, and what the compiler knows besides the text.
    pub paths: BTreeMap<usize, String>,
    pub notes: BTreeMap<usize, String>,
    /// And why it cannot have another name, when it cannot.
    pub fixed: BTreeMap<usize, String>,
    /// By the start of a name that nothing declares: what the compiler provides
    /// there, in Markdown.
    pub provided: BTreeMap<usize, String>,
}

impl Names {
    /// The number of a file, added when it is new.
    pub fn file(&mut self, path: &str, text: &str) -> usize {
        if let Some(known) = self.files.iter().position(|f| f.path == path) {
            return known;
        }
        self.files.push(File {
            path: path.to_string(),
            text: text.to_string(),
            modules: Vec::new(),
            uses: BTreeMap::new(),
            paths: BTreeMap::new(),
            notes: BTreeMap::new(),
            fixed: BTreeMap::new(),
            provided: BTreeMap::new(),
        });
        self.files.len() - 1
    }

    /// Adds those of another program with the same files.
    pub fn merge(&mut self, other: Names) {
        let numbers: Vec<usize> = other.files.iter().map(|f| self.file(&f.path, &f.text)).collect();
        let renumbered = |t: Target| Target { file: numbers[t.file], ..t };
        self.proposals.extend(other.proposals.into_iter().map(|p| Proposal { target: p.target.map(renumbered), ..p }));
        self.declared |= other.declared;
        self.alone |= other.alone;
        self.in_function |= other.in_function;
        self.signatures
            .extend(other.signatures.into_iter().map(|s| Signature { target: s.target.map(renumbered), ..s }));
        for (file, number) in other.files.into_iter().zip(&numbers) {
            let own = &mut self.files[*number];
            for module in file.modules {
                if !own.modules.contains(&module) {
                    own.modules.push(module);
                }
            }
            own.modules.sort();
            for (at, targets) in file.uses {
                let known = own.uses.entry(at).or_default();
                for target in targets {
                    let target = Target { file: numbers[target.file], ..target };
                    if !known.contains(&target) {
                        known.push(target);
                    }
                }
            }
            own.paths.extend(file.paths);
            own.notes.extend(file.notes);
            own.fixed.extend(file.fixed);
            own.provided.extend(file.provided);
        }
    }

    /// The name at an offset, or that ends there, and what it refers to.
    pub fn at(&self, file: usize, offset: usize) -> Option<(Span, &[Target])> {
        let uses = self.files[file].uses.range(..=(offset, usize::MAX)).rev();
        // The names around it start a little before: the longest are
        // `operator` with its symbol, and what `x.@(...)` computes.
        uses.take(16)
            .filter(|((_, end), _)| offset <= *end)
            .min_by_key(|((start, end), _)| (offset == *end, end - start))
            .map(|((start, end), targets)| (Span::new(*start, *end), &targets[..]))
    }

    /// What to show about the name at an offset: each of its declarations, or
    /// what the compiler provides.
    pub fn about(&self, file: usize, offset: usize) -> Vec<String> {
        let Some((span, targets)) = self.at(file, offset) else { return Vec::new() };
        let shown = targets.iter().map(|t| self.describe(*t));
        let provided = self.files[file].provided.get(&span.start).filter(|_| targets.is_empty()).cloned();
        shown.chain(provided).filter(|t| !t.is_empty()).collect()
    }

    /// What to show about a place, in Markdown.
    pub fn describe(&self, target: Target) -> String {
        self.describe_in(target, &Text::new(&self.files[target.file].text))
    }

    /// The comment about a declaration.
    pub fn comment(&self, target: Target) -> String {
        Text::new(&self.files[target.file].text).declaration(target.span.start).map_or(String::new(), |(_, c)| c)
    }

    /// The same for each proposal: none for what nothing declares.
    pub fn describe_proposals(&self) -> Vec<String> {
        let mut texts: BTreeMap<usize, Text> = BTreeMap::new();
        let describe = |target: Target| {
            let text = texts.entry(target.file).or_insert_with(|| Text::new(&self.files[target.file].text));
            self.describe_in(target, text)
        };
        let mut describe = describe;
        self.proposals.iter().map(|p| p.target.map_or(String::new(), &mut describe)).collect()
    }

    fn describe_in(&self, target: Target, text: &Text) -> String {
        let file = &self.files[target.file];
        let start = target.span.start;
        let module = file.modules.iter().rev().find(|(at, _)| *at <= start).map_or("", |(_, name)| name);
        if target.span.start == target.span.end {
            return sections([format!("module `{module}`"), text.heading(start)]);
        }
        let Some((shown, comment)) = text.declaration(start) else { return String::new() };
        let path = file.paths.get(&start).map(|path| format!("`{path}`")).unwrap_or_default();
        let note = file.notes.get(&start).cloned().unwrap_or_default();
        sections([path, format!("```jack\n{shown}\n```"), note, comment])
    }
}

/// Every identifier of a text, those in the placeholders of a formatted string
/// too.
pub fn identifiers(text: &str) -> Vec<(String, Span)> {
    fn within(text: &str, start: usize, end: usize, out: &mut Vec<(String, Span)>) {
        for token in lex(text, start, end, &mut Vec::new()) {
            match token.tok {
                Tok::Ident(name) => out.push((name, token.span)),
                Tok::FStr(parts) => {
                    for part in parts {
                        if let FormatPart::Placeholder { expr, .. } = part {
                            within(text, expr.start, expr.end, out);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    within(text, 0, text.len(), &mut out);
    out
}

fn sections<const N: usize>(parts: [String; N]) -> String {
    parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join("\n\n")
}

/// A file with its tokens.
struct Text<'a> {
    text: &'a str,
    tokens: Vec<Token>,
}

fn is(token: &Token, p: &[&str]) -> bool {
    matches!(token.tok, Tok::P(t) if p.contains(&t))
}

impl<'a> Text<'a> {
    fn new(text: &'a str) -> Text<'a> {
        Text { text, tokens: lex(text, 0, text.len(), &mut Vec::new()) }
    }

    /// The first token after `from` that is one of these, outside any
    /// parentheses; the end of the file otherwise.
    fn find(&self, from: usize, stops: &[&str]) -> usize {
        let mut depth = 0;
        for (i, token) in self.tokens.iter().enumerate().skip(from) {
            if depth == 0 && is(token, stops) || matches!(token.tok, Tok::Eof) {
                return i;
            }
            if is(token, &["(", "[", "{"]) {
                depth += 1;
            } else if is(token, &[")", "]", "}"]) {
                depth -= 1;
            }
        }
        self.tokens.len() - 1
    }

    /// The declaration of the name that starts here, without the body of a
    /// function, and the comment about it.
    fn declaration(&self, name: usize) -> Option<(String, String)> {
        let at = self.tokens.iter().position(|t| t.span.start == name)?;
        let mut first = at;
        let mut depth = 0;
        while first > 0 {
            let before = &self.tokens[first - 1];
            if is(before, &[")", "]"]) {
                depth += 1;
            } else if depth > 0 && is(before, &["(", "["]) {
                depth -= 1;
            } else if depth == 0 && is(before, &["(", "[", "{", "}", ";", ",", "=>", ":"]) {
                break;
            }
            first -= 1;
        }
        let is_type = at > first && matches!(self.tokens[at - 1].tok, Tok::Kw("struct" | "union" | "enum" | "errors"));
        let operator = matches!(self.tokens[at].tok, Tok::Kw("operator"));
        // A label names a loop, which is shown up to its body.
        let is_loop = |t: &Token| matches!(t.tok, Tok::Kw("for" | "while" | "loop" | "comptime"));
        let labels =
            self.tokens.get(at + 1).is_some_and(|t| is(t, &[":"])) && self.tokens.get(at + 2).is_some_and(is_loop);
        let mut body = String::new();
        // One past the last token shown, and where the declaration ends.
        let (last, end) = if is_type {
            let open = self.find(at, &["{", ";"]);
            let close = if is(&self.tokens[open], &["{"]) { self.find(open + 1, &["}"]) } else { open };
            let lines = self.text[self.tokens[first].span.start..self.tokens[close].span.end].lines().count();
            if close == open {
                (open, open)
            } else if lines <= SHOWN_LINES {
                (close + 1, close)
            } else {
                body = " { ... }".into();
                (open, close)
            }
        } else if labels {
            let open = self.find(at, &["{"]);
            (open, open)
        } else if operator || self.tokens.get(at + 1).is_some_and(|t| is(t, &["("])) {
            // The errors it fails with are separated by commas.
            let open = if operator { self.find(at, &["("]) } else { at + 1 };
            let end = self.find(self.find(open + 1, &[")"]) + 1, &["{", ";"]);
            (end, end)
        } else {
            let end = self.find(at, &[";", ",", ")", "}", ":", "=>"]);
            let value = self.find(at, &["=", ";", ",", ")", "}", ":", "=>"]);
            let range = self.tokens[at].span.start..self.tokens[end].span.start;
            let whole = self.text.get(range).is_some_and(|t| !t.contains('\n') && t.len() <= 80);
            (if whole { end } else { value }, end)
        };
        let start = self.tokens[first].span.start;
        let shown = &self.text[start..self.tokens[last - 1].span.end];
        // Lines after the first keep their place relative to it.
        let line = self.text[..start].rfind('\n').map_or(0, |i| i + 1);
        let before = &self.text[line..start];
        let indent = before.len() - before.trim_start().len();
        let shown: Vec<&str> = shown
            .lines()
            .enumerate()
            .map(|(i, l)| if i > 0 && l.len() >= indent && l.is_char_boundary(indent) { &l[indent..] } else { l })
            .collect();
        let mut comment = String::new();
        if before.trim().is_empty() {
            let above = self.text[..line].lines().rev().map_while(comment_line);
            comment = joined(above.collect::<Vec<_>>().into_iter().rev());
            // Or at the end of its line.
            let after = self.text[self.tokens[end].span.end..].lines().next().and_then(comment_line);
            if comment.is_empty() && is(&self.tokens[end], &[";", ","]) {
                comment = after.unwrap_or_default().to_string();
            }
        }
        Some((shown.join("\n") + &body, comment))
    }

    /// The comment a module starts with.
    fn heading(&self, start: usize) -> String {
        joined(self.text[start..].lines().map_while(comment_line))
    }
}

/// The text of a line that is only a comment.
fn comment_line(line: &str) -> Option<&str> {
    let comment = line.trim().strip_prefix("//")?;
    Some(comment.strip_prefix(' ').unwrap_or(comment))
}

/// Lines of comments, for Markdown: a line stays one.
fn joined<'a>(lines: impl Iterator<Item = &'a str>) -> String {
    lines.collect::<Vec<_>>().join("  \n")
}

/// What a declaration is, as the protocol numbers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Module = 2,
    Method = 6,
    Field = 8,
    Enum = 10,
    Function = 12,
    Variable = 13,
    Constant = 14,
    EnumMember = 22,
    Struct = 23,
}

/// A line of a file's outline.
#[derive(Debug)]
pub struct Symbol {
    pub name: String,
    pub detail: String,
    pub kind: Kind,
    /// The whole declaration, and its name in it.
    pub span: Span,
    pub at: Span,
    pub children: Vec<Symbol>,
}

/// What a file declares. An example of the reference can hold several modules,
/// or statements.
pub fn outline(source: &Source, example: bool) -> Vec<Symbol> {
    let text = &source.text;
    let read = |start, end, mode| symbols(text, &parse(text, start, end, mode, &mut Vec::new()));
    if !example {
        return read(0, text.len(), Mode::Module);
    }
    let Some(ranges) = module_ranges(source) else { return read(0, text.len(), Mode::Snippet) };
    let module = |(start, end): (usize, usize)| {
        let line = source.line_text(source.line_of(start));
        Symbol {
            name: line.trim_start_matches("// ").to_string(),
            detail: String::new(),
            kind: Kind::Module,
            span: Span::new(start, end),
            at: Span::new(start, start + line.len()),
            children: read(start, end, Mode::Module),
        }
    };
    ranges.into_iter().map(module).collect()
}

fn symbols(text: &str, module: &Module) -> Vec<Symbol> {
    let mut out = Vec::new();
    module.items.iter().for_each(|item| of_statement(text, item, false, &mut out));
    out
}

/// The declarations of a statement: its own, or those of the blocks of a
/// `comptime if`, `match` or `for`.
fn of_statement(text: &str, item: &Stmt, inside: bool, out: &mut Vec<Symbol>) {
    let mut block = |b: &crate::ast::Block| b.items.iter().for_each(|i| of_statement(text, i, inside, out));
    match &item.kind {
        StmtKind::Decl(decl) => out.extend(symbol(text, decl, inside)),
        StmtKind::Block(b) => block(b),
        StmtKind::ComptimeIf { then, otherwise, .. } => {
            block(then);
            if let Some(otherwise) = otherwise {
                of_statement(text, otherwise, inside, out);
            }
        }
        StmtKind::Match(m) if m.comptime => {
            for arm in &m.arms {
                if let crate::ast::ArmBody::Block(b) = &arm.body {
                    block(b);
                }
            }
        }
        StmtKind::For(f) if f.comptime => block(&f.body),
        _ => {}
    }
}

fn symbol(text: &str, decl: &Decl, inside: bool) -> Option<Symbol> {
    let one_line = |span: Span| text.get(span.start..span.end).unwrap_or("").split_whitespace().collect::<Vec<_>>();
    let leaf = |name: &Ident, detail: String, kind, span: Span| Symbol {
        name: name.name.clone(),
        detail,
        kind,
        span: span.to(name.span),
        at: name.span,
        children: Vec::new(),
    };
    let mut children = Vec::new();
    let fields = |members: &[Member], children: &mut Vec<Symbol>| {
        for member in members {
            match member {
                Member::Field { ty, name: Some(name), span, .. } => {
                    children.push(leaf(name, one_line(ty.span).join(" "), Kind::Field, *span))
                }
                Member::Decl(d) => children.extend(symbol(text, d, true)),
                Member::Comptime(block) => of_statement(text, block, true, children),
                _ => {}
            }
        }
    };
    let (name, kind, detail) = match &decl.kind {
        DeclKind::Import { .. } => return None,
        DeclKind::Var { name, ty, .. } => {
            let kind = if decl.qualifiers.comptime { Kind::Constant } else { Kind::Variable };
            (name, kind, one_line(ty.span).join(" "))
        }
        DeclKind::Function { name, returns, params, .. } => {
            let kind = if inside { Kind::Method } else { Kind::Function };
            let params: Vec<String> = params.iter().map(|p| one_line(p.ty.span).join(" ")).collect();
            (name, kind, format!("{} ({})", one_line(returns.span).join(" "), params.join(", ")))
        }
        DeclKind::Struct { name, members, .. } => {
            fields(members.as_deref().unwrap_or(&[]), &mut children);
            (name, Kind::Struct, String::new())
        }
        DeclKind::Union { name, members, .. } => {
            fields(members, &mut children);
            (name, Kind::Struct, "union".into())
        }
        DeclKind::Enum { name, members, decls, comptime, .. } => {
            children.extend(members.iter().map(|m| leaf(&m.name, String::new(), Kind::EnumMember, m.name.span)));
            children.extend(decls.iter().filter_map(|d| symbol(text, d, true)));
            comptime.iter().for_each(|item| of_statement(text, item, true, &mut children));
            (name, Kind::Enum, String::new())
        }
        DeclKind::Errors { name, members } => {
            children.extend(members.iter().map(|m| leaf(m, String::new(), Kind::EnumMember, m.span)));
            (name, Kind::Enum, "errors".into())
        }
        DeclKind::TypeAlias { name, ty } => (name, Kind::Struct, one_line(ty.span).join(" ")),
    };
    Some(Symbol { children, ..leaf(name, detail, kind, decl.span) })
}
