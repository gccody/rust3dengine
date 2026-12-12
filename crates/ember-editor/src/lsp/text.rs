//! Text positions, file URIs and edits as the Language Server Protocol
//! speaks them.
//!
//! The editor core works in byte offsets into UTF-8 text; LSP clients send
//! positions as a zero-based line and a character offset counted in UTF-16
//! code units (or in bytes, when both sides agree on `utf-8` during
//! `initialize`). Getting this wrong only shows with non-ASCII text — a
//! name after an `é` in a comment would be off by one — so every
//! conversion goes through [`LineIndex`], which clamps positions that do
//! not exist (past the end of a line or of the file) instead of failing.

use std::path::{Path, PathBuf};

/// How a position's `character` counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    /// UTF-16 code units (the protocol's default).
    Utf16,
    /// Bytes of UTF-8.
    Utf8,
}

/// A zero-based position.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Position {
    /// Line.
    pub line: u32,
    /// Offset in the line, in the [`Encoding`]'s units.
    pub character: u32,
}

impl Position {
    /// The position as protocol JSON.
    pub fn to_json(self) -> serde_json::Value {
        serde_json::json!({"line": self.line, "character": self.character})
    }

    /// Reads a protocol position (`None` when malformed).
    pub fn from_json(v: &serde_json::Value) -> Option<Self> {
        Some(Self {
            line: u32::try_from(v.get("line")?.as_u64()?).ok()?,
            character: u32::try_from(v.get("character")?.as_u64()?).ok()?,
        })
    }
}

/// Line starts of a text, for converting between byte offsets and
/// positions.
#[derive(Debug)]
pub struct LineIndex<'a> {
    text: &'a str,
    starts: Vec<usize>,
    encoding: Encoding,
}

impl<'a> LineIndex<'a> {
    /// Indexes `text`.
    pub fn new(text: &'a str, encoding: Encoding) -> Self {
        let mut starts = vec![0];
        starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
        Self {
            text,
            starts,
            encoding,
        }
    }

    /// The line's text without its line break (`\n` or `\r\n`).
    fn line(&self, line: usize) -> &'a str {
        let start = self.starts[line];
        let end = self
            .starts
            .get(line + 1)
            .map_or(self.text.len(), |next| next - 1);
        let s = &self.text[start..end];
        s.strip_suffix('\r').unwrap_or(s)
    }

    /// The byte offset of `pos`, clamped to the end of its line (and of
    /// the text).
    pub fn offset(&self, pos: Position) -> usize {
        let line = pos.line as usize;
        if line >= self.starts.len() {
            return self.text.len();
        }
        let start = self.starts[line];
        let text = self.line(line);
        let mut units = 0usize;
        for (i, c) in text.char_indices() {
            if units >= pos.character as usize {
                return start + i;
            }
            units += match self.encoding {
                Encoding::Utf16 => c.len_utf16(),
                Encoding::Utf8 => c.len_utf8(),
            };
        }
        start + text.len()
    }

    /// The position of byte `offset` (clamped to the text; an offset
    /// inside a character counts as that character's start).
    pub fn position(&self, offset: usize) -> Position {
        let offset = offset.min(self.text.len());
        let line = match self.starts.binary_search(&offset) {
            Ok(l) => l,
            Err(l) => l - 1,
        };
        let start = self.starts[line];
        let mut units = 0u32;
        for (i, c) in self.text[start..].char_indices() {
            if start + i >= offset || c == '\n' {
                break;
            }
            if start + i + c.len_utf8() > offset {
                break;
            }
            units += match self.encoding {
                Encoding::Utf16 => c.len_utf16() as u32,
                Encoding::Utf8 => c.len_utf8() as u32,
            };
        }
        Position {
            line: line as u32,
            character: units,
        }
    }

    /// A protocol range of the byte range `start..end`.
    pub fn range(&self, start: usize, end: usize) -> serde_json::Value {
        serde_json::json!({
            "start": self.position(start).to_json(),
            "end": self.position(end.max(start)).to_json(),
        })
    }

    /// The byte range of a protocol range (`None` when malformed).
    pub fn byte_range(&self, range: &serde_json::Value) -> Option<(usize, usize)> {
        let a = self.offset(Position::from_json(range.get("start")?)?);
        let b = self.offset(Position::from_json(range.get("end")?)?);
        Some((a.min(b), a.max(b)))
    }

    /// The byte offset where 1-based `line` starts (the end of the text
    /// for lines past it).
    pub fn line_start(&self, line: usize) -> usize {
        line.checked_sub(1)
            .and_then(|l| self.starts.get(l))
            .copied()
            .unwrap_or(self.text.len())
    }
}

/// The byte offset of the character with index `chars` (the end of the
/// text when there are fewer).
pub fn char_to_byte(text: &str, chars: usize) -> usize {
    text.char_indices()
        .nth(chars)
        .map_or(text.len(), |(i, _)| i)
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// The local path of a `file:` URI (`None` for other schemes or invalid
/// escapes). `file:///c%3A/x.spk` becomes `c:/x.spk` on Windows.
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    // `file://host/path`: only the local host is ours.
    let rest = match rest.find('/') {
        Some(0) => rest,
        Some(i) if &rest[..i] == "localhost" => &rest[i..],
        _ => return None,
    };
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let h = hex(*bytes.get(i + 1)?)?;
            let l = hex(*bytes.get(i + 2)?)?;
            out.push(h * 16 + l);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let mut s = String::from_utf8(out).ok()?;
    // `/c:/Users/...`: a Windows drive path.
    let b = s.as_bytes();
    if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
        s.remove(0);
    }
    if s.contains('\0') {
        return None;
    }
    Some(PathBuf::from(s))
}

/// The `file:` URI of an absolute path, with every byte outside the
/// unreserved set (and `/`) escaped.
pub fn path_to_uri(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let mut out = String::from("file://");
    if !s.starts_with('/') {
        out.push('/');
    }
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The smallest single edit turning `old` into `new`: the byte range of
/// `old` that changes and its replacement (both cut at character
/// boundaries).
pub fn minimal_edit(old: &str, new: &str) -> (usize, usize, String) {
    let mut prefix = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    while !old.is_char_boundary(prefix) || !new.is_char_boundary(prefix) {
        prefix -= 1;
    }
    let max_suffix = (old.len() - prefix).min(new.len() - prefix);
    let mut suffix = old
        .bytes()
        .rev()
        .zip(new.bytes().rev())
        .take(max_suffix)
        .take_while(|(a, b)| a == b)
        .count();
    while !old.is_char_boundary(old.len() - suffix) || !new.is_char_boundary(new.len() - suffix) {
        suffix -= 1;
    }
    (
        prefix,
        old.len() - suffix,
        new[prefix..new.len() - suffix].to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_positions_count_code_units() {
        let text = "let é = 1\n// 😀 x\r\nend";
        let ix = LineIndex::new(text, Encoding::Utf16);
        let x = text.find('x').unwrap();
        let p = ix.position(x);
        // `// ` (3) + the emoji (2 UTF-16 units) + space.
        assert_eq!((p.line, p.character), (1, 6));
        assert_eq!(ix.offset(p), x);
        let eq = text.find('=').unwrap();
        assert_eq!(ix.position(eq).character, 6);
        // Past the end of a line clamps to its end (before `\r\n`).
        let end1 = ix.offset(Position {
            line: 1,
            character: 99,
        });
        assert_eq!(&text[end1..end1 + 2], "\r\n");
        assert_eq!(
            ix.offset(Position {
                line: 9,
                character: 0
            }),
            text.len()
        );
        let ix8 = LineIndex::new(text, Encoding::Utf8);
        assert_eq!(ix8.position(x).character, 8);
        assert_eq!(ix8.offset(ix8.position(x)), x);
    }

    #[test]
    fn file_uris_round_trip() {
        let p = Path::new("/home/me/My Game/scripts/plàyer.spk");
        let uri = path_to_uri(p);
        assert_eq!(
            uri,
            "file:///home/me/My%20Game/scripts/pl%C3%A0yer.spk".to_string()
        );
        assert_eq!(uri_to_path(&uri).unwrap(), p);
        assert_eq!(
            uri_to_path("file:///c%3A/Users/x.spk").unwrap(),
            PathBuf::from("c:/Users/x.spk")
        );
        assert!(uri_to_path("untitled:Untitled-1").is_none());
        assert!(uri_to_path("file://server/share/x.spk").is_none());
        assert!(uri_to_path("file:///bad%2").is_none());
        assert!(uri_to_path("file:///nul%00.spk").is_none());
    }

    #[test]
    fn minimal_edits_cover_only_the_change() {
        assert_eq!(
            minimal_edit("let speed = 1", "let speeds = 1"),
            (9, 9, "s".into())
        );
        assert_eq!(minimal_edit("abc", "abc"), (3, 3, String::new()));
        assert_eq!(minimal_edit("a\nb\nc", "a\nc"), (2, 4, String::new()));
        // Never splits a character.
        let (a, b, r) = minimal_edit("xéy", "xèy");
        assert_eq!((a, b, r.as_str()), (1, 3, "è"));
    }
}
