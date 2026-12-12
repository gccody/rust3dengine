//! Grouping of repeated log messages for the console's "collapse" mode.
//!
//! A script error in a prefab used by 200 entities is one problem, but the
//! runtime reports it once per entity (`entity #12: …`, `entity #13: …`),
//! burying everything else. Grouping strips that per-entity prefix, so the
//! console shows the error once with a count and the list of entities it
//! came from (each still selectable). Messages are grouped across the whole
//! log, not only consecutive runs, and ordered by their *latest* entry, so
//! an error that keeps repeating stays at the bottom where new output
//! appears instead of hiding at its first occurrence.
//!
//! Warnings and errors are grouped by *kind*, not exact text: the numbers in
//! them are masked (see [`ember_runtime::log::message_kind`]), keeping
//! source locations and the digits of names and paths (`wall1.png` and
//! `wall2.png` stay apart), and the runtime's "(N similar errors skipped)"
//! note is ignored. A loop failing with `index 178 out of bounds`, `index
//! 179 …` is one line with a count at the failing script line, showing the
//! latest values. Info messages (script `print`s) are grouped only when
//! identical, because their values are what the user is reading.

use ember_runtime::core::EntityId;
use ember_runtime::{LogEntry, LogLevel};
use serde::Serialize;

use super::EditorCore;

/// Most entity ids remembered per group (the count stays exact).
pub const MAX_GROUP_ENTITIES: usize = 1000;

/// Identical messages collapsed into one console line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LogGroup {
    /// Severity.
    pub level: LogLevel,
    /// Origin (script path or subsystem).
    pub source: String,
    /// The latest message of the group without its `entity #N:` prefix.
    pub message: String,
    /// Whether the group's messages differ (only their numbers can: a
    /// warning or error repeated with other values).
    pub varies: bool,
    /// Number of entries in the group.
    pub count: usize,
    /// Distinct entities that reported it, ascending (capped at
    /// [`MAX_GROUP_ENTITIES`]).
    pub entities: Vec<EntityId>,
    /// Sequence number of the first entry.
    pub first_seq: u64,
    /// Sequence number of the latest entry.
    pub last_seq: u64,
    /// The grouping key (the message kind), stable while the group grows.
    #[serde(skip)]
    pub key: String,
}

/// Splits `entity #12: message` into the entity and the message.
pub fn entity_prefix(message: &str) -> Option<(EntityId, &str)> {
    let rest = message.strip_prefix("entity #")?;
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let id: u64 = rest[..digits].parse().ok()?;
    let text = rest[digits..].strip_prefix(": ")?;
    Some((EntityId(id), text))
}

/// The grouping key of an entry: [`normalized`]; for warnings and errors
/// also without the runtime's "similar errors skipped" note and with
/// standalone numbers masked (names and paths keep their digits, see
/// [`ember_runtime::log::message_kind`]).
fn group_text(level: LogLevel, message: &str) -> (Option<EntityId>, String) {
    let (id, text) = normalized(message);
    if level == LogLevel::Info {
        (id, text)
    } else {
        let text = ember_runtime::log::without_skipped_note(&text);
        (id, ember_runtime::log::message_kind(&text))
    }
}

/// The grouping key of a message: without the entity prefix, and with
/// further mentions of that same entity (`#12` in a stack trace) masked.
fn normalized(message: &str) -> (Option<EntityId>, String) {
    let Some((id, text)) = entity_prefix(message) else {
        return (None, message.to_string());
    };
    let token = format!("#{}", id.0);
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(&token) {
        let after = &rest[i + token.len()..];
        out.push_str(&rest[..i]);
        if after.starts_with(|c: char| c.is_ascii_digit()) {
            out.push_str(&token);
        } else {
            out.push_str("#…");
        }
        rest = after;
    }
    out.push_str(rest);
    (Some(id), out)
}

/// Groups log entries by level, source and normalized message, ordered by
/// each group's latest entry (`last_seq`).
pub fn group_entries<'a>(entries: impl IntoIterator<Item = &'a LogEntry>) -> Vec<LogGroup> {
    group_entries_by_session(entries, &[])
}

/// [`group_entries`] that never merges entries of different play
/// sessions: `session_starts` are the log sequence numbers at which each
/// play session began (ascending), so the same error in two runs is two
/// lines with their own counts, like Unity's collapsed console after a
/// new Play.
pub fn group_entries_by_session<'a>(
    entries: impl IntoIterator<Item = &'a LogEntry>,
    session_starts: &[u64],
) -> Vec<LogGroup> {
    let mut groups: Vec<LogGroup> = Vec::new();
    let mut index: std::collections::HashMap<(LogLevel, String, String), usize> =
        std::collections::HashMap::new();
    for e in entries {
        let (entity, key_text) = group_text(e.level, &e.message);
        let session = session_starts.partition_point(|&s| s <= e.seq);
        let key_text = if session == 0 {
            key_text
        } else {
            format!("{session}\u{1f}{key_text}")
        };
        let key = (e.level, e.source.clone(), key_text);
        let text = || {
            entity_prefix(&e.message)
                .map_or(e.message.as_str(), |(_, t)| t)
                .to_string()
        };
        match index.get(&key) {
            Some(&i) => {
                let g = &mut groups[i];
                g.count += 1;
                g.last_seq = e.seq;
                let latest = text();
                if latest != g.message {
                    g.varies = true;
                    g.message = latest;
                }
                if let Some(id) = entity
                    && g.entities.len() < MAX_GROUP_ENTITIES
                    && let Err(pos) = g.entities.binary_search(&id)
                {
                    g.entities.insert(pos, id);
                }
            }
            None => {
                let message = text();
                let group_key = key.2.clone();
                index.insert(key, groups.len());
                groups.push(LogGroup {
                    level: e.level,
                    source: e.source.clone(),
                    message,
                    varies: false,
                    count: 1,
                    entities: entity.into_iter().collect(),
                    first_seq: e.seq,
                    last_seq: e.seq,
                    key: group_key,
                });
            }
        }
    }
    // Sequence numbers are unique, so the order is total.
    groups.sort_by_key(|g| g.last_seq);
    groups
}

impl EditorCore {
    /// The log grouped as the console shows it in collapse mode (entries
    /// after sequence number `since`).
    pub fn log_groups(&self, since: u64) -> Vec<LogGroup> {
        group_entries(self.log.entries().filter(|e| e.seq > since))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(seq: u64, level: LogLevel, source: &str, message: &str) -> LogEntry {
        LogEntry {
            seq,
            level,
            source: source.into(),
            message: message.into(),
        }
    }

    #[test]
    fn prefixes_parse_strictly() {
        assert_eq!(
            entity_prefix("entity #12: boom"),
            Some((EntityId(12), "boom"))
        );
        assert_eq!(entity_prefix("entity #x: boom"), None);
        assert_eq!(entity_prefix("entity #12 boom"), None);
        assert_eq!(entity_prefix("boom"), None);
    }

    #[test]
    fn identical_errors_from_different_entities_collapse() {
        let e = [
            entry(
                1,
                LogLevel::Error,
                "scripts/a.spk",
                "entity #12: index 3 out of range\n  at scripts/a.spk:4:9 (#12)",
            ),
            entry(2, LogLevel::Info, "editor", "saved"),
            entry(
                3,
                LogLevel::Error,
                "scripts/a.spk",
                "entity #7: index 3 out of range\n  at scripts/a.spk:4:9 (#7)",
            ),
            entry(
                4,
                LogLevel::Error,
                "scripts/a.spk",
                "entity #12: index 3 out of range\n  at scripts/a.spk:4:9 (#12)",
            ),
            entry(
                5,
                LogLevel::Error,
                "scripts/b.spk",
                "entity #7: index 3 out of range\n  at scripts/a.spk:4:9 (#7)",
            ),
            entry(
                6,
                LogLevel::Warn,
                "scripts/a.spk",
                "entity #7: index 3 out of range\n  at scripts/a.spk:4:9 (#7)",
            ),
            entry(
                7,
                LogLevel::Error,
                "scripts/a.spk",
                "entity #1: index 3 out of range\n  at scripts/a.spk:4:9 (#12)",
            ),
            entry(8, LogLevel::Info, "editor", "saved"),
        ];
        let g = group_entries(&e);
        let summary: Vec<(LogLevel, &str, usize, Vec<u64>)> = g
            .iter()
            .map(|g| {
                (
                    g.level,
                    g.source.as_str(),
                    g.count,
                    g.entities.iter().map(|e| e.0).collect(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                (LogLevel::Error, "scripts/a.spk", 3, vec![7, 12]),
                // A different source, level or message stays separate.
                (LogLevel::Error, "scripts/b.spk", 1, vec![7]),
                (LogLevel::Warn, "scripts/a.spk", 1, vec![7]),
                (LogLevel::Error, "scripts/a.spk", 1, vec![1]),
                // Ordered by the latest entry: "saved" repeated last.
                (LogLevel::Info, "editor", 2, vec![]),
            ]
        );
        assert_eq!(
            g[0].message,
            "index 3 out of range\n  at scripts/a.spk:4:9 (#12)"
        );
        assert_eq!((g[0].first_seq, g[0].last_seq), (1, 4));
    }

    #[test]
    fn errors_with_other_values_group_by_location_and_kind() {
        let msg = |i: u32, line: u32| {
            format!(
                "entity #{}: runtime error: index {i} out of bounds for array of length 2 \
                 at scripts/p.spk:{line}:9",
                i % 2 + 1
            )
        };
        let mut e: Vec<LogEntry> = (0..50)
            .map(|i| {
                entry(
                    u64::from(i) + 1,
                    LogLevel::Error,
                    "scripts/p.spk",
                    &msg(i + 100, 11),
                )
            })
            .collect();
        // Another line is another problem.
        e.push(entry(51, LogLevel::Error, "scripts/p.spk", &msg(7, 12)));
        // Prints are grouped only when identical.
        e.push(entry(52, LogLevel::Info, "scripts/p.spk", "score 1"));
        e.push(entry(53, LogLevel::Info, "scripts/p.spk", "score 2"));
        let g = group_entries(&e);
        assert_eq!(g.len(), 4, "{g:#?}");
        assert_eq!(g[0].count, 50);
        assert!(g[0].varies);
        assert_eq!(g[0].entities, vec![EntityId(1), EntityId(2)]);
        assert!(g[0].message.contains("index 149"), "latest values shown");
        assert_eq!(g[1].count, 1);
        assert!(!g[1].varies);
        assert_eq!(g[2].message, "score 1");
        // The key does not change as the group grows.
        let fewer = group_entries(&e[..10]);
        assert_eq!(fewer[0].key, g[0].key);
    }

    #[test]
    fn different_files_stay_apart_and_skip_notes_do_not_split_groups() {
        let e = vec![
            entry(
                1,
                LogLevel::Warn,
                "renderer",
                "cannot load texture textures/wall1.png: not found",
            ),
            entry(
                2,
                LogLevel::Warn,
                "renderer",
                "cannot load texture textures/wall2.png: not found",
            ),
            entry(
                3,
                LogLevel::Warn,
                "renderer",
                "cannot load texture textures/wall3.png: not found",
            ),
        ];
        assert_eq!(group_entries(&e).len(), 3, "one line per file");
        // The runtime's first report and its later throttled ones (with the
        // skip note) are one problem.
        let err = |seq, i: u32, note: &str| {
            entry(
                seq,
                LogLevel::Error,
                "scripts/p.spk",
                &format!(
                    "entity #3: runtime error: index {i} out of bounds{note} at scripts/p.spk:5:9"
                ),
            )
        };
        let e = vec![
            err(1, 1, ""),
            err(2, 120, &ember_runtime::log::skipped_note(119)),
            err(3, 240, &ember_runtime::log::skipped_note(119)),
        ];
        let g = group_entries(&e);
        assert_eq!(g.len(), 1, "{g:#?}");
        assert_eq!(g[0].count, 3);
    }

    #[test]
    fn masking_only_touches_the_reporting_entity() {
        assert_eq!(
            normalized("entity #1: #1 hit #12 and #1"),
            (Some(EntityId(1)), "#… hit #12 and #…".to_string())
        );
        assert_eq!(normalized("plain"), (None, "plain".to_string()));
    }

    #[test]
    fn core_groups_its_log() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.log.clear();
        let first = core.log.last_seq();
        core.log.error("scripts/a.spk", "entity #3: boom");
        core.log.error("scripts/a.spk", "entity #4: boom");
        let g = core.log_groups(first);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].count, 2);
        assert_eq!(g[0].entities, vec![EntityId(3), EntityId(4)]);
        assert!(core.log_groups(core.log.last_seq()).is_empty());
    }
}
