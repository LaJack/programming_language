//! Tokens.

use crate::source::Span;

/// Words reserved everywhere (see the grammar appendix).
pub const KEYWORDS: &[&str] = &[
    "as",
    "break",
    "builtin",
    "catch",
    "comptime",
    "continue",
    "critical",
    "defer",
    "else",
    "enum",
    "errdefer",
    "errors",
    "export",
    "extern",
    "fail",
    "fails",
    "false",
    "fn",
    "for",
    "if",
    "import",
    "in",
    "inout",
    "loop",
    "match",
    "mut",
    "never",
    "operator",
    "out",
    "private",
    "public",
    "return",
    "runtime",
    "shared",
    "struct",
    "true",
    "try",
    "type",
    "undefined",
    "union",
    "void",
    "volatile",
    "while",
];

/// Punctuation, longest first so that the lexer can match greedily.
pub const PUNCTUATION: &[&str] = &[
    "<<=", ">>=", "+%=", "-%=", "*%=", "...", "..=", "..", "=>", "==", "!=", "<=", ">=", "&&", "||", "<<", ">>", "+=",
    "-=", "*=", "/=", "%=", "&=", "|=", "^=", "+%", "-%", "*%", "(", ")", "{", "}", "[", "]", ";", ",", ".", ":", "=",
    "<", ">", "+", "-", "*", "/", "%", "&", "|", "^", "~", "!", "@",
];

/// One placeholder or text run of a formatted string.
#[derive(Clone, Debug, PartialEq)]
pub enum FormatPart {
    Text(String),
    /// The byte range of the placeholder's expression, and its options.
    Placeholder {
        expr: Span,
        options: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Ident(String),
    /// A reserved word, one of `KEYWORDS`.
    Kw(&'static str),
    /// Punctuation, one of `PUNCTUATION`.
    P(&'static str),
    /// An integer literal as written, separators included.
    Int(String),
    Float(String),
    /// A character literal's byte, escapes decoded.
    Char(u8),
    /// A string literal's bytes, escapes decoded.
    Str(Vec<u8>),
    CStr(Vec<u8>),
    FStr(Vec<FormatPart>),
    /// A lone `_`.
    Underscore,
    Eof,
}

#[derive(Clone, Debug)]
pub struct Token {
    pub tok: Tok,
    pub span: Span,
}

impl Tok {
    pub fn describe(&self) -> String {
        match self {
            Tok::Ident(name) => format!("`{name}`"),
            Tok::Kw(k) => format!("keyword `{k}`"),
            Tok::P(p) => format!("`{p}`"),
            Tok::Int(text) | Tok::Float(text) => format!("`{text}`"),
            Tok::Char(_) => "a character".into(),
            Tok::Str(_) | Tok::CStr(_) | Tok::FStr(_) => "a string".into(),
            Tok::Underscore => "`_`".into(),
            Tok::Eof => "the end of the file".into(),
        }
    }
}
