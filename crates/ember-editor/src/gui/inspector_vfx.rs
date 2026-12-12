//! Inspector sections for particle emitters and level of detail.
//!
//! Both components get hand-made editors instead of the generic JSON form: an emitter has
//! ranges, curves, gradients and shapes that are unreadable as raw fields, and a LOD's level
//! list needs mesh pickers. The sections edit a typed copy of the component's JSON (the
//! inspector stores it back, so undo, multi-selection and prefab overrides work as for any
//! other component). The preview controls are not edits: they act on the live particle
//! preview (or the running game) through [`EditorCore::particle_control`], and the LOD
//! preview is a transient editor override ([`EditorCore::set_lod_preview`]), so the caller
//! applies them after the edit. The small decisions (where a new key goes, what a new LOD
//! level starts with, status texts, level choices) are plain functions with unit tests.

use egui::{RichText, Ui};
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::lod::{MAX_LOD_FADE_TIME, MAX_LOD_LEVELS, default_screen_size};
use ember_runtime::core::particles::{
    BuiltinParticleTexture, CurveKey, GradientKey, MAX_BURST_COUNT, MAX_BURST_CYCLES, MAX_BURSTS,
    MAX_CURVE_KEYS, MAX_FLIPBOOK_EDGE, MAX_GPU_PARTICLES, MAX_LIFETIME, MAX_NOISE_OCTAVES,
    MAX_PARTICLES, MAX_RATE,
};
use ember_runtime::core::{
    EmitterShape, EntityId, FloatRange, Lod, LodChoice, LodLevel, MeshRenderer, MeshSource,
    ParticleBlend, ParticleBurst, ParticleCurve, ParticleEmitter, ParticleGradient, Primitive,
    SimulationSpace,
};
use ember_runtime::particles::ParticleState;
use serde_json::Value as Json;

use super::curve_graph::KeyAxis;
use super::icons;
use super::reflect::{self, FieldCtx};
use super::theme::PALETTE;
use super::widgets::{self, row, row_with_tip};
use crate::core::{EditorCore, ParticleAction};

/// Choices of a level combo: "Automatic", then one entry per level (0 = the mesh
/// renderer's mesh) labelled with `prefix`.
pub fn level_options(levels: usize, prefix: &str) -> Vec<String> {
    let mut options = vec!["Automatic".to_string()];
    options.extend((0..=levels).map(|i| format!("{prefix} LOD {i}")));
    options
}

/// Combo index of an optional level ([`level_options`]); out-of-range levels show the
/// coarsest.
pub fn level_index(level: Option<u32>, levels: usize) -> usize {
    level.map_or(0, |l| (l as usize).min(levels) + 1)
}

/// The optional level of a combo index ([`level_options`]).
pub fn index_level(index: usize) -> Option<u32> {
    index.checked_sub(1).and_then(|l| u32::try_from(l).ok())
}

/// The egui temp-data key under which the viewport stores `(entity, LOD drawn)` for the
/// primary selection after each frame (the inspector shows it).
pub fn lod_drawn_key() -> egui::Id {
    egui::Id::unique("ember_lod_drawn")
}

/// Shape names in [`shape_index`] order.
const SHAPES: [&str; 4] = ["Point", "Sphere", "Cone", "Box"];

/// Index of `shape` in [`SHAPES`].
pub fn shape_index(shape: &EmitterShape) -> usize {
    match shape {
        EmitterShape::Point => 0,
        EmitterShape::Sphere { .. } => 1,
        EmitterShape::Cone { .. } => 2,
        EmitterShape::Box { .. } => 3,
    }
}

/// The shape chosen at index `i`, keeping the current shape's size where it carries over
/// (a sphere's radius becomes the cone's disc radius and the box's half size).
pub fn shape_from_index(i: usize, current: &EmitterShape) -> EmitterShape {
    let size = match current {
        EmitterShape::Point => 0.5,
        EmitterShape::Sphere { radius, .. } | EmitterShape::Cone { radius, .. } => *radius,
        EmitterShape::Box { half_extents } => half_extents.max_element(),
    };
    let size = if size.is_finite() && size > 0.0 {
        size
    } else {
        0.5
    };
    match i {
        0 => EmitterShape::Point,
        1 => EmitterShape::Sphere {
            radius: size,
            surface: false,
        },
        2 => EmitterShape::Cone {
            angle: 25.0,
            radius: size,
        },
        _ => EmitterShape::Box {
            half_extents: Vec3::splat(size),
        },
    }
}

/// Where a new key goes: the middle of the widest gap between the keys' times (with the
/// ends 0 and 1 counted), so repeated adds spread out.
pub fn new_key_time(times: &[f32]) -> f32 {
    let mut ts: Vec<f32> = times
        .iter()
        .copied()
        .filter(|t| t.is_finite())
        .map(|t| t.clamp(0.0, 1.0))
        .collect();
    ts.push(0.0);
    ts.push(1.0);
    ts.sort_by(f32::total_cmp);
    let mut best = (0.0, 0.5);
    for w in ts.windows(2) {
        let gap = w[1] - w[0];
        if gap > best.0 {
            best = (gap, (w[0] + w[1]) * 0.5);
        }
    }
    best.1
}

/// Adds a key to `curve` on its current shape (the value it evaluates to there). Returns
/// false when the curve already has [`MAX_CURVE_KEYS`] keys.
pub fn add_curve_key(curve: &mut ParticleCurve) -> bool {
    if curve.keys.len() >= MAX_CURVE_KEYS {
        return false;
    }
    let times: Vec<f32> = curve.keys.iter().map(|k| k.t).collect();
    let t = new_key_time(&times);
    let value = curve.evaluate(t);
    curve.keys.push(CurveKey { t, value });
    sort_curve(curve);
    true
}

/// Adds a key to `gradient` with the colour it shows there. Returns false when it already
/// has [`MAX_CURVE_KEYS`] keys.
pub fn add_gradient_key(gradient: &mut ParticleGradient) -> bool {
    if gradient.keys.len() >= MAX_CURVE_KEYS {
        return false;
    }
    let times: Vec<f32> = gradient.keys.iter().map(|k| k.t).collect();
    let t = new_key_time(&times);
    let color = gradient.evaluate(t);
    gradient.keys.push(GradientKey { t, color });
    sort_gradient(gradient);
    true
}

/// Keeps a curve's keys in ascending time (stable, so equal times keep their order).
pub fn sort_curve(curve: &mut ParticleCurve) {
    curve.keys.sort_by(|a, b| a.t.total_cmp(&b.t));
}

/// Keeps a gradient's keys in ascending time.
pub fn sort_gradient(gradient: &mut ParticleGradient) {
    gradient.keys.sort_by(|a, b| a.t.total_cmp(&b.t));
}

/// The emitter status line: live particles, the cap and what the emitter is doing.
pub fn status_text(state: Option<&ParticleState>, max: u32, preview: bool) -> String {
    let (count, what) = match state {
        None if preview => (0, "waiting for the preview"),
        None => (0, "not simulated"),
        Some(s) if s.is_playing() => (s.live_count(), "playing"),
        Some(s) if s.is_stopped() => (s.live_count(), "stopped"),
        Some(s) if s.live_count() == 0 => (0, "finished"),
        Some(s) => (s.live_count(), "finishing"),
    };
    let gpu = if state.is_some_and(ParticleState::on_gpu) {
        " · GPU"
    } else {
        ""
    };
    format!("{count} / {max} particles · {what}{gpu}")
}

/// What the "Simulate on GPU" row says under the checkbox: why the CPU simulates an emitter
/// that asks for the GPU (`allowed`: whether this host draws on a GPU), or `None`.
pub fn gpu_hint(e: &ParticleEmitter, allowed: bool) -> Option<String> {
    if !e.gpu {
        return None;
    }
    if let Some(reason) = e.gpu_unsupported_reason() {
        return Some(format!(
            "Simulated on the CPU: the GPU path has no {reason}."
        ));
    }
    (!allowed).then(|| "Simulated on the CPU here (no viewport draws it).".to_string())
}

/// A new coarser level for `lod`: the previous level's mesh (or `lod0`) and half its
/// threshold. Returns false at [`MAX_LOD_LEVELS`].
pub fn add_lod_level(lod: &mut Lod, lod0: &MeshSource) -> bool {
    if lod.levels.len() >= MAX_LOD_LEVELS {
        return false;
    }
    let (mesh, screen_size) = match lod.levels.last() {
        Some(last) => (last.mesh.clone(), last.screen_size * 0.5),
        None => (lod0.clone(), default_screen_size(1)),
    };
    let screen_size = if screen_size.is_finite() && screen_size >= 0.0 {
        screen_size
    } else {
        default_screen_size(lod.levels.len() + 1)
    };
    lod.levels.push(LodLevel { mesh, screen_size });
    true
}

/// "LOD 1", "culled" or "not drawn yet" for the level the viewport drew.
pub fn lod_choice_text(choice: Option<LodChoice>) -> String {
    match choice {
        Some(LodChoice::Level(i)) => format!("LOD {i}"),
        Some(LodChoice::Culled) => "culled".to_string(),
        None => "not drawn yet".to_string(),
    }
}

/// A `min .. max` row of two drag values.
fn range_row(
    u: &mut Ui,
    label: &str,
    tip: &str,
    r: &mut FloatRange,
    speed: f64,
    bounds: std::ops::RangeInclusive<f32>,
) -> bool {
    row_with_tip(u, label, Some(tip), |u| {
        let a = widgets::drag_f32(u, &mut r.min, speed, bounds.clone()).changed();
        u.label(RichText::new("..").color(PALETTE.text_dim));
        let b = widgets::drag_f32(u, &mut r.max, speed, bounds).changed();
        a | b
    })
}

/// A section heading inside a card.
/// A section heading inside a component card.
pub(super) fn heading(u: &mut Ui, icon: &str, text: &str) {
    u.add_space(4.0);
    u.label(RichText::new(format!("{icon}  {text}")).color(PALETTE.text_dim));
}

/// The preview strip: status and play/stop/restart/burst/clear buttons. Returns the
/// control the user clicked.
fn preview_strip(
    u: &mut Ui,
    core: &EditorCore,
    id: EntityId,
    e: &ParticleEmitter,
) -> Option<ParticleAction> {
    let world = core.active_world();
    let state = world.get::<ParticleState>(id);
    let preview = !core.is_playing() && core.particle_preview_enabled();
    let max = e.capacity(state.as_deref().is_some_and(ParticleState::on_gpu));
    let status = status_text(state.as_deref(), max, preview);
    let playing = state.as_deref().is_some_and(ParticleState::is_playing);
    drop(state);
    let mut action = None;
    u.horizontal_wrapped(|u| {
        if widgets::icon_text_button(u, icons::ARROW_CLOCKWISE, "Restart")
            .on_hover_text("Clear the particles and play the effect from its start")
            .clicked()
        {
            action = Some(ParticleAction::Restart);
        }
        let (icon, text, a) = if playing {
            (icons::STOP, "Stop", ParticleAction::Stop)
        } else {
            (icons::PLAY, "Play", ParticleAction::Play)
        };
        if widgets::icon_text_button(u, icon, text).clicked() {
            action = Some(a);
        }
        let key = u.make_persistent_id(("burst_count", id.0));
        let mut count: u32 = u.data_mut(|d| d.get_temp(key)).unwrap_or(20);
        if widgets::icon_text_button(u, icons::SPARKLE, "Burst")
            .on_hover_text("Emit this many particles at once")
            .clicked()
        {
            action = Some(ParticleAction::Burst(count.min(MAX_BURST_COUNT)));
        }
        widgets::number(
            u,
            egui::DragValue::new(&mut count).range(1..=MAX_BURST_COUNT),
        );
        u.data_mut(|d| d.insert_temp(key, count));
        if widgets::icon_button(u, icons::TRASH, "Remove the live particles").clicked() {
            action = Some(ParticleAction::Clear);
        }
    });
    u.label(RichText::new(status).color(PALETTE.text_dim).small());
    if !core.is_playing() && !core.particle_preview_enabled() {
        widgets::hint(
            u,
            "The live preview is off (View ▸ Particle Preview); these controls still step it.",
        );
    }
    action
}

/// The Particle Emitter section. `json` is the component's JSON (written back when
/// changed). Returns whether the component changed and the preview control clicked.
pub(super) fn particle_emitter_ui(
    u: &mut Ui,
    core: &EditorCore,
    id: EntityId,
    json: &mut Json,
    ctx: &mut FieldCtx<'_>,
) -> (bool, Option<ParticleAction>) {
    let Ok(mut e) = serde_json::from_value::<ParticleEmitter>(json.clone()) else {
        // Unreadable data: fall back to the raw fields so it can still be fixed.
        return (reflect::edit_object(u, "particle_emitter", json, ctx), None);
    };
    let action = preview_strip(u, core, id, &e);
    let mut c = false;

    heading(u, icons::TIMER, "Emission");
    c |= row_with_tip(
        u,
        "Play on start",
        Some("Start emitting when the game starts (otherwise a script calls play_particles)."),
        |u| widgets::checkbox(u, &mut e.play_on_start).changed(),
    );
    c |= widgets::bool_row(u, "Looping", &mut e.looping);
    c |= row_with_tip(
        u,
        "Duration",
        Some("Length of one emission cycle in seconds (bursts repeat per cycle)."),
        |u| widgets::drag_f32(u, &mut e.duration, 0.05, 0.01..=MAX_LIFETIME).changed(),
    );
    if e.looping {
        c |= row_with_tip(
            u,
            "Prewarm",
            Some("Start fully developed, as if the effect had already run one cycle."),
            |u| widgets::checkbox(u, &mut e.prewarm).changed(),
        );
    }
    c |= row_with_tip(
        u,
        "Start delay",
        Some("Seconds before the first particle."),
        |u| widgets::drag_f32(u, &mut e.start_delay, 0.05, 0.0..=MAX_LIFETIME).changed(),
    );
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
    c |= row_with_tip(
        u,
        "Max particles",
        Some(
            "Hard cap of live particles (memory is reserved for this many). Up to 100 000 on the CPU, about a million on the GPU.",
        ),
        |u| {
            let cap = if e.gpu {
                MAX_GPU_PARTICLES
            } else {
                MAX_PARTICLES
            };
            widgets::number(u, egui::DragValue::new(&mut e.max_particles).range(1..=cap)).changed()
        },
    );
    // Disabled (not hidden) while a CPU-only module is on; still switchable off.
    let reason = e.gpu_unsupported_reason();
    let tip = match reason {
        Some(r) => format!("Not available with {r} (the GPU path has none)."),
        None => "Simulate the particles in a compute shader: hundreds of thousands per \
                 emitter. Headless runs still simulate on the CPU."
            .to_string(),
    };
    c |= row_with_tip(u, "Simulate on GPU", Some(&tip), |u| {
        u.add_enabled_ui(e.gpu || reason.is_none(), |u| {
            widgets::checkbox(u, &mut e.gpu).changed()
        })
        .inner
    });
    if let Some(hint) = gpu_hint(&e, core.gpu_particles()) {
        widgets::hint(u, &hint);
    }
    c |= bursts_editor(u, id, &mut e.bursts);

    heading(u, icons::CIRCLE_HALF, "Shape");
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

    heading(u, icons::SPARKLE, "Particles");
    c |= range_row(
        u,
        "Lifetime",
        "Seconds each particle lives (picked per particle).",
        &mut e.lifetime,
        0.01,
        0.01..=MAX_LIFETIME,
    );
    c |= range_row(
        u,
        "Speed",
        "Initial speed in m/s.",
        &mut e.speed,
        0.05,
        -1e4..=1e4,
    );
    c |= range_row(
        u,
        "Size",
        "Billboard edge length in metres.",
        &mut e.size,
        0.01,
        0.0..=1e4,
    );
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
    egui::CollapsingHeader::new(RichText::new("Size over lifetime").color(PALETTE.text_dim))
        .id_salt(("pe_size_curve", id.0))
        .show(u, |u| {
            c |= super::curve_graph::curve_editor(u, ("size_key", id.0), &mut e.size_over_lifetime);
        });
    c |= curve_section(
        u,
        "Speed over lifetime",
        ("pe_speed_curve", id.0),
        &mut e.speed_over_lifetime,
        KeyAxis::Age,
    );
    c |= curve_section(
        u,
        "Spin over lifetime",
        ("pe_spin_curve", id.0),
        &mut e.spin_over_lifetime,
        KeyAxis::Age,
    );

    heading(u, icons::PALETTE, "Colour");
    c |= widgets::color4_row(u, "Color", &mut e.color);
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
    egui::CollapsingHeader::new(RichText::new("Color over lifetime").color(PALETTE.text_dim))
        .id_salt(("pe_color_grad", id.0))
        .show(u, |u| {
            c |= super::gradient_editor::gradient_editor(
                u,
                ("color_key", id.0),
                &mut e.color_over_lifetime,
            );
        });
    c |= curve_section(
        u,
        "Opacity over lifetime",
        ("pe_alpha_curve", id.0),
        &mut e.alpha_over_lifetime,
        KeyAxis::Age,
    );

    heading(u, icons::WIND, "Forces");
    c |= row_with_tip(
        u,
        "Gravity",
        Some(
            "Acceleration in m/s² in world space (e.g. 0, -9.81, 0; positive Y rises like smoke).",
        ),
        |u| widgets::vec3_fields(u, &mut e.gravity, 0.05),
    );
    c |= row_with_tip(
        u,
        "Drag",
        Some("Velocity lost per second (air resistance)."),
        |u| widgets::drag_f32(u, &mut e.drag, 0.01, 0.0..=100.0).changed(),
    );
    c |= row_with_tip(
        u,
        "Turbulence",
        Some(
            "Strength (m/s²) of a smooth random force field that makes smoke curl and dust swirl. 0 = off.",
        ),
        |u| widgets::drag_f32(u, &mut e.noise.strength, 0.05, 0.0..=1000.0).changed(),
    );
    if e.noise.active() {
        c |= row_with_tip(
            u,
            "Frequency",
            Some("Swirls per metre: low = broad, slow curls; high = fine jitter."),
            |u| widgets::drag_f32(u, &mut e.noise.frequency, 0.02, 0.0..=100.0).changed(),
        );
        c |= row_with_tip(
            u,
            "Change speed",
            Some("How fast the field itself changes over time."),
            |u| widgets::drag_f32(u, &mut e.noise.scroll, 0.02, 0.0..=100.0).changed(),
        );
        c |= row_with_tip(
            u,
            "Detail",
            Some("Layers of finer swirls on top of the broad ones."),
            |u| {
                widgets::add_slider(
                    u,
                    egui::Slider::new(&mut e.noise.octaves, 1..=MAX_NOISE_OCTAVES),
                )
                .changed()
            },
        );
    }

    heading(u, icons::IMAGE, "Rendering");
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
        c |= apply_builtin(&mut e, bi);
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
    let mut sp = usize::from(e.space == SimulationSpace::Local);
    if row_with_tip(
        u,
        "Space",
        Some(
            "World: particles stay where they were emitted (trails). Local: they move with the entity.",
        ),
        |u| widgets::combo(u, ("pe_space", id.0), &mut sp, &["World", "Local"]),
    ) {
        e.space = if sp == 1 {
            SimulationSpace::Local
        } else {
            SimulationSpace::World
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

    let layers = &core.manifest.simulation.collision_layers;
    c |= super::inspector_particles::mesh_and_trails_ui(u, id, &mut e, layers, ctx);

    heading(u, icons::GEAR, "Advanced");
    c |= row_with_tip(
        u,
        "Seed",
        Some("Random seed; the same seed replays the same effect. 0 derives one from the entity."),
        |u| widgets::number(u, egui::DragValue::new(&mut e.seed)).changed(),
    );
    c |= row_with_tip(
        u,
        "Ignore pause",
        Some("Simulate on real time while the game is paused (time scale 0), e.g. for menus."),
        |u| widgets::checkbox(u, &mut e.unscaled_time).changed(),
    );

    if c && let Ok(v) = serde_json::to_value(&e) {
        *json = v;
    }
    (c, action)
}

/// A collapsible curve editor for a multiplier curve (no keys = 1), with a hint when the
/// curve is unused.
fn curve_section(
    u: &mut Ui,
    title: &str,
    salt: (&str, u64),
    curve: &mut ParticleCurve,
    axis: KeyAxis,
) -> bool {
    let mut c = false;
    let label = if curve.keys.is_empty() {
        format!("{title}  (off)")
    } else {
        title.to_string()
    };
    egui::CollapsingHeader::new(RichText::new(label).color(PALETTE.text_dim))
        .id_salt(salt)
        .show(u, |u| {
            c |= super::curve_graph::curve_editor_along(u, salt, curve, axis);
            if !curve.keys.is_empty()
                && u.small_button("Turn off")
                    .on_hover_text("Remove every key (the multiplier is 1 again).")
                    .clicked()
            {
                curve.keys.clear();
                c = true;
            }
        });
    c
}

/// Choices of the Built-in texture combo: "None", then every built-in texture.
pub const BUILTIN_CHOICES: [&str; 1 + BuiltinParticleTexture::ALL.len()] = [
    "None (a file or the soft dot)",
    "Soft glow",
    "Smoke puff",
    "Flame (flipbook)",
    "Spark",
    "Dust speck",
];

/// The [`BUILTIN_CHOICES`] index of a texture reference (0: not a built-in texture).
#[must_use]
pub fn builtin_index(texture: Option<&str>) -> usize {
    texture
        .and_then(BuiltinParticleTexture::from_path)
        .and_then(|b| BuiltinParticleTexture::ALL.iter().position(|x| *x == b))
        .map_or(0, |i| i + 1)
}

/// Applies the Built-in combo's choice `index`: the texture reference and its flipbook
/// layout (an animated flipbook gets a frame rate and random start frames when it had
/// none). Choosing "None" clears a built-in texture and leaves a file alone. Returns
/// whether anything changed.
pub fn apply_builtin(e: &mut ParticleEmitter, index: usize) -> bool {
    let before = e.clone();
    let was_builtin = e
        .texture
        .as_deref()
        .and_then(BuiltinParticleTexture::from_path);
    match index
        .checked_sub(1)
        .and_then(|i| BuiltinParticleTexture::ALL.get(i))
    {
        Some(b) => {
            e.texture = Some(b.path());
            let (columns, rows) = b.grid();
            e.flipbook.columns = columns;
            e.flipbook.rows = rows;
            if columns * rows > 1 && e.flipbook.fps == 0.0 {
                e.flipbook.fps = 18.0;
                e.flipbook.random_start = true;
            }
        }
        None => {
            if was_builtin.is_some() {
                e.texture = None;
                e.flipbook = ember_runtime::core::Flipbook::default();
            }
        }
    }
    *e != before
}

/// The burst list: time, count, cycles and interval per burst.
fn bursts_editor(u: &mut Ui, id: EntityId, bursts: &mut Vec<ParticleBurst>) -> bool {
    let mut c = false;
    let mut remove = None;
    for (i, b) in bursts.iter_mut().enumerate() {
        u.push_id(("burst", id.0, i), |u| {
            row_with_tip(
                u,
                &format!("Burst {}", i + 1),
                Some("Time in the cycle (s), particle count, repeats per cycle (1 to 1000) and seconds between repeats."),
                |u| {
                    c |= widgets::drag_f32(u, &mut b.time, 0.01, 0.0..=MAX_LIFETIME)
                        .on_hover_text("Time in the cycle (s)")
                        .changed();
                    c |= u
                        .add(egui::DragValue::new(&mut b.count).range(0..=MAX_BURST_COUNT))
                        .on_hover_text("Particles")
                        .changed();
                    c |= u
                        .add(
                            egui::DragValue::new(&mut b.cycles)
                                .range(1..=MAX_BURST_CYCLES)
                                .prefix("×"),
                        )
                        .on_hover_text("Repeats per cycle")
                        .changed();
                    c |= widgets::drag_f32(u, &mut b.interval, 0.01, 0.0..=MAX_LIFETIME)
                        .on_hover_text("Seconds between repeats")
                        .changed();
                    if widgets::icon_button(u, icons::X, "Remove burst").clicked() {
                        remove = Some(i);
                    }
                },
            );
        });
    }
    if let Some(i) = remove {
        bursts.remove(i);
        c = true;
    }
    if bursts.len() < MAX_BURSTS
        && u.small_button(format!("{}  Burst", icons::PLUS))
            .on_hover_text("Emit a group of particles at a time in each cycle")
            .clicked()
    {
        bursts.push(ParticleBurst::default());
        c = true;
    }
    c
}

/// Mesh source picker (of a LOD level or mesh particles): a primitive or a model node.
pub(super) fn mesh_source_ui(
    u: &mut Ui,
    salt: (u64, usize),
    mesh: &mut MeshSource,
    ctx: &mut FieldCtx<'_>,
) -> bool {
    let mut c = false;
    let mut kind = usize::from(matches!(mesh, MeshSource::Gltf { .. }));
    if widgets::combo_row(
        u,
        "Mesh",
        ("lod_kind", salt),
        &mut kind,
        &["Primitive", "Model"],
    ) {
        *mesh = if kind == 1 {
            MeshSource::Gltf {
                path: String::new(),
                node: 0,
            }
        } else {
            MeshSource::Primitive(Primitive::Cube)
        };
        c = true;
    }
    match mesh {
        MeshSource::Primitive(p) => {
            let names: Vec<&str> = Primitive::ALL
                .iter()
                .map(|p| super::inspector::primitive_name(*p))
                .collect();
            let mut idx = Primitive::ALL.iter().position(|x| x == p).unwrap_or(0);
            if widgets::combo_row(u, "Primitive", ("lod_prim", salt), &mut idx, &names) {
                *p = Primitive::ALL[idx];
                c = true;
            }
        }
        MeshSource::Gltf { path, node } => {
            let mut v = (!path.is_empty()).then(|| path.clone());
            if row(u, "Model", |u| {
                reflect::asset_field(u, ("lod_model", salt), &mut v, &[".glb", ".gltf"], ctx)
            }) {
                *path = v.unwrap_or_default();
                c = true;
            }
            c |= row_with_tip(
                u,
                "Node",
                Some("Index of the glTF node whose mesh this level draws."),
                |u| widgets::number(u, egui::DragValue::new(node).range(0..=65_535)).changed(),
            );
        }
        #[allow(unreachable_patterns)]
        _ => {}
    }
    c
}

/// The LOD section. `json` is the component's JSON (written back when changed). Returns
/// whether it changed, and a new editor preview level when the user picked one (`Some(None)`
/// for automatic).
pub(super) fn lod_ui(
    u: &mut Ui,
    core: &EditorCore,
    id: EntityId,
    json: &mut Json,
    ctx: &mut FieldCtx<'_>,
) -> (bool, Option<Option<u32>>) {
    let Ok(mut lod) = serde_json::from_value::<Lod>(json.clone()) else {
        return (reflect::edit_object(u, "lod", json, ctx), None);
    };
    let world = core.active_world();
    let lod0 = world.get::<MeshRenderer>(id).map(|m| m.mesh.clone());
    let drawn = u
        .data(|d| d.get_temp::<(EntityId, Option<LodChoice>)>(lod_drawn_key()))
        .filter(|(e, _)| *e == id)
        .and_then(|(_, c)| c);
    let distance = core.lod_camera_distance(id);
    u.label(
        RichText::new(format!(
            "Viewport draws {} · {distance:.1} m from the camera",
            lod_choice_text(drawn)
        ))
        .color(PALETTE.text_dim)
        .small(),
    );
    let Some(lod0) = lod0 else {
        widgets::hint(
            u,
            "Add a Mesh Renderer: its mesh is LOD 0 and its material applies to every level.",
        );
        return (false, None);
    };
    let mut preview = None;
    let options = level_options(lod.level_count(), "Show");
    let refs: Vec<&str> = options.iter().map(String::as_str).collect();
    let mut pi = level_index(core.lod_preview(id), lod.level_count());
    if row_with_tip(
        u,
        "Preview",
        Some("Show one level in the editor regardless of distance (not saved, not undoable)."),
        |u| widgets::combo(u, ("lod_preview", id.0), &mut pi, &refs),
    ) {
        preview = Some(index_level(pi));
    }
    let mut c = false;
    row(u, "LOD 0", |u| {
        u.label(
            RichText::new(match &lod0 {
                MeshSource::Primitive(p) => super::inspector::primitive_name(*p).to_string(),
                MeshSource::Gltf { path, node } => format!("{path} #{node}"),
                #[allow(unreachable_patterns)]
                _ => "mesh".to_string(),
            })
            .color(PALETTE.text),
        )
        .on_hover_text("The Mesh Renderer's own mesh, drawn when the object is large on screen.");
    });
    let mut remove = None;
    for (i, level) in lod.levels.iter_mut().enumerate() {
        u.push_id(("lod_level", id.0, i), |u| {
            heading(u, icons::STACK, &format!("LOD {}", i + 1));
            c |= mesh_source_ui(u, (id.0, i), &mut level.mesh, ctx);
            c |= row_with_tip(
                u,
                "Below size",
                Some("Used once the object covers less than this fraction of the view height."),
                |u| {
                    widgets::add_slider(
                        u,
                        egui::Slider::new(&mut level.screen_size, 0.0..=1.0)
                            .logarithmic(true)
                            .max_decimals(3),
                    )
                    .changed()
                },
            );
            if u.small_button(format!("{}  Remove level", icons::TRASH))
                .clicked()
            {
                remove = Some(i);
            }
        });
    }
    if let Some(i) = remove {
        lod.levels.remove(i);
        c = true;
    }
    if lod.levels.len() < MAX_LOD_LEVELS
        && u.small_button(format!("{}  Level", icons::PLUS)).clicked()
    {
        c |= add_lod_level(&mut lod, &lod0);
    }
    heading(u, icons::EYE_SLASH, "Culling");
    c |= row_with_tip(
        u,
        "Cull below size",
        Some(
            "Draw nothing once the object covers less than this fraction of the view (0 = never).",
        ),
        |u| {
            widgets::add_slider(
                u,
                egui::Slider::new(&mut lod.cull_screen_size, 0.0..=0.5)
                    .logarithmic(true)
                    .max_decimals(4),
            )
            .changed()
        },
    );
    c |= row_with_tip(
        u,
        "Cull distance",
        Some("Draw nothing beyond this distance in metres (0 = no limit)."),
        |u| widgets::drag_f32(u, &mut lod.cull_distance, 0.5, 0.0..=1e6).changed(),
    );
    c |= row_with_tip(
        u,
        "Hysteresis",
        Some(
            "How much larger an object must get before a finer level returns; stops flickering at a threshold.",
        ),
        |u| widgets::add_slider(u, egui::Slider::new(&mut lod.hysteresis, 0.0..=1.0)).changed(),
    );
    c |= row_with_tip(
        u,
        "Fade time",
        Some(
            "Seconds a level switch cross-fades over in the game view (both levels dithered); 0 switches instantly. Screenshots always switch instantly.",
        ),
        |u| widgets::drag_f32(u, &mut lod.fade_time, 0.01, 0.0..=MAX_LOD_FADE_TIME).changed(),
    );
    let options = level_options(lod.level_count(), "Always");
    let refs: Vec<&str> = options.iter().map(String::as_str).collect();
    let mut fi = level_index(lod.force_level, lod.level_count());
    if row_with_tip(
        u,
        "Force level",
        Some(
            "Always draw this level in the game too (saved with the scene). Use Preview to inspect levels.",
        ),
        |u| widgets::combo(u, ("lod_force", id.0), &mut fi, &refs),
    ) {
        lod.force_level = index_level(fi);
        c = true;
    }
    if c && let Ok(v) = serde_json::to_value(&lod) {
        *json = v;
    }
    (c, preview)
}

#[cfg(test)]
mod tests {
    use ember_runtime::core::glam::Vec4;

    use super::*;

    #[test]
    fn new_keys_fill_the_widest_gap() {
        assert_eq!(new_key_time(&[]), 0.5);
        assert_eq!(new_key_time(&[0.0, 1.0]), 0.5);
        assert_eq!(new_key_time(&[0.0, 0.2, 1.0]), 0.6);
        assert_eq!(new_key_time(&[0.5]), 0.25);
        assert_eq!(new_key_time(&[f32::NAN, 2.0]), 0.5);
    }

    #[test]
    fn added_keys_keep_the_shape_and_respect_the_cap() {
        let mut curve = ParticleCurve::from_keys(&[(0.0, 0.0), (1.0, 2.0)]);
        assert!(add_curve_key(&mut curve));
        assert_eq!(curve.keys.len(), 3);
        assert_eq!(curve.keys[1], CurveKey { t: 0.5, value: 1.0 });
        while add_curve_key(&mut curve) {}
        assert_eq!(curve.keys.len(), MAX_CURVE_KEYS);
        assert!(curve.keys.windows(2).all(|w| w[0].t <= w[1].t));

        let mut g = ParticleGradient::from_keys(&[(0.0, Vec4::ZERO), (1.0, Vec4::ONE)]);
        assert!(add_gradient_key(&mut g));
        assert!(g.keys[1].color.abs_diff_eq(Vec4::splat(0.5), 1e-6));
        let mut empty = ParticleGradient::default();
        assert!(add_gradient_key(&mut empty));
        assert_eq!(empty.keys[0].color, Vec4::ONE, "an empty gradient is white");
    }

    #[test]
    fn sorting_is_stable() {
        let mut curve = ParticleCurve::from_keys(&[(0.8, 1.0), (0.2, 2.0), (0.8, 3.0)]);
        sort_curve(&mut curve);
        let values: Vec<f32> = curve.keys.iter().map(|k| k.value).collect();
        assert_eq!(values, [2.0, 1.0, 3.0]);
    }

    #[test]
    fn shapes_switch_keeping_their_size() {
        let sphere = EmitterShape::Sphere {
            radius: 2.0,
            surface: true,
        };
        assert_eq!(shape_index(&sphere), 1);
        assert_eq!(
            shape_from_index(3, &sphere),
            EmitterShape::Box {
                half_extents: Vec3::splat(2.0)
            }
        );
        assert_eq!(
            shape_from_index(2, &EmitterShape::Point),
            EmitterShape::Cone {
                angle: 25.0,
                radius: 0.5
            }
        );
        let broken = EmitterShape::Sphere {
            radius: f32::NAN,
            surface: false,
        };
        assert_eq!(
            shape_from_index(1, &broken),
            EmitterShape::Sphere {
                radius: 0.5,
                surface: false
            }
        );
        for (i, name) in SHAPES.iter().enumerate() {
            let s = shape_from_index(i, &sphere);
            assert_eq!(shape_index(&s), i);
            assert!(s.name().eq_ignore_ascii_case(name));
        }
    }

    #[test]
    fn builtin_texture_choices_set_the_flipbook() {
        assert_eq!(BUILTIN_CHOICES.len(), BuiltinParticleTexture::ALL.len() + 1);
        for (i, b) in BuiltinParticleTexture::ALL.iter().enumerate() {
            assert_eq!(BUILTIN_CHOICES[i + 1], b.label());
        }
        let mut e = ParticleEmitter::default();
        assert_eq!(builtin_index(e.texture.as_deref()), 0);
        assert!(apply_builtin(&mut e, 3));
        assert_eq!(e.texture.as_deref(), Some("builtin:flame"));
        assert_eq!(e.flipbook.grid(), (4, 4));
        assert!(e.flipbook.fps > 0.0 && e.flipbook.random_start);
        assert_eq!(builtin_index(e.texture.as_deref()), 3);
        assert!(!apply_builtin(&mut e, 3), "same choice: no change");
        // Another built-in drops the flipbook grid but keeps a chosen frame rate.
        assert!(apply_builtin(&mut e, 2));
        assert_eq!(e.flipbook.grid(), (1, 1));
        // None clears a built-in texture, but leaves a project file alone.
        assert!(apply_builtin(&mut e, 0));
        assert_eq!(e.texture, None);
        e.texture = Some("textures/fx.png".into());
        assert!(!apply_builtin(&mut e, 0));
        assert_eq!(e.texture.as_deref(), Some("textures/fx.png"));
    }

    #[test]
    fn status_texts() {
        assert_eq!(
            status_text(None, 100, true),
            "0 / 100 particles · waiting for the preview"
        );
        assert_eq!(
            status_text(None, 100, false),
            "0 / 100 particles · not simulated"
        );
        let e = ParticleEmitter::default();
        let mut s = ParticleState::new(&e, EntityId(1), true);
        assert!(status_text(Some(&s), 5, false).ends_with("playing"));
        s.stop();
        assert!(status_text(Some(&s), 5, false).ends_with("stopped"));
    }

    #[test]
    fn gpu_hints_say_why_the_cpu_simulates() {
        let mut e = ParticleEmitter::default();
        assert_eq!(gpu_hint(&e, true), None);
        e.gpu = true;
        assert_eq!(gpu_hint(&e, true), None);
        assert!(gpu_hint(&e, false).unwrap().contains("no viewport"));
        e.trails.enabled = true;
        assert!(gpu_hint(&e, true).unwrap().contains("no trails"));
    }

    #[test]
    fn new_lod_levels_halve_the_threshold() {
        let mut lod = Lod::default();
        let cube = MeshSource::Primitive(Primitive::Cube);
        assert!(add_lod_level(&mut lod, &cube));
        assert_eq!(lod.levels[0].mesh, cube);
        assert_eq!(lod.levels[0].screen_size, 0.5);
        lod.levels[0].mesh = MeshSource::Primitive(Primitive::Sphere);
        assert!(add_lod_level(&mut lod, &cube));
        assert_eq!(lod.levels[1].mesh, MeshSource::Primitive(Primitive::Sphere));
        assert_eq!(lod.levels[1].screen_size, 0.25);
        lod.levels[1].screen_size = f32::NAN;
        assert!(add_lod_level(&mut lod, &cube));
        assert_eq!(lod.levels[2].screen_size, 0.125);
        while add_lod_level(&mut lod, &cube) {}
        assert_eq!(lod.levels.len(), MAX_LOD_LEVELS);
    }

    #[test]
    fn lod_choice_texts() {
        assert_eq!(lod_choice_text(Some(LodChoice::Level(2))), "LOD 2");
        assert_eq!(lod_choice_text(Some(LodChoice::Culled)), "culled");
        assert_eq!(lod_choice_text(None), "not drawn yet");
    }

    #[test]
    fn level_combos_map_levels_and_indices() {
        assert_eq!(
            level_options(2, "Show"),
            vec!["Automatic", "Show LOD 0", "Show LOD 1", "Show LOD 2"]
        );
        assert_eq!(level_index(None, 2), 0);
        assert_eq!(level_index(Some(0), 2), 1);
        assert_eq!(
            level_index(Some(9), 2),
            3,
            "out of range shows the coarsest"
        );
        assert_eq!(index_level(0), None);
        assert_eq!(index_level(3), Some(2));
        for l in 0..=2 {
            assert_eq!(index_level(level_index(Some(l), 2)), Some(l));
        }
    }
}
