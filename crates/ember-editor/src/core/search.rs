//! Text search for the script editor and "find in files", and the
//! type-aware member queries behind code completion.
//!
//! The matcher lives in the core (not the GUI) so the editor's find bar,
//! find-in-files and the `script.find` RPC method agree on what a match is:
//! a literal, non-overlapping occurrence, optionally case-sensitive and
//! optionally a whole word (not touching letters, digits or `_`). Case
//! folding compares characters one by one, so byte offsets always refer to
//! the original text even where lower-casing would change lengths.

use std::collections::BTreeMap;

use ember_runtime::core::assets::{AssetSource, normalize_path};
use serde::Serialize;

use super::{EditorCore, EditorResult, invalid};

/// Longest accepted search query, in bytes.
pub const MAX_QUERY_LEN: usize = 1024;
/// Most matches [`EditorCore::find_in_scripts`] returns.
pub const MAX_FIND_RESULTS: usize = 5000;
/// Longest line excerpt stored with a match (longer lines are cut around
/// the match).
const MAX_EXCERPT: usize = 240;

/// How a query matches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct SearchOptions {
    /// Match upper/lower case exactly.
    pub case_sensitive: bool,
    /// Only matches that are whole words.
    pub whole_word: bool,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn chars_eq(a: char, b: char, case_sensitive: bool) -> bool {
    a == b || (!case_sensitive && a.to_lowercase().eq(b.to_lowercase()))
}

/// Byte ranges of the non-overlapping matches of `query` in `text`, in
/// order. An empty query matches nothing.
pub fn find_matches(text: &str, query: &str, opts: SearchOptions) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    if query.is_empty() || query.len() > MAX_QUERY_LEN {
        return out;
    }
    let q: Vec<char> = query.chars().collect();
    let ascii = text.is_ascii() && query.is_ascii();
    let mut from = 0usize;
    while from < text.len() {
        // Find the next candidate start quickly for exact ASCII queries.
        let Some((start, end)) = (if opts.case_sensitive {
            text[from..]
                .find(query)
                .map(|i| (from + i, from + i + query.len()))
        } else if ascii {
            find_ascii_ci(text.as_bytes(), query.as_bytes(), from).map(|i| (i, i + query.len()))
        } else {
            find_folded(text, &q, from)
        }) else {
            break;
        };
        let before_ok = !opts.whole_word || !text[..start].chars().next_back().is_some_and(is_word);
        let after_ok = !opts.whole_word || !text[end..].chars().next().is_some_and(is_word);
        if before_ok && after_ok {
            out.push((start, end));
            from = end;
        } else {
            // Retry one character further.
            from = start + text[start..].chars().next().map_or(1, char::len_utf8);
        }
    }
    out
}

/// Case-insensitive ASCII search from byte `from`.
fn find_ascii_ci(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.len() > hay.len() {
        return None;
    }
    (from..=hay.len() - needle.len())
        .find(|&i| hay[i..i + needle.len()].eq_ignore_ascii_case(needle))
}

/// Case-folded search over characters from byte `from`.
fn find_folded(text: &str, q: &[char], from: usize) -> Option<(usize, usize)> {
    for (i, _) in text[from..].char_indices() {
        let start = from + i;
        let mut end = start;
        let mut chars = text[start..].chars();
        let mut ok = true;
        for &qc in q {
            match chars.next() {
                Some(tc) if chars_eq(tc, qc, false) => end += tc.len_utf8(),
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            return Some((start, end));
        }
    }
    None
}

/// Replaces every match of `query` by `replacement`. Returns the new text
/// and the number of replacements.
pub fn replace_all(
    text: &str,
    query: &str,
    replacement: &str,
    opts: SearchOptions,
) -> (String, usize) {
    let matches = find_matches(text, query, opts);
    if matches.is_empty() {
        return (text.to_string(), 0);
    }
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for &(s, e) in &matches {
        out.push_str(&text[last..s]);
        out.push_str(replacement);
        last = e;
    }
    out.push_str(&text[last..]);
    (out, matches.len())
}

/// 1-based line and column (in characters) of byte `offset`.
pub fn line_col(text: &str, offset: usize) -> (usize, usize) {
    let offset = offset.min(text.len());
    let before = &text[..offset];
    let line = before.matches('\n').count() + 1;
    let line_start = before.rfind('\n').map_or(0, |p| p + 1);
    (line, text[line_start..offset].chars().count() + 1)
}

/// Line/column lookup for ascending offsets: carries the position forward
/// instead of rescanning the text for every match (files with thousands of
/// matches stay linear).
pub(crate) struct LineTracker<'a> {
    text: &'a str,
    pos: usize,
    line: usize,
    line_start: usize,
}

impl<'a> LineTracker<'a> {
    /// A tracker at the start of `text`.
    pub(crate) fn new(text: &'a str) -> Self {
        Self {
            text,
            pos: 0,
            line: 1,
            line_start: 0,
        }
    }

    /// Like [`line_col`]; cheapest when offsets do not decrease.
    pub(crate) fn line_col(&mut self, offset: usize) -> (usize, usize) {
        let offset = offset.min(self.text.len());
        if offset < self.pos {
            *self = Self::new(self.text);
        }
        let seg = &self.text[self.pos..offset];
        let newlines = seg.matches('\n').count();
        if newlines > 0 {
            self.line += newlines;
            self.line_start = self.pos + seg.rfind('\n').map_or(0, |p| p + 1);
        }
        self.pos = offset;
        (
            self.line,
            self.text[self.line_start..offset].chars().count() + 1,
        )
    }
}

/// One match of a find-in-files search.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ScriptMatch {
    /// Project-relative script path.
    pub path: String,
    /// 1-based line.
    pub line: usize,
    /// 1-based column (characters).
    pub col: usize,
    /// Length of the match in characters.
    pub len: usize,
    /// The line's text (trimmed; long lines are cut around the match).
    pub text: String,
    /// Character offset of the match within `text`.
    pub text_col: usize,
}

/// The excerpt of the line holding `start..end` and the match's character
/// offset in it.
fn excerpt(text: &str, start: usize, end: usize) -> (String, usize) {
    let line_start = text[..start].rfind('\n').map_or(0, |p| p + 1);
    let line_end = text[end..].find('\n').map_or(text.len(), |p| end + p);
    let line = &text[line_start..line_end];
    // Trim surrounding whitespace, but never into the match itself.
    let lead = (line.len() - line.trim_start().len()).min(start - line_start);
    let body = &line[lead..];
    let keep = body.trim_end().len().max(end - line_start - lead);
    let trimmed = &body[..keep];
    let col = text[line_start + lead..start].chars().count();
    if trimmed.chars().count() <= MAX_EXCERPT {
        return (trimmed.to_string(), col);
    }
    // Keep some context before the match.
    let skip = col.saturating_sub(40);
    let cut: String = trimmed.chars().skip(skip).take(MAX_EXCERPT).collect();
    (format!("…{cut}"), col - skip + 1)
}

impl EditorCore {
    /// Searches every script of the project for `query`. `overrides` maps
    /// script paths to unsaved editor text that replaces the file's. Results
    /// are ordered by path and position; the flag is `true` when more than
    /// `limit` (at most [`MAX_FIND_RESULTS`]) matches exist.
    pub fn find_in_scripts(
        &self,
        query: &str,
        opts: SearchOptions,
        overrides: &BTreeMap<String, String>,
        limit: usize,
    ) -> EditorResult<(Vec<ScriptMatch>, bool)> {
        if query.is_empty() {
            return Err(invalid("the search text is empty"));
        }
        if query.len() > MAX_QUERY_LEN {
            return Err(invalid(format!(
                "the search text is too long (at most {MAX_QUERY_LEN} bytes)"
            )));
        }
        let limit = limit.clamp(1, MAX_FIND_RESULTS);
        let mut paths: Vec<String> = self
            .assets
            .list()
            .into_iter()
            .filter(|p| p.ends_with(".spk") && !p.split('/').any(|s| s.starts_with('.')))
            .collect();
        for p in overrides.keys() {
            if p.ends_with(".spk") && !paths.contains(p) {
                paths.push(p.clone());
            }
        }
        paths.sort();
        let mut out = Vec::new();
        for path in paths {
            let disk;
            let text = match overrides.get(&path) {
                Some(t) => t.as_str(),
                None => {
                    match self.assets.read_string(&path) {
                        Ok(t) => disk = t,
                        Err(_) => continue,
                    }
                    disk.as_str()
                }
            };
            if text.len() > spark::MAX_SOURCE_LEN {
                continue;
            }
            let mut lines = LineTracker::new(text);
            for (s, e) in find_matches(text, query, opts) {
                if out.len() == limit {
                    return Ok((out, true));
                }
                let (line, col) = lines.line_col(s);
                let (excerpt, text_col) = excerpt(text, s, e);
                out.push(ScriptMatch {
                    path: path.clone(),
                    line,
                    col,
                    len: text[s..e].chars().count(),
                    text: excerpt,
                    text_col,
                });
            }
        }
        Ok((out, false))
    }

    /// The members available after the `.` that ends right before byte
    /// `offset` of `source` (the text of the script at `path`, possibly
    /// unsaved), as the type checker sees them. `None` when the receiver's
    /// type is unknown (or `offset` is not right after a dot).
    pub fn script_members_at(
        &self,
        path: &str,
        source: &str,
        offset: usize,
    ) -> EditorResult<Option<spark::MemberList>> {
        let path = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
        if source.len() > spark::MAX_SOURCE_LEN {
            return Err(invalid("the script is too large"));
        }
        if offset > source.len() || !source.is_char_boundary(offset) {
            return Err(invalid(format!(
                "offset {offset} is not a character position in the script"
            )));
        }
        Ok(self
            .checker
            .members_at(self.assets.as_ref(), &path, source, offset))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CI: SearchOptions = SearchOptions {
        case_sensitive: false,
        whole_word: false,
    };

    #[test]
    fn line_tracker_agrees_with_line_col() {
        let t = "ab\ncdé\n\n  x = 1\nlast";
        let offsets: Vec<usize> = (0..=t.len()).filter(|&i| t.is_char_boundary(i)).collect();
        let mut lt = LineTracker::new(t);
        for &o in &offsets {
            assert_eq!(lt.line_col(o), line_col(t, o), "offset {o}");
        }
        // Going backwards restarts correctly.
        assert_eq!(lt.line_col(1), (1, 2));
        assert_eq!(lt.line_col(usize::MAX), line_col(t, t.len()));
    }

    #[test]
    fn excerpts_never_trim_into_the_match() {
        let t = "fn a() {\n    let x = 1   \n}";
        // A match starting in the indentation.
        let s = t.find("  let").unwrap();
        let (text, col) = excerpt(t, s, s + 5);
        assert_eq!(&text.chars().skip(col).take(5).collect::<String>(), "  let");
        // A match ending in trailing whitespace.
        let s = t.find("1  ").unwrap();
        let (text, col) = excerpt(t, s, s + 3);
        assert_eq!(&text.chars().skip(col).take(3).collect::<String>(), "1  ");
        // Plain matches are trimmed as before.
        let s = t.find("x =").unwrap();
        assert_eq!(excerpt(t, s, s + 3), ("let x = 1".to_string(), 4));
    }

    #[test]
    fn matches_respect_case_and_words() {
        let t = "Speed speed SPEED speedy _speed";
        assert_eq!(find_matches(t, "speed", CI).len(), 5);
        let cs = SearchOptions {
            case_sensitive: true,
            ..CI
        };
        assert_eq!(
            find_matches(t, "speed", cs),
            vec![(6, 11), (18, 23), (26, 31)]
        );
        let ww = SearchOptions {
            whole_word: true,
            ..CI
        };
        assert_eq!(
            find_matches(t, "speed", ww),
            vec![(0, 5), (6, 11), (12, 17)]
        );
        // Non-overlapping.
        assert_eq!(find_matches("aaaa", "aa", CI), vec![(0, 2), (2, 4)]);
        assert!(find_matches("abc", "", CI).is_empty());
        assert!(find_matches("abc", "abcd", CI).is_empty());
    }

    #[test]
    fn unicode_folding_keeps_original_offsets() {
        // 'İ' lower-cases to two characters; offsets must still point into
        // the original text.
        let t = "İx ÉCOLE école";
        let m = find_matches(t, "école", CI);
        assert_eq!(m.len(), 2);
        for (s, e) in &m {
            assert!(t[*s..*e].to_lowercase() == "école");
        }
        let ww = SearchOptions {
            whole_word: true,
            ..CI
        };
        assert_eq!(find_matches("éa a", "a", ww), vec![(4, 5)]);
    }

    #[test]
    fn replace_all_counts_and_rewrites() {
        let (t, n) = replace_all(
            "hp = hp - 1 // hpx",
            "hp",
            "health",
            SearchOptions {
                whole_word: true,
                ..CI
            },
        );
        assert_eq!(n, 2);
        assert_eq!(t, "health = health - 1 // hpx");
        let (same, n) = replace_all("abc", "z", "y", CI);
        assert_eq!((same.as_str(), n), ("abc", 0));
    }

    #[test]
    fn line_and_column() {
        let t = "ab\ncdé\nf";
        assert_eq!(line_col(t, 0), (1, 1));
        assert_eq!(line_col(t, 3), (2, 1));
        assert_eq!(line_col(t, 7), (2, 4));
        assert_eq!(line_col(t, 99), (3, 2));
    }

    #[test]
    fn excerpts_are_trimmed_and_cut_around_the_match() {
        let t = "    let speed = 1   \nx";
        let (s, c) = excerpt(t, 8, 13);
        assert_eq!(s, "let speed = 1");
        assert_eq!(&s[c..c + 5], "speed");
        let long = format!("{}needle{}", "a".repeat(400), "b".repeat(400));
        let (s, c) = excerpt(&long, 400, 406);
        assert!(s.chars().count() <= MAX_EXCERPT + 1);
        let found: String = s.chars().skip(c).take(6).collect();
        assert_eq!(found, "needle");
    }

    #[test]
    fn find_in_scripts_uses_unsaved_text_and_limits() {
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        std::fs::create_dir_all(dir.path().join("scripts/.hidden")).unwrap();
        std::fs::write(dir.path().join("scripts/a.spk"), "var hp = 3\nhp += 1\n").unwrap();
        std::fs::write(dir.path().join("scripts/b.spk"), "// no match\n").unwrap();
        std::fs::write(dir.path().join("scripts/.hidden/c.spk"), "hp\n").unwrap();
        std::fs::write(dir.path().join("notes.txt"), "hp\n").unwrap();
        let none = BTreeMap::new();
        let (m, more) = core.find_in_scripts("hp", CI, &none, 100).unwrap();
        assert!(!more);
        let locs: Vec<(&str, usize, usize)> =
            m.iter().map(|m| (m.path.as_str(), m.line, m.col)).collect();
        assert_eq!(locs, vec![("scripts/a.spk", 1, 5), ("scripts/a.spk", 2, 1)]);
        assert_eq!(m[0].text, "var hp = 3");
        assert_eq!(m[0].text_col, 4);

        let mut unsaved = BTreeMap::new();
        unsaved.insert("scripts/b.spk".to_string(), "hp hp hp\n".to_string());
        let (m, _) = core.find_in_scripts("hp", CI, &unsaved, 100).unwrap();
        assert_eq!(m.iter().filter(|m| m.path == "scripts/b.spk").count(), 3);
        let (m, more) = core.find_in_scripts("hp", CI, &unsaved, 2).unwrap();
        assert!(more);
        assert_eq!(m.len(), 2);

        assert!(core.find_in_scripts("", CI, &none, 10).is_err());
        assert!(
            core.find_in_scripts(&"x".repeat(MAX_QUERY_LEN + 1), CI, &none, 10)
                .is_err()
        );
    }

    #[test]
    fn members_come_from_the_type_checker() {
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        let src = "fn on_update(dt: float) {\n    let targets = [self]\n    targets.\n}\n";
        let at = src.find("targets.\n").unwrap() + "targets.".len();
        let m = core
            .script_members_at("scripts/t.spk", src, at)
            .unwrap()
            .unwrap();
        assert_eq!(m.receiver_name, "[entity]");
        assert!(m.members.iter().any(|m| m.name == "len"));
        let src2 = "fn on_update(dt: float) {\n    self.\n}\n";
        let at = src2.find("self.").unwrap() + 5;
        let m = core
            .script_members_at("scripts/t.spk", src2, at)
            .unwrap()
            .unwrap();
        // The engine API: entity properties and methods.
        assert!(m.members.iter().any(|m| m.name == "position"));
        assert!(m.members.iter().any(|m| m.name == "look_at"));
        assert!(core.script_members_at("scripts/t.spk", "é", 1).is_err());
        assert!(core.script_members_at("../x.spk", "a.", 2).is_err());
    }
}
