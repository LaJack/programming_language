//! Formatted strings at compile time (see "Formatted strings"). The same
//! text as runtime/jack.h writes in the program: tests/formats.rs compares
//! them.

use super::options::FormatOptions;
use super::ty::{round_to_format, value_of_bits};

/// An integer in a base, completed with zeros to a width, sign included.
pub fn integer(value: i128, base: u32, zeros: usize) -> String {
    let magnitude = value.unsigned_abs();
    let digits = match base {
        16 => format!("{magnitude:x}"),
        2 => format!("{magnitude:b}"),
        _ => magnitude.to_string(),
    };
    let sign = if value < 0 { "-" } else { "" };
    format!("{sign}{digits:0>width$}", width = zeros.saturating_sub(sign.len()))
}

/// A number, after the spaces that complete it: none are left to add after
/// zeros, except to an infinity or a NaN.
pub fn padded_number(text: String, options: FormatOptions) -> String {
    format!("{text:>width$}", width = options.width as usize)
}

/// A float completed with zeros to a width, after its sign; not `inf` nor
/// `nan`, which have no digits.
pub fn with_zeros(text: String, width: usize) -> String {
    if text.len() >= width || !text.ends_with(|c: char| c.is_ascii_digit()) {
        return text;
    }
    let (sign, digits) = if let Some(digits) = text.strip_prefix('-') { ("-", digits) } else { ("", &text[..]) };
    format!("{sign}{digits:0>width$}", width = width - sign.len())
}

/// Text, with the spaces that complete it to a width in bytes.
pub fn padded_text(mut text: Vec<u8>, options: FormatOptions) -> Vec<u8> {
    text.resize(text.len().max(options.width as usize), b' ');
    text
}

/// A float from its bits: with a number of decimals, or the shortest form
/// that reads back exactly, in this format.
pub fn float(bits: u64, exponent: u32, mantissa: u32, decimals: Option<u32>) -> String {
    let x = value_of_bits(bits, exponent, mantissa);
    if x.is_nan() {
        return "nan".into();
    }
    let sign = if x.is_sign_negative() { "-" } else { "" };
    let x = x.abs();
    if x.is_infinite() {
        return format!("{sign}inf");
    }
    if let Some(decimals) = decimals {
        return format!("{sign}{x:.*}", decimals as usize);
    }
    if x == 0.0 {
        return format!("{sign}0");
    }
    let scientific = match mantissa {
        52 => format!("{x:e}"),
        23 => format!("{:e}", x as f32),
        _ => shortest(x, exponent, mantissa),
    };
    let (number, power) = scientific.split_once('e').unwrap();
    let digits = number.replace('.', "");
    // The value is 0.d1d2d3... * 10^point.
    let point = power.parse::<i32>().unwrap() + 1;
    let count = digits.len() as i32;
    if !(-4..=17).contains(&point) {
        return format!("{sign}{number}e{}", point - 1);
    }
    if point <= 0 {
        return format!("{sign}0.{}{digits}", "0".repeat(-point as usize));
    }
    if count <= point {
        return format!("{sign}{digits}{}", "0".repeat((point - count) as usize));
    }
    let (whole, rest) = digits.split_at(point as usize);
    format!("{sign}{whole}.{rest}")
}

/// The shortest decimal, as `d.dde-3`, that rounds to `x` in a format
/// narrower than what Rust knows.
fn shortest(x: f64, exponent: u32, mantissa: u32) -> String {
    // Every digit: a value of so few bits has few.
    let exact = format!("{x:.60e}");
    let (number, power) = exact.split_once('e').unwrap();
    let digits: Vec<u8> = number.bytes().filter(u8::is_ascii_digit).collect();
    let mut power: i32 = power.parse().unwrap();
    for count in 1..=digits.len() {
        // The decimals of this length on each side of x.
        let below = String::from_utf8_lossy(&digits[..count]).parse::<u64>().unwrap();
        let text = |n: u64| format!("{n}e{}", power + 1 - count as i32);
        let value = |n: u64| text(n).parse::<f64>().unwrap();
        // The nearer one first; the upper one when they are as near.
        let up = digits.get(count).is_some_and(|d| *d >= b'5');
        let sides = if up { [below + 1, below] } else { [below, below + 1] };
        if let Some(n) = sides.into_iter().find(|n| round_to_format(value(*n), exponent, mantissa) == x) {
            let mut found = n.to_string();
            power += found.len() as i32 - count as i32;
            while found.len() > 1 && found.ends_with('0') {
                found.pop();
            }
            if found.len() > 1 {
                found.insert(1, '.');
            }
            return format!("{found}e{power}");
        }
    }
    exact
}
