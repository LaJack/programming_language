//! Stack bounds (milestone 7), measured on the code clang generates: each
//! function's frame comes from `-fstack-usage`, and its calls from the
//! assembly, so that what clang inlined, the runtime's helpers and panics
//! are counted as they are (see "Stack" in the spec).

use std::collections::{HashMap, HashSet};

use crate::elf;
use crate::sema::cgen::StackFacts;

/// What an interrupt entry pushes: the registers a C function may change,
/// and the return state (JACK_SAVE in the startup).
const ENTRY: u64 = 768;
const PANIC: &str = "jack_panic_at";
/// What the entry point calls, one after the other (runtime/a72.h).
const STARTUP: [&str; 5] =
    ["jack_start", "jack_before_memory", "jack_initialize_memory", "jack_turn_on_mmu", "jack_start_interrupts"];
/// What an interrupt entry calls.
const DISPATCH: &str = "jack_interrupt";
/// Calls the handlers through their table: they are counted by priority.
const RUN_HANDLER: &str = "jack_run_handler";

#[derive(Default, Debug)]
pub struct Code {
    frames: HashMap<String, u64>,
    /// Functions whose frame clang could not bound.
    unbounded: HashSet<String>,
    calls: HashMap<String, Vec<String>>,
    /// Functions that call through a pointer.
    indirect: HashSet<String>,
}

impl Code {
    /// Adds an object compiled elsewhere, with its stack usage.
    pub fn add_object(&mut self, object: &[u8], usage: &str, file: &str) {
        let functions = elf::Image::new(object).and_then(|image| image.calls()).unwrap_or_default();
        let name = |name: &str, local: bool| if local { format!("{name} ({file})") } else { name.to_string() };
        for function in &functions {
            let caller = name(&function.name, function.local);
            if function.indirect {
                self.indirect.insert(caller.clone());
            }
            self.calls.insert(caller, function.calls.iter().map(|(n, local)| name(n, *local)).collect());
        }
        let local = |n: &str| functions.iter().any(|f| f.name == n && f.local);
        self.add_usage(usage, |n| name(n, local(n)));
    }

    /// The frames that `-fstack-usage` lists, by the name each has here.
    fn add_usage(&mut self, usage: &str, name: impl Fn(&str) -> String) {
        for line in usage.lines() {
            let mut fields = line.split('\t');
            let (Some(place), Some(size), Some(kind)) = (fields.next(), fields.next(), fields.next()) else { continue };
            let name = name(place.rsplit(':').next().unwrap_or(place));
            self.frames.insert(name.clone(), size.parse().unwrap_or(0));
            if kind.contains("dynamic") && !kind.contains("bounded") {
                self.unbounded.insert(name);
            }
        }
    }

    /// Adds one compiled C file: its assembly, and its stack usage. Two
    /// files can have a static function of the same name: `file` tells them
    /// apart, except in the program itself, whose functions are all static.
    pub fn add(&mut self, assembly: &str, usage: &str, file: Option<&str>) {
        // A comment can follow the name.
        let global: HashSet<&str> = assembly
            .lines()
            .filter_map(|l| l.trim().strip_prefix(".globl"))
            .filter_map(|l| l.split_whitespace().next())
            .collect();
        let functions: HashSet<&str> = assembly
            .lines()
            .filter_map(|l| l.trim().strip_prefix(".type"))
            .filter(|l| l.contains("@function") || l.contains("%function"))
            .filter_map(|l| l.split(',').next())
            .map(str::trim)
            .collect();
        let name = |name: &str| match file {
            Some(file) if functions.contains(name) && !global.contains(name) => format!("{name} ({file})"),
            _ => name.to_string(),
        };
        self.add_usage(usage, name);
        let mut current: Option<String> = None;
        for line in assembly.lines() {
            let code = line.split("//").next().unwrap_or("").trim();
            if let Some(label) = code.strip_suffix(':') {
                if functions.contains(label) {
                    current = Some(name(label));
                } else if label.starts_with(".Lfunc_end") {
                    current = None;
                }
                continue;
            }
            let Some(function) = &current else { continue };
            let mut words = code.split_whitespace();
            match (words.next(), words.next()) {
                (Some("blr"), _) => {
                    self.indirect.insert(function.clone());
                }
                // A branch to another function is a tail call.
                (Some("bl" | "b"), Some(target)) if !target.starts_with(".L") => {
                    let (target, calls) = (name(target), self.calls.entry(function.clone()).or_default());
                    if !calls.contains(&target) {
                        calls.push(target);
                    }
                }
                _ => {}
            }
        }
    }
}

/// Why a function has no bound.
enum Fault {
    /// Its code does not say: a declaration can.
    Unknown(String),
    /// A declaration is wrong.
    Wrong(String),
}

pub struct Bounds<'a> {
    code: &'a Code,
    facts: &'a StackFacts,
    known: HashMap<(String, bool), u64>,
}

impl<'a> Bounds<'a> {
    pub fn new(code: &'a Code, facts: &'a StackFacts) -> Self {
        Bounds { code, facts, known: HashMap::new() }
    }

    fn cost(&mut self, name: &str, panicking: bool, path: &mut Vec<(String, bool)>) -> Result<u64, Fault> {
        // A panic while panicking stops at once: the runtime checks it.
        if name == PANIC && panicking {
            return Ok(self.code.frames.get(PANIC).copied().unwrap_or(0));
        }
        let key = (name.to_string(), panicking);
        if let Some(&size) = self.known.get(&key) {
            return Ok(size);
        }
        if path.contains(&key) {
            return Err(Fault::Unknown(format!("{name} calls itself: the stack has no bound")));
        }
        let external = self.facts.externals.iter().find(|e| e.name == name).cloned();
        let frame = self.code.frames.get(name).copied();
        let table: Vec<String> =
            self.facts.tables.iter().filter(|(f, _)| f == name).flat_map(|(_, targets)| targets.clone()).collect();
        let panicking = panicking || name == PANIC;
        path.push(key.clone());
        let measured = self.measure(name, frame, table, panicking, path);
        let mut size = match (measured, &external) {
            (Ok(size), _) => size,
            // What its code does not say, its declaration does.
            (Err(Fault::Unknown(_)), Some(_)) => 0,
            (Err(fault), _) => return Err(fault),
        };
        if let Some(external) = external {
            let mut callbacks = 0;
            for callee in &external.calls {
                callbacks = callbacks.max(self.cost(callee, panicking, path)?);
            }
            // stack(N) covers the C function, without what it calls back.
            if frame.is_some() && external.calls.is_empty() && size > external.declared {
                let declared = external.declared;
                return Err(Fault::Wrong(format!("{name} declares stack({declared}), and takes {size} bytes")));
            }
            size = size.max(external.declared + callbacks);
        }
        path.pop();
        self.known.insert(key, size);
        Ok(size)
    }

    /// What a function's code takes, with everything it calls.
    fn measure(
        &mut self,
        name: &str,
        frame: Option<u64>,
        table: Vec<String>,
        panicking: bool,
        path: &mut Vec<(String, bool)>,
    ) -> Result<u64, Fault> {
        let unknown = |why: &str| Err(Fault::Unknown(format!("{name}{why}")));
        if self.code.unbounded.contains(name) {
            return unknown("'s frame has no bound");
        }
        if self.code.indirect.contains(name) && table.is_empty() && name != RUN_HANDLER {
            return unknown(" calls a function the compiler does not know: the stack has no bound");
        }
        let Some(frame) = frame else { return unknown(" has no stack bound: the program does not declare it") };
        let mut deepest = 0;
        for callee in self.code.calls.get(name).cloned().unwrap_or_default().into_iter().chain(table) {
            let depth = path.len();
            let cost = self.cost(&callee, panicking, path);
            path.truncate(depth);
            deepest = deepest.max(cost?);
        }
        Ok(frame + deepest)
    }

    /// A function's worst case, with everything it calls. A handler's
    /// includes what the interrupt entry and the dispatch take.
    pub fn of(&mut self, name: &str) -> Result<u64, String> {
        let handler = self.facts.handlers.iter().any(|(n, _)| n == name);
        let mut cost = |name: &str| {
            self.cost(name, false, &mut Vec::new()).map_err(|fault| match fault {
                Fault::Unknown(message) | Fault::Wrong(message) => message,
            })
        };
        let size = cost(name)?;
        if handler { Ok(size + ENTRY + cost(DISPATCH)?) } else { Ok(size) }
    }

    /// The program's worst case: startup and main, the largest handler of
    /// each level, and every unmaskable one.
    pub fn program(&mut self) -> Result<u64, String> {
        let mut total = 0;
        for start in STARTUP {
            total = total.max(self.of(start)?);
        }
        // An exception that is not an interrupt panics, wherever it happens.
        total += self.of("jack_unexpected")?;
        let mut levels: HashMap<i128, u64> = HashMap::new();
        for (name, level) in self.facts.handlers.clone() {
            let size = self.of(&name)?;
            match level {
                Some(level) => {
                    let largest = levels.entry(level).or_default();
                    *largest = (*largest).max(size);
                }
                None => total += size,
            }
        }
        Ok(total + levels.values().sum::<u64>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sema::cgen::External;

    const ASSEMBLY: &str = "
\t.type\tmain,@function
main:
\tbl\tleaf
\tcbz\tw0, .LBB0_2
\tb\t.LBB0_1
.Lfunc_end0:
\t.type\tleaf,@function
leaf:
\tb\tother
.Lfunc_end1:
\t.type\tother,@function
other:
\tbl\tjack_panic_at
.Lfunc_end2:
\t.type\tjack_panic_at,@function
jack_panic_at:
\tbl\tother                           // prints
.Lfunc_end3:
";
    const USAGE: &str =
        "a.c:1:main\t16\tstatic\na.c:2:leaf\t32\tstatic\na.c:3:other\t8\tstatic\na.c:4:jack_panic_at\t100\tstatic\n";

    #[test]
    fn follows_calls_and_stops_a_panic_in_a_panic() {
        let mut code = Code::default();
        code.add(ASSEMBLY, USAGE, None);
        let facts = StackFacts::default();
        // main, leaf, other, the panic, other again, and the second panic.
        assert_eq!(Bounds::new(&code, &facts).of("main"), Ok(16 + 32 + 8 + 100 + 8 + 100));
    }

    #[test]
    fn needs_a_bound_for_everything() {
        let mut code = Code::default();
        code.add("\t.type\tf,@function\nf:\n\tbl\tc_code\n.Lfunc_end0:\n", "a.c:1:f\t16\tstatic\n", None);
        assert!(Bounds::new(&code, &StackFacts::default()).of("f").unwrap_err().contains("c_code has no stack bound"));
        let external = External { name: "c_code".into(), declared: 64, calls: Vec::new() };
        let facts = StackFacts { externals: vec![external], ..StackFacts::default() };
        assert_eq!(Bounds::new(&code, &facts).of("f"), Ok(80));
        // The C file is compiled too, and takes more than it declares.
        code.add("\t.type\tc_code,@function\nc_code:\n\tret\n.Lfunc_end0:\n", "b.c:1:c_code\t96\tstatic\n", None);
        let error = Bounds::new(&code, &facts).of("f").unwrap_err();
        assert!(error.contains("declares stack(64), and takes 96 bytes"), "{error}");
    }

    #[test]
    fn handlers_add_up_by_level() {
        let mut code = Code::default();
        let mut usage: String =
            STARTUP.iter().chain(&["jack_unexpected"]).map(|n| format!("a.c:1:{n}\t0\tstatic\n")).collect();
        usage.push_str("a.c:1:jack_interrupt\t32\tstatic\n");
        usage.push_str("a.c:1:a\t100\tstatic\na.c:1:b\t300\tstatic\na.c:1:c\t10\tstatic\na.c:1:nmi\t20\tstatic\n");
        code.add("", &usage, None);
        let handlers = vec![("a".into(), Some(1)), ("b".into(), Some(1)), ("c".into(), Some(2)), ("nmi".into(), None)];
        let facts = StackFacts { handlers, ..StackFacts::default() };
        let mut bounds = Bounds::new(&code, &facts);
        assert_eq!(bounds.of("a"), Ok(100 + 768 + 32));
        assert_eq!(bounds.program(), Ok((300 + 800) + (10 + 800) + (20 + 800)));
    }

    /// Two files with a static function of the same name.
    #[test]
    fn static_functions_of_two_files() {
        let file = |name: &str| {
            format!(
                "\t.globl\t{name}            // -- Begin function {name}\n\t.type\t{name},@function\n{name}:\n\tb\thelp\n.Lfunc_end0:\n\
                 \t.type\thelp,@function\nhelp:\n\tret\n.Lfunc_end1:\n"
            )
        };
        let mut code = Code::default();
        code.add(&file("a"), "a.c:1:a\t16\tstatic\na.c:2:help\t100\tstatic\n", Some("a.c"));
        code.add(&file("b"), "b.c:1:b\t16\tstatic\nb.c:2:help\t8\tstatic\n", Some("b.c"));
        let facts = StackFacts::default();
        let mut bounds = Bounds::new(&code, &facts);
        assert_eq!((bounds.of("a"), bounds.of("b")), (Ok(116), Ok(24)));
    }
}
