//! The "Mesh particles" and "Trails" parts of the particle emitter inspector.
//!
//! Both are optional ways of drawing an emitter, off by default, so each starts with one
//! checkbox and only shows its settings once switched on: a beginner's emitter card stays
//! as short as before. They live apart from [`super::inspector_vfx`] (which lays out the
//! rest of the card and calls [`mesh_and_trails_ui`]) to keep that file about emission.
//! Choices that are not plain widgets (which rows a mode shows) are small functions with
//! unit tests.

use egui::{RichText, Ui};
use ember_runtime::core::particles::{
    MAX_LIFETIME, MAX_TRAIL_LENGTH, MAX_TRAIL_POINTS, MeshParticleAlign, ParticleMesh,
    ParticleTrails, TrailMode, TrailTextureMode,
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
        |u| u.checkbox(&mut on, "").changed(),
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
        |u| u.checkbox(&mut t.enabled, "").changed(),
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
                u.add(egui::DragValue::new(&mut t.max_points).range(2..=MAX_TRAIL_POINTS))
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
        |u| u.checkbox(&mut t.inherit_size, "").changed(),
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
        |u| u.checkbox(&mut t.inherit_color, "").changed(),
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
        |u| u.checkbox(&mut t.show_particles, "").changed(),
    );
    c
}

/// The mesh particle and trail parts of the emitter card. Returns true when they changed.
pub(super) fn mesh_and_trails_ui(
    u: &mut Ui,
    id: EntityId,
    e: &mut ParticleEmitter,
    ctx: &mut FieldCtx<'_>,
) -> bool {
    let mut c = mesh_ui(u, id, e, ctx);
    c |= trails_ui(u, id, &mut e.trails, ctx);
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
}
