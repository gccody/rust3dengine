//! Find & replace in the script editor: the find bar's state and the text
//! operations behind it (next/previous match, replace one, replace all).
//!
//! Matching itself is [`crate::core::find_matches`], shared with "find in
//! files" and the `script.find` RPC method, so all three agree. Everything
//! here works on byte offsets of the document text and is unit tested; the
//! script editor only draws the bar and moves the cursor.

use std::sync::Arc;

use crate::core::{SearchOptions, find_matches, replace_all};

/// The find bar of one script document.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FindState {
    /// Text to find.
    pub query: String,
    /// Replacement text.
    pub replacement: String,
    /// The replace row is visible (Ctrl+H).
    pub show_replace: bool,
    /// Match case.
    pub case_sensitive: bool,
    /// Whole words only.
    pub whole_word: bool,
    /// The match the user moved to last (byte range), highlighted more
    /// strongly and replaced by "Replace".
    pub current: Option<(usize, usize)>,
}

/// The matches of the last query, kept between frames: the find bar, the
/// highlighter and the match counter all need them every frame, and
/// searching a long script that often is wasted work. Recomputed only when
/// the query, its options or the text change (comparing the text is a
/// memcmp, far cheaper than searching it).
#[derive(Clone, Debug, Default)]
pub struct MatchCache {
    key: Option<(String, SearchOptions)>,
    text: String,
    matches: Arc<[(usize, usize)]>,
    computed: usize,
}

impl MatchCache {
    /// The matches of `state`'s query in `text` (sorted, disjoint byte
    /// ranges), computed only if something changed since the last call.
    pub fn get(&mut self, state: &FindState, text: &str) -> Arc<[(usize, usize)]> {
        let fresh = self
            .key
            .as_ref()
            .is_some_and(|(q, o)| *q == state.query && *o == state.options())
            && self.text == text;
        if !fresh {
            self.matches = state.matches(text).into();
            self.key = Some((state.query.clone(), state.options()));
            self.text.clear();
            self.text.push_str(text);
            self.computed += 1;
        }
        Arc::clone(&self.matches)
    }

    /// How many times the matches were actually computed (for tests).
    pub fn computed(&self) -> usize {
        self.computed
    }
}

/// What opened the find bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindRequest {
    /// Ctrl+F: find only.
    Find,
    /// Ctrl+H: find and replace.
    Replace,
}

impl FindState {
    /// The matching options.
    pub fn options(&self) -> SearchOptions {
        SearchOptions {
            case_sensitive: self.case_sensitive,
            whole_word: self.whole_word,
        }
    }

    /// All matches in `text`.
    pub fn matches(&self, text: &str) -> Vec<(usize, usize)> {
        find_matches(text, &self.query, self.options())
    }

    /// Index of [`FindState::current`] among `matches`.
    pub fn current_index(&self, matches: &[(usize, usize)]) -> Option<usize> {
        let cur = self.current?;
        matches.binary_search(&cur).ok()
    }

    /// Opens the bar for `request`, pre-filling the query with `selection`
    /// (the editor's selected text) when it is a non-empty single line.
    pub fn open(state: Option<FindState>, request: FindRequest, selection: Option<&str>) -> Self {
        let mut st = state.unwrap_or_default();
        if let Some(sel) = selection
            && !sel.is_empty()
            && !sel.contains('\n')
            && sel.len() <= crate::core::MAX_QUERY_LEN
        {
            st.query = sel.to_string();
        }
        st.show_replace = request == FindRequest::Replace;
        st
    }
}

/// The match to move to from the cursor at byte `cursor`: the first match
/// starting after the cursor (`forward`), or the last one ending before it,
/// wrapping around. `current` (the match the cursor sits on) is skipped so
/// repeated "next" walks through the matches.
pub fn step(
    matches: &[(usize, usize)],
    cursor: usize,
    current: Option<(usize, usize)>,
    forward: bool,
) -> Option<(usize, usize)> {
    if matches.is_empty() {
        return None;
    }
    let found = if forward {
        let from = current.map_or(cursor, |(s, _)| s + 1);
        matches.iter().find(|(s, _)| *s >= from)
    } else {
        let before = current.map_or(cursor, |(s, _)| s);
        matches.iter().rev().find(|(s, _)| *s < before)
    };
    found
        .or(if forward {
            matches.first()
        } else {
            matches.last()
        })
        .copied()
}

/// Replaces the match `current` (if it is still a match of `state` in
/// `text`) and returns the new text and the next match after it, so
/// "Replace" can be pressed repeatedly. `None` when `current` is not a
/// match (the caller then just moves to the next match).
pub fn replace_current(
    text: &str,
    state: &FindState,
    current: (usize, usize),
) -> Option<(String, Option<(usize, usize)>)> {
    if !state.matches(text).contains(&current) {
        return None;
    }
    let (s, e) = current;
    let new_text = format!("{}{}{}", &text[..s], state.replacement, &text[e..]);
    let after = s + state.replacement.len();
    let next = step(&state.matches(&new_text), after, None, true);
    Some((new_text, next))
}

/// Replaces every match. Returns the new text and the number of
/// replacements.
pub fn replace_every(text: &str, state: &FindState) -> (String, usize) {
    replace_all(text, &state.query, &state.replacement, state.options())
}

/// "3 of 12", "12 matches", "No results".
pub fn match_label(total: usize, current: Option<usize>) -> String {
    match (total, current) {
        (0, _) => "No results".to_string(),
        (n, Some(i)) => format!("{} of {n}", i + 1),
        (1, None) => "1 match".to_string(),
        (n, None) => format!("{n} matches"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(q: &str) -> FindState {
        FindState {
            query: q.into(),
            ..Default::default()
        }
    }

    #[test]
    fn next_and_previous_wrap_around() {
        let m = vec![(2, 4), (10, 12), (20, 22)];
        assert_eq!(step(&m, 0, None, true), Some((2, 4)));
        assert_eq!(step(&m, 5, None, true), Some((10, 12)));
        assert_eq!(step(&m, 21, None, true), Some((2, 4)), "wraps");
        // Sitting on a match, next moves on.
        assert_eq!(step(&m, 4, Some((2, 4)), true), Some((10, 12)));
        assert_eq!(
            step(&m, 4, Some((2, 4)), false),
            Some((20, 22)),
            "wraps back"
        );
        assert_eq!(step(&m, 15, None, false), Some((10, 12)));
        assert_eq!(step(&[], 0, None, true), None);
    }

    #[test]
    fn replace_steps_through_matches() {
        let mut st = state("hp");
        st.replacement = "health".into();
        st.whole_word = true;
        let text = "hp = hp + hpx";
        let m = st.matches(text);
        assert_eq!(m, vec![(0, 2), (5, 7)]);
        let (t, next) = replace_current(text, &st, m[0]).unwrap();
        assert_eq!(t, "health = hp + hpx");
        assert_eq!(next, Some((9, 11)));
        let (t, next) = replace_current(&t, &st, next.unwrap()).unwrap();
        assert_eq!(t, "health = health + hpx");
        assert_eq!(next, None);
        // A stale range is not replaced.
        assert!(replace_current("abc", &st, (0, 2)).is_none());
    }

    #[test]
    fn replacement_containing_the_query_does_not_loop() {
        let mut st = state("a");
        st.replacement = "aa".into();
        let (t, next) = replace_current("a a", &st, (0, 1)).unwrap();
        assert_eq!(t, "aa a");
        assert_eq!(next, Some((3, 4)), "continues after the replacement");
        let (all, n) = replace_every("a a", &st);
        assert_eq!((all.as_str(), n), ("aa aa", 2));
    }

    #[test]
    fn opening_prefills_from_a_single_line_selection() {
        let st = FindState::open(None, FindRequest::Find, Some("speed"));
        assert_eq!(st.query, "speed");
        assert!(!st.show_replace);
        let st = FindState::open(Some(st), FindRequest::Replace, Some("a\nb"));
        assert_eq!(st.query, "speed", "multi-line selections are ignored");
        assert!(st.show_replace);
        let st = FindState::open(Some(st), FindRequest::Find, Some(""));
        assert_eq!(st.query, "speed");
        assert!(!st.show_replace);
    }

    #[test]
    fn labels() {
        assert_eq!(match_label(0, None), "No results");
        assert_eq!(match_label(1, None), "1 match");
        assert_eq!(match_label(12, None), "12 matches");
        assert_eq!(match_label(12, Some(2)), "3 of 12");
        let st = FindState {
            current: Some((5, 7)),
            ..state("x")
        };
        assert_eq!(st.current_index(&[(1, 2), (5, 7)]), Some(1));
        assert_eq!(st.current_index(&[(1, 2)]), None);
    }

    #[test]
    fn matches_are_computed_once_per_change() {
        let mut cache = MatchCache::default();
        let mut st = state("ab");
        let text = "ab ab";
        for _ in 0..5 {
            assert_eq!(&*cache.get(&st, text), &[(0, 2), (3, 5)]);
        }
        assert_eq!(cache.computed(), 1);
        assert_eq!(&*cache.get(&st, "ab"), &[(0, 2)]);
        assert_eq!(cache.computed(), 2, "text changed");
        st.query = "b".into();
        assert_eq!(&*cache.get(&st, "ab"), &[(1, 2)]);
        st.case_sensitive = true;
        cache.get(&st, "ab");
        assert_eq!(cache.computed(), 4, "query and options are part of the key");
        // Moving between matches is not a change.
        st.current = Some((1, 2));
        cache.get(&st, "ab");
        assert_eq!(cache.computed(), 4);
    }
}
