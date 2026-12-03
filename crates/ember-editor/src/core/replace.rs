//! Project-wide "replace in files" over the project's scripts.
//!
//! Find in files only listed places; renaming a function or a tag across a
//! project meant opening every file. Replace uses the same matcher as the
//! find ([`super::search::find_matches`]: literal, optionally case-sensitive and
//! whole-word), so what the preview lists is exactly what changes. The
//! front end previews the matches, lets the user leave files out, then
//! calls [`EditorCore::replace_in_scripts`] with the files to change.
//!
//! The whole replacement is **one undo step** recording each file's
//! contents before and after ([`Change::files_only`]). Undo writes a file
//! back only while it still holds what the replacement wrote, so a file
//! edited afterwards (in the script editor or another program) is kept, and
//! the undo says so. Files are written like a script save
//! ([`EditorCore::write_script`], atomic, hot-reloaded in play mode,
//! breakpoints following their statements), also when the replacement
//! leaves a compile error: the report counts those files so the user can
//! fix or undo.

use std::collections::BTreeSet;

use ember_runtime::core::assets::{AssetSource, normalize_path};
use serde::Serialize;

use super::search::{MAX_QUERY_LEN, SearchOptions, is_project_script, replace_all};
use super::{EditorCore, EditorResult, invalid};
use crate::history::{Change, FileChange};

/// Most files one replacement may change.
pub const MAX_REPLACE_FILES: usize = 1000;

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
    /// `paths` (project-relative `.spk` files: the ones the user kept in the
    /// preview), or in every script of the project when `paths` is `None`.
    /// All files are written, then recorded as one undo step labelled with
    /// the query. A file that cannot be written stops the replacement: what
    /// was already written stays and is in the undo step.
    ///
    /// # Errors
    /// An empty or over-long query or replacement, more than
    /// [`MAX_REPLACE_FILES`] paths, a path that is not a project script, a
    /// file that would grow over [`spark::MAX_SOURCE_LEN`], or a write
    /// failure.
    pub fn replace_in_scripts(
        &mut self,
        query: &str,
        replacement: &str,
        opts: SearchOptions,
        paths: Option<&[String]>,
    ) -> EditorResult<ReplaceReport> {
        if query.is_empty() {
            return Err(invalid("the search text is empty"));
        }
        if query.len() > MAX_QUERY_LEN || replacement.len() > MAX_QUERY_LEN {
            return Err(invalid(format!(
                "the search or replacement text is too long (at most {MAX_QUERY_LEN} bytes)"
            )));
        }
        let named = paths.is_some();
        let files: BTreeSet<String> = match paths {
            None => self.script_paths().into_iter().collect(),
            Some(paths) => {
                if paths.len() > MAX_REPLACE_FILES {
                    return Err(invalid(format!(
                        "too many files (at most {MAX_REPLACE_FILES})"
                    )));
                }
                let mut files = BTreeSet::new();
                for p in paths {
                    let n = normalize_path(p).map_err(|e| invalid(e.to_string()))?;
                    if !is_project_script(&n) {
                        return Err(invalid(format!("`{n}` is not a project script")));
                    }
                    files.insert(n);
                }
                files
            }
        };
        let mut report = ReplaceReport::default();
        let mut changes = Vec::new();
        let mut result = Ok(());
        for path in files {
            let (new, count) = match self.read_script_bounded(&path) {
                Ok(text) => replace_all(&text, query, replacement, opts),
                Err(_) => (String::new(), 0),
            };
            if count == 0 {
                if named {
                    report.unchanged.push(path);
                }
                continue;
            }
            if new.len() > spark::MAX_SOURCE_LEN {
                result = Err(invalid(format!(
                    "{path} would grow over {} bytes; nothing more was replaced",
                    spark::MAX_SOURCE_LEN
                )));
                break;
            }
            let before = self.assets.read(&path).ok();
            match self.write_script(&path, &new, true) {
                Ok(diags) => {
                    changes.push(FileChange {
                        path: path.clone(),
                        before,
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
    /// statements and, in play mode, the game runs the restored code (as
    /// when the script is saved). Anything else is left alone.
    pub(crate) fn script_restored(&mut self, path: &str, before: Option<&[u8]>, after: &[u8]) {
        if !path.ends_with(".spk") {
            return;
        }
        let Ok(after) = std::str::from_utf8(after) else {
            return;
        };
        if let Some(before) = before.and_then(|b| std::str::from_utf8(b).ok()) {
            self.rebase_breakpoints(path, before, after);
        }
        if self.play.is_some()
            && self.check_script_source(path, after).is_empty()
            && let Some(play) = &mut self.play
        {
            let _ = play.sim.hot_reload(path, after);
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
                Some(&["scripts/a.spk".into(), "scripts/b.spk".into()]),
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
                Some(&["scripts/a.spk".into()]),
            )
            .unwrap();
        assert!(r.files[0].errors, "the file no longer compiles");
        let opts = SearchOptions::default();
        assert!(core.replace_in_scripts("", "x", opts, None).is_err());
        assert!(
            core.replace_in_scripts("a", "b", opts, Some(&["../x.spk".into()]))
                .is_err()
        );
        assert!(
            core.replace_in_scripts("a", "b", opts, Some(&["scenes/main.scene.ron".into()]))
                .is_err()
        );
        assert!(
            core.replace_in_scripts("a", "b", opts, Some(&[".ember/x.spk".into()]))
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
