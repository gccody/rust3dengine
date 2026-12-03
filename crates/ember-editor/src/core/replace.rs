//! Project-wide "replace in files" over the project's scripts.
//!
//! Find in files only listed places; renaming a function or a tag across a
//! project meant opening every file. Replace uses the same matcher as the
//! find ([`super::search::find_matches`]: literal, optionally
//! case-sensitive and whole-word). The front end previews the matches, lets
//! the user leave files out, then calls [`EditorCore::replace_in_scripts`]
//! with the files to change and the content hash each had when it was
//! searched ([`ScriptMatch::hash`](super::ScriptMatch)). A file that changed
//! since (saved elsewhere, edited by another program) would have matches
//! nobody previewed, so the whole replacement is refused and names it.
//!
//! Every file is read, checked and replaced in memory first; only when all
//! of them are fine is anything written, so a refusal (a changed file, a
//! file that would grow too large) never leaves a half-done replacement.
//! The writes are recorded as **one undo step** with each file's contents
//! before and after ([`Change::files_only`]). Undo writes a file back only
//! while it still holds what the replacement wrote, so a file edited
//! afterwards is kept, and the undo says so. Files are written like a
//! script save ([`EditorCore::write_script`]: atomic, breakpoints follow
//! their statements, hot-reloaded in play mode), also when the replacement
//! leaves a compile error: the report says which files so the user can fix
//! or undo. Like deleting an asset, a replacement made in play mode is
//! recorded too and can be undone after Stop.

use std::collections::BTreeMap;

use ember_runtime::core::assets::normalize_path;
use serde::Serialize;

use super::search::{MAX_QUERY_LEN, SearchOptions, is_project_script, replace_all, script_hash};
use super::{EditorCore, EditorError, EditorResult, invalid};
use crate::history::{Change, FileChange};

/// Most files one replacement may change.
pub const MAX_REPLACE_FILES: usize = 1000;

/// A file to replace in, with the [`script_hash`] of the text the user
/// previewed (`None`: whatever the file holds now).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplaceFile {
    /// Project-relative script path.
    pub path: String,
    /// Expected content hash; the file is refused when it differs.
    pub hash: Option<String>,
}

impl ReplaceFile {
    /// A file without an expected hash.
    pub fn any(path: impl Into<String>) -> ReplaceFile {
        ReplaceFile {
            path: path.into(),
            hash: None,
        }
    }
}

/// One file a replacement changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ReplacedFile {
    /// Project-relative script path.
    pub path: String,
    /// Replacements made in it.
    pub count: usize,
    /// The file no longer compiles after the replacement.
    pub errors: bool,
}

/// What [`EditorCore::replace_in_scripts`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ReplaceReport {
    /// Files changed, in path order.
    pub files: Vec<ReplacedFile>,
    /// Total replacements.
    pub replaced: usize,
    /// Files named in the request that had no match (any more) or could
    /// not be read.
    pub unchanged: Vec<String>,
}

impl EditorCore {
    /// Replaces every match of `query` by `replacement` in the scripts
    /// `files` (the ones the user kept in the preview, each with the hash
    /// it had when searched), or in every script of the project when
    /// `files` is `None`. Everything is checked before anything is written;
    /// the writes are one undo step labelled with the query. Only an I/O
    /// failure while writing can stop it halfway: what was written is then
    /// in the undo step.
    ///
    /// # Errors
    /// An empty or over-long query or replacement, more than
    /// [`MAX_REPLACE_FILES`] files, a path that is not a project script,
    /// [`EditorError::Conflict`] naming the files that changed since they
    /// were searched, a file that would grow over [`spark::MAX_SOURCE_LEN`]
    /// (nothing written in these cases), or a write failure.
    pub fn replace_in_scripts(
        &mut self,
        query: &str,
        replacement: &str,
        opts: SearchOptions,
        files: Option<&[ReplaceFile]>,
    ) -> EditorResult<ReplaceReport> {
        if query.is_empty() {
            return Err(invalid("the search text is empty"));
        }
        if query.len() > MAX_QUERY_LEN || replacement.len() > MAX_QUERY_LEN {
            return Err(invalid(format!(
                "the search or replacement text is too long (at most {MAX_QUERY_LEN} bytes)"
            )));
        }
        let named = files.is_some();
        let targets: BTreeMap<String, Option<String>> = match files {
            None => self.script_paths().into_iter().map(|p| (p, None)).collect(),
            Some(files) => {
                if files.len() > MAX_REPLACE_FILES {
                    return Err(invalid(format!(
                        "too many files (at most {MAX_REPLACE_FILES})"
                    )));
                }
                let mut targets = BTreeMap::new();
                for f in files {
                    let n = normalize_path(&f.path).map_err(|e| invalid(e.to_string()))?;
                    if !is_project_script(&n) {
                        return Err(invalid(format!("`{n}` is not a project script")));
                    }
                    targets.insert(n, f.hash.clone());
                }
                targets
            }
        };
        // Check and replace everything in memory first.
        let mut report = ReplaceReport::default();
        let mut planned = Vec::new();
        let mut changed = Vec::new();
        let mut too_large = Vec::new();
        for (path, expected) in targets {
            let text = self.read_script_bounded(&path).ok();
            if let Some(expected) = &expected
                && text.as_deref().map(script_hash).as_ref() != Some(expected)
            {
                changed.push(path);
                continue;
            }
            let Some(text) = text else {
                if named {
                    report.unchanged.push(path);
                }
                continue;
            };
            let (new, count) = replace_all(&text, query, replacement, opts);
            if count == 0 {
                if named {
                    report.unchanged.push(path);
                }
                continue;
            }
            if new.len() > spark::MAX_SOURCE_LEN {
                too_large.push(path);
                continue;
            }
            planned.push((path, text, new, count));
        }
        if !changed.is_empty() {
            return Err(EditorError::Conflict(format!(
                "{} changed since the search, so it may have matches you did not see; nothing was replaced (search again)",
                changed.join(", ")
            )));
        }
        if !too_large.is_empty() {
            return Err(invalid(format!(
                "{} would grow over {} bytes; nothing was replaced",
                too_large.join(", "),
                spark::MAX_SOURCE_LEN
            )));
        }
        let mut changes = Vec::new();
        let mut result = Ok(());
        for (path, before, new, count) in planned {
            match self.write_script(&path, &new, true) {
                Ok(diags) => {
                    changes.push(FileChange {
                        path: path.clone(),
                        before: Some(before.into_bytes()),
                        after: Some(new.into_bytes()),
                    });
                    report.replaced += count;
                    report.files.push(ReplacedFile {
                        path,
                        count,
                        errors: diags.iter().any(|d| d.is_error()),
                    });
                }
                Err(e) => {
                    result = Err(e);
                    break;
                }
            }
        }
        let n = changes.len();
        if let Some(change) = Change::files_only(
            format!(
                "Replace \u{201C}{}\u{201D} in {n} file{}",
                shorten(query),
                if n == 1 { "" } else { "s" }
            ),
            changes,
        ) {
            self.history.push(change);
        }
        if n > 0 {
            self.log.info(
                "editor",
                format!(
                    "replaced {} occurrence(s) of \u{201C}{}\u{201D} in {n} script(s)",
                    report.replaced,
                    shorten(query)
                ),
            );
        }
        result.map(|()| report)
    }

    /// After undo or redo wrote a file: a script's breakpoints follow their
    /// statements, as when the script is saved. (Undo and redo refuse in
    /// play mode, so there is no running game to hot-reload.) Anything
    /// else is left alone.
    pub(crate) fn script_restored(&mut self, path: &str, before: Option<&[u8]>, after: &[u8]) {
        if !path.ends_with(".spk") {
            return;
        }
        if let (Some(before), Ok(after)) = (
            before.and_then(|b| std::str::from_utf8(b).ok()),
            std::str::from_utf8(after),
        ) {
            self.rebase_breakpoints(path, before, after);
        }
    }
}

/// A query as an undo label shows it (first 40 characters).
fn shorten(q: &str) -> String {
    if q.chars().count() <= 40 {
        q.to_string()
    } else {
        format!("{}…", q.chars().take(40).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn core() -> (tempfile::TempDir, EditorCore) {
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        (dir, core)
    }

    fn read(dir: &tempfile::TempDir, p: &str) -> String {
        std::fs::read_to_string(dir.path().join(p)).unwrap()
    }

    const A: &str = "var speed: float = 1.0\nfn on_update(dt: float) {\n    print(str(speed))\n}\n";
    const B: &str = "var speedy: int = 2\nfn on_start() {\n    print(str(speedy))\n}\n";

    #[test]
    fn replaces_in_the_chosen_files_as_one_undo_step() {
        let (dir, mut core) = core();
        core.write_script("scripts/a.spk", A, false).unwrap();
        core.write_script("scripts/b.spk", B, false).unwrap();
        core.write_script("scripts/c.spk", A, false).unwrap();
        let whole = SearchOptions {
            case_sensitive: true,
            whole_word: true,
        };
        // c.spk was left out in the preview.
        let r = core
            .replace_in_scripts(
                "speed",
                "velocity",
                whole,
                Some(&[
                    ReplaceFile::any("scripts/a.spk"),
                    ReplaceFile::any("scripts/b.spk"),
                ]),
            )
            .unwrap();
        assert_eq!(r.replaced, 2);
        assert_eq!(
            r.files,
            vec![ReplacedFile {
                path: "scripts/a.spk".into(),
                count: 2,
                errors: false
            }]
        );
        assert_eq!(r.unchanged, vec!["scripts/b.spk".to_string()]);
        assert!(read(&dir, "scripts/a.spk").contains("var velocity: float"));
        assert_eq!(read(&dir, "scripts/b.spk"), B, "whole word: speedy kept");
        assert_eq!(read(&dir, "scripts/c.spk"), A, "opted out");
        assert_eq!(
            core.history.undo_label(),
            Some("Replace \u{201C}speed\u{201D} in 1 file")
        );
        core.undo().unwrap();
        assert_eq!(read(&dir, "scripts/a.spk"), A);
        core.redo().unwrap();
        assert!(read(&dir, "scripts/a.spk").contains("velocity"));
    }

    #[test]
    fn undo_moves_breakpoints_with_the_restored_lines() {
        let (_dir, mut core) = core();
        let src = "fn on_update(dt: float) {\n    var a = 1\n    var b = 2\n}\n";
        core.write_script("scripts/a.spk", src, false).unwrap();
        core.toggle_breakpoint("scripts/a.spk", 3).unwrap();
        // The replacement adds a line above the breakpoint.
        core.replace_in_scripts(
            "var a = 1",
            "var a = 1\n    var z = 0",
            SearchOptions::default(),
            None,
        )
        .unwrap();
        assert_eq!(
            core.breakpoints_in("scripts/a.spk")
                .into_iter()
                .collect::<Vec<_>>(),
            vec![4]
        );
        core.undo().unwrap();
        assert_eq!(
            core.breakpoints_in("scripts/a.spk")
                .into_iter()
                .collect::<Vec<_>>(),
            vec![3]
        );
    }

    #[test]
    fn a_file_changed_since_the_search_is_refused_and_nothing_written() {
        let (dir, mut core) = core();
        core.write_script("scripts/a.spk", A, false).unwrap();
        core.write_script("scripts/b.spk", A, false).unwrap();
        let (found, _) = core
            .find_in_scripts("speed", SearchOptions::default(), &Default::default(), 100)
            .unwrap();
        let files: Vec<ReplaceFile> = ["scripts/a.spk", "scripts/b.spk"]
            .iter()
            .map(|p| ReplaceFile {
                path: (*p).into(),
                hash: found.iter().find(|m| m.path == *p).map(|m| m.hash.clone()),
            })
            .collect();
        // After the preview, b.spk gains a match nobody saw.
        let changed = format!("{A}var speed2 = 1\n");
        std::fs::write(dir.path().join("scripts/b.spk"), &changed).unwrap();
        let label = core.history.undo_label().map(str::to_owned);
        let err = core
            .replace_in_scripts("speed", "pace", SearchOptions::default(), Some(&files))
            .unwrap_err();
        assert!(matches!(err, EditorError::Conflict(_)), "{err}");
        assert!(err.to_string().contains("scripts/b.spk"), "{err}");
        assert_eq!(read(&dir, "scripts/a.spk"), A, "nothing written");
        assert_eq!(read(&dir, "scripts/b.spk"), changed);
        assert_eq!(core.history.undo_label().map(str::to_owned), label);
        // With the hashes of the current text it goes through.
        let fresh: Vec<ReplaceFile> = ["scripts/a.spk", "scripts/b.spk"]
            .iter()
            .map(|p| ReplaceFile {
                path: (*p).into(),
                hash: Some(script_hash(&read(&dir, p))),
            })
            .collect();
        let r = core
            .replace_in_scripts("speed", "pace", SearchOptions::default(), Some(&fresh))
            .unwrap();
        assert_eq!(r.files.len(), 2);
    }

    #[test]
    fn a_file_growing_too_large_stops_everything_before_any_write() {
        let (dir, mut core) = core();
        // a.spk comes first and would be fine; b.spk would grow too large.
        core.write_script("scripts/a.spk", A, false).unwrap();
        let big = format!("{A}// {}\n", "speed ".repeat(spark::MAX_SOURCE_LEN / 12));
        std::fs::write(dir.path().join("scripts/b.spk"), &big).unwrap();
        let long = "y".repeat(MAX_QUERY_LEN);
        let err = core
            .replace_in_scripts("speed", &long, SearchOptions::default(), None)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("scripts/b.spk") && err.contains("nothing was replaced"),
            "{err}"
        );
        assert_eq!(read(&dir, "scripts/a.spk"), A, "a.spk untouched");
    }

    #[test]
    fn a_replacement_in_play_mode_is_undoable_after_stop() {
        let (dir, mut core) = core();
        core.write_script("scripts/a.spk", A, false).unwrap();
        core.start_play().unwrap();
        core.replace_in_scripts("speed", "pace", SearchOptions::default(), None)
            .unwrap();
        core.stop_play();
        core.undo().unwrap();
        assert_eq!(read(&dir, "scripts/a.spk"), A);
    }

    #[test]
    fn undo_keeps_a_file_edited_after_the_replacement() {
        let (dir, mut core) = core();
        core.write_script("scripts/a.spk", A, false).unwrap();
        core.write_script("scripts/b.spk", A, false).unwrap();
        // No list: every script of the project.
        core.replace_in_scripts("speed", "pace", SearchOptions::default(), None)
            .unwrap();
        let edited = read(&dir, "scripts/b.spk") + "// mine\n";
        core.write_script("scripts/b.spk", &edited, false).unwrap();
        core.undo().unwrap();
        assert_eq!(read(&dir, "scripts/a.spk"), A, "restored");
        assert_eq!(read(&dir, "scripts/b.spk"), edited, "newer edit kept");
    }

    #[test]
    fn broken_results_are_reported_and_inputs_validated() {
        let (_dir, mut core) = core();
        core.write_script("scripts/a.spk", A, false).unwrap();
        let r = core
            .replace_in_scripts(
                "fn",
                "fun",
                SearchOptions::default(),
                Some(&[ReplaceFile::any("scripts/a.spk")]),
            )
            .unwrap();
        assert!(r.files[0].errors, "the file no longer compiles");
        let opts = SearchOptions::default();
        assert!(core.replace_in_scripts("", "x", opts, None).is_err());
        assert!(
            core.replace_in_scripts("a", "b", opts, Some(&[ReplaceFile::any("../x.spk")]))
                .is_err()
        );
        assert!(
            core.replace_in_scripts(
                "a",
                "b",
                opts,
                Some(&[ReplaceFile::any("scenes/main.scene.ron")])
            )
            .is_err()
        );
        assert!(
            core.replace_in_scripts("a", "b", opts, Some(&[ReplaceFile::any(".ember/x.spk")]))
                .is_err()
        );
        let long = "x".repeat(MAX_QUERY_LEN + 1);
        assert!(core.replace_in_scripts("a", &long, opts, None).is_err());
        // Nothing to replace: no undo step.
        let label = core.history.undo_label().map(str::to_owned);
        let r = core.replace_in_scripts("zzz", "y", opts, None).unwrap();
        assert_eq!(r.replaced, 0);
        assert!(r.unchanged.is_empty(), "only named files are listed");
        assert_eq!(core.history.undo_label().map(str::to_owned), label);
    }
}
