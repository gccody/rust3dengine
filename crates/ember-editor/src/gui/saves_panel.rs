//! The Saves inspector: what the game has saved, without opening files.
//!
//! Scripts save with `save.*` and `prefs.*` (see "Save games" in
//! `docs/scripting-api.md`); play mode keeps the slots in a store of its
//! own (memory, the project's `.ember` folder or the real per-user folder,
//! Play → Save games while playing). Developers need to see what a save
//! holds while they debug saving and loading — the decoded keys and values,
//! the slot's metadata, time, size and schema version — and to delete a
//! save to test a fresh start, like Unity users do with PlayerPrefs editors
//! or Godot users by opening `user://`. This panel lists:
//!
//! * while playing, the running game's **working save** (what scripts have
//!   set but not committed yet) and its **live preferences**;
//! * the **stored preferences** and every **save slot** of the store.
//!
//! The list is read again on Refresh, when the panel is shown, and once a
//! second while it is visible (slots change as the game commits). Reading
//! is cheap: the store holds a handful of small files.

use egui::{RichText, Ui};
use ember_runtime::core::save::{PREFS_SLOT, SaveData, SaveValue, StoreKind, unix_now};

use super::commands::Command;
use super::icons;
use super::state::{Tab, UiState};
use super::theme::PALETTE;
use super::widgets;
use crate::core::{EditorCore, PlaySaveMode};

/// How often the slot list is read again while the panel is visible.
const REFRESH_SECONDS: f64 = 1.0;

/// What the panel shows on its right side.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveSource {
    /// The running game's working save (not committed).
    Working,
    /// The running game's preferences.
    LivePrefs,
    /// The stored preferences.
    Prefs,
    /// A stored save slot.
    Slot(String),
}

/// One stored slot in the list.
#[derive(Clone, Debug, PartialEq)]
pub struct SlotRow {
    /// Slot name.
    pub slot: String,
    /// Commit time, seconds since the Unix epoch (0 if unknown).
    pub saved_at: u64,
    /// File size in bytes.
    pub size: usize,
    /// Number of keys.
    pub keys: usize,
    /// The slot's display name (`name` metadata), if any.
    pub title: Option<String>,
    /// The slot could not be read or decoded.
    pub problem: Option<String>,
}

/// The Saves panel's own state.
#[derive(Debug, Default)]
pub struct SavesUi {
    /// The stored slots, as last read.
    pub slots: Vec<SlotRow>,
    /// Do stored preferences exist?
    pub has_prefs: bool,
    /// What is shown on the right.
    pub selected: Option<SaveSource>,
    /// When the list was last read (`egui` time), `None` to read now.
    pub read_at: Option<f64>,
    /// Why the store could not be listed (no per-user folder, I/O).
    pub error: Option<String>,
    /// Filter over keys of the shown document.
    pub filter: String,
    /// The delete button waiting for its confirming second click.
    pub confirm: Option<String>,
}

/// Runs the panel's command.
pub fn run(cmd: Command, ui: &mut UiState) {
    if cmd == Command::ShowSaves {
        ui.saves.read_at = None;
        ui.focus_tab(Tab::Saves);
    }
}

/// Reads the slot list of the play-mode store into `state`.
pub fn read_slots(core: &EditorCore, state: &mut SavesUi) {
    state.error = None;
    let slots = match core.save_slots(StoreKind::Saves) {
        Ok(s) => s,
        Err(e) => {
            state.slots.clear();
            state.has_prefs = false;
            state.error = Some(e.to_string());
            return;
        }
    };
    state.slots = slots
        .into_iter()
        .map(|slot| match core.read_save_sized(StoreKind::Saves, &slot) {
            Ok(Some((data, size))) => SlotRow {
                saved_at: data.saved_at(),
                size,
                keys: data.len(),
                title: data.meta("name").map(str::to_string),
                problem: None,
                slot,
            },
            Ok(None) => SlotRow {
                saved_at: 0,
                size: 0,
                keys: 0,
                title: None,
                problem: Some("deleted while reading".into()),
                slot,
            },
            Err(e) => SlotRow {
                saved_at: 0,
                size: 0,
                keys: 0,
                title: None,
                problem: Some(e.to_string()),
                slot,
            },
        })
        .collect();
    // Newest first, as a load screen would list them.
    state
        .slots
        .sort_by(|a, b| b.saved_at.cmp(&a.saved_at).then(a.slot.cmp(&b.slot)));
    state.has_prefs = core
        .save_slots(StoreKind::Prefs)
        .is_ok_and(|s| s.iter().any(|p| p.eq_ignore_ascii_case(PREFS_SLOT)));
    let still_there = match &state.selected {
        Some(SaveSource::Slot(s)) => state.slots.iter().any(|r| &r.slot == s),
        Some(SaveSource::Prefs) => state.has_prefs,
        Some(SaveSource::Working | SaveSource::LivePrefs) => core.is_playing(),
        None => false,
    };
    if !still_there {
        state.selected = if core.is_playing() {
            Some(SaveSource::Working)
        } else {
            state
                .slots
                .first()
                .map(|r| SaveSource::Slot(r.slot.clone()))
        };
    }
}

/// "12 s ago", "5 min ago", "3 h ago", "2 days ago" for a commit time
/// (`now` and `then` in Unix seconds).
pub fn age_label(then: u64, now: u64) -> String {
    if then == 0 {
        return "time unknown".into();
    }
    let s = now.saturating_sub(then);
    match s {
        0..=59 => format!("{s} s ago"),
        60..=3599 => format!("{} min ago", s / 60),
        3600..=86_399 => format!("{} h ago", s / 3600),
        _ => {
            let d = s / 86_400;
            format!("{d} day{} ago", if d == 1 { "" } else { "s" })
        }
    }
}

/// One-line text of a value: scalars in full (strings quoted, cut at 200
/// characters), lists and maps by their size.
pub fn value_text(v: &SaveValue) -> String {
    match v {
        SaveValue::Int(i) => i.to_string(),
        SaveValue::Float(f) => format!("{f:?}"),
        SaveValue::Bool(b) => b.to_string(),
        SaveValue::Str(s) => {
            let cut: String = s.chars().take(200).collect();
            if cut.len() < s.len() {
                format!("{cut:?}…")
            } else {
                format!("{s:?}")
            }
        }
        SaveValue::Vec2([x, y]) => format!("({x}, {y})"),
        SaveValue::Vec3([x, y, z]) => format!("({x}, {y}, {z})"),
        SaveValue::List(items) => format!(
            "{} item{}",
            items.len(),
            if items.len() == 1 { "" } else { "s" }
        ),
        SaveValue::Map(m) => format!("{} entr{}", m.len(), if m.len() == 1 { "y" } else { "ies" }),
    }
}

/// Does the key (or, for strings, the value) match the filter?
pub fn key_matches(key: &str, value: &SaveValue, filter: &str) -> bool {
    let q = filter.trim().to_lowercase();
    q.is_empty()
        || key.to_lowercase().contains(&q)
        || matches!(value, SaveValue::Str(s) if s.to_lowercase().contains(&q))
}

/// Where the store lives, in words.
fn store_label(mode: PlaySaveMode) -> &'static str {
    match mode {
        PlaySaveMode::Memory => "kept in memory until the editor closes",
        PlaySaveMode::Project => "files in the project's .ember/saves and .ember/prefs",
        PlaySaveMode::User => "the exported game's real per-user data folder",
    }
}

/// Draws the panel.
pub fn show(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    let now = u.input(|i| i.time);
    let stale = ui
        .saves
        .read_at
        .is_none_or(|t| now - t >= REFRESH_SECONDS || now < t);
    if stale {
        read_slots(core, &mut ui.saves);
        ui.saves.read_at = Some(now);
    }
    u.ctx()
        .request_repaint_after(std::time::Duration::from_secs_f64(REFRESH_SECONDS));
    header(u, core, ui);
    u.separator();
    if let Some(e) = &ui.saves.error {
        widgets::empty_state(u, icons::WARNING, "The save store cannot be read", e);
        return;
    }
    let playing = core.is_playing();
    if !playing && ui.saves.slots.is_empty() && !ui.saves.has_prefs {
        widgets::empty_state(
            u,
            icons::FLOPPY_DISK,
            "No saves yet",
            "Saves appear here when the game commits one (`save.commit(\"slot1\")`) or writes its preferences (`prefs.save()`). While the game runs, its working save is listed too.",
        );
        return;
    }
    let list_width = (u.available_width() * 0.35).clamp(150.0, 260.0);
    u.horizontal_top(|u| {
        u.allocate_ui_with_layout(
            egui::vec2(list_width, u.available_height()),
            egui::Layout::top_down(egui::Align::Min),
            |u| list(u, core, ui, playing),
        );
        u.separator();
        u.vertical(|u| details(u, core, ui));
    });
}

fn header(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    u.horizontal_wrapped(|u| {
        let mode = core.play_save_mode();
        u.label(RichText::new("Store:").color(PALETTE.text_dim));
        let mut chosen = mode;
        egui::ComboBox::from_id_salt("saves_store_mode")
            .selected_text(match mode {
                PlaySaveMode::Memory => "In memory",
                PlaySaveMode::Project => "Project folder",
                PlaySaveMode::User => "Player data folder",
            })
            .show_ui(u, |u| {
                u.selectable_value(&mut chosen, PlaySaveMode::Memory, "In memory");
                u.selectable_value(&mut chosen, PlaySaveMode::Project, "Project folder");
                u.selectable_value(&mut chosen, PlaySaveMode::User, "Player data folder");
            })
            .response
            .on_hover_text("Where play mode keeps save games and preferences (also Play → Save games while playing)");
        if chosen != mode {
            let r = core.set_play_save_mode(chosen);
            ui.report(r, |_| "Save games while playing: store changed".to_string());
            ui.saves.read_at = None;
            ui.saves.selected = None;
        }
        u.label(
            RichText::new(store_label(core.play_save_mode()))
                .small()
                .color(PALETTE.text_faint),
        );
        if widgets::icon_button(u, icons::ARROW_CLOCKWISE, "Read the store again").clicked() {
            ui.saves.read_at = None;
        }
    });
}

fn list(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState, playing: bool) {
    let mut pick: Option<SaveSource> = None;
    let item = |u: &mut Ui, on: bool, text: RichText, tip: &str| {
        u.add(egui::Button::selectable(on, text))
            .on_hover_text(tip)
            .clicked()
    };
    egui::ScrollArea::vertical()
        .id_salt("saves_list")
        .auto_shrink([false, false])
        .show(u, |u| {
            if playing {
                u.label(RichText::new("Running game").strong());
                let sel = &ui.saves.selected;
                if item(
                    u,
                    sel.as_ref() == Some(&SaveSource::Working),
                    RichText::new(format!("{}  Working save", icons::PLAY)),
                    "What scripts have set with save.* — written to a slot by save.commit",
                ) {
                    pick = Some(SaveSource::Working);
                }
                if item(
                    u,
                    sel.as_ref() == Some(&SaveSource::LivePrefs),
                    RichText::new(format!("{}  Preferences", icons::PLAY)),
                    "The game's preferences as scripts see them (written by prefs.save)",
                ) {
                    pick = Some(SaveSource::LivePrefs);
                }
                u.add_space(6.0);
            }
            u.label(RichText::new("Stored").strong());
            if ui.saves.has_prefs
                && item(
                    u,
                    ui.saves.selected.as_ref() == Some(&SaveSource::Prefs),
                    RichText::new(format!("{}  Preferences", icons::GEAR)),
                    "The stored preferences (prefs.save)",
                )
            {
                pick = Some(SaveSource::Prefs);
            }
            let now = unix_now();
            for r in &ui.saves.slots {
                let on = ui.saves.selected.as_ref() == Some(&SaveSource::Slot(r.slot.clone()));
                let mut text = format!("{}  {}", icons::FLOPPY_DISK, r.slot);
                if let Some(t) = &r.title {
                    text.push_str(&format!("  ·  {t}"));
                }
                let tip = match &r.problem {
                    Some(p) => format!("Cannot be read: {p}"),
                    None => format!(
                        "{} keys · {} · saved {}",
                        r.keys,
                        super::texture_ui::bytes_label(r.size as u64),
                        age_label(r.saved_at, now)
                    ),
                };
                let color = if r.problem.is_some() {
                    PALETTE.warning
                } else {
                    PALETTE.text
                };
                if item(u, on, RichText::new(text).color(color), &tip) {
                    pick = Some(SaveSource::Slot(r.slot.clone()));
                }
                if r.saved_at > 0 {
                    u.label(
                        RichText::new(format!("      {}", age_label(r.saved_at, now)))
                            .small()
                            .color(PALETTE.text_faint),
                    );
                }
            }
            if ui.saves.slots.is_empty() {
                u.label(RichText::new("No save slots").color(PALETTE.text_faint));
            }
            u.add_space(8.0);
            let any = !ui.saves.slots.is_empty() || ui.saves.has_prefs;
            if any {
                let armed = ui.saves.confirm.as_deref() == Some("*");
                let label = if armed {
                    format!("{}  Click again to delete all", icons::TRASH)
                } else {
                    format!("{}  Delete all saves…", icons::TRASH)
                };
                if u.button(label)
                    .on_hover_text("Delete every save slot and the stored preferences of this store (a fresh start). A running game keeps what it has loaded.")
                    .clicked()
                {
                    if armed {
                        let r = core.clear_saves(&[StoreKind::Saves, StoreKind::Prefs]);
                        ui.report(r, |n| format!("Deleted {n} saved file(s)"));
                        ui.saves.confirm = None;
                        ui.saves.read_at = None;
                    } else {
                        ui.saves.confirm = Some("*".into());
                    }
                }
            }
        });
    if let Some(p) = pick {
        ui.saves.selected = Some(p);
        ui.saves.confirm = None;
    }
}

fn details(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    let Some(source) = ui.saves.selected.clone() else {
        u.label(RichText::new("Pick a save on the left.").color(PALETTE.text_faint));
        return;
    };
    let read = |store, slot: &str| match core.read_save_sized(store, slot) {
        Ok(Some((d, size))) => Ok(Some((d, Some(size)))),
        Ok(None) => Ok(None),
        Err(e) => Err(e.to_string()),
    };
    let (title, doc): (String, Result<Option<(SaveData, Option<usize>)>, String>) = match &source {
        SaveSource::Working => (
            "Working save (not committed)".into(),
            Ok(core
                .running_save(StoreKind::Saves)
                .map(|d| (d.clone(), None))),
        ),
        SaveSource::LivePrefs => (
            "Preferences (running game)".into(),
            Ok(core
                .running_save(StoreKind::Prefs)
                .map(|d| (d.clone(), None))),
        ),
        SaveSource::Prefs => (
            "Stored preferences".into(),
            read(StoreKind::Prefs, PREFS_SLOT),
        ),
        SaveSource::Slot(s) => (format!("Slot \"{s}\""), read(StoreKind::Saves, s)),
    };
    let (data, size) = match doc {
        Ok(Some(d)) => d,
        Ok(None) => {
            u.label(RichText::new("This save no longer exists.").color(PALETTE.text_faint));
            return;
        }
        Err(e) => {
            u.label(
                RichText::new(format!("{}  Cannot read this save: {e}", icons::WARNING))
                    .color(PALETTE.warning),
            );
            delete_button(u, core, ui, &source);
            return;
        }
    };
    u.horizontal_wrapped(|u| {
        u.label(RichText::new(title).strong());
        delete_button(u, core, ui, &source);
    });
    let mut facts = vec![format!(
        "{} key{}",
        data.len(),
        if data.len() == 1 { "" } else { "s" }
    )];
    if let Some(size) = size {
        facts.push(super::texture_ui::bytes_label(size as u64));
    }
    if data.saved_at() > 0 {
        facts.push(format!("saved {}", age_label(data.saved_at(), unix_now())));
    }
    facts.push(format!("schema version {}", data.schema_version()));
    u.label(
        RichText::new(facts.join(" · "))
            .small()
            .color(PALETTE.text_faint),
    );
    let meta: Vec<(&str, &str)> = data.meta_entries().collect();
    if !meta.is_empty() {
        egui::CollapsingHeader::new(format!("Metadata ({})", meta.len()))
            .id_salt("saves_meta")
            .default_open(true)
            .show(u, |u| {
                egui::Grid::new("saves_meta_grid")
                    .num_columns(2)
                    .striped(true)
                    .show(u, |u| {
                        for (k, v) in &meta {
                            u.label(RichText::new(*k).monospace());
                            u.label(*v);
                            u.end_row();
                        }
                    });
            });
    }
    widgets::search_field(u, &mut ui.saves.filter, "Filter keys");
    let filter = ui.saves.filter.clone();
    egui::ScrollArea::both()
        .id_salt("saves_values")
        .auto_shrink([false, false])
        .show(u, |u| {
            let mut shown = 0;
            for (k, v) in data.iter() {
                if key_matches(k, v, &filter) {
                    value_row(u, k, v, k);
                    shown += 1;
                }
            }
            if shown == 0 {
                u.label(
                    RichText::new(if data.is_empty() {
                        "Empty."
                    } else {
                        "No key matches."
                    })
                    .color(PALETTE.text_faint),
                );
            }
        });
}

/// One key: scalars on one line, lists and maps as collapsible trees.
fn value_row(u: &mut Ui, key: &str, v: &SaveValue, path: &str) {
    let ty = RichText::new(v.type_name())
        .small()
        .color(PALETTE.text_faint);
    match v {
        SaveValue::List(items) => {
            egui::CollapsingHeader::new(
                RichText::new(format!("{key}  ·  {}", value_text(v))).monospace(),
            )
            .id_salt(("save_value", path))
            .show(u, |u| {
                for (i, item) in items.iter().enumerate() {
                    value_row(u, &format!("[{i}]"), item, &format!("{path}[{i}]"));
                }
            });
        }
        SaveValue::Map(entries) => {
            egui::CollapsingHeader::new(
                RichText::new(format!("{key}  ·  {}", value_text(v))).monospace(),
            )
            .id_salt(("save_value", path))
            .show(u, |u| {
                for (k, item) in entries {
                    value_row(u, k, item, &format!("{path}.{k}"));
                }
            });
        }
        _ => {
            u.horizontal(|u| {
                u.label(RichText::new(key).monospace());
                u.label(ty);
                let text = value_text(v);
                u.add(
                    egui::Label::new(RichText::new(&text).monospace().color(PALETTE.text))
                        .truncate(),
                )
                .on_hover_text(&text);
            });
        }
    }
}

fn delete_button(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState, source: &SaveSource) {
    let (store, slot) = match source {
        SaveSource::Slot(s) => (StoreKind::Saves, s.clone()),
        SaveSource::Prefs => (StoreKind::Prefs, PREFS_SLOT.to_string()),
        SaveSource::Working | SaveSource::LivePrefs => return,
    };
    let key = format!("{}:{slot}", store.name());
    let armed = ui.saves.confirm.as_deref() == Some(key.as_str());
    let label = if armed {
        format!("{}  Click again to delete", icons::TRASH)
    } else {
        format!("{}  Delete", icons::TRASH)
    };
    if u.button(label)
        .on_hover_text("Delete this save from the store (and its backup)")
        .clicked()
    {
        if armed {
            let r = core.delete_save(store, &slot);
            ui.report(r, |_| format!("Deleted save \"{slot}\""));
            ui.saves.confirm = None;
            ui.saves.selected = None;
            ui.saves.read_at = None;
        } else {
            ui.saves.confirm = Some(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::harness::Harness;

    #[test]
    fn ages_read_like_a_load_screen() {
        assert_eq!(age_label(0, 100), "time unknown");
        assert_eq!(age_label(90, 100), "10 s ago");
        assert_eq!(age_label(100, 400), "5 min ago");
        assert_eq!(age_label(1, 7202), "2 h ago");
        assert_eq!(age_label(1, 86_401), "1 day ago");
        assert_eq!(age_label(1, 3 * 86_400 + 1), "3 days ago");
        assert_eq!(age_label(500, 100), "0 s ago", "clock went back");
    }

    #[test]
    fn values_print_in_one_line() {
        assert_eq!(value_text(&SaveValue::Int(3)), "3");
        assert_eq!(value_text(&SaveValue::Float(1.0)), "1.0");
        assert_eq!(value_text(&SaveValue::Str("a\"b".into())), "\"a\\\"b\"");
        assert_eq!(value_text(&SaveValue::Vec3([1.0, 2.5, 0.0])), "(1, 2.5, 0)");
        assert_eq!(
            value_text(&SaveValue::List(vec![SaveValue::Int(1)])),
            "1 item"
        );
        let long = "x".repeat(300);
        assert!(value_text(&SaveValue::Str(long)).ends_with('…'));
        assert!(key_matches("coins", &SaveValue::Int(1), "COI"));
        assert!(key_matches("name", &SaveValue::Str("Lena".into()), "len"));
        assert!(!key_matches("coins", &SaveValue::Int(1), "hp"));
    }

    #[test]
    fn the_saves_inspector_is_in_the_menus_and_the_palette() {
        let mut h = Harness::new();
        let ctx = h.ctx.clone();
        // Reachable by the words people from other engines use.
        for q in ["save inspector", "playerprefs", "save games"] {
            assert!(
                Command::ShowSaves.keywords().iter().any(|a| a.contains(q))
                    || Command::ShowSaves.label().to_lowercase().contains(q),
                "{q}"
            );
        }
        let mut data = SaveData::new();
        data.set("coins", SaveValue::Int(12)).unwrap();
        data.set_meta("name", "Forest").unwrap();
        h.core.write_save(StoreKind::Saves, "slot1", &data).unwrap();
        crate::gui::commands::run(Command::ShowSaves, &ctx, &mut h.core, &mut h.ui);
        h.idle();
        h.idle();
        assert!(h.ui.has_tab(&Tab::Saves));
        assert_eq!(h.ui.saves.slots.len(), 1);
        assert_eq!(h.ui.saves.slots[0].keys, 1);
        assert_eq!(h.ui.saves.slots[0].title.as_deref(), Some("Forest"));
        assert_eq!(
            h.ui.saves.selected,
            Some(SaveSource::Slot("slot1".into())),
            "the newest slot is shown"
        );
        // Deleting takes two clicks; the list follows.
        h.core.delete_save(StoreKind::Saves, "slot1").unwrap();
        h.ui.saves.read_at = None;
        h.idle();
        assert!(h.ui.saves.slots.is_empty());
        assert_eq!(h.ui.saves.selected, None);
    }

    #[test]
    fn the_running_games_working_save_is_listed_while_playing() {
        let mut h = Harness::new();
        h.core.start_play().unwrap();
        let mut state = SavesUi::default();
        read_slots(&h.core, &mut state);
        assert_eq!(state.selected, Some(SaveSource::Working));
        assert!(h.core.running_save(StoreKind::Saves).is_some());
        h.core.stop_play();
        read_slots(&h.core, &mut state);
        assert_eq!(state.selected, None, "nothing left to show");
        assert!(h.core.running_save(StoreKind::Saves).is_none());
    }
}
