//! The lexer: source bytes to tokens, following the lexical rules of the
//! grammar appendix.

use crate::diag::Diagnostic;
use crate::source::Span;
use crate::token::{FormatPart, KEYWORDS, PUNCTUATION, Tok, Token};

/// Lexes `text[start..end]`. Spans are offsets into the whole `text`. The
/// result always ends with `Tok::Eof`.
pub fn lex(text: &str, start: usize, end: usize, diags: &mut Vec<Diagnostic>) -> Vec<Token> {
    let mut lexer = Lexer { bytes: text.as_bytes(), pos: start, end, diags, tokens: Vec::new() };
    lexer.run();
    lexer.tokens
}

struct Lexer<'a> {
    bytes: &'a [u8],
    pos: usize,
    end: usize,
    diags: &'a mut Vec<Diagnostic>,
    tokens: Vec<Token>,
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

impl<'a> Lexer<'a> {
    fn peek(&self, ahead: usize) -> u8 {
        let i = self.pos + ahead;
        if i < self.end { self.bytes[i] } else { 0 }
    }

    fn error(&mut self, start: usize, end: usize, message: impl Into<String>) {
        self.diags.push(Diagnostic::error(Span::new(start, end), message));
    }

    fn push(&mut self, tok: Tok, start: usize) {
        self.tokens.push(Token { tok, span: Span::new(start, self.pos) });
    }

    fn run(&mut self) {
        while self.pos < self.end {
            let b = self.peek(0);
            let start = self.pos;
            match b {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                b'/' if self.peek(1) == b'/' => self.skip_line(),
                b'/' if self.peek(1) == b'*' => self.block_comment(),
                b'c' if self.peek(1) == b'"' => {
                    self.pos += 1;
                    let bytes = self.string(start);
                    self.push(Tok::CStr(bytes), start);
                }
                b'f' if self.peek(1) == b'"' => self.format_string(),
                b'"' => {
                    let bytes = self.string(start);
                    self.push(Tok::Str(bytes), start);
                }
                b'\'' => self.character(),
                b'0'..=b'9' => self.number(),
                b'.' if self.peek(1).is_ascii_digit() => {
                    self.pos += 1;
                    while self.peek(0).is_ascii_digit() || self.peek(0) == b'_' {
                        self.pos += 1;
                    }
                    self.error(start, self.pos, "a digit is needed before the `.`");
                    self.push(Tok::Float(String::from_utf8_lossy(&self.bytes[start..self.pos]).into()), start);
                }
                _ if is_ident_start(b) => self.word(),
                _ if b >= 0x80 => {
                    while self.pos < self.end && self.bytes[self.pos] >= 0x80 {
                        self.pos += 1;
                    }
                    self.error(start, self.pos, "only ASCII is allowed outside comments and literals");
                }
                _ => self.punctuation(),
            }
        }
        let at = self.end;
        self.tokens.push(Token { tok: Tok::Eof, span: Span::new(at, at) });
    }

    fn skip_line(&mut self) {
        while self.pos < self.end && self.bytes[self.pos] != b'\n' {
            self.pos += 1;
        }
    }

    /// `/*` is not a comment. Report it, and skip to `*/` to recover.
    fn block_comment(&mut self) {
        let start = self.pos;
        self.pos += 2;
        while self.pos < self.end && !(self.peek(0) == b'*' && self.peek(1) == b'/') {
            self.pos += 1;
        }
        self.pos = (self.pos + 2).min(self.end);
        self.error(start, start + 2, "`/*` is not a comment: comments start with `//`");
    }

    fn word(&mut self) {
        let start = self.pos;
        while is_ident_char(self.peek(0)) {
            self.pos += 1;
        }
        let word = std::str::from_utf8(&self.bytes[start..self.pos]).unwrap();
        let tok = if word == "_" {
            Tok::Underscore
        } else if let Some(k) = KEYWORDS.iter().find(|&&k| k == word) {
            Tok::Kw(k)
        } else {
            Tok::Ident(word.to_string())
        };
        self.push(tok, start);
    }

    fn punctuation(&mut self) {
        let start = self.pos;
        for p in PUNCTUATION {
            let len = p.len();
            if self.pos + len <= self.end && &self.bytes[self.pos..self.pos + len] == p.as_bytes() {
                self.pos += len;
                self.push(Tok::P(p), start);
                return;
            }
        }
        self.pos += 1;
        let shown = self.bytes[start] as char;
        let message = match shown {
            '?' => "there is no `?:`: write `if (condition) a else b`".to_string(),
            '#' => {
                // The whole line is the preprocessor's.
                while self.pos < self.end && self.bytes[self.pos] != b'\n' {
                    self.pos += 1;
                }
                "there is no preprocessor: a module is named with `import`, and `comptime` replaces macros".to_string()
            }
            _ => format!("unexpected character `{shown}`"),
        };
        self.error(start, self.pos, message);
    }

    /// Digits of one base, with `_` only between two digits. Returns false
    /// after reporting a misplaced `_`.
    fn digits(&mut self, is_digit: fn(u8) -> bool, start: usize) -> bool {
        let mut ok = true;
        let mut previous_digit = false;
        loop {
            let b = self.peek(0);
            if is_digit(b) {
                previous_digit = true;
                self.pos += 1;
            } else if b == b'_' {
                if ok && (!previous_digit || !is_digit(self.peek(1))) {
                    self.error(start, self.pos + 1, "`_` goes between digits");
                    ok = false;
                }
                previous_digit = false;
                self.pos += 1;
            } else {
                return ok;
            }
        }
    }

    fn number(&mut self) {
        let start = self.pos;
        let mut float = false;
        let radix = match (self.peek(0), self.peek(1)) {
            (b'0', b'x' | b'X') => Some(16),
            (b'0', b'b' | b'B') => Some(2),
            _ => None,
        };
        if let Some(radix) = radix {
            self.pos += 2;
            let is_digit: fn(u8) -> bool =
                if radix == 16 { |b| b.is_ascii_hexdigit() } else { |b| b == b'0' || b == b'1' };
            if !is_digit(self.peek(0)) && self.peek(0) != b'_' {
                self.error(start, self.pos, "digits are needed after the prefix");
            }
            self.digits(is_digit, start);
        } else {
            let ok = self.digits(|b| b.is_ascii_digit(), start);
            let int_part = &self.bytes[start..self.pos];
            if ok && int_part.len() > 1 && int_part[0] == b'0' {
                self.error(start, self.pos, "no leading zero: there is no octal");
            }
            if self.peek(0) == b'.' && self.peek(1) != b'.' {
                self.pos += 1;
                if self.peek(0).is_ascii_digit() {
                    self.digits(|b| b.is_ascii_digit(), start);
                } else {
                    self.error(start, self.pos, "a digit is needed after the `.`");
                }
                float = true;
            }
            if matches!(self.peek(0), b'e' | b'E')
                && (self.peek(1).is_ascii_digit()
                    || (matches!(self.peek(1), b'+' | b'-') && self.peek(2).is_ascii_digit()))
            {
                self.pos += if self.peek(1).is_ascii_digit() { 1 } else { 2 };
                self.digits(|b| b.is_ascii_digit(), start);
                float = true;
            }
        }
        if is_ident_char(self.peek(0)) {
            while is_ident_char(self.peek(0)) {
                self.pos += 1;
            }
            self.error(start, self.pos, "a number cannot run into a name");
        }
        let text = String::from_utf8_lossy(&self.bytes[start..self.pos]).into_owned();
        self.push(if float { Tok::Float(text) } else { Tok::Int(text) }, start);
    }

    /// An escape after its backslash, shared by characters and strings.
    /// Returns the byte, or None after reporting an error.
    fn escape(&mut self, quote_start: usize) -> Option<u8> {
        let at = self.pos - 1;
        let b = self.peek(0);
        // A backslash can be the last thing in the file.
        self.pos = self.end.min(self.pos + 1);
        match b {
            b'n' => Some(b'\n'),
            b'r' => Some(b'\r'),
            b't' => Some(b'\t'),
            b'0' => Some(0),
            b'\\' => Some(b'\\'),
            b'\'' => Some(b'\''),
            b'"' => Some(b'"'),
            b'x' => {
                let (h, l) = (self.peek(0), self.peek(1));
                if h.is_ascii_hexdigit() && l.is_ascii_hexdigit() {
                    self.pos += 2;
                    let digits = std::str::from_utf8(&self.bytes[self.pos - 2..self.pos]).unwrap();
                    Some(u8::from_str_radix(digits, 16).unwrap())
                } else {
                    self.error(at, self.pos, "`\\x` takes two hexadecimal digits");
                    None
                }
            }
            _ => {
                let _ = quote_start;
                self.error(at, self.pos, "unknown escape");
                None
            }
        }
    }

    fn character(&mut self) {
        let start = self.pos;
        self.pos += 1;
        let value = match self.peek(0) {
            b'\\' => {
                self.pos += 1;
                self.escape(start)
            }
            b'\'' | b'\n' | 0 => {
                self.error(start, self.pos + 1, "a character literal holds one byte");
                None
            }
            b if b < 0x80 => {
                self.pos += 1;
                Some(b)
            }
            _ => {
                let from = self.pos;
                while self.pos < self.end && self.bytes[self.pos] >= 0x80 {
                    self.pos += 1;
                }
                let shown = String::from_utf8_lossy(&self.bytes[from..self.pos]).into_owned();
                let count = self.pos - from;
                self.error(start, self.pos, format!("'{shown}' takes {count} bytes in UTF-8: write \"{shown}\""));
                None
            }
        };
        if self.peek(0) == b'\'' {
            self.pos += 1;
        } else if value.is_some() {
            // Text in single quotes is read whole, up to its other quote.
            let rest = &self.bytes[self.pos..self.end];
            let word = rest.iter().take_while(|b| !matches!(b, b'\'' | b'\n' | b';' | b',' | b')')).count();
            if rest.get(word) == Some(&b'\'') {
                self.pos += word + 1;
                self.error(start, self.pos, "a character literal holds one byte: text is in double quotes");
            } else {
                self.error(start, self.pos, "a character literal holds one byte: missing `'`");
            }
        } else {
            while self.pos < self.end && !matches!(self.bytes[self.pos], b'\'' | b'\n') {
                self.pos += 1;
            }
            if self.peek(0) == b'\'' {
                self.pos += 1;
            }
        }
        self.push(Tok::Char(value.unwrap_or(0)), start);
    }

    /// `\u{...}`, after its backslash and `u`: appends the code point as UTF-8.
    fn unicode_escape(&mut self, out: &mut Vec<u8>) {
        let at = self.pos - 2;
        if self.peek(0) != b'{' {
            self.error(at, self.pos, "`\\u` takes a code point in braces, such as `\\u{1F600}`");
            return;
        }
        self.pos += 1;
        let from = self.pos;
        while self.peek(0).is_ascii_hexdigit() {
            self.pos += 1;
        }
        let digits = std::str::from_utf8(&self.bytes[from..self.pos]).unwrap().to_string();
        if self.peek(0) != b'}' || digits.is_empty() {
            self.error(at, self.pos, "`\\u` takes a code point in braces, such as `\\u{1F600}`");
            return;
        }
        self.pos += 1;
        match u32::from_str_radix(&digits, 16).ok().and_then(char::from_u32) {
            Some(c) => out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
            None => self.error(at, self.pos, "not a Unicode code point"),
        }
    }

    /// A string body from its opening quote, at `self.pos`. A line break ends
    /// the string with an error. When the next line seems to close it, the
    /// string runs on to its closing quote, so the error spans every line it
    /// took; otherwise the quote is missing on this line.
    fn string(&mut self, start: usize) -> Vec<u8> {
        self.pos += 1;
        let mut out = Vec::new();
        let mut broken = false;
        loop {
            if self.pos >= self.end {
                self.error(start, self.pos, "a string needs its closing `\"`");
                return out;
            }
            match self.bytes[self.pos] {
                b'"' => {
                    self.pos += 1;
                    if broken {
                        self.error(start, self.pos, "a string ends on its line");
                    }
                    return out;
                }
                b'\n' => {
                    let next = self.bytes[self.pos + 1..self.end].split(|b| *b == b'\n').next().unwrap_or_default();
                    if next.iter().filter(|b| **b == b'"').count().is_multiple_of(2) {
                        self.error(start, self.pos, "a string needs its closing `\"` on the same line");
                        return out;
                    }
                    broken = true;
                    self.pos += 1;
                }
                b'\\' if self.peek(1) == b'u' => {
                    self.pos += 2;
                    self.unicode_escape(&mut out);
                }
                b'\\' => {
                    self.pos += 1;
                    if let Some(b) = self.escape(start) {
                        out.push(b);
                    }
                }
                b => {
                    out.push(b);
                    self.pos += 1;
                }
            }
        }
    }

    /// `f"..."`: text runs, `{{` and `}}`, and placeholders
    /// `{expression[:options]}`, whose expressions the parser reads later.
    fn format_string(&mut self) {
        let start = self.pos;
        self.pos += 2;
        let mut unclosed = false;
        let mut parts = Vec::new();
        let mut text = Vec::new();
        loop {
            if self.pos >= self.end || self.bytes[self.pos] == b'\n' {
                // A placeholder that does not end took the closing quote.
                if !unclosed {
                    self.error(start, self.pos, "a string needs its closing `\"` on the same line");
                }
                break;
            }
            match self.bytes[self.pos] {
                b'"' => {
                    self.pos += 1;
                    break;
                }
                b'{' if self.peek(1) == b'{' => {
                    text.push(b'{');
                    self.pos += 2;
                }
                b'}' if self.peek(1) == b'}' => {
                    text.push(b'}');
                    self.pos += 2;
                }
                b'{' => {
                    if !text.is_empty() {
                        parts.push(FormatPart::Text(String::from_utf8_lossy(&text).into_owned()));
                        text.clear();
                    }
                    match self.placeholder() {
                        Some(part) => parts.push(part),
                        None => unclosed = true,
                    }
                }
                b'}' => {
                    self.error(self.pos, self.pos + 1, "a lone `}` in a formatted string is written `}}`");
                    self.pos += 1;
                }
                b'\\' if self.peek(1) == b'u' => {
                    self.pos += 2;
                    self.unicode_escape(&mut text);
                }
                b'\\' => {
                    self.pos += 1;
                    if let Some(b) = self.escape(start) {
                        text.push(b);
                    }
                }
                b => {
                    text.push(b);
                    self.pos += 1;
                }
            }
        }
        if !text.is_empty() {
            parts.push(FormatPart::Text(String::from_utf8_lossy(&text).into_owned()));
        }
        self.push(Tok::FStr(parts), start);
    }

    /// A placeholder from its `{`: finds the matching `}`, skipping nested
    /// brackets and strings, and splits off `:options`.
    fn placeholder(&mut self) -> Option<FormatPart> {
        let open = self.pos;
        self.pos += 1;
        let expr_start = self.pos;
        let mut depth = 0usize;
        let mut colon = None;
        loop {
            if self.pos >= self.end || self.bytes[self.pos] == b'\n' {
                self.error(open, self.pos, "a placeholder needs its closing `}`; a brace in the text is written `{{`");
                return None;
            }
            match self.bytes[self.pos] {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' => depth = depth.saturating_sub(1),
                b'}' if depth == 0 => break,
                b'}' => depth -= 1,
                b':' if depth == 0 && colon.is_none() => colon = Some(self.pos),
                b'"' | b'\'' => {
                    let quote = self.bytes[self.pos];
                    self.pos += 1;
                    while self.pos < self.end && !matches!(self.bytes[self.pos], b'\n') {
                        if self.bytes[self.pos] == b'\\' {
                            self.pos += 1;
                        } else if self.bytes[self.pos] == quote {
                            break;
                        }
                        self.pos += 1;
                    }
                    // Unclosed: the line break is for the loop to see.
                    if self.pos < self.end && self.bytes[self.pos] == b'\n' {
                        continue;
                    }
                }
                _ => {}
            }
            self.pos += 1;
        }
        let close = self.pos;
        self.pos += 1;
        let expr_end = colon.unwrap_or(close);
        if expr_end == expr_start {
            self.error(open, self.pos, "a placeholder holds an expression");
            return None;
        }
        let options = colon.map(|c| String::from_utf8_lossy(&self.bytes[c + 1..close]).into_owned());
        Some(FormatPart::Placeholder { expr: Span::new(expr_start, expr_end), options })
    }
}
