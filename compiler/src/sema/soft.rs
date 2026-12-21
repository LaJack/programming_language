//! Arithmetic on any `float(E, M)` at compile time, exact then rounded once:
//! through `f64`, a result would be rounded twice. What the program computes
//! is in std/soft_float.jack, or in the processor; tests/soft_float.rs
//! compares them.

use super::ty::value_of_bits;

/// A format: its exponent and mantissa bits.
pub type Format = (u32, u32);

/// The formats the language has: those whose values an `f64` holds.
pub fn is_format(exponent: u64, mantissa: u64) -> bool {
    (2..=11).contains(&exponent) && (1..=52).contains(&mantissa)
}

/// A finite value, as significand * 2^exponent.
struct Number {
    negative: bool,
    significand: u128,
    exponent: i32,
}

fn number(x: f64) -> Number {
    let bits = x.to_bits();
    let (field, fraction) = ((bits >> 52 & 0x7ff) as i32, bits & ((1 << 52) - 1));
    let significand = if field == 0 { fraction } else { fraction | 1 << 52 };
    Number { negative: x.is_sign_negative(), significand: significand as u128, exponent: field.max(1) - 1075 }
}

/// The value of a format nearest to a number, a little larger when `more`;
/// ties to even.
fn round(x: Number, more: bool, (exponent, mantissa): Format) -> f64 {
    let sign = if x.negative { -1.0 } else { 1.0 };
    if x.significand == 0 {
        return 0.0 * sign;
    }
    let bias = (1i32 << (exponent - 1)) - 1;
    let largest = (1i32 << exponent) - 1;
    // The highest 1 at the top of 128 bits.
    let shift = x.significand.leading_zeros();
    let significand = x.significand << shift;
    let mut field = x.exponent - shift as i32 + 127 + bias;
    if field >= largest {
        return f64::INFINITY * sign;
    }
    let mut dropped = 127 - mantissa;
    if field < 1 {
        dropped += (1 - field) as u32;
        field = 1;
        if dropped > 128 {
            return 0.0 * sign;
        }
    }
    let kept = if dropped == 128 { 0 } else { significand >> dropped };
    let rest = if dropped == 128 { significand } else { significand << (128 - dropped) };
    let half = 1u128 << 127;
    let up = rest > half || rest == half && (more || kept & 1 == 1);
    let bits = ((field - 1) as u64) << mantissa;
    value_of_bits(bits + kept as u64 + up as u64, exponent, mantissa) * sign
}

pub fn add(a: f64, b: f64, format: Format) -> f64 {
    if !a.is_finite() || !b.is_finite() || a == 0.0 || b == 0.0 {
        return a + b;
    }
    let (x, y) = (number(a), number(b));
    let (high, low) = if x.exponent < y.exponent { (y, x) } else { (x, y) };
    // 74 bits below a significand of 53, and one for the carry.
    let distance = (high.exponent - low.exponent) as u32;
    let (left, moved) = (high.significand << 74, low.significand << 74);
    let right = if distance > 127 { 0 } else { moved >> distance };
    let lost = if distance > 127 { moved != 0 } else { right << distance != moved };
    let exponent = high.exponent - 74;
    if high.negative == low.negative {
        return round(Number { negative: high.negative, significand: left + right, exponent }, lost, format);
    }
    if left == right && !lost {
        return 0.0;
    }
    let larger = left > right;
    let difference = left.abs_diff(right) - lost as u128;
    round(Number { negative: high.negative == larger, significand: difference, exponent }, lost, format)
}

pub fn mul(a: f64, b: f64, format: Format) -> f64 {
    if !a.is_finite() || !b.is_finite() {
        return a * b;
    }
    let (x, y) = (number(a), number(b));
    let significand = x.significand * y.significand;
    round(Number { negative: x.negative != y.negative, significand, exponent: x.exponent + y.exponent }, false, format)
}

pub fn div(a: f64, b: f64, format: Format) -> f64 {
    if !a.is_finite() || !b.is_finite() || a == 0.0 || b == 0.0 {
        return a / b;
    }
    let (x, y) = (number(a), number(b));
    // The divisor is at most 53 bits: the quotient has 64 or more.
    let shift = x.significand.leading_zeros();
    let dividend = x.significand << shift;
    let number = Number {
        negative: x.negative != y.negative,
        significand: dividend / y.significand,
        exponent: x.exponent - shift as i32 - y.exponent,
    };
    round(number, dividend % y.significand != 0, format)
}

pub fn from_integer(n: i128, format: Format) -> f64 {
    round(Number { negative: n < 0, significand: n.unsigned_abs(), exponent: 0 }, false, format)
}

/// The value a decimal literal has in a format.
pub fn from_decimal(text: &str, format: Format) -> Option<f64> {
    let nearest: f64 = text.parse().ok()?;
    if format == (11, 52) || !nearest.is_finite() || nearest == 0.0 {
        return Some(nearest);
    }
    // The f64 just below the literal, and whether there is more.
    let order = compare_decimal(text, nearest)?;
    let below = if order == std::cmp::Ordering::Less { f64::from_bits(nearest.to_bits() - 1) } else { nearest };
    Some(round(number(below), order != std::cmp::Ordering::Equal, format))
}

/// Compares a positive decimal literal with a positive value, exactly.
fn compare_decimal(text: &str, x: f64) -> Option<std::cmp::Ordering> {
    // Digits, and where the point is: 0.DIGITS * 10^point.
    let parts = |text: &str| -> Option<(String, i64)> {
        let (number, power) = text.split_once(['e', 'E']).unwrap_or((text, "0"));
        let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
        let digits = format!("{whole}{fraction}");
        let start = digits.len() - digits.trim_start_matches('0').len();
        let point = whole.len() as i64 + power.parse::<i64>().ok()? - start as i64;
        Some((digits.trim_matches('0').to_string(), point))
    };
    // Every digit of an f64: it has at most 1074 decimals.
    let ((a, a_point), (b, b_point)) = (parts(text)?, parts(&format!("{x:.1074}"))?);
    Some(a_point.cmp(&b_point).then_with(|| a.cmp(&b)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const F16: Format = (5, 10);
    const F32: Format = (8, 23);
    const F64: Format = (11, 52);

    fn random(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    /// The same as the processor, for the formats it has.
    #[test]
    fn like_the_processor() {
        let same = |a: f64, b: f64| a.to_bits() == b.to_bits() || a.is_nan() && b.is_nan();
        let mut state = 0x1234_5678_9abc_def1;
        for i in 0..200_000 {
            let (p, mut q) = (random(&mut state), random(&mut state));
            // Exponents close to each other, and the smallest numbers.
            if i % 3 == 1 {
                q = q & !(0x7ff << 52) | p & (0x7f8 << 52);
            }
            let clear = if i % 5 == 0 { 0x7fe0_0000_0000_0000 } else { 0 };
            let (a, b) = (f64::from_bits(p & !clear), f64::from_bits(q & !clear));
            assert!(same(add(a, b, F64), a + b), "{a:e} + {b:e}");
            assert!(same(mul(a, b, F64), a * b), "{a:e} * {b:e}");
            assert!(same(div(a, b, F64), a / b), "{a:e} / {b:e}");
            let clear = if i % 5 == 0 { 0x7f00_0000 } else { 0 };
            let (x, y) = (f32::from_bits(p as u32 & !clear), f32::from_bits(q as u32 & !clear));
            let (c, d) = (x as f64, y as f64);
            assert!(same(add(c, d, F32), (x + y) as f64), "{x:e} + {y:e}");
            assert!(same(mul(c, d, F32), (x * y) as f64), "{x:e} * {y:e}");
            assert!(same(div(c, d, F32), (x / y) as f64), "{x:e} / {y:e}");
            let n = q as i64 >> (i % 64);
            assert_eq!((from_integer(n as i128, F32), from_integer(n as i128, F64)), (n as f32 as f64, n as f64));
        }
    }

    #[test]
    fn decimals() {
        let mut state = 0x9e37_79b9_7f4a_7c15;
        for _ in 0..3000 {
            let (digits, power) = (random(&mut state) >> (random(&mut state) % 50), random(&mut state) % 90);
            let text = format!("{digits}e{}", power as i64 - 60);
            assert_eq!(from_decimal(&text, F32), Some(text.parse::<f32>().unwrap() as f64), "{text}");
        }
        // Just above, on and below the middle of two values of an f32.
        let middle = "1.000000178813934326171875";
        assert_eq!(from_decimal(middle, F32), Some(1.0 + 2.0 * f32::EPSILON as f64));
        assert_eq!(from_decimal("1.0000001788139343261718749999999999999", F32), Some(1.0 + f32::EPSILON as f64));
        assert_eq!(from_decimal(&format!("{middle}0000000000000001"), F32), Some(1.0 + 2.0 * f32::EPSILON as f64));
        assert_eq!(from_decimal("65519.99999999999999999999", F16), Some(65504.0));
        assert_eq!(from_decimal("65520", F16), Some(f64::INFINITY));
        assert_eq!(from_decimal("0.1", (8, 7)), Some(0.10009765625));
    }
}
