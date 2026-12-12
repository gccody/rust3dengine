//! The "Animations from other models" section of a model's import settings: which models
//! lend it their clips (retargeted onto its skeleton when it loads, see
//! `ember_animation::retarget`), which of their clips it takes, and how its bones match
//! theirs.
//!
//! Matching is automatic (equal names, then canonical names: `mixamorig:LeftUpLeg` =
//! `thigh_l`), so most rigs need nothing but the model. The bone map shows every bone with
//! the source bone driving it, as Unreal's IK retargeter and Godot's bone map do, so a rig
//! with unusual names is fixed by picking the missing matches; the picks are stored as the
//! source's `bone_map` and the rest stays automatic. The match report is computed by the
//! editor core ([`EditorCore::retarget_report`]) and cached per source until its model or
//! map changes.

use egui::{RichText, Ui};

use ember_runtime::animation::RetargetReport;
use ember_runtime::core::import_settings::{AnimationSource, MAX_ANIMATION_SOURCES};

use super::icons;
use super::reflect::{self, FieldCtx};
use super::theme::PALETTE;
use super::widgets;
use crate::core::EditorCore;

/// The bone-match report of each animation source, keyed by the source it was made for.
pub type Reports = Vec<(AnimationSource, Result<RetargetReport, String>)>;

/// Brings `reports` up to date with `sources` (only the changed ones are recomputed).
pub fn refresh(core: &EditorCore, model: &str, sources: &[AnimationSource], reports: &mut Reports) {
    reports.truncate(sources.len());
    for (i, source) in sources.iter().enumerate() {
        let current = reports
            .get(i)
            .is_some_and(|(s, _)| s.model == source.model && s.bone_map == source.bone_map);
        if current {
            continue;
        }
        let report = if source.model.is_empty() {
            Err("Pick the model whose animations to use".to_string())
        } else {
            core.retarget_report(model, source)
                .map_err(|e| e.to_string())
        };
        let entry = (source.clone(), report);
        if i < reports.len() {
            reports[i] = entry;
        } else {
            reports.push(entry);
        }
    }
}

/// The section's rows. Returns whether `sources` changed.
pub fn rows(
    u: &mut Ui,
    model: &str,
    sources: &mut Vec<AnimationSource>,
    reports: &Reports,
    ctx: &mut FieldCtx<'_>,
) -> bool {
    u.label(RichText::new("Animations from other models").strong());
    widgets::hint(
        u,
        "Play another model's clips on this one. Bones match by name (LeftUpLeg = thigh_l); \
         each bone's rotation is transferred relative to both rest poses (both should stand \
         in the same posture, e.g. a T-pose) and the hips' motion is scaled by the legs. The \
         clips then show in the Animator, animation graphs, sequences and scripts. To watch \
         both models side by side while matching bones, or to bake the clips to a file, use \
         Tools → Retarget Animations….",
    );
    let mut changed = false;
    let mut remove = None;
    for (i, source) in sources.iter_mut().enumerate() {
        u.push_id(("animation_source", i), |u| {
            let mut path = (!source.model.is_empty()).then(|| source.model.clone());
            let mut delete = false;
            widgets::row_with_tip(
                u,
                "Model",
                Some("The model (.glb/.gltf) whose animations this one plays."),
                |u| {
                    u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
                        delete = widgets::icon_button(u, icons::TRASH, "Stop using its animations")
                            .clicked();
                        if reflect::asset_field_where(
                            u,
                            "model",
                            &mut path,
                            &[".glb", ".gltf"],
                            ctx,
                            &|f| f != model,
                        ) {
                            source.model = path.clone().unwrap_or_default();
                            changed = true;
                        }
                    });
                },
            );
            if delete {
                remove = Some(i);
            }
            match reports.get(i).map(|(_, r)| r) {
                Some(Ok(report)) => changed |= report_rows(u, source, report),
                Some(Err(e)) => {
                    u.label(
                        RichText::new(format!("{}  {e}", icons::WARNING)).color(PALETTE.warning),
                    );
                }
                None => {}
            }
            u.add_space(4.0);
        });
    }
    if let Some(i) = remove {
        sources.remove(i);
        changed = true;
    }
    let full = sources.len() >= MAX_ANIMATION_SOURCES;
    if u.add_enabled(
        !full,
        egui::Button::new(format!("{}  Use animations from a model…", icons::PLUS)),
    )
    .on_hover_text("Add a model whose clips this one plays (pick it in the new Model field)")
    .clicked()
    {
        sources.push(AnimationSource::default());
        changed = true;
    }
    changed
}

/// Clips, match summary, warnings and the bone map of one source.
pub(crate) fn report_rows(
    u: &mut Ui,
    source: &mut AnimationSource,
    report: &RetargetReport,
) -> bool {
    let mut changed = false;
    let taken = if source.clips.is_empty() {
        report.clips.len()
    } else {
        source.clips.len()
    };
    egui::CollapsingHeader::new(format!("Clips: {taken} of {}", report.clips.len()))
        .id_salt("clips")
        .show(u, |u| {
            for clip in &report.clips {
                let mut on = source.clips.is_empty() || source.clips.contains(clip);
                if u.checkbox(&mut on, clip).changed() {
                    if source.clips.is_empty() {
                        source.clips = report.clips.clone();
                    }
                    if on {
                        source.clips.push(clip.clone());
                    } else {
                        source.clips.retain(|c| c != clip);
                    }
                    // Every clip again: stored as "all", which also takes clips added later.
                    if report.clips.iter().all(|c| source.clips.contains(c)) {
                        source.clips.clear();
                    }
                    changed = true;
                }
            }
            widgets::hint(u, "Clips this model has itself keep their own animation.");
        });
    let matched = report.bones.iter().filter(|(_, s)| s.is_some()).count();
    let summary = format!("{matched} of {} bones matched", report.bones.len());
    u.label(if matched == 0 {
        RichText::new(format!("{}  {summary}: map them below", icons::WARNING))
            .color(PALETTE.warning)
    } else {
        RichText::new(summary).color(PALETTE.text_dim)
    });
    for w in &report.warnings {
        u.label(RichText::new(format!("{}  {w}", icons::WARNING)).color(PALETTE.warning));
    }
    egui::CollapsingHeader::new("Bone map")
        .id_salt("bone_map")
        .show(u, |u| {
            let mut options: Vec<&str> = vec!["(none)"];
            options.extend(report.source_bones.iter().map(String::as_str));
            for (bone, current) in &report.bones {
                let explicit = source.bone_map.contains_key(bone);
                let mut index = current
                    .as_ref()
                    .and_then(|c| report.source_bones.iter().position(|b| b == c))
                    .map_or(0, |i| i + 1);
                let label = if explicit {
                    format!("{bone}  •")
                } else {
                    bone.clone()
                };
                let picked = widgets::row_with_tip(
                    u,
                    &label,
                    Some(if explicit {
                        "Matched by hand (•). The source bone that drives this bone."
                    } else {
                        "Matched automatically. The source bone that drives this bone."
                    }),
                    |u| widgets::combo(u, ("bone", bone.as_str()), &mut index, &options),
                );
                if picked {
                    let to = if index == 0 {
                        String::new()
                    } else {
                        report.source_bones[index - 1].clone()
                    };
                    source.bone_map.insert(bone.clone(), to);
                    changed = true;
                }
            }
            if !source.bone_map.is_empty()
                && u.small_button("Match automatically again")
                    .on_hover_text("Forget the matches made by hand")
                    .clicked()
            {
                source.bone_map.clear();
                changed = true;
            }
        });
    changed
}

#[cfg(test)]
mod tests {
    use egui::vec2;
    use ember_runtime::renderer::samples::{BipedStyle, biped_glb};

    use super::super::harness::Harness;
    use super::super::state::Dialog;

    const HERO: &str = "assets/chars/hero.glb";
    const MANNEQUIN: &str = "assets/chars/mannequin.glb";

    fn dialog(h: &mut Harness) -> &mut super::super::import_dialog::ImportSettingsDialog {
        match &mut h.ui.dialog {
            Some(Dialog::ImportSettings(d)) => d,
            other => panic!("no import settings dialog: {other:?}"),
        }
    }

    /// The first fully visible text containing `needle`, scrolling the dialog's body
    /// (under the pointer at `at`) down until it shows.
    fn reveal(h: &mut Harness, needle: &str, at: egui::Pos2) -> egui::Rect {
        for _ in 0..60 {
            let shown = h
                .texts_with_clip()
                .find(|(t, r, clip)| t.contains(needle) && clip.contains_rect(*r))
                .map(|(_, r, _)| r);
            if let Some(r) = shown {
                return r;
            }
            h.hover(at);
            h.frame(vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: vec2(0.0, -120.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::NONE,
            }]);
            // Scrolling is animated: let it come to rest before looking again.
            for _ in 0..12 {
                h.idle();
            }
        }
        panic!("`{needle}` never shows: {:?}", h.texts())
    }

    /// From the Animator to a borrowed walk: the inspector opens the model's import
    /// settings, a source model is added, the bone map shows the matches and takes a match
    /// by hand, and after saving the walk is one of the animator's clips.
    #[test]
    fn a_model_borrows_animations_and_maps_a_bone_by_hand() {
        let mut h = Harness::with_screen(vec2(1366.0, 900.0));
        h.core
            .write_asset_bytes(HERO, &biped_glb(BipedStyle::Hero).unwrap())
            .unwrap();
        h.core
            .write_asset_bytes(MANNEQUIN, &biped_glb(BipedStyle::Mannequin).unwrap())
            .unwrap();
        let hero = h.core.import_model(HERO, None, None).unwrap();
        h.core.selection.set(Some(hero));
        h.idle();
        h.idle();
        let open = h
            .find_containing("From other models…")
            .unwrap_or_else(|| panic!("{:?}", h.texts()));
        h.click(open.center());
        h.idle();
        assert_eq!(dialog(&mut h).model, HERO);
        let body = h.find("Placement").unwrap().center() + vec2(150.0, 100.0);

        let add = reveal(&mut h, "Use animations from a model…", body);
        h.click(add.center());
        h.idle();
        reveal(&mut h, "Pick the model", body);
        // The asset field's picking is covered by its own tests: set the model directly.
        dialog(&mut h).settings.animation_sources[0].model = MANNEQUIN.into();
        h.idle();
        h.idle();
        reveal(&mut h, "12 of 14 bones matched", body);
        assert!(h.find_containing("Clips: 2 of 2").is_some());

        let header = reveal(&mut h, "Bone map", body);
        h.click(header.center());
        h.idle();
        h.idle();
        let spine = reveal(&mut h, "spine_01", body);
        let picker = h
            .texts()
            .iter()
            .filter(|(t, r)| t == "(none)" && (r.center().y - spine.center().y).abs() < 8.0)
            .map(|(_, r)| *r)
            .next()
            .unwrap_or_else(|| panic!("{:?}", h.texts()));
        h.click(picker.center());
        h.idle();
        let item = h
            .find("mixamorig:Spine")
            .unwrap_or_else(|| panic!("{:?}", h.texts()));
        h.click(item.center());
        h.idle();
        h.idle();
        assert_eq!(
            dialog(&mut h).settings.animation_sources[0].bone_map["spine_01"],
            "mixamorig:Spine"
        );
        assert!(h.find_containing("13 of 14 bones matched").is_some());
        assert!(h.find("spine_01  •").is_some(), "matched by hand");

        let save = h.find("Save").unwrap();
        h.click(save.center());
        h.idle();
        assert!(h.ui.dialog.is_none());
        let saved = h.core.model_import_settings(HERO).unwrap();
        assert_eq!(saved.animation_sources.len(), 1);
        assert_eq!(saved.animation_sources[0].model, MANNEQUIN);
        let clips = h.core.animation_clips(hero).unwrap();
        assert!(
            clips["clips"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["name"] == "Walk" && c["from"] == MANNEQUIN),
            "{clips}"
        );
    }
}
