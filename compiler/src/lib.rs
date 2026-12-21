//! `jackc`, the first Jack compiler: a bootstrap written in Rust.
//!
//! The plan is in `documentation/compiler_plan.md`; the language is specified
//! in `documentation/language_references.adoc`.

pub mod ast;
pub mod build;
pub mod diag;
pub mod examples;
pub mod json;
pub mod lexer;
pub mod lsp;
pub mod parser;
pub mod project;
pub mod sema;
pub mod source;
pub mod stack;
pub mod token;

/// The last milestone of `documentation/compiler_plan.md` that is complete.
pub const MILESTONE: u32 = 7;
