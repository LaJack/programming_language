//! Semantic analysis: names, modules and types (milestone 2), layout and
//! reflection (milestone 3).
//!
//! The checker is error-tolerant: a name nothing declares, or a part of the
//! standard library not modeled yet, has the type `Ty::Unknown`, which
//! accepts everything. So an example that leaves `Position` undeclared still
//! gets its other lines checked.

mod bytes;
pub mod cgen;
mod complete;
mod comptime_vars;
mod coverage;
mod decl;
mod declared;
pub mod eval;
mod expr;
pub mod failures;
pub mod flow;
mod formats;
mod hints;
mod index;
mod layout;
mod literals;
mod mutability;
mod operators;
mod options;
mod overload;
mod program;
mod provided;
mod reflect;
mod resolve;
mod signature;
pub mod soft;
mod stmt;
pub mod text;
pub mod ty;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::ast::{self, Decl, DeclKind, Expr, ExprKind, Module, Stmt, StmtKind};
use crate::diag::Diagnostic;
use crate::names::Names;
use crate::parser::{Mode, parse};
use crate::source::{Source, Span};
pub use complete::{CALLED, HERE};
pub use resolve::int_value;
use ty::{Const, Ty, TypeId};

/// One module of a program: its name (`drivers.uart`), its syntax tree,
/// and whether it is a snippet (see "How to read this reference").
pub struct ModuleInput {
    pub name: String,
    pub ast: Module,
    pub snippet: bool,
}

const PRELUDE: &str = include_str!("../../std/prelude.jack");

/// The standard library written in Jack: the prelude, module 0, then its
/// modules.
const STD_MODULES: &[(&str, &str)] = &[
    ("std.prelude", PRELUDE),
    ("std.layout", include_str!("../../std/layout.jack")),
    ("std.types", include_str!("../../std/types.jack")),
    ("std.math", include_str!("../../std/math.jack")),
    ("std.atomic", include_str!("../../std/atomic.jack")),
    ("std.collections", include_str!("../../std/collections.jack")),
    ("std.c", include_str!("../../std/c.jack")),
];

/// What only programs for a Cortex-A72 have: its startup, and the output
/// through a debugger.
const A72_MODULES: &[(&str, &str)] = &[
    ("std.startup", include_str!("../../std/startup_a72.jack")),
    ("std.io.semihosting", include_str!("../../std/semihosting_aarch64.jack")),
];

/// Whether a text is a file of the standard library.
pub fn is_library(text: &str) -> bool {
    STD_MODULES.iter().chain(A72_MODULES).any(|(_, t)| *t == text)
}

/// The root: `main`, or the first module of the program.
fn root_of(all: &[ModuleInput]) -> usize {
    let first = all.iter().position(|m| !m.name.starts_with("std.")).unwrap_or(all.len() - 1);
    all.iter().position(|m| m.name == "main").unwrap_or(first)
}

/// Program hooks: declared by the root module only.
const HOOKS: &[&str] = &["panic_handler", "early_init", "memory", "vectors", "stdout_write"];

/// The value of a declaration's initializer, when it is known at compile
/// time: the example runner compares it with the comment that states it.
pub struct Evaluated {
    pub span: Span,
    pub value: Const,
}

/// One file of a build: its module name and its text.
pub struct SourceFile {
    pub name: String,
    pub path: String,
    pub text: String,
}

/// What a build gives: the C, unless errors were reported, and the
/// errors with their file and line.
pub struct BuildOutput {
    pub c: Option<String>,
    pub linker_script: Option<String>,
    pub errors: Vec<String>,
    /// The same errors, for an editor.
    pub located: Vec<Located>,
    /// What its names refer to, when it is only checked, and can be read.
    pub names: Option<Names>,
    /// For the stack analysis: what the program declares, and the functions
    /// whose stack size its assertions read, by C name.
    pub stack_facts: cgen::StackFacts,
    pub measured: Vec<String>,
}

/// Builds a program for a target, in a way: checks it, then generates C. The files
/// are concatenated, so that spans are unique; each error names its file.
/// `stack_sizes` is empty until the code exists; a second build with them
/// checks the assertions on `@f.stack_size`. Without `generate`, the program
/// is only checked.
pub fn build_program(
    files: &[SourceFile],
    setup: &ty::Setup,
    stack_sizes: &HashMap<String, u64>,
    generate: bool,
) -> BuildOutput {
    let platform = cgen::Platform::of(setup.target);
    ty::set_target(setup.target);
    ty::set_build(setup.build.clone());
    // The standard library comes first, and its files are read like the
    // program's.
    let target_modules = if platform == cgen::Platform::BareMetal { A72_MODULES } else { &[] };
    let files: Vec<(&str, String, &str)> = STD_MODULES
        .iter()
        .chain(target_modules)
        .map(|(name, text)| (*name, library_path(name), *text))
        .chain(files.iter().map(|f| (f.name.as_str(), f.path.clone(), f.text.as_str())))
        .collect();
    let mut text = String::new();
    let mut ranges = Vec::new();
    for (_, _, file) in &files {
        let start = text.len();
        text.push_str(file);
        text.push('\n');
        ranges.push((start, text.len()));
    }
    let mut diags = Vec::new();
    let mut modules = Vec::new();
    for ((name, _, _), (start, end)) in files.iter().zip(&ranges) {
        // Without the line break added, so that its end is in the file.
        let ast = parse(&text, *start, *end - 1, Mode::Module, &mut diags);
        modules.push(ModuleInput { name: name.to_string(), ast, snippet: false });
    }
    let mut c = None;
    let mut linker_script = None;
    let mut stack_facts = cgen::StackFacts::default();
    let mut measured = Vec::new();
    let mut names = None;
    // What can be written somewhere is asked while the rest is not written yet.
    let completing = !generate && [HERE, CALLED].iter().any(|mark| text.contains(mark));
    if diags.is_empty() || completing {
        let root = root_of(&modules);
        let mut checker = Checker::new(modules, root, &mut diags);
        checker.source_text = text.clone().into();
        checker.module_starts = ranges.iter().map(|r| r.0).collect();
        checker.stack_sizes = stack_sizes.clone();
        checker.index.on = !generate;
        checker.completing.on = completing;
        checker.index.starts = checker.module_starts.clone();
        checker.collect();
        checker.check_all();
        if !checker.items[root].contains_key("main") {
            let start = ranges[root].0;
            checker.error(Span { start, end: start }, "the root module declares no main: add `never main() { ... }`");
        }
        if !generate {
            let files: Vec<_> = files.iter().zip(&ranges).map(|(f, r)| (f.1.clone(), f.2, r.0)).collect();
            names = Some(checker.names(&files));
        }
        measured = checker.measured.iter().map(|(id, _)| checker.plain_c_name(*id)).collect();
        if generate
            && checker.diags.is_empty()
            && let Some((code, script)) = checker.generate(platform)
        {
            c = Some(code);
            linker_script = script;
            stack_facts = std::mem::take(&mut checker.stack_facts);
        }
    }
    ty::set_target(ty::REFERENCE);
    ty::set_build(ty::Build::reference());
    // In the order of the files, one per place.
    diags.sort_by_key(|d| d.span.start);
    diags.dedup_by(|b, a| a.span == b.span && a.message == b.message);
    let mut sources: Vec<Option<Source>> = files.iter().map(|_| None).collect();
    let mut located = Vec::new();
    let errors = diags
        .iter()
        .map(|d| {
            let index = ranges.iter().rposition(|(start, _)| *start <= d.span.start).unwrap_or(0);
            let (start, _) = ranges[index];
            let source =
                sources[index].get_or_insert_with(|| Source::new(files[index].1.clone(), files[index].2.to_string()));
            let local = |at: usize| at.saturating_sub(start).min(source.text.len());
            let span = Span::new(local(d.span.start), local(d.span.end));
            let diag = Diagnostic::error(span, d.message.clone());
            located.push(Located::new(source, &diag));
            diag.render(source)
        })
        .collect();
    BuildOutput { c, linker_script, errors, located, names, stack_facts, measured }
}

/// An error with its place as editors count: lines and UTF-16 units from 0.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Located {
    pub path: String,
    pub start: (usize, usize),
    pub end: (usize, usize),
    pub message: String,
}

impl Located {
    pub fn new(source: &Source, diag: &Diagnostic) -> Located {
        Located {
            path: source.name.clone(),
            start: source.position(diag.span.start),
            end: source.position(diag.span.end.max(diag.span.start)),
            message: diag.message.clone(),
        }
    }

    /// An error about a whole file, shown at its start.
    pub fn start(path: &std::path::Path, message: String) -> Located {
        Located { path: path.display().to_string(), start: (0, 0), end: (0, 1), message }
    }
}

/// The errors of a program, checked for a target.
pub fn located_errors(files: &[SourceFile], setup: &ty::Setup) -> Vec<Located> {
    examine(files, setup).0
}

/// The same, with what its names refer to: none when a file cannot be read.
pub fn examine(files: &[SourceFile], setup: &ty::Setup) -> (Vec<Located>, Option<Names>) {
    let output = build_program(files, setup, &HashMap::new(), false);
    (output.located, output.names)
}

/// Checks a program. The root module is `main` when there is one, the first
/// module otherwise.
pub fn check_program(modules: Vec<ModuleInput>, diags: &mut Vec<Diagnostic>) -> Vec<Evaluated> {
    check_example(modules, None, diags).0
}

/// The same, with what its names refer to, when the modules are parts of one
/// file.
pub fn check_example(
    modules: Vec<ModuleInput>,
    source: Option<&Source>,
    diags: &mut Vec<Diagnostic>,
) -> (Vec<Evaluated>, Names) {
    ty::set_target(ty::REFERENCE);
    ty::set_build(ty::Build::reference());
    let mut all = Vec::new();
    for (name, text) in STD_MODULES {
        let ast = parse(text, 0, text.len(), Mode::Module, diags);
        all.push(ModuleInput { name: name.to_string(), ast, snippet: false });
    }
    all.extend(modules);
    let root = root_of(&all);
    let mut checker = Checker::new(all, root, diags);
    // Each module of the library is a text of its own; a module of the example
    // starts with its first declaration.
    checker.index.on = source.is_some();
    checker.completing.on = source.is_some_and(|s| [HERE, CALLED].iter().any(|mark| s.text.contains(mark)));
    let start = |(i, m): (usize, &ModuleInput)| match m.ast.items.first() {
        Some(item) if i >= STD_MODULES.len() => item.span.start,
        _ => 0,
    };
    checker.index.starts = checker.modules.iter().enumerate().map(start).collect();
    checker.collect();
    checker.check_all();
    let mut names = Names::default();
    if let Some(source) = source {
        let library = STD_MODULES.iter().map(|(name, text)| (library_path(name), *text, 0));
        let own = (STD_MODULES.len()..checker.modules.len()).map(|_| (source.name.clone(), &*source.text, 0));
        names = checker.names(&library.chain(own).collect::<Vec<_>>());
    }
    (checker.evaluated, names)
}

/// The name of a file of the standard library, which is in the compiler.
fn library_path(module: &str) -> String {
    format!("{}.jack", module.replace('.', "/"))
}

/// A module that an import names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModRef {
    /// One of the program's modules.
    Known(usize),
    /// `std` itself: its modules written in Jack are known.
    Std,
    /// `std.c`: C's types on the target.
    StdC,
    /// `std`, or a module the example leaves out: its names are unknown.
    Unknown,
}

pub type DeclId = usize;

/// A declaration, wherever it is: at module level or in a type's body.
pub struct DeclEntry {
    pub module: usize,
    pub decl: Decl,
    /// The type whose body declares it.
    pub owner: Option<DeclId>,
    /// For a snippet, the body that is read as a function.
    pub snippet_body: bool,
    /// The `comptime` blocks of a type or of a module it is in, outermost
    /// first.
    pub layers: Rc<[Layer]>,
    /// How many functions declared before it share its name.
    pub twin: usize,
}

/// A `comptime` block around a function.
#[derive(Clone)]
pub enum Layer {
    /// One round of a `comptime for`: its element is `source[at]`.
    For {
        of: Rc<ast::For>,
        at: usize,
    },
    /// In a type's body, a condition can depend on the comptime parameters:
    /// it is evaluated for each specialization.
    If {
        condition: Rc<Expr>,
        taken: bool,
    },
    Arm {
        of: Rc<ast::Match>,
        at: usize,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    Decl(DeclId),
    Module(ModRef),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypeKind {
    Struct,
    Union,
    Enum,
    Errors,
    /// `extern struct Name;`
    Opaque,
}

/// A member of a named type: a field, a union member, an enum member or an
/// error. Reserved fields have no name.
#[derive(Clone, Debug)]
pub struct MemberInfo {
    pub name: Option<String>,
    pub ty: Ty,
    pub private: bool,
}

/// One named type, or one specialization of a generic one.
pub struct TypeInfo {
    pub name: String,
    pub kind: TypeKind,
    pub decl: Option<DeclId>,
    pub module: usize,
    /// The comptime arguments, by parameter name.
    pub args: Vec<(String, Const)>,
    /// Filled lazily, so that types can refer to each other.
    pub members: Option<Vec<MemberInfo>>,
    pub backing: Option<Ty>,
    /// The declaration leaves members out with `...`: a name it does not
    /// show may exist.
    pub elided: bool,
}

/// What a name means in a function body.
#[derive(Clone, Debug)]
pub enum Binding {
    Local {
        ty: Ty,
        mutable: bool,
        value: Option<Const>,
        span: Span,
        /// `align(N)` on the declaration.
        align: Option<u64>,
        kind: LocalKind,
    },
    /// A comptime type parameter: a type inside the code.
    TypeParam(Ty),
    /// A comptime value parameter, with its value when specialized.
    ConstParam(Ty, Const),
}

/// What declares a local, for the rules on assigning it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum LocalKind {
    #[default]
    Local,
    Param,
    LoopVar,
    /// A `match` or `catch` binding.
    Binding,
}

/// A value a function is called on, kept for the call to check the
/// receiver's mode.
#[derive(Clone, Debug)]
pub struct Receiver {
    /// The receiver as written, for messages.
    pub name: String,
    /// Whether it can be written; None when not known.
    pub writable: Option<bool>,
    /// A comptime value, placed in read-only memory.
    pub comptime: bool,
    /// Already a pointer: it is passed as is.
    pub pointer: bool,
    /// A tracked local, for definite assignment.
    pub tracked: Option<Span>,
    /// Why its address cannot be taken, if it cannot.
    pub no_address: Option<String>,
}

/// The context a piece of code is checked in.
#[derive(Clone, Default)]
pub struct Ctx {
    pub module: usize,
    /// Innermost last.
    pub scopes: Vec<HashMap<String, Binding>>,
    /// The type whose body the code is in, as a declaration and as the
    /// current specialization.
    pub owner: Option<(DeclId, TypeId)>,
    pub returns: Option<Ty>,
    /// Names declared in blocks that have ended, for a precise error.
    pub ended: Vec<(String, Span)>,
    /// The function whose body this is, and what it says about failing.
    pub function: Option<String>,
    pub fails: failures::Fails,
    /// What makes the current code run other than once.
    pub order: Vec<comptime_vars::Point>,
}

pub struct Checker<'d> {
    pub modules: Vec<ModuleInput>,
    pub root: usize,
    pub diags: &'d mut Vec<Diagnostic>,
    pub decls: Vec<DeclEntry>,
    /// Per module: its top-level names.
    pub items: Vec<HashMap<String, Item>>,
    /// Per type declaration: the declarations of its body, by name.
    /// Several functions can share one.
    pub namespaces: HashMap<DeclId, HashMap<String, Vec<DeclId>>>,
    /// The functions of a module that share a name, by the first of them.
    pub overloads: HashMap<DeclId, Vec<DeclId>>,
    /// Those a type's body declares on another type, by name.
    pub foreign: HashMap<String, Vec<DeclId>>,
    /// Every name that several functions share, or that a type declares
    /// where the language has one: a call of another needs no choice.
    pub shared_names: HashSet<String>,
    /// Those that a call could confuse with another: an error says so.
    pub clashing: HashSet<DeclId>,
    /// What the calls inside the one being checked call, by callee.
    choices: HashMap<(Span, usize), expr::Val>,
    /// The types that the parts of the expression being checked have on their
    /// own (see `Checker::own_type`).
    own_types: HashMap<Span, Ty>,
    /// The depth of expressions being checked, and of checks that do not report.
    choosing: u32,
    quiet: u32,
    /// What the `comptime for` around a function gives its body.
    pub loop_scopes: HashMap<(DeclId, Option<TypeId>), HashMap<String, Binding>>,
    pub types: Vec<TypeInfo>,
    pub type_names: Vec<String>,
    pub instances: HashMap<(DeclId, Vec<Const>), TypeId>,
    /// The enums the compiler creates for the tags of plain unions.
    pub tags: HashMap<TypeId, TypeId>,
    pub global_types: HashMap<DeclId, Option<Ty>>,
    pub ctx: Ctx,
    /// Whether some module uses `std.io.stdout`, and where first.
    pub stdout_use: Option<(usize, Span)>,
    /// Per named type: its layout, once computed; None while it is.
    pub layouts: HashMap<TypeId, Option<Rc<layout::TypeLayout>>>,
    /// What is wrong in the layout of a specialization, for its uses.
    pub layout_errors: HashMap<TypeId, Vec<String>>,
    /// The specializations of types that the program names, and where.
    pub uses_of_types: Vec<(TypeId, Span)>,
    pub evaluated: Vec<Evaluated>,
    /// The conversions that built-in types declare, by type and name.
    pub conversions_of: HashMap<(Ty, &'static str), Option<declared::Conversions>>,
    /// Whether the program names a floating-point format that the processor
    /// does not have.
    pub lacks_a_format: bool,
    /// The number literals that types take, by type and text.
    pub literals: HashMap<(TypeId, String), literals::LiteralValue>,
    /// Whether the checker is in an assertion's condition, where
    /// `@f.stack_size` may be read.
    pub in_assertion: bool,
    /// The functions being evaluated at compile time, innermost last.
    pub frames: Vec<eval::Frame>,
    /// Calls and loop iterations of the current evaluation.
    pub steps: u64,
    /// How many results of calls the evaluations have named.
    pub held: u64,
    pub global_values: HashMap<DeclId, eval::GlobalValue>,
    /// Inside a branch whose comptime condition is not known: both branches
    /// are checked, and a comptime panic is not reported.
    pub speculative: u32,
    /// Checking a module's top-level statements, where an assertion is a
    /// compile-time context.
    pub module_level: bool,
    /// The specializations checked, with the errors found in each.
    #[allow(clippy::type_complexity)]
    pub specializations: HashMap<(DeclId, Option<TypeId>, Vec<(String, Const)>), Vec<String>>,
    /// How many are being checked, one inside the other.
    pub specializing: u32,
    pub generic_errors: HashMap<DeclId, std::collections::HashSet<(Span, String)>>,
    /// Definite assignment and reachability in the current body.
    pub flow: flow::Flow,
    pub tracked: HashMap<Span, flow::Tracked>,
    pub loops: Vec<flow::LoopFlow>,
    /// The body leaves code out with `...`: it may return anywhere.
    pub function_elided: bool,
    /// Above 0 while checking an expression that is written or whose
    /// address is taken, not read.
    pub no_read: u32,
    /// Calls that can fail, not handled yet.
    pub failures: Vec<failures::Failure>,
    /// The errors each `catch` binding holds, by its declaration.
    pub caught: HashMap<Span, failures::Errs>,
    /// Above 0 inside a deferred statement, which cannot fail.
    pub in_defer: u32,
    pub receiver: Option<Receiver>,
    /// The member being checked is called: it is a function, not a field.
    pub calling: bool,
    /// What an immutable local that holds functions can be, by declaration: an
    /// element of a comptime table, for each specialization checked.
    pub known_functions: HashMap<Span, Vec<Const>>,
    /// The formatted string checked next is where one may be.
    pub formatting: bool,
    /// The functions and type names whose types are being resolved.
    pub resolving: Vec<DeclId>,
    /// The conditions of the branches being checked, outermost first.
    pub path: Vec<String>,
    /// For a build: the text of every module, one after the other, and
    /// where each starts (the prelude is module 0, at 0).
    pub source_text: Rc<str>,
    pub module_starts: Vec<usize>,
    /// What each function does, for the whole-program analyses; None while
    /// it is computed.
    summaries: HashMap<cgen::FnKey, Option<Rc<program::Summary>>>,
    /// Functions whose address is passed to C.
    held_by_c: Vec<DeclId>,
    /// Functions whose stack size an assertion reads, and where.
    pub measured: Vec<(DeclId, Span)>,
    /// Loops in the bodies of types over a list that is not known yet.
    late: Vec<(DeclId, Stmt, Vec<Layer>)>,
    /// Their sizes, by C name, once the code is generated.
    pub stack_sizes: HashMap<String, u64>,
    pub stack_facts: cgen::StackFacts,
    /// What each name refers to, for an editor.
    index: index::Index,
    /// What can be written at a place, for an editor.
    completing: complete::Completing,
}

/// What waits, at module level, for a condition or a list to be known.
type Waiting = Vec<(usize, Stmt, Vec<Layer>)>;

/// Whether a `comptime for` declares functions, in a snippet: otherwise, it
/// is a statement.
pub fn declares_functions(f: &ast::For) -> bool {
    f.body.items.iter().any(|i| matches!(&i.kind, StmtKind::Decl(d) if matches!(d.kind, DeclKind::Function { .. })))
}

impl<'d> Checker<'d> {
    fn new(modules: Vec<ModuleInput>, root: usize, diags: &'d mut Vec<Diagnostic>) -> Self {
        let count = modules.len();
        Checker {
            modules,
            root,
            diags,
            decls: Vec::new(),
            items: vec![HashMap::new(); count],
            namespaces: HashMap::new(),
            overloads: HashMap::new(),
            foreign: HashMap::new(),
            shared_names: HashSet::new(),
            clashing: HashSet::new(),
            choices: HashMap::new(),
            own_types: HashMap::new(),
            choosing: 0,
            quiet: 0,
            loop_scopes: HashMap::new(),
            types: Vec::new(),
            type_names: Vec::new(),
            instances: HashMap::new(),
            tags: HashMap::new(),
            global_types: HashMap::new(),
            ctx: Ctx::default(),
            stdout_use: None,
            layouts: HashMap::new(),
            layout_errors: HashMap::new(),
            uses_of_types: Vec::new(),
            evaluated: Vec::new(),
            conversions_of: HashMap::new(),
            lacks_a_format: false,
            literals: HashMap::new(),
            in_assertion: false,
            frames: Vec::new(),
            steps: 0,
            held: 0,
            global_values: HashMap::new(),
            speculative: 0,
            module_level: false,
            specializations: HashMap::new(),
            specializing: 0,
            generic_errors: HashMap::new(),
            flow: flow::Flow::default(),
            tracked: HashMap::new(),
            loops: Vec::new(),
            function_elided: false,
            no_read: 0,
            failures: Vec::new(),
            caught: HashMap::new(),
            in_defer: 0,
            receiver: None,
            calling: false,
            known_functions: HashMap::new(),
            formatting: false,
            resolving: Vec::new(),
            path: Vec::new(),
            source_text: "".into(),
            module_starts: Vec::new(),
            summaries: HashMap::new(),
            held_by_c: Vec::new(),
            measured: Vec::new(),
            late: Vec::new(),
            stack_sizes: HashMap::new(),
            stack_facts: cgen::StackFacts::default(),
            index: index::Index::default(),
            completing: complete::Completing::default(),
        }
    }

    /// Reports an error, once: a type resolved twice reports it once.
    pub fn error(&mut self, span: Span, message: impl Into<String>) {
        let message = message.into();
        if !self.diags.iter().any(|d| d.span == span && d.message == message) {
            self.diags.push(Diagnostic::error(span, message));
        }
    }

    pub fn undeclared(&mut self, span: Span, name: &str, hint: &str) {
        let message = format!("`{name}` is not declared{hint}");
        if !self.diags.iter().any(|d| d.span == span && d.message == message) {
            self.diags.push(Diagnostic::undeclared(span, message));
        }
    }

    pub fn show(&self, ty: &Ty) -> String {
        ty::TypeNames { names: &self.type_names }.show(ty)
    }

    pub fn module_name(&self, module: usize) -> &str {
        &self.modules[module].name
    }

    // ----------------------------------------------------------- collection

    /// Collects every module's top-level names, and every type's body. A
    /// `comptime if` or `comptime match` declares what its taken branch
    /// does: its condition can use the names that do not depend on it.
    fn collect(&mut self) {
        let mut waiting = Vec::new();
        for module in 0..self.modules.len() {
            let items = std::mem::take(&mut self.modules[module].ast.items);
            let snippet = self.modules[module].snippet;
            self.collect_items(module, &items, snippet, &[], &mut waiting);
            self.modules[module].ast.items = items;
        }
        // One can wait for a name that another declares.
        let mut progress = true;
        while progress {
            progress = false;
            for (module, item, layers) in std::mem::take(&mut waiting) {
                if let StmtKind::For(f) = &item.kind {
                    match self.rounds(module, &layers, &f.source) {
                        Some(count) => {
                            progress = true;
                            let of = Rc::new((**f).clone());
                            for at in 0..count {
                                let layers = [&layers[..], &[Layer::For { of: of.clone(), at }]].concat();
                                self.collect_items(module, &f.body.items, false, &layers, &mut waiting);
                            }
                        }
                        None => waiting.push((module, item, layers)),
                    }
                    continue;
                }
                match self.taken_branch(module, &layers, &item) {
                    Some(taken) => {
                        progress = true;
                        self.collect_items(module, taken, false, &layers, &mut waiting);
                    }
                    None => waiting.push((module, item, layers)),
                }
            }
        }
        for (module, item, layers) in waiting {
            self.report_undecided(module, &layers, &item);
            // For fewer errors about the names it declares.
            if let StmtKind::ComptimeIf { then, .. } = &item.kind {
                self.collect_items(module, &then.items, false, &layers, &mut Vec::new());
            }
        }
        // The body of a type can go over a list that a module declares.
        for (owner, item, layers) in std::mem::take(&mut self.late) {
            let StmtKind::For(f) = &item.kind else { continue };
            let module = self.decls[owner].module;
            match self.rounds(module, &layers, &f.source) {
                Some(count) => self.collect_rounds(owner, f, count, &layers),
                None => self.report_undecided(module, &layers, &item),
            }
        }
    }

    /// How many elements the list of a `comptime for` has.
    fn rounds(&mut self, module: usize, layers: &[Layer], source: &Expr) -> Option<usize> {
        if let ExprKind::ArrayLiteral(items) = &source.kind {
            return Some(items.len());
        }
        let errors = self.diags.len();
        let ctx = self.with_layers(Ctx { module, ..Ctx::default() }, layers);
        let list = self.in_ctx(ctx, |c| c.comptime_eval(source, None, ""));
        self.diags.truncate(errors);
        self.forget_evaluations();
        match list {
            Const::List(items) => Some(items.len()),
            _ => None,
        }
    }

    fn collect_items(&mut self, module: usize, items: &[Stmt], snippet: bool, layers: &[Layer], waiting: &mut Waiting) {
        for item in items {
            match &item.kind {
                StmtKind::Decl(decl) => {
                    let hoisted =
                        !snippet || !matches!(decl.kind, DeclKind::Var { .. }) || decl.qualifiers.external.is_some();
                    if hoisted {
                        self.declare(module, decl, layers);
                    }
                }
                // An `else`.
                StmtKind::Block(block) if !snippet => {
                    self.collect_items(module, &block.items, snippet, layers, waiting)
                }
                StmtKind::ComptimeIf { .. } if !snippet => waiting.push((module, item.clone(), layers.to_vec())),
                StmtKind::Match(m) if m.comptime && !snippet => waiting.push((module, item.clone(), layers.to_vec())),
                // In a snippet, one that declares functions is no loop.
                StmtKind::For(f) if f.comptime && (!snippet || declares_functions(f)) => {
                    waiting.push((module, item.clone(), layers.to_vec()))
                }
                _ => {}
            }
        }
    }

    /// The declarations of the branch that a module's `comptime if` or
    /// `comptime match` takes; None when its condition is not known yet.
    fn taken_branch<'a>(&mut self, module: usize, layers: &[Layer], item: &'a Stmt) -> Option<&'a [Stmt]> {
        let errors = self.diags.len();
        let ctx = self.with_layers(Ctx { module, ..Ctx::default() }, layers);
        let taken = self.in_ctx(ctx, |c| match &item.kind {
            StmtKind::ComptimeIf { condition, then, otherwise } => {
                match c.comptime_eval(condition, Some(&Ty::Bool), "") {
                    Const::Bool(true) => Some(&then.items[..]),
                    Const::Bool(false) => Some(otherwise.as_deref().map_or(&[][..], std::slice::from_ref)),
                    _ => None,
                }
            }
            StmtKind::Match(m) => c.comptime_arm(m).map(|index| match &m.arms[index].body {
                ast::ArmBody::Block(block) => &block.items[..],
                _ => &[],
            }),
            _ => None,
        });
        self.diags.truncate(errors);
        self.forget_evaluations();
        taken
    }

    /// Why a condition at module level has no value.
    fn report_undecided(&mut self, module: usize, layers: &[Layer], item: &Stmt) {
        let errors = self.diags.len();
        let ctx = self.with_layers(Ctx { module, ..Ctx::default() }, layers);
        let span = self.in_ctx(ctx, |c| match &item.kind {
            StmtKind::ComptimeIf { condition, .. } => {
                c.comptime_condition(condition);
                condition.span
            }
            StmtKind::Match(m) => {
                c.value_of(&m.scrutinee, None);
                c.comptime_arm(m);
                m.scrutinee.span
            }
            StmtKind::For(f) => {
                c.comptime_eval(&f.source, None, "");
                f.source.span
            }
            _ => item.span,
        });
        if self.diags.len() == errors {
            self.error(span, "the compiler cannot tell which declarations this chooses");
        }
        self.forget_evaluations();
    }

    /// Drops what an evaluation remembers: before every name is declared, it
    /// may not hold.
    fn forget_evaluations(&mut self) {
        self.types.clear();
        self.type_names.clear();
        self.instances.clear();
        self.tags.clear();
        self.global_types.clear();
        self.global_values.clear();
        self.layouts.clear();
        self.loop_scopes.clear();
        self.specializations.clear();
        self.generic_errors.clear();
        self.known_functions.clear();
        self.caught.clear();
        self.tracked.clear();
        self.failures.clear();
        self.evaluated.clear();
        self.literals.clear();
        self.conversions_of.clear();
        self.measured.clear();
        self.stdout_use = None;
        self.flow = flow::Flow::default();
    }

    fn declare(&mut self, module: usize, decl: &Decl, layers: &[Layer]) {
        let id = self.decls.len();
        self.decls.push(DeclEntry {
            module,
            decl: decl.clone(),
            owner: None,
            snippet_body: false,
            layers: layers.into(),
            twin: 0,
        });
        self.declares_entry(module, None, decl);
        self.check_provided(module, decl);
        let (name, item) = match &decl.kind {
            DeclKind::Import { path, alias } => {
                let name = alias.as_ref().unwrap_or(path.last().unwrap()).clone();
                self.proposes_modules(path);
                let found = self.find_module(path);
                for span in [path.last().unwrap().span, name.span] {
                    self.refers_to_module(module, span, found);
                }
                (name, Item::Module(found))
            }
            _ => match decl_name(decl) {
                Some(name) => (name.clone(), Item::Decl(id)),
                None => return,
            },
        };
        if let DeclKind::Import { path, .. } = &decl.kind
            && self.find_module(path) == ModRef::Unknown
            && path[0].name != "std"
        {
            let full: Vec<&str> = path.iter().map(|p| p.name.as_str()).collect();
            self.diags.push(Diagnostic::undeclared(decl.span, format!("there is no module `{}`", full.join("."))));
        }
        // Those the compiler provides have no module.
        if let DeclKind::Import { path, .. } = &decl.kind
            && path[0].name == "std"
            && path.len() > 1
            && self.find_module(path) == ModRef::Unknown
        {
            let full: Vec<&str> = path.iter().map(|p| p.name.as_str()).collect();
            let full = full.join(".");
            if full == "std.io.semihosting" {
                if ty::target().is_host() {
                    self.error(decl.span, "std.io.semihosting does not exist on this target: it needs a debugger");
                }
            } else if !matches!(&*path[1].name, "arch" | "io" | "reflect" | "target") {
                self.diags.push(Diagnostic::undeclared(decl.span, format!("there is no module `{full}`")));
            }
        }
        if module > 0 && ty::is_language_name(&name.name) && !decl.qualifiers.builtin {
            self.error(name.span, format!("`{}` is provided by the language", name.name));
        }
        if let Some(Item::Decl(first)) = self.items[module].get(&name.name).copied()
            && matches!(decl.kind, DeclKind::Function { .. })
            && matches!(self.decls[first].decl.kind, DeclKind::Function { .. })
            && !(module == self.root && (HOOKS.contains(&&*name.name) || name.name == "main"))
        {
            let set = self.overloads.entry(first).or_insert_with(|| vec![first]);
            self.decls[id].twin = set.len();
            set.push(id);
            self.shared_names.insert(name.name);
            return;
        }
        if self.items[module].contains_key(&name.name) {
            let at = self.declared_at(module, &name.name);
            self.error(name.span, format!("`{}` is already declared in this module{at}", name.name));
            return;
        }
        self.items[module].insert(name.name.clone(), item);
        self.collect_body(id);
    }

    /// Registers the declarations in a type's body, and checks that its
    /// fields, members and functions have distinct names.
    fn collect_body(&mut self, owner: DeclId) {
        let decl = self.decls[owner].decl.clone();
        let type_name = decl_name(&decl).map(|n| n.name.clone()).unwrap_or_default();
        let mut names: HashMap<String, &'static str> = HashMap::new();
        let mut inner: Vec<&Decl> = Vec::new();
        let mut blocks: Vec<&Stmt> = Vec::new();
        let mut fields: Vec<(String, Span, &'static str)> = Vec::new();
        match &decl.kind {
            DeclKind::Struct { members: Some(members), .. } | DeclKind::Union { members, .. } => {
                let what = if matches!(decl.kind, DeclKind::Struct { .. }) { "field" } else { "member" };
                for member in members {
                    match member {
                        ast::Member::Field { name: Some(name), .. } => {
                            fields.push((name.name.clone(), name.span, what))
                        }
                        ast::Member::Decl(d) => inner.push(d),
                        ast::Member::Comptime(block) => blocks.push(block),
                        _ => {}
                    }
                }
            }
            DeclKind::Enum { members, decls, comptime, .. } => {
                blocks.extend(comptime);
                for member in members {
                    fields.push((member.name.name.clone(), member.name.span, "member"));
                }
                inner.extend(decls.iter());
            }
            DeclKind::Errors { members, .. } => {
                for member in members {
                    fields.push((member.name.clone(), member.span, "error"));
                }
            }
            _ => return,
        }
        for (name, span, what) in fields {
            if let Some(previous) = names.get(&name) {
                self.error(span, format!("{type_name} already has a {previous} {name}"));
            } else {
                names.insert(name, what);
            }
        }
        self.namespaces.insert(owner, HashMap::new());
        for d in inner {
            self.declare_in_type(owner, d, &[]);
        }
        for item in blocks {
            self.collect_block(owner, item, &[]);
        }
    }

    /// Registers a function or a constant of a type's body.
    fn declare_in_type(&mut self, owner: DeclId, d: &Decl, layers: &[Layer]) {
        let Some(name) = decl_name(d).cloned() else { return };
        let module = self.decls[owner].module;
        let type_name = decl_name(&self.decls[owner].decl).map(|n| n.name.clone()).unwrap_or_default();
        self.declares_entry(module, Some(owner), d);
        self.check_provided(module, d);
        let function = matches!(d.kind, DeclKind::Function { .. });
        if name.name == "truncate" && !d.qualifiers.builtin || name.name == "from" && !function {
            self.error(name.span, format!("{} is provided by the language", name.name));
            return;
        }
        let entry = |twin| DeclEntry {
            module,
            decl: d.clone(),
            owner: Some(owner),
            snippet_body: false,
            layers: layers.into(),
            twin,
        };
        let id = self.decls.len();
        // Every function of this body with this name, for its C name.
        let is_twin = |e: &DeclEntry| e.owner == Some(owner) && decl_name(&e.decl).is_some_and(|n| n.name == name.name);
        let twin = if d.qualifiers.builtin { 0 } else { self.decls.iter().filter(|e| is_twin(e)).count() };
        if let DeclKind::Function { on: Some(_), .. } = &d.kind {
            self.decls.push(entry(twin));
            self.shared_names.insert(name.name.clone());
            self.foreign.entry(name.name).or_default().push(id);
            return;
        }
        let previous = match self.body_member(owner, &name.name) {
            Some(what) => Some(what),
            None => match self.namespaces[&owner].get(&name.name).and_then(|ids| ids.first()) {
                Some(&first) => match self.decls[first].decl.kind {
                    DeclKind::Function { .. } if function => None,
                    DeclKind::Function { .. } => Some("function"),
                    _ => Some("constant"),
                },
                None => None,
            },
        };
        if let Some(previous) = previous {
            self.error(name.span, format!("{type_name} already has a {previous} {}", name.name));
            return;
        }
        self.decls.push(entry(twin));
        let set = self.namespaces.get_mut(&owner).unwrap().entry(name.name.clone()).or_default();
        set.push(id);
        // The compiler chooses among those of a built-in type on its own.
        if (set.len() > 1 || name.name == "from") && !d.qualifiers.builtin {
            self.shared_names.insert(name.name);
        }
    }

    /// The field or the member of a type with this name.
    fn body_member(&self, owner: DeclId, name: &str) -> Option<&'static str> {
        let has = |mut names: &mut dyn Iterator<Item = &ast::Ident>| Iterator::any(&mut names, |n| n.name == name);
        let named = |members: &[ast::Member]| {
            has(&mut members.iter().filter_map(|m| match m {
                ast::Member::Field { name, .. } => name.as_ref(),
                _ => None,
            }))
        };
        match &self.decls[owner].decl.kind {
            DeclKind::Struct { members: Some(members), .. } => named(members).then_some("field"),
            DeclKind::Union { members, .. } => named(members).then_some("member"),
            DeclKind::Enum { members, .. } => has(&mut members.iter().map(|m| &m.name)).then_some("member"),
            _ => None,
        }
    }

    /// Registers the functions of a `comptime` block of a type's body.
    fn collect_block(&mut self, owner: DeclId, item: &Stmt, layers: &[Layer]) {
        let with = |layer: Layer| [layers, &[layer]].concat();
        match &item.kind {
            StmtKind::Decl(d) => self.declare_in_type(owner, d, layers),
            StmtKind::Block(block) => block.items.iter().for_each(|i| self.collect_block(owner, i, layers)),
            StmtKind::ComptimeIf { condition, then, otherwise } => {
                let condition = Rc::new(condition.clone());
                let layer = |taken| Layer::If { condition: condition.clone(), taken };
                for item in &then.items {
                    self.collect_block(owner, item, &with(layer(true)));
                }
                if let Some(otherwise) = otherwise {
                    self.collect_block(owner, otherwise, &with(layer(false)));
                }
            }
            StmtKind::Match(m) => {
                let of = Rc::new(m.clone());
                for (at, arm) in m.arms.iter().enumerate() {
                    let ast::ArmBody::Block(block) = &arm.body else { continue };
                    for item in &block.items {
                        self.collect_block(owner, item, &with(Layer::Arm { of: of.clone(), at }));
                    }
                }
            }
            StmtKind::For(f) => match &f.source.kind {
                ExprKind::ArrayLiteral(items) => self.collect_rounds(owner, f, items.len(), layers),
                _ => self.late.push((owner, item.clone(), layers.to_vec())),
            },
            _ => {}
        }
    }

    fn collect_rounds(&mut self, owner: DeclId, f: &ast::For, count: usize, layers: &[Layer]) {
        let of = Rc::new(f.clone());
        for at in 0..count {
            let layers = [layers, &[Layer::For { of: of.clone(), at }]].concat();
            for item in &f.body.items {
                self.collect_block(owner, item, &layers);
            }
        }
    }

    /// Only the standard library declares what the compiler provides.
    fn check_provided(&mut self, module: usize, d: &Decl) {
        if d.qualifiers.builtin && module > 0 && !self.modules[module].name.starts_with("std.") {
            let span = d.qualifiers.span.unwrap_or(d.span);
            self.error(span, "builtin is for the standard library");
        }
    }

    fn find_module(&self, path: &[ast::Ident]) -> ModRef {
        let name: Vec<&str> = path.iter().map(|p| p.name.as_str()).collect();
        let name = name.join(".");
        match self.modules.iter().position(|m| m.name == name) {
            _ if name == "std.c" => ModRef::StdC,
            Some(i) if i > 0 => ModRef::Known(i),
            _ => ModRef::Unknown,
        }
    }

    // --------------------------------------------------------------- lookup

    /// Looks a name up in the current context: locals, the module, the
    /// prelude. Built-in type names are handled by the caller.
    pub fn lookup_binding(&self, name: &str) -> Option<&Binding> {
        self.ctx.scopes.iter().rev().find_map(|scope| scope.get(name))
    }

    pub fn lookup_item(&self, module: usize, name: &str) -> Option<Item> {
        self.items[module].get(name).copied().or_else(|| self.items[0].get(name).copied())
    }

    /// Runs `f` in another context, such as a declaration's module.
    pub fn in_ctx<T>(&mut self, ctx: Ctx, f: impl FnOnce(&mut Self) -> T) -> T {
        let saved = std::mem::replace(&mut self.ctx, ctx);
        let result = self.choosing_anew(f);
        self.ctx = saved;
        result
    }

    /// The context of a declaration's own module, with its owner type's
    /// comptime parameters in scope.
    pub fn decl_ctx(&mut self, id: DeclId) -> Ctx {
        let ctx = self.owner_ctx(id);
        self.with_loops(id, None, ctx)
    }

    /// The context of a function: that of its declaration, or for one in
    /// the body of a type, that of a specialization.
    pub fn function_ctx(&mut self, id: DeclId, instance: Option<TypeId>) -> Ctx {
        let Some(instance) = instance else { return self.decl_ctx(id) };
        let ctx = self.instance_ctx(instance);
        self.with_loops(id, Some(instance), ctx)
    }

    /// Adds what the `comptime for` around a function gives it.
    fn with_loops(&mut self, id: DeclId, instance: Option<TypeId>, mut ctx: Ctx) -> Ctx {
        let layers = self.decls[id].layers.clone();
        if !layers.iter().any(|l| matches!(l, Layer::For { .. })) {
            return ctx;
        }
        if let Some(scope) = self.loop_scopes.get(&(id, instance)) {
            ctx.scopes.push(scope.clone());
            return ctx;
        }
        let ctx = self.with_layers(ctx, &layers);
        self.loop_scopes.insert((id, instance), ctx.scopes.last().unwrap().clone());
        ctx
    }

    /// A context inside `comptime` blocks: the element of each loop.
    fn with_layers(&mut self, mut ctx: Ctx, layers: &[Layer]) -> Ctx {
        if layers.is_empty() {
            return ctx;
        }
        ctx.scopes.push(HashMap::new());
        for layer in layers {
            let Layer::For { of, at } = layer else { continue };
            let ast::For { element: (ty, name), index, source, .. } = &**of;
            let (declared, element) = self.in_ctx(ctx.clone(), |c| {
                let declared = c.resolve_type(ty);
                c.refers_in_layer(of);
                // Only its own element: the others can be large.
                let of = match &declared {
                    Ty::Type | Ty::Unknown => None,
                    of => Some(Ty::slice(of.clone(), ty::Access::In)),
                };
                let element = match &source.kind {
                    ExprKind::ArrayLiteral(items) if declared == Ty::Type => match c.check_expr(&items[*at], None) {
                        expr::Val::Type(t) => Const::Type(t),
                        _ => {
                            c.error(items[*at].span, "the list holds types");
                            Const::Unknown
                        }
                    },
                    ExprKind::ArrayLiteral(items) => {
                        c.expect(&items[*at], &declared);
                        c.comptime_eval(&items[*at], Some(&declared), "")
                    }
                    _ => match c.comptime_eval(source, of.as_ref(), "") {
                        Const::List(items) => items.get(*at).cloned().unwrap_or(Const::Unknown),
                        _ => Const::Unknown,
                    },
                };
                (declared, element)
            });
            let binding = match element {
                Const::Type(t) if declared == Ty::Type => Binding::TypeParam(t),
                _ if declared == Ty::Type => Binding::TypeParam(Ty::Unknown),
                value => Binding::ConstParam(declared, value),
            };
            let scope = ctx.scopes.last_mut().unwrap();
            scope.insert(name.name.clone(), binding);
            if let Some((_, index)) = index {
                scope.insert(index.name.clone(), Binding::ConstParam(Ty::usize(), Const::Int(*at as i128)));
            }
        }
        ctx
    }

    fn owner_ctx(&mut self, id: DeclId) -> Ctx {
        let module = self.decls[id].module;
        let mut ctx = Ctx { module, ..Ctx::default() };
        if let Some(owner) = self.decls[id].owner {
            let current = self.current_specialization(owner);
            let mut scope = HashMap::new();
            if let Some(params) = decl_params(&self.decls[owner].decl) {
                for param in params.clone() {
                    let binding = if is_type_param(&param) {
                        Binding::TypeParam(Ty::Param(param.name.name.clone().into()))
                    } else {
                        let ty = self.in_ctx(Ctx { module, ..Ctx::default() }, |c| c.resolve_type(&param.ty));
                        Binding::ConstParam(ty, Const::Unknown)
                    };
                    scope.insert(param.name.name.clone(), binding);
                }
            }
            ctx.scopes.push(scope);
            ctx.owner = Some((owner, current));
        }
        ctx
    }

    // ------------------------------------------------------------- checking

    fn check_all(&mut self) {
        self.check_overloads();
        for id in 0..self.decls.len() {
            if self.decls[id].module == 0 || self.of_builtin_type(id) {
                continue;
            }
            self.check_decl(id);
        }
        for module in 1..self.modules.len() {
            if self.modules[module].snippet {
                self.check_snippet_body(module);
            } else {
                self.check_module_statements(module);
            }
        }
        self.check_specialized_types();
        // The rest gives errors only.
        if self.completing.on {
            self.proposes_callbacks();
            return;
        }
        self.check_stdout_hook();
        self.check_vectors();
        self.check_whole_program();
    }
}

/// The name a declaration declares, if any.
pub fn decl_name(decl: &Decl) -> Option<&ast::Ident> {
    match &decl.kind {
        DeclKind::Import { .. } => None,
        DeclKind::Var { name, .. }
        | DeclKind::Function { name, .. }
        | DeclKind::Struct { name, .. }
        | DeclKind::Union { name, .. }
        | DeclKind::Enum { name, .. }
        | DeclKind::Errors { name, .. }
        | DeclKind::TypeAlias { name, .. } => Some(name),
    }
}

pub fn decl_params(decl: &Decl) -> Option<&Vec<ast::Param>> {
    match &decl.kind {
        DeclKind::Struct { params, .. } | DeclKind::Union { params, .. } => params.as_ref(),
        _ => None,
    }
}

pub fn is_type_param(param: &ast::Param) -> bool {
    param.comptime && matches!(param.ty.base, ast::TypeBase::Type) && param.ty.suffixes.is_empty()
}

/// A function's parameters; none for another declaration.
fn decl_fn_params(decl: &Decl) -> &[ast::Param] {
    match &decl.kind {
        DeclKind::Function { params, .. } => params,
        _ => &[],
    }
}
