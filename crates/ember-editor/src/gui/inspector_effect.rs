//! The shared-effect strip at the top of the Particle Emitter section: which
//! effect asset (`*.vfx.ron`) the emitter follows, how many emitters share it,
//! which settings this one keeps for itself (each with its own Revert), and the
//! buttons that save, apply, revert and unlink.
//!
//! Tuning one fire and copying it to every torch was the chore testers gave up
//! on; with a shared effect the torches follow the fire, and the strip makes
//! the link visible so nobody wonders why a change spread (or did not).

use egui::{RichText, Ui};
use ember_runtime::core::effect_asset::effect_name;
use ember_runtime::core::{EntityId, ParticleEmitter};

use super::icons;
use super::state::UiState;
use super::theme::PALETTE;
use super::widgets;
use crate::core::EditorCore;

/// What the strip asks for; run by [`run`] after the inspector pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EffectRequest {
    /// Save the emitter as a new shared effect and follow it.
    Save,
    /// Write the emitter to its effect; every follower updates.
    Apply,
    /// Take the effect's value back for one field (every override: `None`).
    Revert(Option<String>),
    /// Stop following the effect, keeping the values.
    Unlink,
    /// Follow the project effect at this path.
    Link(String),
}

/// `max_particles` → `Max particles`.
#[must_use]
pub fn field_label(field: &str) -> String {
    let mut s = field.replace('_', " ");
    if let Some(f) = s.get(0..1) {
        let up = f.to_uppercase();
        s.replace_range(0..1, &up);
    }
    s
}

/// The strip for `id`'s emitter `e`. Returns a request when a button was used.
pub fn effect_strip(
    u: &mut Ui,
    core: &EditorCore,
    id: EntityId,
    e: &ParticleEmitter,
) -> Option<EffectRequest> {
    let mut out = None;
    let editing = !core.is_playing();
    match &e.effect {
        Some(path) => {
            let users = core.effect_instances(path).len();
            u.horizontal_wrapped(|u| {
                u.label(RichText::new(icons::LINK).color(PALETTE.accent));
                u.label(RichText::new(format!("Shared effect: {}", effect_name(path))).strong())
                    .on_hover_text(path.as_str());
                u.label(
                    RichText::new(if users == 1 {
                        "only this emitter uses it".to_string()
                    } else {
                        format!("used by {users} emitters")
                    })
                    .color(PALETTE.text_dim)
                    .size(11.0),
                );
            });
            if !core.effect_assets().iter().any(|p| p == path) {
                widgets::hint(
                    u,
                    &format!(
                        "{path} is missing: this emitter keeps its last settings. Save as new effect or Unlink to fix the link."
                    ),
                );
            }
            if e.overrides.is_empty() {
                widgets::hint(
                    u,
                    "Same as the effect. Settings you change here stay this emitter's own (overrides); Apply shares them.",
                );
            } else {
                u.label(
                    RichText::new("Kept for this emitter (overrides):")
                        .color(PALETTE.text_dim)
                        .size(11.0),
                );
                for f in &e.overrides {
                    u.horizontal(|u| {
                        u.label(format!("  {}", field_label(f)));
                        if u.add_enabled(editing, egui::Button::new("Revert").small())
                            .on_hover_text("Take the shared effect's value back")
                            .clicked()
                        {
                            out = Some(EffectRequest::Revert(Some(f.clone())));
                        }
                    });
                }
            }
            u.horizontal_wrapped(|u| {
                let others = users.saturating_sub(1);
                if u.add_enabled(
                    editing && !e.overrides.is_empty(),
                    egui::Button::new(format!("{}  Apply to effect", icons::ARROW_UP)),
                )
                .on_hover_text(format!(
                    "Write this emitter's settings to {path}; the {others} other emitter(s) using it update (their own overrides stay)"
                ))
                .clicked()
                {
                    out = Some(EffectRequest::Apply);
                }
                if u.add_enabled(
                    editing && !e.overrides.is_empty(),
                    egui::Button::new("Revert all"),
                )
                .on_hover_text("Take every setting back from the shared effect")
                .clicked()
                {
                    out = Some(EffectRequest::Revert(None));
                }
                if u.add_enabled(editing, egui::Button::new("Save as new effect"))
                    .on_hover_text("Save these settings as a new effect asset and follow that one instead")
                    .clicked()
                {
                    out = Some(EffectRequest::Save);
                }
                if u.add_enabled(editing, egui::Button::new("Unlink"))
                    .on_hover_text("Stop following the effect; this emitter keeps its current settings")
                    .clicked()
                {
                    out = Some(EffectRequest::Unlink);
                }
            });
        }
        None => {
            u.horizontal_wrapped(|u| {
                if u.add_enabled(
                    editing,
                    egui::Button::new(format!("{}  Save as shared effect", icons::LINK)),
                )
                .on_hover_text(
                    "Save this emitter as an effect asset (effects/<name>.vfx.ron) that other emitters can use; changes applied to it reach all of them",
                )
                .clicked()
                {
                    out = Some(EffectRequest::Save);
                }
                let effects = core.effect_assets();
                if editing && !effects.is_empty() {
                    egui::ComboBox::from_id_salt(("use_effect", id.0))
                        .selected_text("Use effect…")
                        .show_ui(u, |u| {
                            for p in &effects {
                                if u.selectable_label(false, effect_name(p))
                                    .on_hover_text(p.as_str())
                                    .clicked()
                                {
                                    out = Some(EffectRequest::Link(p.clone()));
                                }
                            }
                        });
                }
            });
        }
    }
    u.add_space(4.0);
    out
}

/// Runs a request of [`effect_strip`] for `id`, reporting the result in the
/// status bar.
pub fn run(core: &mut EditorCore, ui: &mut UiState, id: EntityId, r: EffectRequest) {
    match r {
        EffectRequest::Save => {
            let res = core.save_effect_asset(id, None);
            if ui
                .report(res, |p| format!("Saved the shared effect {p}"))
                .is_some()
            {
                super::assets::refresh(core, ui, true);
            }
        }
        EffectRequest::Apply => {
            let res = core.apply_effect(id);
            ui.report(res, |others| {
                format!(
                    "Applied to the effect; {} other emitter(s) updated",
                    others.len()
                )
            });
        }
        EffectRequest::Revert(field) => {
            let res = core.revert_effect(id, field.as_deref());
            ui.report(res, |()| match &field {
                Some(f) => format!("{} reverted to the effect", field_label(f)),
                None => "Reverted to the effect".into(),
            });
        }
        EffectRequest::Unlink => {
            let res = core.unlink_effect(id);
            ui.report(res, |()| "No longer follows the shared effect".into());
        }
        EffectRequest::Link(path) => {
            let res = core.link_effect(id, &path);
            ui.report(res, |()| format!("Now follows {path}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_labels_read_as_words() {
        assert_eq!(field_label("max_particles"), "Max particles");
        assert_eq!(field_label("seed"), "Seed");
        assert_eq!(field_label(""), "");
    }
}

/// The strip driven through the whole editor: save, override, apply, unlink.
#[cfg(test)]
mod gui_tests {
    use ember_runtime::core::glam::Vec3;
    use ember_runtime::core::{EffectPreset, ParticleEmitter};

    use super::super::harness::Harness;

    #[test]
    fn the_strip_saves_shows_overrides_and_applies() {
        let mut h = Harness::with_screen(egui::Vec2::new(1366.0, 768.0));
        let a = h
            .core
            .create_effect(EffectPreset::Fire, Vec3::ZERO, None)
            .unwrap();
        h.core.selection.set(Some(a));
        h.idle();
        h.idle();
        let save = h
            .find_containing("Save as shared effect")
            .expect("Save as shared effect button");
        h.click(save.center());
        h.idle();
        let path = h
            .core
            .world
            .get::<ParticleEmitter>(a)
            .unwrap()
            .effect
            .clone();
        assert_eq!(path.as_deref(), Some("effects/fire.vfx.ron"));
        let b = h
            .core
            .create_effect_from_asset("effects/fire.vfx.ron", Vec3::X * 3.0, None)
            .unwrap();
        h.core
            .edit("Inspector edit", |w, _| {
                w.get_mut::<ParticleEmitter>(a).unwrap().duration = 8.0;
                Ok(())
            })
            .unwrap();
        h.core.selection.set(Some(a));
        h.idle();
        h.idle();
        assert!(h.find_containing("used by 2 emitters").is_some());
        assert!(h.find_containing("Kept for this emitter").is_some());
        let apply = h.find_containing("Apply to effect").expect("Apply button");
        h.click(apply.center());
        h.idle();
        assert_eq!(
            h.core.world.get::<ParticleEmitter>(b).unwrap().duration,
            8.0
        );
        let unlink = h.find_containing("Unlink").expect("Unlink button");
        h.click(unlink.center());
        h.idle();
        assert_eq!(h.core.world.get::<ParticleEmitter>(a).unwrap().effect, None);
    }
}
