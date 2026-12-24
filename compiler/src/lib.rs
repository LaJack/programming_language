//! `jackc`, the first Jack compiler: a bootstrap written in Rust.
//!
//! The plan is in `documentation/compiler_plan.md`; the language is specified
//! in `documentation/language_references.adoc`.

pub mod ast;
pub mod build;
pub mod completion;
pub mod diag;
pub mod elf;
pub mod examples;
pub mod json;
pub mod lexer;
pub mod link;
pub mod lsp;
pub mod names;
pub mod parser;
pub mod project;
pub mod rename;
pub mod sema;
pub mod signature;
pub mod source;
pub mod stack;
pub mod token;

/// The last milestone of `documentation/compiler_plan.md` that is complete.
pub const MILESTONE: u32 = 7;

/// The stack of the compiler: specializations that call one another nest
/// as deep as the program makes them. Only what is used takes memory.
pub const STACK: usize = 256 << 20;

/// Runs a part of the compiler with this stack.
pub fn with_stack<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|scope| {
        let thread = std::thread::Builder::new().stack_size(STACK).spawn_scoped(scope, f).expect("a thread starts");
        thread.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}
