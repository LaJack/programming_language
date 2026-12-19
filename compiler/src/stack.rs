//! Stack bounds (milestone 7), measured on the code clang generates: each
//! function's frame comes from `-fstack-usage`, and its calls from the
//! assembly, so that what clang inlined, the runtime's helpers and panics
//! are counted as they are (see "Stack" in the spec).

use std::collections::{HashMap, HashSet};

use crate::sema::cgen::StackFacts;

/// What an interrupt entry pushes: the registers a C function may change,
/// and the return state (JACK_SAVE in the startup).
const ENTRY: u64 = 768;
const PANIC: &str = "jack_panic_at";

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
    /// Adds one compiled C file: its assembly, and its stack usage.
    pub fn add(&mut self, assembly: &str, usage: &str) {
        for line in usage.lines() {
            let mut fields = line.split('\t');
            let (Some(place), Some(size), Some(kind)) = (fields.next(), fields.next(), fields.next()) else { continue };
            let name = place.rsplit(':').next().unwrap_or(place).to_string();
            self.frames.insert(name.clone(), size.parse().unwrap_or(0));
            if kind.contains("dynamic") && !kind.contains("bounded") {
                self.unbounded.insert(name);
            }
        }
        let functions: HashSet<&str> = assembly
            .lines()
            .filter_map(|l| l.trim().strip_prefix(".type"))
            .filter(|l| l.contains("@function") || l.contains("%function"))
            .filter_map(|l| l.split(',').next())
            .map(str::trim)
            .collect();
        let mut current: Option<String> = None;
        for line in assembly.lines() {
            let code = line.split("//").next().unwrap_or("").trim();
            if let Some(label) = code.strip_suffix(':') {
                if functions.contains(label) {
                    current = Some(label.to_string());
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
                    let calls = self.calls.entry(function.clone()).or_default();
                    if !calls.iter().any(|c| c == target) {
                        calls.push(target.to_string());
                    }
                }
                _ => {}
            }
        }
    }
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

    fn cost(&mut self, name: &str, panicking: bool, path: &mut Vec<(String, bool)>) -> Result<u64, String> {
        // A panic while panicking stops at once: the runtime checks it.
        if name == PANIC && panicking {
            return Ok(self.code.frames.get(PANIC).copied().unwrap_or(0));
        }
        let key = (name.to_string(), panicking);
        if let Some(&size) = self.known.get(&key) {
            return Ok(size);
        }
        if path.contains(&key) {
            return Err(format!("{name} calls itself: the stack has no bound"));
        }
        if self.code.unbounded.contains(name) {
            return Err(format!("{name}'s frame has no bound"));
        }
        let external = self.facts.externals.iter().find(|e| e.name == name).cloned();
        let frame = self.code.frames.get(name).copied();
        // The dispatch calls handlers through the table: they are counted
        // by priority.
        let table: Vec<String> =
            self.facts.tables.iter().filter(|(f, _)| f == name).flat_map(|(_, targets)| targets.clone()).collect();
        if self.code.indirect.contains(name) && table.is_empty() && !matches!(name, "jack_irq" | "jack_fiq") {
            return Err(format!("{name} calls a function the compiler does not know: the stack has no bound"));
        }
        let panicking = panicking || name == PANIC;
        path.push(key.clone());
        let mut deepest = 0;
        for callee in self.code.calls.get(name).cloned().unwrap_or_default().into_iter().chain(table) {
            deepest = deepest.max(self.cost(&callee, panicking, path)?);
        }
        let mut size = match (frame, &external) {
            (Some(frame), _) => frame + deepest,
            (None, Some(_)) => 0,
            (None, None) => return Err(format!("{name} has no stack bound: the program does not declare it")),
        };
        if let Some(external) = external {
            let mut callbacks = 0;
            for callee in &external.calls {
                callbacks = callbacks.max(self.cost(callee, panicking, path)?);
            }
            // stack(N) covers the C function, without what it calls back.
            if frame.is_some() && external.calls.is_empty() && size > external.declared {
                return Err(format!("{name} declares stack({}), and takes {size} bytes", external.declared));
            }
            size = size.max(external.declared + callbacks);
        }
        path.pop();
        self.known.insert(key, size);
        Ok(size)
    }

    /// A function's worst case, with everything it calls. A handler's
    /// includes what the interrupt entry and the dispatch take.
    pub fn of(&mut self, name: &str) -> Result<u64, String> {
        let size = self.cost(name, false, &mut Vec::new())?;
        match self.facts.handlers.iter().find(|(n, _)| n == name) {
            Some((_, level)) => {
                let dispatch = if level.is_some() { "jack_irq" } else { "jack_fiq" };
                Ok(size + ENTRY + self.cost(dispatch, false, &mut Vec::new())?)
            }
            None => Ok(size),
        }
    }

    /// The program's worst case: startup and main, the largest handler of
    /// each level, and every unmaskable one.
    pub fn program(&mut self) -> Result<u64, String> {
        let mut total = 0;
        for start in ["jack_start", "jack_before_memory", "jack_memory_init", "jack_mmu_init", "jack_interrupts_init"] {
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

/// The value of a symbol of a 64-bit little-endian ELF image.
pub fn elf_symbol(image: &[u8], wanted: &str) -> Option<u64> {
    let int = |at: usize, n: usize| -> Option<u64> {
        let bytes = image.get(at..at + n)?;
        Some(bytes.iter().rev().fold(0, |v, b| v << 8 | *b as u64))
    };
    let (sections, size, count) = (int(40, 8)? as usize, int(58, 2)? as usize, int(60, 2)? as usize);
    for i in 0..count {
        let header = sections + i * size;
        // SHT_SYMTAB
        if int(header + 4, 4)? != 2 {
            continue;
        }
        let (offset, length) = (int(header + 24, 8)? as usize, int(header + 32, 8)? as usize);
        let strings = sections + int(header + 40, 4)? as usize * size;
        let strings = int(strings + 24, 8)? as usize;
        for symbol in (offset..offset + length).step_by(24) {
            let name = strings + int(symbol, 4)? as usize;
            let end = name + image.get(name..)?.iter().position(|b| *b == 0)?;
            if &image[name..end] == wanted.as_bytes() {
                return int(symbol + 8, 8);
            }
        }
    }
    None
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
        code.add(ASSEMBLY, USAGE);
        let facts = StackFacts::default();
        // main, leaf, other, the panic, other again, and the second panic.
        assert_eq!(Bounds::new(&code, &facts).of("main"), Ok(16 + 32 + 8 + 100 + 8 + 100));
    }

    #[test]
    fn needs_a_bound_for_everything() {
        let mut code = Code::default();
        code.add("\t.type\tf,@function\nf:\n\tbl\tc_code\n.Lfunc_end0:\n", "a.c:1:f\t16\tstatic\n");
        assert!(Bounds::new(&code, &StackFacts::default()).of("f").unwrap_err().contains("c_code has no stack bound"));
        let external = External { name: "c_code".into(), declared: 64, calls: Vec::new() };
        let facts = StackFacts { externals: vec![external], ..StackFacts::default() };
        assert_eq!(Bounds::new(&code, &facts).of("f"), Ok(80));
        // The C file is compiled too, and takes more than it declares.
        code.add("\t.type\tc_code,@function\nc_code:\n\tret\n.Lfunc_end0:\n", "b.c:1:c_code\t96\tstatic\n");
        let error = Bounds::new(&code, &facts).of("f").unwrap_err();
        assert!(error.contains("declares stack(64), and takes 96 bytes"), "{error}");
    }

    #[test]
    fn handlers_add_up_by_level() {
        let mut code = Code::default();
        let names = [
            "jack_start",
            "jack_before_memory",
            "jack_memory_init",
            "jack_mmu_init",
            "jack_interrupts_init",
            "jack_unexpected",
        ];
        let mut usage: String = names.iter().map(|n| format!("a.c:1:{n}\t0\tstatic\n")).collect();
        usage.push_str("a.c:1:jack_irq\t32\tstatic\na.c:1:jack_fiq\t16\tstatic\n");
        usage.push_str("a.c:1:a\t100\tstatic\na.c:1:b\t300\tstatic\na.c:1:c\t10\tstatic\na.c:1:nmi\t20\tstatic\n");
        code.add("", &usage);
        let handlers = vec![("a".into(), Some(1)), ("b".into(), Some(1)), ("c".into(), Some(2)), ("nmi".into(), None)];
        let facts = StackFacts { handlers, ..StackFacts::default() };
        let mut bounds = Bounds::new(&code, &facts);
        assert_eq!(bounds.of("a"), Ok(100 + 768 + 32));
        assert_eq!(bounds.program(), Ok((300 + 800) + (10 + 800) + (20 + 784)));
    }
}
