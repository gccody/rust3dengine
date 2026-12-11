//! What the command palette (Ctrl+K) offers: commands, every project asset,
//! the entities of the active world and "Add Component" for the selection.
//!
//! A query whose words start words of a command's label ("snap", "tog
//! grid") or of one of its other names ([`Command::keywords`]: "fps"
//! finds the statistics overlay, "outliner" the hierarchy) is taken as
//! asking for that command: such commands rank above assets and entities
//! that only match letter by letter.
//!
//! Building the list is separate from drawing it so the ranking and the
//! actions are unit tested; [`super::dialogs::palette`] only draws rows and
//! handles the keyboard.

use ember_runtime::core::{ComponentKind, EntityId};

use super::assets::{AssetKind, kind_of, kind_style};
use super::commands::{self, Command, fuzzy_score};
use super::inspector::{add_component_to, component_info, hidden_kind};
use super::state::UiState;
use crate::core::EditorCore;

/// Most rows the palette shows.
pub const MAX_ENTRIES: usize = 40;

/// Score added to a command whose label the query names word by word
/// (more than any letter-by-letter match of a short query scores).
const COMMAND_WORD_BONUS: i32 = 200;

/// Does every word of `query` start a word of `label` (case-insensitive)?
/// "snap" names "Toggle Snapping", "tog snap" too; "sn" names nothing that
/// "snap" would not. An empty query names nothing.
pub fn names_words_of(query: &str, label: &str) -> bool {
    let label = label.to_lowercase();
    let words: Vec<&str> = label
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let query = query.to_lowercase();
    let mut any = false;
    for q in query.split_whitespace() {
        any = true;
        if !words.iter().any(|w| w.starts_with(q)) {
            return false;
        }
    }
    any
}

/// What choosing a palette row does.
#[derive(Clone, Debug, PartialEq)]
pub enum PaletteAction {
    /// Run an editor command.
    Command(Command),
    /// Open a script, scene or prefab.
    OpenAsset(String),
    /// Show any other asset in the Assets panel.
    RevealAsset(String),
    /// Select and frame an entity.
    SelectEntity(EntityId),
    /// Add a component to every selected entity that lacks it.
    AddComponent(ComponentKind),
}

/// One palette row.
#[derive(Clone, Debug, PartialEq)]
pub struct PaletteEntry {
    /// Ranking score (higher first).
    pub score: i32,
    /// Row text (with icon).
    pub label: String,
    /// Dim text on the right (shortcut, action).
    pub hint: String,
    /// What choosing the row does.
    pub action: PaletteAction,
}

/// The rows for `query`, best first (at most [`MAX_ENTRIES`]). Commands are
/// listed for an empty query; assets, entities and components only once
/// something is typed.
pub fn entries(
    ctx: &egui::Context,
    core: &EditorCore,
    ui: &UiState,
    query: &str,
) -> Vec<PaletteEntry> {
    let mut out: Vec<PaletteEntry> = Vec::new();
    for &c in Command::ALL {
        let by_label = fuzzy_score(query, c.label()).map(|s| {
            if names_words_of(query, c.label()) {
                s + COMMAND_WORD_BONUS
            } else {
                s
            }
        });
        // Another name for it ("fps" for the statistics overlay):
        // ranked like a word match of the label, a little below one.
        let keyword = c
            .keywords()
            .iter()
            .find(|k| names_words_of(query, k))
            .copied();
        let by_keyword =
            keyword.and_then(|k| fuzzy_score(query, k).map(|s| s + COMMAND_WORD_BONUS - 10));
        let Some(s) = by_label.max(by_keyword) else {
            continue;
        };
        let shortcut = c.shortcut_text(ctx);
        // Say why a keyword match is listed.
        let hint = match keyword {
            Some(k) if by_keyword > by_label => {
                if shortcut.is_empty() {
                    format!("\"{k}\"")
                } else {
                    format!("\"{k}\"  {shortcut}")
                }
            }
            _ => shortcut,
        };
        out.push(PaletteEntry {
            score: s + 5,
            label: format!("{}  {}", c.icon(), c.label()),
            hint,
            action: PaletteAction::Command(c),
        });
    }
    if !query.trim().is_empty() {
        for f in &ui.assets.files {
            let Some(s) = fuzzy_score(query, f) else {
                continue;
            };
            let kind = kind_of(f);
            let (icon, _, _) = kind_style(kind);
            let (hint, action) = match kind {
                AssetKind::Script | AssetKind::Scene | AssetKind::Prefab => {
                    ("open", PaletteAction::OpenAsset(f.clone()))
                }
                _ => ("show in Assets", PaletteAction::RevealAsset(f.clone())),
            };
            out.push(PaletteEntry {
                score: s,
                label: format!("{icon}  {f}"),
                hint: hint.into(),
                action,
            });
        }
        let w = core.active_world();
        for e in w.entities() {
            let name = w.name(e);
            if let Some(s) = fuzzy_score(query, &name) {
                out.push(PaletteEntry {
                    score: s - 2,
                    label: format!("{}  {name}", super::hierarchy::entity_icon(w, e)),
                    hint: format!("#{}", e.0),
                    action: PaletteAction::SelectEntity(e),
                });
            }
        }
        let selection: Vec<EntityId> = core
            .selection
            .ids()
            .iter()
            .copied()
            .filter(|&id| w.contains(id))
            .collect();
        if !selection.is_empty() {
            for &k in ComponentKind::ALL {
                if hidden_kind(k) || selection.iter().all(|&id| w.has_component(id, k)) {
                    continue;
                }
                let info = component_info(k);
                let label = format!("Add Component: {}", info.title);
                // "add rigid", "rigid body" and "rigidbody" all find it.
                let s = fuzzy_score(query, &label)
                    .or_else(|| fuzzy_score(query, &info.title).map(|s| s - 3));
                if let Some(s) = s {
                    let hint = match selection.len() {
                        1 => w.name(selection[0]),
                        n => format!("{n} entities"),
                    };
                    out.push(PaletteEntry {
                        score: s,
                        label: format!("{}  {label}", info.icon),
                        hint,
                        action: PaletteAction::AddComponent(k),
                    });
                }
            }
        }
    }
    // Stable: equal scores keep the order above (commands, assets, ...).
    out.sort_by_key(|e| std::cmp::Reverse(e.score));
    out.truncate(MAX_ENTRIES);
    out
}

/// Performs a palette row's action.
pub fn run(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState, action: PaletteAction) {
    match action {
        PaletteAction::Command(c) => {
            if c != Command::Palette {
                commands::run(c, ctx, core, ui);
            }
        }
        PaletteAction::OpenAsset(f) => super::assets::open_asset(core, ui, &f),
        PaletteAction::RevealAsset(f) => super::assets::reveal(ui, &f),
        PaletteAction::SelectEntity(e) => {
            core.selection.set(Some(e));
            super::hierarchy::reveal(core.active_world(), ui, e);
            ui.actions.push(super::state::Action::FrameSelection);
        }
        PaletteAction::AddComponent(k) => {
            let targets: Vec<EntityId> = core.selection.ids().to_vec();
            add_component_to(core, ui, &targets, k);
            ui.focus_tab(super::state::Tab::Inspector);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, EditorCore, UiState) {
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        ui.assets.files = vec![
            "scripts/player.spk".into(),
            "audio/jump.wav".into(),
            "textures/brick.png".into(),
        ];
        (dir, core, ui)
    }

    #[test]
    fn finds_every_kind_of_asset() {
        let (_d, core, ui) = setup();
        let ctx = crate::gui::ran_context();
        let e = entries(&ctx, &core, &ui, "jump");
        assert_eq!(
            e.first().map(|e| &e.action),
            Some(&PaletteAction::RevealAsset("audio/jump.wav".into()))
        );
        let e = entries(&ctx, &core, &ui, "player");
        assert!(
            e.iter()
                .any(|e| e.action == PaletteAction::OpenAsset("scripts/player.spk".into()))
        );
        let e = entries(&ctx, &core, &ui, "brick");
        assert!(
            e.iter()
                .any(|e| e.action == PaletteAction::RevealAsset("textures/brick.png".into()))
        );
        // Nothing but commands for an empty query.
        assert!(
            entries(&ctx, &core, &ui, "")
                .iter()
                .all(|e| matches!(e.action, PaletteAction::Command(_)))
        );
    }

    #[test]
    fn command_like_queries_list_commands_first() {
        let (_d, core, mut ui) = setup();
        // Paths that contain s-n-a-p letter by letter at word starts.
        ui.assets.files = vec![
            "scripts/nav_probe.spk".into(),
            "scripts/nav_patrol.spk".into(),
            "scripts/snapshot.spk".into(),
        ];
        let ctx = crate::gui::ran_context();
        let e = entries(&ctx, &core, &ui, "snap");
        let first_asset = e
            .iter()
            .position(|e| !matches!(e.action, PaletteAction::Command(_)))
            .unwrap();
        let snaps: Vec<usize> = e
            .iter()
            .enumerate()
            .filter(|(_, e)| e.label.contains("Snap"))
            .map(|(i, _)| i)
            .collect();
        assert!(snaps.len() >= 3, "{e:?}");
        assert!(snaps.iter().all(|&i| i < first_asset), "{e:?}");
        // Assets still come first when the query names no command.
        let e = entries(&ctx, &core, &ui, "navpro");
        assert_eq!(
            e.first().map(|e| &e.action),
            Some(&PaletteAction::OpenAsset("scripts/nav_probe.spk".into()))
        );
        assert!(names_words_of("tog snap", "Toggle Snapping"));
        assert!(!names_words_of("napping", "Toggle Snapping"));
        assert!(!names_words_of("  ", "Toggle Snapping"));
    }

    #[test]
    fn other_engines_words_find_the_command_and_not_unrelated_files() {
        let (_d, core, mut ui) = setup();
        // The round-1 project's files: "perf" used to list them all.
        ui.assets.files = vec![
            "scripts/camera_follow.spk".into(),
            "prefabs/crate.prefab.ron".into(),
            "prefabs/ui_probe.prefab.ron".into(),
            "prefabs/crate_pair.prefab.ron".into(),
            "prefabs/platedoor.prefab.ron".into(),
        ];
        let ctx = crate::gui::ran_context();
        for q in ["perf", "fps"] {
            let e = entries(&ctx, &core, &ui, q);
            assert_eq!(
                e.first().map(|e| &e.action),
                Some(&PaletteAction::Command(Command::ToggleStats)),
                "{q}: {e:?}"
            );
            assert!(
                e.iter()
                    .all(|e| matches!(e.action, PaletteAction::Command(_))),
                "{q} lists no unrelated files: {e:?}"
            );
        }
        let e = entries(&ctx, &core, &ui, "perf");
        assert!(e[0].hint.contains("perf"), "says why: {:?}", e[0].hint);
        for q in ["profil", "profiler", "unity profiler", "godot profiler"] {
            let e = entries(&ctx, &core, &ui, q);
            assert_eq!(
                e.first().map(|e| &e.action),
                Some(&PaletteAction::Command(Command::ShowProfiler)),
                "{q}: {e:?}"
            );
        }
        let first = |q: &str| {
            entries(&ctx, &core, &ui, q)
                .first()
                .map(|e| e.action.clone())
        };
        assert_eq!(
            first("outliner"),
            Some(PaletteAction::Command(Command::ShowHierarchy))
        );
        assert_eq!(
            first("build"),
            Some(PaletteAction::Command(Command::Export))
        );
        assert_eq!(
            first("keybind"),
            Some(PaletteAction::Command(Command::Shortcuts))
        );
        // Files still match by substring and by word starts.
        assert_eq!(
            first("follow"),
            Some(PaletteAction::OpenAsset("scripts/camera_follow.spk".into()))
        );
        assert_eq!(
            first("cpair"),
            Some(PaletteAction::OpenAsset(
                "prefabs/crate_pair.prefab.ron".into()
            ))
        );
    }

    #[test]
    fn components_are_offered_for_the_selection_and_added() {
        let (_d, mut core, mut ui) = setup();
        let ctx = egui::Context::default();
        // No selection: no components.
        assert!(
            !entries(&ctx, &core, &ui, "rigid body")
                .iter()
                .any(|e| matches!(e.action, PaletteAction::AddComponent(_)))
        );
        let a = core.create_entity("A", None, None).unwrap();
        let b = core.create_entity("B", None, None).unwrap();
        core.selection.set_many(vec![a, b]);
        let e = entries(&ctx, &core, &ui, "rigid body");
        let add = e
            .iter()
            .find(|e| matches!(e.action, PaletteAction::AddComponent(_)))
            .expect("rigid body offered");
        assert!(
            add.label.contains("Add Component: Rigid Body"),
            "{}",
            add.label
        );
        assert_eq!(add.hint, "2 entities");
        run(&ctx, &mut core, &mut ui, add.action.clone());
        let kind = ComponentKind::from_name("rigid_body").unwrap();
        assert!(core.active_world().has_component(a, kind));
        assert!(core.active_world().has_component(b, kind));
        // One undo step for both.
        core.undo().unwrap();
        assert!(!core.active_world().has_component(a, kind));
        assert!(!core.active_world().has_component(b, kind));
        core.redo().unwrap();
        // Present everywhere: no longer offered.
        assert!(
            !entries(&ctx, &core, &ui, "rigid body")
                .iter()
                .any(|e| e.action == PaletteAction::AddComponent(kind))
        );
        // Internal components are never offered.
        assert!(
            !entries(&ctx, &core, &ui, "prefab instance")
                .iter()
                .any(|e| matches!(e.action, PaletteAction::AddComponent(k) if hidden_kind(k)))
        );
    }

    #[test]
    fn entities_are_found_and_selected() {
        let (_d, mut core, mut ui) = setup();
        let ctx = egui::Context::default();
        let id = core.create_entity("Treasure Chest", None, None).unwrap();
        let e = entries(&ctx, &core, &ui, "treasure");
        let row = e
            .iter()
            .find(|e| e.action == PaletteAction::SelectEntity(id))
            .unwrap();
        run(&ctx, &mut core, &mut ui, row.action.clone());
        assert_eq!(core.selection.primary(), Some(id));
    }
}
