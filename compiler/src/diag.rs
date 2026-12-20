//! Diagnostics.

use crate::source::{Source, Span};

#[derive(Clone, Debug)]
pub struct Diagnostic {
    pub span: Span,
    pub message: String,
    /// A name that nothing declares. Examples leave names undeclared on
    /// purpose, so the example runner counts these apart.
    pub undeclared: bool,
}

impl Diagnostic {
    pub fn error(span: Span, message: impl Into<String>) -> Diagnostic {
        Diagnostic { span, message: message.into(), undeclared: false }
    }

    pub fn undeclared(span: Span, message: impl Into<String>) -> Diagnostic {
        Diagnostic { span, message: message.into(), undeclared: true }
    }

    /// `file:line:column: error: message`, then the source line and a caret.
    pub fn render(&self, source: &Source) -> String {
        let line = source.line_of(self.span.start);
        let column = source.column_of(self.span.start);
        let text = source.line_text(line);
        let width = (self.span.end.min(source.line_start(line) + text.len())).saturating_sub(self.span.start).max(1);
        // Tabs stay tabs, so that the caret is under its text.
        let before: String = text[..column - 1].chars().map(|c| if c == '\t' { '\t' } else { ' ' }).collect();
        format!(
            "{}:{}:{}: error: {}\n  {}\n  {}{}",
            source.name,
            line,
            column,
            self.message,
            text,
            before,
            "^".repeat(width)
        )
    }
}
