//! The module stack of the particle emitter inspector (Niagara's emitter stack).
//!
//! An emitter's behaviour is a list of modules in stages (Emitter, Particle Spawn,
//! Particle Update, Events, Render; see `ember_core::particle_modules`). The stack shows
//! them as small cards in run order, each with a switch, its settings when opened, and
//! buttons to move it within its stage or remove it; "+" on a stage (or "Add module" under
//! the stack) searches the modules that can be added. A beginner's stack only holds what
//! the effect uses, so the card is shorter than the old flat sheet and grows as modules are
//! added.
//!
//! Like the rest of the emitter card, the stack edits a typed copy of the component (the
//! inspector stores it back, so undo, multi-selection and prefab overrides work as for any
//! other component). The decisions (what an edit does, which neighbour a module swaps
//! with, the summary on a card, keeping a card in place while its value passes through
//! "unused") are plain functions with unit tests; the RPC methods
//! ([`crate::core::vfx_modules`]) apply the same [`ParticleEmitter`] stack edits.

use egui::{RichText, Sense, Ui};
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::particle_modules::{ModuleError, ModuleSlot, ModuleStage, ParticleModule};
use ember_runtime::core::particles::{
    BuiltinParticleTexture, MAX_FLIPBOOK_EDGE, MAX_NOISE_OCTAVES, MAX_RATE,
};
use ember_runtime::core::{
    EmitterShape, EntityId, FloatRange, ParticleBlend, ParticleEmitter, ParticleNoise,
};

use super::curve_graph::{self, KeyAxis};
use super::gradient_editor;
use super::icons;
use super::inspector_particles as parts;
use super::inspector_vfx::{
    BUILTIN_CHOICES, SHAPES, apply_builtin, builtin_index, bursts_editor, curve_section, range_row,
    shape_from_index, shape_index,
};
use super::reflect::{self, FieldCtx};
use super::theme::PALETTE;
use super::widgets::{self, row_with_tip};
use crate::core::vfx_modules::addable_modules;

/// A change to the stack's order or contents asked for in the stack.
#[derive(Clone, Debug, PartialEq)]
pub enum StackEdit {
    /// Switch the module at an index on or off.
    Enable(usize, bool),
    /// Move the module at `from` to `to` (same stage).
    Move {
        /// Index of the module.
        from: usize,
        /// Its new index.
        to: usize,
    },
    /// Remove the module at an index.
    Remove(usize),
    /// Add a module at the end of its stage.
    Add(ParticleModule),
}

/// Applies `edit` to `e`. Returns the index of an added module (its card opens).
///
/// # Errors
/// What [`ParticleEmitter`]'s stack edits refuse (a required module, a second built-in).
pub fn apply_stack_edit(
    e: &mut ParticleEmitter,
    edit: StackEdit,
) -> Result<Option<usize>, ModuleError> {
    match edit {
        StackEdit::Enable(i, on) => e.set_module_enabled(i, on).map(|()| None),
        StackEdit::Move { from, to } => e.move_module(from, to).map(|()| None),
        StackEdit::Remove(i) => e.remove_module(i).map(|_| None),
        StackEdit::Add(m) => e.add_module(m).map(Some),
    }
}

/// The index of the module above (`up`) or below entry `index` in the same stage, if any:
/// where the move buttons swap it to.
#[must_use]
pub fn stage_neighbour(stack: &[ModuleSlot], index: usize, up: bool) -> Option<usize> {
    let stage = stack.get(index)?.module.stage();
    let other = if up { index.checked_sub(1)? } else { index + 1 };
    stack
        .get(other)
        .filter(|s| s.module.stage() == stage)
        .map(|_| other)
}

/// Keeps the stack the user sees when a settings edit made a built-in unused (drag dragged
/// to 0, the last burst removed) on an emitter without a saved stack, where the module
/// would otherwise vanish under the pointer: the shown stack is saved instead. Saved
/// stacks keep their entries anyway.
pub fn keep_stack(e: &mut ParticleEmitter, shown: &[ModuleSlot]) {
    if !e.modules.is_empty() {
        return;
    }
    let now = e.module_stack();
    let same = now.len() == shown.len()
        && now
            .iter()
            .zip(shown)
            .all(|(a, b)| a.module.same_kind(&b.module));
    if !same {
        e.modules = shown.to_vec();
    }
}

/// A number for a card summary: at most two decimals, no trailing zeros.
fn num(v: f32) -> String {
    let s = format!("{v:.2}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.into() }
}

fn range(r: &FloatRange, unit: &str) -> String {
    if r.min == r.max {
        format!("{}{unit}", num(r.min))
    } else if r.min < 0.0 {
        // "-8–8°" reads as a minus between two numbers.
        format!("{} – {}{unit}", num(r.min), num(r.max))
    } else {
        format!("{}–{}{unit}", num(r.min), num(r.max))
    }
}

fn vec3(v: Vec3) -> String {
    format!("{}, {}, {}", num(v.x), num(v.y), num(v.z))
}

fn keys(n: usize) -> String {
    match n {
        0 => "flat".into(),
        1 => "1 key".into(),
        n => format!("{n} keys"),
    }
}

/// The short text on a module card's header: the value that matters at a glance.
#[must_use]
pub fn module_summary(e: &ParticleEmitter, m: &ParticleModule) -> String {
    use ParticleModule as M;
    match m {
        M::SpawnRate => {
            let curve = if e.rate_over_time.keys.is_empty() {
                ""
            } else {
                ", shaped"
            };
            format!("{} /s{curve}", num(e.rate))
        }
        M::SpawnBursts => match e.bursts.as_slice() {
            [b] => format!("{} at {} s", b.count, num(b.time)),
            list => format!("{} bursts", list.len()),
        },
        M::Shape => match &e.shape {
            EmitterShape::Point => "Point".into(),
            EmitterShape::Sphere { radius, .. } => format!("Sphere {} m", num(*radius)),
            EmitterShape::Cone { angle, .. } => format!("Cone {}°", num(*angle)),
            EmitterShape::Box { half_extents } => format!("Box {}", vec3(*half_extents * 2.0)),
        },
        M::Velocity => range(&e.speed, " m/s"),
        M::Lifetime => range(&e.lifetime, " s"),
        M::Size => range(&e.size, " m"),
        M::Rotation => range(&e.rotation, "°"),
        M::Color => {
            if e.intensity == 1.0 {
                String::new()
            } else {
                format!("×{}", num(e.intensity))
            }
        }
        M::AddVelocity(a) => vec3(a.velocity),
        M::Gravity => vec3(e.gravity),
        M::Drag => num(e.drag),
        M::Turbulence => num(e.noise.strength),
        M::Force(f) => vec3(f.acceleration),
        M::Attractor(a) => format!("{} m/s²", num(a.strength)),
        M::Vortex(v) => format!("{} m/s²", num(v.strength)),
        M::TurbulenceLayer(n) => num(n.strength),
        M::SpeedLimit(s) => format!("{} m/s", num(s.max_speed)),
        M::SpeedOverLife => keys(e.speed_over_lifetime.keys.len()),
        M::SpinOverLife => keys(e.spin_over_lifetime.keys.len()),
        M::Collision => match e.collision.planes.len() {
            1 => "1 plane".into(),
            n => format!("{n} planes"),
        },
        M::SubEmitters => format!("{}", e.sub_emitters.len()),
        M::SizeOverLife => keys(e.size_over_lifetime.keys.len()),
        M::ColorOverLife => keys(e.color_over_lifetime.keys.len()),
        M::AlphaOverLife => keys(e.alpha_over_lifetime.keys.len()),
        M::Sprite => match e.texture.as_deref() {
            None | Some("") => "soft dot".into(),
            Some(t) => match BuiltinParticleTexture::from_path(t) {
                Some(b) => BUILTIN_CHOICES
                    .get(builtin_index(Some(t)))
                    .map_or_else(|| b.path(), |s| (*s).to_string()),
                None => t.rsplit('/').next().unwrap_or(t).to_string(),
            },
        },
        M::Mesh => String::new(),
        M::Trails => e.trails.mode.label().to_string(),
        M::Lights => format!("{}%", num(e.lights.ratio * 100.0)),
    }
}

/// Egui id of a module card's open state: per entity, kind and occurrence of that kind,
/// so a card stays open while it moves.
fn card_id(id: EntityId, m: &ParticleModule, nth: usize) -> egui::Id {
    egui::Id::unique(("pe_module", id.0, m.info().id, nth))
}

/// How many modules of `stack[index]`'s kind come before it.
fn occurrence(stack: &[ModuleSlot], index: usize) -> usize {
    stack[..index]
        .iter()
        .filter(|s| s.module.same_kind(&stack[index].module))
        .count()
}

/// The add-module button and its search popup: the kinds of `stage` (every stage when
/// `None`) that `e` can still take. Returns the chosen kind.
fn add_popup(
    u: &mut Ui,
    id: EntityId,
    e: &ParticleEmitter,
    stage: Option<ModuleStage>,
) -> Option<ParticleModule> {
    let salt = ("pe_add_module", id.0, stage.map_or("all", ModuleStage::id));
    let popup_id = u.make_persistent_id(salt);
    let resp = match stage {
        Some(s) => widgets::icon_button(u, icons::PLUS, &format!("Add a {} module", s.label())),
        None => widgets::icon_text_button(u, icons::PLUS, "Add module")
            .on_hover_text("Search the modules this emitter can add"),
    };
    let search_id = popup_id.with("search");
    if resp.clicked() {
        u.data_mut(|d| d.remove_temp::<String>(search_id));
    }
    let mut chosen = None;
    egui::Popup::from_toggle_button_response(&resp)
        .id(popup_id)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .width(280.0)
        .show(|u| {
            let mut q: String = u.data_mut(|d| d.get_temp::<String>(search_id).unwrap_or_default());
            widgets::search_field(u, &mut q, "Search modules").request_focus();
            u.data_mut(|d| d.insert_temp(search_id, q.clone()));
            u.separator();
            let choices = addable_modules(Some(e), &q, stage);
            let (highlight, enter) = widgets::picker_keys(u, popup_id, &q, choices.len());
            if enter && let Some(m) = highlight.and_then(|i| choices.get(i)) {
                chosen = Some(m.clone());
            }
            egui::ScrollArea::vertical().max_height(320.0).show(u, |u| {
                let mut last_stage = None;
                for (i, m) in choices.iter().enumerate() {
                    let info = m.info();
                    // Stage headings while browsing; a search lists best matches first.
                    if stage.is_none() && q.trim().is_empty() && last_stage != Some(info.stage) {
                        last_stage = Some(info.stage);
                        u.label(
                            RichText::new(info.stage.label())
                                .small()
                                .color(PALETTE.text_faint),
                        );
                    }
                    let r = u
                        .selectable_label(highlight == Some(i), info.label)
                        .on_hover_text(info.description);
                    if highlight == Some(i) {
                        r.scroll_to_me(None);
                    }
                    if r.clicked() {
                        chosen = Some(m.clone());
                    }
                }
                if choices.is_empty() {
                    u.label(RichText::new("No module matches").color(PALETTE.text_faint));
                }
            });
            if chosen.is_some() {
                egui::Popup::close_id(u.ctx(), popup_id);
            }
        });
    chosen
}

/// What one card asked for.
#[derive(Default)]
struct CardOut {
    /// Settings changed (built-in fields on the emitter).
    changed: bool,
    /// A stackable module's new settings.
    stackable: Option<ParticleModule>,
    /// An order or presence change.
    edit: Option<StackEdit>,
}

/// One module card: switch, name, summary, move and remove buttons; settings when open.
#[allow(clippy::too_many_arguments)]
fn module_card(
    u: &mut Ui,
    id: EntityId,
    e: &mut ParticleEmitter,
    stack: &[ModuleSlot],
    index: usize,
    layers: &[String],
    ctx: &mut FieldCtx<'_>,
) -> CardOut {
    let mut out = CardOut::default();
    let slot = &stack[index];
    let info = slot.module.info();
    let nth = occurrence(stack, index);
    let cid = card_id(id, &slot.module, nth);
    let summary = if slot.enabled {
        module_summary(e, &slot.module)
    } else {
        "off".to_string()
    };
    let mut toggle = false;
    let state =
        egui::collapsing_header::CollapsingState::load_with_default_open(u.ctx(), cid, false);
    // The header is a bar (Niagara's module rows); the settings under it use the full
    // width of the narrow inspector.
    let bar = u.painter().add(egui::Shape::Noop);
    let (toggle_button, head, _) = state
        .show_header(u, |u| {
            let mut on = slot.enabled;
            let tip = if info.required {
                "Required: every particle needs it"
            } else {
                "Run this module (off keeps its settings)"
            };
            let r = u
                .add_enabled_ui(!info.required, |u| widgets::checkbox(u, &mut on))
                .inner
                .on_hover_text(tip);
            if r.changed() {
                out.edit = Some(StackEdit::Enable(index, on));
            }
            u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
                if !info.required
                    && widgets::icon_button(u, icons::TRASH, "Remove this module").clicked()
                {
                    out.edit = Some(StackEdit::Remove(index));
                }
                for (up, icon, tip) in [
                    (
                        false,
                        icons::ARROW_DOWN,
                        "Move down (runs later in its stage)",
                    ),
                    (true, icons::ARROW_UP, "Move up (runs earlier in its stage)"),
                ] {
                    let to = stage_neighbour(stack, index, up);
                    if u.add_enabled_ui(to.is_some(), |u| widgets::icon_button(u, icon, tip))
                        .inner
                        .clicked()
                        && let Some(to) = to
                    {
                        out.edit = Some(StackEdit::Move { from: index, to });
                    }
                }
                let rest = u.available_width();
                u.allocate_ui_with_layout(
                    egui::vec2(rest, u.available_height()),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |u| {
                        let color = if slot.enabled {
                            PALETTE.text
                        } else {
                            PALETTE.text_faint
                        };
                        let name = u
                            .add(
                                egui::Label::new(RichText::new(info.label).color(color))
                                    .sense(Sense::click())
                                    .truncate(),
                            )
                            .on_hover_text(info.description);
                        toggle |= name.clicked();
                        if !summary.is_empty() {
                            u.add(
                                egui::Label::new(
                                    RichText::new(&summary).small().color(PALETTE.text_dim),
                                )
                                .truncate(),
                            );
                        }
                    },
                );
            });
        })
        .body_unindented(|u| {
            if slot.module.is_stackable() {
                let mut m = slot.module.clone();
                if stackable_body(u, (id.0, index), &mut m) {
                    out.stackable = Some(m);
                }
            } else {
                out.changed = builtin_body(u, id, e, &slot.module, layers, ctx);
            }
        });
    let row = toggle_button.rect.union(head.response.rect);
    let row = egui::Rect::from_x_y_ranges(u.max_rect().x_range(), row.y_range())
        .expand2(egui::vec2(0.0, 1.0));
    u.painter().set(
        bar,
        egui::Shape::rect_filled(row, egui::CornerRadius::same(4), PALETTE.bg_deep),
    );
    if toggle {
        let mut s =
            egui::collapsing_header::CollapsingState::load_with_default_open(u.ctx(), cid, false);
        s.toggle(u);
        s.store(u.ctx());
    }
    out
}

/// The module stack of `e`, grouped by stage. Returns whether the emitter changed.
pub(super) fn module_stack_ui(
    u: &mut Ui,
    id: EntityId,
    e: &mut ParticleEmitter,
    layers: &[String],
    ctx: &mut FieldCtx<'_>,
) -> bool {
    let shown = e.module_stack();
    let mut changed = false;
    let mut stackable: Option<(usize, ParticleModule)> = None;
    let mut edit: Option<StackEdit> = None;
    for stage in ModuleStage::ALL {
        u.add_space(6.0);
        u.horizontal(|u| {
            u.label(
                RichText::new(stage.label().to_uppercase())
                    .small()
                    .strong()
                    .color(PALETTE.text_dim),
            )
            .on_hover_text(stage.description());
            u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
                if let Some(m) = add_popup(u, id, e, Some(stage)) {
                    edit = Some(StackEdit::Add(m));
                }
            });
        });
        let mut any = false;
        for index in (0..shown.len()).filter(|&i| shown[i].module.stage() == stage) {
            any = true;
            u.push_id(("pe_card", index), |u| {
                let out = module_card(u, id, e, &shown, index, layers, ctx);
                changed |= out.changed;
                if let Some(m) = out.stackable {
                    stackable = Some((index, m));
                }
                if out.edit.is_some() {
                    edit = out.edit;
                }
            });
            u.add_space(2.0);
        }
        if !any {
            u.label(
                RichText::new("No modules")
                    .small()
                    .color(PALETTE.text_faint),
            );
        }
    }
    u.add_space(4.0);
    if let Some(m) = add_popup(u, id, e, None) {
        edit = Some(StackEdit::Add(m));
    }

    if let Some((index, m)) = stackable {
        let mut stack = shown.clone();
        stack[index].module = m;
        e.modules = stack;
        changed = true;
    } else if changed {
        keep_stack(e, &shown);
    }
    if let Some(edit) = edit {
        match apply_stack_edit(e, edit) {
            Ok(added) => {
                changed = true;
                if let Some(i) = added {
                    let stack = e.module_stack();
                    let nth = occurrence(&stack, i);
                    let cid = card_id(id, &stack[i].module, nth);
                    let mut s = egui::collapsing_header::CollapsingState::load_with_default_open(
                        u.ctx(),
                        cid,
                        false,
                    );
                    s.set_open(true);
                    s.store(u.ctx());
                }
            }
            Err(err) => log::warn!("particle module stack: {err}"),
        }
    }
    changed
}

/// The noise rows of a turbulence module.
fn noise_rows(u: &mut Ui, n: &mut ParticleNoise) -> bool {
    let mut c = false;
    c |= row_with_tip(
        u,
        "Strength",
        Some(
            "Strength (m/s²) of a smooth random force field that makes smoke curl and dust swirl.",
        ),
        |u| widgets::drag_f32(u, &mut n.strength, 0.05, -1000.0..=1000.0).changed(),
    );
    c |= row_with_tip(
        u,
        "Frequency",
        Some("Swirls per metre: low = broad, slow curls; high = fine jitter."),
        |u| widgets::drag_f32(u, &mut n.frequency, 0.02, 0.0..=100.0).changed(),
    );
    c |= row_with_tip(
        u,
        "Evolution",
        Some("How fast the field itself changes over time (0: a still field)."),
        |u| widgets::drag_f32(u, &mut n.scroll, 0.02, 0.0..=100.0).changed(),
    );
    c |= row_with_tip(
        u,
        "Detail",
        Some("Layers of finer swirls on top of the broad ones."),
        |u| {
            widgets::add_slider(u, egui::Slider::new(&mut n.octaves, 1..=MAX_NOISE_OCTAVES))
                .changed()
        },
    );
    c
}

/// The settings of a stackable module (kept in its stack entry).
fn stackable_body(u: &mut Ui, salt: (u64, usize), m: &mut ParticleModule) -> bool {
    let mut c = false;
    let axes = |u: &mut Ui, local: &mut bool| {
        let mut i = usize::from(*local);
        let r = row_with_tip(
            u,
            "Axes",
            Some("World: fixed directions. Emitter: turns with the entity."),
            |u| {
                widgets::combo(
                    u,
                    ("pe_axes", salt.0, salt.1),
                    &mut i,
                    &["World", "Emitter"],
                )
            },
        );
        *local = i == 1;
        r
    };
    match m {
        ParticleModule::AddVelocity(a) => {
            c |= row_with_tip(
                u,
                "Velocity",
                Some("Added to each new particle (m/s)."),
                |u| widgets::vec3_fields(u, &mut a.velocity, 0.05),
            );
            c |= axes(u, &mut a.local);
        }
        ParticleModule::Force(f) => {
            c |= row_with_tip(
                u,
                "Acceleration",
                Some("Constant acceleration in m/s² (wind, a push, buoyancy)."),
                |u| widgets::vec3_fields(u, &mut f.acceleration, 0.05),
            );
            c |= axes(u, &mut f.local);
        }
        ParticleModule::Attractor(a) => {
            c |= row_with_tip(
                u,
                "Offset",
                Some("The point, from the emitter in its axes (m)."),
                |u| widgets::vec3_fields(u, &mut a.offset, 0.05),
            );
            c |= row_with_tip(
                u,
                "Strength",
                Some("Acceleration towards the point (m/s²); negative pushes away."),
                |u| widgets::drag_f32(u, &mut a.strength, 0.05, -1e4..=1e4).changed(),
            );
            c |= row_with_tip(
                u,
                "Radius",
                Some("Distance where the pull fades to nothing (m); 0 pulls at any distance."),
                |u| widgets::drag_f32(u, &mut a.radius, 0.05, 0.0..=1e4).changed(),
            );
        }
        ParticleModule::Vortex(v) => {
            c |= row_with_tip(
                u,
                "Axis",
                Some("The axis through the emitter, in its axes."),
                |u| widgets::vec3_fields(u, &mut v.axis, 0.05),
            );
            c |= row_with_tip(
                u,
                "Strength",
                Some("Acceleration around the axis (m/s²); negative turns the other way."),
                |u| widgets::drag_f32(u, &mut v.strength, 0.05, -1e4..=1e4).changed(),
            );
            c |= row_with_tip(
                u,
                "Pull in",
                Some("Acceleration towards the axis (m/s²), keeping the swirl together."),
                |u| widgets::drag_f32(u, &mut v.pull, 0.05, -1e4..=1e4).changed(),
            );
        }
        ParticleModule::TurbulenceLayer(n) => c |= noise_rows(u, n),
        ParticleModule::SpeedLimit(s) => {
            c |= row_with_tip(
                u,
                "Max speed",
                Some("Highest speed (m/s); forces above this module in the stack are held back."),
                |u| widgets::drag_f32(u, &mut s.max_speed, 0.05, 0.0..=1e4).changed(),
            );
        }
        _ => {}
    }
    c
}

/// The settings of a built-in module (the emitter's own fields).
fn builtin_body(
    u: &mut Ui,
    id: EntityId,
    e: &mut ParticleEmitter,
    m: &ParticleModule,
    layers: &[String],
    ctx: &mut FieldCtx<'_>,
) -> bool {
    use ParticleModule as M;
    let mut c = false;
    match m {
        M::SpawnRate => {
            c |= row_with_tip(u, "Rate", Some("Particles emitted per second."), |u| {
                widgets::drag_f32(u, &mut e.rate, 0.5, 0.0..=MAX_RATE).changed()
            });
            c |= curve_section(
                u,
                "Rate over time",
                ("pe_rate_curve", id.0),
                &mut e.rate_over_time,
                KeyAxis::Cycle,
            );
        }
        M::SpawnBursts => c |= bursts_editor(u, id, &mut e.bursts),
        M::Shape => c |= shape_rows(u, id, e),
        M::Velocity => {
            c |= range_row(
                u,
                "Speed",
                "Initial speed in m/s.",
                &mut e.speed,
                0.05,
                -1e4..=1e4,
            );
        }
        M::Lifetime => {
            c |= range_row(
                u,
                "Lifetime",
                "Seconds each particle lives (picked per particle).",
                &mut e.lifetime,
                0.01,
                0.01..=ember_runtime::core::particles::MAX_LIFETIME,
            );
        }
        M::Size => {
            c |= range_row(
                u,
                "Size",
                "Billboard edge length in metres.",
                &mut e.size,
                0.01,
                0.0..=1e4,
            );
        }
        M::Rotation => {
            c |= range_row(
                u,
                "Rotation",
                "Initial billboard rotation in degrees.",
                &mut e.rotation,
                1.0,
                -3600.0..=3600.0,
            );
            c |= range_row(
                u,
                "Spin",
                "Angular velocity in degrees per second.",
                &mut e.angular_velocity,
                1.0,
                -1e5..=1e5,
            );
        }
        M::Color => c |= color_rows(u, e),
        M::Gravity => {
            c |= row_with_tip(
                u,
                "Gravity",
                Some(
                    "Acceleration in m/s² in world space (e.g. 0, -9.81, 0; positive Y rises like smoke).",
                ),
                |u| widgets::vec3_fields(u, &mut e.gravity, 0.05),
            );
        }
        M::Drag => {
            c |= row_with_tip(
                u,
                "Drag",
                Some("Velocity lost per second (air resistance)."),
                |u| widgets::drag_f32(u, &mut e.drag, 0.01, 0.0..=100.0).changed(),
            );
        }
        M::Turbulence => c |= noise_rows(u, &mut e.noise),
        M::SpeedOverLife => {
            c |= curve_graph::curve_editor_along(
                u,
                ("pe_speed_curve", id.0),
                &mut e.speed_over_lifetime,
                KeyAxis::Age,
            );
        }
        M::SpinOverLife => {
            c |= curve_graph::curve_editor_along(
                u,
                ("pe_spin_curve", id.0),
                &mut e.spin_over_lifetime,
                KeyAxis::Age,
            );
        }
        M::Collision => c |= parts::collision_body(u, id, &mut e.collision, layers),
        M::SubEmitters => c |= parts::sub_emitters_body(u, id, &mut e.sub_emitters, ctx),
        M::SizeOverLife => {
            c |= curve_graph::curve_editor(u, ("size_key", id.0), &mut e.size_over_lifetime);
        }
        M::ColorOverLife => {
            c |= gradient_editor::gradient_editor(
                u,
                ("color_key", id.0),
                &mut e.color_over_lifetime,
            );
        }
        M::AlphaOverLife => {
            c |= curve_graph::curve_editor_along(
                u,
                ("pe_alpha_curve", id.0),
                &mut e.alpha_over_lifetime,
                KeyAxis::Age,
            );
        }
        M::Sprite => c |= sprite_rows(u, id, e, ctx),
        M::Mesh => c |= parts::mesh_body(u, id, e, ctx),
        M::Trails => c |= parts::trails_body(u, id, &mut e.trails, ctx),
        M::Lights => {
            let max = e.max_particles_clamped();
            c |= parts::lights_body(u, &mut e.lights, max);
        }
        _ => {}
    }
    c
}

/// The Shape module: where particles start and which way they head.
fn shape_rows(u: &mut Ui, id: EntityId, e: &mut ParticleEmitter) -> bool {
    let mut c = false;
    let mut si = shape_index(&e.shape);
    if widgets::combo_row(u, "Shape", ("pe_shape", id.0), &mut si, &SHAPES) {
        e.shape = shape_from_index(si, &e.shape);
        c = true;
    }
    match &mut e.shape {
        EmitterShape::Point => {}
        EmitterShape::Sphere { radius, surface } => {
            c |= widgets::f32_row(u, "Radius", radius, 0.01, 0.0..=1e4);
            c |= widgets::bool_row(u, "Surface only", surface);
        }
        EmitterShape::Cone { angle, radius } => {
            c |= row_with_tip(
                u,
                "Angle",
                Some("Half angle around the entity's up (+Y) axis; 0 = straight up."),
                |u| {
                    widgets::add_slider(u, egui::Slider::new(angle, 0.0..=180.0).suffix("°"))
                        .changed()
                },
            );
            c |= widgets::f32_row(u, "Radius", radius, 0.01, 0.0..=1e4);
        }
        EmitterShape::Box { half_extents } => {
            c |= widgets::vec3_row(u, "Half size", half_extents, 0.01);
        }
    }
    c |= row_with_tip(
        u,
        "Spread",
        Some("Blend each direction towards a random one (0 = the shape's direction, 1 = any)."),
        |u| {
            widgets::add_slider(u, egui::Slider::new(&mut e.direction_randomness, 0.0..=1.0))
                .changed()
        },
    );
    c
}

/// The Start Color module: colour, a second colour to pick between, HDR intensity.
fn color_rows(u: &mut Ui, e: &mut ParticleEmitter) -> bool {
    let mut c = widgets::color4_row(u, "Color", &mut e.color);
    let mut two = e.color_alt.is_some();
    if row_with_tip(
        u,
        "Random between",
        Some("Pick each particle's colour between Color and a second colour."),
        |u| widgets::checkbox(u, &mut two).changed(),
    ) {
        e.color_alt = two.then_some(e.color);
        c = true;
    }
    if let Some(alt) = &mut e.color_alt {
        c |= widgets::color4_row(u, "Second color", alt);
    }
    c |= row_with_tip(
        u,
        "Intensity",
        Some("HDR brightness multiplier (values above 1 bloom)."),
        |u| widgets::drag_f32(u, &mut e.intensity, 0.05, 0.0..=1000.0).changed(),
    );
    c |= row_with_tip(
        u,
        "Exposure weight",
        Some(
            "How much the scene's exposure brightens the particles. 1: physical, like a lamp (a night exposure blows a bright fire out to white). 0: the same on screen at any exposure. Fire and magic read well at about 0.2.",
        ),
        |u| widgets::drag_f32(u, &mut e.exposure_weight, 0.01, 0.0..=1.0).changed(),
    );
    c
}

/// The Sprite Renderer module: texture, flipbook, blending, soft fade and lighting.
fn sprite_rows(u: &mut Ui, id: EntityId, e: &mut ParticleEmitter, ctx: &mut FieldCtx<'_>) -> bool {
    let mut c = false;
    if e.active_mesh().is_some() {
        widgets::hint(
            u,
            "The Mesh Renderer draws these particles instead of billboards.",
        );
    }
    c |= row_with_tip(
        u,
        "Texture",
        Some("Particle image (white = tinted by the colour). Empty: a soft round dot."),
        |u| {
            reflect::asset_field(
                u,
                ("pe_tex", id.0),
                &mut e.texture,
                &[".png", ".jpg", ".jpeg"],
                ctx,
            )
        },
    );
    let mut bi = builtin_index(e.texture.as_deref());
    if row_with_tip(
        u,
        "Built-in",
        Some(
            "Textures the engine generates (no file needed): soft glow, smoke, an animated flame flipbook, spark, dust.",
        ),
        |u| widgets::combo(u, ("pe_builtin", id.0), &mut bi, &BUILTIN_CHOICES),
    ) {
        c |= apply_builtin(e, bi);
    }
    if e.texture.is_some() {
        c |= row_with_tip(
            u,
            "Flipbook",
            Some("Columns × rows of animation frames in the texture."),
            |u| {
                let a = u
                    .add(egui::DragValue::new(&mut e.flipbook.columns).range(1..=MAX_FLIPBOOK_EDGE))
                    .changed();
                u.label("×");
                let b = u
                    .add(egui::DragValue::new(&mut e.flipbook.rows).range(1..=MAX_FLIPBOOK_EDGE))
                    .changed();
                a | b
            },
        );
        if e.flipbook.frame_count() > 1 {
            c |= row_with_tip(
                u,
                "Frame rate",
                Some("Frames per second; 0 plays the sheet once over each particle's life."),
                |u| widgets::drag_f32(u, &mut e.flipbook.fps, 0.5, 0.0..=240.0).changed(),
            );
            c |= widgets::bool_row(u, "Random start frame", &mut e.flipbook.random_start);
        }
    }
    let mut bi = usize::from(e.blend == ParticleBlend::Alpha);
    if row_with_tip(
        u,
        "Blend",
        Some(
            "Additive: light adds up (fire, sparks). Alpha: covers what is behind (smoke, dust); sorted back to front.",
        ),
        |u| widgets::combo(u, ("pe_blend", id.0), &mut bi, &["Additive", "Alpha"]),
    ) {
        e.blend = if bi == 1 {
            ParticleBlend::Alpha
        } else {
            ParticleBlend::Additive
        };
        c = true;
    }
    c |= row_with_tip(
        u,
        "Soft fade",
        Some(
            "Soft particles: fade out over this distance (metres) in front of the surface behind them, hiding hard lines where they cut into geometry. 0 = off.",
        ),
        |u| widgets::drag_f32(u, &mut e.soft_distance, 0.01, 0.0..=100.0).changed(),
    );
    c |= row_with_tip(
        u,
        "Lit",
        Some(
            "How much scene light (sky, sun with shadows, lamps) shades the particles: 0 = self-lit (fire, sparks), 1 = fully lit (smoke, dust).",
        ),
        |u| {
            u.spacing_mut().slider_width = (u.available_width() - 72.0).max(40.0);
            widgets::add_slider(u, egui::Slider::new(&mut e.lit, 0.0..=1.0).max_decimals(2))
                .changed()
        },
    );
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::particle_modules::{ForceModule, SpeedLimitModule};

    fn kinds(e: &ParticleEmitter) -> Vec<&'static str> {
        e.module_stack()
            .iter()
            .map(|s| s.module.info().id)
            .collect()
    }

    #[test]
    fn edits_add_move_switch_and_remove() {
        let mut e = ParticleEmitter {
            gravity: Vec3::new(0.0, -9.81, 0.0),
            ..ParticleEmitter::default()
        };
        let added = apply_stack_edit(
            &mut e,
            StackEdit::Add(ParticleModule::Force(ForceModule::default())),
        )
        .unwrap()
        .unwrap();
        assert_eq!(kinds(&e)[added], "force");
        let gravity = kinds(&e).iter().position(|k| *k == "gravity").unwrap();
        let stack = e.module_stack();
        assert_eq!(stage_neighbour(&stack, added, true), Some(gravity));
        apply_stack_edit(
            &mut e,
            StackEdit::Move {
                from: added,
                to: gravity,
            },
        )
        .unwrap();
        assert_eq!(kinds(&e)[gravity], "force");
        apply_stack_edit(&mut e, StackEdit::Enable(gravity, false)).unwrap();
        assert!(!e.module_stack()[gravity].enabled);
        apply_stack_edit(&mut e, StackEdit::Remove(gravity)).unwrap();
        assert!(!kinds(&e).contains(&"force"));
        let shape = kinds(&e).iter().position(|k| *k == "shape").unwrap();
        assert!(apply_stack_edit(&mut e, StackEdit::Remove(shape)).is_err());
        assert!(apply_stack_edit(&mut e, StackEdit::Add(ParticleModule::Gravity)).is_err());
    }

    #[test]
    fn neighbours_stay_in_the_stage() {
        let e = ParticleEmitter::default();
        let stack = e.module_stack();
        let k: Vec<_> = stack.iter().map(|s| s.module.info().id).collect();
        let shape = k.iter().position(|x| *x == "shape").unwrap();
        assert_eq!(stage_neighbour(&stack, shape, true), None, "first of Spawn");
        assert_eq!(stage_neighbour(&stack, shape, false), Some(shape + 1));
        let last = stack.len() - 1;
        assert_eq!(stage_neighbour(&stack, last, false), None);
        assert_eq!(stage_neighbour(&stack, 999, true), None);
    }

    /// Dragging drag to 0 on an emitter without a saved stack keeps the Drag card (the
    /// stack is saved), and an edit that changes nothing structural writes no stack.
    #[test]
    fn cards_do_not_vanish_while_their_value_passes_zero() {
        let mut e = ParticleEmitter {
            drag: 0.5,
            ..ParticleEmitter::default()
        };
        let shown = e.module_stack();
        e.drag = 0.6;
        keep_stack(&mut e, &shown);
        assert!(e.modules.is_empty(), "nothing structural changed");
        e.drag = 0.0;
        keep_stack(&mut e, &shown);
        assert!(kinds(&e).contains(&"drag"));
        assert!(e.has_plain_stack(), "still the classic pipeline");
    }

    #[test]
    fn summaries_say_the_value_that_matters() {
        let mut e = ParticleEmitter {
            rate: 45.0,
            drag: 0.25,
            intensity: 2.5,
            shape: EmitterShape::Cone {
                angle: 6.0,
                radius: 0.1,
            },
            speed: FloatRange::new(0.35, 0.8),
            lifetime: FloatRange::constant(2.0),
            texture: Some(BuiltinParticleTexture::Flame.path()),
            ..ParticleEmitter::default()
        };
        assert_eq!(module_summary(&e, &ParticleModule::SpawnRate), "45 /s");
        assert_eq!(module_summary(&e, &ParticleModule::Shape), "Cone 6°");
        assert_eq!(
            module_summary(&e, &ParticleModule::Velocity),
            "0.35–0.8 m/s"
        );
        assert_eq!(module_summary(&e, &ParticleModule::Lifetime), "2 s");
        assert_eq!(module_summary(&e, &ParticleModule::Drag), "0.25");
        assert_eq!(module_summary(&e, &ParticleModule::Color), "×2.5");
        assert_eq!(
            module_summary(&e, &ParticleModule::Sprite),
            "Flame (flipbook)"
        );
        e.texture = Some("textures/fx/ember.png".into());
        assert_eq!(module_summary(&e, &ParticleModule::Sprite), "ember.png");
        e.texture = None;
        assert_eq!(module_summary(&e, &ParticleModule::Sprite), "soft dot");
        let limit = ParticleModule::SpeedLimit(SpeedLimitModule { max_speed: 3.0 });
        assert_eq!(module_summary(&e, &limit), "3 m/s");
        assert_eq!(num(-0.001), "0");
        e.rotation = FloatRange::new(-8.0, 8.0);
        assert_eq!(module_summary(&e, &ParticleModule::Rotation), "-8 – 8°");
        // Every kind has a summary function (no panic on an empty emitter).
        for m in ParticleModule::catalog() {
            let _ = module_summary(&ParticleEmitter::default(), &m);
        }
    }
}
