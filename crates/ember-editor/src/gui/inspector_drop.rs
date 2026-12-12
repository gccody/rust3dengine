//! Dropping assets on the inspector, as in Unity and Godot: a script dragged
//! from Assets onto the selection's inspector is added to it, a material goes
//! onto its mesh, a sound becomes its audio source and a model becomes a
//! character's look.
//!
//! A drop on a field that takes the file (a script's prefab field, a mesh's
//! material slot) is that field's; anywhere else in the panel the drop is for
//! the whole selection. While an asset the panel can take is dragged over
//! it, the panel is outlined and a banner says what releasing will do, so a
//! drop never surprises. Several selected objects all get the asset in one
//! undo step.

use egui::{Color32, CornerRadius, FontId, Id, LayerId, Order, Rect, Stroke, StrokeKind, Ui};
use ember_runtime::core::{EntityId, MeshRenderer, World};

use super::commands;
use super::state::UiState;
use super::theme::PALETTE;
use crate::core::EditorCore;

/// What a drop on the inspector does with a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropKind {
    /// A Spark script: added to each object's script list.
    Script,
    /// A material asset: the mesh's material.
    Material,
    /// A sound: the object's audio source.
    Sound,
    /// A glTF model: a character's look.
    Model,
}

impl DropKind {
    /// The kind of drop `path` makes, by its extension.
    pub fn of(path: &str) -> Option<DropKind> {
        let lower = path.to_lowercase();
        if lower.ends_with(".spk") {
            Some(DropKind::Script)
        } else if lower.ends_with(ember_runtime::core::lookdev::MATERIAL_EXTENSION) {
            Some(DropKind::Material)
        } else if [".wav", ".ogg", ".mp3", ".flac"]
            .iter()
            .any(|e| lower.ends_with(e))
        {
            Some(DropKind::Sound)
        } else if lower.ends_with(".glb") || lower.ends_with(".gltf") {
            Some(DropKind::Model)
        } else {
            None
        }
    }
}

/// The objects among `ids` a drop of `kind` applies to: meshes for a
/// material, characters for a model (outside play mode), all for the rest.
pub fn targets(world: &World, ids: &[EntityId], kind: DropKind, playing: bool) -> Vec<EntityId> {
    let mut out = Vec::new();
    for &id in ids {
        if !world.contains(id) {
            continue;
        }
        let target = match kind {
            DropKind::Script | DropKind::Sound => Some(id),
            DropKind::Material => world.has::<MeshRenderer>(id).then_some(id),
            DropKind::Model if playing => None,
            DropKind::Model => crate::core::character_drop_target(world, id),
        };
        if let Some(t) = target
            && !out.contains(&t)
        {
            out.push(t);
        }
    }
    out
}

/// What releasing `path` over the inspector of `ids` would do, in words, or
/// `None` when the panel cannot take it.
pub fn describe(world: &World, ids: &[EntityId], path: &str, playing: bool) -> Option<String> {
    let kind = DropKind::of(path)?;
    let targets = targets(world, ids, kind, playing);
    let who = match targets.as_slice() {
        [] => return None,
        [one] => world.name(*one),
        many => format!("{} objects", many.len()),
    };
    let file = path.rsplit('/').next().unwrap_or(path);
    Some(match kind {
        DropKind::Script => format!("Add the script {file} to {who}"),
        DropKind::Material => format!("Use the material {file} on {who}"),
        DropKind::Sound => format!("Play {file} from {who} (its audio source)"),
        DropKind::Model => format!("Make {file} the look of {who}"),
    })
}

/// Gives `path` to every selected object it applies to (one undo step).
/// Returns how many objects took it.
pub fn apply(core: &mut EditorCore, ui: &mut UiState, path: &str) -> usize {
    let Some(kind) = DropKind::of(path) else {
        return 0;
    };
    let ids = core.selection.ids().to_vec();
    let targets = targets(core.active_world(), &ids, kind, core.is_playing());
    let Some(label) = describe(core.active_world(), &targets, path, core.is_playing()) else {
        return 0;
    };
    core.grouped(&label, |core| {
        for &id in &targets {
            commands::drop_asset(core, ui, path, None, Some(id));
        }
    });
    // The objects stay selected (a sound or model drop selects its target).
    core.selection.set_many(ids);
    targets.len()
}

/// Marks that a field of the inspector takes the asset dragged over it this
/// frame (the panel then leaves the drop to it).
pub fn field_takes_drop(ctx: &egui::Context) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| d.insert_temp(field_id(), pass));
}

fn field_id() -> Id {
    Id::unique("inspector_field_takes_drop")
}

/// The drop target of the whole inspector panel `panel` (drawn after its
/// content, whose fields take their own drops first).
pub fn show(u: &Ui, core: &mut EditorCore, ui: &mut UiState, panel: Rect) {
    let Some(path) = ui.dragging_asset.clone() else {
        return;
    };
    // An asset's own inspector (an image, a material) is no entity's.
    if ui.texture_asset.is_some()
        || ui
            .material_asset
            .as_ref()
            .is_some_and(|m| !m.path.is_empty())
    {
        return;
    }
    let Some(what) = describe(
        core.active_world(),
        core.selection.ids(),
        &path,
        core.is_playing(),
    ) else {
        return;
    };
    let ctx = u.ctx();
    let pass = ctx.cumulative_pass_nr();
    let on_field = ctx.data(|d| d.get_temp::<u64>(field_id())) == Some(pass);
    let hovered = ctx.pointer_latest_pos().is_some_and(|p| panel.contains(p));
    let painter = ctx
        .layer_painter(LayerId::new(
            Order::Foreground,
            Id::unique("inspector_drop"),
        ))
        .with_clip_rect(panel);
    if !hovered || on_field {
        // Somewhere else (or over a field taking it): a hint that the panel
        // takes the file too.
        painter.rect_stroke(
            panel.shrink(1.0),
            CornerRadius::same(4),
            Stroke::new(1.0, PALETTE.accent.gamma_multiply(0.4)),
            StrokeKind::Inside,
        );
        return;
    }
    painter.rect_filled(
        panel.shrink(1.0),
        CornerRadius::same(4),
        PALETTE.accent.gamma_multiply(0.08),
    );
    painter.rect_stroke(
        panel.shrink(1.0),
        CornerRadius::same(4),
        Stroke::new(2.0, PALETTE.accent),
        StrokeKind::Inside,
    );
    let galley = painter.layout(
        what.clone(),
        FontId::proportional(13.0),
        Color32::WHITE,
        panel.width() - 32.0,
    );
    let size = galley.size() + egui::vec2(16.0, 10.0);
    let banner = Rect::from_center_size(
        egui::pos2(panel.center().x, panel.max.y - 16.0 - size.y / 2.0),
        size,
    );
    painter.rect_filled(banner, CornerRadius::same(5), PALETTE.accent_bg);
    painter.galley(banner.min + egui::vec2(8.0, 5.0), galley, Color32::WHITE);
    if u.input(|i| i.pointer.any_released()) {
        ui.dragging_asset = None;
        apply(core, ui, &path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_say_what_they_do_to_whom() {
        let mut w = World::new();
        let crate_id = w.spawn_named("Crate");
        w.insert(crate_id, MeshRenderer::default()).unwrap();
        let empty = w.spawn_named("Spawner");
        let both = [crate_id, empty];
        assert_eq!(
            describe(&w, &[crate_id], "scripts/spin.spk", false).as_deref(),
            Some("Add the script spin.spk to Crate")
        );
        assert_eq!(
            describe(&w, &both, "scripts/spin.spk", false).as_deref(),
            Some("Add the script spin.spk to 2 objects")
        );
        // Only meshes take a material.
        assert_eq!(
            targets(&w, &both, DropKind::Material, false),
            vec![crate_id]
        );
        assert_eq!(describe(&w, &[empty], "m/red.material.ron", false), None);
        // A model is only a character's look; images are no drop.
        assert_eq!(describe(&w, &[crate_id], "models/fox.glb", false), None);
        assert_eq!(describe(&w, &[crate_id], "art/grunt.png", false), None);
        assert_eq!(DropKind::of("sfx/Hit.OGG"), Some(DropKind::Sound));
    }
}
