//! Scene Settings: everything that belongs to the scene rather than to an
//! entity (sky, sun, fog, exposure, tone mapping, grading, post effects,
//! shadows, physics), laid out the way look-dev tools are: grouped
//! collapsible cards, each with an enable switch in its header where the
//! effect can be turned off, a marker when it differs from the defaults,
//! and a menu to reset, copy or paste it; a search box that filters the
//! cards; and designed rows (dropdowns, ranged sliders with units,
//! swatches, colour wheels) with a reset arrow and an explanation on every
//! label.
//!
//! The layout code here knows nothing about individual settings. Each card
//! is a [`section::Section`] defined in its own file and listed in
//! [`sections::SECTIONS`]; see `sections.rs` for how to add one. Settings
//! no section owns still appear, edited generically, under "Other
//! settings".
//!
//! Rows that do not apply (fog distance in linear mode, everything in a
//! disabled section) are disabled, never hidden, so no row moves between
//! the press and the release of a click.
//!
//! The Quick setup card on top ([`quick`]) has the beginner's four
//! settings. In the Simple view ([`super::simple_mode`]) the everyday
//! sections ([`SIMPLE_SECTIONS`]) follow it and the rest are folded under
//! "Advanced" (a search still finds them all).

pub mod ambient_occlusion;
pub mod anti_aliasing;
pub mod baked_lighting;
pub mod bloom;
pub mod exposure;
pub mod fog;
pub mod grading;
pub mod lightmaps;
pub mod physics;
pub mod post_volumes;
pub mod quick;
pub mod reflection_probes;
pub mod reflections;
pub mod scenarios;
pub mod screen_space_gi;
pub mod section;
pub mod sections;
pub mod shadows;
pub mod sky;
pub mod sun;
pub mod tonemapping;
pub mod volumetric_fog;

use egui::{Align, Id, Layout, RichText, Sense, Ui, UiBuilder};
use ember_runtime::core::scene::SceneSettings;
use serde_json::Value as Json;

use super::icons;
use super::reflect::{self, FieldCtx};
use super::state::UiState;
use super::theme::{self, PALETTE};
use super::widgets;
use crate::core::EditorCore;
use section::{PanelAction, Section, SectionCtx};

/// What the header menu of a card asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct CardMenu {
    reset: bool,
    copy: bool,
    paste: bool,
}

/// The sections the Simple view shows above its "Advanced" fold.
pub const SIMPLE_SECTIONS: &[&str] = &["quick", "sky", "sun", "fog", "exposure", "physics"];

/// Splits the sections matching `query` into those drawn first and those
/// folded under "Advanced" (only in the Simple view, and never while
/// searching, so a search finds every setting).
pub fn simple_split<'s>(
    sections: &'s [Section],
    query: &str,
    simple: bool,
) -> (Vec<&'s Section>, Vec<&'s Section>) {
    let searching = !query.trim().is_empty();
    sections
        .iter()
        .filter(|s| section::matches(s, query))
        .partition(|s| !simple || searching || SIMPLE_SECTIONS.contains(&s.id))
}

fn search_id() -> Id {
    Id::unique("scene_settings_search")
}

fn clipboard_id() -> Id {
    Id::unique("scene_settings_clipboard")
}

fn open_id(section: &str) -> Id {
    Id::unique(("scene_settings_open", section))
}

/// Whether the card of `section` is open (remembered across sessions).
pub fn is_open(ctx: &egui::Context, section: &Section) -> bool {
    ctx.data_mut(|d| *d.get_persisted_mut_or(open_id(section.id), section.default_open))
}

/// Opens or closes the card of `section`.
pub fn set_open(ctx: &egui::Context, section: &Section, open: bool) {
    ctx.data_mut(|d| d.insert_persisted(open_id(section.id), open));
}

fn search_folded_id() -> Id {
    Id::unique("scene_settings_search_folded")
}

/// Whether the card of `section` was folded by hand during the current
/// search. A search opens every matching card, but its caret still folds
/// one (until the search text changes), as in Unreal's Details panel.
pub fn is_search_folded(ctx: &egui::Context, section: &str) -> bool {
    let query = search_text(ctx);
    ctx.data(|d| d.get_temp::<(String, Vec<String>)>(search_folded_id()))
        .is_some_and(|(q, folded)| q == query && folded.iter().any(|f| f == section))
}

/// Folds or unfolds the card of `section` for the current search.
pub fn set_search_folded(ctx: &egui::Context, section: &str, folded: bool) {
    let query = search_text(ctx);
    ctx.data_mut(|d| {
        let entry = d.get_temp_mut_or_default::<(String, Vec<String>)>(search_folded_id());
        if entry.0 != query {
            *entry = (query, Vec::new());
        }
        entry.1.retain(|f| f != section);
        if folded {
            entry.1.push(section.to_string());
        }
    });
}

/// The open state of a card: remembered across sessions, or while
/// searching open unless folded during this search.
fn card_open(ctx: &egui::Context, section: &Section, searching: bool) -> bool {
    if searching {
        !is_search_folded(ctx, section.id)
    } else {
        is_open(ctx, section)
    }
}

/// Stores a card's open state chosen with its caret (see [`card_open`]).
fn set_card_open(ctx: &egui::Context, section: &Section, searching: bool, open: bool) {
    if searching {
        set_search_folded(ctx, section.id, !open);
    } else {
        set_open(ctx, section, open);
    }
}

/// The current search text of the panel.
pub fn search_text(ctx: &egui::Context) -> String {
    ctx.data(|d| d.get_temp::<String>(search_id()))
        .unwrap_or_default()
}

/// Sets the panel's search text (tests and the command palette).
pub fn set_search_text(ctx: &egui::Context, text: &str) {
    ctx.data_mut(|d| d.insert_temp(search_id(), text.to_string()));
}

/// Draws a card header: caret, icon, title, modified dot, the optional
/// enable checkbox and the options menu. Returns the new open state and
/// what the menu asked for.
#[allow(clippy::too_many_arguments)]
fn card_header(
    u: &mut Ui,
    icon: &str,
    title: &str,
    open: bool,
    modified: bool,
    enabled: Option<&mut bool>,
    menu: bool,
    can_paste: bool,
) -> (bool, bool, CardMenu) {
    let mut out = CardMenu::default();
    let mut open = open;
    let mut toggled = false;
    egui::Frame::new()
        .fill(PALETTE.bg_raised)
        .corner_radius(egui::CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(4, 2))
        .show(u, |u| {
            u.horizontal(|u| {
                u.set_min_height(24.0);
                let caret = if open {
                    icons::CARET_DOWN
                } else {
                    icons::CARET_RIGHT
                };
                if u.add(
                    egui::Button::new(
                        RichText::new(format!("{caret}  {icon}  {title}"))
                            .text_style(theme::heading_style()),
                    )
                    .frame(false),
                )
                .clicked()
                {
                    open = !open;
                }
                // Always reserve the marker's space so the header never
                // shifts when a value changes.
                let (rect, resp) = u.allocate_exact_size(egui::vec2(10.0, 10.0), Sense::hover());
                if modified {
                    u.painter()
                        .circle_filled(rect.center(), 3.0, PALETTE.accent);
                    resp.on_hover_text("Differs from the defaults (⋮ → Reset to defaults)");
                }
                u.with_layout(Layout::right_to_left(Align::Center), |u| {
                    if menu {
                        u.menu_button(RichText::new(icons::DOTS_THREE_VERTICAL).size(15.0), |m| {
                            if m.button(format!("{}  Copy settings", icons::COPY))
                                .clicked()
                            {
                                out.copy = true;
                                m.close();
                            }
                            if m
                                .add_enabled(
                                    can_paste,
                                    egui::Button::new(format!(
                                        "{}  Paste settings",
                                        icons::CLIPBOARD
                                    )),
                                )
                                .on_hover_text(
                                    "Paste settings copied from this section (here, in another scene or another editor)",
                                )
                                .clicked()
                            {
                                out.paste = true;
                                m.close();
                            }
                            m.separator();
                            if m.add_enabled(
                                modified,
                                egui::Button::new(format!(
                                    "{}  Reset to defaults",
                                    icons::ARROW_COUNTER_CLOCKWISE
                                )),
                            )
                            .clicked()
                            {
                                out.reset = true;
                                m.close();
                            }
                        })
                        .response
                        .on_hover_text("Section options");
                    }
                    if let Some(on) = enabled {
                        toggled = u
                            .checkbox(on, "")
                            .on_hover_text(format!("Enable {title}"))
                            .changed();
                    }
                });
            });
        });
    (open, toggled, out)
}

/// The clipboard as the cards see it.
struct Clipboard<'a> {
    /// What this session's "Copy settings" put there last.
    own: Option<&'a str>,
    /// System clipboard text read for a paste, and the section it is for.
    pasted: Option<&'a str>,
    for_section: Option<&'a str>,
    /// Set to ask the app for the system clipboard.
    wanted: &'a mut Option<String>,
}

/// The requester name of a section's paste (see `UiState::clipboard_wanted`).
fn paste_requester(s: &Section) -> String {
    format!("scene_settings:{}", s.id)
}

/// Draws the card of one section; returns whether a setting changed.
/// What an edit of the card `title` is called in the undo history, like
/// the inspector's "Set Floor › Transform › Position": its enable switch
/// (`toggled`, the new state), its menu's Reset or Paste, or the row whose
/// label is `row` ("Set Fog › Density"); "Set Fog" when no row says.
pub fn edit_name(
    title: &str,
    toggled: Option<bool>,
    reset: bool,
    pasted: bool,
    row: Option<&str>,
) -> String {
    match toggled {
        Some(true) => format!("Turn on {title}"),
        Some(false) => format!("Turn off {title}"),
        None if reset => format!("Reset {title}"),
        None if pasted => format!("Paste {title}"),
        None => match row {
            Some(r) => format!("Set {title} \u{203a} {r}"),
            None => format!("Set {title}"),
        },
    }
}

/// Draws one card. Returns the undo name of what changed in it (see
/// [`edit_name`]), `None` when nothing did.
fn section_card(
    u: &mut Ui,
    s: &Section,
    ctx: &mut SectionCtx<'_, '_>,
    force_open: bool,
    clipboard: &mut Clipboard<'_>,
    errors: &mut Vec<String>,
) -> Option<String> {
    let egui_ctx = u.ctx().clone();
    let was_open = card_open(&egui_ctx, s, force_open);
    let modified = section::is_modified(s, ctx.settings, ctx.defaults);
    let enabled = s.enabled.map(|f| f(ctx.settings));
    let (open, toggled, menu) = card_header(
        u,
        s.icon,
        s.title,
        was_open,
        modified,
        enabled,
        !s.owns.is_empty(),
        true,
    );
    if open != was_open {
        set_card_open(&egui_ctx, s, force_open, open);
    }
    let mut changed = toggled;
    let mut pasted = false;
    if menu.reset {
        section::reset(s, ctx.settings, ctx.defaults);
        changed = true;
    }
    if menu.copy {
        let text = section::clipboard_text(s, ctx.settings);
        egui_ctx.copy_text(text.clone());
        egui_ctx.data_mut(|d| d.insert_temp(clipboard_id(), text));
    }
    if menu.paste {
        // The app reads the system clipboard after this frame.
        *clipboard.wanted = Some(paste_requester(s));
    }
    if let Some(text) = clipboard
        .pasted
        .filter(|_| clipboard.for_section == Some(s.id))
    {
        // Text copied in this session is used when the system clipboard
        // has none (no clipboard service, or it was cleared).
        let text = if text.trim().is_empty() {
            clipboard.own.unwrap_or_default()
        } else {
            text
        };
        match section::parse_clipboard(text)
            .and_then(|v| section::apply_values(s, ctx.settings, &v))
        {
            Ok(()) => {
                changed = true;
                pasted = true;
            }
            Err(e) => errors.push(e),
        }
    }
    // Only this card's rows name its edit.
    let _ = super::prop_rows::take_changed_row(&egui_ctx);
    if open {
        let on = s.enabled.is_none_or(|f| *f(ctx.settings));
        ctx.section_enabled = on;
        let width = u.available_width();
        u.scope_builder(
            UiBuilder::new().scope_id(Id::unique(("scene_settings_body", s.id))),
            |u| {
                u.set_max_width(width);
                egui::Frame::new()
                    .inner_margin(egui::Margin {
                        left: 8,
                        right: 4,
                        top: 4,
                        bottom: 8,
                    })
                    .show(u, |u| {
                        u.add_enabled_ui(on, |u| {
                            let ectx = u.ctx().clone();
                            super::settings_search::set_scope(
                                &ectx,
                                Some(super::settings_search::SettingsPlace::Scene(s.id).scope()),
                            );
                            changed |= (s.body)(u, ctx);
                            super::settings_search::set_scope(&ectx, None);
                        });
                    });
            },
        );
    }
    u.add_space(4.0);
    let row = super::prop_rows::take_changed_row(&egui_ctx);
    let now_on = s.enabled.map(|f| *f(ctx.settings));
    changed.then(|| {
        edit_name(
            s.title,
            now_on.filter(|_| toggled),
            menu.reset,
            pasted,
            row.as_deref(),
        )
    })
}

/// The "Other settings" card: environment settings no section owns,
/// edited through the JSON reflection so a setting added to the engine is
/// never invisible. Returns the edited environment when something changed.
fn other_settings(
    u: &mut Ui,
    settings: &SceneSettings,
    keys: &[String],
    fields: &mut FieldCtx<'_>,
    force_open: bool,
    errors: &mut Vec<String>,
) -> Option<SceneSettings> {
    let other = Section {
        id: "other",
        title: "Other settings",
        icon: icons::SLIDERS,
        keywords: "",
        owns: &[],
        enabled: None,
        default_open: true,
        body: |_, _| false,
    };
    let egui_ctx = u.ctx().clone();
    let was_open = card_open(&egui_ctx, &other, force_open);
    let (open, _, _) = card_header(
        u,
        other.icon,
        other.title,
        was_open,
        false,
        None,
        false,
        false,
    );
    if open != was_open {
        set_card_open(&egui_ctx, &other, force_open, open);
    }
    if !open {
        return None;
    }
    let mut env = serde_json::to_value(&settings.environment).unwrap_or(Json::Null);
    let mut changed = false;
    u.scope_builder(
        UiBuilder::new().scope_id(Id::unique("scene_settings_other")),
        |u| {
            if let Json::Object(map) = &mut env {
                for k in keys {
                    if let Some(v) = map.get_mut(k) {
                        changed |= reflect::edit_value(u, "env", k, v, fields);
                    }
                }
            }
        },
    );
    u.add_space(4.0);
    if !changed {
        return None;
    }
    match serde_json::from_value(env) {
        Ok(environment) => Some(SceneSettings {
            environment,
            ..settings.clone()
        }),
        Err(e) => {
            errors.push(format!("invalid setting: {e}"));
            None
        }
    }
}

/// Draws the scene settings panel.
pub fn show(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    super::simple_mode::sync(u.ctx(), ui.prefs.inspector_simple);
    let playing = core.is_playing();
    let current = match &core.play {
        Some(p) => p.sim.state.settings.clone(),
        None => core.settings.clone(),
    };
    let defaults = SceneSettings::default();
    let egui_ctx = u.ctx().clone();

    // Header: scene, search, expand/collapse.
    u.horizontal(|u| {
        u.label(RichText::new(icons::GLOBE_HEMISPHERE_WEST).color(PALETTE.text_dim));
        u.label(RichText::new(&core.scene_name).text_style(theme::heading_style()));
        u.label(
            RichText::new(&core.scene_path)
                .small()
                .color(PALETTE.text_faint),
        );
    });
    let mut query = search_text(&egui_ctx);
    u.horizontal(|u| {
        u.with_layout(Layout::right_to_left(Align::Center), |u| {
            if u.small_button(icons::CARET_RIGHT)
                .on_hover_text("Collapse all sections")
                .clicked()
            {
                for s in sections::SECTIONS {
                    set_card_open(&egui_ctx, s, !query.trim().is_empty(), false);
                }
            }
            if u.small_button(icons::CARET_DOWN)
                .on_hover_text("Expand all sections")
                .clicked()
            {
                for s in sections::SECTIONS {
                    set_card_open(&egui_ctx, s, !query.trim().is_empty(), true);
                }
            }
            u.with_layout(Layout::left_to_right(Align::Center), |u| {
                widgets::search_field(u, &mut query, "Search settings (e.g. fog, msaa, ev)");
            });
        });
    });
    set_search_text(&egui_ctx, &query);
    if playing {
        widgets::hint(
            u,
            "Playing: changes affect the running game only and are discarded on Stop.",
        );
    }
    u.add_space(4.0);

    let mut next = current.clone();
    let sun_before = sun::sun_edit(core.active_world());
    let mut sun = sun_before.clone();
    let mut actions: Vec<PanelAction> = Vec::new();
    let bake = super::lighting_ui::bake_view(core);
    let lightmap_view = super::lightmap_ui::lightmap_view(core);
    let mut errors: Vec<String> = Vec::new();
    let own: Option<String> = egui_ctx.data(|d| d.get_temp(clipboard_id()));
    // The system clipboard's text, when it was read for one of the cards.
    let pasted = ui
        .clipboard_text
        .take_if(|(who, _)| who.starts_with("scene_settings:"));
    let mut wanted = None;
    let entities: Vec<(ember_runtime::core::EntityId, String)> = Vec::new();
    let lut_files = ui
        .lut_files
        .candidates(&core.project_dir, &ui.assets.files)
        .to_vec();
    let mut fields = FieldCtx {
        files: &ui.assets.files,
        dragging_asset: &mut ui.dragging_asset,
        dragging_entities: &mut ui.hierarchy.dragging,
        entities: &entities,
    };
    let searching = !query.trim().is_empty();
    let unowned = section::unowned_environment_keys(sections::SECTIONS, &current);
    let mut other_edit = None;
    let mut edit_label: Option<String> = None;
    egui::ScrollArea::vertical()
        .id_salt("scene_settings_scroll")
        .auto_shrink([false, false])
        .show(u, |u| {
            let simple = super::simple_mode::is_simple(u.ctx());
            let (first, folded) = simple_split(sections::SECTIONS, &query, simple);
            let mut shown = first.len() + folded.len();
            let mut draw = |u: &mut Ui, s: &Section| {
                let mut ctx = SectionCtx {
                    settings: &mut next,
                    defaults: &defaults,
                    fields: &mut fields,
                    lut_files: &lut_files,
                    world: core.active_world(),
                    sun: sun.as_mut(),
                    actions: &mut actions,
                    playing,
                    bake: &bake,
                    lightmaps: &lightmap_view,
                    section_enabled: true,
                };
                let mut clipboard = Clipboard {
                    own: own.as_deref(),
                    pasted: pasted.as_ref().map(|(_, t)| t.as_str()),
                    for_section: pasted
                        .as_ref()
                        .and_then(|(who, _)| who.strip_prefix("scene_settings:")),
                    wanted: &mut wanted,
                };
                if let Some(name) =
                    section_card(u, s, &mut ctx, searching, &mut clipboard, &mut errors)
                {
                    edit_label.get_or_insert(name);
                }
            };
            for s in first {
                draw(u, s);
            }
            let pending = super::settings_search::take_pending_section(&egui_ctx);
            if !folded.is_empty() {
                u.add_space(4.0);
                egui::CollapsingHeader::new(
                    RichText::new(format!(
                        "{}  Advanced ({} sections)",
                        icons::SLIDERS_HORIZONTAL,
                        folded.len()
                    ))
                    .color(PALETTE.text_dim),
                )
                .id_salt("scene_settings_advanced")
                // The palette jumped to a row in a folded section: unfold
                // once (the user can fold it again).
                .open(
                    pending
                        .filter(|id| folded.iter().any(|s| s.id == *id))
                        .map(|_| true),
                )
                .show(u, |u| {
                    for s in folded {
                        draw(u, s);
                    }
                });
            }
            let other_matches = unowned.iter().any(|k| {
                query
                    .split_whitespace()
                    .all(|w| k.to_lowercase().contains(&w.to_lowercase()))
            });
            if !unowned.is_empty() && (!searching || other_matches) {
                shown += 1;
                other_edit =
                    other_settings(u, &next, &unowned, &mut fields, searching, &mut errors);
            }
            if shown == 0 {
                widgets::hint(u, &no_match_hint(&query));
            }
        });
    if let Some(edited) = other_edit {
        next.environment = edited.environment;
        edit_label.get_or_insert_with(|| "Set Other settings".to_string());
    }
    if wanted.is_some() {
        ui.clipboard_wanted = wanted;
    }
    for e in errors {
        ui.error(e);
    }

    // Every write path of the panel (rows, reset, paste, "Other settings")
    // ends here: refuse values the engine does not support, keeping what
    // the scene had.
    if next != current
        && let Err(e) = next.validate_change(&current)
    {
        ui.error(e.to_string());
        next = current.clone();
    }
    let sun_changed = sun != sun_before;
    if next != current || sun_changed {
        let label = edit_label.unwrap_or_else(|| "Scene settings".to_string());
        apply(core, ui, next, sun.filter(|_| sun_changed), &label);
        // A moved sun (the time of day, Elevation) leaves baked bounce
        // light lit by the old one: say so, as a sky preset does.
        if sun_changed && let Some(note) = core.bake_lighting_note() {
            ui.status(format!("{label}. {note}"));
        }
    }
    for a in actions {
        run_action(&egui_ctx, core, ui, a);
    }
    let idle =
        u.ctx().input(|i| !i.pointer.any_down()) && u.ctx().memory(|m| m.focused().is_none());
    if ui.inspector_world_editing && idle {
        core.end_edit();
        ui.inspector_world_editing = false;
    }
}

/// What the panel says when no section matches `query`: where settings
/// that are not scene settings live (depth of field and motion blur are
/// per camera), else that nothing matched.
pub fn no_match_hint(query: &str) -> String {
    let q = query.trim().to_lowercase();
    let camera = ["dof", "depth", "field", "bokeh", "focus", "aperture", "fov"];
    if q.split_whitespace().any(|w| camera.contains(&w)) {
        return "Depth of field, field of view and the exposure compensation of a shot are camera settings: select the camera and open its Camera component.".to_string();
    }
    format!("No scene setting matches \u{201c}{query}\u{201d}.")
}

/// Writes edited settings (and an edited sun) into the scene, as one undo
/// step per gesture named `label`; while playing, into the running game
/// only.
fn apply(
    core: &mut EditorCore,
    ui: &mut UiState,
    next: SceneSettings,
    sun: Option<sun::SunEdit>,
    label: &str,
) {
    let result = match &mut core.play {
        Some(p) => {
            if next.gravity != p.sim.state.settings.gravity {
                p.sim.state.physics.set_gravity(next.gravity);
            }
            p.sim.state.settings = next;
            sun.map(|s| sun::apply_sun(&mut p.sim.state.world, &s))
        }
        None => {
            if !ui.inspector_world_editing {
                core.begin_edit(label);
                ui.inspector_world_editing = true;
            }
            core.settings = next;
            core.dirty = true;
            sun.map(|s| sun::apply_sun(&mut core.world, &s))
        }
    };
    if let Some(Err(e)) = result {
        ui.error(e);
    }
}

fn run_action(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState, a: PanelAction) {
    match a {
        PanelAction::Command(cmd) => super::commands::run(cmd, ctx, core, ui),
        PanelAction::CreateSun => {
            if core.is_playing() {
                ui.error("Stop the game to add a sun to the scene.");
            } else {
                super::commands::create_preset(core, ui, "Directional Light", None);
            }
        }
        PanelAction::SkyPreset(preset) => {
            let r = core.apply_sky_preset(preset);
            if ui
                .report(r, |_| format!("Sky preset: {}", preset.label()))
                .is_some()
                && let Some(note) = core.bake_lighting_note()
            {
                ui.status(format!("Sky preset: {}. {note}", preset.label()));
            }
        }
        PanelAction::SetVolumeUpdate(id, update) => {
            let r = core.set_volume_update(id, update);
            ui.report(r, |_| {
                format!("Irradiance volume update: {}", update.label())
            });
        }
        PanelAction::CreatePostVolume { global } => {
            if core.is_playing() {
                ui.error("Stop the game to add a post-process volume to the scene.");
                return;
            }
            use ember_runtime::core::render_features::PostProcessVolume;
            // One undo step: the volume, global if asked.
            let r = core.as_one_step(|core| {
                let id =
                    super::commands::create_preset_at(core, ui, "Post-process Volume", None, None)?;
                if global {
                    let _ = core.edit("Global post-process volume", |w, _| {
                        if let Some(mut v) = w.get_mut::<PostProcessVolume>(id) {
                            v.global = true;
                        }
                        Ok(())
                    });
                }
                Some(id)
            });
            if r.is_some() {
                ui.status(if global {
                    "Added a global post-process volume: edit its grade in the inspector"
                } else {
                    "Added a post-process volume: size its box and edit its grade in the inspector"
                });
            }
        }
        PanelAction::ToggleDebugView(view) => {
            use ember_runtime::renderer::DebugView;
            let index = DebugView::ALL.iter().position(|v| *v == view).unwrap_or(0);
            ui.view.debug_view = if usize::from(ui.view.debug_view) == index {
                0
            } else {
                u8::try_from(index).unwrap_or(0)
            };
        }
        PanelAction::Select(id) => {
            if core.active_world().contains(id) {
                core.selection.set(Some(id));
            }
        }
        PanelAction::Scenario(a) => run_scenario_action(core, ui, a),
        PanelAction::DynamicGiQuality(q) => {
            let r = core.set_dynamic_gi_quality(q);
            ui.report(r, |&n| match n {
                0 => format!("Dynamic GI quality: {}", q.label()),
                n => format!(
                    "Dynamic GI quality: {} ({n} dynamic volume{} retuned)",
                    q.label(),
                    if n == 1 { "" } else { "s" }
                ),
            });
        }
        PanelAction::AddDynamicGi(q) => {
            let r = core.add_dynamic_gi(q);
            if let Some(id) = ui.report(r, |_| {
                format!(
                    "Added dynamic GI ({}): bounce light from the whole level that follows moving lights while the game runs",
                    q.label()
                )
            }) {
                core.selection.set(Some(id));
            }
        }
    }
}

/// Runs a Lighting Scenarios card operation (one undo step each).
fn run_scenario_action(core: &mut EditorCore, ui: &mut UiState, a: scenarios::ScenarioAction) {
    use scenarios::ScenarioAction;
    match a {
        ScenarioAction::Add(name) => {
            let first = core.lighting_scenarios().list.is_empty();
            let r = core.add_lighting_scenario(&name);
            ui.report(r, |_| {
                let name = name.trim();
                if first {
                    format!("Lighting scenario {name}: add another to light the scene differently")
                } else {
                    format!("Lighting scenario {name} (a copy of the lighting so far): its changes stay in it")
                }
            });
        }
        ScenarioAction::Switch(name) => {
            let r = core.switch_lighting_scenario(&name);
            if ui
                .report(r, |_| format!("Lighting scenario: {name}"))
                .is_some()
                && let Some(note) = core.scenario_bake_note()
            {
                ui.status(format!("Lighting scenario: {name}. {note}"));
            }
        }
        ScenarioAction::Rename(from, to) => {
            let r = core.rename_lighting_scenario(&from, &to);
            ui.report(r, |_| {
                format!("Renamed lighting scenario {from} to {}", to.trim())
            });
        }
        ScenarioAction::Remove(name) => {
            let r = core.remove_lighting_scenario(&name);
            ui.report(r, |_| format!("Removed lighting scenario {name}"));
        }
    }
}
