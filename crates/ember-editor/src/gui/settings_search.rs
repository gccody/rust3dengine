//! Every settings row, findable from the command palette.
//!
//! Settings live in three places: the Scene Settings panel (per scene), the
//! Project Settings dialog (per project) and the Preferences window (per
//! user). Someone who knows the word ("gravity", "vsync", "fly speed")
//! should not have to know which of the three holds it, nor which section:
//! Unity's Project Settings search, Godot's settings filter and Unreal's
//! Details search all answer the word directly. The palette does the same
//! here: it lists the matching rows ("Scene Settings › Physics › Gravity"),
//! and choosing one opens the place, opens the section and flashes the row.
//!
//! The index is not a hand-kept list that drifts from the panels: it is
//! collected by drawing every section, tab and the Preferences body once in
//! a throwaway egui context, with [`super::widgets::row_with_tip`] reporting
//! each label it draws ([`record`]). A row added to any of those panels is
//! therefore searchable without touching this file, and a test draws the
//! real panels in the GUI harness and checks that each of their rows is
//! found.
//!
//! The highlight is keyed by a *scope* the panels announce while drawing
//! ([`set_scope`]: `scene:<section>`, `project:<tab>`, `prefs`), so a
//! "Preset" row in the Physics section never lights up the "Preset" row of
//! another one. While a row is the palette's target its scope also shows
//! the Simple view's folded rows ([`reveals_advanced`]), so a jump never
//! lands on a row the beginner view hides.

use std::sync::OnceLock;

use egui::{Context, Id, Rect, Ui};
use ember_runtime::core::World;
use ember_runtime::core::scene::SceneSettings;

use super::project_settings_ui::SettingsTab;
use super::scene_settings::{self, sections};
use super::state::{Dialog, Tab, UiState};
use super::theme::PALETTE;
use crate::core::{EditorCore, ProjectSettings};

/// How long a row the palette jumped to stays lit (seconds).
pub const FLASH_SECONDS: f64 = 2.5;

/// How long after the jump the row is kept scrolled into view (seconds).
const SCROLL_SECONDS: f64 = 0.3;

/// Where a setting lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsPlace {
    /// A section of the Scene Settings panel (its id).
    Scene(&'static str),
    /// A tab of the Project Settings dialog.
    Project(SettingsTab),
    /// The Preferences window.
    Preferences,
}

impl SettingsPlace {
    /// The highlight scope the place's rows are drawn in.
    pub fn scope(self) -> String {
        match self {
            SettingsPlace::Scene(id) => format!("scene:{id}"),
            SettingsPlace::Project(tab) => format!("project:{}", tab.label()),
            SettingsPlace::Preferences => "prefs".into(),
        }
    }

    /// "Scene Settings › Physics", "Project Settings › Window",
    /// "Preferences".
    pub fn path(self) -> String {
        match self {
            SettingsPlace::Scene(id) => {
                let title = sections::SECTIONS
                    .iter()
                    .find(|s| s.id == id)
                    .map(|s| s.title)
                    .unwrap_or(id);
                format!("Scene Settings › {title}")
            }
            SettingsPlace::Project(tab) => format!("Project Settings › {}", tab.label()),
            SettingsPlace::Preferences => "Preferences".into(),
        }
    }

    /// The panel's own name: the section title, the tab, "Preferences".
    pub fn group(self) -> String {
        self.path()
            .rsplit(" › ")
            .next()
            .unwrap_or_default()
            .to_string()
    }
}

/// One row of a settings panel.
#[derive(Clone, Debug, PartialEq)]
pub struct SettingRow {
    /// Where it is.
    pub place: SettingsPlace,
    /// The row's label.
    pub label: String,
    /// Its hover explanation ("" without one).
    pub tip: String,
}

fn collect_id() -> Id {
    Id::unique("ember_settings_search_collect")
}

fn scope_id() -> Id {
    Id::unique("ember_settings_search_scope")
}

fn highlight_id() -> Id {
    Id::unique("ember_settings_search_highlight")
}

/// A row seen while collecting: the scope it was drawn in, its label and
/// its explanation ("" without one).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct DrawnRow {
    /// [`set_scope`] at the time (`None` outside the settings panels).
    pub scope: Option<String>,
    /// The label.
    pub label: String,
    /// The explanation.
    pub tip: String,
}

type Collection = Option<Vec<DrawnRow>>;

/// Called by every row as it is drawn: adds it to the collection while one
/// runs ([`collect_rows`]; a no-op otherwise).
pub fn record(ctx: &Context, label: &str, tip: Option<&str>) {
    ctx.data_mut(|d| {
        let scope = d.get_temp::<String>(scope_id());
        if let Some(rows) = d.get_temp_mut_or_default::<Collection>(collect_id()) {
            rows.push(DrawnRow {
                scope,
                label: label.to_string(),
                tip: tip.unwrap_or_default().to_string(),
            });
        }
    });
}

/// Runs `draw` and returns the rows it drew, in order, without repeats.
pub fn collect_rows(ctx: &Context, draw: impl FnOnce()) -> Vec<DrawnRow> {
    ctx.data_mut(|d| d.insert_temp::<Collection>(collect_id(), Some(Vec::new())));
    draw();
    let rows = ctx
        .data_mut(|d| d.remove_temp::<Collection>(collect_id()))
        .flatten()
        .unwrap_or_default();
    let mut seen = std::collections::BTreeSet::new();
    rows.into_iter()
        .filter(|r| !r.label.trim().is_empty() && seen.insert((r.scope.clone(), r.label.clone())))
        .collect()
}

/// Announces the scope the next rows are drawn in (`None` when leaving it).
pub fn set_scope(ctx: &Context, scope: Option<String>) {
    ctx.data_mut(|d| match scope {
        Some(s) => {
            d.insert_temp(scope_id(), s);
        }
        None => {
            d.remove_temp::<String>(scope_id());
        }
    });
}

/// The row the palette jumped to.
#[derive(Clone, Debug, PartialEq)]
struct Highlight {
    scope: String,
    label: String,
    /// When the row was first drawn (the flash starts then, not when the
    /// palette closed: a dialog may open a frame later).
    since: Option<f64>,
}

/// Marks `label` in `place` as the row to flash and scroll to.
pub fn highlight(ctx: &Context, place: SettingsPlace, label: &str) {
    ctx.data_mut(|d| {
        d.insert_temp(
            highlight_id(),
            Highlight {
                scope: place.scope(),
                label: label.to_string(),
                since: None,
            },
        )
    });
}

/// The row the palette last jumped to: (scope, label).
pub fn highlighted(ctx: &Context) -> Option<(String, String)> {
    ctx.data(|d| d.get_temp::<Highlight>(highlight_id()))
        .map(|h| (h.scope, h.label))
}

fn pending_section_id() -> Id {
    Id::unique("ember_settings_search_pending_section")
}

/// The Scene Settings section the palette just jumped to, once: the panel
/// unfolds the Simple view's "Advanced" group when it holds it.
pub fn take_pending_section(ctx: &Context) -> Option<&'static str> {
    ctx.data_mut(|d| d.remove_temp::<&'static str>(pending_section_id()))
}

/// Whether the rows being drawn are in the scope of the palette's target:
/// the Simple view then shows their folded rows too.
pub fn reveals_advanced(ctx: &Context) -> bool {
    let Some(scope) = ctx.data(|d| d.get_temp::<String>(scope_id())) else {
        return false;
    };
    highlighted(ctx).is_some_and(|(s, _)| s == scope)
}

/// A shape slot painted under a row, reserved before the row is drawn
/// when it may be the palette's target.
pub fn reserve(ui: &Ui, label: &str) -> Option<egui::layers::ShapeIdx> {
    let h = ctx_highlight(ui.ctx())?;
    let scope = ui.ctx().data(|d| d.get_temp::<String>(scope_id()))?;
    (h.scope == scope && h.label == label).then(|| ui.painter().add(egui::Shape::Noop))
}

fn ctx_highlight(ctx: &Context) -> Option<Highlight> {
    ctx.data(|d| d.get_temp::<Highlight>(highlight_id()))
}

/// Paints the flash into `slot` behind the row drawn in `rect`, and
/// scrolls it into view the first time.
pub fn paint(ui: &Ui, slot: egui::layers::ShapeIdx, rect: Rect) {
    let ctx = ui.ctx().clone();
    let now = ctx.input(|i| i.time);
    let Some(mut h) = ctx_highlight(&ctx) else {
        return;
    };
    let since = match h.since {
        Some(t) => t,
        None => {
            h.since = Some(now);
            ctx.data_mut(|d| d.insert_temp(highlight_id(), h.clone()));
            now
        }
    };
    // Scrolled to at once (the flash is drawn where the row stays), and
    // again for a moment: a pass egui discards, or a panel still settling
    // its size, would lose a single request.
    if now - since < SCROLL_SECONDS && !ui.clip_rect().contains_rect(rect) {
        ui.scroll_to_rect_animation(
            rect,
            Some(egui::Align::Center),
            egui::style::ScrollAnimation::none(),
        );
    }
    let age = now - since;
    if age >= FLASH_SECONDS {
        return;
    }
    let strength = (1.0 - age / FLASH_SECONDS).clamp(0.0, 1.0) as f32;
    let fill = PALETTE.accent.gamma_multiply(0.35 * strength);
    let stroke = egui::Stroke::new(1.0, PALETTE.accent.gamma_multiply(strength));
    ui.painter().set(
        slot,
        egui::Shape::rect_filled(rect.expand2(egui::vec2(4.0, 1.0)), 3.0, fill),
    );
    ui.painter().rect_stroke(
        rect.expand2(egui::vec2(4.0, 1.0)),
        3.0,
        stroke,
        egui::StrokeKind::Outside,
    );
    ctx.request_repaint();
}

/// Every settings row of the three places, collected once.
pub fn index() -> &'static [SettingRow] {
    static INDEX: OnceLock<Vec<SettingRow>> = OnceLock::new();
    INDEX.get_or_init(build_index)
}

/// Draws every section, tab and the Preferences body in a throwaway egui
/// context and keeps the rows they draw.
fn build_index() -> Vec<SettingRow> {
    let ctx = Context::default();
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(700.0, 20_000.0),
        )),
        ..Default::default()
    };
    let mut out = Vec::new();
    super::theme::install(&ctx);
    let mut frame = ctx.run_ui(input, |root| {
        egui::CentralPanel::default().show(root, |u| {
            out = draw_all(u);
        });
    });
    // Nothing is shown: the fonts and textures it made are dropped.
    frame.textures_delta.clear();
    out
}

/// The rows of every place, drawn into `u`.
pub fn draw_all(u: &mut Ui) -> Vec<SettingRow> {
    let ctx = u.ctx().clone();
    let mut out = Vec::new();
    let mut push = |place: SettingsPlace, rows: Vec<DrawnRow>| {
        out.extend(rows.into_iter().map(|r| SettingRow {
            place,
            label: r.label,
            tip: r.tip,
        }));
    };
    let defaults = SceneSettings::default();
    // A scene with a sun, so the rows a sun adds are indexed too.
    let mut world = World::new();
    let sun_id = world.spawn_named("Sun");
    let _ = world.insert(sun_id, ember_runtime::core::DirectionalLight::default());
    let _ = world.insert(sun_id, ember_runtime::core::Transform::default());
    let sun = scene_settings::sun::sun_edit(&world);
    let bake = super::lighting_ui::BakeView::default();
    let lightmaps = super::lightmap_ui::LightmapView::default();
    for s in sections::SECTIONS {
        let mut settings = SceneSettings::default();
        let mut dragging = None;
        let mut dragging_entities = None;
        let mut fields = super::reflect::FieldCtx {
            files: &[],
            dragging_asset: &mut dragging,
            dragging_entities: &mut dragging_entities,
            entities: &[],
        };
        let mut actions = Vec::new();
        let mut sun = sun.clone();
        let mut sctx = scene_settings::section::SectionCtx {
            settings: &mut settings,
            defaults: &defaults,
            fields: &mut fields,
            lut_files: &[],
            world: &world,
            sun: sun.as_mut(),
            actions: &mut actions,
            playing: false,
            bake: &bake,
            lightmaps: &lightmaps,
            section_enabled: true,
        };
        let rows = collect_rows(&ctx, || {
            u.push_id(("settings_index", s.id), |u| {
                (s.body)(u, &mut sctx);
            });
        });
        push(SettingsPlace::Scene(s.id), rows);
    }
    for tab in SettingsTab::ALL {
        let mut settings = ProjectSettings::default();
        let rows = collect_rows(&ctx, || {
            u.push_id(("settings_index", tab.label()), |u| {
                super::project_settings_ui::draw_tab_for_index(u, tab, &mut settings);
            });
        });
        push(SettingsPlace::Project(tab), rows);
    }
    let mut ui = UiState::default();
    let rows = collect_rows(&ctx, || {
        u.push_id("settings_index_prefs", |u| {
            super::dialogs::preferences_body(u, &mut ui);
        });
    });
    push(SettingsPlace::Preferences, rows);
    out
}

/// Opens the place holding a setting, its section, and flashes `label`
/// (`None`: just the place).
pub fn open(
    ctx: &Context,
    core: &EditorCore,
    ui: &mut UiState,
    place: SettingsPlace,
    label: Option<&str>,
) {
    match place {
        SettingsPlace::Scene(id) => {
            ui.focus_tab(Tab::World);
            scene_settings::set_search_text(ctx, "");
            if let Some(s) = sections::SECTIONS.iter().find(|s| s.id == id) {
                scene_settings::set_open(ctx, s, true);
            }
            ctx.data_mut(|d| d.insert_temp(pending_section_id(), id));
        }
        SettingsPlace::Project(tab) => match &mut ui.dialog {
            Some(Dialog::ProjectSettings(draft)) => draft.tab = tab,
            _ => {
                ui.dialog = Some(Dialog::ProjectSettings(Box::new(
                    super::project_settings_ui::ProjectSettingsDraft::at(
                        core.project_settings(),
                        tab,
                    ),
                )));
            }
        },
        SettingsPlace::Preferences => ui.dialog = Some(Dialog::Preferences),
    }
    match label {
        Some(l) => highlight(ctx, place, l),
        // A section without a row: still open its fold.
        None => highlight(ctx, place, ""),
    }
}

#[cfg(test)]
mod tests {
    use super::super::harness::Harness;
    use super::super::palette::{self, PaletteAction};
    use super::*;

    fn has(place: SettingsPlace, label: &str) -> bool {
        index().iter().any(|r| r.place == place && r.label == label)
    }

    #[test]
    fn the_index_holds_rows_of_every_place() {
        assert!(has(SettingsPlace::Scene("physics"), "Gravity"));
        assert!(has(SettingsPlace::Project(SettingsTab::Window), "Vsync"));
        assert!(has(SettingsPlace::Preferences, "Fly speed"));
        for tab in SettingsTab::ALL {
            if tab != SettingsTab::Plugins {
                assert!(
                    index()
                        .iter()
                        .any(|r| r.place == SettingsPlace::Project(tab)),
                    "no rows indexed for Project Settings › {}",
                    tab.label()
                );
            }
        }
        for s in sections::SECTIONS {
            assert!(
                index()
                    .iter()
                    .any(|r| r.place == SettingsPlace::Scene(s.id)),
                "no rows indexed for Scene Settings › {}",
                s.title
            );
        }
    }

    /// Every row the real panels draw (all Scene Settings sections open,
    /// every Project Settings tab, the Preferences) is in the index.
    #[test]
    fn every_row_the_panels_draw_is_indexed() {
        let mut h = Harness::new();
        let ctx = h.ctx.clone();
        h.ui.prefs.inspector_simple = false;
        h.ui.focus_tab(Tab::World);
        for s in sections::SECTIONS {
            scene_settings::set_open(&ctx, s, true);
        }
        h.idle();
        let mut drawn = collect_rows(&ctx, || h.idle());
        for tab in SettingsTab::ALL {
            h.ui.dialog = Some(Dialog::ProjectSettings(Box::new(
                super::super::project_settings_ui::ProjectSettingsDraft::at(
                    h.core.project_settings(),
                    tab,
                ),
            )));
            h.idle();
            drawn.extend(collect_rows(&ctx, || h.idle()));
        }
        h.ui.dialog = Some(Dialog::Preferences);
        h.idle();
        drawn.extend(collect_rows(&ctx, || h.idle()));
        let scoped: Vec<&DrawnRow> = drawn.iter().filter(|r| r.scope.is_some()).collect();
        assert!(
            scoped.len() > 100,
            "only {} settings rows drawn",
            scoped.len()
        );
        let indexed: std::collections::BTreeSet<(String, String)> = index()
            .iter()
            .map(|r| (r.place.scope(), r.label.clone()))
            .collect();
        let missing: Vec<String> = scoped
            .iter()
            .filter_map(|r| {
                let key = (r.scope.clone().unwrap_or_default(), r.label.clone());
                (!indexed.contains(&key)).then(|| format!("{} / {}", key.0, key.1))
            })
            .collect();
        assert!(missing.is_empty(), "rows not in the index: {missing:#?}");
        // Every section, tab and the Preferences were really drawn.
        for s in sections::SECTIONS {
            let scope = SettingsPlace::Scene(s.id).scope();
            assert!(
                scoped
                    .iter()
                    .any(|r| r.scope.as_deref() == Some(scope.as_str())),
                "{scope} drew no rows"
            );
        }
        assert!(scoped.iter().any(|r| r.scope.as_deref() == Some("prefs")));
    }

    /// Each indexed row is found by the palette by its label, and by its
    /// section and label together.
    #[test]
    fn the_palette_finds_every_setting() {
        let h = Harness::new();
        let find = |q: &str, row: &SettingRow| {
            palette::entries(&h.ctx, &h.core, &h.ui, q).iter().any(|e| {
                e.action
                    == PaletteAction::Setting {
                        place: row.place,
                        label: Some(row.label.clone()),
                    }
            })
        };
        let mut lost = Vec::new();
        for row in index() {
            let label = row.label.trim_end_matches(':');
            let together = format!("{} {label}", row.place.group());
            if !find(&together, row) {
                lost.push(format!("{together:?} ({})", row.place.path()));
            }
        }
        assert!(lost.is_empty(), "the palette does not find: {lost:#?}");
    }

    fn first_setting(h: &Harness, q: &str) -> PaletteAction {
        let entries = palette::entries(&h.ctx, &h.core, &h.ui, q);
        entries
            .into_iter()
            .find(|e| matches!(e.action, PaletteAction::Setting { .. }))
            .map(|e| e.action)
            .unwrap_or_else(|| panic!("no setting for {q:?}"))
    }

    #[test]
    fn gravity_opens_scene_settings_at_the_gravity_row() {
        let mut h = Harness::new();
        let entries = palette::entries(&h.ctx, &h.core, &h.ui, "gravity");
        assert_eq!(
            entries[0].action,
            PaletteAction::Setting {
                place: SettingsPlace::Scene("physics"),
                label: Some("Gravity".into()),
            },
            "{:#?}",
            &entries[..entries.len().min(5)]
        );
        assert!(
            entries[0]
                .label
                .contains("Scene Settings › Physics › Gravity")
        );
        let ctx = h.ctx.clone();
        palette::run(&ctx, &mut h.core, &mut h.ui, entries[0].action.clone());
        // The tab opens, the row is drawn and asks to be scrolled to, the
        // panel scrolls (egui takes a couple of frames).
        for _ in 0..6 {
            h.idle();
        }
        let panel = h.panel(&Tab::World);
        let row = h
            .find_in("Gravity", panel)
            .expect("the Gravity row is shown");
        assert!(panel.contains(row.center()));
        let since = ctx
            .data(|d| d.get_temp::<Highlight>(highlight_id()))
            .and_then(|hl| hl.since);
        assert!(since.is_some(), "the row was flashed");
    }

    #[test]
    fn project_and_preference_rows_open_their_dialogs_on_the_right_tab() {
        let mut h = Harness::new();
        let ctx = h.ctx.clone();
        let vsync = first_setting(&h, "vsync");
        assert_eq!(
            vsync,
            PaletteAction::Setting {
                place: SettingsPlace::Project(SettingsTab::Window),
                label: Some("Vsync".into()),
            }
        );
        palette::run(&ctx, &mut h.core, &mut h.ui, vsync);
        h.idle();
        h.idle();
        match &h.ui.dialog {
            Some(Dialog::ProjectSettings(d)) => assert_eq!(d.tab, SettingsTab::Window),
            other => panic!("{other:?}"),
        }
        assert!(h.find("Vsync").is_some());
        h.ui.dialog = None;
        let fly = first_setting(&h, "fly speed");
        assert_eq!(
            fly,
            PaletteAction::Setting {
                place: SettingsPlace::Preferences,
                label: Some("Fly speed".into()),
            }
        );
        palette::run(&ctx, &mut h.core, &mut h.ui, fly);
        h.idle();
        h.idle();
        assert_eq!(h.ui.dialog, Some(Dialog::Preferences));
        assert!(h.find("Fly speed").is_some());
        // A section's own name opens the section.
        assert_eq!(
            first_setting(&h, "fog"),
            PaletteAction::Setting {
                place: SettingsPlace::Scene("fog"),
                label: None,
            }
        );
    }

    /// In the Simple view a jump to a folded section unfolds it and shows
    /// the row even when the view would hide it.
    #[test]
    fn a_jump_reveals_rows_the_simple_view_folds() {
        let mut h = Harness::new();
        h.ui.prefs.inspector_simple = true;
        let ctx = h.ctx.clone();
        let folded = sections::SECTIONS
            .iter()
            .find(|s| !scene_settings::SIMPLE_SECTIONS.contains(&s.id))
            .expect("a folded section");
        let row = index()
            .iter()
            .find(|r| r.place == SettingsPlace::Scene(folded.id))
            .expect("a row");
        palette::run(
            &ctx,
            &mut h.core,
            &mut h.ui,
            PaletteAction::Setting {
                place: row.place,
                label: Some(row.label.clone()),
            },
        );
        for _ in 0..6 {
            h.idle();
        }
        let panel = h.panel(&Tab::World);
        assert!(
            h.find_in(&row.label, panel).is_some(),
            "{} › {} is shown",
            folded.title,
            row.label
        );
    }
}
