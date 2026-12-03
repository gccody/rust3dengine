//! The GUI side of the editor's data-safety features.
//!
//! * **Changed on disk.** When the open scene (or prefab) changes on disk
//!   while it has unsaved changes, a banner offers to reload the file (an
//!   undoable step), keep the editor's version, or compare the two. Saving
//!   over a newer file always asks first (Reload / Overwrite / Cancel) and
//!   never overwrites silently. After undoing a reload, a banner says that
//!   saving will replace the file's version with the editor's.
//! * **Missing prefabs.** Instances whose prefab file was moved or deleted
//!   outside the editor are flagged in the hierarchy, and the inspector
//!   offers Relink… (a picker that lists files with the same name first)
//!   and Unpack.
//! * **Autosave and recovery.** Unsaved documents (scene, prefab, script
//!   tabs) are copied to the project's recovery folder every 30 seconds;
//!   after a crash the next start offers to restore them.
//!
//! The decisions live in plain functions over [`EditorCore`] and
//! [`UiState`] so tests can drive them without a window.

use egui::{RichText, Ui};
use ember_runtime::core::EntityId;
use ember_runtime::core::assets::AssetSource;

use super::dialogs::modal;
use super::icons;
use super::state::{Dialog, PendingAction, ScriptDoc, UiState};
use super::theme::PALETTE;
use super::widgets;
use crate::core::recovery::{RecoveredKind, RecoverySession, UnsavedScript};
use crate::core::{DiskDiff, EditorCore, EditorError, PrefabProblem};

/// How often unsaved work is copied to the recovery folder.
pub use crate::core::recovery::AUTOSAVE_INTERVAL;

/// Most candidates the relink picker shows.
const MAX_PICKER_ROWS: usize = 200;

/// Data-safety state of the GUI.
#[derive(Debug, Default)]
pub struct SafetyUi {
    /// The open document changed on disk while it has unsaved changes.
    pub conflict: bool,
    /// Content hash of the file on disk at the last check.
    pub disk_hash: Option<u64>,
    /// The user chose "Keep mine" against this version of the file: the
    /// banner stays hidden until the file changes again.
    pub kept_against: Option<u64>,
    /// The comparison shown in the conflict dialog.
    pub diff: Option<Result<DiskDiff, String>>,
    /// The last autosave error shown (each new one is shown once).
    pub autosave_error: Option<String>,
    /// Content hash of a changed file that could not be reloaded.
    pub failed_reload: Option<u64>,
    /// The user chose "Don't save" for a quit: the recovery copies go at
    /// exit, so the discarded work is not offered on the next start.
    pub discarded: bool,
    /// The user dismissed the "undid Reload from disk" banner.
    pub reload_note_hidden: bool,
}

/// The relink picker's state.
#[derive(Clone, Debug, PartialEq)]
pub struct RelinkState {
    /// The instance that asked.
    pub root: EntityId,
    /// The lost prefab.
    pub path: String,
    /// Prefabs to choose from (see [`EditorCore::relink_candidates`]).
    pub candidates: Vec<String>,
    /// Filter text.
    pub filter: String,
    /// The chosen prefab.
    pub chosen: Option<String>,
    /// Relink every instance of the lost prefab, not only this one.
    pub all: bool,
    /// How many instances link to the lost prefab.
    pub instances: usize,
}

// ------------------------------------------------------------ changed on disk

/// Checks the open document against its file (about once a second): a
/// clean document follows the file (an undoable reload), an edited one
/// raises the conflict banner.
pub fn check_disk(core: &mut EditorCore, ui: &mut UiState) {
    if core.is_playing() || !core.scene_changed_on_disk() {
        ui.safety.conflict = false;
        ui.safety.disk_hash = None;
        return;
    }
    // Cached by the core while the file's time and size stay the same: the
    // banner does not hash the file again on every check.
    let disk_hash = core.scene_file_hash();
    if !core.dirty {
        // A file that cannot be loaded (half written, broken) is reported
        // once per version, not on every check.
        if ui.safety.failed_reload.is_some() && ui.safety.failed_reload == disk_hash {
            return;
        }
        let path = core.scene_path.clone();
        let r = core.reload_from_disk();
        ui.safety.failed_reload = r.is_err().then_some(disk_hash).flatten();
        ui.report(r, |_| format!("Reloaded {path} (it changed on disk)"));
        ui.safety.conflict = false;
        return;
    }
    ui.safety.conflict = true;
    ui.safety.disk_hash = disk_hash;
}

/// Is the "changed on disk" banner shown?
pub fn banner_visible(ui: &UiState) -> bool {
    ui.safety.conflict && ui.safety.kept_against != ui.safety.disk_hash
}

/// The banner shown while the open document changed on disk and has
/// unsaved changes.
pub fn disk_banner(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    u.horizontal(|u| {
        u.label(
            RichText::new(icons::WARNING)
                .size(16.0)
                .color(PALETTE.warning),
        );
        u.label(
            RichText::new(format!(
                "{} changed on disk, and you have unsaved changes.",
                core.scene_path
            ))
            .strong(),
        );
        u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
            if u.button("Compare…")
                .on_hover_text("List what differs between your version and the file")
                .clicked()
            {
                open_conflict(core, ui, None);
            }
            if u.button("Keep mine")
                .on_hover_text(
                    "Keep editing your version; saving will ask before replacing the file",
                )
                .clicked()
            {
                ui.safety.kept_against = ui.safety.disk_hash;
            }
            if u.button(format!("{}  Reload from disk", icons::ARROW_CLOCKWISE))
                .on_hover_text("Load the file's version (Undo brings yours back)")
                .clicked()
            {
                reload(core, ui);
            }
        });
    });
}

/// Is the banner shown that says saving will overwrite the version a
/// reload had taken (after "Reload from disk" was undone)?
pub fn reload_note_visible(core: &EditorCore, ui: &mut UiState) -> bool {
    if !core.save_overwrites_reload() {
        // Shown again the next time a reload is undone.
        ui.safety.reload_note_hidden = false;
        return false;
    }
    !ui.safety.reload_note_hidden && !banner_visible(ui)
}

/// The banner shown after "Reload from disk" was undone: the editor shows
/// its version again, but the file still holds the other one, and saving
/// replaces it.
pub fn reload_undone_banner(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    u.horizontal(|u| {
        u.label(RichText::new(icons::WARNING).size(16.0).color(PALETTE.warning));
        u.label(
            RichText::new(format!(
                "You undid \u{201C}Reload from disk\u{201D}: saving will overwrite the changes made to {} outside the editor.",
                core.scene_path
            ))
            .strong(),
        );
        u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
            if u.button("OK")
                .on_hover_text("Hide this until the next undone reload")
                .clicked()
            {
                ui.safety.reload_note_hidden = true;
            }
            if u.button("Compare…")
                .on_hover_text("List what differs between your version and the file")
                .clicked()
            {
                open_conflict(core, ui, None);
            }
            if u.button(format!("{}  Reload from disk", icons::ARROW_CLOCKWISE))
                .on_hover_text("Take the file's version after all (Undo brings yours back)")
                .clicked()
            {
                reload(core, ui);
            }
        });
    });
}

/// Opens the conflict dialog with a fresh comparison; `then` runs after a
/// successful save.
pub fn open_conflict(core: &mut EditorCore, ui: &mut UiState, then: Option<PendingAction>) {
    ui.safety.diff = Some(core.disk_diff().map_err(|e| e.to_string()));
    ui.dialog = Some(Dialog::DiskConflict(then));
}

/// Reports the result of a save: a conflict with the file on disk opens
/// the conflict dialog (with `then` to run once saved) instead of an error.
pub fn report_save<T>(
    core: &mut EditorCore,
    ui: &mut UiState,
    r: Result<T, EditorError>,
    then: Option<PendingAction>,
    ok: impl FnOnce(&T) -> String,
) -> Option<T> {
    match r {
        Err(EditorError::Conflict(_)) => {
            open_conflict(core, ui, then);
            None
        }
        r => ui.report(r, ok),
    }
}

fn reload(core: &mut EditorCore, ui: &mut UiState) {
    let r = core.reload_from_disk();
    if ui
        .report(r, |p| {
            format!("Reloaded {p} from disk (Undo brings your version back)")
        })
        .is_some()
    {
        ui.safety.conflict = false;
        ui.safety.kept_against = None;
    }
}

/// What the conflict dialog's comparison says, line by line.
pub fn describe_diff(diff: &DiskDiff) -> Vec<String> {
    let mut lines = Vec::new();
    let mut group = |title: &str, names: &[String]| {
        if !names.is_empty() {
            lines.push(format!("{title}: {}", names.join(", ")));
        }
    };
    group("Only in the file on disk", &diff.only_on_disk);
    group("Only in your version", &diff.only_in_editor);
    group("Different", &diff.different);
    if diff.settings_differ {
        lines.push("Scene settings differ".to_string());
    }
    if diff.more > 0 {
        lines.push(format!("…and {} more", diff.more));
    }
    if lines.is_empty() {
        lines.push(if diff.details_differ {
            "The entities and settings are the same; the scene name or the leading comments differ."
                .to_string()
        } else if diff.text_differs {
            "The entities and settings are the same; only formatting or comments differ."
                .to_string()
        } else {
            "The two versions are the same.".to_string()
        });
    } else if diff.details_differ {
        lines.push("The scene name or the leading comments differ".to_string());
    }
    lines
}

/// The conflict dialog: compare, reload, overwrite or cancel.
pub fn conflict_dialog(
    ctx: &egui::Context,
    core: &mut EditorCore,
    ui: &mut UiState,
    then: Option<PendingAction>,
) {
    let path = core.scene_path.clone();
    let diff = ui.safety.diff.clone();
    let ((reload_it, overwrite, cancel), esc) = modal(
        ctx,
        "diskconflict",
        "Changed on disk",
        icons::WARNING,
        480.0,
        |u| {
            u.label(format!(
                "{path} changed on disk after you opened it (another program, a teammate or a version-control update). Saving your version replaces that change."
            ));
            u.add_space(8.0);
            match &diff {
                Some(Ok(d)) => {
                    egui::ScrollArea::vertical().max_height(200.0).show(u, |u| {
                        for line in describe_diff(d) {
                            u.label(RichText::new(line).color(PALETTE.text_dim));
                        }
                    });
                }
                Some(Err(e)) => {
                    u.label(RichText::new(format!("Cannot compare: {e}")).color(PALETTE.error));
                }
                None => {}
            }
            u.add_space(12.0);
            let mut r = (false, false, false);
            u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
                if widgets::primary_button(u, "Reload from disk")
                    .on_hover_text("Load the file's version (Undo brings yours back)")
                    .clicked()
                {
                    r.0 = true;
                }
                if u.add(
                    egui::Button::new(RichText::new("Overwrite").color(PALETTE.error))
                        .min_size(egui::vec2(90.0, 26.0)),
                )
                .on_hover_text("Save your version over the file")
                .clicked()
                {
                    r.1 = true;
                }
                if u.add(egui::Button::new("Cancel").min_size(egui::vec2(80.0, 26.0)))
                    .clicked()
                {
                    r.2 = true;
                }
            });
            r
        },
    );
    if cancel || esc {
        ui.dialog = None;
        ui.safety.diff = None;
    } else if reload_it {
        ui.dialog = None;
        ui.safety.diff = None;
        reload(core, ui);
    } else if overwrite {
        ui.dialog = None;
        ui.safety.diff = None;
        overwrite_and_continue(core, ui, then);
    }
}

/// Saves the open document over its file, then finishes `then` (saving
/// the rest first, which may ask again for another document).
pub fn overwrite_and_continue(
    core: &mut EditorCore,
    ui: &mut UiState,
    then: Option<PendingAction>,
) {
    let r = core.save_scene_with(None, true);
    if ui
        .report(r, |p| format!("Saved {p} (replaced the version on disk)"))
        .is_none()
    {
        return;
    }
    ui.safety.conflict = false;
    ui.safety.kept_against = None;
    let Some(action) = then else {
        return;
    };
    // Closing a prefab after saving it leaves the waiting scene as it is.
    if !matches!(action, PendingAction::ClosePrefab) && core.has_unsaved_changes() {
        let r = core.save_all();
        if report_save(core, ui, r, Some(action.clone()), |p| {
            format!("Saved {}", p.join(", "))
        })
        .is_none()
        {
            return;
        }
    }
    super::commands::perform(core, ui, action);
}

// ------------------------------------------------------------ autosave

/// The unsaved script tabs, for autosave.
pub fn unsaved_scripts(ui: &UiState) -> Vec<UnsavedScript> {
    ui.scripts
        .iter()
        .filter(|(_, d)| d.dirty())
        .map(|(path, d)| UnsavedScript {
            path: path.clone(),
            text: d.text.clone(),
            base_hash: Some(ember_runtime::core::pak::fnv1a64(d.saved.as_bytes())),
        })
        .collect()
}

/// Copies the unsaved work to the recovery folder (see
/// [`EditorCore::autosave`]); a failure is shown once.
pub fn autosave(core: &mut EditorCore, ui: &mut UiState) {
    let scripts = unsaved_scripts(ui);
    match core.autosave(&scripts) {
        Ok(_) => ui.safety.autosave_error = None,
        Err(e) => {
            let msg = format!("Autosave failed: {e}");
            if ui.safety.autosave_error.as_deref() != Some(msg.as_str()) {
                ui.toast(ember_runtime::LogLevel::Warn, msg.clone());
                ui.safety.autosave_error = Some(msg);
            }
        }
    }
}

/// What exiting does with this session's recovery copies: keeps them
/// (autosaving once more) while any document or script tab has unsaved
/// changes the user did not choose to discard, removes them otherwise. A
/// quit the user did not confirm (closed over RPC, say) therefore never
/// loses work, and work the user discarded is not offered again.
pub fn exit_recovery(core: &mut EditorCore, ui: &mut UiState) {
    let unsaved = core.has_unsaved_changes()
        || core.has_restored_scripts()
        || !super::script_editor::dirty_scripts(ui).is_empty();
    if unsaved && !ui.safety.discarded {
        log::warn!("exiting with unsaved changes: keeping a recovery copy");
        autosave(core, ui);
    } else {
        core.clear_recovery();
    }
}

// ------------------------------------------------------------ recovery

/// Offers the work of crashed sessions, if any (at startup, and from
/// File > Recover Unsaved Work…). Returns whether there was any.
pub fn offer_recovery(core: &mut EditorCore, ui: &mut UiState) -> bool {
    let sessions = core.recovery_sessions();
    if sessions.is_empty() {
        return false;
    }
    ui.dialog = Some(Dialog::Recover(sessions));
    true
}

/// "3 minutes ago", "2 hours ago", ... for a Unix time.
pub fn age(updated: u64, now: u64) -> String {
    let s = now.saturating_sub(updated);
    match s {
        0..=59 => "less than a minute ago".to_string(),
        60..=3599 => format!("{} minute(s) ago", s / 60),
        3600..=86_399 => format!("{} hour(s) ago", s / 3600),
        _ => format!("{} day(s) ago", s / 86_400),
    }
}

fn kind_name(kind: RecoveredKind) -> &'static str {
    match kind {
        RecoveredKind::Scene => "scene",
        RecoveredKind::Prefab => "prefab",
        RecoveredKind::Script => "script",
    }
}

/// The recovery prompt.
pub fn recovery_dialog(
    ctx: &egui::Context,
    core: &mut EditorCore,
    ui: &mut UiState,
    sessions: Vec<RecoverySession>,
) {
    let Some(newest) = sessions.first().cloned() else {
        ui.dialog = None;
        return;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let ((restore, discard, later), esc) = modal(
        ctx,
        "recover",
        "Recover unsaved work",
        icons::ARROW_COUNTER_CLOCKWISE,
        480.0,
        |u| {
            u.label(format!(
                "The editor did not close normally. It saved copies of unsaved work {}:",
                age(newest.updated, now)
            ));
            u.add_space(6.0);
            for e in &newest.entries {
                u.label(
                    RichText::new(format!("• {} ({})", e.path, kind_name(e.kind)))
                        .monospace()
                        .color(PALETTE.text_dim),
                );
            }
            u.add_space(6.0);
            widgets::hint(
                u,
                "Restoring opens the scene as unsaved changes and the scripts as unsaved tabs; prefabs are written next to their file as \"(recovered)\" copies. Your files are not changed until you save.",
            );
            if sessions.len() > 1 {
                widgets::hint(
                    u,
                    &format!(
                        "{} older session(s) follow after this one.",
                        sessions.len() - 1
                    ),
                );
            }
            u.add_space(12.0);
            let mut r = (false, false, false);
            u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
                if widgets::primary_button(u, "Restore").clicked() {
                    r.0 = true;
                }
                if u.add(
                    egui::Button::new(RichText::new("Discard").color(PALETTE.error))
                        .min_size(egui::vec2(90.0, 26.0)),
                )
                .on_hover_text("Delete these copies")
                .clicked()
                {
                    r.1 = true;
                }
                if u.add(egui::Button::new("Later").min_size(egui::vec2(80.0, 26.0)))
                    .on_hover_text(
                        "Keep the copies; File > Recover Unsaved Work… offers them again",
                    )
                    .clicked()
                {
                    r.2 = true;
                }
            });
            r
        },
    );
    if later || esc {
        ui.dialog = None;
    } else if restore {
        ui.dialog = None;
        restore_session(core, ui, &newest.id);
        offer_next(core, ui);
    } else if discard {
        ui.dialog = None;
        let r = core.discard_recovery(&newest.id);
        ui.report(r, |_| "Discarded the recovered copies".to_string());
        offer_next(core, ui);
    }
}

fn offer_next(core: &mut EditorCore, ui: &mut UiState) {
    if ui.dialog.is_none() {
        offer_recovery(core, ui);
    }
}

/// Restores a crashed session: the scene comes back as unsaved changes,
/// script buffers as unsaved tabs.
pub fn restore_session(core: &mut EditorCore, ui: &mut UiState, id: &str) {
    let r = core.restore_recovery(id);
    let Some(report) = ui.report(r, |_| String::new()) else {
        return;
    };
    let opened = open_restored_scripts(core, ui);
    let mut parts = Vec::new();
    if let Some(scene) = &report.scene {
        parts.push(format!("{scene} (unsaved)"));
    }
    parts.extend(report.copies.iter().map(|(_, c)| c.clone()));
    parts.extend(opened);
    if !parts.is_empty() {
        ui.status(format!("Restored {}", parts.join(", ")));
    }
    for s in &report.skipped {
        ui.toast(ember_runtime::LogLevel::Warn, format!("Not restored: {s}"));
    }
    // The restored work is unsaved: copy it into this session right away.
    autosave(core, ui);
}

/// Opens the script buffers a restore brought back (from the recovery
/// prompt, or a `recovery.restore` call while the GUI runs) as unsaved
/// tabs. A tab that already has unsaved edits keeps them: the recovered
/// text then opens in a tab of its own at a free `(recovered)` path, not
/// written to disk until the user saves it. Returns the opened tabs'
/// paths.
pub fn open_restored_scripts(core: &mut EditorCore, ui: &mut UiState) -> Vec<String> {
    let mut opened = Vec::new();
    for s in core.take_restored_scripts() {
        let path = match ui.scripts.get(&s.path) {
            Some(doc) if doc.text == s.text => {
                ui.open_tab(super::state::Tab::Script(s.path.clone()));
                continue;
            }
            Some(doc) if doc.dirty() => {
                let Some(copy) = free_recovered_path(core, ui, &s.path) else {
                    ui.error(format!(
                        "Cannot open the recovered version of {}: no free name",
                        s.path
                    ));
                    continue;
                };
                ui.toast(
                    ember_runtime::LogLevel::Warn,
                    format!(
                        "{} has unsaved edits, so its recovered version opened as {copy}",
                        s.path
                    ),
                );
                ui.scripts.insert(
                    copy.clone(),
                    ScriptDoc {
                        text: s.text.clone(),
                        ..Default::default()
                    },
                );
                copy
            }
            _ => {
                let saved = core.assets.read_string(&s.path).unwrap_or_default();
                let disk = core
                    .assets
                    .read(&s.path)
                    .ok()
                    .map(|b| ember_runtime::core::pak::fnv1a64(&b));
                let doc = ScriptDoc {
                    saved,
                    text: s.text.clone(),
                    conflict: disk != s.base_hash,
                    ..Default::default()
                };
                ui.scripts.insert(s.path.clone(), doc);
                s.path.clone()
            }
        };
        ui.open_tab(super::state::Tab::Script(path.clone()));
        opened.push(path);
    }
    if !opened.is_empty() {
        // They are the GUI's buffers now: copy them right away.
        autosave(core, ui);
    }
    opened
}

/// `scripts/a (recovered).spk` (or `(recovered 2)`, ...): a path no file
/// and no open tab uses.
fn free_recovered_path(core: &EditorCore, ui: &UiState, path: &str) -> Option<String> {
    let (stem, ext) = path.rsplit_once('.').unwrap_or((path, ""));
    (1..=99)
        .map(|n| {
            let tag = if n == 1 {
                "(recovered)".to_string()
            } else {
                format!("(recovered {n})")
            };
            if ext.is_empty() {
                format!("{stem} {tag}")
            } else {
                format!("{stem} {tag}.{ext}")
            }
        })
        .find(|p| !core.assets.exists(p) && !ui.scripts.contains_key(p))
}

// ------------------------------------------------------------ missing prefabs

/// The inspector banner for an instance whose prefab is missing or
/// unusable: what happened, and the ways out.
pub fn missing_prefab_banner(
    u: &mut Ui,
    core: &mut EditorCore,
    ui: &mut UiState,
    problem: &PrefabProblem,
) {
    egui::Frame::new()
        .fill(PALETTE.warning.gamma_multiply(0.14))
        .stroke(egui::Stroke::new(1.0, PALETTE.warning.gamma_multiply(0.5)))
        .corner_radius(4)
        .inner_margin(egui::Margin::symmetric(6, 4))
        .show(u, |u| {
            u.horizontal_wrapped(|u| {
                u.label(RichText::new(icons::WARNING).color(PALETTE.warning));
                let what = if problem.missing {
                    "Prefab file missing"
                } else {
                    "Prefab cannot be loaded"
                };
                u.label(RichText::new(what).color(PALETTE.warning).strong());
            });
            u.label(RichText::new(&problem.message).small());
            widgets::hint(
                u,
                "This instance keeps its last version. Point it at the prefab's new location, or turn it into ordinary entities.",
            );
            if core.is_playing() {
                return;
            }
            u.horizontal(|u| {
                if u.button(format!("{}  Relink…", icons::LINK))
                    .on_hover_text("Choose the prefab this instance should link to")
                    .clicked()
                {
                    open_relink(core, ui, problem);
                }
                if u.button(format!("{}  Unpack", icons::LINK_BREAK))
                    .on_hover_text("Turn the instance into ordinary entities")
                    .clicked()
                {
                    super::prefab_ui::perform(
                        core,
                        ui,
                        super::prefab_ui::PrefabAction::Unpack {
                            id: problem.root,
                            completely: false,
                        },
                    );
                }
            });
        });
}

/// Opens the relink picker for an instance.
pub fn open_relink(core: &mut EditorCore, ui: &mut UiState, problem: &PrefabProblem) {
    let candidates = core.relink_candidates(&problem.path);
    let instances = core
        .prefab_problems()
        .values()
        .filter(|p| p.path == problem.path)
        .count()
        .max(1);
    let file = problem.path.rsplit('/').next().unwrap_or(&problem.path);
    let chosen = candidates
        .first()
        .filter(|c| c.rsplit('/').next() == Some(file))
        .cloned();
    ui.dialog = Some(Dialog::RelinkPrefab(Box::new(RelinkState {
        root: problem.root,
        path: problem.path.clone(),
        candidates,
        filter: String::new(),
        chosen,
        all: instances > 1,
        instances,
    })));
}

/// The candidates matching the picker's filter (case-insensitive).
pub fn filtered(state: &RelinkState) -> Vec<&str> {
    let f = state.filter.trim().to_lowercase();
    state
        .candidates
        .iter()
        .filter(|c| f.is_empty() || c.to_lowercase().contains(&f))
        .take(MAX_PICKER_ROWS)
        .map(String::as_str)
        .collect()
}

/// Relinks as the picker says. Returns the status message on success.
pub fn apply_relink(core: &mut EditorCore, state: &RelinkState) -> Result<String, EditorError> {
    let Some(to) = &state.chosen else {
        return Err(EditorError::Invalid("choose a prefab".into()));
    };
    if state.all {
        let ids = core.relink_prefab_all(&state.path, to)?;
        Ok(format!("{} instance(s) now link to {to}", ids.len()))
    } else {
        core.relink_prefab(state.root, to)?;
        Ok(format!("The instance now links to {to}"))
    }
}

/// The relink picker.
pub fn relink_dialog(
    ctx: &egui::Context,
    core: &mut EditorCore,
    ui: &mut UiState,
    mut state: RelinkState,
) {
    let ((ok, cancel), esc) = modal(ctx, "relink", "Relink prefab", icons::LINK, 460.0, |u| {
        u.label(format!("{} is missing. Link to:", state.path));
        u.add_space(4.0);
        let r = u.add(
            egui::TextEdit::singleline(&mut state.filter)
                .hint_text("Filter")
                .desired_width(f32::INFINITY),
        );
        super::dialogs::autofocus(u, &r, None);
        u.add_space(4.0);
        let rows = filtered(&state)
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>();
        egui::ScrollArea::vertical().max_height(220.0).show(u, |u| {
            if rows.is_empty() {
                u.label(RichText::new("No prefab matches").color(PALETTE.text_dim));
            }
            for c in rows {
                let selected = state.chosen.as_deref() == Some(c.as_str());
                if u.selectable_label(selected, RichText::new(&c).monospace())
                    .clicked()
                {
                    state.chosen = Some(c);
                }
            }
        });
        if state.instances > 1 {
            u.checkbox(
                &mut state.all,
                format!("Relink all {} instances of {}", state.instances, state.path),
            );
        }
        super::dialogs::buttons(u, "Relink", state.chosen.is_some())
    });
    if cancel || esc {
        ui.dialog = None;
    } else if ok {
        ui.dialog = None;
        let r = apply_relink(core, &state);
        ui.prefab.invalidate();
        ui.report(r, Clone::clone);
    } else {
        ui.dialog = Some(Dialog::RelinkPrefab(Box::new(state)));
    }
}

/// Status line for prefabs hot reload found changed: a missing file is
/// not a reload.
pub fn reload_status(core: &EditorCore, path: &str) -> (String, bool) {
    if path.ends_with(".prefab.ron") && !core.assets.exists(path) {
        let n = core
            .prefab_problems()
            .values()
            .filter(|p| p.path == path)
            .count();
        let msg = if n == 0 {
            format!("{path} is missing (moved or deleted outside the editor)")
        } else {
            format!(
                "{path} is missing (moved or deleted outside the editor): {n} instance(s) keep their last version; select one to relink or unpack it"
            )
        };
        return (msg, true);
    }
    (format!("Hot reloaded {path}"), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> (tempfile::TempDir, EditorCore, UiState) {
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        (dir, core, UiState::default())
    }

    fn change_on_disk(dir: &tempfile::TempDir, core: &EditorCore) {
        let path = dir.path().join(&core.scene_path);
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, format!("{text}\n// outside\n")).unwrap();
    }

    #[test]
    fn a_clean_scene_follows_the_file_and_an_edited_one_raises_the_banner() {
        let (dir, mut core, mut ui) = project();
        change_on_disk(&dir, &core);
        check_disk(&mut core, &mut ui);
        assert!(!banner_visible(&ui), "clean: reloaded");
        assert!(!core.scene_changed_on_disk());

        core.create_entity("Mine", None, None).unwrap();
        change_on_disk(&dir, &core);
        check_disk(&mut core, &mut ui);
        assert!(banner_visible(&ui));
        assert!(
            core.world.find_by_name("Mine").is_some(),
            "nothing reloaded"
        );
        // Keep mine hides the banner until the file changes again.
        ui.safety.kept_against = ui.safety.disk_hash;
        assert!(!banner_visible(&ui));
        change_on_disk(&dir, &core);
        check_disk(&mut core, &mut ui);
        assert!(banner_visible(&ui));
    }

    #[test]
    fn undoing_a_reload_warns_that_saving_overwrites_the_file() {
        let (dir, mut core, mut ui) = project();
        core.create_entity("Mine", None, None).unwrap();
        change_on_disk(&dir, &core);
        check_disk(&mut core, &mut ui);
        reload(&mut core, &mut ui);
        assert!(!reload_note_visible(&core, &mut ui));
        core.undo().unwrap();
        assert!(reload_note_visible(&core, &mut ui));
        ui.safety.reload_note_hidden = true;
        assert!(!reload_note_visible(&core, &mut ui), "dismissed");
        core.save_scene(None).unwrap();
        assert!(!reload_note_visible(&core, &mut ui));
        assert!(!ui.safety.reload_note_hidden, "reset for the next time");
    }

    #[test]
    fn a_broken_file_on_disk_is_reported_once() {
        let (dir, mut core, mut ui) = project();
        let path = dir.path().join(&core.scene_path);
        std::fs::write(&path, "(version: 1, entities: [ broken").unwrap();
        check_disk(&mut core, &mut ui);
        assert!(ui.safety.failed_reload.is_some());
        assert_eq!(ui.toasts.len(), 1);
        check_disk(&mut core, &mut ui);
        assert_eq!(ui.toasts.len(), 1, "not again for the same file");
        assert!(core.world.find_by_name("Main Camera").is_some(), "kept");
    }

    #[test]
    fn saving_over_a_newer_file_opens_the_conflict_dialog() {
        let (dir, mut core, mut ui) = project();
        core.create_entity("Mine", None, None).unwrap();
        change_on_disk(&dir, &core);
        let r = core.save_scene(None);
        assert!(
            report_save(&mut core, &mut ui, r, Some(PendingAction::NewScene), |_| {
                String::new()
            })
            .is_none()
        );
        assert_eq!(
            ui.dialog,
            Some(Dialog::DiskConflict(Some(PendingAction::NewScene)))
        );
        let lines = describe_diff(ui.safety.diff.as_ref().unwrap().as_ref().unwrap());
        assert!(lines.iter().any(|l| l.contains("Mine")), "{lines:?}");
        // Overwrite saves, then continues with the pending action.
        ui.dialog = None;
        overwrite_and_continue(&mut core, &mut ui, None);
        assert!(!core.dirty);
        let text = std::fs::read_to_string(dir.path().join(&core.scene_path)).unwrap();
        assert!(text.contains("Mine") && !text.contains("// outside"));
    }

    #[test]
    fn unsaved_script_tabs_are_autosaved_and_restored_as_tabs() {
        let (dir, mut core, mut ui) = project();
        core.write_script("scripts/a.spk", "fn on_start() {\n}\n", false)
            .unwrap();
        super::super::script_editor::open(&mut core, &mut ui, "scripts/a.spk");
        let edited = "fn on_start() {\n    print(\"unsaved\")\n}\n";
        ui.scripts.get_mut("scripts/a.spk").unwrap().text = edited.into();
        assert_eq!(unsaved_scripts(&ui).len(), 1);
        autosave(&mut core, &mut ui);
        assert!(ui.safety.autosave_error.is_none());
        drop(core);

        let mut core = EditorCore::open(dir.path(), false).unwrap();
        let mut ui = UiState::default();
        assert!(offer_recovery(&mut core, &mut ui));
        let Some(Dialog::Recover(sessions)) = ui.dialog.clone() else {
            panic!("no recovery prompt");
        };
        ui.dialog = None;
        restore_session(&mut core, &mut ui, &sessions[0].id);
        let doc = &ui.scripts["scripts/a.spk"];
        assert_eq!(doc.text, edited);
        assert!(doc.dirty(), "restored as an unsaved tab");
        assert!(
            ui.tab_requests
                .contains(&super::super::state::Tab::Script("scripts/a.spk".into()))
        );
        assert!(!offer_recovery(&mut core, &mut ui), "offered once");
    }

    #[test]
    fn the_relink_picker_suggests_the_moved_file_and_relinks_all() {
        let (dir, mut core, mut ui) = project();
        let e = core.create_entity("Pickup", None, None).unwrap();
        core.create_prefab(e, "prefabs/pickup.prefab.ron").unwrap();
        core.instantiate_prefab("prefabs/pickup.prefab.ron", None, None)
            .unwrap();
        core.write_asset_text(
            "prefabs/other.prefab.ron",
            "(version: 1, root: 1, entities: [(id: 1)])",
        )
        .unwrap();
        core.save_scene(None).unwrap();
        std::fs::create_dir_all(dir.path().join("prefabs/items")).unwrap();
        std::fs::rename(
            dir.path().join("prefabs/pickup.prefab.ron"),
            dir.path().join("prefabs/items/pickup.prefab.ron"),
        )
        .unwrap();
        let changed = core.poll_asset_changes();
        let (msg, warn) = reload_status(&core, &changed[0]);
        assert!(
            warn && msg.contains("missing") && !msg.contains("Hot reloaded"),
            "{msg}"
        );

        let problem = core.prefab_problems().values().next().unwrap().clone();
        open_relink(&mut core, &mut ui, &problem);
        let Some(Dialog::RelinkPrefab(state)) = ui.dialog.clone() else {
            panic!("no picker");
        };
        assert_eq!(
            state.chosen.as_deref(),
            Some("prefabs/items/pickup.prefab.ron")
        );
        assert_eq!(state.instances, 2);
        assert!(state.all);
        let mut filtered_state = (*state).clone();
        filtered_state.filter = "OTHER".into();
        assert_eq!(filtered(&filtered_state), ["prefabs/other.prefab.ron"]);
        let msg = apply_relink(&mut core, &state).unwrap();
        assert!(msg.starts_with("2 instance"), "{msg}");
        assert!(core.prefab_problems().is_empty());
    }

    /// A crashed session holding an unsaved buffer of `path`.
    fn crashed_session_with_script(dir: &tempfile::TempDir, path: &str, text: &str) -> String {
        let mut core = EditorCore::open(dir.path(), false).unwrap();
        let base = core
            .assets
            .read(path)
            .ok()
            .map(|b| ember_runtime::core::pak::fnv1a64(&b));
        core.autosave(&[UnsavedScript {
            path: path.into(),
            text: text.into(),
            base_hash: base,
        }])
        .unwrap();
        core.recovery_session_id().unwrap().to_string()
    }

    #[test]
    fn restoring_never_replaces_a_tab_with_unsaved_edits() {
        let (dir, mut core, mut ui) = project();
        let path = "scripts/a.spk";
        core.write_script(path, "fn on_start() {\n}\n", false)
            .unwrap();
        let recovered = "fn on_start() {\n    print(\"recovered\")\n}\n";
        let id = crashed_session_with_script(&dir, path, recovered);
        // This session edits the same script before restoring.
        super::super::script_editor::open(&mut core, &mut ui, path);
        let mine = "fn on_start() {\n    print(\"mine\")\n}\n";
        ui.scripts.get_mut(path).unwrap().text = mine.into();
        restore_session(&mut core, &mut ui, &id);
        assert_eq!(ui.scripts[path].text, mine, "the open edits are kept");
        let copy = "scripts/a (recovered).spk";
        assert_eq!(ui.scripts[copy].text, recovered);
        assert!(ui.scripts[copy].dirty(), "unsaved until the user saves it");
        assert!(!core.assets.exists(copy), "nothing written");
        assert!(
            ui.tab_requests
                .contains(&super::super::state::Tab::Script(copy.into()))
        );
    }

    #[test]
    fn scripts_restored_over_rpc_open_as_tabs() {
        let (dir, mut core, mut ui) = project();
        let path = "scripts/b.spk";
        core.write_script(path, "fn on_start() {\n}\n", false)
            .unwrap();
        let recovered = "fn on_start() {\n    print(\"recovered\")\n}\n";
        let id = crashed_session_with_script(&dir, path, recovered);
        // `recovery.restore` goes to the core directly.
        core.restore_recovery(&id).unwrap();
        assert!(core.has_restored_scripts());
        let opened = open_restored_scripts(&mut core, &mut ui);
        assert_eq!(opened, vec![path.to_string()]);
        assert_eq!(ui.scripts[path].text, recovered);
        assert!(!ui.scripts[path].conflict);
        assert!(!core.has_restored_scripts());
        // They are the GUI's unsaved buffers now, autosaved as such.
        assert_eq!(unsaved_scripts(&ui).len(), 1);
    }

    #[test]
    fn exiting_keeps_unsaved_work_unless_the_user_discarded_it() {
        let (dir, mut core, mut ui) = project();
        let recovery = dir.path().join(crate::core::recovery::RECOVERY_DIR);
        // Only a script tab is unsaved (the scene is clean): still kept.
        core.write_script("scripts/a.spk", "fn on_start() {\n}\n", false)
            .unwrap();
        super::super::script_editor::open(&mut core, &mut ui, "scripts/a.spk");
        ui.scripts.get_mut("scripts/a.spk").unwrap().text = "// unsaved\n".into();
        exit_recovery(&mut core, &mut ui);
        assert!(recovery.is_dir(), "a copy for the next start");
        assert!(core.recovery_session_id().is_some());
        // "Don't save" on quit: the copies go.
        ui.safety.discarded = true;
        exit_recovery(&mut core, &mut ui);
        assert!(!recovery.exists());
        // Nothing unsaved: nothing kept.
        let (_dir2, mut core2, mut ui2) = project();
        exit_recovery(&mut core2, &mut ui2);
        assert!(core2.recovery_session_id().is_none());
    }

    #[test]
    fn closing_a_prefab_changed_on_disk_offers_to_overwrite_then_closes() {
        let (dir, mut core, mut ui) = project();
        let e = core.create_entity("Crate", None, None).unwrap();
        core.create_prefab(e, "prefabs/crate.prefab.ron").unwrap();
        core.save_scene(None).unwrap();
        core.create_entity("Unsaved", None, None).unwrap();
        let root = core.open_prefab("prefabs/crate.prefab.ron").unwrap();
        core.rename_entity(root, "Mine").unwrap();
        let file = dir.path().join("prefabs/crate.prefab.ron");
        let theirs = format!("{}\n// theirs\n", std::fs::read_to_string(&file).unwrap());
        std::fs::write(&file, &theirs).unwrap();
        super::super::prefab_ui::close(&mut core, &mut ui, true);
        assert_eq!(
            ui.dialog,
            Some(Dialog::DiskConflict(Some(PendingAction::ClosePrefab)))
        );
        assert!(core.prefab_mode().is_some(), "still open");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), theirs);
        // Overwrite saves the prefab and closes it; the waiting scene's
        // unsaved work is left for the user to save.
        ui.dialog = None;
        overwrite_and_continue(&mut core, &mut ui, Some(PendingAction::ClosePrefab));
        assert!(core.prefab_mode().is_none());
        assert!(std::fs::read_to_string(&file).unwrap().contains("Mine"));
        assert!(core.dirty, "the scene was not saved behind the user's back");
        assert!(core.world.find_by_name("Unsaved").is_some());
    }

    #[test]
    fn the_comparison_says_what_differs_when_the_entities_do_not() {
        let mut diff = DiskDiff {
            text_differs: true,
            ..DiskDiff::default()
        };
        assert!(describe_diff(&diff)[0].contains("only formatting or comments"));
        diff.details_differ = true;
        assert!(describe_diff(&diff)[0].contains("name or the leading comments"));
        diff.details_differ = false;
        diff.text_differs = false;
        assert!(describe_diff(&diff)[0].contains("the same"));
    }

    #[test]
    fn ages_read_naturally() {
        assert_eq!(age(100, 130), "less than a minute ago");
        assert_eq!(age(0, 180), "3 minute(s) ago");
        assert_eq!(age(0, 7200), "2 hour(s) ago");
        assert_eq!(age(200, 100), "less than a minute ago");
    }
}
