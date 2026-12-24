//! What to say about the names that nothing declares, for an editor: what the
//! compiler provides, such as `panic`, `length` or `@T.size`.

use super::expr::Val;
use super::ty::{Const, Desc, Ty};
use super::{Checker, Ctx, ModRef};
use crate::ast::Expr;
use crate::source::Span;

/// A use of such a name, kept until everything is checked.
#[derive(Clone)]
pub struct Provided {
    pub name: String,
    pub val: Val,
    /// In `std`, its path in full.
    pub path: String,
}

/// What a name of `std`, or one on its own, is.
fn about_path(path: &str) -> &'static str {
    match path {
        "std" => "The standard library, in scope everywhere.",
        "std.arch" => "Barriers and waiting, the same on every target.",
        "std.arch.aarch64" => "What a 64-bit ARM has of its own: system registers, caches and address translation.",
        "std.arch.data_memory_barrier" => "`DMB` on ARM.",
        "std.arch.data_synchronization_barrier" => "`DSB` on ARM.",
        "std.arch.instruction_synchronization_barrier" => "`ISB` on ARM.",
        "std.arch.wait_for_interrupt" => "`WFI` on ARM. An interrupt that `critical` masks still ends it.",
        "std.arch.no_operation" => "`NOP` on ARM.",
        "std.arch.aarch64.read_register" => "Reads a system register, such as `\"cntpct_el0\"`.",
        "std.arch.aarch64.write_register" => "Writes a system register, such as `\"vbar_el1\"`.",
        "std.arch.aarch64.clean_data" => "Writes the data cache's line that holds the address back to memory.",
        "std.arch.aarch64.invalidate_data" => {
            "Drops the data cache's line that holds the address, so that the next read comes from memory."
        }
        "std.arch.aarch64.invalidate_instructions" => "Drops the whole instruction cache.",
        "std.arch.aarch64.invalidate_translations" => "Drops every cached address translation.",
        "std.arch.aarch64.semihosting_call" => "Asks the debugger for one of Arm's semihosting operations.",
        "std.arch.aarch64.hypervisor_call" => "Asks the firmware, through `HVC`, for example to reset the board.",
        "std.arch.aarch64.secure_monitor_call" => "Asks the firmware, through `SMC`, for example to reset the board.",
        "std.io" => "Output.",
        "std.io.stdout" => "The output of the program, which its hook `stdout_write` receives.",
        "std.io.stdout.print" => "Writes text with the program's hook `stdout_write`. It cannot fail.",
        "std.reflect" => "The types of descriptions.",
        "std.reflect.Field" => "A field of a structure: its `name`, `type`, `offset` and `width`.",
        "std.target" => "What `@target` is described with.",
        "std.target.Arch" => "The architectures.",
        "std.target.ByteOrder" => "The byte orders.",
        "assert" => {
            "States an assumption: when it is false, the program panics. At module level, in the body of a type, or \
             when the condition is known at compile time, it is checked by the compiler. A build can remove \
             assertions, and their conditions with them."
        }
        "panic" => "Stops the program: calls its hook `panic_handler`. At compile time, it is an error.",
        _ => "",
    }
}

/// What a member of a value or of a type is.
fn about_member(name: &str) -> &'static str {
    match name {
        "length" => "The number of elements, or of bytes for text.",
        "pointer" => "The address of the first element.",
        "equals" => "Whether both have the same elements.",
        "text" => "A view of its text.",
        "format" => "Builds text. Its longest size is checked at compile time.",
        "init" => "A slice of `length` elements from an address.",
        "from" => "Converts a value.",
        "truncate" => "Keeps the low bits of an integer.",
        _ => "",
    }
}

/// What a member of a description is.
fn about_description(name: &str) -> &'static str {
    match name {
        "@target" => "Describes the target.",
        "@build" => "Describes how the program is built.",
        "alignment" => "In bytes.",
        "arch" => "The architecture, a `std.target.Arch`.",
        "arguments" => "The comptime arguments of the type, by the name of the parameter.",
        "assertions" => "Whether the build keeps the assertions.",
        "backing" => "The backing type.",
        "byte_order" => "A `std.target.ByteOrder`.",
        "checked" => "Whether the build checks that arithmetic does not overflow.",
        "comptime_limit" => "How many calls and loop iterations an evaluation at compile time can take.",
        "cpu" => "The processor.",
        "errors" => "Each with its `name`.",
        "features" => "What the processor has, each a `bool`.",
        "fields" => "In the order of the declaration, each with `name`, `type`, `offset` and `width`.",
        "generic" => "The generic type that this one is made from.",
        "has_float" => "Whether the processor computes in a floating-point format.",
        "has_option" => "Whether the build defines an option.",
        "is_comptime" => "Whether the parameter is known at compile time.",
        "members" => "In the order of the declaration, each with its `name`.",
        "mode" => "How a function uses what the parameter points to: `read` and `write`.",
        "name" => "The name, as text.",
        "offset" => "In bits from the start, in the order of the declaration.",
        "options" => "What the build defines with `--option`.",
        "parameters" => "Each with `name`, `type`, `mode` and `is_comptime`.",
        "priority" => "The priority that the interrupt handler declares.",
        "returns" => "The type that the function returns.",
        "size" => "In bytes.",
        "soft_float" => "Whether the build computes in software the formats that the processor does not have.",
        "stack_size" => "In bytes, with every function that it calls. It is read in assertions only.",
        "tag" => "The enum that says which member the union holds.",
        "type" => "The type.",
        "width" => "In bits.",
        _ => "",
    }
}

impl Checker<'_> {
    /// A name that is known, whatever declares it, if anything does.
    pub fn is_provided(&mut self, span: Span, name: &str, val: &Val, path: Option<&Expr>) {
        if !self.index_on() {
            return;
        }
        let at = (self.ctx.module, span);
        let path = path.and_then(|e| self.std_path(e)).map_or(String::new(), |p| p.join("."));
        let new = || Provided { name: name.to_string(), val: val.clone(), path };
        let known = self.index.provided.entry(at).or_insert_with(new);
        // Each round of a loop, and each specialization, has its own.
        if let (Val::Const(ty, value), Val::Const(other, now)) = (&mut known.val, val) {
            if value != now {
                *value = Const::Unknown;
            }
            if ty != other {
                *ty = Ty::Unknown;
            }
        }
    }

    /// What to show about it, in Markdown.
    pub fn explains(&mut self, module: usize, provided: &Provided) -> String {
        let Provided { name, val, path } = provided;
        let ctx = Ctx { module, ..Ctx::default() };
        let (code, about) = self.in_ctx(ctx, |c| c.explains_here(name, val, path));
        let code = if code.is_empty() { code } else { format!("```jack\n{code}\n```") };
        [code, about].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join("\n\n")
    }

    fn explains_here(&mut self, name: &str, val: &Val, path: &str) -> (String, String) {
        let of_path = about_path(if path.is_empty() { name } else { path }).to_string();
        let shown = |c: &Self, ty: &Ty| if ty.is_unknown() { name.into() } else { format!("{} {name}", c.show(ty)) };
        match val {
            _ if path == "std.io.stdout.print" => ("void print(str text)".into(), of_path),
            Val::Builtin(_) => {
                let about = if of_path.is_empty() { about_member(name).into() } else { of_path };
                (self.signatures_of(val, name).join("\n"), about)
            }
            Val::Const(_, Const::Symbol(s)) if s.starts_with('@') => {
                (self.signatures_of(val, name).join("\n"), about_description(name).into())
            }
            Val::Const(_, Const::Symbol(s)) if s.starts_with("std.target.") && path.starts_with("std.") => {
                (s.to_string(), String::new())
            }
            Val::Const(ty, value) => {
                let about = if name == "length" { about_member(name) } else { about_description(name) };
                let code = match value {
                    Const::Desc(d) if let Desc::Type(t) = &**d => format!("type {name} = {}", self.show(t)),
                    Const::Int(_) | Const::Bool(_) | Const::Str(_) => {
                        format!("{} = {}", shown(self, ty), self.show_const(value, ""))
                    }
                    Const::Symbol(s) => format!("{name} = {s}"),
                    _ => shown(self, ty),
                };
                (code, about.into())
            }
            // `std.c.int`.
            Val::Type(t) => (format!("type {name} = {}", self.show(t)), of_path),
            Val::Value(v) => (shown(self, &v.ty), about_member(name).into()),
            Val::Module(_) | Val::Unknown if !of_path.is_empty() => {
                let path = if path.is_empty() { name } else { path };
                (String::new(), format!("module `{path}`\n\n{of_path}"))
            }
            Val::Module(ModRef::Known(m)) => (String::new(), format!("module `{}`", self.module_name(*m))),
            _ => Default::default(),
        }
    }
}
