//! The "Mesh particles", "Trails", "Lights", "Collision" and "Sub-emitters" parts of the
//! particle emitter inspector.
//!
//! All are optional, off by default, so each starts with one checkbox (or an empty list)
//! and only shows its settings once switched on: a beginner's emitter card stays as short
//! as before. They live apart from [`super::inspector_vfx`] (which lays out the
//! rest of the card and calls [`mesh_and_trails_ui`]) to keep that file about emission.
//! Choices that are not plain widgets (which rows a mode shows) are small functions with
//! unit tests.

use egui::{RichText, Ui};
use ember_runtime::core::particles::{
    CollisionPlane, MAX_COLLISION_PLANES, MAX_LIFETIME, MAX_PARTICLE_LIGHTS,
    MAX_PARTICLE_LIGHTS_PER_EMITTER, MAX_SUB_EMITTER_COUNT, MAX_SUB_EMITTERS, MAX_TRAIL_LENGTH,
    MAX_TRAIL_POINTS, MeshParticleAlign, ParticleCollision, ParticleLights, ParticleMesh,
    ParticleTrails, SubEmitter, SubEmitterTrigger, TrailMode, TrailTextureMode,
};
use ember_runtime::core::{EntityId, ParticleEmitter};

use super::icons;
use super::inspector_vfx::{heading, mesh_source_ui};
use super::reflect::{self, FieldCtx};
use super::theme::PALETTE;
use super::widgets::{self, row, row_with_tip};

/// Settings rows a trail mode uses: per-particle trails record history (points, spacing,
/// lifetime), a ribbon only connects the live particles.
#[must_use]
pub fn records_history(mode: TrailMode) -> bool {
    mode == TrailMode::PerParticle
}

/// The mesh particle settings. Returns true when they changed.
fn mesh_ui(u: &mut Ui, id: EntityId, e: &mut ParticleEmitter, ctx: &mut FieldCtx<'_>) -> bool {
    let mut c = false;
    heading(u, icons::CUBE, "Mesh particles");
    let mut on = e.mesh.is_some();
    if row_with_tip(
        u,
        "Draw as meshes",
        Some(
            "Draw a mesh per particle instead of a billboard (debris, leaves, shards): lit, shadowed and turning in 3D. Size scales the mesh.",
        ),
        |u| widgets::checkbox(u, &mut on).changed(),
    ) {
        e.mesh = on.then(ParticleMesh::default);
        c = true;
    }
    if let Some(warning) = e.mesh_particle_warning() {
        u.label(RichText::new(format!("{}  {warning}", icons::WARNING)).color(PALETTE.warning));
    }
    let Some(m) = &mut e.mesh else {
        return c;
    };
    c |= mesh_source_ui(u, (id.0, usize::MAX), &mut m.mesh, ctx);
    c |= row_with_tip(
        u,
        "Material",
        Some(
            "A .material.ron for the meshes (tinted by the particle colour; use a Blend material to fade them out). Empty: the model's own materials, or white.",
        ),
        |u| {
            reflect::asset_field(
                u,
                ("pm_material", id.0),
                &mut m.material,
                &[".material.ron"],
                ctx,
            )
        },
    );
    let mut align = MeshParticleAlign::ALL
        .iter()
        .position(|a| *a == m.align)
        .unwrap_or(0);
    let labels = MeshParticleAlign::ALL.map(MeshParticleAlign::label);
    if row_with_tip(
        u,
        "Orientation",
        Some(
            "Random: each particle tumbles about its own random axis (Rotation and Spin turn it). Velocity: the mesh's forward (-Z) points along the motion.",
        ),
        |u| widgets::combo(u, ("pm_align", id.0), &mut align, &labels),
    ) {
        m.align = MeshParticleAlign::ALL[align];
        c = true;
    }
    c |= widgets::bool_row(u, "Cast shadows", &mut m.cast_shadows);
    c
}

/// The trail settings. Returns true when they changed.
fn trails_ui(u: &mut Ui, id: EntityId, t: &mut ParticleTrails, ctx: &mut FieldCtx<'_>) -> bool {
    let mut c = false;
    heading(u, icons::PATH, "Trails");
    c |= row_with_tip(
        u,
        "Trails",
        Some("Draw a strip behind the particles (sparks, magic, tracers, ribbons)."),
        |u| widgets::checkbox(u, &mut t.enabled).changed(),
    );
    if !t.enabled {
        return c;
    }
    let mut mode = TrailMode::ALL
        .iter()
        .position(|m| *m == t.mode)
        .unwrap_or(0);
    let labels = TrailMode::ALL.map(TrailMode::label);
    if row_with_tip(
        u,
        "Mode",
        Some(
            "Per particle: each particle leaves its own trail. Ribbon: one strip through all live particles, newest to oldest.",
        ),
        |u| widgets::combo(u, ("pt_mode", id.0), &mut mode, &labels),
    ) {
        t.mode = TrailMode::ALL[mode];
        c = true;
    }
    if records_history(t.mode) {
        c |= row_with_tip(
            u,
            "Points",
            Some("Most points kept per trail (more = smoother curves, more memory)."),
            |u| {
                widgets::number(
                    u,
                    egui::DragValue::new(&mut t.max_points).range(2..=MAX_TRAIL_POINTS),
                )
                .changed()
            },
        );
        c |= row_with_tip(
            u,
            "Point spacing",
            Some("Metres a particle travels before its trail records a new point."),
            |u| widgets::drag_f32(u, &mut t.min_distance, 0.01, 0.0..=MAX_TRAIL_LENGTH).changed(),
        );
        c |= row_with_tip(
            u,
            "Trail lifetime",
            Some("Seconds a recorded point lasts: the trail's length in time."),
            |u| widgets::drag_f32(u, &mut t.lifetime, 0.01, 0.01..=MAX_LIFETIME).changed(),
        );
    }
    c |= row_with_tip(u, "Width", Some("Strip width in metres."), |u| {
        widgets::drag_f32(u, &mut t.width, 0.005, 0.0..=MAX_TRAIL_LENGTH).changed()
    });
    c |= row_with_tip(
        u,
        "Width × size",
        Some("Multiply the width by the particle's current size."),
        |u| widgets::checkbox(u, &mut t.inherit_size).changed(),
    );
    egui::CollapsingHeader::new(RichText::new("Width over trail").color(PALETTE.text_dim))
        .id_salt(("pt_width_curve", id.0))
        .show(u, |u| {
            c |= super::curve_graph::curve_editor_along(
                u,
                ("trail_width", id.0),
                &mut t.width_over_trail,
                super::curve_graph::KeyAxis::Trail,
            );
        });
    c |= row_with_tip(
        u,
        "Colour × particle",
        Some(
            "Multiply the trail colour by the particle's colour (start colour, colour over lifetime, intensity).",
        ),
        |u| widgets::checkbox(u, &mut t.inherit_color).changed(),
    );
    egui::CollapsingHeader::new(RichText::new("Colour over trail").color(PALETTE.text_dim))
        .id_salt(("pt_color_grad", id.0))
        .show(u, |u| {
            c |= super::gradient_editor::gradient_editor_along(
                u,
                ("trail_color", id.0),
                &mut t.color_over_trail,
                super::curve_graph::KeyAxis::Trail,
            );
        });
    c |= row_with_tip(
        u,
        "Texture",
        Some("Strip image: U runs along the trail, V across. Empty: a soft-edged strip."),
        |u| {
            reflect::asset_field(
                u,
                ("pt_tex", id.0),
                &mut t.texture,
                &[".png", ".jpg", ".jpeg"],
                ctx,
            )
        },
    );
    if t.texture.is_some() {
        let mut tile = usize::from(t.texture_mode == TrailTextureMode::Tile);
        if row_with_tip(
            u,
            "Texture mode",
            Some("Stretch: once over the whole trail. Tile: repeated every tile length."),
            |u| widgets::combo(u, ("pt_texmode", id.0), &mut tile, &["Stretch", "Tile"]),
        ) {
            t.texture_mode = if tile == 1 {
                TrailTextureMode::Tile
            } else {
                TrailTextureMode::Stretch
            };
            c = true;
        }
        if t.texture_mode == TrailTextureMode::Tile {
            c |= row(u, "Tile length", |u| {
                widgets::drag_f32(u, &mut t.tile_length, 0.01, 0.01..=MAX_TRAIL_LENGTH).changed()
            });
        }
    }
    c |= row_with_tip(
        u,
        "Show particles",
        Some("Keep drawing the particles themselves; off shows only the trails."),
        |u| widgets::checkbox(u, &mut t.show_particles).changed(),
    );
    c
}

/// What the "Lights" part says about its budget: how many lights the emitter can carry at
/// most given its particle count, and the frame-wide cap they share with other emitters.
#[must_use]
pub fn lights_budget_note(l: &ParticleLights, max_particles: u32) -> String {
    let most = l.max_lights_clamped().min(max_particles);
    format!(
        "Up to {most} light{} at once. All emitters share {MAX_PARTICLE_LIGHTS} particle lights per frame (the nearest to the camera); placed lights always keep their slot.",
        if most == 1 { "" } else { "s" }
    )
}

/// The particle light settings. Returns true when they changed.
fn lights_ui(u: &mut Ui, l: &mut ParticleLights, max_particles: u32) -> bool {
    let mut c = false;
    heading(u, icons::LIGHTBULB, "Lights");
    c |= row_with_tip(
        u,
        "Lights",
        Some(
            "Give some particles a point light that follows them and takes their colour (sparks lighting the floor, embers on a wall). Lights are expensive: keep the count low.",
        ),
        |u| u.checkbox(&mut l.enabled, "").changed(),
    );
    if !l.enabled {
        return c;
    }
    c |= row_with_tip(
        u,
        "Ratio",
        Some("Share of the particles that carry a light (1 = every particle, up to Max lights)."),
        |u| {
            u.spacing_mut().slider_width = (u.available_width() - 72.0).max(40.0);
            u.add(egui::Slider::new(&mut l.ratio, 0.0..=1.0).max_decimals(2))
                .changed()
        },
    );
    c |= row_with_tip(
        u,
        "Max lights",
        Some("Most lights this emitter carries at once; the oldest lit particles keep theirs."),
        |u| {
            u.add(
                egui::DragValue::new(&mut l.max_lights).range(1..=MAX_PARTICLE_LIGHTS_PER_EMITTER),
            )
            .changed()
        },
    );
    c |= row_with_tip(
        u,
        "Intensity",
        Some("Brightness of each light (illuminance at 1 m, like a Point Light's intensity)."),
        |u| widgets::drag_f32(u, &mut l.intensity, 0.05, 0.0..=100_000.0).changed(),
    );
    c |= row_with_tip(
        u,
        "Range",
        Some("Distance in metres at which each light fades to nothing."),
        |u| widgets::drag_f32(u, &mut l.range, 0.05, 0.01..=1000.0).changed(),
    );
    c |= row_with_tip(
        u,
        "Range × size",
        Some("Multiply the range by the particle's current size (bigger flames reach further)."),
        |u| u.checkbox(&mut l.size_affects_range, "").changed(),
    );
    c |= row_with_tip(
        u,
        "Particle colour",
        Some("Tint each light with its particle's colour; off uses the colour below."),
        |u| u.checkbox(&mut l.use_particle_color, "").changed(),
    );
    if !l.use_particle_color {
        c |= widgets::color3_row(u, "Colour", &mut l.color);
    }
    c |= row_with_tip(
        u,
        "Fade with alpha",
        Some(
            "Dim each light with its particle's opacity, so lights fade out with their particles.",
        ),
        |u| u.checkbox(&mut l.alpha_affects_intensity, "").changed(),
    );
    u.label(RichText::new(lights_budget_note(l, max_particles)).color(PALETTE.text_dim));
    c
}

/// The collision settings. `layers` names the project's physics layers. Returns true when
/// they changed.
fn collision_ui(u: &mut Ui, id: EntityId, col: &mut ParticleCollision, layers: &[String]) -> bool {
    let mut c = false;
    heading(u, icons::MAGNET, "Collision");
    c |= row_with_tip(
        u,
        "Collide",
        Some(
            "Particles bounce off planes and, during play, the physics colliders (rain on the ground, sparks off walls).",
        ),
        |u| widgets::checkbox(u, &mut col.enabled).changed(),
    );
    if !col.enabled {
        return c;
    }
    c |= row_with_tip(
        u,
        "Colliders",
        Some(
            "Also hit the physics colliders on the layers below (one ray per particle and frame; the edit-mode preview only shows planes).",
        ),
        |u| widgets::checkbox(u, &mut col.colliders).changed(),
    );
    if col.colliders {
        c |= super::inspector::layer_mask_row(
            u,
            "Layers",
            "Physics layers of the colliders particles hit.",
            (id.0, "pc_layers"),
            &mut col.layers,
            layers,
        );
    }
    let mut remove = None;
    for (i, plane) in col.planes.iter_mut().enumerate() {
        u.horizontal(|u| {
            u.label(RichText::new(format!("Plane {}", i + 1)).color(PALETTE.text_dim));
            if u.small_button(icons::TRASH)
                .on_hover_text("Remove this plane")
                .clicked()
            {
                remove = Some(i);
            }
        });
        c |= widgets::vec3_row(u, "Point", &mut plane.point, 0.05);
        c |= widgets::vec3_row(u, "Normal", &mut plane.normal, 0.05);
    }
    if let Some(i) = remove {
        col.planes.remove(i);
        c = true;
    }
    if col.planes.len() < MAX_COLLISION_PLANES
        && u.button(format!("{}  Add plane", icons::PLUS))
            .on_hover_text(
                "An infinite world-space plane; particles stay on the side its normal points to.",
            )
            .clicked()
    {
        col.planes.push(CollisionPlane::default());
        c = true;
    }
    c |= row_with_tip(
        u,
        "Radius",
        Some("Particle radius for collisions (metres): how far from a surface it rests."),
        |u| widgets::drag_f32(u, &mut col.radius, 0.005, 0.0..=100.0).changed(),
    );
    c |= row_with_tip(
        u,
        "Bounce",
        Some("Share of the speed into the surface kept after a hit (0 = no bounce, 1 = elastic)."),
        |u| {
            widgets::add_slider(
                u,
                egui::Slider::new(&mut col.bounce, 0.0..=1.0).max_decimals(2),
            )
            .changed()
        },
    );
    c |= row_with_tip(
        u,
        "Friction",
        Some("Share of the speed along the surface lost per hit."),
        |u| {
            widgets::add_slider(
                u,
                egui::Slider::new(&mut col.friction, 0.0..=1.0).max_decimals(2),
            )
            .changed()
        },
    );
    c |= row_with_tip(
        u,
        "Lifetime loss",
        Some("Share of the particle's lifetime lost per impact (sparks dying as they bounce)."),
        |u| {
            widgets::add_slider(
                u,
                egui::Slider::new(&mut col.lifetime_loss, 0.0..=1.0).max_decimals(2),
            )
            .changed()
        },
    );
    c |= row_with_tip(
        u,
        "Kill on hit",
        Some("Particles die when they touch a surface (rain drops, bullets)."),
        |u| widgets::checkbox(u, &mut col.kill_on_hit).changed(),
    );
    c
}

/// The sub-emitter list. Returns true when it changed.
fn sub_emitters_ui(
    u: &mut Ui,
    id: EntityId,
    subs: &mut Vec<SubEmitter>,
    ctx: &mut FieldCtx<'_>,
) -> bool {
    let mut c = false;
    heading(u, icons::TREE_STRUCTURE, "Sub-emitters");
    let labels = SubEmitterTrigger::ALL.map(SubEmitterTrigger::label);
    let mut remove = None;
    for (i, sub) in subs.iter_mut().enumerate() {
        u.horizontal(|u| {
            u.label(RichText::new(format!("Sub-emitter {}", i + 1)).color(PALETTE.text_dim));
            if u.small_button(icons::TRASH)
                .on_hover_text("Remove this sub-emitter")
                .clicked()
            {
                remove = Some(i);
            }
        });
        let mut trigger = SubEmitterTrigger::ALL
            .iter()
            .position(|t| *t == sub.trigger)
            .unwrap_or(0);
        if row_with_tip(
            u,
            "When",
            Some(
                "Birth: as each particle appears. Death: as it dies (of age or a hit). Collision: as it hits a plane or collider.",
            ),
            |u| widgets::combo(u, ("se_trigger", id.0, i), &mut trigger, &labels),
        ) {
            sub.trigger = SubEmitterTrigger::ALL[trigger];
            c = true;
        }
        let mut target = sub.emitter.is_valid().then_some(sub.emitter);
        if row_with_tip(
            u,
            "Emitter",
            Some(
                "The entity whose particle emitter spawns the particles, centred on the event (usually a child with Play on start off).",
            ),
            |u| reflect::entity_field(u, ("se_target", id.0, i), &mut target, ctx),
        ) {
            sub.emitter = target.unwrap_or(EntityId::INVALID);
            c = true;
        }
        c |= row_with_tip(u, "Count", Some("Particles spawned per event."), |u| {
            widgets::number(
                u,
                egui::DragValue::new(&mut sub.count).range(0..=MAX_SUB_EMITTER_COUNT),
            )
            .changed()
        });
        c |= row_with_tip(
            u,
            "Inherit velocity",
            Some("Share of the triggering particle's velocity the new particles start with."),
            |u| {
                widgets::add_slider(
                    u,
                    egui::Slider::new(&mut sub.inherit_velocity, 0.0..=1.0).max_decimals(2),
                )
                .changed()
            },
        );
        c |= row_with_tip(
            u,
            "Inherit colour",
            Some("Multiply the new particles' start colour by the triggering particle's."),
            |u| widgets::checkbox(u, &mut sub.inherit_color).changed(),
        );
    }
    if let Some(i) = remove {
        subs.remove(i);
        c = true;
    }
    if subs.len() < MAX_SUB_EMITTERS
        && u.button(format!("{}  Add sub-emitter", icons::PLUS))
            .on_hover_text(
                "Spawn another emitter's particles where these are born, die or hit something.",
            )
            .clicked()
    {
        subs.push(SubEmitter::default());
        c = true;
    }
    c
}

/// The mesh particle, trail, light, collision and sub-emitter parts of the emitter card. `layers`
/// names the project's physics layers. Returns true when they changed.
pub(super) fn mesh_and_trails_ui(
    u: &mut Ui,
    id: EntityId,
    e: &mut ParticleEmitter,
    layers: &[String],
    ctx: &mut FieldCtx<'_>,
) -> bool {
    let mut c = mesh_ui(u, id, e, ctx);
    c |= trails_ui(u, id, &mut e.trails, ctx);
    let max_particles = e.max_particles_clamped();
    c |= lights_ui(u, &mut e.lights, max_particles);
    c |= collision_ui(u, id, &mut e.collision, layers);
    c |= sub_emitters_ui(u, id, &mut e.sub_emitters, ctx);
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_per_particle_trails_record_history() {
        assert!(records_history(TrailMode::PerParticle));
        assert!(!records_history(TrailMode::Ribbon));
    }

    #[test]
    fn the_lights_note_counts_what_the_emitter_can_carry() {
        let l = ParticleLights {
            enabled: true,
            max_lights: 8,
            ..ParticleLights::default()
        };
        let note = lights_budget_note(&l, 1000);
        assert!(note.starts_with("Up to 8 lights"), "{note}");
        assert!(note.contains(&MAX_PARTICLE_LIGHTS.to_string()), "{note}");
        assert!(lights_budget_note(&l, 1).starts_with("Up to 1 light at"));
    }
}
