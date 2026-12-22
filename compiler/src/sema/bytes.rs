//! `from` at compile time where it keeps the bytes: between a structure or
//! an array and bytes, bits or an integer, and between slices (see
//! "Conversions" and "Byte order"). A value goes through its bytes on the
//! target, which the generator knows how to write (`Checker::encode`).

use std::rc::Rc;

use super::eval::{Mode, Stop, Tv};
use super::ty::{Const, Ty};
use super::{Checker, TypeKind};
use crate::source::Span;

type R<T> = Result<T, Stop>;

/// Where a value is inside a word: the bytes of the word, then its first
/// bit, counted from the most significant one, and its width.
type Part = Option<(u64, u64, u64)>;

/// Whether every part of a value is known.
fn is_complete(value: &Const) -> bool {
    match value {
        Const::Unknown | Const::Undefined => false,
        Const::List(items) | Const::Struct(_, items) => items.iter().all(is_complete),
        Const::Member(_, _, Some(payload)) => is_complete(payload),
        _ => true,
    }
}

/// Whether an element is the same number in a type of the other kind, so
/// that a view of an array can change its type.
fn is_raw(ty: &Ty) -> bool {
    matches!(ty, Ty::Bits(_) | Ty::Int { signed: false, .. } | Ty::Char)
}

impl Checker<'_> {
    /// Whether `from` copies the bytes of a structure or an array.
    pub fn copies_bytes(&self, to: &Ty, from: &Ty) -> bool {
        let several = |t: &Ty| match t {
            Ty::Array(..) => true,
            Ty::Named(id) => self.types[*id].kind == TypeKind::Struct,
            _ => false,
        };
        several(to) || several(from)
    }

    pub fn copy_bytes(&mut self, to: &Ty, arg: &Tv, span: Span) -> R<Tv> {
        let size = self.layout(to).ok_or(Stop::Unknown)?.size as usize;
        let mut bytes = self.bytes_of(&arg.value, &arg.ty, size)?;
        if bytes.len() != size {
            return Err(Stop::Unknown);
        }
        // Between a word and its bits, the value is kept, not the bytes.
        let array = |t: &Ty| matches!(t, Ty::Array(..));
        if self.word_is_big(to) && !array(&arg.ty) || self.word_is_big(&arg.ty) && !array(to) {
            bytes.reverse();
        }
        Ok(Tv { value: self.value_from(&bytes, 0, None, to, false, span)?, ty: to.clone() })
    }

    /// The bytes of a value on the target; a literal takes `size` of them.
    fn bytes_of(&mut self, value: &Const, ty: &Ty, size: usize) -> R<Vec<u8>> {
        let (value, ty) = match (value, ty) {
            (Const::View(.., n), Ty::Slice(p)) => {
                let items = self.elements(value)?;
                (Const::List(Rc::new(items)), Ty::Array(Rc::new(p.to.clone()), *n as u64))
            }
            (Const::Int(_), Ty::IntLiteral) if size <= 8 => (value.clone(), Ty::Bits(size as u32 * 8)),
            _ => (value.clone(), ty.clone()),
        };
        if !is_complete(&value) {
            return Err(Stop::Unknown);
        }
        self.raw_bytes(&value, &ty).ok_or(Stop::Unknown)
    }

    /// The value whose bytes on the target these are, the reverse of
    /// `encode`: a type of `size` bytes at `at`, or a part of the word there.
    fn value_from(&mut self, bytes: &[u8], at: usize, part: Part, ty: &Ty, big: bool, span: Span) -> R<Const> {
        match ty {
            Ty::Array(of, n) => {
                let size = self.layout(of).ok_or(Stop::Unknown)?.size as usize;
                let mut items = Vec::new();
                for i in 0..*n {
                    // An array counts up from the lowest position of a word.
                    let (at, part) = match part {
                        // Elements smaller than a byte, over several bytes.
                        Some((1, _, width)) if width > 8 => {
                            let (byte, part) = super::layout::packed_element(i, width / n);
                            (at + byte, Some(part))
                        }
                        Some((word, start, width)) => {
                            let each = width / n;
                            (at, Some((word, start + width - (i + 1) * each, each)))
                        }
                        None => (at + i as usize * size, None),
                    };
                    items.push(self.value_from(bytes, at, part, of, big, span)?);
                }
                Ok(Const::List(Rc::new(items)))
            }
            Ty::Named(id) if self.types[*id].kind == TypeKind::Struct => {
                let id = *id;
                let layout = self.type_layout(id);
                let big = self.struct_big(id) || (part.is_some() && big);
                let word = self.types[id].backing.clone().and_then(|b| self.layout(&b)).map(|l| l.size);
                let mut fields = Vec::new();
                for (i, member) in self.members(id).into_iter().enumerate() {
                    let &(offset, width) = layout.fields.get(i).ok_or(Stop::Unknown)?;
                    let (at, part) = match (word, part) {
                        (Some(word), None) => (at, Some((word, offset, width))),
                        (Some(_), Some((word, start, _))) => (at, Some((word, start + offset, width))),
                        (None, _) if offset % 8 == 0 && width % 8 == 0 && !self.packs_elements(&member.ty) => {
                            (at + offset as usize / 8, None)
                        }
                        (None, _) => (at + offset as usize / 8, Some((1, offset % 8, width))),
                    };
                    fields.push(self.value_from(bytes, at, part, &member.ty, big, span)?);
                }
                Ok(Const::Struct(id, Rc::new(fields)))
            }
            _ => {
                let size = self.layout(ty).ok_or(Stop::Unknown)?.size;
                let (word, start, width) = part.unwrap_or((size, 0, size * 8));
                let read = bytes.get(at..at + word as usize).filter(|b| b.len() <= 8).ok_or(Stop::Unknown)?;
                let add = |raw: u64, byte: &u8| raw << 8 | *byte as u64;
                let raw = if big { read.iter().fold(0, add) } else { read.iter().rev().fold(0, add) };
                let after = (8 * word).checked_sub(start + width).ok_or(Stop::Unknown)?;
                let raw = (raw as u128 >> after) & ((1 << width) - 1);
                self.scalar_from(raw as i128, width as u32, ty, span)
            }
        }
    }

    fn scalar_from(&mut self, raw: i128, width: u32, ty: &Ty, span: Span) -> R<Const> {
        let bits = |raw: i128, width: u32| Tv { value: Const::Int(raw), ty: Ty::Bits(width) };
        match ty {
            Ty::Bool => Ok(Const::Bool(raw & 1 == 1)),
            Ty::Bits(n) => Ok(Const::Int(raw & ((1 << n) - 1))),
            Ty::Named(id) => match self.types[*id].backing.clone() {
                // Its values are those of its backing type, which can be signed.
                Some(backing) if self.types[*id].kind == TypeKind::Enum => {
                    let value = self.scalar_from(raw, width, &backing, span)?;
                    self.convert(ty, Tv { value, ty: backing }, span, Mode::Comptime).map(|tv| tv.value)
                }
                _ => Err(Stop::Unknown),
            },
            _ => self.convert(ty, bits(raw, width), span, Mode::Comptime).map(|tv| tv.value),
        }
    }

    /// `T[].from` and `str.from`: the same elements, with another type of
    /// the same width.
    pub fn view_as(&mut self, to: &Ty, arg: Tv, span: Span) -> R<Tv> {
        let element = |t: &Ty| match t {
            Ty::Slice(p) => p.to.clone(),
            Ty::Array(of, _) => (**of).clone(),
            Ty::Str | Ty::StringN(_) => Ty::Char,
            _ => Ty::Unknown,
        };
        let (from, wanted) = (element(&arg.ty), element(to));
        let kept = from == wanted || is_raw(&from) && is_raw(&wanted) && from.bit_width() == wanted.bit_width();
        let items = match arg.value {
            // A view of an array in a local: the array can still change.
            Const::View(..) if kept => return Ok(Tv { value: arg.value, ty: to.clone() }),
            // Of an array that does not change, a copy is as good.
            Const::View(..) if self.is_fixed(&arg.value) => self.elements(&arg.value)?,
            Const::View(..) => return Err(Stop::Unknown),
            Const::Str(_) if *to == Ty::Str => return Ok(Tv { value: arg.value, ty: Ty::Str }),
            Const::Str(text) => text.iter().map(|b| Const::Int(*b as i128)).collect(),
            Const::List(items) => (*items).clone(),
            _ => return Err(Stop::Unknown),
        };
        if *to == Ty::Str {
            let byte = |item: &Const| match item {
                Const::Int(v) => u8::try_from(v.rem_euclid(256)).ok(),
                _ => None,
            };
            let text: Option<Vec<u8>> = items.iter().map(byte).collect();
            return Ok(Tv { value: Const::Str(text.ok_or(Stop::Unknown)?), ty: Ty::Str });
        }
        let mut converted = Vec::new();
        for item in items {
            converted.push(if kept {
                item
            } else {
                let size = self.layout(&wanted).ok_or(Stop::Unknown)?.size as usize;
                let bytes = self.bytes_of(&item, &from, size)?;
                if bytes.len() != size {
                    return Err(Stop::Unknown);
                }
                self.value_from(&bytes, 0, None, &wanted, false, span)?
            });
        }
        Ok(Tv { value: Const::List(Rc::new(converted)), ty: to.clone() })
    }

    /// The bytes of a `str`, or of a view of bytes used as one.
    pub fn text_of(&self, value: &Const) -> R<Vec<u8>> {
        if let Const::Str(text) = value {
            return Ok(text.clone());
        }
        let byte = |item: &Const| match item {
            Const::Int(v) => u8::try_from(*v).map_err(|_| Stop::Unknown),
            _ => Err(Stop::Unknown),
        };
        self.elements(value)?.iter().map(byte).collect()
    }
}
