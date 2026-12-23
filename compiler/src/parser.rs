//! The parser: tokens to a syntax tree, following the grammar appendix.
//!
//! A declaration is recognized as a type followed by a name: the parser tries
//! a declaration first, and falls back to an expression statement without
//! keeping the errors of the attempt. After an error, it skips to the end of
//! the statement and goes on, so that one mistake gives one error.

use crate::ast::*;
use crate::diag::Diagnostic;
use crate::lexer::lex;
use crate::source::Span;
use crate::token::{FormatPart, Tok, Token};

/// How the top level of a file is read (see "How to read this reference").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// A module: declarations only.
    Module,
    /// A snippet: declarations and statements, read as a function body.
    Snippet,
}

/// Parses `text[start..end]`. Spans are offsets into the whole `text`.
pub fn parse(text: &str, start: usize, end: usize, mode: Mode, diags: &mut Vec<Diagnostic>) -> Module {
    let first = diags.len();
    let tokens = lex(text, start, end, diags);
    let line = |at: usize| text[..at.min(text.len())].bytes().filter(|b| *b == b'\n').count();
    let broken_lines: Vec<usize> = diags[first..].iter().map(|d| line(d.span.start)).collect();
    let lexed = diags.len();
    let mut parser = Parser { text, tokens, pos: 0, diags, missing_semicolon: false, in_type: false };
    let items = parser.items(false);
    let module = Module { items };
    // What the lexer could not read is missing for the parser too: one
    // mistake gives one error.
    let mut index = 0;
    diags.retain(|d| {
        index += 1;
        index <= lexed || !broken_lines.contains(&line(d.span.start))
    });
    if mode == Mode::Module && diags.len() == first {
        check_module_items(&module.items, diags);
    }
    module
}

/// The words of other languages that start a statement or a declaration,
/// and how it is written.
fn foreign_word(word: &str) -> Option<&'static str> {
    Some(match word {
        "const" => "there is no `const`: a variable cannot change unless it is declared `mut`",
        "static" => {
            "there is no `static`: a function or a global is private to its module unless it is `public`, \
             and a variable that lasts is a global"
        }
        "let" | "var" | "auto" => "a variable is declared with its type, such as `u32 count = 1;`",
        "unsigned" | "signed" | "long" | "short" => "an integer type names its width, such as `u32` or `i16`",
        "func" | "def" | "function" => "a function starts with the type it returns, such as `u32 next(u32 x) { ... }`",
        "typedef" => "a type gets another name with `type Name = ...;`",
        "goto" => "there is no `goto`: `break` and `continue` take a loop's label, and `defer` cleans up",
        "switch" => "there is no `switch`: use `match`",
        "do" => "there is no `do`: use `loop`, and `break` at its end",
        "elif" => "`elif` is written `else if`",
        _ => return None,
    })
}

/// Rejects statements at module level: a module holds declarations only.
fn check_module_items(items: &[Stmt], diags: &mut Vec<Diagnostic>) {
    for item in items {
        match &item.kind {
            StmtKind::Decl(_) | StmtKind::Elided => {}
            StmtKind::ComptimeIf { then, otherwise, .. } => {
                check_module_items(&then.items, diags);
                if let Some(otherwise) = otherwise {
                    check_module_items(std::slice::from_ref(otherwise), diags);
                }
            }
            StmtKind::Block(block) => check_module_items(&block.items, diags),
            StmtKind::For(f) if f.comptime => check_functions_only(item, diags),
            StmtKind::Match(m) if m.comptime => {
                for arm in &m.arms {
                    match &arm.body {
                        ArmBody::Block(block) => check_module_items(&block.items, diags),
                        _ => diags.push(Diagnostic::error(
                            arm.span,
                            "at module level, a comptime match arm is a block of declarations",
                        )),
                    }
                }
            }
            StmtKind::Expr(Expr { kind: ExprKind::Comptime(_), .. }) => {}
            StmtKind::Expr(Expr { kind: ExprKind::Call(callee, _), .. }) if matches!(&callee.kind, ExprKind::Name(name) if name == "assert") =>
                {}
            _ => diags.push(Diagnostic::error(item.span, "a module holds declarations only")),
        }
    }
}

/// A `match` that is an arm of a statement is one too: `K.a => match (j) {...}`
/// is `K.a => { match (j) {...} }`.
fn match_statement(mut m: Match) -> Match {
    for arm in &mut m.arms {
        arm.body = match std::mem::replace(&mut arm.body, ArmBody::Return(None)) {
            ArmBody::Expr(Expr { kind: ExprKind::Match(inner), span }) => {
                let inner = Stmt { kind: StmtKind::Match(match_statement(*inner)), span };
                ArmBody::Block(Block { items: vec![inner], span })
            }
            body => body,
        };
    }
    m
}

/// Rejects what the `comptime` blocks of a type's body, and a `comptime for`
/// at module level, cannot declare: anything but functions.
fn check_functions_only(item: &Stmt, diags: &mut Vec<Diagnostic>) {
    let (what, blocks): (_, Vec<&Block>) = match &item.kind {
        StmtKind::For(f) => {
            if f.range_end.is_some() {
                diags.push(Diagnostic::error(f.source.span, "a comptime for that declares functions goes over a list"));
            }
            ("a comptime for", vec![&f.body])
        }
        StmtKind::ComptimeIf { then, otherwise, .. } => {
            if let Some(otherwise) = otherwise {
                match &otherwise.kind {
                    StmtKind::Block(block) => return check_blocks("a comptime if in a type", &[then, block], diags),
                    _ => check_functions_only(otherwise, diags),
                }
            }
            ("a comptime if in a type", vec![then])
        }
        StmtKind::Match(m) => {
            let blocks = m.arms.iter().filter_map(|arm| match &arm.body {
                ArmBody::Block(block) => Some(block),
                _ => {
                    diags.push(Diagnostic::error(arm.span, "here, a comptime match arm is a block of functions"));
                    None
                }
            });
            ("a comptime match in a type", blocks.collect())
        }
        _ => return,
    };
    check_blocks(what, &blocks, diags);
}

fn check_blocks(what: &str, blocks: &[&Block], diags: &mut Vec<Diagnostic>) {
    for item in blocks.iter().flat_map(|b| &b.items) {
        match &item.kind {
            StmtKind::Decl(d) if matches!(d.kind, DeclKind::Function { .. }) => {}
            StmtKind::Elided => {}
            StmtKind::ComptimeIf { .. } => check_functions_only(item, diags),
            StmtKind::Match(m) if m.comptime => check_functions_only(item, diags),
            StmtKind::For(f) if f.comptime => check_functions_only(item, diags),
            _ => diags.push(Diagnostic::error(item.span, format!("{what} declares functions only"))),
        }
    }
}

/// A parse failure. Its diagnostic is already recorded.
struct Fail;
type PResult<T> = Result<T, Fail>;

struct Checkpoint {
    pos: usize,
    diags: usize,
}

const ANNOTATIONS: &[&str] = &["align", "byte_order", "calls", "interrupt", "keeps", "padded", "region", "stack"];

struct Parser<'a> {
    text: &'a str,
    tokens: Vec<Token>,
    pos: usize,
    diags: &'a mut Vec<Diagnostic>,
    /// The last error was a `;` missing at the end of a line: the next
    /// statement is whole.
    missing_semicolon: bool,
    /// In the body of a type, where a function can be one of another type.
    in_type: bool,
}

impl<'a> Parser<'a> {
    // ------------------------------------------------------------- helpers

    fn tok(&self) -> &Tok {
        &self.tokens[self.pos].tok
    }

    fn peek(&self, ahead: usize) -> &Tok {
        let i = (self.pos + ahead).min(self.tokens.len() - 1);
        &self.tokens[i].tok
    }

    fn span(&self) -> Span {
        self.tokens[self.pos].span
    }

    fn prev_end(&self) -> usize {
        if self.pos == 0 { self.tokens[0].span.start } else { self.tokens[self.pos - 1].span.end }
    }

    fn since(&self, start: usize) -> Span {
        Span::new(start, self.prev_end().max(start))
    }

    fn advance(&mut self) {
        if self.pos < self.tokens.len() - 1 {
            self.pos += 1;
        }
    }

    fn is_p(&self, p: &str) -> bool {
        matches!(self.tok(), Tok::P(q) if *q == p)
    }

    fn peek_is_p(&self, ahead: usize, p: &str) -> bool {
        matches!(self.peek(ahead), Tok::P(q) if *q == p)
    }

    fn is_kw(&self, k: &str) -> bool {
        matches!(self.tok(), Tok::Kw(q) if *q == k)
    }

    fn peek_is_kw(&self, ahead: usize, k: &str) -> bool {
        matches!(self.peek(ahead), Tok::Kw(q) if *q == k)
    }

    fn eat_p(&mut self, p: &str) -> bool {
        if self.is_p(p) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn eat_kw(&mut self, k: &str) -> bool {
        if self.is_kw(k) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn error_at(&mut self, span: Span, message: impl Into<String>) -> Fail {
        self.diags.push(Diagnostic::error(span, message));
        Fail
    }

    fn error_here(&mut self, message: impl Into<String>) -> Fail {
        let span = self.span();
        self.error_at(span, message)
    }

    /// Reports a missing token. When a line break comes first, the error
    /// points at the end of the previous line, where the token is missing.
    fn expected(&mut self, what: &str) -> Fail {
        let found = self.tok().describe();
        if let Some(hint) = self.foreign_operator() {
            return self.error_here(hint);
        }
        // After an opening bracket or a separator, the next line is where it
        // should be.
        let goes_on =
            self.pos > 0 && matches!(self.tokens[self.pos - 1].tok, Tok::P("(" | "[" | "{" | "," | ";" | "=" | "=>"));
        if self.at_line_start() && !goes_on && !matches!(self.tok(), Tok::Eof) {
            self.missing_semicolon = what == "`;`";
            let end = self.prev_end();
            return self.error_at(
                Span::new(end, end),
                format!("expected {what} at the end of the line, found {found} on the next one"),
            );
        }
        self.error_here(format!("expected {what}, found {found}"))
    }

    /// What is written here as in another language, where an operator or the
    /// end of the expression should be.
    fn foreign_operator(&self) -> Option<String> {
        let after_paren = |at: usize| -> Option<String> {
            // `(u8) a`: the parentheses just before.
            let open = (0..at).rev().scan(0, |depth, i| {
                match self.tokens[i].tok {
                    Tok::P(")") => *depth += 1,
                    Tok::P("(") => *depth -= 1,
                    _ => {}
                }
                Some((i, *depth))
            });
            let (open, _) = open.into_iter().find(|(_, depth)| *depth == 0)?;
            let inner = &self.tokens[open + 1..at - 1];
            let a_type = !inner.is_empty()
                && inner.iter().all(|t| matches!(t.tok, Tok::Ident(_) | Tok::P("." | "*" | "[" | "]") | Tok::Kw(_)));
            let called =
                open > 0 && matches!(self.tokens[open - 1].tok, Tok::Ident(_) | Tok::Kw(_) | Tok::P(")" | "]"));
            (a_type && !called).then(|| self.text[inner[0].span.start..inner[inner.len() - 1].span.end].to_string())
        };
        let word = |at: usize| self.text[self.tokens[at].span.start..self.tokens[at].span.end].to_string();
        match self.tok() {
            Tok::Ident(w) if w == "or" => Some("`or` is written `||`".into()),
            Tok::Ident(w) if w == "and" => Some("`and` is written `&&`".into()),
            Tok::Kw("as") => {
                let to = if matches!(self.peek(1), Tok::Ident(_)) { word(self.pos + 1) } else { "T".into() };
                Some(format!("`as` does not convert: write `{to}.from(...)`"))
            }
            Tok::Ident(_) | Tok::Int(_) | Tok::Float(_) if self.pos > 1 => match &self.tokens[self.pos - 1].tok {
                Tok::Ident(w) if w == "not" => Some("`not` is written `!`".into()),
                Tok::P(")") if !self.at_line_start() => {
                    let to = after_paren(self.pos)?;
                    Some(format!("there is no cast: write `{to}.from({})`", word(self.pos)))
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether the current token and the next are written together.
    fn joined(&self, a: &str, b: &str) -> bool {
        self.is_p(a)
            && self.peek_is_p(1, b)
            && self.tokens.get(self.pos + 1).is_some_and(|t| t.span.start == self.span().end)
    }

    /// `}`, which closes the `{` at `open`.
    fn expect_close(&mut self, open: Span) -> PResult<Span> {
        if matches!(self.tok(), Tok::Eof) {
            return Err(self.error_at(open, "this `{` is never closed"));
        }
        self.expect_p("}")
    }

    /// A condition and the like, in parentheses after a keyword.
    fn in_parentheses(&mut self, keyword: &str) -> PResult<Expr> {
        if !self.is_p("(") {
            return Err(self.error_here(format!("`{keyword}` takes parentheses: `{keyword} (...)`")));
        }
        self.advance();
        let e = self.expr()?;
        if self.is_p("=") {
            return Err(self.error_here("`=` assigns, as a statement: `==` compares"));
        }
        self.expect_p(")")?;
        Ok(e)
    }

    fn expect_p(&mut self, p: &str) -> PResult<Span> {
        if self.is_p(p) {
            let span = self.span();
            self.advance();
            Ok(span)
        } else {
            Err(self.expected(&format!("`{p}`")))
        }
    }

    fn expect_kw(&mut self, k: &str) -> PResult<()> {
        if self.eat_kw(k) { Ok(()) } else { Err(self.expected(&format!("`{k}`"))) }
    }

    fn checkpoint(&self) -> Checkpoint {
        Checkpoint { pos: self.pos, diags: self.diags.len() }
    }

    fn restore(&mut self, cp: &Checkpoint) {
        self.pos = cp.pos;
        self.diags.truncate(cp.diags);
    }

    fn ident(&mut self) -> PResult<Ident> {
        match self.tok().clone() {
            Tok::Ident(name) => {
                let span = self.span();
                self.advance();
                Ok(Ident { name, span })
            }
            Tok::Kw(k) => Err(self.error_here(format!("`{k}` is a keyword, not a name"))),
            _ => Err(self.expected("a name")),
        }
    }

    /// A member name after `.`: keywords are allowed there.
    fn member_name(&mut self) -> PResult<Ident> {
        let span = self.span();
        match self.tok().clone() {
            Tok::Ident(name) => {
                self.advance();
                Ok(Ident { name, span })
            }
            Tok::Kw(k) => {
                self.advance();
                Ok(Ident { name: k.to_string(), span })
            }
            _ => Err(self.expected("a member name")),
        }
    }

    fn name_path(&mut self) -> PResult<Vec<Ident>> {
        let mut path = vec![self.ident()?];
        while self.is_p(".") && matches!(self.peek(1), Tok::Ident(_)) {
            self.advance();
            path.push(self.ident()?);
        }
        if self.is_p(".") {
            self.advance();
            return Err(self.expected("a name"));
        }
        Ok(path)
    }

    fn string_literal(&mut self) -> PResult<Vec<u8>> {
        match self.tok().clone() {
            Tok::Str(bytes) => {
                self.advance();
                Ok(bytes)
            }
            _ => Err(self.expected("a string")),
        }
    }

    /// Whether a line break separates the previous token from the current one.
    fn at_line_start(&self) -> bool {
        let between = |previous: usize| self.text.get(self.tokens[previous].span.end..self.span().start);
        self.pos.checked_sub(1).and_then(between).is_some_and(|text| text.contains('\n'))
    }

    /// Skips to the end of the statement that failed: past a `;` or a block
    /// that ends its line, or up to a `}` that closes the enclosing block.
    fn recover(&mut self, start: usize) {
        if self.pos == start && !matches!(self.tok(), Tok::Eof) && !self.is_p("}") {
            self.advance();
        }
        if std::mem::take(&mut self.missing_semicolon) && self.pos > start {
            return;
        }
        // What the statement had opened when it failed.
        let mut open: Vec<char> = Vec::new();
        for token in &self.tokens[start.min(self.pos)..self.pos] {
            match token.tok {
                Tok::P(p @ ("(" | "[" | "{")) => open.push(p.chars().next().unwrap()),
                Tok::P(")" | "]" | "}") => {
                    open.pop();
                }
                _ => {}
            }
        }
        loop {
            // A parenthesis left open does not hide the end of a statement.
            let in_braces = open.contains(&'{');
            match self.tok() {
                Tok::Eof => return,
                Tok::P(p @ ("(" | "[" | "{")) => open.push(p.chars().next().unwrap()),
                Tok::P(")" | "]") if matches!(open.last(), Some('(' | '[')) => {
                    open.pop();
                }
                Tok::P("}") => {
                    if !in_braces {
                        return;
                    }
                    while open.pop() != Some('{') {}
                    self.advance();
                    if !open.contains(&'{') && (self.at_line_start() || self.is_p(";")) {
                        self.eat_p(";");
                        return;
                    }
                    continue;
                }
                Tok::P(";") if !in_braces => {
                    self.advance();
                    if open.is_empty() || self.at_line_start() {
                        return;
                    }
                    continue;
                }
                _ => {}
            }
            self.advance();
        }
    }

    // ---------------------------------------------------------- statements

    /// Statements up to the end of the file, or up to a `}` when `in_block`.
    fn items(&mut self, in_block: bool) -> Vec<Stmt> {
        let mut items = Vec::new();
        loop {
            match self.tok() {
                Tok::Eof => break,
                Tok::P("}") if in_block => break,
                Tok::P("}") => {
                    self.error_here("unexpected `}`: no block is open here");
                    self.advance();
                    continue;
                }
                Tok::P(";") => {
                    self.error_here("no `;` after a block");
                    self.advance();
                    continue;
                }
                _ => {}
            }
            let start = self.pos;
            match self.statement() {
                Ok(stmt) => items.push(stmt),
                Err(Fail) => self.recover(start),
            }
        }
        items
    }

    fn block(&mut self) -> PResult<Block> {
        let start = self.span().start;
        let open = self.expect_p("{")?;
        let items = self.items(true);
        self.expect_close(open)?;
        Ok(Block { items, span: self.since(start) })
    }

    /// A block where the grammar requires braces, such as after `if`.
    fn braced(&mut self) -> PResult<Block> {
        if !self.is_p("{") {
            return Err(self.error_here("braces are required, even around one statement"));
        }
        self.block()
    }

    /// After a statement that ends with a block, a `;` is an error.
    fn no_semicolon(&mut self) {
        if self.is_p(";") {
            self.error_here("no `;` after a block");
            self.advance();
        }
    }

    fn statement(&mut self) -> PResult<Stmt> {
        let start = self.span().start;
        if let Tok::Ident(word) = self.tok()
            && let Some(hint) = foreign_word(word)
            && match word.as_str() {
                "switch" => self.peek_is_p(1, "("),
                "do" => self.peek_is_p(1, "{"),
                _ => matches!(self.peek(1), Tok::Ident(_) | Tok::Kw(_)),
            }
        {
            return Err(self.error_here(hint));
        }
        let kind = match self.tok().clone() {
            Tok::P("...") => {
                self.advance();
                self.eat_p(";");
                StmtKind::Elided
            }
            Tok::P("{") => StmtKind::Block(self.block()?),
            Tok::Kw("if") => self.if_statement()?,
            Tok::Kw("while" | "loop" | "for") => self.loop_statement(None)?,
            Tok::Kw("match") => {
                let m = self.match_expr(false)?;
                self.no_semicolon();
                StmtKind::Match(match_statement(m))
            }
            Tok::Kw("critical") => {
                self.advance();
                let body = self.braced()?;
                StmtKind::Critical(body)
            }
            Tok::Kw("return") => {
                self.advance();
                let value = if self.is_p(";") { None } else { Some(self.expr()?) };
                self.expect_p(";")?;
                StmtKind::Return(value)
            }
            Tok::Kw("fail") => {
                self.advance();
                let value = self.expr()?;
                self.expect_p(";")?;
                StmtKind::Fail(value)
            }
            Tok::Kw(k @ ("break" | "continue")) => {
                self.advance();
                let label = if matches!(self.tok(), Tok::Ident(_)) { Some(self.ident()?) } else { None };
                self.expect_p(";")?;
                if k == "break" { StmtKind::Break(label) } else { StmtKind::Continue(label) }
            }
            Tok::Kw(k @ ("defer" | "errdefer")) => {
                self.advance();
                let body = if self.is_p("{") {
                    let block = self.block()?;
                    Stmt { span: block.span, kind: StmtKind::Block(block) }
                } else {
                    self.statement()?
                };
                StmtKind::Defer { on_error: k == "errdefer", body: Box::new(body) }
            }
            Tok::Kw("import") => StmtKind::Decl(Box::new(self.import()?)),
            Tok::Underscore => {
                self.advance();
                self.expect_p("=")?;
                let value = self.expr()?;
                self.expect_p(";")?;
                StmtKind::Discard(value)
            }
            Tok::Kw("comptime") if self.peek_is_kw(1, "if") => {
                self.advance();
                self.comptime_if()?
            }
            Tok::Kw("comptime") if self.peek_is_kw(1, "for") => self.loop_statement(None)?,
            Tok::Kw("comptime") if self.peek_is_kw(1, "match") => {
                self.advance();
                let m = self.match_expr(true)?;
                self.no_semicolon();
                StmtKind::Match(match_statement(m))
            }
            Tok::Ident(_) if self.peek_is_p(1, ":") => {
                let label = self.ident()?;
                self.advance();
                if !(self.is_kw("while") || self.is_kw("loop") || self.is_kw("for")) {
                    return Err(self.error_at(label.span, "a label names a `for`, `while` or `loop`"));
                }
                self.loop_statement(Some(label))?
            }
            _ => return self.declaration_or_expression(),
        };
        Ok(Stmt { kind, span: self.since(start) })
    }

    fn if_statement(&mut self) -> PResult<StmtKind> {
        self.expect_kw("if")?;
        let condition = self.in_parentheses("if")?;
        let then = self.braced()?;
        let otherwise = if self.eat_kw("else") {
            let start = self.span().start;
            let kind = if self.is_kw("if") { self.if_statement()? } else { StmtKind::Block(self.braced()?) };
            Some(Box::new(Stmt { kind, span: self.since(start) }))
        } else {
            None
        };
        self.no_semicolon();
        Ok(StmtKind::If { condition, then, otherwise })
    }

    /// `comptime if`, after `comptime`.
    fn comptime_if(&mut self) -> PResult<StmtKind> {
        self.expect_kw("if")?;
        let condition = self.in_parentheses("if")?;
        let then = self.braced()?;
        let otherwise = if self.eat_kw("else") {
            let start = self.span().start;
            let kind = if self.eat_kw("comptime") {
                self.comptime_if()?
            } else if self.is_kw("if") {
                return Err(self.error_here("a comptime chain continues with `else comptime if`"));
            } else {
                StmtKind::Block(self.braced()?)
            };
            Some(Box::new(Stmt { kind, span: self.since(start) }))
        } else {
            None
        };
        self.no_semicolon();
        Ok(StmtKind::ComptimeIf { condition, then, otherwise })
    }

    fn loop_statement(&mut self, label: Option<Ident>) -> PResult<StmtKind> {
        let comptime = self.eat_kw("comptime");
        let kind = if self.eat_kw("while") {
            let condition = self.in_parentheses("while")?;
            let body = self.braced()?;
            StmtKind::While { label, condition, body }
        } else if self.eat_kw("loop") {
            let body = self.braced()?;
            StmtKind::Loop { label, body }
        } else {
            self.expect_kw("for")?;
            if !self.is_p("(") {
                return Err(self.error_here("`for` takes parentheses: `for (u32 i : 0..10)`"));
            }
            self.advance();
            if matches!(self.tok(), Tok::Ident(_)) && (self.peek_is_kw(1, "in") || self.peek_is_p(1, ":")) {
                return Err(self.error_here("the loop's variable needs its type: `for (u32 i : 0..10)`"));
            }
            let first_ty = self.parse_type()?;
            let first_name = self.ident()?;
            let (index, element) = if self.eat_p(",") {
                let ty = self.parse_type()?;
                let name = self.ident()?;
                (Some((first_ty, first_name)), (ty, name))
            } else {
                (None, (first_ty, first_name))
            };
            if self.is_p("=") || self.is_kw("in") {
                let message = "a `for` goes over a range or a slice, after a `:`, as in `for (u32 i : 0..10)`";
                return Err(self.error_here(message));
            }
            self.expect_p(":")?;
            let source = self.expr()?;
            let range_end = if self.eat_p("..") { Some(self.expr()?) } else { None };
            self.expect_p(")")?;
            let body = self.braced()?;
            StmtKind::For(Box::new(For { label, comptime, index, element, source, range_end, body }))
        };
        self.no_semicolon();
        Ok(kind)
    }

    fn import(&mut self) -> PResult<Decl> {
        let start = self.span().start;
        self.expect_kw("import")?;
        let path = self.name_path()?;
        let alias = if self.eat_kw("as") { Some(self.ident()?) } else { None };
        self.expect_p(";")?;
        Ok(Decl { qualifiers: Qualifiers::default(), kind: DeclKind::Import { path, alias }, span: self.since(start) })
    }

    /// A declaration if the tokens read as one, an expression statement
    /// otherwise.
    fn declaration_or_expression(&mut self) -> PResult<Stmt> {
        let start = self.span().start;
        if let Some(decl) = self.try_declaration()? {
            return Ok(Stmt { span: decl.span, kind: StmtKind::Decl(Box::new(decl)) });
        }
        let target = self.expr()?;
        let op = match self.tok() {
            Tok::P("=") => Some(AssignOp::Assign),
            Tok::P("+=") => Some(AssignOp::Add),
            Tok::P("-=") => Some(AssignOp::Sub),
            Tok::P("*=") => Some(AssignOp::Mul),
            Tok::P("/=") => Some(AssignOp::Div),
            Tok::P("%=") => Some(AssignOp::Rem),
            Tok::P("+%=") => Some(AssignOp::AddWrap),
            Tok::P("-%=") => Some(AssignOp::SubWrap),
            Tok::P("*%=") => Some(AssignOp::MulWrap),
            Tok::P("&=") => Some(AssignOp::BitAnd),
            Tok::P("|=") => Some(AssignOp::BitOr),
            Tok::P("^=") => Some(AssignOp::BitXor),
            Tok::P("<<=") => Some(AssignOp::Shl),
            Tok::P(">>=") => Some(AssignOp::Shr),
            _ => None,
        };
        let kind = if let Some(op) = op {
            self.advance();
            let value = self.expr()?;
            if self.is_p("=") {
                return Err(self.error_here("assignment is a statement, not an expression"));
            }
            StmtKind::Assign { target, op, value }
        } else {
            StmtKind::Expr(target)
        };
        self.expect_p(";")?;
        Ok(Stmt { kind, span: self.since(start) })
    }

    // -------------------------------------------------------- declarations

    /// Declaration qualifiers, in any order, each at most once. Duplicates
    /// are returned apart, to be reported once the declaration is certain.
    fn qualifiers(&mut self) -> PResult<(Qualifiers, Vec<Span>)> {
        let mut q = Qualifiers::default();
        let mut duplicates = Vec::new();
        let start = self.span().start;
        let first = self.pos;
        loop {
            let span = self.span();
            let flag = match self.tok() {
                Tok::Kw("public") => Some(&mut q.public),
                Tok::Kw("private") => Some(&mut q.private),
                Tok::Kw("mut") => Some(&mut q.mutable),
                Tok::Kw("comptime") => Some(&mut q.comptime),
                Tok::Kw("runtime") => Some(&mut q.runtime),
                Tok::Kw("shared") => Some(&mut q.shared),
                Tok::Kw("builtin") => Some(&mut q.builtin),
                _ => None,
            };
            if let Some(flag) = flag {
                if *flag {
                    duplicates.push(span);
                }
                *flag = true;
                self.advance();
                continue;
            }
            match self.tok().clone() {
                Tok::Kw(k @ ("extern" | "export")) => {
                    self.advance();
                    let symbol = if self.eat_p("(") {
                        let s = self.string_literal()?;
                        self.expect_p(")")?;
                        Some(s)
                    } else {
                        None
                    };
                    let slot = if k == "extern" { &mut q.external } else { &mut q.export };
                    if slot.is_some() {
                        duplicates.push(span);
                    }
                    *slot = Some(symbol);
                }
                Tok::Ident(word) if ANNOTATIONS.contains(&word.as_str()) && self.is_annotation(&word) => {
                    let annotation = self.annotation(&word)?;
                    q.annotations.push((annotation, self.since(span.start)));
                }
                _ => break,
            }
        }
        if self.pos > first {
            q.span = Some(self.since(start));
        }
        Ok((q, duplicates))
    }

    fn is_annotation(&self, word: &str) -> bool {
        if word == "padded" {
            matches!(self.peek(1), Tok::Kw("struct" | "public" | "private") | Tok::Ident(_))
        } else {
            self.peek_is_p(1, "(")
        }
    }

    fn annotation(&mut self, word: &str) -> PResult<Annotation> {
        self.advance();
        if word == "padded" {
            return Ok(Annotation::Padded);
        }
        self.expect_p("(")?;
        let annotation = match word {
            "align" => Annotation::Align(self.expr()?),
            "stack" => Annotation::Stack(self.expr()?),
            "byte_order" => Annotation::ByteOrder(self.ident()?),
            "region" => Annotation::Region(self.string_literal()?),
            "calls" | "keeps" => {
                let mut names = vec![self.ident()?];
                while self.eat_p(",") {
                    if self.is_p(")") {
                        break;
                    }
                    names.push(self.ident()?);
                }
                if word == "calls" { Annotation::Calls(names) } else { Annotation::Keeps(names) }
            }
            _ => {
                if matches!(self.tok(), Tok::Ident(w) if w == "unmaskable") {
                    self.advance();
                    Annotation::Interrupt(None)
                } else {
                    Annotation::Interrupt(Some(self.expr()?))
                }
            }
        };
        self.expect_p(")")?;
        Ok(annotation)
    }

    fn report_duplicates(&mut self, duplicates: Vec<Span>) {
        for span in duplicates {
            let word = self.text[span.start..span.end].to_string();
            self.diags.push(Diagnostic::error(span, format!("`{word}` is given twice")));
        }
    }

    /// Tries to read a declaration. Returns None, with nothing consumed and no
    /// error kept, when the tokens do not read as one.
    fn try_declaration(&mut self) -> PResult<Option<Decl>> {
        let cp = self.checkpoint();
        let start = self.span().start;
        let (mut qualifiers, duplicates) = match self.qualifiers() {
            Ok(q) => q,
            Err(Fail) => {
                self.restore(&cp);
                return Ok(None);
            }
        };
        let kind = match self.tok() {
            Tok::Kw("struct" | "union" | "enum" | "errors") => {
                self.report_duplicates(duplicates);
                self.type_declaration()?
            }
            Tok::Kw("type") if matches!(self.peek(1), Tok::Ident(_)) && self.peek_is_p(2, "=") => {
                self.report_duplicates(duplicates);
                self.advance();
                let name = self.ident()?;
                self.expect_p("=")?;
                let ty = self.parse_type()?;
                self.expect_p(";")?;
                DeclKind::TypeAlias { name, ty }
            }
            _ => {
                let shared_written_last =
                    qualifiers.shared && self.pos > 0 && matches!(self.tokens[self.pos - 1].tok, Tok::Kw("shared"));
                let mut ty = match self.parse_type() {
                    Ok(ty) => ty,
                    Err(Fail) => {
                        self.restore(&cp);
                        return Ok(None);
                    }
                };
                let on = self.other_type();
                if self.at_operator() {
                    if !self.in_type {
                        return Err(self.error_here("an operator is declared in the body of its type"));
                    }
                    self.report_duplicates(duplicates);
                    let name = self.operator_name()?;
                    let kind = self.declaration_after_name(ty, None, name)?;
                    self.check_extern_only(&qualifiers, &kind);
                    return Ok(Some(Decl { qualifiers, kind, span: self.since(start) }));
                }
                if on.is_none()
                    && let Some(failure) = self.almost_a_declaration(&ty)
                {
                    self.diags.truncate(cp.diags);
                    let (span, message) = failure;
                    return Err(self.error_at(span, message));
                }
                if !matches!(self.tok(), Tok::Ident(_))
                    || !(self.peek_is_p(1, "(") || self.peek_is_p(1, "=") || self.peek_is_p(1, ";"))
                {
                    self.restore(&cp);
                    return Ok(None);
                }
                if shared_written_last && ends_in_pointer_or_slice(&ty) {
                    qualifiers.shared = false;
                    ty.qualifiers.insert(0, TypeQualifier::Shared);
                }
                self.report_duplicates(duplicates);
                let name = self.ident()?;
                let kind = self.declaration_after_name(ty, on, name)?;
                self.check_extern_only(&qualifiers, &kind);
                kind
            }
        };
        Ok(Some(Decl { qualifiers, kind, span: self.since(start) }))
    }

    /// After a type, what is meant as a declaration but is not one: where,
    /// and what to write.
    fn almost_a_declaration(&self, ty: &Type) -> Option<(Span, String)> {
        let declares = |at: usize| self.peek_is_p(at, "(") || self.peek_is_p(at, "=") || self.peek_is_p(at, ";");
        let shown = &self.text[ty.span.start..ty.span.end];
        match self.tok() {
            // `f() catch (e) { ... }` is not `f() catch(e)`.
            Tok::Kw(k) if !matches!(*k, "catch" | "as" | "else") && declares(1) => {
                Some((self.span(), format!("`{k}` is a keyword, not a name")))
            }
            Tok::P("-") if matches!(ty.base, TypeBase::Function { .. }) && self.joined("-", ">") => {
                Some((ty.span, "a function starts with the type it returns, such as `u32 next(u32 x) { ... }`".into()))
            }
            Tok::P("{") if matches!(ty.base, TypeBase::Function { .. }) => {
                Some((ty.span, "a function starts with the type it returns, or `void`, and has no `fn`".into()))
            }
            Tok::Ident(name) if !matches!(ty.suffixes.last(), Some(TypeSuffix::Pointer)) => {
                let after = Span::new(self.span().end, self.span().end);
                let next = self.tokens.get(self.pos + 1)?;
                match &next.tok {
                    Tok::P("[") => {
                        let close =
                            (self.pos + 1..self.tokens.len()).find(|&i| matches!(self.tokens[i].tok, Tok::P("]")))?;
                        let size = &self.text[next.span.start..self.tokens[close].span.end];
                        Some((next.span, format!("an array's size is part of its type: `{shown}{size} {name}`")))
                    }
                    Tok::P(",") => Some((next.span, "each variable has its own declaration".into())),
                    Tok::P(":") => None,
                    // `u32 u32.clamp(...)`
                    Tok::P(".") => {
                        let mut at = 1;
                        while self.peek_is_p(at, ".")
                            && matches!(self.tokens.get(self.pos + at + 1).map(|t| &t.tok), Some(Tok::Ident(_)))
                        {
                            at += 2;
                        }
                        let named = Span::new(self.span().start, self.tokens[self.pos + at - 1].span.end);
                        (at > 1 && self.peek_is_p(at, "("))
                            .then(|| (named, "functions are declared in their type's body".into()))
                    }
                    // A word on the next line: the `;` is missing.
                    Tok::Ident(_) | Tok::Kw(_) | Tok::P("}") | Tok::Eof => {
                        Some((after, "expected `;`, or `=` and a value".into()))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// A function or a variable, from its name on.
    fn declaration_after_name(&mut self, ty: Type, on: Option<Type>, name: Ident) -> PResult<DeclKind> {
        if self.is_p("(") {
            let params = self.parameters()?;
            let fails = if self.eat_kw("fails") {
                let mut list = Vec::new();
                if matches!(self.tok(), Tok::Ident(_)) {
                    list.push(self.name_path()?);
                    while self.eat_p(",") {
                        if !matches!(self.tok(), Tok::Ident(_)) {
                            break;
                        }
                        list.push(self.name_path()?);
                    }
                }
                Some(list)
            } else {
                None
            };
            let body = if self.eat_p(";") { None } else { Some(self.block()?) };
            if body.is_some() {
                self.no_semicolon();
            }
            Ok(DeclKind::Function { returns: ty, on: on.map(Box::new), name, params, fails, body })
        } else {
            let init = if self.eat_p("=") { Some(self.expr()?) } else { None };
            self.expect_p(";")?;
            Ok(DeclKind::Var { ty, name, init })
        }
    }

    /// Only `extern` leaves out a function's body or a variable's
    /// initializer.
    fn check_extern_only(&mut self, qualifiers: &Qualifiers, kind: &DeclKind) {
        if qualifiers.external.is_some() {
            return;
        }
        match kind {
            DeclKind::Function { body: None, .. } if qualifiers.builtin => {}
            DeclKind::Function { name, body: Some(_), .. } if qualifiers.builtin => {
                let span = name.span;
                self.error_at(span, "the compiler provides a `builtin` function: it has no body");
            }
            DeclKind::Function { name, body: None, .. } => {
                let span = name.span;
                self.error_at(span, "a function without a body is declared `extern`");
            }
            DeclKind::Var { name, init: None, .. } => {
                let span = name.span;
                self.error_at(span, "missing initializer: write `= undefined` to leave it uninitialized");
            }
            _ => {}
        }
    }

    fn parameters(&mut self) -> PResult<Vec<Param>> {
        self.expect_p("(")?;
        let mut params = Vec::new();
        while !self.is_p(")") {
            let comptime = self.eat_kw("comptime");
            if self.is_kw("void") && self.peek_is_p(1, ")") {
                return Err(self.error_here("a function without parameters has empty parentheses"));
            }
            let ty = self.parse_type()?;
            if let Some((span, message)) = self.array_after_name(&ty) {
                return Err(self.error_at(span, message));
            }
            let name = self.ident()?;
            params.push(Param { comptime, ty, name });
            if !self.eat_p(",") {
                break;
            }
        }
        self.expect_p(")")?;
        Ok(params)
    }

    fn type_declaration(&mut self) -> PResult<DeclKind> {
        let keyword = match self.tok() {
            Tok::Kw(k) => *k,
            _ => unreachable!(),
        };
        self.advance();
        let name = self.ident()?;
        let kind = match keyword {
            "errors" => {
                self.expect_p("{")?;
                let mut members = Vec::new();
                while !self.is_p("}") {
                    members.push(self.ident()?);
                    if !self.eat_p(",") {
                        break;
                    }
                }
                self.expect_p("}")?;
                DeclKind::Errors { name, members }
            }
            "enum" => {
                let backing = if self.eat_p(":") { Some(self.parse_type()?) } else { None };
                self.expect_p("{")?;
                let mut members = Vec::new();
                while matches!(self.tok(), Tok::Ident(_))
                    && (self.peek_is_p(1, ",") || self.peek_is_p(1, "=") || self.peek_is_p(1, "}"))
                {
                    let member = self.ident()?;
                    let value = if self.eat_p("=") { Some(self.expr()?) } else { None };
                    members.push(EnumMember { name: member, value });
                    if !self.eat_p(",") {
                        break;
                    }
                }
                let mut decls = Vec::new();
                let mut asserts = Vec::new();
                let mut comptime = Vec::new();
                let outer = std::mem::replace(&mut self.in_type, true);
                while !self.is_p("}") && !matches!(self.tok(), Tok::Eof) {
                    let start = self.pos;
                    if self.is_assertion() {
                        match self.assertion() {
                            Ok(condition) => asserts.push(condition),
                            Err(Fail) => self.recover(start),
                        }
                        continue;
                    }
                    if self.is_comptime_block() {
                        match self.comptime_block() {
                            Ok(block) => comptime.push(block),
                            Err(Fail) => self.recover(start),
                        }
                        continue;
                    }
                    match self.try_declaration() {
                        Ok(Some(decl)) => decls.push(decl),
                        Ok(None) => {
                            self.expected("an enum member or a declaration");
                            self.recover(start);
                        }
                        Err(Fail) => self.recover(start),
                    }
                }
                self.in_type = outer;
                self.expect_p("}")?;
                DeclKind::Enum { name, backing, members, decls, asserts, comptime }
            }
            _ => {
                let params = if self.is_p("(") { Some(self.parameters()?) } else { None };
                let backing = if self.eat_p(":") { Some(self.parse_type()?) } else { None };
                if keyword == "struct" && self.eat_p(";") {
                    return Ok(DeclKind::Struct { name, params, backing, members: None });
                }
                let members = self.members()?;
                if keyword == "struct" {
                    DeclKind::Struct { name, params, backing, members: Some(members) }
                } else {
                    DeclKind::Union { name, params, tag: backing, members }
                }
            }
        };
        self.no_semicolon();
        Ok(kind)
    }

    /// `u32 a[4]`, as in C.
    fn array_after_name(&self, ty: &Type) -> Option<(Span, String)> {
        if matches!(self.tok(), Tok::Ident(_)) && self.peek_is_p(1, "[") { self.almost_a_declaration(ty) } else { None }
    }

    /// The body of a structure or a union: fields and declarations.
    fn members(&mut self) -> PResult<Vec<Member>> {
        let open = self.expect_p("{")?;
        let mut members = Vec::new();
        let outer = std::mem::replace(&mut self.in_type, true);
        while !self.is_p("}") && !matches!(self.tok(), Tok::Eof) {
            if self.is_p("...") {
                members.push(Member::Elided(self.span()));
                self.advance();
                continue;
            }
            let start = self.pos;
            match self.member() {
                Ok(member) => members.push(member),
                Err(Fail) => self.recover(start),
            }
        }
        self.in_type = outer;
        self.expect_close(open)?;
        Ok(members)
    }

    fn is_assertion(&self) -> bool {
        matches!(self.tok(), Tok::Ident(name) if name == "assert") && self.peek_is_p(1, "(")
    }

    /// `assert(condition);` in the body of a type: its condition.
    fn assertion(&mut self) -> PResult<Expr> {
        self.advance();
        self.expect_p("(")?;
        let condition = self.expr()?;
        self.expect_p(")")?;
        self.expect_p(";")?;
        Ok(condition)
    }

    fn is_comptime_block(&self) -> bool {
        self.is_kw("comptime") && (self.peek_is_kw(1, "if") || self.peek_is_kw(1, "for") || self.peek_is_kw(1, "match"))
    }

    /// `comptime if`, `comptime match` or `comptime for` in the body of a
    /// type: their blocks declare functions.
    fn comptime_block(&mut self) -> PResult<Stmt> {
        let block = self.statement()?;
        check_functions_only(&block, self.diags);
        Ok(block)
    }

    /// Whether an operator's declaration is here: `operator +(`.
    fn at_operator(&self) -> bool {
        self.is_kw("operator")
            && matches!(self.peek(1), Tok::P(p) if *p != "(")
            && (self.peek_is_p(2, "(") || self.peek_is_p(3, "("))
    }

    /// An operator's name is `operator +`: no call can write it. The checker
    /// says which can be declared.
    fn operator_name(&mut self) -> PResult<Ident> {
        let start = self.span().start;
        self.advance();
        let from = self.span().start;
        let mut end = self.span().end;
        while !self.is_p("(") {
            end = self.span().end;
            self.advance();
        }
        Ok(Ident { name: format!("operator {}", &self.text[from..end]), span: Span::new(start, end) })
    }

    /// The type before the name of a function that another type's body
    /// declares: `i32` in `i32 i32.from(Q16 x)`, `uint(8)` in
    /// `uint(8) uint(8).from(Q16 x)`.
    fn other_type(&mut self) -> Option<Type> {
        let named = |p: &Self| matches!(p.tok(), Tok::Ident(_));
        if !self.in_type || !named(self) || !(self.peek_is_p(1, ".") || self.peek_is_p(1, "(")) {
            return None;
        }
        let cp = self.checkpoint();
        let start = self.span().start;
        let mut path = vec![self.ident().ok()?];
        let mut arguments = None;
        let mut end = self.pos;
        while self.eat_p(".") && named(self) {
            end = self.pos;
            path.push(self.ident().ok()?);
        }
        if path.len() > 1 {
            // The last name is the function's.
            path.pop();
        } else if self.eat_p("(") {
            let mut given = Vec::new();
            while !self.is_p(")") {
                match self.expr() {
                    Ok(e) => given.push(e),
                    Err(Fail) => break,
                }
                if !self.eat_p(",") {
                    break;
                }
            }
            if !(self.eat_p(")") && self.eat_p(".") && named(self) && self.peek_is_p(1, "(")) {
                self.restore(&cp);
                return None;
            }
            end = self.pos;
            arguments = Some(given);
        } else {
            self.restore(&cp);
            return None;
        }
        self.pos = end;
        let span = Span { start, end: self.tokens[end - 1].span.start };
        Some(Type { qualifiers: Vec::new(), base: TypeBase::Named { path, arguments }, suffixes: Vec::new(), span })
    }

    fn member(&mut self) -> PResult<Member> {
        if self.is_comptime_block() {
            return Ok(Member::Comptime(Box::new(self.comptime_block()?)));
        }
        if self.is_assertion() {
            return Ok(Member::Assert(self.assertion()?));
        }
        let start = self.span().start;
        let (qualifiers, duplicates) = self.qualifiers()?;
        if matches!(self.tok(), Tok::Kw("struct" | "union" | "enum" | "errors")) {
            return Err(self.error_here("types are declared in modules, not inside other types"));
        }
        let ty = self.parse_type()?;
        self.report_duplicates(duplicates);
        let field_only = !(qualifiers.public
            || qualifiers.comptime
            || qualifiers.mutable
            || qualifiers.runtime
            || qualifiers.shared
            || qualifiers.external.is_some()
            || qualifiers.export.is_some());
        if self.eat_p(";") {
            return Ok(Member::Field {
                private: qualifiers.private,
                annotations: qualifiers.annotations,
                ty,
                name: None,
                span: self.since(start),
            });
        }
        if let Some((span, message)) = self.array_after_name(&ty) {
            return Err(self.error_at(span, message));
        }
        let on = self.other_type();
        let name = if self.at_operator() { self.operator_name()? } else { self.ident()? };
        if field_only && self.eat_p(";") {
            return Ok(Member::Field {
                private: qualifiers.private,
                annotations: qualifiers.annotations,
                ty,
                name: Some(name),
                span: self.since(start),
            });
        }
        let kind = self.declaration_after_name(ty, on, name)?;
        self.check_extern_only(&qualifiers, &kind);
        Ok(Member::Decl(Decl { qualifiers, kind, span: self.since(start) }))
    }

    // --------------------------------------------------------------- types

    fn type_qualifier(&self) -> Option<TypeQualifier> {
        match self.tok() {
            Tok::Kw("in") => Some(TypeQualifier::In),
            Tok::Kw("out") => Some(TypeQualifier::Out),
            Tok::Kw("inout") => Some(TypeQualifier::Inout),
            Tok::Kw("volatile") => Some(TypeQualifier::Volatile),
            Tok::Kw("shared") => Some(TypeQualifier::Shared),
            _ => None,
        }
    }

    fn parse_type(&mut self) -> PResult<Type> {
        let start = self.span().start;
        let mut qualifiers = Vec::new();
        while let Some(q) = self.type_qualifier() {
            qualifiers.push(q);
            self.advance();
        }
        let mut suffixes = Vec::new();
        let base = match self.tok().clone() {
            Tok::Kw("void") => {
                self.advance();
                TypeBase::Void
            }
            Tok::Kw("never") => {
                self.advance();
                TypeBase::Never
            }
            Tok::Kw("type") => {
                self.advance();
                TypeBase::Type
            }
            Tok::Kw("fn") => {
                self.advance();
                let returns = self.parse_type()?;
                let (returns, parameters) = if self.is_p("(") {
                    self.advance();
                    let mut parameters = Vec::new();
                    while !self.is_p(")") {
                        parameters.push(self.parse_type()?);
                        if !self.eat_p(",") {
                            break;
                        }
                    }
                    self.expect_p(")")?;
                    (returns, parameters)
                } else {
                    // In `fn R(P)`, the last parentheses hold the parameters;
                    // what follows them, as in `fn R(P)[2]`, is the function
                    // type's.
                    let (returns, parameters, rest) = split_function_type(returns)
                        .ok_or_else(|| self.expected("the parameter types in parentheses"))?;
                    suffixes = rest;
                    (returns, parameters)
                };
                // One set: a list would run into what follows, as between
                // two parameters.
                let fails = if self.eat_kw("fails") {
                    if !matches!(self.tok(), Tok::Ident(_)) {
                        return Err(self
                            .error_here("a function type names the errors it fails with, as in `fn void() fails E`"));
                    }
                    Some(self.name_path()?)
                } else {
                    None
                };
                TypeBase::Function { returns: Box::new(returns), parameters, fails }
            }
            Tok::P("(") => {
                self.advance();
                let inner = self.parse_type()?;
                self.expect_p(")")?;
                TypeBase::Paren(Box::new(inner))
            }
            Tok::P("@") => {
                let description = self.description(true)?;
                TypeBase::Description(Box::new(description))
            }
            Tok::Ident(_) => {
                let path = self.name_path()?;
                let arguments = if self.is_p("(") { Some(self.arguments()?) } else { None };
                TypeBase::Named { path, arguments }
            }
            _ => return Err(self.expected("a type")),
        };
        loop {
            if self.eat_p("*") {
                suffixes.push(TypeSuffix::Pointer);
            } else if self.is_p("[") && !matches!(base, TypeBase::Description(_)) {
                self.advance();
                if self.eat_p("]") {
                    suffixes.push(TypeSuffix::Slice);
                } else {
                    let length = self.expr()?;
                    self.expect_p("]")?;
                    suffixes.push(TypeSuffix::Array(length));
                }
            } else {
                break;
            }
        }
        Ok(Type { qualifiers, base, suffixes, span: self.since(start) })
    }

    /// `@name` or `@(argument)`, and, in a type, the members and indices that
    /// follow it.
    fn description(&mut self, with_chain: bool) -> PResult<Expr> {
        let start = self.span().start;
        self.expect_p("@")?;
        let target = if self.eat_p("(") {
            let argument = self.expr()?;
            self.expect_p(")")?;
            argument
        } else {
            let name = self.ident()?;
            Expr { span: name.span, kind: ExprKind::Name(name.name) }
        };
        let mut e = Expr { kind: ExprKind::Describe(Box::new(target)), span: self.since(start) };
        if with_chain {
            loop {
                if self.is_p(".") {
                    self.advance();
                    let member = self.member_name()?;
                    e = Expr { kind: ExprKind::Member(Box::new(e), member), span: self.since(start) };
                } else if self.is_p("[") && !self.peek_is_p(1, "]") {
                    self.advance();
                    let index = self.expr()?;
                    self.expect_p("]")?;
                    e = Expr { kind: ExprKind::Index(Box::new(e), Box::new(index)), span: self.since(start) };
                } else {
                    break;
                }
            }
        }
        Ok(e)
    }

    fn arguments(&mut self) -> PResult<Vec<Expr>> {
        self.expect_p("(")?;
        let mut arguments = Vec::new();
        while !self.is_p(")") {
            arguments.push(self.expr()?);
            if !self.eat_p(",") {
                break;
            }
        }
        self.expect_p(")")?;
        Ok(arguments)
    }

    // --------------------------------------------------------- expressions

    fn expr(&mut self) -> PResult<Expr> {
        let start = self.span().start;
        let e = self.logical()?;
        if !self.eat_kw("catch") {
            return Ok(e);
        }
        let binding_follows = self.is_p("(")
            && matches!(self.peek(1), Tok::Ident(_))
            && self.peek_is_p(2, ")")
            && (self.peek_is_p(3, "{") || self.peek_is_kw(3, "match"));
        let (binding, handler) = if binding_follows {
            self.advance();
            let binding = self.ident()?;
            self.advance();
            let handler = if self.is_p("{") {
                CatchHandler::Block(self.block()?)
            } else {
                CatchHandler::Match(self.match_expr(false)?)
            };
            (Some(binding), handler)
        } else {
            (None, CatchHandler::Value(self.logical()?))
        };
        Ok(Expr {
            kind: ExprKind::Catch { expr: Box::new(e), binding, handler: Box::new(handler) },
            span: self.since(start),
        })
    }

    fn logical(&mut self) -> PResult<Expr> {
        let start = self.span().start;
        let mut e = self.comparison()?;
        let op = match self.tok() {
            Tok::P("&&") => BinaryOp::And,
            Tok::P("||") => BinaryOp::Or,
            _ => return Ok(e),
        };
        loop {
            let this = match self.tok() {
                Tok::P("&&") => BinaryOp::And,
                Tok::P("||") => BinaryOp::Or,
                _ => return Ok(e),
            };
            if this != op {
                return Err(self.error_here("`&&` and `||` do not mix without parentheses"));
            }
            self.advance();
            let rhs = self.comparison()?;
            e = Expr { kind: ExprKind::Binary(op, Box::new(e), Box::new(rhs)), span: self.since(start) };
        }
    }

    fn comparison_op(&self) -> Option<BinaryOp> {
        match self.tok() {
            Tok::P("==") => Some(BinaryOp::Eq),
            Tok::P("!=") => Some(BinaryOp::Ne),
            Tok::P("<") => Some(BinaryOp::Lt),
            Tok::P("<=") => Some(BinaryOp::Le),
            Tok::P(">") => Some(BinaryOp::Gt),
            Tok::P(">=") => Some(BinaryOp::Ge),
            _ => None,
        }
    }

    fn comparison(&mut self) -> PResult<Expr> {
        let start = self.span().start;
        let lhs = self.binary(0)?;
        let Some(op) = self.comparison_op() else { return Ok(lhs) };
        self.advance();
        let rhs = self.binary(0)?;
        if self.comparison_op().is_some() {
            return Err(self.error_here("comparisons do not chain: join two of them with `&&`"));
        }
        Ok(Expr { kind: ExprKind::Binary(op, Box::new(lhs), Box::new(rhs)), span: self.since(start) })
    }

    /// Binary operators from `|` (level 0) to the multiplicative ones.
    fn binary(&mut self, level: usize) -> PResult<Expr> {
        const LEVELS: &[&[(&str, BinaryOp)]] = &[
            &[("|", BinaryOp::BitOr)],
            &[("^", BinaryOp::BitXor)],
            &[("&", BinaryOp::BitAnd)],
            &[("<<", BinaryOp::Shl), (">>", BinaryOp::Shr)],
            &[("+", BinaryOp::Add), ("-", BinaryOp::Sub), ("+%", BinaryOp::AddWrap), ("-%", BinaryOp::SubWrap)],
            &[("*", BinaryOp::Mul), ("/", BinaryOp::Div), ("%", BinaryOp::Rem), ("*%", BinaryOp::MulWrap)],
        ];
        if level == LEVELS.len() {
            return self.prefix();
        }
        let start = self.span().start;
        let mut e = self.binary(level + 1)?;
        loop {
            let op = match self.tok() {
                Tok::P(p) => LEVELS[level].iter().find(|(text, _)| text == p).map(|(_, op)| *op),
                _ => None,
            };
            let Some(op) = op else { return Ok(e) };
            let arrow = self.joined("-", ">");
            let step = (self.joined("+", "+") || self.joined("-", "-"))
                && (self.peek_is_p(2, ";") || self.peek_is_p(2, ")") || self.peek_is_p(2, "]"));
            if arrow {
                return Err(self.error_here("there is no `->`: `.` goes through a pointer too"));
            }
            if step {
                let sign = if self.is_p("+") { "+" } else { "-" };
                return Err(self.error_here(format!("there is no `{sign}{sign}`: write `{sign}= 1`, as a statement")));
            }
            self.advance();
            let rhs = self.binary(level + 1)?;
            e = Expr { kind: ExprKind::Binary(op, Box::new(e), Box::new(rhs)), span: self.since(start) };
        }
    }

    fn additive(&mut self) -> PResult<Expr> {
        self.binary(4)
    }

    fn prefix(&mut self) -> PResult<Expr> {
        let start = self.span().start;
        if self.joined("+", "+") {
            return Err(self.error_here("there is no `++`: write `+= 1`, as a statement"));
        }
        let op = match self.tok() {
            Tok::P("-") => Some(UnaryOp::Negate),
            Tok::P("!") => Some(UnaryOp::Not),
            Tok::P("~") => Some(UnaryOp::BitNot),
            Tok::P("&") => Some(UnaryOp::AddressOf),
            Tok::P("*") => Some(UnaryOp::Deref),
            _ => None,
        };
        if let Some(op) = op {
            self.advance();
            let operand = self.prefix()?;
            return Ok(Expr { kind: ExprKind::Unary(op, Box::new(operand)), span: self.since(start) });
        }
        if self.eat_kw("try") {
            let operand = self.prefix()?;
            return Ok(Expr { kind: ExprKind::Try(Box::new(operand)), span: self.since(start) });
        }
        if self.eat_kw("comptime") {
            let operand = self.prefix()?;
            return Ok(Expr { kind: ExprKind::Comptime(Box::new(operand)), span: self.since(start) });
        }
        let primary = self.primary()?;
        self.postfix(primary, start)
    }

    fn postfix(&mut self, mut e: Expr, start: usize) -> PResult<Expr> {
        loop {
            let kind = match self.tok() {
                Tok::P(".") => {
                    self.advance();
                    if self.is_p("@") {
                        self.advance();
                        self.expect_p("(")?;
                        let name = self.expr()?;
                        self.expect_p(")")?;
                        ExprKind::NamedMember(Box::new(e), Box::new(name))
                    } else {
                        let member = self.member_name()?;
                        ExprKind::Member(Box::new(e), member)
                    }
                }
                Tok::P("(") => {
                    let arguments = self.arguments()?;
                    ExprKind::Call(Box::new(e), arguments)
                }
                Tok::P("[") => {
                    self.advance();
                    if self.eat_p("]") {
                        ExprKind::SliceType(Box::new(e))
                    } else if self.eat_p("..") {
                        let high = if self.is_p("]") { None } else { Some(Box::new(self.expr()?)) };
                        self.expect_p("]")?;
                        ExprKind::Slice(Box::new(e), None, high)
                    } else {
                        let index = self.expr()?;
                        if self.eat_p("..") {
                            let high = if self.is_p("]") { None } else { Some(Box::new(self.expr()?)) };
                            self.expect_p("]")?;
                            ExprKind::Slice(Box::new(e), Some(Box::new(index)), high)
                        } else {
                            self.expect_p("]")?;
                            ExprKind::Index(Box::new(e), Box::new(index))
                        }
                    }
                }
                Tok::P("*") if matches!(self.peek(1), Tok::P("." | "," | ")" | "]")) => {
                    self.advance();
                    ExprKind::PointerType(Box::new(e))
                }
                Tok::P("{") if is_type_like(&e) => self.struct_literal(e)?,
                _ => return Ok(e),
            };
            e = Expr { kind, span: self.since(start) };
        }
    }

    fn struct_literal(&mut self, ty: Expr) -> PResult<ExprKind> {
        self.expect_p("{")?;
        let mut base = None;
        let mut entries = Vec::new();
        let mut elided = false;
        let mut first = true;
        while !self.is_p("}") {
            if self.is_p("..") {
                if !first {
                    return Err(self.error_here("`..base` comes first"));
                }
                self.advance();
                base = Some(Box::new(self.expr()?));
            } else if self.eat_p("...") {
                elided = true;
            } else {
                if self.is_p(".") {
                    return Err(self.error_here("a field has no `.` before its name: `x = 1`"));
                }
                let field = self.ident()?;
                let mut indices = Vec::new();
                while self.eat_p("[") {
                    indices.push(self.expr()?);
                    self.expect_p("]")?;
                }
                if self.is_p(":") {
                    return Err(self.error_here("a field is given with `=`, as in `x = 1`"));
                }
                self.expect_p("=")?;
                let value = self.expr()?;
                entries.push(Entry { field, indices, value });
            }
            first = false;
            if !self.eat_p(",") {
                break;
            }
        }
        self.expect_p("}")?;
        Ok(ExprKind::StructLiteral { ty: Box::new(ty), base, entries, elided })
    }

    fn primary(&mut self) -> PResult<Expr> {
        let start = self.span().start;
        let tok = self.tok().clone();
        let kind = match tok {
            Tok::Int(text) => {
                self.advance();
                ExprKind::Int(text)
            }
            Tok::Float(text) => {
                self.advance();
                ExprKind::Float(text)
            }
            Tok::Char(c) => {
                self.advance();
                ExprKind::Char(c)
            }
            Tok::Str(bytes) => {
                self.advance();
                ExprKind::Str(bytes)
            }
            Tok::CStr(bytes) => {
                self.advance();
                ExprKind::CStr(bytes)
            }
            Tok::FStr(parts) => {
                self.advance();
                ExprKind::Format(self.format_pieces(parts))
            }
            Tok::Kw("true") => {
                self.advance();
                ExprKind::Bool(true)
            }
            Tok::Kw("false") => {
                self.advance();
                ExprKind::Bool(false)
            }
            Tok::Kw("undefined") => {
                self.advance();
                ExprKind::Undefined
            }
            Tok::P("...") => {
                self.advance();
                ExprKind::Elided
            }
            Tok::Ident(name) => {
                self.advance();
                ExprKind::Name(name)
            }
            Tok::P("@") => return self.description(false),
            Tok::Kw("in" | "out" | "inout" | "volatile" | "shared" | "fn") => {
                let ty = self.parse_type()?;
                ExprKind::Type(Box::new(ty))
            }
            Tok::Kw("void" | "never" | "type") => {
                let ty = self.parse_type()?;
                ExprKind::Type(Box::new(ty))
            }
            Tok::P("(") => {
                self.advance();
                let inner = self.expr()?;
                self.expect_p(")")?;
                ExprKind::Paren(Box::new(inner))
            }
            Tok::P("[") => {
                self.advance();
                if self.eat_p("]") {
                    ExprKind::ArrayLiteral(Vec::new())
                } else {
                    let first = self.expr()?;
                    if self.eat_p(";") {
                        let count = self.expr()?;
                        self.expect_p("]")?;
                        ExprKind::Repeat(Box::new(first), Box::new(count))
                    } else {
                        let mut elements = vec![first];
                        while self.eat_p(",") {
                            if self.is_p("]") {
                                break;
                            }
                            elements.push(self.expr()?);
                        }
                        self.expect_p("]")?;
                        ExprKind::ArrayLiteral(elements)
                    }
                }
            }
            Tok::Kw("if") => {
                self.advance();
                let condition = self.in_parentheses("if")?;
                let then = self.expr()?;
                if !self.eat_kw("else") {
                    return Err(self.error_here("an `if` expression needs `else`"));
                }
                let otherwise = self.expr()?;
                ExprKind::If { condition: Box::new(condition), then: Box::new(then), otherwise: Box::new(otherwise) }
            }
            Tok::Kw("match") => ExprKind::Match(Box::new(self.match_expr(false)?)),
            Tok::Kw(k) => return Err(self.error_here(format!("`{k}` is a keyword, not a name"))),
            Tok::P("{") => {
                let named = matches!(self.peek(1), Tok::Ident(_)) && (self.peek_is_p(2, "=") || self.peek_is_p(2, ":"));
                return Err(self.error_here(if named || self.peek_is_p(1, ".") {
                    "a structure starts with its type, as in `Point { x = 1, y = 2 }`"
                } else {
                    "expected an expression, found `{`; an array is in brackets, as in `[1, 2]`"
                }));
            }
            _ => return Err(self.expected("an expression")),
        };
        Ok(Expr { kind, span: self.since(start) })
    }

    /// Parses each placeholder of a formatted string as an expression.
    fn format_pieces(&mut self, parts: Vec<FormatPart>) -> Vec<FormatPiece> {
        let mut pieces = Vec::new();
        for part in parts {
            match part {
                FormatPart::Text(text) => pieces.push(FormatPiece::Text(text)),
                FormatPart::Placeholder { expr: span, options } => {
                    let tokens = lex(self.text, span.start, span.end, self.diags);
                    let mut sub = Parser {
                        text: self.text,
                        tokens,
                        pos: 0,
                        diags: &mut *self.diags,
                        missing_semicolon: false,
                        in_type: false,
                    };
                    let expr = match sub.expr() {
                        Ok(expr) => {
                            if !matches!(sub.tok(), Tok::Eof) {
                                sub.expected("the end of the placeholder");
                            }
                            expr
                        }
                        Err(Fail) => Expr { kind: ExprKind::Elided, span },
                    };
                    pieces.push(FormatPiece::Placeholder { expr, options });
                }
            }
        }
        pieces
    }

    // --------------------------------------------------------------- match

    fn match_expr(&mut self, comptime: bool) -> PResult<Match> {
        let start = self.span().start;
        self.expect_kw("match")?;
        let scrutinee = self.in_parentheses("match")?;
        let open = self.expect_p("{")?;
        let mut arms = Vec::new();
        while !self.is_p("}") {
            let arm_start = self.span().start;
            let patterns = if self.eat_kw("else") {
                Vec::new()
            } else {
                let mut patterns = vec![self.pattern()?];
                while self.eat_p(",") {
                    patterns.push(self.pattern()?);
                }
                patterns
            };
            self.expect_p("=>")?;
            let body = match self.tok() {
                Tok::P("{") => ArmBody::Block(self.block()?),
                Tok::Kw("fail") => {
                    self.advance();
                    ArmBody::Fail(self.expr()?)
                }
                Tok::Kw("return") => {
                    self.advance();
                    let value = if self.is_p(",") || self.is_p("}") { None } else { Some(self.expr()?) };
                    ArmBody::Return(value)
                }
                Tok::Kw(k @ ("break" | "continue")) => {
                    let k = *k;
                    self.advance();
                    let label = if matches!(self.tok(), Tok::Ident(_)) { Some(self.ident()?) } else { None };
                    if k == "break" { ArmBody::Break(label) } else { ArmBody::Continue(label) }
                }
                _ => ArmBody::Expr(self.expr()?),
            };
            arms.push(Arm { patterns, body, span: self.since(arm_start) });
            if self.is_p(";") {
                self.error_here("the arms of a `match` are separated by `,`");
                self.advance();
            } else if !self.eat_p(",") {
                if !self.is_p("}") && !matches!(self.tok(), Tok::Eof) {
                    return Err(self.expected("`,` after the arm"));
                }
                break;
            }
        }
        self.expect_close(open)?;
        Ok(Match { comptime, scrutinee, arms, span: self.since(start) })
    }

    fn pattern(&mut self) -> PResult<Pattern> {
        if self.is_p("..") && (self.peek_is_p(1, "=>") || self.peek_is_p(1, ",")) {
            return Err(self.error_here("`..` alone is every value: write `else`"));
        }
        if self.is_p("..") || self.is_p("..=") {
            let inclusive = self.is_p("..=");
            self.advance();
            return Ok(Pattern::Range { low: None, high: Some(self.additive()?), inclusive });
        }
        let cp = self.checkpoint();
        if let Ok(Some(binding)) = self.binding_pattern() {
            return Ok(binding);
        }
        self.restore(&cp);
        let low = self.additive()?;
        if self.eat_p("..=") {
            let high = self.additive()?;
            return Ok(Pattern::Range { low: Some(low), high: Some(high), inclusive: true });
        }
        if self.eat_p("..") {
            let high = if self.is_p("=>") || self.is_p(",") { None } else { Some(self.additive()?) };
            return Ok(Pattern::Range { low: Some(low), high, inclusive: false });
        }
        Ok(Pattern::Value(low))
    }

    /// A union member followed by a binding in parentheses, such as
    /// `Command.move(Position p)`. None when the pattern is not one.
    fn binding_pattern(&mut self) -> PResult<Option<Pattern>> {
        let start = self.span().start;
        let mut e = self.primary()?;
        loop {
            if self.is_p(".") {
                self.advance();
                let member = self.member_name()?;
                e = Expr { kind: ExprKind::Member(Box::new(e), member), span: self.since(start) };
            } else if self.is_p("(") {
                let cp = self.checkpoint();
                self.advance();
                let attempt = (|| -> PResult<(Type, Ident)> {
                    let ty = self.parse_type()?;
                    let name = self.ident()?;
                    self.expect_p(")")?;
                    Ok((ty, name))
                })();
                if let Ok((ty, name)) = attempt
                    && (self.is_p("=>") || self.is_p(","))
                {
                    return Ok(Some(Pattern::Binding { member: e, ty, name }));
                }
                self.restore(&cp);
                let arguments = self.arguments()?;
                e = Expr { kind: ExprKind::Call(Box::new(e), arguments), span: self.since(start) };
            } else {
                return Ok(None);
            }
        }
    }
}

/// Whether `{` after this expression starts a structure literal: after a
/// name, a member path or a call with comptime arguments.
fn is_type_like(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Name(_) => true,
        ExprKind::Member(inner, _) | ExprKind::Call(inner, _) => is_type_like(inner),
        _ => false,
    }
}

fn ends_in_pointer_or_slice(ty: &Type) -> bool {
    matches!(ty.suffixes.last(), Some(TypeSuffix::Pointer | TypeSuffix::Slice))
}

/// `fn R(P)` read as a named type with arguments: the arguments are the
/// parameter types.
fn split_function_type(ty: Type) -> Option<(Type, Vec<Type>, Vec<TypeSuffix>)> {
    match ty.base {
        TypeBase::Named { path, arguments: Some(arguments) } => {
            let parameters = arguments.into_iter().map(expr_to_type).collect::<Option<Vec<_>>>()?;
            let span = Span::new(ty.span.start, path.last().map_or(ty.span.end, |p| p.span.end));
            let returns = Type {
                qualifiers: ty.qualifiers,
                base: TypeBase::Named { path, arguments: None },
                suffixes: Vec::new(),
                span,
            };
            Some((returns, parameters, ty.suffixes))
        }
        _ => None,
    }
}

/// Reads an expression as a type, where the syntax is shared.
pub fn expr_to_type(e: Expr) -> Option<Type> {
    let span = e.span;
    match e.kind {
        ExprKind::Type(ty) => Some(*ty),
        ExprKind::Name(_) | ExprKind::Member(..) => {
            let path = name_path_of(&e)?;
            Some(Type {
                qualifiers: Vec::new(),
                base: TypeBase::Named { path, arguments: None },
                suffixes: Vec::new(),
                span,
            })
        }
        ExprKind::Call(callee, arguments) => {
            let path = name_path_of(&callee)?;
            Some(Type {
                qualifiers: Vec::new(),
                base: TypeBase::Named { path, arguments: Some(arguments) },
                suffixes: Vec::new(),
                span,
            })
        }
        ExprKind::PointerType(inner) => with_suffix(*inner, TypeSuffix::Pointer, span),
        ExprKind::SliceType(inner) => with_suffix(*inner, TypeSuffix::Slice, span),
        ExprKind::Index(inner, length) => with_suffix(*inner, TypeSuffix::Array(*length), span),
        ExprKind::Describe(_) => {
            Some(Type { qualifiers: Vec::new(), base: TypeBase::Description(Box::new(e)), suffixes: Vec::new(), span })
        }
        _ => None,
    }
}

fn with_suffix(inner: Expr, suffix: TypeSuffix, span: Span) -> Option<Type> {
    let mut ty = expr_to_type(inner)?;
    ty.suffixes.push(suffix);
    ty.span = span;
    Some(ty)
}

fn name_path_of(e: &Expr) -> Option<Vec<Ident>> {
    match &e.kind {
        ExprKind::Name(name) => Some(vec![Ident { name: name.clone(), span: e.span }]),
        ExprKind::Member(inner, member) => {
            let mut path = name_path_of(inner)?;
            path.push(member.clone());
            Some(path)
        }
        _ => None,
    }
}
