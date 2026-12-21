//! Linking an image: the program's objects, with the C objects and
//! libraries that the build lists (see "Linking" and "Memory map"). What the
//! linker refuses is said in terms of the program.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::elf::{self, Image};
use crate::sema::cgen::StackFacts;
use crate::sema::ty::{self, Target};

/// Whether a file is linked as it is, rather than compiled.
pub fn is_object(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "o" || e == "a")
}

/// Objects and libraries are for the program's target.
pub fn check_objects(files: &[PathBuf], target: Target) -> Result<(), Vec<String>> {
    let wanted = match (target == ty::HOST, std::env::consts::ARCH) {
        (false, _) | (true, "aarch64") => 183,
        (true, "x86_64") => 62,
        _ => return Ok(()),
    };
    let mut errors = Vec::new();
    for file in files {
        let name = file.display();
        match std::fs::read(file) {
            Err(error) => errors.push(format!("{name}: {error}")),
            Ok(bytes) => match elf::machine(&bytes) {
                Some(machine) if machine != wanted => {
                    let (found, wanted) = (elf::machine_name(machine), elf::machine_name(wanted));
                    errors.push(format!("{name}: it is compiled for {found}, and the target is {wanted}"));
                }
                Some(_) => {}
                None => errors.push(format!("{name}: not an object file or a library of them")),
            },
        }
    }
    if errors.is_empty() { Ok(()) } else { Err(errors) }
}

/// Links an image, and checks that everything fits in its region, with
/// `stack` bytes of stack.
pub fn link(script: &Path, elf: &Path, objects: &[PathBuf], facts: &StackFacts, stack: u64) -> Result<(), Vec<String>> {
    let run = |script: &Path, more: &[&str]| {
        let mut linker = Command::new("ld.lld");
        // In a library, an object can need another one listed before it.
        linker.arg("-T").arg(script).arg("-o").arg(elf).args(more).arg("--orphan-handling=warn");
        linker.arg("--start-group").args(objects).arg("--end-group");
        linker.output().map_err(|e| vec![format!("ld.lld: {e}")])
    };
    let read = |elf: &Path| std::fs::read(elf).map_err(|e| vec![e.to_string()]);
    let output = run(script, &[])?;
    let text = String::from_utf8_lossy(&output.stderr).into_owned();
    let overflows = overflows(&text);
    if !overflows.is_empty() {
        // Linked with enough room, only to see what takes it: regions can
        // then cover one another.
        let larger = script.with_extension("larger.ld");
        let text = std::fs::read_to_string(script).map_err(|e| vec![e.to_string()])?;
        std::fs::write(&larger, with_room(&text, &overflows, facts)).map_err(|e| vec![e.to_string()])?;
        run(&larger, &["--no-check-sections"])?;
        let image = read(elf).unwrap_or_default();
        let message = |(region, extra): (&String, &u64)| match facts.regions.iter().find(|r| r.0 == *region) {
            Some((_, _, size)) => does_not_fit(facts, region, size + extra, stack, &image),
            None => format!("{region}: {extra} bytes too many"),
        };
        return Err(overflows.iter().map(message).collect());
    }
    if !output.status.success() {
        return Err(explain(&text).unwrap_or_else(|| vec![format!("ld.lld failed:\n{text}")]));
    }
    let image = read(elf)?;
    let Some(parsed) = Image::new(&image) else { return Err(vec!["the image cannot be read".into()]) };
    let strays = strays(&text, &parsed);
    if !strays.is_empty() {
        return Err(strays);
    }
    let Some(floor) = parsed.symbol("__stack_floor") else {
        return Err(vec!["the image has no __stack_floor".into()]);
    };
    // What the region holds below the stack; nothing when it holds only it.
    let (region, origin, available) = &facts.region;
    let used = floor.saturating_sub(*origin);
    if used + stack > *available {
        return Err(vec![does_not_fit(facts, region, used, stack, &image)]);
    }
    Ok(())
}

/// The bytes too many of each region, from the linker's errors: one for each
/// section after the end, the last one being the farthest.
fn overflows(text: &str) -> BTreeMap<String, u64> {
    let mut found = BTreeMap::new();
    for line in text.lines() {
        let Some((_, rest)) = line.split_once("will not fit in region '") else { continue };
        let Some((region, rest)) = rest.split_once("': overflowed by ") else { continue };
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        let extra: u64 = digits.parse().unwrap_or(0);
        let most = found.entry(region.to_string()).or_insert(0);
        *most = extra.max(*most);
    }
    found
}

/// A linker script whose regions hold what they did not.
fn with_room(script: &str, overflows: &BTreeMap<String, u64>, facts: &StackFacts) -> String {
    let mut out = String::new();
    for line in script.lines() {
        let grown = overflows.iter().find_map(|(region, extra)| {
            let size = facts.regions.iter().find(|r| r.0 == *region)?.2;
            let head = line.split_once("LENGTH = ")?.0;
            line.trim_start().starts_with(&format!("{region} (")).then(|| format!("{head}LENGTH = {:#x}", size + extra))
        });
        out += &grown.unwrap_or_else(|| line.to_string());
        out.push('\n');
    }
    out
}

/// `ram: 9000 bytes needed, 8192 available: 808 too many`, then what they
/// are, and the largest functions and variables among them.
fn does_not_fit(facts: &StackFacts, region: &str, used: u64, stack: u64, image: &[u8]) -> String {
    let (origin, available) = facts.regions.iter().find(|r| r.0 == region).map_or((0, 0), |r| (r.1, r.2));
    let holds_stack = facts.region.0 == region;
    let needed = used + if holds_stack { stack } else { 0 };
    let mut message = format!(
        "{region}: {needed} bytes needed, {available} available: {} too many",
        needed.saturating_sub(available)
    );
    if holds_stack {
        message += &format!(" (code and globals {used}, stack {stack})");
    }
    let image = Image::new(image);
    // Variables start with values kept beside the code.
    let sections = image.as_ref().and_then(|i| i.sections()).unwrap_or_default();
    let values = sections.iter().find(|s| s.name == ".data").map_or(0, |s| s.size);
    if facts.code_region == region && !holds_stack && values > 0 {
        message += &format!(" ({values} are the initial values of variables)");
    }
    let mut symbols: Vec<(u64, u64, String)> = image
        .and_then(|i| i.symbols())
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s.size > 0 && (origin..origin + used).contains(&s.value))
        .map(|s| (s.size, s.value, facts.names.get(&s.name).cloned().unwrap_or(s.name)))
        .collect();
    symbols.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    // Two names of the same place.
    symbols.dedup_by_key(|s| (s.0, s.1));
    let largest: Vec<String> = symbols.iter().take(3).map(|(size, _, name)| format!("{name} {size}")).collect();
    if !largest.is_empty() {
        message += &format!("\n  the largest: {}", largest.join(", "));
    }
    message
}

/// The sections of C code that the memory map does not place. The linker
/// says from which file each comes, and the image which ones take memory.
fn strays(text: &str, image: &Image) -> Vec<String> {
    let sections = image.sections().unwrap_or_default();
    let mut found: Vec<String> = Vec::new();
    for line in text.lines() {
        let Some((left, _)) = line.split_once(" is being placed in '") else { continue };
        let Some((file, section)) = left.trim_end_matches(')').rsplit_once(":(") else { continue };
        if !sections.iter().any(|s| s.name == section && s.allocated && s.size > 0) {
            continue;
        }
        let file = file.split_once("warning: ").map_or(file, |(_, file)| file);
        let help = match section {
            s if s.starts_with(".init_array") || s.starts_with(".ctors") => {
                "it holds constructors, which Jack's startup does not call".to_string()
            }
            _ => format!("the memory hook places it with a std.layout.Section named \"{section}\""),
        };
        let message = format!("{file}: its section {section} is in no region: {help}");
        if !found.contains(&message) {
            found.push(message);
        }
    }
    found
}

/// The names C code or an `extern` uses that nothing defines, and those that
/// two files define, from the errors of ld.lld or of the host's linker.
pub fn explain(text: &str) -> Option<Vec<String>> {
    let mut found: Vec<String> = Vec::new();
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        let name = |rest: &str| rest.trim_matches(['`', '\'', ' ']).to_string();
        let message = if let Some((_, rest)) =
            line.split_once("undefined symbol: ").or_else(|| line.split_once("undefined reference to "))
        {
            let name = name(rest);
            format!("{name} is defined nowhere: add the C file, the object or the library that has it, with --with")
        } else if let Some((_, rest)) = line.split_once("duplicate symbol: ") {
            // Then, for each: `>>> defined at f.c` or `>>> f.o:(...)`.
            let mut files = Vec::new();
            while let Some(place) = lines.next_if(|l| l.starts_with(">>>")) {
                let place = place.trim_start_matches(">>>").trim();
                let place = place.strip_prefix("defined at ").unwrap_or(place);
                if let Some((file, _)) = place.rsplit_once(":(") {
                    files.push(file.to_string());
                }
            }
            format!("{} is defined twice: in {}", name(rest), files.join(" and in "))
        } else if let Some((left, rest)) = line.split_once("multiple definition of ") {
            let file = left.trim_end_matches([':', ' ']).rsplit_once(":(").map_or(left, |(file, _)| file);
            let file = file.rsplit_once(": ").map_or(file, |(_, file)| file);
            format!("{} is defined twice, the second time in {file}", name(rest.split(';').next().unwrap_or(rest)))
        } else {
            continue;
        };
        if !found.contains(&message) {
            found.push(message);
        }
    }
    (!found.is_empty()).then_some(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linker_errors() {
        let lld = "ld.lld: error: undefined symbol: HAL_Init\n>>> referenced by a.c\n>>>   a.o:(f)\n\n\
                   ld.lld: error: duplicate symbol: twice\n>>> defined at b.c\n>>>            b.o:(twice)\n\
                   >>> defined at c.c\n>>>            lib.a(c.o):(.text+0x0)\n";
        let messages = explain(lld).unwrap();
        assert!(messages[0].starts_with("HAL_Init is defined nowhere"), "{messages:?}");
        assert_eq!(messages[1], "twice is defined twice: in b.o and in lib.a(c.o)");
        let gnu = "/usr/bin/ld: /tmp/a.o: in function `f':\na.c:(.text+0x5): undefined reference to `HAL_Init'\n\
                   /usr/bin/ld: b.o:(.text+0x0): multiple definition of `twice'; a.o:b.c:(.text+0x0): first defined here\n";
        let messages = explain(gnu).unwrap();
        assert!(messages[0].starts_with("HAL_Init is defined nowhere"), "{messages:?}");
        assert_eq!(messages[1], "twice is defined twice, the second time in b.o");
        assert_eq!(explain("ld.lld: error: something else"), None);
    }

    #[test]
    fn regions_that_overflow() {
        let text = "ld.lld: error: section '.data' will not fit in region 'ram': overflowed by 16 bytes\n\
                    ld.lld: error: section '.noinit' will not fit in region 'ram': overflowed by 4096 bytes\n\
                    ld.lld: error: section '.text' will not fit in region 'flash': overflowed by 1 bytes\n";
        assert_eq!(overflows(text), BTreeMap::from([("flash".into(), 1), ("ram".into(), 4096)]));
    }
}
