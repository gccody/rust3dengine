//! The inspector panel: editors for every built-in component.
//!
//! The inspector edits a copy of the selected entity's [`EntityRecord`].
//! When the copy changes, it is written back through [`EditorCore`]; a
//! continuous interaction (dragging a value, typing in a field) becomes a
//! single undo step via `begin_edit` / `end_edit`.

use egui::{Color32, DragValue, Ui};
use ember_runtime::bindings::{field_value, value_to_field};
use ember_runtime::core::glam::{Vec3, Vec4};
use ember_runtime::core::scene::EntityRecord;
use ember_runtime::core::{
    AlphaMode, AudioListener, AudioSource, BodyType, Camera, Collider, ColliderShape, CombineRule,
    ComponentKind, DirectionalLight, EntityId, Material, MeshRenderer, MeshSource, Name,
    PointLight, Primitive, RigidBody, Script, Tags, Transform, Velocity, World,
};
use spark::{Type, Value};

use crate::core::EditorCore;

/// Persistent inspector state.
#[derive(Debug, Default)]
pub struct InspectorState {
    editing: bool,
    tags_text: Option<(EntityId, String)>,
}

fn vec3_edit(ui: &mut Ui, label: &str, v: &mut Vec3, speed: f64) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label(label);
        for (c, color) in [
            (&mut v.x, Color32::from_rgb(200, 70, 70)),
            (&mut v.y, Color32::from_rgb(80, 170, 70)),
            (&mut v.z, Color32::from_rgb(70, 110, 210)),
        ] {
            let r = ui.add(DragValue::new(c).speed(speed).max_decimals(4));
            ui.painter()
                .line_segment([r.rect.left_bottom(), r.rect.right_bottom()], (2.0, color));
            changed |= r.changed();
        }
    });
    changed
}

fn f32_edit(
    ui: &mut Ui,
    label: &str,
    v: &mut f32,
    speed: f64,
    range: std::ops::RangeInclusive<f32>,
) -> bool {
    ui.horizontal(|ui| {
        ui.label(label);
        ui.add(DragValue::new(v).speed(speed).range(range).max_decimals(4))
            .changed()
    })
    .inner
}

fn color3_edit(ui: &mut Ui, label: &str, c: &mut Vec3) -> bool {
    ui.horizontal(|ui| {
        ui.label(label);
        let mut rgb = [c.x, c.y, c.z];
        let changed = ui.color_edit_button_rgb(&mut rgb).changed();
        if changed {
            *c = Vec3::from_array(rgb);
        }
        changed
    })
    .inner
}

fn color4_edit(ui: &mut Ui, label: &str, c: &mut Vec4) -> bool {
    ui.horizontal(|ui| {
        ui.label(label);
        let mut rgba = egui::Rgba::from_rgba_unmultiplied(c.x, c.y, c.z, c.w);
        let changed = egui::color_picker::color_edit_button_rgba(
            ui,
            &mut rgba,
            egui::color_picker::Alpha::OnlyBlend,
        )
        .changed();
        if changed {
            *c = Vec4::new(rgba.r(), rgba.g(), rgba.b(), rgba.a());
        }
        changed
    })
    .inner
}

fn text_edit(ui: &mut Ui, label: &str, s: &mut String) -> bool {
    ui.horizontal(|ui| {
        ui.label(label);
        ui.text_edit_singleline(s).changed()
    })
    .inner
}

fn opt_path_edit(ui: &mut Ui, label: &str, p: &mut Option<String>) -> bool {
    let mut text = p.clone().unwrap_or_default();
    let changed = text_edit(ui, label, &mut text);
    if changed {
        *p = (!text.trim().is_empty()).then(|| text.trim().to_string());
    }
    changed
}

/// Draws a component header with a remove button. Returns
/// `(open, remove_clicked)`.
fn header(ui: &mut Ui, title: &str, removable: bool, add_body: impl FnOnce(&mut Ui)) -> bool {
    let mut remove = false;
    let id = ui.make_persistent_id(title);
    egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, true)
        .show_header(ui, |ui| {
            ui.strong(title);
            if removable {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_button("x")
                        .on_hover_text("Remove component")
                        .clicked()
                    {
                        remove = true;
                    }
                });
            }
        })
        .body(add_body);
    remove
}

fn primitive_name(p: Primitive) -> &'static str {
    match p {
        Primitive::Cube => "Cube",
        Primitive::Sphere => "Sphere",
        Primitive::Plane => "Plane",
        Primitive::Cylinder => "Cylinder",
        Primitive::Capsule => "Capsule",
        Primitive::Cone => "Cone",
    }
}

fn material_ui(ui: &mut Ui, m: &mut Material) -> bool {
    let mut c = false;
    c |= color4_edit(ui, "Base color", &mut m.base_color);
    c |= ui
        .add(egui::Slider::new(&mut m.metallic, 0.0..=1.0).text("Metallic"))
        .changed();
    c |= ui
        .add(egui::Slider::new(&mut m.roughness, 0.0..=1.0).text("Roughness"))
        .changed();
    c |= color3_edit(ui, "Emissive", &mut m.emissive);
    c |= f32_edit(
        ui,
        "Emissive strength",
        &mut m.emissive_strength,
        0.05,
        0.0..=1000.0,
    );
    ui.collapsing("Textures", |ui| {
        c |= opt_path_edit(ui, "Base color", &mut m.base_color_texture);
        c |= opt_path_edit(ui, "Metal/rough", &mut m.metallic_roughness_texture);
        c |= opt_path_edit(ui, "Normal", &mut m.normal_texture);
        c |= opt_path_edit(ui, "Occlusion", &mut m.occlusion_texture);
        c |= opt_path_edit(ui, "Emissive", &mut m.emissive_texture);
    });
    c |= ui.checkbox(&mut m.double_sided, "Double sided").changed();
    c |= alpha_mode_ui(ui, &mut m.alpha_mode);
    c |= ui
        .checkbox(&mut m.override_asset, "Override asset material")
        .changed();
    c
}

/// Alpha mode combo (opaque / mask with cutoff / blend).
fn alpha_mode_ui(ui: &mut Ui, mode: &mut AlphaMode) -> bool {
    const NAMES: [&str; 3] = ["Opaque", "Mask (alpha test)", "Blend (transparent)"];
    let current = match mode {
        AlphaMode::Opaque => 0,
        AlphaMode::Mask(_) => 1,
        AlphaMode::Blend => 2,
    };
    let mut selected = current;
    egui::ComboBox::from_label("Alpha mode")
        .selected_text(NAMES[current])
        .show_ui(ui, |ui| {
            for (i, name) in NAMES.iter().enumerate() {
                ui.selectable_value(&mut selected, i, *name);
            }
        });
    let mut changed = false;
    if selected != current {
        *mode = match selected {
            0 => AlphaMode::Opaque,
            1 => AlphaMode::Mask(AlphaMode::DEFAULT_CUTOFF),
            _ => AlphaMode::Blend,
        };
        changed = true;
    }
    if let AlphaMode::Mask(cutoff) = mode {
        changed |= ui
            .add(egui::Slider::new(cutoff, 0.0..=1.0).text("Alpha cutoff"))
            .changed();
    }
    changed
}

fn collider_ui(ui: &mut Ui, col: &mut Collider) -> bool {
    let mut c = false;
    let kind = match col.shape {
        ColliderShape::Box { .. } => 0,
        ColliderShape::Sphere { .. } => 1,
        ColliderShape::Capsule { .. } => 2,
        ColliderShape::Cylinder { .. } => 3,
    };
    let mut new_kind = kind;
    egui::ComboBox::from_label("Shape")
        .selected_text(["Box", "Sphere", "Capsule", "Cylinder"][kind])
        .show_ui(ui, |ui| {
            for (i, n) in ["Box", "Sphere", "Capsule", "Cylinder"].iter().enumerate() {
                ui.selectable_value(&mut new_kind, i, *n);
            }
        });
    if new_kind != kind {
        col.shape = match new_kind {
            0 => ColliderShape::Box {
                half_extents: Vec3::splat(0.5),
            },
            1 => ColliderShape::Sphere { radius: 0.5 },
            2 => ColliderShape::Capsule {
                half_height: 0.5,
                radius: 0.5,
            },
            _ => ColliderShape::Cylinder {
                half_height: 0.5,
                radius: 0.5,
            },
        };
        c = true;
    }
    match &mut col.shape {
        ColliderShape::Box { half_extents } => {
            c |= vec3_edit(ui, "Half extents", half_extents, 0.01)
        }
        ColliderShape::Sphere { radius } => c |= f32_edit(ui, "Radius", radius, 0.01, 0.0..=1e4),
        ColliderShape::Capsule {
            half_height,
            radius,
        }
        | ColliderShape::Cylinder {
            half_height,
            radius,
        } => {
            c |= f32_edit(ui, "Half height", half_height, 0.01, 0.0..=1e4);
            c |= f32_edit(ui, "Radius", radius, 0.01, 0.0..=1e4);
        }
    }
    c |= vec3_edit(ui, "Offset", &mut col.offset, 0.01);
    c |= f32_edit(ui, "Friction", &mut col.friction, 0.01, 0.0..=10.0);
    egui::ComboBox::from_label("Friction combine")
        .selected_text(format!("{:?}", col.friction_combine))
        .show_ui(ui, |ui| {
            for rule in CombineRule::ALL {
                c |= ui
                    .selectable_value(&mut col.friction_combine, rule, format!("{rule:?}"))
                    .changed();
            }
        });
    c |= f32_edit(ui, "Restitution", &mut col.restitution, 0.01, 0.0..=1.0);
    c |= f32_edit(ui, "Density", &mut col.density, 0.01, 0.0..=1e5);
    c |= ui.checkbox(&mut col.is_sensor, "Sensor").changed();
    c
}

fn value_edit(ui: &mut Ui, name: &str, ty: &Type, value: &mut Value) -> bool {
    ui.horizontal(|ui| {
        ui.label(name);
        match (ty, value) {
            (Type::Bool, Value::Bool(b)) => ui.checkbox(b, "").changed(),
            (Type::Int, Value::Int(i)) => ui.add(DragValue::new(i)).changed(),
            (Type::Float, Value::Float(f)) => ui
                .add(DragValue::new(f).speed(0.05).max_decimals(4))
                .changed(),
            (Type::Str, Value::Str(s)) => {
                let mut text = s.to_string();
                let changed = ui.text_edit_singleline(&mut text).changed();
                if changed {
                    *s = text.as_str().into();
                }
                changed
            }
            (Type::Vec2, Value::Vec2(v)) => {
                ui.add(DragValue::new(&mut v.x).speed(0.05)).changed()
                    | ui.add(DragValue::new(&mut v.y).speed(0.05)).changed()
            }
            (Type::Vec3, Value::Vec3(v)) => {
                ui.add(DragValue::new(&mut v.x).speed(0.05)).changed()
                    | ui.add(DragValue::new(&mut v.y).speed(0.05)).changed()
                    | ui.add(DragValue::new(&mut v.z).speed(0.05)).changed()
            }
            (Type::Entity, Value::Entity(e)) => {
                ui.label("#");
                ui.add(DragValue::new(e)).changed()
            }
            (_, v) => {
                ui.label(v.to_string());
                false
            }
        }
    })
    .inner
}

fn script_ui(
    ui: &mut Ui,
    core: &EditorCore,
    id: EntityId,
    script: &mut Script,
    playing_changes: &mut Vec<(String, Value)>,
) -> bool {
    let mut c = false;
    c |= text_edit(ui, "Path", &mut script.path);
    c |= ui.checkbox(&mut script.disabled, "Disabled").changed();
    let exports = core.script_exports(&script.path);
    if exports.is_empty() {
        return c;
    }
    ui.separator();
    ui.label(if core.is_playing() {
        "Fields (live)"
    } else {
        "Fields"
    });
    for e in &exports {
        if let Some(play) = &core.play {
            let Some(mut v) = play.sim.state.script_export(id, &e.name) else {
                continue;
            };
            if value_edit(ui, &e.name, &e.ty, &mut v) {
                playing_changes.push((e.name.clone(), v));
            }
            continue;
        }
        let mut v = script
            .fields
            .get(&e.name)
            .map(field_value)
            .and_then(|v| v.coerce_to(&e.ty))
            .unwrap_or_else(|| e.default.clone());
        let overridden = script.fields.contains_key(&e.name);
        ui.horizontal(|ui| {
            if value_edit(ui, &e.name, &e.ty, &mut v)
                && let Some(f) = value_to_field(&v)
            {
                script.fields.insert(e.name.clone(), f);
                c = true;
            }
            if overridden
                && ui
                    .small_button("reset")
                    .on_hover_text("Reset to script default")
                    .clicked()
            {
                script.fields.remove(&e.name);
                c = true;
            }
        });
    }
    // Drop overrides for fields that no longer exist.
    let before = script.fields.len();
    script
        .fields
        .retain(|k, _| exports.iter().any(|e| &e.name == k));
    c |= script.fields.len() != before;
    c
}

/// Draws the inspector for the selected entity.
pub fn show(ui: &mut Ui, core: &mut EditorCore, state: &mut InspectorState) {
    let Some(id) = core.selection else {
        ui.weak("Select an entity to inspect it.");
        end_if_idle(ui, core, state);
        return;
    };
    let Ok(original) = core.active_world().record(id) else {
        core.selection = None;
        return;
    };
    let mut rec = original.clone();
    let mut remove: Option<ComponentKind> = None;
    let mut live_fields = Vec::new();

    ui.horizontal(|ui| {
        ui.label(format!("#{}", id.0));
        let mut name = rec.name.clone().unwrap_or_default().0;
        if ui.text_edit_singleline(&mut name).changed() {
            rec.name = Some(Name(name));
        }
    });
    let tags_text = match &state.tags_text {
        Some((tid, t)) if *tid == id => t.clone(),
        _ => rec
            .tags
            .as_ref()
            .map(|t| t.0.join(", "))
            .unwrap_or_default(),
    };
    let mut tags = tags_text.clone();
    ui.horizontal(|ui| {
        ui.label("Tags");
        if ui.text_edit_singleline(&mut tags).changed() {
            let list: Vec<String> = tags
                .split(',')
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
                .collect();
            rec.tags = (!list.is_empty()).then_some(Tags(list));
        }
    });
    state.tags_text = Some((id, tags));
    ui.separator();

    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if let Some(t) = &mut rec.transform {
                header(ui, "Transform", false, |ui| {
                    vec3_edit(ui, "Position", &mut t.translation, 0.02);
                    let mut euler = t.euler_degrees();
                    if vec3_edit(ui, "Rotation", &mut euler, 0.5) {
                        t.set_euler_degrees(euler);
                    }
                    vec3_edit(ui, "Scale", &mut t.scale, 0.01);
                });
            }
            if let Some(cam) = &mut rec.camera
                && header(ui, "Camera", true, |ui| {
                    f32_edit(ui, "FOV (deg)", &mut cam.fov_y_degrees, 0.2, 1.0..=179.0);
                    f32_edit(ui, "Near", &mut cam.near, 0.01, 0.001..=1e4);
                    f32_edit(ui, "Far", &mut cam.far, 1.0, 0.01..=1e6);
                    ui.checkbox(&mut cam.primary, "Primary");
                })
            {
                remove = Some(ComponentKind::Camera);
            }
            if let Some(mr) = &mut rec.mesh_renderer
                && header(ui, "Mesh Renderer", true, |ui| {
                    match &mut mr.mesh {
                        MeshSource::Primitive(p) => {
                            egui::ComboBox::from_label("Mesh")
                                .selected_text(primitive_name(*p))
                                .show_ui(ui, |ui| {
                                    for q in Primitive::ALL {
                                        ui.selectable_value(p, q, primitive_name(q));
                                    }
                                });
                        }
                        MeshSource::Gltf { path, node } => {
                            ui.label(format!("glTF: {path} (node {node})"));
                        }
                    }
                    ui.checkbox(&mut mr.visible, "Visible");
                    ui.checkbox(&mut mr.cast_shadows, "Cast shadows");
                    ui.separator();
                    material_ui(ui, &mut mr.material);
                })
            {
                remove = Some(ComponentKind::MeshRenderer);
            }
            if let Some(l) = &mut rec.directional_light
                && header(ui, "Directional Light", true, |ui| {
                    color3_edit(ui, "Color", &mut l.color);
                    f32_edit(ui, "Intensity", &mut l.intensity, 0.05, 0.0..=1e5);
                    ui.checkbox(&mut l.cast_shadows, "Cast shadows");
                })
            {
                remove = Some(ComponentKind::DirectionalLight);
            }
            if let Some(l) = &mut rec.point_light
                && header(ui, "Point Light", true, |ui| {
                    color3_edit(ui, "Color", &mut l.color);
                    f32_edit(ui, "Intensity", &mut l.intensity, 0.1, 0.0..=1e6);
                    f32_edit(ui, "Range", &mut l.range, 0.1, 0.01..=1e4);
                })
            {
                remove = Some(ComponentKind::PointLight);
            }
            if let Some(rb) = &mut rec.rigid_body
                && header(ui, "Rigid Body", true, |ui| {
                    egui::ComboBox::from_label("Type")
                        .selected_text(format!("{:?}", rb.body_type))
                        .show_ui(ui, |ui| {
                            for t in [
                                BodyType::Dynamic,
                                BodyType::Fixed,
                                BodyType::KinematicPosition,
                                BodyType::KinematicVelocity,
                            ] {
                                ui.selectable_value(&mut rb.body_type, t, format!("{t:?}"));
                            }
                        });
                    f32_edit(
                        ui,
                        "Additional mass",
                        &mut rb.additional_mass,
                        0.05,
                        0.0..=1e6,
                    );
                    f32_edit(
                        ui,
                        "Linear damping",
                        &mut rb.linear_damping,
                        0.01,
                        0.0..=100.0,
                    );
                    f32_edit(
                        ui,
                        "Angular damping",
                        &mut rb.angular_damping,
                        0.01,
                        0.0..=100.0,
                    );
                    f32_edit(
                        ui,
                        "Gravity scale",
                        &mut rb.gravity_scale,
                        0.05,
                        -100.0..=100.0,
                    );
                    ui.checkbox(&mut rb.lock_rotations, "Lock rotations");
                    ui.checkbox(&mut rb.ccd, "Continuous collision");
                    ui.checkbox(&mut rb.can_sleep, "Can sleep");
                })
            {
                remove = Some(ComponentKind::RigidBody);
            }
            if let Some(v) = &mut rec.velocity
                && header(ui, "Velocity", true, |ui| {
                    vec3_edit(ui, "Linear", &mut v.linear, 0.05);
                    vec3_edit(ui, "Angular", &mut v.angular, 0.05);
                })
            {
                remove = Some(ComponentKind::Velocity);
            }
            if let Some(col) = &mut rec.collider
                && header(ui, "Collider", true, |ui| {
                    collider_ui(ui, col);
                })
            {
                remove = Some(ComponentKind::Collider);
            }
            if let Some(s) = &mut rec.script {
                let mut s2 = s.clone();
                if header(ui, "Script", true, |ui| {
                    script_ui(ui, core, id, &mut s2, &mut live_fields);
                }) {
                    remove = Some(ComponentKind::Script);
                }
                *s = s2;
            }
            if let Some(a) = &mut rec.audio_source
                && header(ui, "Audio Source", true, |ui| {
                    text_edit(ui, "Clip", &mut a.path);
                    f32_edit(ui, "Volume", &mut a.volume, 0.01, 0.0..=10.0);
                    f32_edit(ui, "Pitch", &mut a.pitch, 0.01, 0.01..=10.0);
                    f32_edit(ui, "Max distance", &mut a.max_distance, 0.1, 0.1..=1e4);
                    ui.checkbox(&mut a.looping, "Loop");
                    ui.checkbox(&mut a.spatial, "Spatial");
                    ui.checkbox(&mut a.play_on_start, "Play on start");
                })
            {
                remove = Some(ComponentKind::AudioSource);
            }
            if let Some(l) = &mut rec.audio_listener
                && header(ui, "Audio Listener", true, |ui| {
                    f32_edit(ui, "Volume", &mut l.volume, 0.01, 0.0..=10.0);
                })
            {
                remove = Some(ComponentKind::AudioListener);
            }
            ui.separator();
            ui.menu_button("+ Add Component", |ui| {
                for kind in ComponentKind::ALL {
                    if matches!(
                        kind,
                        ComponentKind::Name | ComponentKind::Tags | ComponentKind::Parent
                    ) {
                        continue;
                    }
                    if !rec.kinds().contains(kind) && ui.button(kind.name()).clicked() {
                        add_default(&mut rec, *kind);
                        ui.close();
                    }
                }
            });
        });

    if let Some(kind) = remove {
        clear_component(&mut rec, kind);
    }
    if rec != original {
        if !state.editing && core.play.is_none() {
            core.begin_edit("Inspector edit");
            state.editing = true;
        }
        let world = core.active_world_mut();
        if let Err(e) = world.set_record(&rec) {
            log::warn!("inspector: {e}");
        }
        world.update_global_transforms();
        if core.play.is_none() {
            core.dirty = true;
        }
    }
    if let Some(play) = &mut core.play {
        for (name, v) in live_fields {
            let _ = play.sim.state.set_script_export(id, &name, v);
        }
    }
    end_if_idle(ui, core, state);
}

fn end_if_idle(ui: &Ui, core: &mut EditorCore, state: &mut InspectorState) {
    let idle =
        ui.ctx().input(|i| !i.pointer.any_down()) && ui.ctx().memory(|m| m.focused().is_none());
    if state.editing && idle {
        core.end_edit();
        state.editing = false;
        state.tags_text = None;
    }
}

fn add_default(rec: &mut EntityRecord, kind: ComponentKind) {
    match kind {
        ComponentKind::Transform => rec.transform = Some(Transform::default()),
        ComponentKind::Camera => rec.camera = Some(Camera::default()),
        ComponentKind::MeshRenderer => rec.mesh_renderer = Some(MeshRenderer::default()),
        ComponentKind::DirectionalLight => {
            rec.directional_light = Some(DirectionalLight::default())
        }
        ComponentKind::PointLight => rec.point_light = Some(PointLight::default()),
        ComponentKind::RigidBody => rec.rigid_body = Some(RigidBody::default()),
        ComponentKind::Velocity => rec.velocity = Some(Velocity::default()),
        ComponentKind::Collider => rec.collider = Some(Collider::default()),
        ComponentKind::Script => rec.script = Some(Script::default()),
        ComponentKind::AudioSource => rec.audio_source = Some(AudioSource::default()),
        ComponentKind::AudioListener => rec.audio_listener = Some(AudioListener::default()),
        ComponentKind::Joint => rec.joint = Some(Default::default()),
        ComponentKind::CharacterController => rec.character_controller = Some(Default::default()),
        ComponentKind::MeshCollider => rec.mesh_collider = Some(Default::default()),
        ComponentKind::Name | ComponentKind::Tags | ComponentKind::Parent => {}
    }
}

fn clear_component(rec: &mut EntityRecord, kind: ComponentKind) {
    match kind {
        ComponentKind::Camera => rec.camera = None,
        ComponentKind::MeshRenderer => rec.mesh_renderer = None,
        ComponentKind::DirectionalLight => rec.directional_light = None,
        ComponentKind::PointLight => rec.point_light = None,
        ComponentKind::RigidBody => rec.rigid_body = None,
        ComponentKind::Velocity => rec.velocity = None,
        ComponentKind::Collider => rec.collider = None,
        ComponentKind::Script => rec.script = None,
        ComponentKind::AudioSource => rec.audio_source = None,
        ComponentKind::AudioListener => rec.audio_listener = None,
        ComponentKind::Joint => rec.joint = None,
        ComponentKind::CharacterController => rec.character_controller = None,
        ComponentKind::MeshCollider => rec.mesh_collider = None,
        _ => {}
    }
}

/// Entity display label for the hierarchy.
pub fn entity_label(world: &World, id: EntityId) -> String {
    let name = world.name(id);
    if name.is_empty() {
        format!("Entity #{}", id.0)
    } else {
        name
    }
}
