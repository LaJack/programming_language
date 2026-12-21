//! Floats as text: what the compiler writes at compile time
//! (src/sema/text.rs) is what the program writes (runtime/jack.h).

use std::fmt::Write as _;
use std::process::{Command, Stdio};

use jackc::sema::text::float;

const PRINTER: &str = r#"
#include <stdio.h>
#include <stdint.h>
int main(void) {
    unsigned long long bits;
    unsigned exponent, mantissa;
    int decimals;
    uint8_t text[440];
    while (scanf("%llx %u %u %d", &bits, &exponent, &mantissa, &decimals) == 4) {
        fwrite(text, 1, jack_fmt_float(text, bits, exponent, mantissa, decimals), stdout);
        putchar('\n');
    }
    return 0;
}
"#;

fn values() -> Vec<(u64, u32, u32, Option<u32>)> {
    let mut out: Vec<_> = (0..=0xffffu64).map(|bits| (bits, 5, 10, None)).collect();
    out.extend((0..=0xffffu64).step_by(7).map(|bits| (bits, 5, 10, Some((bits % 9) as u32))));
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut random = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for i in 0..6000u32 {
        let (single, double) = (random() & 0xffff_ffff, random());
        // Short decimals, halfway cases, and powers of two.
        let round = (random() % 100_000) as f64 / [1.0, 8.0, 10.0, 100.0, 1e9][i as usize % 5];
        let power = f64::from_bits(random() & (0x7ff << 52));
        let decimals = (i % 3 == 0).then_some(i % 13);
        out.push((single, 8, 23, decimals));
        out.push(((round as f32).to_bits() as u64, 8, 23, decimals));
        out.push(((single >> 23 & 0xff) << 23, 8, 23, None));
        for x in [f64::from_bits(double), round, power] {
            out.push((x.to_bits(), 11, 52, decimals));
        }
    }
    out
}

#[test]
fn floats_read_the_same_in_the_program() {
    if Command::new("clang").arg("--version").output().is_err() {
        eprintln!("clang is not installed: nothing to compare with");
        return;
    }
    let dir = std::env::temp_dir().join(format!("jackc-formats-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let runtime = include_str!("../runtime/jack.h");
    let (source, program) = (dir.join("print.c"), dir.join("print"));
    std::fs::write(&source, format!("{runtime}\n{PRINTER}")).unwrap();
    let built =
        Command::new("clang").args(["-std=gnu11", "-O2", "-w", "-o"]).arg(&program).arg(&source).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));

    let values = values();
    let mut input = String::new();
    for (bits, exponent, mantissa, decimals) in &values {
        let _ = writeln!(input, "{bits:x} {exponent} {mantissa} {}", decimals.map_or(-1, |d| d as i32));
    }
    std::fs::write(dir.join("values"), input).unwrap();
    let values_file = std::fs::File::open(dir.join("values")).unwrap();
    let run = Command::new(&program).stdin(Stdio::from(values_file)).output().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let text = String::from_utf8_lossy(&run.stdout);
    assert_eq!(text.lines().count(), values.len());
    let mut wrong = Vec::new();
    for (line, &(bits, exponent, mantissa, decimals)) in text.lines().zip(&values) {
        let here = float(bits, exponent, mantissa, decimals);
        if here != line {
            wrong.push(format!("{bits:#x} ({exponent}, {mantissa}) {decimals:?}: {here}, and {line} in the program"));
        }
    }
    assert!(wrong.is_empty(), "{} differences:\n{}", wrong.len(), wrong[..wrong.len().min(20)].join("\n"));
}
