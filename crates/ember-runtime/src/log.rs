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

/// The *kind* of a message: every run of digits replaced by `#`, except
/// digits right after a `:` (source locations such as `player.spk:12:5`
/// keep their line and column). `index 178 out of bounds` and `index 179
/// out of bounds` are the same kind, so a failing loop is one problem, not
/// one log line per value.
pub fn message_kind(message: &str) -> String {
    let mut out = String::with_capacity(message.len());
    let mut prev: Option<char> = None;
    let mut in_kept = false;
    let mut in_masked = false;
    for c in message.chars() {
        if c.is_ascii_digit() {
            if in_kept {
                out.push(c);
            } else if !in_masked {
                if prev == Some(':') {
                    in_kept = true;
                    out.push(c);
                } else {
                    in_masked = true;
                    out.push('#');
                }
            }
        } else {
            in_kept = false;
            in_masked = false;
            out.push(c);
        }
        prev = Some(c);
    }
    out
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
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(message_kind("x1.5y"), "x#.#y");
        assert_eq!(message_kind("héllo 42"), "héllo #");
        assert_eq!(message_kind(""), "");
    }

    #[test]
    fn serializes_levels_lowercase() {
        let mut log = EngineLog::default();
        log.info("s", "m");
        let json = serde_json::to_string(&log.since(0)).unwrap();
        assert!(json.contains("\"level\":\"info\""));
    }
}
