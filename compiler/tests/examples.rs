//! The reference's examples as the compiler's test suite (see
//! documentation/compiler_plan.md, "The test suite").

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jackc::{MILESTONE, examples};

fn examples_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../documentation/language_references")
}

/// tests/expected.txt: path to the milestone it became complete at.
fn expected() -> BTreeMap<String, u32> {
    let text = include_str!("expected.txt");
    text.lines()
        .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
        .map(|line| {
            let (milestone, path) = line.split_once(' ').expect("`milestone path`");
            (path.trim().to_string(), milestone.parse().expect("a milestone number"))
        })
        .collect()
}

/// tests/v3.txt: the examples that wait for a step of version 3.
fn waiting() -> Vec<&'static str> {
    let lines = include_str!("v3.txt").lines();
    lines.filter(|l| !l.is_empty() && !l.starts_with('#')).filter_map(|l| Some(l.split_once(' ')?.1)).collect()
}

#[test]
fn examples() {
    let dir = examples_dir();
    let files = examples::collect(&dir);
    assert!(files.len() > 100, "the examples are missing from {}", dir.display());
    let expected = expected();
    let waiting = waiting();
    let mut failures = Vec::new();
    let mut newly_complete = Vec::new();
    let mut seen = Vec::new();
    for path in &files {
        let report = examples::check_path(&dir, path).unwrap();
        let name = report.source.name.clone();
        seen.push(name.clone());
        if waiting.contains(&name.as_str()) {
            if report.is_complete() {
                failures.push(format!("{name} is complete: remove it from tests/v3.txt"));
            }
            continue;
        }
        for diag in &report.unexpected {
            failures.push(format!("unexpected error\n{}", diag.render(&report.source)));
        }
        for check in report.wrong_values() {
            let computed = examples::show_value(check.computed.as_ref().unwrap());
            failures.push(format!(
                "{name}:{}: the example states {:?}, the compiler computes {computed}",
                check.line, check.stated
            ));
        }
        match expected.get(&name) {
            Some(&milestone) if milestone <= MILESTONE => {
                for line in &report.pending {
                    failures.push(format!(
                        "{name}:{line}: this error is no longer reported\n  {}",
                        report.source.line_text(*line).trim()
                    ));
                }
            }
            _ if report.is_complete() => newly_complete.push(name),
            _ => {}
        }
    }
    for name in expected.keys() {
        if !seen.contains(name) {
            failures.push(format!("tests/expected.txt lists {name}, which is not an example"));
        }
    }
    for name in waiting {
        if !seen.iter().any(|s| s == name) {
            failures.push(format!("tests/v3.txt lists {name}, which is not an example"));
        }
    }
    if !newly_complete.is_empty() {
        println!("complete, and not yet in tests/expected.txt:");
        for name in newly_complete {
            println!("{MILESTONE} {name}");
        }
    }
    assert!(failures.is_empty(), "\n{}\n", failures.join("\n\n"));
}
