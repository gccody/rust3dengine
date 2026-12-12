//! A bounded, sequence-numbered engine log shared by the runtime, the editor
//! console and the JSON-RPC server (`log.read` with `since`).

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

/// Severity of a log entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    /// Informational (script `print`, lifecycle messages).
    Info,
    /// Something unexpected that the engine recovered from.
    Warn,
    /// A failure (compile error, runtime script error).
    Error,
}

/// One log line.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LogEntry {
    /// Monotonic sequence number (never reused).
    pub seq: u64,
    /// Severity.
    pub level: LogLevel,
    /// Origin, e.g. a script path or `"engine"`.
    pub source: String,
    /// Message text.
    pub message: String,
}

/// The *kind* of a message: every number that stands on its own replaced
/// by `#`. `index 178 out of bounds` and `index 179 out of bounds` are the
/// same kind, so a failing loop is one problem, not one log line per value.
///
/// Digits that are part of a word, a path or a file name are text, not
/// values, and are kept: `wall1.png` and `wall2.png`, `level_2`, `v2`,
/// `textures/3.png` and source locations (`player.spk:12:5`, digits after a
/// `:`) stay distinct. A number is masked when it touches no letter, digit
/// or `_`, is not right after `/`, `\` or `:`, and is not followed by `.`
/// and a letter (a file extension); the fraction of a masked number
/// (`1.5`) is masked with it.
pub fn message_kind(message: &str) -> String {
    let chars: Vec<char> = message.chars().collect();
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    let mut out = String::with_capacity(message.len());
    // Index just after the last masked number (for its fraction).
    let mut masked_end = None;
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_digit() {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && chars[i].is_ascii_digit() {
            i += 1;
        }
        let prev = start.checked_sub(1).map(|p| chars[p]);
        let next = chars.get(i).copied();
        let fraction = prev == Some('.') && masked_end == Some(start - 1);
        let extension = next == Some('.') && chars.get(i + 1).is_some_and(|c| c.is_alphabetic());
        let standalone = !word(prev)
            && !matches!(prev, Some('/' | '\\' | ':' | '.'))
            && !word(next)
            && !extension;
        if fraction || standalone {
            out.push('#');
            masked_end = Some(i);
        } else {
            out.extend(&chars[start..i]);
        }
    }
    out
}

/// The note a throttled runtime error carries after its first line:
/// ` (N similar errors skipped)`.
pub fn skipped_note(skipped: u64) -> String {
    format!(" ({skipped} similar errors skipped)")
}

/// `message` without a [`skipped_note`] (the note is about the log, not the
/// error: messages with and without it are the same problem).
pub fn without_skipped_note(message: &str) -> std::borrow::Cow<'_, str> {
    const TAIL: &str = " similar errors skipped)";
    let mut search = 0;
    while let Some(rel) = message[search..].find(" (") {
        let open = search + rel;
        let digits = message[open + 2..]
            .bytes()
            .take_while(u8::is_ascii_digit)
            .count();
        let after = open + 2 + digits;
        if digits > 0 && message[after..].starts_with(TAIL) {
            let mut s = String::with_capacity(message.len());
            s.push_str(&message[..open]);
            s.push_str(&message[after + TAIL.len()..]);
            return std::borrow::Cow::Owned(s);
        }
        search = open + 2;
    }
    std::borrow::Cow::Borrowed(message)
}

/// Ring buffer of the most recent log entries.
#[derive(Clone, Debug)]
pub struct EngineLog {
    entries: VecDeque<LogEntry>,
    capacity: usize,
    next_seq: u64,
}

impl Default for EngineLog {
    fn default() -> Self {
        Self::with_capacity(2000)
    }
}

impl EngineLog {
    /// A log keeping at most `capacity` entries.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            capacity: capacity.max(1),
            next_seq: 1,
        }
    }

    /// Appends an entry (also forwarded to the `log` crate) and returns its
    /// sequence number.
    pub fn push(
        &mut self,
        level: LogLevel,
        source: impl Into<String>,
        message: impl Into<String>,
    ) -> u64 {
        let source = source.into();
        let message = message.into();
        match level {
            LogLevel::Info => log::info!("[{source}] {message}"),
            LogLevel::Warn => log::warn!("[{source}] {message}"),
            LogLevel::Error => log::error!("[{source}] {message}"),
        }
        self.push_quiet(level, source, message)
    }

    /// Appends an entry *without* forwarding it to the `log` crate. Used when
    /// copying entries from another `EngineLog` that already forwarded them
    /// (the editor mirrors the running game's log), so each message reaches
    /// the terminal exactly once.
    pub fn push_quiet(
        &mut self,
        level: LogLevel,
        source: impl Into<String>,
        message: impl Into<String>,
    ) -> u64 {
        let source = source.into();
        let message = message.into();
        let seq = self.next_seq;
        self.next_seq += 1;
        if self.entries.len() == self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back(LogEntry {
            seq,
            level,
            source,
            message,
        });
        seq
    }

    /// Shorthand for an info entry.
    pub fn info(&mut self, source: impl Into<String>, message: impl Into<String>) -> u64 {
        self.push(LogLevel::Info, source, message)
    }

    /// Shorthand for a warning.
    pub fn warn(&mut self, source: impl Into<String>, message: impl Into<String>) -> u64 {
        self.push(LogLevel::Warn, source, message)
    }

    /// Shorthand for an error.
    pub fn error(&mut self, source: impl Into<String>, message: impl Into<String>) -> u64 {
        self.push(LogLevel::Error, source, message)
    }

    /// Entries with `seq > since`, oldest first.
    pub fn since(&self, since: u64) -> Vec<LogEntry> {
        self.entries
            .iter()
            .filter(|e| e.seq > since)
            .cloned()
            .collect()
    }

    /// All retained entries, oldest first.
    pub fn entries(&self) -> impl Iterator<Item = &LogEntry> {
        self.entries.iter()
    }

    /// Number of retained entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Sequence number of the newest entry (0 if none were ever written).
    pub fn last_seq(&self) -> u64 {
        self.next_seq - 1
    }

    /// Number of retained error entries.
    pub fn error_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| e.level == LogLevel::Error)
            .count()
    }

    /// Removes all entries (sequence numbers keep increasing).
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Removes the entries `keep` rejects and returns how many went: the
    /// editor drops a script's compile errors once it compiles again, so
    /// the console's counts are the problems the project has now.
    /// Sequence numbers are not reused.
    pub fn retain(&mut self, mut keep: impl FnMut(&LogEntry) -> bool) -> usize {
        let before = self.entries.len();
        self.entries.retain(|e| keep(e));
        before - self.entries.len()
    }
}

/// Is `entry` a compile diagnostic of the script `path` (an error or
/// warning logged with the script as its source and the checker's rendered
/// text, `error: …` / `warning: …`)?
pub fn is_compile_problem(entry: &LogEntry, path: &str) -> bool {
    entry.source == path
        && entry.level != LogLevel::Info
        && (entry.message.starts_with("error") || entry.message.starts_with("warning"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retired_entries_leave_the_counts() {
        let mut log = EngineLog::default();
        log.error("scripts/a.spk", "error: unknown variable `x`");
        log.warn("scripts/a.spk", "warning: unused variable `y`");
        log.error("scripts/a.spk", "entity 3: division by zero");
        log.error("scripts/b.spk", "error: unknown variable `z`");
        let last = log.last_seq();
        let gone = log.retain(|e| !is_compile_problem(e, "scripts/a.spk"));
        assert_eq!(gone, 2);
        assert_eq!(
            log.error_count(),
            2,
            "runtime errors and other scripts stay"
        );
        assert_eq!(log.last_seq(), last);
        assert!(log.info("x", "y") > last, "sequence numbers are not reused");
    }

    #[test]
    fn push_and_since() {
        let mut log = EngineLog::default();
        assert_eq!(log.last_seq(), 0);
        let a = log.info("engine", "start");
        let b = log.error("scripts/a.spk", "boom");
        assert_eq!((a, b), (1, 2));
        assert_eq!(log.since(0).len(), 2);
        assert_eq!(log.since(1)[0].message, "boom");
        assert!(log.since(2).is_empty());
        assert_eq!(log.error_count(), 1);
    }

    #[test]
    fn capacity_is_bounded_and_seq_monotonic() {
        let mut log = EngineLog::with_capacity(3);
        for i in 0..10 {
            log.warn("t", format!("{i}"));
        }
        assert_eq!(log.len(), 3);
        let msgs: Vec<_> = log.entries().map(|e| e.message.clone()).collect();
        assert_eq!(msgs, vec!["7", "8", "9"]);
        log.clear();
        assert!(log.is_empty());
        assert_eq!(log.info("t", "x"), 11);
    }

    #[test]
    fn message_kinds_mask_values_but_keep_locations() {
        assert_eq!(
            message_kind("index 178 out of bounds for array of length 2 at a.spk:11:20"),
            "index # out of bounds for array of length # at a.spk:11:20"
        );
        assert_eq!(
            message_kind("index 179 out of bounds for array of length 2 at a.spk:11:20"),
            message_kind("index 178 out of bounds for array of length 2 at a.spk:11:20"),
        );
        assert_ne!(message_kind("a.spk:11"), message_kind("a.spk:12"));
        assert_eq!(message_kind("x = 1.5, y"), "x = #.#, y");
        assert_eq!(message_kind("value -3 at #12"), "value -# at ##");
        assert_eq!(message_kind("héllo 42"), "héllo #");
        assert_eq!(message_kind("index 5."), "index #.");
        assert_eq!(message_kind(""), "");
    }

    #[test]
    fn digits_in_names_and_paths_are_kept() {
        for (a, b) in [
            (
                "cannot load textures/wall1.png",
                "cannot load textures/wall2.png",
            ),
            ("no entity level_2", "no entity level_3"),
            ("missing textures/1.png", "missing textures/2.png"),
            ("missing 1.png", "missing 2.png"),
            ("shader v2 failed", "shader v3 failed"),
        ] {
            assert_ne!(message_kind(a), message_kind(b), "{a} / {b}");
        }
    }

    #[test]
    fn skipped_notes_are_removed() {
        let m = format!("index 3 out of bounds{} at a.spk:5", skipped_note(12));
        assert_eq!(without_skipped_note(&m), "index 3 out of bounds at a.spk:5");
        assert_eq!(without_skipped_note("a (b) c"), "a (b) c");
        assert_eq!(without_skipped_note("x (12 apples)"), "x (12 apples)");
    }

    #[test]
    fn serializes_levels_lowercase() {
        let mut log = EngineLog::default();
        log.info("s", "m");
        let json = serde_json::to_string(&log.since(0)).unwrap();
        assert!(json.contains("\"level\":\"info\""));
    }
}
