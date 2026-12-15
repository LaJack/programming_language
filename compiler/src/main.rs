//! The `jackc` command.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use jackc::examples;
use jackc::parser::{Mode, parse};
use jackc::source::Source;

const USAGE: &str = "\
usage:
  jackc check FILE...      parse Jack modules and report errors
  jackc examples [DIR]     check the reference's examples (default:
                           documentation/language_references)";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("check") if args.len() > 1 => check(&args[1..]),
        Some("examples") => run_examples(args.get(1).map(PathBuf::from)),
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn check(files: &[String]) -> ExitCode {
    let mut failed = false;
    for file in files {
        let text = match std::fs::read_to_string(file) {
            Ok(text) => text,
            Err(error) => {
                eprintln!("{file}: {error}");
                failed = true;
                continue;
            }
        };
        let source = Source::new(file.clone(), text);
        let mut diags = Vec::new();
        parse(&source.text, 0, source.text.len(), Mode::Module, &mut diags);
        for diag in &diags {
            eprintln!("{}", diag.render(&source));
        }
        failed |= !diags.is_empty();
    }
    if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

fn default_examples_dir() -> PathBuf {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    here.join("../documentation/language_references")
}

fn run_examples(dir: Option<PathBuf>) -> ExitCode {
    let dir = dir.unwrap_or_else(default_examples_dir);
    let files = examples::collect(&dir);
    if files.is_empty() {
        eprintln!("no examples under {}", dir.display());
        return ExitCode::FAILURE;
    }
    let (mut complete, mut unexpected, mut pending, mut undeclared) = (0, 0, 0, 0);
    let (mut values, mut wrong, mut unevaluated) = (0, 0, 0);
    for path in &files {
        let report = match examples::check_path(&dir, path) {
            Ok(report) => report,
            Err(error) => {
                eprintln!("{}: {error}", path.display());
                return ExitCode::FAILURE;
            }
        };
        for diag in &report.unexpected {
            println!("{}", diag.render(&report.source));
        }
        for check in report.wrong_values() {
            let computed = examples::show_value(check.computed.as_ref().unwrap());
            println!(
                "{}:{}: the example states {:?}, the compiler computes {computed}",
                report.source.name, check.line, check.stated
            );
        }
        values += report.values.len();
        wrong += report.wrong_values().count();
        for check in report.values.iter().filter(|v| v.computed.is_none()) {
            unevaluated += 1;
            if std::env::var_os("JACKC_PENDING").is_some() {
                println!("{}:{}: value not computed yet: {:?}", report.source.name, check.line, check.stated);
            }
        }
        if std::env::var_os("JACKC_PENDING").is_some() {
            for line in &report.pending {
                let text = report.source.line_text(*line);
                let expected = text.find("// error").map_or("", |at| &text[at + 3..]);
                println!("{}:{line}: {expected}", report.source.name);
            }
        }
        if std::env::var_os("JACKC_VERBOSE").is_some() {
            for (line, message) in &report.reported {
                let text = report.source.line_text(*line);
                let expected = text.find("// error").map_or("", |at| &text[at + 3..]);
                println!("{}:{line}: {message}\n    {expected}", report.source.name);
            }
        }
        unexpected += report.unexpected.len();
        undeclared += report.undeclared.len();
        if std::env::var_os("JACKC_UNDECLARED").is_some() {
            for diag in &report.undeclared {
                let line = report.source.line_of(diag.span.start);
                println!("{}:{line}: {}", report.source.name, diag.message);
            }
        }
        pending += report.pending.len();
        if report.is_complete() {
            complete += 1;
            if std::env::var_os("JACKC_LIST_COMPLETE").is_some() {
                println!("complete: {}", report.source.name);
            }
        }
    }
    println!(
        "{} examples: {complete} complete, {unexpected} unexpected errors, {pending} error lines pending, \
         {undeclared} undeclared names; {values} stated values: {wrong} wrong, {unevaluated} not computed yet",
        files.len()
    );
    if unexpected == 0 && wrong == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
