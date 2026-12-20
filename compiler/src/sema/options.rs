//! The options of a placeholder: `{value:08x}` (see "Formatted strings").

/// The longest width: what a 64-bit value takes in binary.
pub const WIDEST: u32 = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FormatOptions {
    /// Pads a number with zeros rather than spaces.
    pub zeros: bool,
    /// In bytes; 0 without one.
    pub width: u32,
    pub decimals: Option<u32>,
    /// `x` or `b`.
    pub base: Option<char>,
}

impl FormatOptions {
    /// A width and nothing else, or no option: what text takes.
    pub fn is_width(self) -> bool {
        self == FormatOptions { width: self.width, ..FormatOptions::default() }
    }

    /// `[0][width][.decimals][x|b]`; None when the text is something else.
    pub fn parse(text: &str) -> Option<FormatOptions> {
        let mut options = FormatOptions::default();
        let mut rest = text;
        let digits = |rest: &mut &str| -> Option<u32> {
            let end = rest.bytes().take_while(u8::is_ascii_digit).count();
            let (number, after) = rest.split_at(end);
            *rest = after;
            if number.is_empty() || number.len() > 3 { None } else { number.parse().ok() }
        };
        if rest.starts_with(|c: char| c.is_ascii_digit()) {
            options.zeros = rest.starts_with('0');
            options.width = digits(&mut rest)?;
            if options.width == 0 || options.width > WIDEST {
                return None;
            }
        }
        if let Some(after) = rest.strip_prefix('.') {
            rest = after;
            options.decimals = Some(digits(&mut rest).filter(|d| *d <= 99)?);
        }
        options.base = rest.chars().next().filter(|c| matches!(c, 'x' | 'b'));
        rest = &rest[options.base.is_some() as usize..];
        rest.is_empty().then_some(options)
    }
}

#[cfg(test)]
mod tests {
    use super::FormatOptions;

    #[test]
    fn options() {
        let some = |zeros, width, decimals, base| Some(FormatOptions { zeros, width, decimals, base });
        assert_eq!(FormatOptions::parse(""), some(false, 0, None, None));
        assert_eq!(FormatOptions::parse("10"), some(false, 10, None, None));
        assert_eq!(FormatOptions::parse("08x"), some(true, 8, None, Some('x')));
        assert_eq!(FormatOptions::parse("8.3"), some(false, 8, Some(3), None));
        assert_eq!(FormatOptions::parse(".0"), some(false, 0, Some(0), None));
        for wrong in ["0", "65", "1000", ".", "x8", "q", "8 ", "-8", ".100", "8.x"] {
            assert_eq!(FormatOptions::parse(wrong), None, "{wrong}");
        }
    }
}
