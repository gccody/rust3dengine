//! What the command palette (Ctrl+K) offers: commands, every project asset,
//! the entities of the active world and "Add Component" for the selection.
//!
//! A query whose words start words of a command's label ("snap", "tog
//! grid") or of one of its other names ([`Command::keywords`]: "fps"
//! finds the statistics overlay, "outliner" the hierarchy) is taken as
//! asking for that command: such commands rank above assets and entities
//! that only match letter by letter.
//!
//! Questions work too: "how do i make a coin" or just "coin" lists the
//! Create menu items it names (Create › Gameplay › Coin creates one) and
//! the documentation sections whose headings it names (opened at that
//! heading), as Unity's and Godot's search do, so users who do not know
//! where a thing lives find it by asking. Filler words ("how", "do", "i",
//! "make", "a") are dropped for those matches.
//!
//! Settings rows are offered too ([`super::settings_search`]): "gravity"
//! lists Scene Settings › Physics › Gravity, "vsync" Project Settings ›
//! Window › Vsync, "fly speed" the Preferences row; choosing one opens the
//! panel or dialog at that row and flashes it, as Unity's and Godot's
//! settings searches do.
//!
//! Building the list is separate from drawing it so the ranking and the
//! actions are unit tested; [`super::dialogs::palette`] only draws rows and
//! handles the keyboard.

use ember_runtime::core::{ComponentKind, EntityId};

use super::assets::{AssetKind, kind_of, kind_style};
use super::commands::{self, Command, fuzzy_score};
use super::inspector::{add_component_to, component_info, hidden_kind};
use super::settings_search::{self, SettingsPlace};
use super::state::UiState;
use crate::core::EditorCore;

/// Most rows the palette shows.
pub const MAX_ENTRIES: usize = 40;

/// Score added to a command whose label the query names word by word
/// (more than any letter-by-letter match of a short query scores).
const COMMAND_WORD_BONUS: i32 = 200;

/// Score added to a Create menu item the query names (a little below a
/// command, so "export" still means the command).
const CREATE_WORD_BONUS: i32 = COMMAND_WORD_BONUS - 5;

/// Score added to a documentation section whose heading a question
/// ("how do i make a coin") names: a question asks for explanations.
const DOC_QUESTION_BONUS: i32 = COMMAND_WORD_BONUS - 20;

/// Score added to a documentation section whose heading a plain word
/// names: below the project's own files and objects of that name.
const DOC_WORD_BONUS: i32 = -10;

/// Score added to a settings row the query names: just below a command
/// or a Create item of that name, above files and objects.
const SETTING_WORD_BONUS: i32 = COMMAND_WORD_BONUS - 8;

/// Score added to a settings row whose explanation (not its label) names
/// the query: listed, but below the project's own things.
const SETTING_TIP_BONUS: i32 = DOC_WORD_BONUS - 5;

/// Most settings rows listed for one query.
const MAX_SETTING_ROWS: usize = 10;

/// Most documentation sections listed for one query.
const MAX_DOC_ROWS: usize = 8;

/// Words a question is made of rather than what it asks about: dropped
/// when matching Create items and documentation headings.
const FILLER: &[&str] = &[
    "a", "an", "the", "how", "do", "does", "did", "i", "you", "we", "can", "could", "should", "to",
    "make", "create", "add", "new", "what", "is", "are", "where", "my", "me", "in", "into", "of",
    "for", "with", "on", "some", "put", "place", "get", "want", "need", "please", "help", "?",
];

/// The words of `query` that say what it is about (see [`FILLER`]),
/// joined by spaces; empty when it is all filler.
pub fn content_words(query: &str) -> String {
    query
        .split(|c: char| c.is_whitespace() || c == '?' || c == ',')
        .map(str::trim)
        .filter(|w| !w.is_empty() && !FILLER.contains(&w.to_lowercase().as_str()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// How much of `label` the query's words cover, 0–30: "export" names half
/// of "Export Game…" and a third of "Export Profiler Trace", so the
/// former ranks first (the letter-by-letter score alone preferred the
/// latter, whose "Trace" starts a word for the final "t").
fn coverage(query: &str, label: &str) -> i32 {
    let words = label
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .count()
        .max(1);
    let asked = query.split_whitespace().count().min(words);
    (30 * asked / words) as i32
}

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
    /// Create a Create menu preset (its label in [`commands::PRESETS`]).
    Create(&'static str),
    /// Run an editor plugin's menu item, command or tool.
    Plugin {
        /// Plugin file.
        path: String,
        /// Function to run.
        function: String,
    },
    /// Open a settings panel or dialog at a row.
    Setting {
        /// Where the row is.
        place: SettingsPlace,
        /// The row's label (`None`: the section itself).
        label: Option<String>,
    },
    /// Open a documentation page at a heading.
    OpenDoc {
        /// Page under `docs/`.
        page: String,
        /// The heading's text.
        heading: String,
    },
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
                s + COMMAND_WORD_BONUS + coverage(query, c.label())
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
    out.extend(super::plugins_ui::palette_rows(core, query));
    let asked = content_words(query);
    if !asked.is_empty() {
        create_entries(&asked, &mut out);
        setting_entries(&asked, &mut out);
        let question = asked.split_whitespace().count() < query.split_whitespace().count();
        doc_entries(&asked, question, &mut out);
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

/// The Create menu items `asked` names: "coin" finds Create › Gameplay ›
/// Coin, "light" every light.
fn create_entries(asked: &str, out: &mut Vec<PaletteEntry>) {
    for (group, _, items) in commands::PRESETS {
        for &(name, icon) in *items {
            let words = format!("{group} {name}");
            if !names_words_of(asked, &words) {
                continue;
            }
            let Some(s) = fuzzy_score(asked, name).or_else(|| fuzzy_score(asked, &words)) else {
                continue;
            };
            let path = if group.is_empty() {
                format!("Create › {name}")
            } else {
                format!("Create › {group} › {name}")
            };
            out.push(PaletteEntry {
                score: s + CREATE_WORD_BONUS + coverage(asked, name),
                label: format!("{icon}  {path}"),
                hint: "create".into(),
                action: PaletteAction::Create(name),
            });
        }
    }
}

/// The settings rows and Scene Settings sections `asked` names: "gravity",
/// "fog density", "vsync", "fly speed".
fn setting_entries(asked: &str, out: &mut Vec<PaletteEntry>) {
    // "Rotate step (°)", "Sky & Ambient Light": punctuation is not a word.
    let q = asked
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if q.is_empty() {
        return;
    }
    let mut rows: Vec<PaletteEntry> = Vec::new();
    for s in super::scene_settings::sections::SECTIONS {
        let place = SettingsPlace::Scene(s.id);
        let by_title = names_words_of(&q, s.title).then(|| {
            fuzzy_score(&q, s.title).unwrap_or(0).min(100)
                + SETTING_WORD_BONUS
                + 5
                + word_fit(&q, s.title)
        });
        let by_keyword = names_words_of(&q, s.keywords)
            .then(|| fuzzy_score(&q, s.keywords))
            .flatten()
            .map(|v| v.min(100) + SETTING_WORD_BONUS - 30);
        if let Some(score) = by_title.max(by_keyword) {
            rows.push(PaletteEntry {
                score,
                label: format!("{}  {}", s.icon, place.path()),
                hint: "settings".into(),
                action: PaletteAction::Setting { place, label: None },
            });
        }
    }
    let mut by_tip: Vec<PaletteEntry> = Vec::new();
    for r in settings_search::index() {
        let label = r.label.trim_end_matches(':');
        let words = format!("{} {label}", r.place.group());
        let entry = |score: i32| PaletteEntry {
            score,
            label: format!("{}  {} › {label}", place_icon(r.place), r.place.path()),
            hint: "setting".into(),
            action: PaletteAction::Setting {
                place: r.place,
                label: Some(r.label.clone()),
            },
        };
        if names_words_of(&q, &words) {
            let fuzzy = fuzzy_score(&q, label)
                .or_else(|| fuzzy_score(&q, &words))
                .unwrap_or(0)
                .min(100);
            let fit = word_fit(&q, label);
            // Only the section's name: below the section's own row.
            let section_only = if fit <= 0 { -40 } else { 0 };
            rows.push(entry(fuzzy + SETTING_WORD_BONUS - 3 + fit + section_only));
        } else if names_words_of(&q, &r.tip)
            && let Some(v) = fuzzy_score(&q, &r.tip)
        {
            by_tip.push(entry(v.min(60) + SETTING_TIP_BONUS));
        }
    }
    by_tip.sort_by_key(|e| std::cmp::Reverse(e.score));
    by_tip.truncate(3);
    rows.extend(by_tip);
    rows.sort_by_key(|e| std::cmp::Reverse(e.score));
    rows.truncate(MAX_SETTING_ROWS);
    out.extend(rows);
}

/// How well the query's words fit `label`'s words: 25 for each query word
/// that starts one of them, 8 off for each of the label's words no query
/// word names ("sky" fits "Sky" better than "Sky intensity").
fn word_fit(q: &str, label: &str) -> i32 {
    let hits = q
        .split_whitespace()
        .filter(|w| names_words_of(w, label))
        .count() as i32;
    let missed = label
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .filter(|w| !q.split_whitespace().any(|x| names_words_of(x, w)))
        .count() as i32;
    25 * hits - 8 * missed
}

/// The icon of a settings place's rows.
fn place_icon(place: SettingsPlace) -> &'static str {
    match place {
        SettingsPlace::Scene(id) => super::scene_settings::sections::SECTIONS
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.icon)
            .unwrap_or(super::icons::GLOBE_HEMISPHERE_WEST),
        SettingsPlace::Project(_) | SettingsPlace::Preferences => super::icons::GEAR,
    }
}

/// A documentation section: page, page title, heading.
#[derive(Clone, Debug)]
struct DocSection {
    page: &'static str,
    title: String,
    heading: String,
}

/// The sections of the Help menu's pages, read once.
fn doc_sections() -> &'static [DocSection] {
    static SECTIONS: std::sync::OnceLock<Vec<DocSection>> = std::sync::OnceLock::new();
    SECTIONS.get_or_init(|| {
        let mut out = Vec::new();
        for &(title, page) in super::doc_viewer::HELP_PAGES {
            let Ok((text, _)) = super::doc_viewer::load(page) else {
                continue;
            };
            for block in super::doc_viewer::parse(&text) {
                if let super::doc_viewer::Block::Heading(level, heading) = block
                    && level >= 2
                {
                    out.push(DocSection {
                        page,
                        title: title.to_string(),
                        heading,
                    });
                }
            }
        }
        out
    })
}

/// A heading as shown in a row: without its section number ("6. Add
/// coins to collect" → "Add coins to collect").
fn plain_heading(heading: &str) -> &str {
    let t = heading.trim();
    match t.split_once(". ") {
        Some((n, rest)) if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit() || c == '.') => {
            rest
        }
        _ => t,
    }
}

/// The documentation sections whose headings `asked` names (ranked high
/// when the query was a `question`).
fn doc_entries(asked: &str, question: bool, out: &mut Vec<PaletteEntry>) {
    let bonus = if question {
        DOC_QUESTION_BONUS
    } else {
        DOC_WORD_BONUS
    };
    let mut rows: Vec<PaletteEntry> = doc_sections()
        .iter()
        .filter_map(|d| {
            let heading = plain_heading(&d.heading);
            if !names_words_of(asked, heading) {
                return None;
            }
            let s = fuzzy_score(asked, heading)?;
            Some(PaletteEntry {
                score: s + bonus + coverage(asked, heading),
                label: format!("{}  {} › {heading}", super::icons::BOOK_OPEN, d.title),
                hint: "docs".into(),
                action: PaletteAction::OpenDoc {
                    page: d.page.to_string(),
                    heading: d.heading.clone(),
                },
            })
        })
        .collect();
    rows.sort_by_key(|e| std::cmp::Reverse(e.score));
    rows.truncate(MAX_DOC_ROWS);
    out.extend(rows);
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
        PaletteAction::Create(name) => {
            commands::create_preset_at(core, ui, name, None, None);
        }
        PaletteAction::Plugin { path, function } => {
            super::plugins_ui::run_action(core, ui, &path, &function);
        }
        PaletteAction::Setting { place, label } => {
            settings_search::open(ctx, core, ui, place, label.as_deref());
        }
        PaletteAction::OpenDoc { page, heading } => {
            super::doc_viewer::open(ui, &page);
            if let Some(v) = &mut ui.doc_viewer
                && v.page == page
            {
                v.scroll_to = v.find_anchor(&heading);
                v.reset_scroll = false;
            }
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
            "audio/whoosh.wav".into(),
            "textures/brick.png".into(),
        ];
        (dir, core, ui)
    }

    #[test]
    fn finds_every_kind_of_asset() {
        let (_d, core, ui) = setup();
        let ctx = crate::gui::ran_context();
        // (A name the Create menu also has, "jump", lists Create › Gameplay
        // › Jump Pad first: see `questions_find_create_items_and_documentation`.)
        let e = entries(&ctx, &core, &ui, "whoosh");
        assert_eq!(
            e.first().map(|e| &e.action),
            Some(&PaletteAction::RevealAsset("audio/whoosh.wav".into()))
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
    fn export_means_the_game_first() {
        let (_d, core, ui) = setup();
        let ctx = crate::gui::ran_context();
        let e = entries(&ctx, &core, &ui, "export");
        assert_eq!(
            e.first().map(|e| &e.action),
            Some(&PaletteAction::Command(Command::Export)),
            "{e:?}"
        );
        let profiler = e
            .iter()
            .position(|e| e.action == PaletteAction::Command(Command::ProfilerExport))
            .expect("still listed");
        assert!(profiler > 0);
    }

    #[test]
    fn questions_find_create_items_and_documentation() {
        let (_d, mut core, mut ui) = setup();
        let ctx = crate::gui::ran_context();
        assert_eq!(content_words("How do I make a coin?"), "coin");
        assert_eq!(content_words("how do i"), "");
        let coin = |e: &[PaletteEntry]| {
            e.iter()
                .position(|e| e.action == PaletteAction::Create("Coin"))
        };
        for q in ["coin", "how do i make a coin", "create coin", "add a coin?"] {
            let e = entries(&ctx, &core, &ui, q);
            let at = coin(&e).unwrap_or_else(|| panic!("{q}: {e:?}"));
            assert_eq!(at, 0, "{q}: the Create item first: {e:?}");
            assert!(e[at].label.contains("Create › Gameplay › Coin"));
            let doc = e
                .iter()
                .find(|e| matches!(&e.action, PaletteAction::OpenDoc { .. }))
                .unwrap_or_else(|| panic!("{q}: a documentation section: {e:?}"));
            assert!(doc.label.contains("coins"), "{}", doc.label);
        }
        // Filler alone finds no Create items.
        let e = entries(&ctx, &core, &ui, "how do i");
        assert!(
            !e.iter()
                .any(|e| matches!(e.action, PaletteAction::Create(_)))
        );
        // Choosing the rows creates the coin and opens the doc there.
        let e = entries(&ctx, &core, &ui, "how do i make a coin");
        let before = core.active_world().entities().len();
        run(
            &ctx,
            &mut core,
            &mut ui,
            e[coin(&e).unwrap()].action.clone(),
        );
        assert!(core.active_world().entities().len() > before);
        let id = core.selection.primary().unwrap();
        assert_eq!(core.active_world().name(id), "Coin");
        let doc = e
            .iter()
            .find(|e| matches!(&e.action, PaletteAction::OpenDoc { .. }))
            .unwrap();
        run(&ctx, &mut core, &mut ui, doc.action.clone());
        let v = ui.doc_viewer.as_ref().expect("the doc is open");
        assert_eq!(v.page, "getting-started.md");
        let at = v.scroll_to.expect("scrolls to the section");
        assert!(
            matches!(&v.blocks[at], super::super::doc_viewer::Block::Heading(_, t) if t.contains("coins")),
            "{:?}",
            v.blocks[at]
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
