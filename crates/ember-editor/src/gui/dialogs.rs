//! Modal dialogs and the command palette.

use egui::{Align2, Color32, Key, RichText, Ui};
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::{EntityId, Script, Transform};

use super::commands;
use super::icons;
use super::state::{Dialog, PendingAction, UiState};
use super::theme::PALETTE;
use super::widgets;
use crate::core::EditorCore;
use ember_runtime::core::assets::AssetSource;

/// New-script templates: (name, description, source).
pub const SCRIPT_TEMPLATES: &[(&str, &str, &str)] = &[
    (
        "Empty",
        "Lifecycle hooks only.",
        "// Runs on the entity this script is attached to.\nexport var speed: float = 1.0\n\nfn on_start() {\n}\n\nfn on_update(dt: float) {\n}\n",
    ),
    (
        "Player controller",
        "WASD / arrow keys move a physics body, Space jumps. Needs a Rigid Body (lock rotation) and a Collider.",
        "// Player controller: WASD or arrow keys move, Space jumps.\n// Add a Rigid Body (Dynamic, Lock rotation on) and a Collider to this entity.\nexport var speed: float = 5.0\nexport var jump_speed: float = 5.0\n\nfn on_fixed_update(dt: float) {\n    let x = input.axis(\"A\", \"D\") + input.axis(\"Left\", \"Right\")\n    let z = input.axis(\"W\", \"S\") + input.axis(\"Up\", \"Down\")\n    var v = self.velocity\n    let dir = vec3(x, 0, z)\n    if dir.length() > 0.0 {\n        let d = dir.normalized() * speed\n        v.x = d.x\n        v.z = d.z\n    } else {\n        v.x = v.x * 0.8\n        v.z = v.z * 0.8\n    }\n    self.velocity = v\n}\n\nfn on_update(dt: float) {\n    let grounded = physics.raycast_from(self, self.world_position, vec3(0, -1, 0), 1.1)\n    if grounded and input.key_pressed(\"Space\") {\n        var v = self.velocity\n        v.y = jump_speed\n        self.velocity = v\n    }\n}\n",
    ),
    (
        "Rotator",
        "Spins the entity around its up axis.",
        "// Spins the entity around the Y axis.\nexport var degrees_per_second: float = 90.0\n\nfn on_update(dt: float) {\n    // quat.from_euler takes radians.\n    self.rotate(quat.from_euler(0, math.radians(degrees_per_second) * dt, 0))\n}\n",
    ),
    (
        "Follow camera",
        "Smoothly follows a target entity from behind and above. Put it on the camera.",
        "// Smoothly follows `target` (drag the player onto this field in the inspector).\nexport var target: entity\nexport var offset: vec3 = vec3(0, 4, 8)\nexport var smoothing: float = 5.0\n\nfn on_update(dt: float) {\n    if not target.valid() {\n        return\n    }\n    let goal = target.world_position + offset\n    let t = math.min(1.0, smoothing * dt)\n    self.position = self.position + (goal - self.position) * t\n    self.look_at(target.world_position)\n}\n",
    ),
    (
        "Collectible",
        "Destroys itself when something tagged \"player\" touches it. Make its collider a trigger.",
        "// A pickup: disappears when the player touches it.\n// Make this entity's collider a trigger (Is trigger) and tag the player \"player\".\nexport var spin_degrees: float = 120.0\n\nfn on_update(dt: float) {\n    self.rotate(quat.from_euler(0, math.radians(spin_degrees) * dt, 0))\n}\n\nfn on_collision(other: entity) {\n    if other.has_tag(\"player\") {\n        print(\"picked up \" + self.name)\n        world.destroy(self)\n    }\n}\n",
    ),
];

/// The index in [`SCRIPT_TEMPLATES`] of the template that fits the entity a
/// new script is attached to: a trigger is a pickup (Collectible), a camera
/// follows something, a dynamic body is a player; anything else starts
/// empty. Newcomers keep the suggestion, so it must not be a player
/// controller on a coin.
pub fn suggested_template(world: &ember_runtime::core::World, id: EntityId) -> usize {
    use ember_runtime::core::{BodyType, Camera, Collider, RigidBody};
    let index = |name: &str| {
        SCRIPT_TEMPLATES
            .iter()
            .position(|(n, _, _)| *n == name)
            .unwrap_or(0)
    };
    if world.get::<Collider>(id).is_some_and(|c| c.is_sensor) {
        index("Collectible")
    } else if world.has::<Camera>(id) {
        index("Follow camera")
    } else if world
        .get::<RigidBody>(id)
        .is_some_and(|b| b.body_type == BodyType::Dynamic)
    {
        index("Player controller")
    } else {
        0
    }
}

/// Draws a modal window with a title row; returns the body result and
/// whether it was dismissed (Escape or click outside).
pub(super) fn modal<R>(
    ctx: &egui::Context,
    id: &str,
    title: &str,
    icon: &str,
    width: f32,
    body: impl FnOnce(&mut Ui) -> R,
) -> (R, bool) {
    let resp = egui::Modal::new(egui::Id::unique(id))
        .backdrop_color(Color32::from_black_alpha(140))
        .frame(
            egui::Frame::popup(&ctx.global_style())
                .inner_margin(egui::Margin::same(16))
                .corner_radius(8),
        )
        .show(ctx, |u| {
            u.set_width(width);
            u.horizontal(|u| {
                u.label(RichText::new(icon).size(18.0).color(PALETTE.accent));
                u.label(RichText::new(title).heading());
            });
            u.add_space(8.0);
            body(u)
        });
    let escaped = resp.should_close();
    (resp.inner, escaped)
}

/// A full-width row of buttons laid out right to left, with a fixed
/// height: a right-to-left layout given the whole remaining height would
/// claim it, and a modal sized from its last frame would then never shrink
/// (it kept its tall size after its content got shorter). Every dialog's
/// button row goes through here.
pub(super) fn button_row<R>(u: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> egui::InnerResponse<R> {
    let row = egui::vec2(u.available_width(), 28.0);
    u.allocate_ui_with_layout(row, egui::Layout::right_to_left(egui::Align::Center), add)
}

/// The OK / Cancel row (Enter confirms when OK is enabled); returns
/// (ok, cancel).
pub(super) fn buttons(u: &mut Ui, ok: &str, ok_enabled: bool) -> (bool, bool) {
    let mut out = (false, false);
    u.add_space(10.0);
    button_row(u, |u| {
        let okb = u.add_enabled(
            ok_enabled,
            egui::Button::new(RichText::new(ok).color(Color32::WHITE))
                .fill(PALETTE.accent.gamma_multiply(0.85))
                .min_size(egui::vec2(90.0, 28.0)),
        );
        if okb.clicked() {
            out.0 = true;
        }
        if u.add(egui::Button::new("Cancel").min_size(egui::vec2(80.0, 28.0)))
            .clicked()
        {
            out.1 = true;
        }
    });
    if ok_enabled && u.input(|i| i.key_pressed(Key::Enter)) {
        out.0 = true;
    }
    out
}

/// Would Save As to `path` replace an existing file other than the open
/// scene's own?
pub(super) fn save_as_replaces(core: &EditorCore, path: &str) -> bool {
    ember_runtime::core::assets::normalize_path(path.trim())
        .is_ok_and(|p| p != core.scene_path && core.assets.exists(&p))
}

/// The file of a new material named `name` in `dir` (spaces become underscores).
pub fn new_material_path(dir: &str, name: &str) -> Result<String, String> {
    let stem = name.trim().replace(' ', "_");
    if stem.is_empty() {
        return Err("Enter a name".into());
    }
    if stem.contains('/') || stem.contains('\\') || stem.starts_with('.') {
        return Err("The name cannot contain slashes or start with a dot".into());
    }
    let stem = stem
        .strip_suffix(ember_runtime::core::lookdev::MATERIAL_EXTENSION)
        .unwrap_or(&stem);
    let file = format!("{stem}{}", ember_runtime::core::lookdev::MATERIAL_EXTENSION);
    let path = if dir.is_empty() {
        file
    } else {
        format!("{dir}/{file}")
    };
    ember_runtime::core::lookdev::material_path(&path).map_err(|e| e.to_string())
}

fn path_error(path: &str, must_end: &str) -> Option<String> {
    let p = path.trim();
    if p.is_empty() {
        return Some("Enter a name".into());
    }
    if ember_runtime::core::assets::normalize_path(p).is_err() {
        return Some("Use a project-relative path without `..`".into());
    }
    if !must_end.is_empty() && !p.ends_with(must_end) {
        return Some(format!("The file name must end with {must_end}"));
    }
    None
}

/// Draws the open dialog, if any.
pub fn show(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState) {
    let Some(dialog) = ui.dialog.clone() else {
        return;
    };
    match dialog {
        Dialog::UnsavedChanges(action) => {
            let scripts = super::script_editor::dirty_scripts(ui);
            let ((save, discard, cancel), esc) = modal(
                ctx,
                "unsaved",
                "Unsaved changes",
                icons::WARNING,
                420.0,
                |u| {
                    let docs = if matches!(action, PendingAction::ClosePrefab) {
                        core.prefab_mode().map(str::to_string).into_iter().collect()
                    } else {
                        core.unsaved_documents()
                    };
                    let mut what: Vec<String> = docs
                        .into_iter()
                        .map(|d| {
                            if d.ends_with(".prefab.ron") {
                                format!("the prefab {d}")
                            } else {
                                format!("the scene {d}")
                            }
                        })
                        .collect();
                    for s in &scripts {
                        what.push(s.clone());
                    }
                    u.label(format!("You have unsaved changes in {}.", what.join(", ")));
                    u.label(RichText::new("Save them before continuing?").color(PALETTE.text_dim));
                    u.add_space(12.0);
                    let mut r = (false, false, false);
                    button_row(u, |u| {
                        if widgets::primary_button(u, "Save").clicked() {
                            r.0 = true;
                        }
                        if u.add(
                            egui::Button::new(RichText::new("Don't save").color(PALETTE.error))
                                .min_size(egui::vec2(90.0, 26.0)),
                        )
                        .clicked()
                        {
                            r.1 = true;
                        }
                        if u.add(egui::Button::new("Cancel").min_size(egui::vec2(80.0, 26.0)))
                            .clicked()
                        {
                            r.2 = true;
                        }
                    });
                    r
                },
            );
            if cancel || esc {
                ui.dialog = None;
            } else if save {
                ui.dialog = None;
                for s in &scripts {
                    super::script_editor::save(core, ui, s);
                }
                // A script that could not be saved (changed on disk, a
                // write error) stops here: its tab says why and what to do.
                if let Some(s) = super::script_editor::dirty_scripts(ui).first() {
                    ui.focus_tab(super::state::Tab::Script(s.clone()));
                    return;
                }
                if matches!(action, PendingAction::ClosePrefab) {
                    super::prefab_ui::close(core, ui, true);
                    return;
                }
                if core.has_unsaved_changes() {
                    if core.is_playing() {
                        core.stop_play();
                    }
                    let r = core.save_all();
                    let saved =
                        super::data_safety::report_save(core, ui, r, Some(action.clone()), |p| {
                            format!("Saved {}", p.join(", "))
                        });
                    if saved.is_none() {
                        return;
                    }
                }
                commands::perform(core, ui, action);
            } else if discard {
                ui.dialog = None;
                if matches!(action, PendingAction::Quit | PendingAction::OpenProject(_)) {
                    // The user chose to lose the changes: the recovery
                    // copies go at exit, so nothing offers them again.
                    ui.safety.discarded = true;
                }
                // Discarding scripts: revert the buffers so nothing asks again.
                for s in &scripts {
                    if let Some(d) = ui.scripts.get_mut(s) {
                        d.text = d.saved.clone();
                    }
                }
                if !matches!(action, PendingAction::Quit) {
                    commands::discard_changes(core);
                }
                commands::perform(core, ui, action);
            }
        }
        Dialog::NewScene { mut name } => {
            let path = format!("scenes/{}.scene.ron", commands::file_stem(&name));
            let exists = core.project_dir.join(&path).exists();
            let ((ok, cancel), esc) =
                modal(ctx, "newscene", "New Scene", icons::FILE_PLUS, 380.0, |u| {
                    widgets::row(u, "Name", |u| {
                        u.add(egui::TextEdit::singleline(&mut name).desired_width(f32::INFINITY))
                            .request_focus()
                    });
                    widgets::row(u, "File", |u| {
                        u.label(RichText::new(&path).monospace().color(PALETTE.text_dim))
                    });
                    if exists {
                        u.label(
                            RichText::new(format!(
                                "{}  A scene with this name exists; choose another name.",
                                icons::WARNING
                            ))
                            .color(PALETTE.warning),
                        );
                    }
                    widgets::hint(
                        u,
                        "The new scene starts with a camera, a light and a floor.",
                    );
                    buttons(u, "Create", !exists && !name.trim().is_empty())
                });
            if cancel || esc {
                ui.dialog = None;
            } else if ok {
                ui.dialog = None;
                let r = core.new_scene(&path, name.trim());
                if ui.report(r, |_| format!("Created {path}")).is_some() {
                    starter_content(core);
                    let r = core.save_scene(None);
                    ui.report(r, |_| String::new());
                }
            } else {
                ui.dialog = Some(Dialog::NewScene { name });
            }
        }
        Dialog::SaveAs(mut path) => {
            let err = path_error(&path, ".scene.ron");
            let replaces = err.is_none() && save_as_replaces(core, &path);
            let ((ok, cancel), esc) = modal(
                ctx,
                "saveas",
                "Save Scene As",
                icons::FLOPPY_DISK,
                420.0,
                |u| {
                    widgets::row(u, "Path", |u| {
                        u.add(egui::TextEdit::singleline(&mut path).desired_width(f32::INFINITY))
                    });
                    if let Some(e) = &err {
                        u.label(RichText::new(e).color(PALETTE.error).small());
                    } else if replaces {
                        u.label(
                            RichText::new(format!(
                                "{}  A file with this name exists. Saving replaces it.",
                                icons::WARNING
                            ))
                            .color(PALETTE.warning),
                        );
                    }
                    buttons(u, if replaces { "Replace" } else { "Save" }, err.is_none())
                },
            );
            if cancel || esc {
                ui.dialog = None;
            } else if ok {
                ui.dialog = None;
                // Replacing an existing file only after the dialog said so.
                let r = core.save_scene_with(Some(path.trim()), replaces);
                super::data_safety::report_save(core, ui, r, None, |p| format!("Saved {p}"));
            } else {
                ui.dialog = Some(Dialog::SaveAs(path));
            }
        }
        Dialog::NewScript {
            mut name,
            mut template,
            attach_to,
        } => {
            let stem = commands::file_stem(&name);
            let path = format!("scripts/{stem}.spk");
            let exists = core.project_dir.join(&path).exists();
            let ((ok, cancel), esc) = modal(
                ctx,
                "newscript",
                "New Script",
                icons::FILE_CODE,
                460.0,
                |u| {
                    widgets::row(u, "Name", |u| {
                        let r = u.add(
                            egui::TextEdit::singleline(&mut name).desired_width(f32::INFINITY),
                        );
                        if u.memory(|m| m.focused().is_none()) {
                            r.request_focus();
                        }
                    });
                    widgets::row(u, "File", |u| {
                        u.label(RichText::new(&path).monospace().color(PALETTE.text_dim))
                    });
                    u.add_space(4.0);
                    u.label(RichText::new("Template").color(PALETTE.text_dim));
                    for (i, (t, desc, _)) in SCRIPT_TEMPLATES.iter().enumerate() {
                        u.radio_value(&mut template, i, RichText::new(*t).strong())
                            .on_hover_text(*desc);
                        u.horizontal(|u| {
                            u.add_space(24.0);
                            u.label(RichText::new(*desc).small().color(PALETTE.text_faint));
                        });
                    }
                    if let Some(id) = attach_to {
                        u.add_space(4.0);
                        u.label(
                            RichText::new(format!(
                                "{}  Will be attached to {}",
                                icons::LINK,
                                core.active_world().name(id)
                            ))
                            .color(PALETTE.accent),
                        );
                    }
                    if exists {
                        u.label(
                            RichText::new(format!(
                                "{}  {path} already exists — it will be attached, not overwritten.",
                                icons::INFO
                            ))
                            .color(PALETTE.warning),
                        );
                    }
                    buttons(
                        u,
                        if exists { "Attach" } else { "Create" },
                        !stem.is_empty(),
                    )
                },
            );
            if cancel || esc {
                ui.dialog = None;
            } else if ok {
                ui.dialog = None;
                let created = if exists {
                    true
                } else {
                    let src = SCRIPT_TEMPLATES
                        .get(template)
                        .map_or(SCRIPT_TEMPLATES[0].2, |t| t.2);
                    let r = core.write_script(&path, src, true);
                    ui.report(r, |_| format!("Created {path}")).is_some()
                };
                if created {
                    super::assets::refresh(core, ui, true);
                    if let Some(id) = attach_to {
                        commands::attach_script(core, ui, id, &path);
                    }
                    super::external_editor::open_script(core, ui, &path, None);
                }
            } else {
                ui.dialog = Some(Dialog::NewScript {
                    name,
                    template,
                    attach_to,
                });
            }
        }
        Dialog::Export(d) => super::export_dialog::show(ctx, core, ui, *d),
        Dialog::Import(d) => super::import_dialog::show(ctx, core, ui, *d),
        Dialog::ImportSettings(d) => super::import_dialog::show_settings(ctx, core, ui, *d),
        Dialog::NewMaterial { dir, mut name } => {
            let path = new_material_path(&dir, &name);
            let err = path.as_ref().err().cloned();
            let exists = path
                .as_ref()
                .is_ok_and(|p| core.project_dir.join(p).is_file());
            let ((ok, cancel), esc) = modal(
                ctx,
                "newmaterial",
                "New Material",
                icons::PALETTE,
                380.0,
                |u| {
                    widgets::row(u, "Name", |u| {
                        u.add(egui::TextEdit::singleline(&mut name).desired_width(f32::INFINITY))
                    });
                    match (&err, &path) {
                        (Some(e), _) => {
                            u.label(RichText::new(e).color(PALETTE.error).small());
                        }
                        (None, Ok(p)) if exists => {
                            u.label(
                                RichText::new(format!("{p} already exists"))
                                    .color(PALETTE.error)
                                    .small(),
                            );
                        }
                        (None, Ok(p)) => widgets::hint(u, &format!("Creates {p}")),
                        _ => {}
                    }
                    buttons(u, "Create", err.is_none() && !exists)
                },
            );
            if cancel || esc {
                ui.dialog = None;
            } else if let (true, Ok(p)) = (ok, &path) {
                ui.dialog = None;
                let r = core.create_material(p, None, false);
                if let Some(p) = ui.report(r, |p| format!("Created {p}")) {
                    super::assets::refresh(core, ui, true);
                    super::assets::open_material(core, ui, &p);
                }
            } else {
                ui.dialog = Some(Dialog::NewMaterial { dir, name });
            }
        }
        Dialog::CreatePrefab(id, mut path) => {
            let err = path_error(&path, ".prefab.ron");
            let exists = err.is_none() && core.project_dir.join(path.trim()).is_file();
            let ((ok, cancel), esc) = modal(
                ctx,
                "prefab",
                "Save as Prefab",
                icons::PACKAGE,
                420.0,
                |u| {
                    widgets::row(u, "Path", |u| {
                        u.add(egui::TextEdit::singleline(&mut path).desired_width(f32::INFINITY))
                    });
                    if let Some(e) = &err {
                        u.label(RichText::new(e).color(PALETTE.error).small());
                    }
                    if exists {
                        u.label(
                            RichText::new(format!(
                                "{}  A prefab with this name already exists. Saving replaces it, and instances of it in other scenes may lose their overrides.",
                                icons::WARNING
                            ))
                            .color(PALETTE.warning)
                            .small(),
                        );
                    }
                    widgets::hint(
                        u,
                        "Saves this entity and its children so you can place copies from the Assets panel.",
                    );
                    buttons(u, if exists { "Replace" } else { "Save" }, err.is_none())
                },
            );
            if cancel || esc {
                ui.dialog = None;
            } else if ok {
                ui.dialog = None;
                let r = core.create_prefab_with(id, path.trim(), exists);
                if let Some(p) = ui.report(r, |p| format!("Saved prefab {p}")) {
                    ui.toast(ember_runtime::LogLevel::Info, format!("Prefab saved: {p}"));
                    super::assets::refresh(core, ui, true);
                }
            } else {
                ui.dialog = Some(Dialog::CreatePrefab(id, path));
            }
        }
        Dialog::RenameAsset { from, mut to } => {
            let dir = from
                .rfind('/')
                .map_or(String::new(), |i| from[..i].to_string());
            let target = if dir.is_empty() {
                to.trim().to_string()
            } else {
                format!("{dir}/{}", to.trim())
            };
            let invalid = to.trim().is_empty()
                || to.contains('/')
                || to.contains('\\')
                || to.starts_with('.');
            let ((ok, cancel), esc) =
                modal(ctx, "rename", "Rename", icons::PENCIL_SIMPLE, 400.0, |u| {
                    widgets::row(u, "Name", |u| {
                        u.add(egui::TextEdit::singleline(&mut to).desired_width(f32::INFINITY))
                    });
                    widgets::hint(u, "References in the open scene are updated automatically.");
                    buttons(u, "Rename", !invalid && target != from)
                });
            if cancel || esc {
                ui.dialog = None;
            } else if ok {
                ui.dialog = None;
                let r = core.rename_asset(&from, &target);
                if let Some(p) = ui.report(r, |p| format!("Renamed to {p}")) {
                    rename_open_documents(ui, &from, &p);
                    super::assets::refresh(core, ui, true);
                }
            } else {
                ui.dialog = Some(Dialog::RenameAsset { from, to });
            }
        }
        Dialog::DuplicateArray {
            mut count,
            mut offset,
        } => {
            let ((ok, cancel), esc) = modal(
                ctx,
                "duplicate_array",
                "Duplicate Array",
                icons::DOTS_THREE,
                380.0,
                |u| {
                    widgets::row(u, "Copies", |u| {
                        u.add(
                            egui::DragValue::new(&mut count)
                                .range(1..=crate::core::MAX_ARRAY_COPIES),
                        )
                    });
                    widgets::row(u, "Offset", |u| {
                        let mut v = Vec3::from_array(offset);
                        let changed = widgets::vec3_fields(u, &mut v, 0.05);
                        if v.is_finite() {
                            offset = v.to_array();
                        }
                        changed
                    });
                    widgets::hint(
                        u,
                        "Each copy is shifted by the offset (world metres) from the previous one; 1 copy duplicates with an offset. One undo step.",
                    );
                    buttons(u, "Duplicate", count >= 1)
                },
            );
            if cancel || esc {
                ui.dialog = None;
            } else if ok {
                ui.dialog = None;
                super::level_tools::run_array_duplicate(core, ui, count, offset);
            } else {
                ui.dialog = Some(Dialog::DuplicateArray { count, offset });
            }
        }
        Dialog::DeleteAsset { path, usages } => {
            let mut show = false;
            let width = if usages.is_empty() { 400.0 } else { 520.0 };
            let ((ok, cancel), esc) = modal(ctx, "delete", "Delete", icons::TRASH, width, |u| {
                show = super::asset_tools::delete_dialog_body(u, &path, &usages);
                let label = if usages.is_empty() {
                    "Delete"
                } else {
                    "Delete anyway"
                };
                buttons(u, label, true)
            });
            if show {
                ui.dialog = None;
                super::search_panel::show_usages(core, ui, &path);
            } else if cancel || esc {
                ui.dialog = None;
            } else if ok {
                ui.dialog = None;
                let r = core.delete_asset(&path);
                if ui.report(r, |_| format!("Deleted {path}")).is_some() {
                    ui.scripts.remove(&path);
                    super::assets::refresh(core, ui, true);
                }
            }
        }
        Dialog::NewFolder { parent, mut name } => {
            let ((ok, cancel), esc) = modal(
                ctx,
                "newfolder",
                "New Folder",
                icons::FOLDER_PLUS,
                360.0,
                |u| {
                    widgets::row(u, "Name", |u| {
                        u.add(egui::TextEdit::singleline(&mut name).desired_width(f32::INFINITY))
                    });
                    buttons(u, "Create", !name.trim().is_empty() && !name.contains('/'))
                },
            );
            if cancel || esc {
                ui.dialog = None;
            } else if ok {
                ui.dialog = None;
                let p = if parent.is_empty() {
                    name.trim().to_string()
                } else {
                    format!("{parent}/{}", name.trim())
                };
                let r = core.create_folder(&p);
                if let Some(p) = ui.report(r, |p| format!("Created {p}")) {
                    ui.assets.dir = p;
                    super::assets::refresh(core, ui, true);
                }
            } else {
                ui.dialog = Some(Dialog::NewFolder { parent, name });
            }
        }
        Dialog::DiskConflict(then) => super::data_safety::conflict_dialog(ctx, core, ui, then),
        Dialog::Recover(sessions) => super::data_safety::recovery_dialog(ctx, core, ui, sessions),
        Dialog::RelinkPrefab(state) => super::data_safety::relink_dialog(ctx, core, ui, *state),
        Dialog::CloseScript(path) => {
            let ((save, discard, cancel), esc) = modal(
                ctx,
                "closescript",
                "Unsaved script",
                icons::WARNING,
                400.0,
                |u| {
                    u.label(format!("Save changes to {path} before closing?"));
                    u.add_space(12.0);
                    let mut r = (false, false, false);
                    button_row(u, |u| {
                        if widgets::primary_button(u, "Save").clicked() {
                            r.0 = true;
                        }
                        if u.add(
                            egui::Button::new(RichText::new("Don't save").color(PALETTE.error))
                                .min_size(egui::vec2(90.0, 26.0)),
                        )
                        .clicked()
                        {
                            r.1 = true;
                        }
                        if u.add(egui::Button::new("Cancel").min_size(egui::vec2(80.0, 26.0)))
                            .clicked()
                        {
                            r.2 = true;
                        }
                    });
                    r
                },
            );
            if cancel || esc {
                ui.dialog = None;
            } else if save || discard {
                ui.dialog = None;
                super::script_editor::close(core, ui, &path, save);
            }
        }
        Dialog::PlayWithErrors(problems) => {
            let mut open: Option<(String, usize, usize)> = None;
            let ((ok, cancel), esc) = modal(
                ctx,
                "playerrors",
                "Scripts have problems",
                icons::WARNING_CIRCLE,
                480.0,
                |u| {
                    u.label("These scripts used by the scene have problems and will not run:");
                    u.add_space(4.0);
                    egui::ScrollArea::vertical().max_height(220.0).show(u, |u| {
                        for (path, line, col, msg) in &problems {
                            let text = if *line > 0 {
                                format!("{}  {path}:{line}  {msg}", icons::WARNING_CIRCLE)
                            } else {
                                format!("{}  {path}  {msg}", icons::WARNING_CIRCLE)
                            };
                            if u.add(
                                egui::Label::new(
                                    RichText::new(text).color(PALETTE.error).monospace(),
                                )
                                .sense(egui::Sense::click()),
                            )
                            .on_hover_text("Open at this line")
                            .clicked()
                            {
                                open = Some((path.clone(), *line, *col));
                            }
                        }
                    });
                    buttons(u, "Play anyway", true)
                },
            );
            if let Some((p, l, c)) = open {
                ui.dialog = None;
                if l > 0 {
                    super::external_editor::open_script(core, ui, &p, Some((l, c)));
                }
            } else if cancel || esc {
                ui.dialog = None;
            } else if ok {
                ui.dialog = None;
                commands::start_play(core, ui);
            }
        }
        Dialog::Preferences => {
            let max_h = (ui.screen.y * 0.7).max(240.0);
            let (ok, esc) = modal(ctx, "prefs", "Preferences", icons::GEAR, 480.0, |u| {
                egui::ScrollArea::vertical().max_height(max_h).show(u, |u| {
                    let mut c = false;
                    u.label(RichText::new("Interface").color(PALETTE.text_dim));
                    c |= widgets::row(u, "UI scale", |u| {
                        u.add(egui::Slider::new(&mut ui.prefs.ui_scale, 0.6..=2.5).step_by(0.05))
                            .changed()
                    });
                    c |= widgets::bool_row(
                        u,
                        "Clear console on play",
                        &mut ui.prefs.clear_console_on_play,
                    );
                    u.add_space(6.0);
                    u.label(RichText::new("Scene view camera").color(PALETTE.text_dim));
                    c |= widgets::f32_row(
                        u,
                        "Fly speed",
                        &mut ui.prefs.camera_speed,
                        0.05,
                        0.05..=50.0,
                    );
                    c |= widgets::f32_row(
                        u,
                        "Look sensitivity",
                        &mut ui.prefs.look_sensitivity,
                        0.05,
                        0.1..=5.0,
                    );
                    c |= widgets::bool_row(u, "Invert Y", &mut ui.prefs.invert_y);
                    u.add_space(6.0);
                    u.label(RichText::new("Snapping").color(PALETTE.text_dim));
                    c |= widgets::f32_row(
                        u,
                        "Move step",
                        &mut ui.prefs.snap_translate,
                        0.01,
                        0.001..=1000.0,
                    );
                    c |= widgets::f32_row(
                        u,
                        "Rotate step (°)",
                        &mut ui.prefs.snap_rotate,
                        0.5,
                        0.1..=180.0,
                    );
                    c |= widgets::f32_row(
                        u,
                        "Scale step",
                        &mut ui.prefs.snap_scale,
                        0.01,
                        0.001..=100.0,
                    );
                    u.add_space(6.0);
                    if super::keymap_ui::prefs_section(u, ui) {
                        ui.prefs_save_now = true;
                        c = true;
                    }
                    u.add_space(6.0);
                    // Not sanitized while typing (an emptied command field would
                    // snap back); saved when the window closes.
                    if super::external_editor::prefs_section(u, ui) {
                        ui.prefs_dirty = true;
                    }
                    if c {
                        ui.prefs.sanitize();
                        ui.prefs_dirty = true;
                    }
                });
                u.add_space(10.0);
                button_row(u, |u| widgets::primary_button(u, "Done").clicked()).inner
            });
            if ok || esc {
                if ui.dialog == Some(Dialog::Preferences) {
                    ui.dialog = None;
                }
                ui.prefs_save_now |= ui.prefs_dirty;
            }
        }
        Dialog::Shortcuts => super::keymap_ui::dialog(ctx, ui),
        Dialog::About => {
            let (done, esc) = modal(ctx, "about", "About Ember", icons::FIRE, 380.0, |u| {
                u.label(format!("Ember Editor {}", env!("CARGO_PKG_VERSION")));
                u.label(
                    RichText::new("A 3D game engine with the Spark scripting language.")
                        .color(PALETTE.text_dim),
                );
                u.add_space(6.0);
                u.label(
                    RichText::new("Fonts: Inter, JetBrains Mono (OFL) · Icons: Phosphor (MIT)")
                        .small()
                        .color(PALETTE.text_faint),
                );
                u.add_space(8.0);
                button_row(u, |u| widgets::primary_button(u, "Close").clicked()).inner
            });
            if done || esc {
                ui.dialog = None;
            }
        }
    }
}

/// Moves open script documents and their tabs after a file or folder rename.
pub fn rename_open_documents(ui: &mut UiState, from: &str, to: &str) {
    let remap = |p: &str| -> Option<String> {
        if p == from {
            Some(to.to_string())
        } else {
            p.strip_prefix(&format!("{from}/"))
                .map(|rest| format!("{to}/{rest}"))
        }
    };
    let keys: Vec<String> = ui.scripts.keys().cloned().collect();
    for k in keys {
        if let Some(n) = remap(&k)
            && let Some(doc) = ui.scripts.remove(&k)
        {
            ui.scripts.insert(n, doc);
        }
    }
    for (_, tab) in ui.dock.iter_all_tabs_mut() {
        if let super::state::Tab::Script(p) = tab
            && let Some(n) = remap(p)
        {
            *p = n;
        }
    }
}

/// Fills a new scene with a camera, a sun and a floor so it is not a void.
pub fn starter_content(core: &mut EditorCore) {
    use ember_runtime::core::{
        BodyType, Camera, Collider, DirectionalLight, Material, MeshRenderer, Primitive, RigidBody,
    };
    let _ = core.edit("Starter content", |w, _| {
        let cam = w.spawn_named("Main Camera");
        let _ = w.insert(
            cam,
            Transform::from_translation(Vec3::new(0.0, 4.0, 9.0)).looking_at(Vec3::ZERO, Vec3::Y),
        );
        let _ = w.insert(cam, Camera::default());
        let sun = w.spawn_named("Sun");
        let _ = w.insert(
            sun,
            Transform::from_translation(Vec3::new(4.0, 8.0, 4.0)).looking_at(Vec3::ZERO, Vec3::Y),
        );
        let _ = w.insert(sun, DirectionalLight::default());
        let floor = w.spawn_named("Floor");
        let mut t = Transform::from_translation(Vec3::new(0.0, -0.1, 0.0));
        t.scale = Vec3::new(20.0, 0.2, 20.0);
        let _ = w.insert(floor, t);
        let _ = w.insert(
            floor,
            MeshRenderer::primitive(Primitive::Cube, Material::color(Vec3::splat(0.55))),
        );
        let _ = w.insert(
            floor,
            RigidBody {
                body_type: BodyType::Fixed,
                ..RigidBody::default()
            },
        );
        let _ = w.insert(floor, Collider::default());
        Ok(())
    });
    let _ = Script::default();
}

/// Draws the command palette (Ctrl+K): fuzzy search over commands, assets,
/// entities and components to add (see [`super::palette`]).
pub fn palette(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState) {
    let Some(mut st) = ui.palette.take() else {
        return;
    };
    let items = super::palette::entries(ctx, core, ui, &st.query);
    if st.index >= items.len() {
        st.index = items.len().saturating_sub(1);
    }
    let mut chosen: Option<super::palette::PaletteAction> = None;
    let mut close = false;
    let (up, down, enter, esc) = ctx.input(|i| {
        (
            i.key_pressed(Key::ArrowUp),
            i.key_pressed(Key::ArrowDown),
            i.key_pressed(Key::Enter),
            i.key_pressed(Key::Escape),
        )
    });
    if up {
        st.index = st.index.saturating_sub(1);
    }
    if down && st.index + 1 < items.len() {
        st.index += 1;
    }
    if enter && let Some(it) = items.get(st.index) {
        chosen = Some(it.action.clone());
    }
    if esc {
        close = true;
    }
    let screen = ctx.content_rect();
    egui::Area::new(egui::Id::unique("palette"))
        .order(egui::Order::Foreground)
        .pivot(Align2::CENTER_TOP)
        .fixed_pos(egui::pos2(screen.center().x, screen.min.y + 80.0))
        .show(ctx, |a| {
            egui::Frame::popup(&ctx.global_style())
                .inner_margin(10)
                .corner_radius(8)
                .show(a, |a| {
                    a.set_width(560.0);
                    let r = widgets::search_field(
                        a,
                        &mut st.query,
                        "Type a command, asset, entity or component name…",
                    );
                    r.request_focus();
                    if r.changed() {
                        st.index = 0;
                    }
                    a.add_space(6.0);
                    // The area remembers last frame's size: ask for the
                    // rows' height so the list grows when results appear.
                    let rows_h = items.len() as f32 * (a.spacing().interact_size.y + 4.0);
                    egui::ScrollArea::vertical()
                        .max_height(360.0)
                        .min_scrolled_height(rows_h.min(360.0))
                        .show(a, |a| {
                            for (i, entry) in items.iter().enumerate() {
                                let (label, right, item) =
                                    (&entry.label, &entry.hint, &entry.action);
                                let sel = i == st.index;
                                let resp = a
                                    .horizontal(|a| {
                                        let r = a.selectable_label(sel, label.as_str());
                                        a.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |a| {
                                                a.label(
                                                    RichText::new(right)
                                                        .small()
                                                        .color(PALETTE.text_faint),
                                                );
                                            },
                                        );
                                        r
                                    })
                                    .inner;
                                if sel {
                                    resp.scroll_to_me(None);
                                }
                                if resp.clicked() {
                                    chosen = Some(item.clone());
                                }
                            }
                            if items.is_empty() {
                                a.label(RichText::new("No results").color(PALETTE.text_faint));
                            }
                        });
                });
        });
    if ctx.input(|i| i.pointer.any_pressed()) && !ctx.is_pointer_over_egui() {
        close = true;
    }
    if let Some(action) = chosen {
        ui.palette = None;
        super::palette::run(ctx, core, ui, action);
        return;
    }
    if !close {
        ui.palette = Some(st);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The height of a modal with `lines` rows above the OK / Cancel row,
    /// after a few frames (egui sizes areas from the previous frame).
    fn modal_height(ctx: &egui::Context, lines: usize) -> f32 {
        modal_height_with(ctx, lines, &|u| {
            buttons(u, "OK", true);
        })
    }

    /// The height of a modal with `lines` labels and then `row`.
    fn modal_height_with(ctx: &egui::Context, lines: usize, row: &dyn Fn(&mut Ui)) -> f32 {
        let mut height = 0.0;
        for _ in 0..4 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280.0, 900.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                let ctx = ui.ctx().clone();
                modal(&ctx, "height-test", "Test", icons::EXPORT, 400.0, |u| {
                    for i in 0..lines {
                        u.label(format!("line {i}"));
                    }
                    row(u);
                    height = u.min_rect().height();
                });
            });
            out.textures_delta.clear();
        }
        height
    }

    #[test]
    fn modals_shrink_when_their_content_does() {
        // Testers saw the Export dialog keep its tall size after switching
        // to a target with less text.
        let ctx = egui::Context::default();
        let short = modal_height(&ctx, 2);
        let tall = modal_height(&ctx, 20);
        assert!(tall > short + 100.0, "{tall} vs {short}");
        let again = modal_height(&ctx, 2);
        assert!((again - short).abs() < 1.0, "{again} vs {short}");
        // The other dialogs' rows (Preferences, Shortcuts, About, unsaved
        // changes) use the same fixed-height row.
        let ctx = egui::Context::default();
        let row = |u: &mut Ui| {
            button_row(u, |u| {
                let _ = widgets::primary_button(u, "Close");
                let _ = u.button("Don't save");
            });
        };
        let short = modal_height_with(&ctx, 2, &row);
        let tall = modal_height_with(&ctx, 20, &row);
        let again = modal_height_with(&ctx, 2, &row);
        assert!(short < 120.0, "{short}");
        assert!(tall > short + 100.0, "{tall} vs {short}");
        assert!((again - short).abs() < 1.0, "{again} vs {short}");
    }

    #[test]
    fn new_material_paths() {
        assert_eq!(
            new_material_path("art", " Rusty Metal ").unwrap(),
            "art/Rusty_Metal.material.ron"
        );
        assert_eq!(
            new_material_path("", "red.material.ron").unwrap(),
            "red.material.ron"
        );
        assert!(new_material_path("art", "  ").is_err());
        assert!(new_material_path("art", "../x").is_err());
        assert!(new_material_path("art", ".hidden").is_err());
    }

    #[test]
    fn save_as_onto_another_existing_file_needs_confirmation() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.write_asset_text("scenes/other.scene.ron", "(version: 1, entities: [])")
            .unwrap();
        assert!(save_as_replaces(&core, "scenes/other.scene.ron"));
        assert!(save_as_replaces(&core, " scenes/other.scene.ron "));
        assert!(!save_as_replaces(&core, "scenes/free.scene.ron"));
        let own = core.scene_path.clone();
        assert!(
            !save_as_replaces(&core, &own),
            "its own file is a plain save"
        );
    }

    #[test]
    fn script_templates_compile() {
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        for (name, _, src) in SCRIPT_TEMPLATES {
            let d = core.check_script_source("scripts/t.spk", src);
            assert!(
                d.is_empty(),
                "template {name} has errors: {:?}",
                d.iter().map(|d| d.to_string()).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn new_scripts_suggest_a_template_for_the_entity() {
        use ember_runtime::core::{BodyType, Camera, Collider, RigidBody, World};
        let name = |w: &World, id| SCRIPT_TEMPLATES[suggested_template(w, id)].0;
        let mut w = World::new();
        let plain = w.spawn_named("Empty");
        assert_eq!(name(&w, plain), "Empty");
        let coin = w.spawn_named("Coin");
        w.insert(
            coin,
            Collider {
                is_sensor: true,
                ..Collider::default()
            },
        )
        .unwrap();
        assert_eq!(name(&w, coin), "Collectible");
        let wall = w.spawn_named("Wall");
        w.insert(wall, Collider::default()).unwrap();
        assert_eq!(name(&w, wall), "Empty");
        let cam = w.spawn_named("Camera");
        w.insert(cam, Camera::default()).unwrap();
        assert_eq!(name(&w, cam), "Follow camera");
        let ball = w.spawn_named("Ball");
        w.insert(ball, RigidBody::default()).unwrap();
        assert_eq!(name(&w, ball), "Player controller");
        let floor = w.spawn_named("Floor");
        w.insert(
            floor,
            RigidBody {
                body_type: BodyType::Fixed,
                ..RigidBody::default()
            },
        )
        .unwrap();
        assert_eq!(name(&w, floor), "Empty");
    }

    #[test]
    fn rotating_templates_convert_degrees() {
        // `quat.from_euler` takes radians; the templates expose degrees.
        for (name, _, src) in SCRIPT_TEMPLATES {
            if src.contains("from_euler") {
                assert!(src.contains("math.radians("), "template {name}");
            }
        }
    }

    #[test]
    fn renaming_moves_open_script_tabs() {
        let mut ui = UiState::default();
        ui.scripts
            .insert("scripts/a.spk".into(), Default::default());
        ui.open_tab(super::super::state::Tab::Script("scripts/a.spk".into()));
        ui.apply_tab_requests();
        rename_open_documents(&mut ui, "scripts", "code");
        assert!(ui.scripts.contains_key("code/a.spk"));
        assert!(ui.has_tab(&super::super::state::Tab::Script("code/a.spk".into())));
        assert!(!ui.has_tab(&super::super::state::Tab::Script("scripts/a.spk".into())));
    }

    #[test]
    fn path_validation() {
        assert!(path_error("", ".spk").is_some());
        assert!(path_error("../x.spk", ".spk").is_some());
        assert!(path_error("scripts/x.txt", ".spk").is_some());
        assert!(path_error("scripts/x.spk", ".spk").is_none());
    }

    #[test]
    fn starter_content_is_one_undo_step() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.new_scene("scenes/b.scene.ron", "B").unwrap();
        starter_content(&mut core);
        assert_eq!(core.world.len(), 3);
        assert!(core.world.find_by_name("Floor").is_some());
        core.undo().unwrap();
        assert_eq!(core.world.len(), 0);
    }
}
