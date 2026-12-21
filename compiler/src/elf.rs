//! What the build reads of object files, libraries and images: ELF, and the
//! `ar` archives that hold it.

/// A section of a file for a 64-bit little-endian target.
pub struct Section {
    pub name: String,
    /// It takes memory in the running program.
    pub allocated: bool,
    pub address: u64,
    pub size: u64,
}

pub struct Symbol {
    pub name: String,
    pub value: u64,
    pub size: u64,
}

/// The images of the 64-bit targets.
pub struct Image<'a> {
    bytes: &'a [u8],
}

const MAGIC: &[u8] = b"\x7fELF";
const SYMBOLS: u64 = 2;
const ALLOCATED: u64 = 2;

impl<'a> Image<'a> {
    pub fn new(bytes: &'a [u8]) -> Option<Image<'a>> {
        // 64 bits, least significant byte first.
        (bytes.starts_with(MAGIC) && bytes.get(4..6)? == [2, 1]).then_some(Image { bytes })
    }

    /// The integer at a place, a header's and an offset in it. A file can be
    /// wrong: a place too far has nothing.
    fn at(&self, place: u64, offset: u64, size: usize) -> Option<u64> {
        self.int(usize::try_from(place.saturating_add(offset)).ok()?, size)
    }

    fn int(&self, at: usize, size: usize) -> Option<u64> {
        let bytes = self.bytes.get(at..at.checked_add(size)?)?;
        Some(bytes.iter().rev().fold(0, |v, b| v << 8 | *b as u64))
    }

    fn text(&self, names: u64, offset: u64) -> Option<String> {
        let rest = self.bytes.get(usize::try_from(names.saturating_add(offset)).ok()?..)?;
        let end = rest.iter().position(|b| *b == 0)?;
        Some(String::from_utf8_lossy(&rest[..end]).into_owned())
    }

    /// Where each section's header is.
    fn headers(&self) -> Option<Vec<u64>> {
        let (table, size, count) = (self.int(40, 8)?, self.int(58, 2)?, self.int(60, 2)?);
        Some((0..count).map(|i| table.saturating_add(i * size)).collect())
    }

    pub fn sections(&self) -> Option<Vec<Section>> {
        let headers = self.headers()?;
        let names = self.at(*headers.get(self.int(62, 2)? as usize)?, 24, 8)?;
        let section = |header: &u64| {
            Some(Section {
                name: self.text(names, self.at(*header, 0, 4)?)?,
                allocated: self.at(*header, 8, 8)? & ALLOCATED != 0,
                address: self.at(*header, 16, 8)?,
                size: self.at(*header, 32, 8)?,
            })
        };
        headers.iter().map(section).collect()
    }

    pub fn symbols(&self) -> Option<Vec<Symbol>> {
        let headers = self.headers()?;
        let mut symbols = Vec::new();
        for header in &headers {
            if self.at(*header, 4, 4)? != SYMBOLS {
                continue;
            }
            let (offset, length) = (self.at(*header, 24, 8)?, self.at(*header, 32, 8)?);
            let names = self.at(*headers.get(self.at(*header, 40, 4)? as usize)?, 24, 8)?;
            for at in (offset..offset.saturating_add(length)).step_by(24) {
                symbols.push(Symbol {
                    name: self.text(names, self.at(at, 0, 4)?)?,
                    value: self.at(at, 8, 8)?,
                    size: self.at(at, 16, 8)?,
                });
            }
        }
        Some(symbols)
    }

    /// The value of a symbol.
    pub fn symbol(&self, name: &str) -> Option<u64> {
        self.symbols()?.into_iter().find(|s| s.name == name).map(|s| s.value)
    }
}

/// The processor an object file is for, or a library's first object: ELF's
/// number for it. None when the file is something else.
pub fn machine(bytes: &[u8]) -> Option<u16> {
    let of = |object: &[u8]| {
        let number = object.get(18..20)?;
        let big = object[5] == 2;
        let pair = [number[0], number[1]];
        object.starts_with(MAGIC).then(|| if big { u16::from_be_bytes(pair) } else { u16::from_le_bytes(pair) })
    };
    let Some(mut rest) = bytes.strip_prefix(b"!<arch>\n") else { return of(bytes) };
    // Each member has a header of 60 bytes, and starts at an even place.
    while let Some(header) = rest.get(..60) {
        let size: usize = std::str::from_utf8(&header[48..58]).ok()?.trim().parse().ok()?;
        let member = rest.get(60..60usize.saturating_add(size))?;
        if let Some(found) = of(member) {
            return Some(found);
        }
        rest = rest.get(60 + size + size % 2..).unwrap_or_default();
    }
    None
}

/// How messages call a processor.
pub fn machine_name(machine: u16) -> String {
    match machine {
        3 => "x86".into(),
        40 => "32-bit Arm".into(),
        62 => "x86-64".into(),
        183 => "AArch64".into(),
        243 => "RISC-V".into(),
        other => format!("processor {other} of ELF"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(machine: u16) -> Vec<u8> {
        let mut bytes = vec![0; 64];
        bytes[..6].copy_from_slice(b"\x7fELF\x02\x01");
        bytes[18..20].copy_from_slice(&machine.to_le_bytes());
        bytes
    }

    #[test]
    fn machines() {
        assert_eq!(machine(&object(183)), Some(183));
        assert_eq!(machine(b"int main(void);"), None);
        let member = |name: &str, content: &[u8]| {
            let mut out = format!("{name:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n", 0, 0, 0, 644, content.len()).into_bytes();
            out.extend(content);
            out.extend(vec![b'\n'; content.len() % 2]);
            out
        };
        // The index comes first; its length is odd.
        let library = [b"!<arch>\n".to_vec(), member("/", b"abc"), member("a.o/", &object(62))].concat();
        assert_eq!(machine(&library), Some(62));
        assert_eq!(machine(b"!<arch>\n"), None);
    }

    /// Files cut short, or with wrong sizes, are refused and not followed.
    #[test]
    fn broken_files() {
        let mut bytes = object(183);
        bytes[40..48].copy_from_slice(&u64::MAX.to_le_bytes()[..]);
        bytes[60] = 3;
        for end in 0..bytes.len() {
            machine(&bytes[..end]);
            if let Some(image) = Image::new(&bytes[..end]) {
                let _ = (image.sections().is_some(), image.symbols().is_some());
            }
        }
    }
}
