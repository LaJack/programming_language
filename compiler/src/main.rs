//! The `jackc` command.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use jackc::examples;
use jackc::parser::{Mode, parse};
use jackc::project::{Flags, takes_value};
use jackc::source::Source;

const USAGE: &str = "\
usage:
  jackc check DIR [OPTION]...
                           check the program in DIR, and report its errors
  jackc check FILE...      check the syntax of Jack modules on their own
  jackc examples [DIR]     check the reference's examples (default:
                           documentation/language_references)
  jackc build DIR [-o FILE] [OPTION]...
                           compile the program in DIR (main.jack is the
                           root) to C; for qemu-a72, a FILE ending in .elf
                           is the linked image, with its stack checked
  jackc run DIR [OPTION]...
                           build the program and run it: on this computer,
                           or on QEMU
  jackc lsp                serve an editor, on standard input and output
options:
  --with PATH              add the modules and the C files of another
                           directory, such as a board's, or one file: Jack,
                           C, an object (.o) or a library (.a)
  --target host|qemu-a72   what the program runs on (default: host)
  --option NAME[=VALUE]    define @build.options.NAME: true, false, an
                           integer or text; true without a value
  --unchecked              no checks of overflow, division and addresses
  --no-assertions          remove the assertions; --checked and --assertions
                           undo these two
  --soft-float             compute the formats of float(E, M) that the target
                           does not have in software; --no-soft-float undoes it
  --comptime-limit N       the calls and loop iterations of an evaluation at
                           compile time (default: 1000000)
The nearest jack.flags, in DIR or above, has options too: one a line, with
paths relative to that file. The command's own replace them. With --with or
--target on the command, the file is not read at all";

/// What follows the program's directory on the command line.
struct Options {
    dir: PathBuf,
    /// The modules and the C files that `--with` adds.
    modules: Vec<jackc::sema::SourceFile>,
    c: Vec<PathBuf>,
    output: Option<String>,
    setup: jackc::sema::ty::Setup,
}

impl Options {
    fn read(args: &[String]) -> Result<Options, ExitCode> {
        let dir = PathBuf::from(&args[0]);
        let mut output = None;
        let mut given: Vec<(&str, Option<&str>)> = Vec::new();
        let wrong = |message: String| {
            eprintln!("{message}\n{USAGE}");
            ExitCode::from(2)
        };
        let mut rest = args[1..].iter();
        while let Some(option) = rest.next() {
            let mut value = || rest.next().ok_or_else(|| wrong(format!("{option} takes a value")));
            if option == "-o" {
                output = Some(value()?.clone());
            } else {
                given.push((option, if takes_value(option) { Some(value()?) } else { None }));
            }
        }
        // They say what the program is made of: the file does not add to it.
        let whole = given.iter().any(|(option, _)| matches!(*option, "--with" | "--target"));
        let mut flags = match whole {
            true => Flags::default(),
            false => Flags::near(&dir).map_err(|e| report(&[e]))?.unwrap_or_default(),
        };
        let mut named = Vec::new();
        for (option, value) in given {
            flags.set(option, value, Path::new(""), &mut named).map_err(|e| {
                if e.starts_with("expected") { wrong(format!("unknown option {option}")) } else { report(&[e]) }
            })?;
        }
        Ok(Options {
            modules: flags.modules().map_err(|e| report(&e))?,
            c: flags.c_files().map_err(|e| report(&e))?,
            setup: flags.setup,
            dir,
            output,
        })
    }
}

fn main() -> ExitCode {
    jackc::with_stack(command)
}

fn command() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("check") if args.len() > 1 => check(&args[1..]),
        Some("examples") => run_examples(args.get(1).map(PathBuf::from)),
        Some("build") if args.len() > 1 => build(&args[1..]),
        Some("run") if args.len() > 1 => run(&args[1..]),
        Some("lsp") if args.len() == 1 => ExitCode::from(jackc::lsp::serve(std::io::stdin(), std::io::stdout()) as u8),
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// Prints a program's errors, then how many there are.
fn report(errors: &[String]) -> ExitCode {
    for error in errors {
        eprintln!("{error}");
    }
    if errors.len() > 1 {
        eprintln!("{} errors", errors.len());
    }
    ExitCode::FAILURE
}

fn check(files: &[String]) -> ExitCode {
    if Path::new(&files[0]).is_dir() {
        let options = match Options::read(files) {
            Ok(options) => options,
            Err(code) => return code,
        };
        return match jackc::build::check(&options.dir, options.modules, &options.setup) {
            Ok(()) => ExitCode::SUCCESS,
            Err(errors) => report(&errors),
        };
    }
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

fn build(args: &[String]) -> ExitCode {
    let Options { dir, modules, c, output, setup } = match Options::read(args) {
        Ok(options) => options,
        Err(code) => return code,
    };
    if let Some(file) = output.as_ref().filter(|o| o.ends_with(".elf")) {
        if setup.target != jackc::sema::ty::A72 {
            eprintln!("{file}: an image needs --target qemu-a72");
            return ExitCode::from(2);
        }
        let built = jackc::build::build_image(&dir, modules, &c, &setup.build)
            .and_then(|image| std::fs::copy(&image.elf, file).map(|_| image.stack).map_err(|e| vec![e.to_string()]));
        return match built {
            Ok(stack) => {
                println!("{file}: the stack takes at most {stack} bytes");
                ExitCode::SUCCESS
            }
            Err(errors) => report(&errors),
        };
    }
    match jackc::build::to_c(&dir, modules, setup) {
        Ok(generated) => {
            if generated.linker_script.is_some() {
                eprintln!("note: the stack, and assertions on @f.stack_size, are checked with -o FILE.elf only");
            }
            let output = output.unwrap_or_else(|| "out.c".into());
            if let Err(error) = std::fs::write(&output, generated.c) {
                eprintln!("{output}: {error}");
                return ExitCode::FAILURE;
            }
            if let Some(script) = generated.linker_script {
                let path = Path::new(&output).with_extension("ld");
                if let Err(error) = std::fs::write(&path, script) {
                    eprintln!("{}: {error}", path.display());
                    return ExitCode::FAILURE;
                }
            }
            ExitCode::SUCCESS
        }
        Err(errors) => report(&errors),
    }
}

fn run(args: &[String]) -> ExitCode {
    let options = match Options::read(args) {
        Ok(options) => options,
        Err(code) => return code,
    };
    if options.setup.target != jackc::sema::ty::HOST {
        eprintln!("running on QEMU: to stop it, press Ctrl-A, then X");
    }
    match jackc::build::run_here(&options.dir, options.modules, &options.c, &options.setup) {
        Ok(status) => ExitCode::from(status as u8),
        Err(errors) => report(&errors),
    }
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
