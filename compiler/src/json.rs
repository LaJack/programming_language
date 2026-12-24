//! JSON, as the language server needs it.

use std::fmt::Write;

#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Number(f64),
    Text(String),
    List(Vec<Json>),
    Object(Vec<(String, Json)>),
}

pub fn text(s: impl Into<String>) -> Json {
    Json::Text(s.into())
}

pub fn number(n: usize) -> Json {
    Json::Number(n as f64)
}

pub fn object<const N: usize>(members: [(&str, Json); N]) -> Json {
    Json::Object(members.into_iter().map(|(name, value)| (name.to_string(), value)).collect())
}

impl Json {
    /// A member of an object; null when there is none.
    pub fn get(&self, name: &str) -> &Json {
        match self {
            Json::Object(members) => members.iter().find(|(n, _)| n == name).map_or(&Json::Null, |(_, v)| v),
            _ => &Json::Null,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Text(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_index(&self) -> Option<usize> {
        match self {
            Json::Number(n) if *n >= 0.0 => Some(*n as usize),
            _ => None,
        }
    }

    pub fn as_list(&self) -> &[Json] {
        match self {
            Json::List(items) => items,
            _ => &[],
        }
    }

    pub fn parse(text: &str) -> Option<Json> {
        let mut parser = Parser { bytes: text.as_bytes(), pos: 0 };
        let value = parser.value(0)?;
        parser.space();
        (parser.pos == text.len()).then_some(value)
    }
}

impl std::fmt::Display for Json {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Json::Null => f.write_str("null"),
            Json::Bool(b) => write!(f, "{b}"),
            Json::Number(n) => write!(f, "{n}"),
            Json::Text(s) => quote(s, f),
            Json::List(items) => {
                f.write_char('[')?;
                for (i, item) in items.iter().enumerate() {
                    write!(f, "{}{item}", if i > 0 { "," } else { "" })?;
                }
                f.write_char(']')
            }
            Json::Object(members) => {
                f.write_char('{')?;
                for (i, (name, value)) in members.iter().enumerate() {
                    f.write_str(if i > 0 { "," } else { "" })?;
                    quote(name, f)?;
                    write!(f, ":{value}")?;
                }
                f.write_char('}')
            }
        }
    }
}

fn quote(s: &str, f: &mut std::fmt::Formatter) -> std::fmt::Result {
    f.write_char('"')?;
    for c in s.chars() {
        match c {
            '"' => f.write_str("\\\"")?,
            '\\' => f.write_str("\\\\")?,
            '\n' => f.write_str("\\n")?,
            c if (c as u32) < 0x20 => write!(f, "\\u{:04x}", c as u32)?,
            c => f.write_char(c)?,
        }
    }
    f.write_char('"')
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Parser<'_> {
    fn space(&mut self) {
        while self.bytes.get(self.pos).is_some_and(|b| b" \t\r\n".contains(b)) {
            self.pos += 1;
        }
    }

    fn eat(&mut self, token: &str) -> Option<()> {
        self.space();
        self.bytes[self.pos..].starts_with(token.as_bytes()).then(|| self.pos += token.len())
    }

    fn value(&mut self, depth: usize) -> Option<Json> {
        self.space();
        if depth > 100 {
            return None;
        }
        match self.bytes.get(self.pos)? {
            b'n' => self.eat("null").map(|_| Json::Null),
            b't' => self.eat("true").map(|_| Json::Bool(true)),
            b'f' => self.eat("false").map(|_| Json::Bool(false)),
            b'"' => self.string().map(Json::Text),
            b'[' => {
                self.pos += 1;
                let mut items = Vec::new();
                if self.eat("]").is_some() {
                    return Some(Json::List(items));
                }
                loop {
                    items.push(self.value(depth + 1)?);
                    if self.eat(",").is_none() {
                        self.eat("]")?;
                        return Some(Json::List(items));
                    }
                }
            }
            b'{' => {
                self.pos += 1;
                let mut members = Vec::new();
                if self.eat("}").is_some() {
                    return Some(Json::Object(members));
                }
                loop {
                    self.space();
                    let name = self.string()?;
                    self.eat(":")?;
                    members.push((name, self.value(depth + 1)?));
                    if self.eat(",").is_none() {
                        self.eat("}")?;
                        return Some(Json::Object(members));
                    }
                }
            }
            _ => {
                let rest = &self.bytes[self.pos..];
                let end = rest.iter().position(|b| !b"+-.0123456789eE".contains(b)).unwrap_or(rest.len());
                self.pos += end;
                std::str::from_utf8(&rest[..end]).ok()?.parse().ok().map(Json::Number)
            }
        }
    }

    fn string(&mut self) -> Option<String> {
        if self.bytes.get(self.pos) != Some(&b'"') {
            return None;
        }
        self.pos += 1;
        let mut out = Vec::new();
        loop {
            let b = *self.bytes.get(self.pos)?;
            self.pos += 1;
            match b {
                b'"' => return String::from_utf8(out).ok(),
                b'\\' => {
                    let escape = *self.bytes.get(self.pos)?;
                    self.pos += 1;
                    let c = match escape {
                        b'n' => '\n',
                        b't' => '\t',
                        b'r' => '\r',
                        b'b' => '\x08',
                        b'f' => '\x0c',
                        b'u' => {
                            let first = self.unit()?;
                            if (0xd800..0xdc00).contains(&first) && self.eat("\\u").is_some() {
                                let second = self.unit()?;
                                char::decode_utf16([first, second]).next()?.unwrap_or('\u{fffd}')
                            } else {
                                char::from_u32(first as u32).unwrap_or('\u{fffd}')
                            }
                        }
                        other => other as char,
                    };
                    out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
                }
                b => out.push(b),
            }
        }
    }

    /// The four digits of `\u`.
    fn unit(&mut self) -> Option<u16> {
        let digits = std::str::from_utf8(self.bytes.get(self.pos..self.pos + 4)?).ok()?;
        self.pos += 4;
        u16::from_str_radix(digits, 16).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let source = r#" {"a": [1, -2.5, true, null, {}], "b" : "x\"\\\n\u00e9\ud83d\ude00é", "c":[]} "#;
        let value = Json::parse(source).unwrap();
        assert_eq!(value.get("b").as_str(), Some("x\"\\\né😀é"));
        assert_eq!(value.get("a").as_list().len(), 5);
        assert_eq!(value.get("z"), &Json::Null);
        assert_eq!(Json::parse(&value.to_string()), Some(value));
        for wrong in ["", "{", "[1,]", "{\"a\"}", "\"x", "tru", "1 2", "\"\\u12\""] {
            assert_eq!(Json::parse(wrong), None, "{wrong}");
        }
    }
}
