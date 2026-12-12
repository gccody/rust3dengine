//! Text search for the script editor and "find in files", and the
//! type-aware member queries behind code completion.
//!
//! The matcher lives in the core (not the GUI) so the editor's find bar,
//! find-in-files and the `script.find` RPC method agree on what a match is:
//! a literal, non-overlapping occurrence, optionally case-sensitive and
//! optionally a whole word (not touching letters, digits, `_` or combining
//! marks). Case-insensitive search lower-cases text and query once and maps
//! positions back, so byte offsets always refer to the original text even
//! where lower-casing changes lengths, and search stays linear.

use std::collections::{BTreeMap, HashMap};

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

/// Letters, digits, `_` and combining marks (so `é` written as `e` +
/// U+0301 is one word, not a word boundary after the `e`).
fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || is_combining_mark(c)
}

/// Combining marks (Unicode categories Mn and Mc) of the blocks scripts are
/// likely to contain. `char` has no category query without a Unicode table
/// crate; these ranges cover the combining diacritics of Latin, Greek,
/// Cyrillic, Hebrew, Arabic and the Indic scripts, and the variation
/// selectors.
fn is_combining_mark(c: char) -> bool {
    matches!(c,
        '\u{0300}'..='\u{036F}'   // combining diacritical marks
        | '\u{0483}'..='\u{0489}' // Cyrillic
        | '\u{0591}'..='\u{05BD}' | '\u{05BF}' | '\u{05C1}'..='\u{05C2}'
        | '\u{05C4}'..='\u{05C5}' | '\u{05C7}' // Hebrew points
        | '\u{0610}'..='\u{061A}' | '\u{064B}'..='\u{065F}' | '\u{0670}'
        | '\u{06D6}'..='\u{06DC}' | '\u{06DF}'..='\u{06E4}' | '\u{06E7}'..='\u{06E8}'
        | '\u{06EA}'..='\u{06ED}' // Arabic marks
        | '\u{0900}'..='\u{0903}' | '\u{093A}'..='\u{094F}' | '\u{0951}'..='\u{0957}'
        | '\u{0962}'..='\u{0963}' // Devanagari
        | '\u{0981}'..='\u{0983}' | '\u{09BC}'..='\u{09D7}' // Bengali
        | '\u{0E31}' | '\u{0E34}'..='\u{0E3A}' | '\u{0E47}'..='\u{0E4E}' // Thai
        | '\u{1AB0}'..='\u{1AFF}' // combining diacritical marks extended
        | '\u{1DC0}'..='\u{1DFF}' // combining diacritical marks supplement
        | '\u{200C}'..='\u{200D}' // zero-width (non-)joiner, inside words
        | '\u{20D0}'..='\u{20FF}' // combining marks for symbols
        | '\u{3099}'..='\u{309A}' // kana voicing marks
        | '\u{FE00}'..='\u{FE0F}' // variation selectors
        | '\u{FE20}'..='\u{FE2F}' // combining half marks
    )
}

/// `text` lower-cased once for case-insensitive search, with the way back
/// to the original's byte offsets. Lower-casing can change lengths (`İ` is
/// two characters lower-cased), so `bounds` lists (folded offset, original
/// offset) at every character boundary; pure ASCII text keeps its offsets
/// and needs no table.
struct Folded {
    text: String,
    bounds: Option<Vec<(usize, usize)>>,
}

impl Folded {
    fn new(text: &str) -> Self {
        if text.is_ascii() {
            return Self {
                text: text.to_ascii_lowercase(),
                bounds: None,
            };
        }
        let mut folded = String::with_capacity(text.len());
        let mut bounds = Vec::with_capacity(text.len() + 1);
        for (i, c) in text.char_indices() {
            bounds.push((folded.len(), i));
            folded.extend(c.to_lowercase());
        }
        bounds.push((folded.len(), text.len()));
        Self {
            text: folded,
            bounds: Some(bounds),
        }
    }

    /// The original offset of folded offset `at`, if `at` is the start of
    /// an original character (or the end of the text).
    fn original(&self, at: usize) -> Option<usize> {
        match &self.bounds {
            None => Some(at),
            Some(b) => b
                .binary_search_by_key(&at, |&(f, _)| f)
                .ok()
                .map(|i| b[i].1),
        }
    }
}

/// Is the normalized `path` a project script (a `.spk` file that is not in
/// a hidden folder such as `.ember`)?
pub fn is_project_script(path: &str) -> bool {
    path.ends_with(".spk") && !path.split('/').any(|s| s.starts_with('.'))
}

/// Byte ranges of the non-overlapping matches of `query` in `text`, in
/// order. An empty query matches nothing.
///
/// Linear in the text: case-insensitive search lower-cases the text and the
/// query once and runs the standard substring search over the result, then
/// maps match positions back to the original text.
pub fn find_matches(text: &str, query: &str, opts: SearchOptions) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    if query.is_empty() || query.len() > MAX_QUERY_LEN {
        return out;
    }
    let whole_word_ok = |start: usize, end: usize| {
        !opts.whole_word
            || (!text[..start].chars().next_back().is_some_and(is_word)
                && !text[end..].chars().next().is_some_and(is_word))
    };
    if opts.case_sensitive {
        let mut from = 0usize;
        while let Some(i) = text[from..].find(query) {
            let (start, end) = (from + i, from + i + query.len());
            if whole_word_ok(start, end) {
                out.push((start, end));
                from = end;
            } else {
                from = start + text[start..].chars().next().map_or(1, char::len_utf8);
            }
        }
        return out;
    }
    let folded = Folded::new(text);
    // Character by character, exactly like the text (`str::to_lowercase`
    // would treat a final `Σ` differently).
    let q: String = query.chars().flat_map(char::to_lowercase).collect();
    let hay = folded.text.as_str();
    let mut from = 0usize;
    while let Some(i) = hay[from..].find(q.as_str()) {
        let (fs, fe) = (from + i, from + i + q.len());
        // A match must start and end on whole original characters.
        let range = folded.original(fs).zip(folded.original(fe));
        match range {
            Some((start, end)) if whole_word_ok(start, end) => {
                out.push((start, end));
                from = fe;
            }
            _ => from = fs + hay[fs..].chars().next().map_or(1, char::len_utf8),
        }
    }
    out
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
    /// [`script_hash`] of the text searched (for
    /// [`EditorCore::replace_in_scripts`] to refuse a file changed since).
    pub hash: String,
}

/// The content hash of a script's text as searches and replacements
/// compare it (16 hex digits).
pub fn script_hash(text: &str) -> String {
    format!("{:016x}", super::content_hash(text.as_bytes()))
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
        let mut paths = self.script_paths();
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
                    match self.read_script_bounded(&path) {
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
            let hash = script_hash(text);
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
                    hash: hash.clone(),
                });
            }
        }
        Ok((out, false))
    }

    /// Every script of the project (`.spk` files outside hidden folders),
    /// in no particular order.
    pub fn script_paths(&self) -> Vec<String> {
        self.assets
            .list()
            .into_iter()
            .filter(|p| is_project_script(p))
            .collect()
    }

    /// The text of the script at `path` (project-relative) on disk,
    /// refusing files over [`spark::MAX_SOURCE_LEN`] before reading them.
    pub fn read_script_bounded(&self, path: &str) -> EditorResult<String> {
        let path = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
        let too_large = || {
            invalid(format!(
                "{path} is too large (at most {} bytes)",
                spark::MAX_SOURCE_LEN
            ))
        };
        if self
            .assets
            .size(&path)
            .is_some_and(|n| n > spark::MAX_SOURCE_LEN as u64)
        {
            return Err(too_large());
        }
        let text = self
            .assets
            .read_string(&path)
            .map_err(|e| invalid(format!("{path}: {e}")))?;
        if text.len() > spark::MAX_SOURCE_LEN {
            return Err(too_large());
        }
        Ok(text)
    }

    /// The members available after the `.` that ends right before byte
    /// `offset` of `source` (the text of the script at `path`, possibly
    /// unsaved), as the type checker sees them. `overrides` maps script
    /// paths to unsaved editor text used instead of the file when an
    /// `import` is resolved. `None` when the receiver's type is unknown (or
    /// `offset` is not right after a dot).
    pub fn script_members_at(
        &self,
        path: &str,
        source: &str,
        offset: usize,
        overrides: &HashMap<String, String>,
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
        if ember_runtime::export::is_editor_only(&path) {
            return Ok(self.plugin_members_at(&path, source, offset, overrides));
        }
        Ok(self
            .checker
            .members_at_with(self.assets.as_ref(), overrides, &path, source, offset))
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
            .script_members_at("scripts/t.spk", src, at, &HashMap::new())
            .unwrap()
            .unwrap();
        assert_eq!(m.receiver_name, "[entity]");
        assert!(m.members.iter().any(|m| m.name == "len"));
        let src2 = "fn on_update(dt: float) {\n    self.\n}\n";
        let at = src2.find("self.").unwrap() + 5;
        let m = core
            .script_members_at("scripts/t.spk", src2, at, &HashMap::new())
            .unwrap()
            .unwrap();
        // The engine API: entity properties and methods.
        assert!(m.members.iter().any(|m| m.name == "position"));
        assert!(m.members.iter().any(|m| m.name == "look_at"));
        let none = HashMap::new();
        assert!(
            core.script_members_at("scripts/t.spk", "é", 1, &none)
                .is_err()
        );
        assert!(core.script_members_at("../x.spk", "a.", 2, &none).is_err());
    }

    #[test]
    fn imports_resolve_against_unsaved_buffers() {
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        std::fs::create_dir_all(dir.path().join("scripts")).unwrap();
        std::fs::write(dir.path().join("scripts/util.spk"), "const OLD = 1\n").unwrap();
        let src = "import \"scripts/util.spk\"\nfn on_start() {\n    print(util.)\n}\n";
        let at = src.find("util.)").unwrap() + 5;
        let names = |o: &HashMap<String, String>| -> Vec<String> {
            let m = core
                .script_members_at("scripts/main.spk", src, at, o)
                .unwrap()
                .unwrap();
            m.members.into_iter().map(|m| m.name).collect()
        };
        assert_eq!(names(&HashMap::new()), vec!["OLD"]);
        let mut unsaved = HashMap::new();
        unsaved.insert(
            "scripts/util.spk".to_string(),
            "const OLD = 1\nfn fresh() {\n}\n".to_string(),
        );
        assert_eq!(names(&unsaved), vec!["OLD", "fresh"]);
    }

    #[test]
    fn case_folding_is_per_character_and_maps_back() {
        // A final sigma folds like any other sigma, in text and query.
        let t = "ΟΔΟΣ οδοσ";
        let m = find_matches(t, "ΟΔΟΣ", CI);
        assert_eq!(m.len(), 2, "{m:?}");
        assert_eq!(&t[m[1].0..m[1].1], "οδοσ");
        // A match cannot start inside the folding of one character: "i̇"
        // is how 'İ' lower-cases, and "\u{307}" alone is half of it.
        let t = "İ x\u{307}";
        assert_eq!(find_matches(t, "\u{307}", CI), vec![(4, 6)]);
        // Long texts: matches are found everywhere, offsets stay right.
        let long = "é_Speed ".repeat(20_000);
        let m = find_matches(&long, "SPEED", CI);
        assert_eq!(m.len(), 20_000);
        assert!(m.iter().all(|&(s, e)| &long[s..e] == "Speed"));
        let ascii = "x_Speed ".repeat(20_000);
        assert_eq!(find_matches(&ascii, "sPeEd", CI).len(), 20_000);
    }

    #[test]
    fn combining_marks_are_part_of_words() {
        let ww = SearchOptions {
            whole_word: true,
            ..CI
        };
        // "café" spelled with a combining acute accent is one word.
        assert_eq!(find_matches("cafe\u{301} cafe", "cafe", ww), vec![(7, 11)]);
        assert!(find_matches("a\u{301}", "a", ww).is_empty());
        assert!(is_word('\u{301}') && is_word('\u{93F}') && !is_word('-'));
    }

    #[test]
    fn oversized_scripts_are_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        std::fs::create_dir_all(dir.path().join("scripts")).unwrap();
        std::fs::write(dir.path().join("scripts/a.spk"), "hp\n").unwrap();
        let big = std::fs::File::create(dir.path().join("scripts/big.spk")).unwrap();
        big.set_len(spark::MAX_SOURCE_LEN as u64 + 1).unwrap();
        let err = core.read_script_bounded("scripts/big.spk").unwrap_err();
        assert!(err.to_string().contains("too large"), "{err}");
        assert_eq!(core.read_script_bounded("scripts/a.spk").unwrap(), "hp\n");
        assert!(core.read_script_bounded("../x.spk").is_err());
        // Find in files skips it (the zeros would not match anyway; the
        // point is that it is not read).
        let (m, _) = core
            .find_in_scripts("hp", CI, &BTreeMap::new(), 10)
            .unwrap();
        assert_eq!(m.len(), 1);
    }
}
