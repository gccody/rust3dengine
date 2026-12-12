//! The Retarget Animations window (Tools → Retarget Animations…): pick the model whose clips
//! to use and the model to play them on, watch both side by side while fixing the bone
//! map, then apply the source to the target or bake the retargeted clips to a file.
//!
//! It is the tool Unreal's IK Retargeter and Unity's Avatar mapping are: the import
//! settings' "Animations from other models" section stores the same thing, but there the
//! result shows only after saving and pressing Play. Here every pick re-runs the retarget
//! on the preview ([`EditorCore::open_retarget`], the bone map not saved yet), the source
//! on the left playing the clip natively and the target on the right playing it
//! retargeted, in lockstep, so a twisted arm or a leg left in its rest pose is found and
//! fixed at once. The bone-map rows are the import settings' own
//! ([`super::import_animations::report_rows`]).
//!
//! The window is not modal (the scene stays usable); its picture is drawn by the app after
//! the UI like the animation graph's preview ([`super::anim_preview_ui::PreviewFrame`]).

use egui::{Align2, FontId, PointerButton, RichText, Sense, Ui, vec2};
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::import_settings::AnimationSource;

use super::anim_preview_ui::{PreviewView, RenderRequest, model_files};
use super::icons;
use super::state::UiState;
use super::theme::PALETTE;
use super::widgets;
use crate::core::EditorCore;
use crate::core::anim_preview::SPEED_RANGE;
use crate::core::retarget::RetargetBake;

/// The key of the window's picture in its [`PreviewFrame`].
const PICTURE: &str = "retarget";

/// The window's state (in [`UiState::retarget`]).
#[derive(Debug)]
pub struct RetargetWindow {
    /// The model the clips are retargeted onto (right).
    pub target: String,
    /// The model the clips come from (left), the clips taken and the bone map being edited.
    pub source: AnimationSource,
    /// The orbit camera and the skeleton toggle.
    pub view: PreviewView,
    /// Why the preview could not open.
    pub error: Option<String>,
    /// Where to bake (empty: next to the target, see
    /// [`EditorCore::default_bake_path`]).
    pub out: String,
    /// The last bake.
    pub baked: Option<RetargetBake>,
    /// The preview must be rebuilt from `target` and `source`.
    pub dirty: bool,
    /// The models the camera was framed for.
    framed: (String, String),
}

impl RetargetWindow {
    /// A window for `target` and `source` (either may be empty: picked in the window).
    pub fn new(target: String, source: AnimationSource) -> Self {
        Self {
            target,
            source,
            view: PreviewView {
                yaw: 0.25,
                pitch: 0.15,
                ..PreviewView::default()
            },
            error: None,
            out: String::new(),
            baked: None,
            dirty: true,
            framed: (String::new(), String::new()),
        }
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Opens the window. The target defaults to the selected object's animated model, else the
/// model selected in the Assets panel; the source to the first model the target already
/// borrows clips from.
pub fn open(core: &EditorCore, ui: &mut UiState) {
    if ui.retarget.is_some() {
        return;
    }
    let is_model = |p: &str| {
        let l = p.to_ascii_lowercase();
        l.ends_with(".glb") || l.ends_with(".gltf")
    };
    let from_selection = core.selection.primary().and_then(|id| {
        core.active_world()
            .get::<ember_runtime::core::Animator>(id)
            .map(|a| a.source.clone())
    });
    let target = from_selection
        .filter(|s| is_model(s))
        .or_else(|| ui.assets.selected.clone().filter(|s| is_model(s)))
        .unwrap_or_default();
    let source = if target.is_empty() {
        AnimationSource::default()
    } else {
        core.model_import_settings(&target)
            .ok()
            .and_then(|s| s.animation_sources.into_iter().next())
            .unwrap_or_default()
    };
    ui.retarget = Some(RetargetWindow::new(target, source));
}

/// Shows the window when it is open. Called every frame.
pub fn show(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState) {
    let Some(mut w) = ui.retarget.take() else {
        return;
    };
    let mut open = true;
    let screen = ctx.content_rect();
    let height = (screen.height() - 120.0).clamp(360.0, 860.0);
    egui::Window::new(format!("{}  Retarget Animations", icons::PERSON_SIMPLE_RUN))
        .id(egui::Id::unique("retarget_window"))
        .open(&mut open)
        .pivot(Align2::CENTER_TOP)
        .default_pos(egui::pos2(screen.center().x, screen.top() + 60.0))
        .default_size([700.0, height])
        .min_width(420.0)
        .resizable(true)
        .collapsible(true)
        .show(ctx, |u| body(u, core, ui, &mut w));
    if open {
        ui.retarget = Some(w);
    } else {
        core.close_retarget();
    }
}

/// A model picker: the project's models except `except`. Returns the pick.
fn model_combo(
    u: &mut Ui,
    id: &str,
    current: &str,
    except: &str,
    files: &[String],
) -> Option<String> {
    let mut pick = None;
    let text = if current.is_empty() {
        RichText::new("(pick a model)").color(PALETTE.text_faint)
    } else {
        RichText::new(file_name(current))
    };
    egui::ComboBox::from_id_salt(("retarget_model", id))
        .selected_text(text)
        .truncate()
        .width(240.0)
        .show_ui(u, |u| {
            let models = model_files(files);
            if models.is_empty() {
                u.label(
                    RichText::new("No .glb/.gltf models in the project").color(PALETTE.text_faint),
                );
            }
            for f in models.into_iter().filter(|f| f.as_str() != except) {
                if u.selectable_label(f == current, f.as_str()).clicked() {
                    pick = Some(f.clone());
                }
            }
        })
        .response
        .on_hover_text(current);
    pick
}

fn body(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState, w: &mut RetargetWindow) {
    // The two models.
    let files = ui.assets.files.clone();
    egui::Grid::new("retarget_models")
        .num_columns(3)
        .spacing([8.0, 4.0])
        .show(u, |u| {
            u.label("Source")
                .on_hover_text("The model whose animations play (left)");
            if let Some(m) = model_combo(u, "source", &w.source.model, &w.target, &files) {
                // Another rig: its own bone names, so no matches by hand carry over.
                w.source = AnimationSource {
                    model: m,
                    ..AnimationSource::default()
                };
                w.dirty = true;
            }
            if widgets::icon_button(u, icons::ARROWS_LEFT_RIGHT, "Swap source and target").clicked()
            {
                let target = std::mem::take(&mut w.target);
                w.target = std::mem::take(&mut w.source.model);
                w.source = AnimationSource {
                    model: target,
                    ..AnimationSource::default()
                };
                w.dirty = true;
            }
            u.end_row();
            u.label("Target")
                .on_hover_text("The model the animations are retargeted onto (right)");
            if let Some(m) = model_combo(u, "target", &w.target, &w.source.model, &files) {
                w.target = m;
                w.dirty = true;
            }
            u.end_row();
        });
    if w.target.is_empty() || w.source.model.is_empty() {
        core.close_retarget();
        u.add_space(8.0);
        widgets::hint(
            u,
            "Pick the model whose animations to use (Source) and the model to play them on \
             (Target). Bones match by name (LeftUpLeg = thigh_l); fix the rest by hand while \
             both play side by side. Both should stand in the same posture (e.g. a T-pose).",
        );
        return;
    }
    if w.dirty {
        w.dirty = false;
        w.baked = None;
        match core.open_retarget(&w.target, &w.source, None) {
            Ok(p) => {
                w.error = None;
                let models = (w.target.clone(), w.source.model.clone());
                if w.framed != models || w.view.frame.is_none() {
                    w.view.frame = Some(p.frame());
                    w.view.reframe();
                    w.framed = models;
                }
            }
            Err(e) => {
                core.close_retarget();
                w.error = Some(e.to_string());
            }
        }
    }
    if let Some(e) = &w.error {
        u.label(RichText::new(format!("{}  {e}", icons::WARNING)).color(PALETTE.warning));
        return;
    }
    let dt = u.ctx().input(|i| i.stable_dt);
    let Some(preview) = core.retarget_preview_mut() else {
        w.dirty = true;
        return;
    };
    preview.step(dt);
    if preview.playing {
        u.ctx().request_repaint();
    }

    // The picture: source on the left, target on the right.
    let width = u.available_width().max(64.0);
    // At most two fifths of the window: the bone map below needs room too.
    let height = (width * 0.45)
        .min(u.available_height() * 0.4)
        .clamp(140.0, 340.0);
    let (rect, resp) = u.allocate_exact_size(vec2(width, height), Sense::click_and_drag());
    let painter = u.painter_at(rect);
    match ui
        .retarget_preview
        .texture
        .as_ref()
        .filter(|(k, _)| k == PICTURE)
    {
        Some((_, tex)) => {
            painter.image(
                *tex,
                rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        }
        None => {
            painter.rect_filled(rect, 4.0, PALETTE.bg_raised);
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                "Rendering…",
                FontId::proportional(12.0),
                PALETTE.text_faint,
            );
        }
    }
    let caption = |text: String, at: egui::Pos2, align: Align2| {
        painter.text(
            at,
            align,
            text,
            FontId::proportional(12.0),
            egui::Color32::from_white_alpha(220),
        );
    };
    caption(
        format!("Source · {}", file_name(&preview.source.model)),
        rect.left_top() + vec2(8.0, 6.0),
        Align2::LEFT_TOP,
    );
    caption(
        format!("Target · {}", file_name(&preview.target)),
        rect.right_top() + vec2(-8.0, 6.0),
        Align2::RIGHT_TOP,
    );
    if !preview.is_retargeted(&preview.clip) {
        caption(
            format!("\"{}\" moves no matched bone of the target", preview.clip),
            rect.center_bottom() + vec2(0.0, -8.0),
            Align2::CENTER_BOTTOM,
        );
    }
    if resp.dragged_by(PointerButton::Primary) {
        w.view.orbit(resp.drag_delta());
    }
    if resp.dragged_by(PointerButton::Secondary) || resp.dragged_by(PointerButton::Middle) {
        w.view.pan_by(resp.drag_delta(), rect.height());
    }
    if resp.hovered() {
        let scroll = u.ctx().input(|i| i.smooth_scroll_delta.y);
        if scroll != 0.0 {
            w.view.zoom_by(scroll);
        }
        if u.ctx().input(|i| i.key_pressed(egui::Key::F)) {
            w.view.reframe();
        }
    }
    if resp.double_clicked() {
        w.view.reframe();
    }
    let _ = resp.on_hover_text(
        "Drag: orbit · Right/middle drag: pan · Wheel: zoom · Double-click or F: frame",
    );
    let pixels_per_point = u.ctx().pixels_per_point();
    ui.retarget_preview.request = Some(RenderRequest {
        graph: PICTURE.to_string(),
        size: (
            ((rect.width() * pixels_per_point) as u32).clamp(16, 2048),
            ((rect.height() * pixels_per_point) as u32).clamp(16, 2048),
        ),
        camera: w
            .view
            .camera(Vec3::ZERO, rect.width() / rect.height().max(1.0)),
        skeleton: w.view.skeleton,
    });

    // Transport: play/pause, the clip, the time, the speed.
    let mut clip_pick = None;
    u.horizontal(|u| {
        let (icon, tip) = if preview.playing {
            (icons::PAUSE, "Pause")
        } else {
            (icons::PLAY, "Play")
        };
        if widgets::icon_button(u, icon, tip).clicked() {
            preview.playing = !preview.playing;
        }
        egui::ComboBox::from_id_salt("retarget_clip")
            .selected_text(format!("Clip: {}", preview.clip))
            .truncate()
            .width((u.available_width() - 150.0).clamp(100.0, 260.0))
            .show_ui(u, |u| {
                for (c, d) in preview.clips() {
                    let mut text = format!("{c}  ({d:.2} s)");
                    if !preview.is_retargeted(c) {
                        text.push_str("  · does not retarget");
                    }
                    if u.selectable_label(*c == preview.clip, text).clicked() {
                        clip_pick = Some(c.clone());
                    }
                }
            });
        u.label(RichText::new("Speed").small().color(PALETTE.text_dim));
        let mut speed = preview.speed;
        if u.add(
            egui::DragValue::new(&mut speed)
                .range(SPEED_RANGE.0..=SPEED_RANGE.1)
                .speed(0.01)
                .suffix("×")
                .max_decimals(2),
        )
        .on_hover_text("Playback speed of the preview")
        .changed()
        {
            preview.set_speed(speed);
        }
        u.checkbox(&mut w.view.skeleton, icons::BONE)
            .on_hover_text("Draw the bones over both models");
    });
    let mut t = preview.time();
    let r = u.add(
        // Shown to the hundredth but not rounded: a rounding slider reports a change
        // every frame the time is not on the hundredth, which would pause playback.
        egui::Slider::new(&mut t, 0.0..=preview.duration().max(0.001))
            .custom_formatter(|v, _| format!("{v:.2} s")),
    );
    if r.changed() {
        let _ = preview.seek(t);
    }
    r.on_hover_text("Drag to scrub both models (the preview pauses)");
    if let Some(c) = clip_pick
        && let Err(e) = preview.set_clip(&c)
    {
        ui.error(e.to_string());
    }

    // The bone map (the import settings' rows) and the problems.
    let report = preview.report().clone();
    let extra: Vec<String> = preview
        .warnings()
        .iter()
        .filter(|x| !report.warnings.contains(x))
        .cloned()
        .collect();
    u.separator();
    let actions_height = 92.0;
    egui::ScrollArea::vertical()
        .id_salt("retarget_map")
        .max_height((u.available_height() - actions_height).max(160.0))
        .auto_shrink([false, true])
        .show(u, |u| {
            if super::import_animations::report_rows(u, &mut w.source, &report) {
                w.dirty = true;
            }
            for x in &extra {
                u.label(RichText::new(format!("{}  {x}", icons::WARNING)).color(PALETTE.warning));
            }
        });
    u.separator();
    actions(u, core, ui, w);
}

/// Apply, bake, and use the baked clips.
fn actions(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState, w: &mut RetargetWindow) {
    let target = file_name(&w.target).to_string();
    let source = file_name(&w.source.model).to_string();
    u.horizontal(|u| {
        if widgets::icon_text_button(u, icons::CHECK, &format!("Use on {target}"))
            .on_hover_text(format!(
                "Store this in {target}'s import settings: every instance of it plays {source}'s clips, retargeted when it loads (the bone map is kept)"
            ))
            .clicked()
        {
            let r = core.use_animation_source(&w.target, &w.source, None);
            ui.report(r, |_| format!("{target} now plays the clips of {source}"));
        }
        u.separator();
        let default = EditorCore::default_bake_path(&w.target, &w.source.model);
        u.add(
            egui::TextEdit::singleline(&mut w.out)
                .hint_text(default.as_str())
                .desired_width((u.available_width() - 110.0).max(80.0)),
        )
        .on_hover_text("The .glb the baked clips are written to");
        if widgets::icon_text_button(u, icons::DOWNLOAD_SIMPLE, "Bake clips")
            .on_hover_text(format!(
                "Write the clips retargeted onto {target}'s skeleton to a .glb of their own: they play on {target} (and on models built like it) without {source}"
            ))
            .clicked()
        {
            let out = w.out.trim();
            let r = core.bake_retargeted_clips(
                &w.target,
                &w.source,
                (!out.is_empty()).then_some(out),
            );
            if let Some(b) = ui.report(r, |b| format!("Baked {} clip(s) to {}", b.clips.len(), b.path)) {
                super::assets::refresh(core, ui, true);
                w.baked = Some(b);
            }
        }
    });
    if let Some(b) = w.baked.clone() {
        u.horizontal_wrapped(|u| {
            u.label(
                RichText::new(format!(
                    "{}  {} → {}",
                    icons::CHECK_CIRCLE,
                    b.clips.join(", "),
                    b.path
                ))
                .color(PALETTE.success),
            );
            if u.button(format!("Use baked clips on {target}"))
                .on_hover_text(format!(
                    "{target} borrows the baked file instead of {source} (in its import settings)"
                ))
                .clicked()
            {
                let baked = AnimationSource {
                    model: b.path.clone(),
                    ..AnimationSource::default()
                };
                let r = core.use_animation_source(&w.target, &baked, Some(&w.source.model));
                ui.report(r, |_| {
                    format!("{target} now plays the clips baked to {}", b.path)
                });
            }
        });
    } else {
        widgets::hint(
            u,
            "Use applies the retarget every time the target loads; Bake writes the retargeted clips to a file of their own.",
        );
    }
}

#[cfg(test)]
mod tests {
    use egui::vec2;
    use ember_runtime::renderer::samples::{BipedStyle, biped_glb};

    use super::super::commands::{self, Command};
    use super::super::harness::Harness;

    const HERO: &str = "assets/chars/hero.glb";
    const MANNEQUIN: &str = "assets/chars/mannequin.glb";

    /// Clicks the text `text` (or, for icon buttons, the text ending with it).
    fn click_text(h: &mut Harness, text: &str) {
        let r = h
            .find(text)
            .or_else(|| {
                h.texts()
                    .iter()
                    .find(|(t, _)| t.ends_with(&format!("  {text}")))
                    .map(|(_, r)| *r)
            })
            .unwrap_or_else(|| panic!("no `{text}`: {:?}", h.texts()));
        h.click(r.center());
        h.idle();
        h.idle();
    }

    /// From the selected hero: the window opens on it, the mannequin is picked as the
    /// source, both play side by side, a bone matched by hand shows in the preview at
    /// once, and the clips are baked and used.
    #[test]
    fn the_retarget_window_matches_bakes_and_applies() {
        let mut h = Harness::with_screen(vec2(1600.0, 1100.0));
        h.core
            .write_asset_bytes(HERO, &biped_glb(BipedStyle::Hero).unwrap())
            .unwrap();
        h.core
            .write_asset_bytes(MANNEQUIN, &biped_glb(BipedStyle::Mannequin).unwrap())
            .unwrap();
        super::super::assets::refresh(&h.core, &mut h.ui, true);
        let hero = h.core.import_model(HERO, None, None).unwrap();
        h.core.selection.set(Some(hero));
        h.idle();
        let ctx = h.ctx.clone();
        commands::run(Command::RetargetAnimations, &ctx, &mut h.core, &mut h.ui);
        h.idle();
        h.idle();
        assert_eq!(h.ui.retarget.as_ref().unwrap().target, HERO);
        assert!(
            h.find_containing("Pick the model whose animations")
                .is_some()
        );

        click_text(&mut h, "(pick a model)");
        click_text(&mut h, MANNEQUIN);
        h.idle();
        assert!(
            h.find("12 of 14 bones matched").is_some(),
            "{:?}",
            h.texts()
        );
        assert!(h.find("Clip: Walk").is_some());
        assert!(h.find("Source · mannequin.glb").is_some());
        assert!(h.find("Target · hero.glb").is_some());
        assert!(
            h.ui.retarget_preview.request.is_some(),
            "the window asks for its picture"
        );
        let p = h.core.retarget_preview().unwrap();
        assert!(p.playing, "{p:?}");
        let x = |side| p.world().global_transform(p.root(side)).translation().x;
        use crate::core::retarget::Side;
        assert!(x(Side::Source) < x(Side::Target));

        // A bone matched by hand reaches the preview at once (not saved).
        click_text(&mut h, "Bone map");
        let spine = h.find("spine_01").unwrap();
        let picker = h
            .texts()
            .iter()
            .filter(|(t, r)| t == "(none)" && (r.center().y - spine.center().y).abs() < 8.0)
            .map(|(_, r)| *r)
            .next()
            .unwrap_or_else(|| panic!("{:?}", h.texts()));
        h.click(picker.center());
        h.idle();
        click_text(&mut h, "mixamorig:Spine");
        h.idle();
        assert_eq!(h.core.retarget_preview().unwrap().info().matched, 13);
        assert!(h.find("13 of 14 bones matched").is_some());
        assert!(
            h.core
                .model_import_settings(HERO)
                .unwrap()
                .animation_sources
                .is_empty(),
            "nothing is saved yet"
        );

        click_text(&mut h, "Bake clips");
        let baked = "assets/chars/hero_from_mannequin.glb";
        assert!(h.core.project_dir.join(baked).is_file());
        click_text(&mut h, "Use baked clips on hero.glb");
        let stored = h.core.model_import_settings(HERO).unwrap();
        assert_eq!(stored.animation_sources.len(), 1);
        assert_eq!(stored.animation_sources[0].model, baked);

        click_text(&mut h, "Use on hero.glb");
        let stored = h.core.model_import_settings(HERO).unwrap();
        assert_eq!(stored.animation_sources.len(), 2);
        assert_eq!(stored.animation_sources[1].model, MANNEQUIN);
        assert_eq!(
            stored.animation_sources[1].bone_map["spine_01"],
            "mixamorig:Spine"
        );

        // Without the window nothing asks for the picture (the app then frees it).
        h.ui.retarget = None;
        h.ui.retarget_preview.request = None;
        h.idle();
        assert!(h.ui.retarget_preview.request.is_none());
    }
}
