//! The inspector panel: edits the components of the selection.
//!
//! The core components have hand-made editors (tooltips, sensible ranges,
//! pickers, helper actions such as "fit collider to mesh"); every other
//! component — including ones added to the engine later — is edited through
//! its JSON form ([`super::reflect`]). Edits go through [`EditorCore`]: a
//! continuous interaction (dragging a value, typing in a field) becomes one
//! undo step via `begin_edit` / `end_edit`. With several entities selected,
//! a change made on the primary entity is applied as a minimal patch to
//! every other selected entity that has the same component.

use std::collections::BTreeMap;

use egui::{RichText, Ui};
use ember_runtime::core::glam::{EulerRot, Quat, Vec3};
use ember_runtime::core::render_features::DepthOfField;
use ember_runtime::core::scene::EntityRecord;
use ember_runtime::core::{
    AlphaMode, AudioSource, BodyType, Camera, Collider, ColliderShape, CombineRule, ComponentKind,
    EntityId, Joint, MeshRenderer, MeshSource, Name, Primitive, RigidBody, Tags, Transform, World,
};
use serde_json::Value as Json;
use spark::{Type, Value};

use super::commands;
use super::icons;
use super::reflect::{self, FieldCtx};
use super::simple_mode;
use super::state::{Dialog, UiState};
use super::theme::PALETTE;
use super::widgets::{self, component_card, row, row_with_tip};
use crate::core::EditorCore;

/// Persistent inspector state.
#[derive(Debug, Default)]
pub struct InspectorState {
    editing: bool,
    new_tag: String,
    add_filter: String,
    /// Rename (F2 while the inspector has the keyboard): focus the name
    /// field of this entity with its text selected.
    pub focus_name: Option<EntityId>,
}

impl InspectorState {
    /// Closes the inspector's pending edit, so a tool that opens its own undo step (a
    /// viewport handle drag) does not merge into it or close it under the wrong label.
    pub fn end_edit(&mut self, core: &mut EditorCore) {
        if self.editing {
            core.end_edit();
            self.editing = false;
        }
    }
}

/// Display metadata of a component kind.
#[derive(Debug)]
pub struct ComponentInfo {
    /// Title ("Rigid Body").
    pub title: String,
    /// Icon glyph.
    pub icon: &'static str,
    /// Add-menu category.
    pub category: &'static str,
    /// One-line description.
    pub description: &'static str,
}

/// Metadata for a component (falls back to a prettified name).
pub fn component_info(kind: ComponentKind) -> ComponentInfo {
    let (title, icon, category, description): (&str, &str, &str, &str) = match kind.name() {
        "transform" => (
            "Transform",
            icons::ARROWS_OUT_CARDINAL,
            "Core",
            "Position, rotation and scale relative to the parent.",
        ),
        "camera" => (
            "Camera",
            icons::VIDEO_CAMERA,
            "Rendering",
            "Renders the game view. The primary camera is used when playing.",
        ),
        "mesh_renderer" => (
            "Mesh Renderer",
            icons::CUBE,
            "Rendering",
            "Draws a primitive or model mesh with a PBR material.",
        ),
        "directional_light" => (
            "Directional Light",
            icons::SUN,
            "Rendering",
            "Sun-like light from one direction; can cast shadows.",
        ),
        "point_light" => (
            "Point Light",
            icons::LIGHTBULB,
            "Rendering",
            "Light radiating from a point up to a range.",
        ),
        "spot_light" => (
            "Spot Light",
            icons::FLASHLIGHT,
            "Rendering",
            "A cone of light (a torch, a stage light) along the entity's forward axis.",
        ),
        "rigid_body" => (
            "Rigid Body",
            icons::ATOM,
            "Physics",
            "Makes the entity take part in the physics simulation.",
        ),
        "velocity" => (
            "Velocity",
            icons::WIND,
            "Physics",
            "Initial linear and angular velocity of a rigid body.",
        ),
        "collider" => (
            "Collider",
            icons::BOUNDING_BOX,
            "Physics",
            "Collision shape. Sensors detect overlaps without blocking.",
        ),
        "script" => (
            "Script",
            icons::CODE,
            "Scripting",
            "Runs a Spark script on this entity.",
        ),
        "audio_source" => (
            "Audio Source",
            icons::SPEAKER_HIGH,
            "Audio",
            "Plays a sound clip, optionally positioned in 3D.",
        ),
        "audio_listener" => (
            "Audio Listener",
            icons::EAR,
            "Audio",
            "The ears of the scene (usually on the camera).",
        ),
        "animator" => (
            "Animator",
            icons::FILM_STRIP,
            "Animation",
            "Plays the animation clips of a glTF model on its node hierarchy.",
        ),
        "skin" => (
            "Skin",
            icons::BONE,
            "Animation",
            "Deforms a mesh with joint entities (set up automatically on model import).",
        ),
        "morph_weights" => (
            "Morph Weights",
            icons::SLIDERS_HORIZONTAL,
            "Animation",
            "Blend-shape weights of a morph-target mesh.",
        ),
        "joint" => (
            "Joint",
            icons::LINK,
            "Physics",
            "Connects this body to another: hinge, slider, ball, fixed, distance or spring.",
        ),
        "character_controller" => (
            "Character Controller",
            icons::PERSON_SIMPLE_RUN,
            "Physics",
            "Moves a character from a script (self.walk and self.jump, or move_and_slide): gravity, jumps, steps, slopes, ground snapping, moving platforms.",
        ),
        "vehicle" => (
            "Vehicle",
            icons::STEERING_WHEEL,
            "Physics",
            "A car or truck on raycast wheels (child Vehicle Wheel entities): scripts set engine force, brake and steering.",
        ),
        "vehicle_wheel" => (
            "Vehicle Wheel",
            icons::STEERING_WHEEL,
            "Physics",
            "One wheel of the Vehicle on its parent: suspension, grip and whether the engine or steering drives it.",
        ),
        "particle_emitter" => (
            "Particle Emitter",
            icons::FIRE,
            "Rendering",
            "Emits camera-facing particles: fire, smoke, sparks, dust, magic.",
        ),
        "lod" => (
            "Level of Detail",
            icons::STACK,
            "Rendering",
            "Swaps the mesh for coarser ones (or hides it) as it gets small on screen.",
        ),
        "mesh_collider" => (
            "Mesh Collider",
            icons::POLYGON,
            "Physics",
            "Collision from a model's triangles or convex hull, a heightfield, or points and triangles stored in the scene.",
        ),
        "reflection_probe" => (
            "Reflection Probe",
            icons::PLANET,
            "Rendering",
            "Captures the surroundings for accurate reflections and ambient light inside its box.",
        ),
        "post_process_volume" => (
            "Post-process Volume",
            icons::FILM_STRIP,
            "Rendering",
            "Color grading that blends in as the camera enters its box (or everywhere when global).",
        ),
        "sequence_player" => (
            "Sequence Player",
            icons::FILM_STRIP,
            "Animation",
            "Plays a sequence (a cinematic made in the timeline): moves, lights, camera cuts, animations, sounds and events.",
        ),
        "network_sync" => (
            "Network Sync",
            icons::GLOBE,
            "Multiplayer",
            "Sends this entity to the other players of an online game: its transform, velocity and the listed script variables, shown smoothly (interpolated). Its owner's game is the one that sends.",
        ),
        "blockout" => (
            "Blockout",
            icons::STACK,
            "Level",
            "Parametric stairs or ramp: change a parameter and the parts are rebuilt.",
        ),
        other => super::ui_tools::component_info(other)
            .or_else(|| super::nav_tools::component_info(other))
            .or_else(|| super::inspector_decal::component_info(other))
            .or_else(|| super::lighting_ui::component_info(other))
            .or_else(|| super::inspector_ik::component_info(other))
            .or_else(|| super::inspector_paths::component_info(other))
            .unwrap_or(("", icons::PUZZLE_PIECE, "Other", "")),
    };
    ComponentInfo {
        title: if title.is_empty() {
            reflect::pretty(kind.name())
        } else {
            title.to_string()
        },
        icon,
        category,
        description,
    }
}

/// Components the user never edits directly.
/// Internal components that are not offered in "Add Component" menus.
pub fn hidden_kind(kind: ComponentKind) -> bool {
    matches!(
        kind.name(),
        "name"
            | "tags"
            | "parent"
            | "sibling_order"
            | "prefab_instance"
            | "inactive"
            | "editor_flags"
    )
}

/// The rigid body types as the inspector names them, with what each is
/// for (in [`BodyType`] order: dynamic, fixed, kinematic by position, by
/// velocity).
pub const BODY_TYPE_NAMES: [(&str, &str); 4] = [
    (
        "Dynamic — moved by physics",
        "Falls, gets pushed and bounces (crates, balls, debris).",
    ),
    (
        "Static — never moves",
        "Like an anchored part: floors, walls and scenery that others collide with.",
    ),
    (
        "Kinematic — moved by script",
        "Moves only where a script or animation puts it and pushes dynamic bodies aside (platforms, doors, characters).",
    ),
    (
        "Kinematic — script sets velocity",
        "A kinematic body a script drives by setting its velocity (conveyors, elevators).",
    ),
];

/// Where a component's card goes in the inspector (lower first): the
/// parameters that define what an object *is* (a blockout piece's shape)
/// come before its transform, so on a small screen they are in view
/// without scrolling; everything else follows in its usual order.
pub fn card_rank(kind: &str) -> u8 {
    match kind {
        "blockout" => 0,
        "transform" => 1,
        _ => 2,
    }
}

/// Room the header's Simple toggle takes beside the name field (`compact`:
/// the icon alone, in a narrow inspector).
fn simple_toggle_width(compact: bool) -> f32 {
    if compact { 30.0 } else { 66.0 }
}

/// Inspector widths below which the header's Simple toggle shows its icon
/// alone, leaving the name field the room (a 1366 px laptop's inspector).
const COMPACT_HEADER_WIDTH: f32 = 330.0;

/// The header's Simple / full view switch (see [`super::simple_mode`]);
/// `compact` shows the icon alone. Returns true when clicked.
fn simple_toggle(u: &mut Ui, simple: bool, compact: bool) -> bool {
    let text = if compact {
        RichText::new(icons::SLIDERS_HORIZONTAL)
    } else {
        RichText::new(format!("{}  Simple", icons::SLIDERS_HORIZONTAL)).small()
    };
    u.add(egui::Button::selectable(simple, text))
        .on_hover_text(if simple {
            "Simple view: advanced settings left at their defaults are hidden and some rows have plainer names. Click for every setting."
        } else {
            "Switch to the Simple view: hide advanced settings left at their defaults (decal layers, clearcoat, shadow details, …) and use plainer names."
        })
        .clicked()
}

/// The blockout piece whose generated part `id` is, if it is one.
pub fn blockout_owner(world: &World, id: EntityId) -> Option<EntityId> {
    let parent = world.parent(id)?;
    (world.has::<ember_runtime::core::Blockout>(parent)
        && crate::core::blockout::parts(world, parent).contains(&id))
    .then_some(parent)
}

/// A generated blockout part: its shape is edited on the piece.
fn blockout_part_banner(u: &mut Ui, core: &mut EditorCore, owner: EntityId) {
    egui::Frame::new()
        .fill(PALETTE.accent_bg.gamma_multiply(0.5))
        .corner_radius(4)
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(u, |u| {
            u.horizontal_wrapped(|u| {
                u.label(
                    RichText::new(format!(
                        "{}  Part of {}: its size and steps are set on the piece.",
                        icons::STACK,
                        entity_label(core.active_world(), owner)
                    ))
                    .color(PALETTE.text),
                );
                if u.button("Select piece").clicked() {
                    core.selection.set(Some(owner));
                }
            });
        });
    u.add_space(4.0);
}

/// The model behind a selected instance, when that model is a kit stacked where it was
/// placed: `(model, parts)`. Reading a model's layout parses the file, so the result is
/// kept per model and re-read only when the file changes on disk.
fn stacked_kit(u: &Ui, core: &EditorCore, id: EntityId) -> Option<(String, usize)> {
    let world = core.active_world();
    let model = crate::core::instance_model(world, id)?;
    type Cached = (
        Option<std::time::SystemTime>,
        Option<std::sync::Arc<crate::core::ModelDimensions>>,
    );
    let stamp = std::fs::metadata(core.project_dir.join(&model))
        .and_then(|m| m.modified())
        .ok();
    let key = egui::Id::unique(("model_kit_dims", model.as_str()));
    let cached: Option<Cached> = u.ctx().data(|d| d.get_temp(key));
    let dims = match cached {
        Some((s, dims)) if s == stamp => dims,
        _ => {
            let dims = core
                .model_dimensions(&model)
                .ok()
                .filter(crate::core::ModelDimensions::stacked)
                .map(std::sync::Arc::new);
            u.ctx()
                .data_mut(|d| d.insert_temp::<Cached>(key, (stamp, dims.clone())));
            dims
        }
    }?;
    let parts = crate::core::placed_kit_stacked(world, id, &model, &dims)?;
    Some((model, parts))
}

/// A placed model whose separate objects were all authored at the origin (a vehicle kit),
/// so they stand stacked: say so, and offer to spread them apart here or split the model
/// into one prefab per part.
fn kit_banner(
    u: &mut Ui,
    core: &mut EditorCore,
    ui: &mut UiState,
    id: EntityId,
    model: &str,
    parts: usize,
) {
    let file = model.rsplit('/').next().unwrap_or(model).to_string();
    egui::Frame::new()
        .fill(PALETTE.accent_bg.gamma_multiply(0.5))
        .corner_radius(4)
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(u, |u| {
            u.label(
                RichText::new(format!(
                    "{}  {file} holds {parts} separate models, all authored at the same spot, so they stand stacked.",
                    icons::STACK
                ))
                .color(PALETTE.text),
            );
            u.horizontal_wrapped(|u| {
                let playing = core.is_playing();
                if u
                    .add_enabled(!playing, egui::Button::new(format!("{}  Spread apart", icons::ARROWS_OUT)))
                    .on_hover_text("Line the parts up side by side here (one undo step); they stay one object")
                    .clicked()
                {
                    let r = core.spread_model_parts(id);
                    ui.report(r, |n| format!("Spread {n} parts of {file} apart"));
                }
                if u
                    .add_enabled(!playing, egui::Button::new(format!("{}  Split into separate models", icons::STACK)))
                    .on_hover_text("Make one prefab per part next to the model, to place each on its own")
                    .clicked()
                {
                    super::import_dialog::split_model(core, ui, model);
                }
            });
        });
    u.add_space(4.0);
}

/// The inspector of a hierarchy folder: what it is, instead of a
/// transform (folders stay at the origin) and components.
fn folder_card(u: &mut Ui) {
    egui::Frame::new()
        .fill(PALETTE.bg_raised)
        .corner_radius(4)
        .inner_margin(egui::Margin::same(8))
        .show(u, |u| {
            u.label(
                RichText::new(format!("{}  Folder", icons::FOLDER))
                    .text_style(super::theme::heading_style()),
            );
            widgets::hint(
                u,
                "Folders organise the Hierarchy. They have no position and no \
                 components: objects moved in or out keep their place in the scene, \
                 and a click in the scene view picks the object, not the folder. \
                 Lock a folder in the Hierarchy to stop the scene view picking \
                 anything inside it.",
            );
        });
    u.add_space(4.0);
}

/// Entity display label for the hierarchy and pickers.
pub fn entity_label(world: &World, id: EntityId) -> String {
    let name = world.name(id);
    if name.is_empty() {
        format!("Entity #{}", id.0)
    } else {
        name
    }
}

fn clean_zero(v: &mut f32) {
    if *v == 0.0 {
        *v = 0.0;
    }
}

fn clean_vec(v: &mut Vec3) {
    clean_zero(&mut v.x);
    clean_zero(&mut v.y);
    clean_zero(&mut v.z);
}

pub(super) fn primitive_name(p: Primitive) -> &'static str {
    match p {
        Primitive::Cube => "Cube",
        Primitive::Sphere => "Sphere",
        Primitive::Plane => "Plane",
        Primitive::Cylinder => "Cylinder",
        Primitive::Capsule => "Capsule",
        Primitive::Cone => "Cone",
        Primitive::Wedge => "Wedge",
    }
}

/// Draws the inspector for the selection.
pub fn show(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    super::light_units::sync_pref(u.ctx(), &mut ui.prefs.ember_light_units);
    simple_mode::sync(u.ctx(), ui.prefs.inspector_simple);
    // A connection row's "select the target" button (last frame).
    if let Some(target) = super::inspector_script::take_select_request(u.ctx())
        && core.active_world().contains(target)
    {
        core.selection.set(Some(target));
    }
    // An image, HDRI or LUT opened from the Assets panel shows until the entity selection
    // changes or it is closed.
    if ui
        .texture_asset
        .as_ref()
        .is_some_and(|v| v.still_current(core.selection.ids()))
    {
        if super::texture_ui::show(u, core, ui) {
            return;
        }
    } else {
        ui.texture_asset = None;
    }
    // A data asset opened from the Assets panel likewise.
    if ui
        .data_asset
        .as_ref()
        .is_some_and(|v| v.still_current(core.selection.ids()))
    {
        if super::data_asset_ui::show(u, core, ui) {
            return;
        }
        ui.data_asset = None;
    } else {
        ui.data_asset = None;
    }
    // A material asset opened from the Assets panel shows until the entity selection
    // changes.
    if ui
        .material_asset
        .as_ref()
        .is_some_and(|m| m.still_current(core.selection.ids()))
    {
        super::material_ui::asset_inspector(u, core, ui);
        if ui
            .material_asset
            .as_ref()
            .is_some_and(|m| !m.path.is_empty())
        {
            end_if_idle(u, core, ui);
            return;
        }
    }
    // Edits still waiting for the end of an interaction are written before the editor goes.
    super::material_ui::close_asset(core, ui);
    let Some(id) = core.selection.primary() else {
        widgets::empty_state(
            u,
            icons::CURSOR_CLICK,
            "Nothing selected",
            "Select an entity in the Hierarchy or click one in the Scene view. Scene-wide settings (sky, lighting, post-processing, gravity) are in the Scene Settings tab.",
        );
        end_if_idle(u, core, ui);
        return;
    };
    // Editor plugins' sections (their widgets' events from last frame may
    // change the entity, so they run before it is read).
    let plugin_sections = super::plugins_ui::run_inspector(core, ui, id);
    let Ok(original) = core.active_world().record(id) else {
        core.selection.remove(id);
        return;
    };
    let mut rec = original.clone();
    let selected = core.selection.ids().to_vec();
    let others: Vec<EntityId> = selected.iter().copied().filter(|&x| x != id).collect();

    // Unknown components are edited as JSON.
    let kinds = rec.kinds();
    let mut json_before: BTreeMap<ComponentKind, Json> = BTreeMap::new();
    for &k in &kinds {
        if !hidden_kind(k)
            && let Ok(j) = core.active_world().get_component_json(id, k)
        {
            json_before.insert(k, j);
        }
    }
    let mut json_after = json_before.clone();

    let entities: Vec<(EntityId, String)> = {
        let w = core.active_world();
        let mut v: Vec<(EntityId, String)> = w
            .entities()
            .into_iter()
            .map(|e| {
                // Pickers show where an entity is (`PlateGate (2) / Door`),
                // so same-named entities can be told apart.
                let label = if w.parent(e).is_some() {
                    crate::core::connections::entity_path(w, e)
                } else {
                    entity_label(w, e)
                };
                (e, label)
            })
            .collect();
        v.sort_by(|a, b| {
            a.1.to_lowercase()
                .cmp(&b.1.to_lowercase())
                .then(a.0.cmp(&b.0))
        });
        v
    };

    let mut remove: Vec<ComponentKind> = Vec::new();
    let mut reset: Vec<ComponentKind> = Vec::new();
    let mut add: Option<ComponentKind> = None;
    let mut live_fields: Vec<super::inspector_script::LiveField> = Vec::new();
    let mut paste: Option<(ComponentKind, Json)> = None;
    let mut copy: Option<(ComponentKind, Json)> = None;
    let mut actions: Vec<InspectorAction> = Vec::new();
    let mut prefab_actions: Vec<super::prefab_ui::PrefabAction> = Vec::new();
    // Key buttons on the cards while a timeline is open (edit mode): the playhead's time.
    let key_time = (!core.is_playing())
        .then(|| super::sequence_ui::key_target(ui))
        .flatten();
    let mut key_actions: Vec<(ComponentKind, Option<String>)> = Vec::new();
    let membership = super::prefab_ui::membership(core, id);
    let prefab_overrides = match &membership {
        Some(m) => {
            let now = u.input(|i| i.time);
            super::prefab_ui::overrides(core, ui, m.root, now)
        }
        None => Vec::new(),
    };

    // ---- Header: icon, name, id, tags.
    let header_width = u.available_width();
    egui::Frame::new()
        .fill(PALETTE.bg_raised)
        .corner_radius(6)
        .inner_margin(egui::Margin::same(8))
        .show(u, |u| {
            u.horizontal(|u| {
                let mut active = rec.inactive.is_none();
                if widgets::checkbox(u, &mut active)
                    .on_hover_text("Active: inactive entities (and everything under them) are not drawn, simulated or scripted")
                    .changed()
                {
                    rec.inactive = (!active).then(ember_runtime::core::Inactive::default);
                }
                let world = core.active_world();
                u.label(RichText::new(super::hierarchy::entity_icon(world, id)).size(20.0).color(PALETTE.text_dim));
                let mut name = rec.name.clone().unwrap_or_default().0;
                // The name takes every pixel the row has left (the id
                // moved to the tags row, the Simple toggle shrinks to its
                // icon in a narrow inspector): "Deck High (2)" and "Moving
                // Platform" read whole at 1366 px.
                let compact = header_width < COMPACT_HEADER_WIDTH;
                let spacing = u.spacing().item_spacing.x;
                // `desired_width` is the text's: the field's margin comes on top.
                let margin = egui::Margin::symmetric(4, 2);
                let r = u.add(
                    egui::TextEdit::singleline(&mut name)
                        .font(egui::TextStyle::Heading)
                        .hint_text("Unnamed entity")
                        .margin(margin)
                        .desired_width(
                            (u.available_width()
                                - margin.sum().x
                                - simple_toggle_width(compact)
                                - spacing)
                                .max(40.0),
                        ),
                );
                let r = if name.is_empty() {
                    r
                } else {
                    r.on_hover_text(format!("{name}  ·  #{}  ·  F2 renames", id.0))
                };
                if ui.inspector.focus_name.take_if(|e| *e == id).is_some() {
                    let len = name.chars().count();
                    super::dialogs::autofocus(u, &r, Some(0..len));
                }
                if r.changed() {
                    rec.name = Some(Name(name));
                }
                if simple_toggle(u, ui.prefs.inspector_simple, compact) {
                    actions.push(InspectorAction::Command(commands::Command::ToggleSimpleInspector));
                }
            });
            if !others.is_empty() {
                super::focus::multi_edit_banner(u, core, ui);
            }
            // Tags as chips.
            u.horizontal_wrapped(|u| {
                u.label(RichText::new(format!("{} Tags", icons::TAG)).color(PALETTE.text_dim).small());
                let mut tags = rec.tags.clone().map(|t| t.0).unwrap_or_default();
                let mut remove_tag = None;
                for (i, t) in tags.iter().enumerate() {
                    if widgets::chip(u, &format!("{t}  {}", icons::X), PALETTE.accent)
                        .on_hover_text("Click to remove this tag")
                        .clicked()
                    {
                        remove_tag = Some(i);
                    }
                }
                if let Some(i) = remove_tag {
                    tags.remove(i);
                    rec.tags = (!tags.is_empty()).then(|| Tags(tags.clone()));
                }
                let r = u.add(
                    egui::TextEdit::singleline(&mut ui.inspector.new_tag)
                        .hint_text("+ add tag")
                        .desired_width(90.0),
                );
                if r.lost_focus() && u.input(|i| i.key_pressed(egui::Key::Enter)) {
                    let t = ui.inspector.new_tag.trim().to_string();
                    if !t.is_empty() && !tags.contains(&t) {
                        tags.push(t);
                        rec.tags = Some(Tags(tags));
                    }
                    ui.inspector.new_tag.clear();
                    r.request_focus();
                }
                u.label(RichText::new(format!("#{}", id.0)).color(PALETTE.text_faint).monospace())
                    .on_hover_text("Entity id (stable; scripts and the API refer to entities by id)");
            });
        });
    if let Some(m) = &membership {
        u.add_space(4.0);
        if let Some(problem) = core.prefab_problem(m.root).cloned() {
            super::data_safety::missing_prefab_banner(u, core, ui, &problem);
            u.add_space(4.0);
        }
        // Every selected instance (this one first): the bar covers them all.
        let mut instances = vec![m.root];
        for &other in core.selection.ids() {
            if let Some(o) = core.prefab_info(other)
                && !instances.contains(&o.root)
            {
                instances.push(o.root);
            }
        }
        prefab_actions.extend(super::prefab_ui::inspector_bar(
            u, core, ui, id, m, &instances,
        ));
    }
    u.add_space(4.0);
    // Editing this object's mesh: the selected faces' material, UVs and
    // smoothing come first.
    let editing_mesh = super::mesh_edit_ui::editing(ui) == Some(id);
    if editing_mesh {
        super::mesh_edit_ui::inspector_card(u, core, ui);
        u.add_space(4.0);
    }
    if let Some((model, parts)) = stacked_kit(u, core, id) {
        kit_banner(u, core, ui, id, &model, parts);
    }

    let mut ctx = FieldCtx {
        files: &ui.assets.files,
        dragging_asset: &mut ui.dragging_asset,
        dragging_entities: &mut ui.hierarchy.dragging,
        entities: &entities,
    };
    let can_paste_kind = ui.component_clipboard.as_ref().map(|(k, _)| k.clone());
    // Mixed fields the user set while several objects were selected, per card.
    let mut touched: Vec<(
        ComponentKind,
        Vec<super::mixed::Touch>,
        super::mixed::MixedRows,
    )> = Vec::new();

    // Each entity keeps its own scroll position: a newly selected object starts
    // at the top (its Transform in view, so typed numbers land where the user
    // looks), going back to one returns to where it was scrolled.
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .id_salt(("inspector_scroll", id.0))
        .show(u, |u| {
            let folder = core.active_world().is_folder(id);
            if folder {
                folder_card(u);
            }
            let mut order: Vec<ComponentKind> = kinds
                .iter()
                .copied()
                .filter(|k| !hidden_kind(*k) && !(folder && k.name() == "transform"))
                .collect();
            order.sort_by_key(|k| card_rank(k.name()));
            if let Some(owner) = blockout_owner(core.active_world(), id) {
                blockout_part_banner(u, core, owner);
            }
            if !folder && let Some(look) = super::inspector_parts::card(u, core, id) {
                actions.push(InspectorAction::PieceLook(look));
            }
            for kind in order {
                let info = component_info(kind);
                let can_paste = can_paste_kind.as_deref() == Some(kind.name());
                let mut open = !ui.prefs.collapsed_components.contains(kind.name());
                let mut scale_linked = ui.prefs.scale_linked;
                let was_open = open;
                let mixed_rows = (!others.is_empty())
                    .then(|| card_mixed_rows(core, id, &others, kind, json_before.get(&kind)));
                super::mixed::set_rows(u.ctx(), mixed_rows.clone());
                super::mixed::take_touched(u.ctx());
                let card = component_card(
                    u,
                    ("component", id.0, kind.name()),
                    info.icon,
                    &info.title,
                    kind.name() != "transform",
                    can_paste,
                    &mut open,
                    |u| {
                        if let Some(t) = key_time {
                            super::sequence_ui::card_key_button(
                                u,
                                kind,
                                json_before.get(&kind),
                                t,
                                &mut key_actions,
                            );
                        }
                        // In the header, so an override appearing while a
                        // field is dragged never moves the fields.
                        if let Some(m) = &membership {
                            prefab_actions.extend(super::prefab_ui::override_badge(
                                u,
                                id,
                                &m.key,
                                kind,
                                &prefab_overrides,
                            ));
                        }
                    },
                    |u| {
                        if !info.description.is_empty() {
                            // Shown on hover of the card body's first line.
                            u.set_min_width(0.0);
                        }
                        if membership.is_some() {
                            let fields =
                                super::prefab_ui::overridden_rows(id, kind, &prefab_overrides);
                            widgets::set_override_rows(
                                u.ctx(),
                                (!fields.is_empty()).then_some(widgets::OverrideRows {
                                    fields,
                                    picked: None,
                                }),
                            );
                        }
                        widgets::set_card_component(u.ctx(), Some(kind.name()));
                        component_body(
                            u,
                            core,
                            &ui.ui_tools,
                            id,
                            kind,
                            &mut rec,
                            &mut json_after,
                            &mut ctx,
                            &mut live_fields,
                            &mut actions,
                            &mut scale_linked,
                            editing_mesh,
                        )
                    },
                );
                widgets::set_card_component(u.ctx(), None);
                let touches = super::mixed::take_touched(u.ctx());
                super::mixed::set_rows(u.ctx(), None);
                if !touches.is_empty()
                    && let Some(rows) = mixed_rows
                {
                    touched.push((kind, touches, rows));
                }
                // A field's own Apply / Revert (its label's context menu).
                if let Some(m) = &membership {
                    if let Some((field, apply)) = widgets::take_override_pick(u.ctx()) {
                        let (key, component) = (Some(m.key.clone()), Some(kind));
                        prefab_actions.push(if apply {
                            super::prefab_ui::PrefabAction::Apply {
                                id,
                                key,
                                component,
                                field: Some(field),
                            }
                        } else {
                            super::prefab_ui::PrefabAction::Revert {
                                id,
                                key,
                                component,
                                field: Some(field),
                            }
                        });
                    }
                    widgets::set_override_rows(u.ctx(), None);
                }
                if scale_linked != ui.prefs.scale_linked {
                    ui.prefs.scale_linked = scale_linked;
                    ui.prefs_dirty = true;
                }
                if open != was_open {
                    // Remembered per kind (every object's card of this
                    // kind), like Unity.
                    if open {
                        ui.prefs.collapsed_components.remove(kind.name());
                    } else {
                        ui.prefs
                            .collapsed_components
                            .insert(kind.name().to_string());
                    }
                    ui.prefs_dirty = true;
                }
                if card.remove {
                    remove.push(kind);
                }
                if card.reset {
                    reset.push(kind);
                }
                if card.copy
                    && let Some(j) = json_before.get(&kind)
                {
                    copy = Some((kind, j.clone()));
                }
                if card.paste
                    && let Some((_, j)) = &ui.component_clipboard
                {
                    paste = Some((kind, j.clone()));
                }
                u.add_space(4.0);
            }
            super::plugins_ui::draw_sections(u, &mut ui.plugins, &plugin_sections);
            u.add_space(6.0);
            if !folder {
                add = add_component_button(u, &rec, &mut ui.inspector.add_filter);
            }
            if simple_mode::hidden_note(u) {
                actions.push(InspectorAction::Command(
                    commands::Command::ToggleSimpleInspector,
                ));
            }
            u.add_space(40.0);
        });
    if let Some(edit) = widgets::take_linked_scale_edit(u.ctx()) {
        ui.status(edit.message());
    }

    // ---- Apply.
    for (kind, field) in key_actions {
        let r = match &field {
            None => super::sequence_ui::key_from_inspector(core, ui, id),
            Some(f) => {
                super::sequence_ui::key_property_from_inspector(core, ui, id, kind.name(), f)
            }
        };
        match r {
            Some(Ok(msg)) => ui.status(msg),
            Some(Err(e)) => ui.error(e),
            None => {}
        }
    }
    if let Some(a) = prefab_actions.into_iter().next() {
        super::prefab_ui::perform(core, ui, a);
        end_if_idle(u, core, ui);
        return;
    }
    if let Some((k, j)) = copy {
        ui.component_clipboard = Some((k.name().to_string(), j));
        ui.status(format!("Copied {} values", component_info(k).title));
    }
    let world_ro = core.active_world();
    if let Some(kind) = add {
        let _ = world_ro;
        add_component(core, ui, id, &others, kind, &original);
        end_if_idle(u, core, ui);
        return;
    }
    let mut changed = rec != original || json_after != json_before;
    if !remove.is_empty() || !reset.is_empty() || paste.is_some() || !touched.is_empty() {
        changed = true;
    }
    for a in &actions {
        if matches!(
            a,
            InspectorAction::OpenScript(_)
                | InspectorAction::OpenScriptAt(..)
                | InspectorAction::NewScript
                | InspectorAction::AddScript(_)
                | InspectorAction::LookThrough
                | InspectorAction::Command(_)
                | InspectorAction::Particles(_)
                | InspectorAction::Effect(_)
                | InspectorAction::LodPreview(_)
                | InspectorAction::Material(_)
                | InspectorAction::Grading(_)
                | InspectorAction::OpenAnimGraph(_)
                | InspectorAction::NewAnimGraph(_)
                | InspectorAction::ModelSettings(_)
                // Previews manage their own (replacing) undo step; wrapping
                // them in an inspector edit stacked "Inspector edit" steps.
                | InspectorAction::PreviewAnimation(..)
        ) {
            continue;
        }
        changed = true;
    }
    if changed {
        if !ui.inspector.editing && core.play.is_none() {
            core.begin_edit(crate::history::DESCRIBED_EDIT);
            ui.inspector.editing = true;
        }
        // Planned before the world is borrowed for writing: a floor made of a mesh
        // collider is measured with the editor's mesh cache.
        let reached_up = if actions
            .iter()
            .any(|a| matches!(a, InspectorAction::TriggerReachUp))
        {
            crate::core::trigger_check::reached_up(
                core.active_world(),
                id,
                crate::core::trigger_check::DEFAULT_REACH,
                Some(core.collider_meshes()),
            )
            .ok()
            .flatten()
        } else {
            None
        };
        // Fitted collider shapes are measured with the editor's mesh cache too.
        let fitted = if actions.iter().any(|a| {
            matches!(
                a,
                InspectorAction::FitCollider | InspectorAction::AddFittedCollider
            )
        }) {
            let kind = fit_kind(core.active_world(), id, rec.collider.as_ref());
            core.fitted_collider_shape(id, kind)
        } else {
            None
        };
        let world = core.active_world_mut();
        if let Err(e) = world.set_record(&rec) {
            log::warn!("inspector: {e}");
        }
        for (k, after) in &json_after {
            if json_before.get(k) != Some(after)
                && !rec_kind_known(*k)
                && let Err(e) = world.set_component_json(id, *k, after.clone())
            {
                ui.error(format!("{}: {e}", component_info(*k).title));
            }
        }
        for k in &reset {
            let _ = world.set_component_json(id, *k, World::default_component_json(*k));
        }
        if let Some((k, j)) = &paste
            && let Err(e) = world.set_component_json(id, *k, j.clone())
        {
            ui.error(e.to_string());
        }
        for k in &remove {
            let _ = world.remove_component(id, *k);
        }
        // Propagate the primary's changes to the rest of the selection: only the
        // fields that changed, plus the mixed fields the user set (even to the
        // primary's own value).
        if !others.is_empty() {
            for k in json_before.keys() {
                let Ok(now) = world.get_component_json(id, *k) else {
                    continue;
                };
                let (touches, rows) = touched
                    .iter()
                    .find(|(tk, _, _)| tk == k)
                    .map(|(_, t, r)| (t.as_slice(), Some(r)))
                    .unwrap_or((&[], None));
                if now == json_before[k] && touches.is_empty() {
                    continue;
                }
                // Transforms change relatively: every selected object moves,
                // turns or scales by the same amount instead of snapping to
                // the primary's values; a value typed into a mixed axis sets
                // that axis on all of them.
                if k.name() == "transform"
                    && let (Some(before), Some(after)) =
                        (original.transform, world.get::<Transform>(id).map(|t| *t))
                {
                    for &o in &others {
                        if let Some(t) = world.get::<Transform>(o).map(|t| *t) {
                            let n = typed_transform_axes(
                                relative_transform(&before, &after, &t),
                                &after,
                                touches,
                            );
                            if n != t {
                                let _ = world.insert(o, n);
                            }
                        }
                    }
                    continue;
                }
                let changes = super::mixed::leaf_changes(&json_before[k], &now);
                let forced: Vec<String> = match rows {
                    Some(r) => touches
                        .iter()
                        .flat_map(|t| r.paths_for(&t.label, t.mask))
                        .collect(),
                    None => Vec::new(),
                };
                for &o in &others {
                    let Ok(mut oj) = world.get_component_json(o, *k) else {
                        continue;
                    };
                    let before_o = oj.clone();
                    super::mixed::apply_changes(&mut oj, &changes, &forced, &now);
                    if oj != before_o
                        && let Err(e) = world.set_component_json(o, *k, oj)
                    {
                        log::warn!("inspector: {e}");
                    }
                }
            }
            for k in &remove {
                for &o in &others {
                    let _ = world.remove_component(o, *k);
                }
            }
            // Header edits: tags added or removed, and the active flag.
            let tags_of = |r: &EntityRecord| r.tags.clone().map(|t| t.0).unwrap_or_default();
            let (old_tags, new_tags) = (tags_of(&original), tags_of(&rec));
            for &o in &others {
                let current: Vec<String> = world
                    .get::<Tags>(o)
                    .map(|t| t.0.clone())
                    .unwrap_or_default();
                let next = merge_tag_edit(&current, &old_tags, &new_tags);
                if next != current {
                    if next.is_empty() {
                        let _ = world.remove::<Tags>(o);
                    } else {
                        let _ = world.insert(o, Tags(next));
                    }
                }
                if rec.inactive != original.inactive {
                    let _ = world.set_active(o, rec.inactive.is_none());
                }
            }
        }
        for a in &actions {
            match a {
                InspectorAction::FitCollider => {
                    if let Some((shape, offset)) = fitted
                        && let Some(mut c) = world.get_mut::<Collider>(id)
                    {
                        // A trigger made to reach up keeps its reach.
                        let up = crate::core::trigger_check::up_in_frame_of(world, id);
                        let mut fit =
                            crate::core::trigger_check::fitted_keeping_reach(&c, shape, up);
                        if fit.offset == Vec3::ZERO {
                            // Not stretched: centred on the meshes.
                            fit.offset = offset;
                            fit.rotation = Quat::IDENTITY;
                        }
                        *c = fit;
                    }
                }
                InspectorAction::AddFittedCollider => {
                    let (shape, offset) = fitted.unwrap_or_default();
                    let _ = world.insert(
                        id,
                        Collider {
                            shape,
                            offset,
                            ..Collider::default()
                        },
                    );
                }
                InspectorAction::AlignWithView(t) => {
                    let _ = world.insert(id, *t);
                }
                InspectorAction::TriggerReachUp => {
                    if let Some(c) = reached_up {
                        let _ = world.insert(id, c);
                    }
                }
                InspectorAction::PieceLook(look) => {
                    for e in std::iter::once(id).chain(others.iter().copied()) {
                        if let Err(err) = crate::core::piece_look::apply(world, e, *look) {
                            ui.error(err);
                        }
                    }
                }
                InspectorAction::MakeKinematic => {
                    let _ = world.insert(
                        id,
                        RigidBody {
                            body_type: BodyType::KinematicPosition,
                            ..RigidBody::default()
                        },
                    );
                }
                _ => {}
            }
        }
        // Blockout parameters (edited, reset or pasted) rebuild their parts
        // right away; a piece that cannot be rebuilt keeps its parameters.
        let blockout_touched = reset
            .iter()
            .chain(paste.iter().map(|(k, _)| k))
            .any(|k| k.name() == "blockout");
        if blockout_touched
            || actions
                .iter()
                .any(|a| matches!(a, InspectorAction::RegenerateBlockout))
        {
            let ids: Vec<EntityId> = std::iter::once(id).chain(others.iter().copied()).collect();
            for err in core.regenerate_blockouts(&ids) {
                ui.error(err);
            }
        }
        let world = core.active_world_mut();
        world.update_global_transforms();
        if core.play.is_none() {
            core.dirty = true;
        }
        core.prune_selection();
    }
    for a in actions {
        match a {
            InspectorAction::OpenScript(p) => {
                super::external_editor::open_script(core, ui, &p, None)
            }
            InspectorAction::OpenScriptAt(p, line, col) => {
                super::external_editor::open_script(core, ui, &p, Some((line, col)))
            }
            InspectorAction::NewScript => {
                ui.dialog = Some(Dialog::NewScript {
                    name: commands::script_name_for(&core.active_world().name(id)),
                    dir: super::dialogs::default_script_dir(&ui.assets.dir, false),
                    template: super::dialogs::suggested_template(core.active_world(), id),
                    attach_to: Some(id),
                })
            }
            InspectorAction::AddScript(path) => {
                if ui.inspector.editing {
                    core.end_edit();
                    ui.inspector.editing = false;
                }
                commands::attach_script(core, ui, id, &path);
            }
            InspectorAction::PreviewAnimation(clip, t) => {
                let r = core.preview_animation(id, clip.as_deref(), t);
                ui.report(r.map(|_| ()), |_| String::new());
            }
            InspectorAction::OpenAnimGraph(path) => super::anim_graph_ui::open(ui, &path),
            InspectorAction::ModelSettings(model) => {
                super::import_dialog::open_settings(core, ui, &model);
            }
            InspectorAction::NewAnimGraph(model) => {
                ui.dialog = Some(super::dialogs::new_anim_graph(
                    &super::dialogs::default_anim_graph_dir(&ui.assets.dir, &ui.assets.dirs),
                    &model,
                    Some(id),
                ));
            }
            InspectorAction::LookThrough => {
                let g = core.active_world().global_transform(id).to_transform();
                core.editor_camera.look_from(g.translation, g.rotation);
            }
            InspectorAction::Command(cmd) => {
                // Close the inspector's own edit first so the command's undo step stands
                // on its own.
                if ui.inspector.editing {
                    core.end_edit();
                    ui.inspector.editing = false;
                }
                let ctx = u.ctx().clone();
                commands::run(cmd, &ctx, core, ui);
            }
            InspectorAction::Particles(a) => {
                let r = core.particle_control(id, a);
                ui.report(r.map(|_| ()), |_| String::new());
            }
            InspectorAction::Effect(r) => super::inspector_effect::run(core, ui, id, r),
            InspectorAction::LodPreview(level) => {
                let r = core.set_lod_preview(id, level);
                ui.report(r, |_| String::new());
            }
            InspectorAction::Grading(a) => {
                let target = crate::core::GradingTarget::Entity(id);
                match a {
                    super::inspector_render::GradingAction::Load(path) => {
                        let r = core.load_grading_profile(&path, target);
                        ui.report(r, |_| format!("Loaded color grading {path}"));
                    }
                    super::inspector_render::GradingAction::Save(path) => {
                        let r = core.save_grading_profile(&path, target);
                        ui.report(r, |p| format!("Saved color grading {p}"));
                    }
                }
            }
            InspectorAction::Material(request) => {
                // Close the inspector's own edit first so extraction is its own undo step.
                if ui.inspector.editing {
                    core.end_edit();
                    ui.inspector.editing = false;
                }
                run_material_request(core, ui, request);
            }
            _ => {}
        }
    }
    if let Some(play) = &mut core.play {
        for (index, name, v) in live_fields {
            let _ = play.sim.state.set_script_export_at(id, index, &name, v);
        }
    }
    end_if_idle(u, core, ui);
}

/// Runs a material operation requested by the material section.
pub fn run_material_request(
    core: &mut EditorCore,
    ui: &mut UiState,
    request: super::material_ui::MaterialRequest,
) {
    use super::material_ui::MaterialRequest;
    match request {
        MaterialRequest::Extract { model } => {
            super::material_ui::extract_materials(core, ui, &model, None);
        }
        MaterialRequest::ModelSettings(model) => {
            if ui.dialog.is_none() {
                super::import_dialog::open_settings(core, ui, &model);
            } else {
                ui.error("Close the open dialog first");
            }
        }
        MaterialRequest::EditAsset(path) => super::material_ui::open_asset(core, ui, &path),
        MaterialRequest::MakeInstance { id, primitive } => {
            let r = core.make_material_instance_for(id, Some(primitive));
            if let Some(path) = ui.report(r, |p| format!("Created {p} for this object")) {
                super::assets::refresh(core, ui, true);
                ui.assets.selected = Some(path);
            }
        }
        MaterialRequest::MakeMatte(id) => {
            let r = core.make_materials_matte(id);
            if let Some(changed) = ui.report(r, |c| match c.len() {
                0 => "No glossy materials left to fix".to_string(),
                1 => format!("Made {} matte", c[0]),
                n => format!("Made {n} materials matte"),
            }) {
                for p in &changed {
                    ui.previews.invalidate(p);
                }
                super::assets::refresh(core, ui, true);
            }
        }
        MaterialRequest::WriteAsset { path, patch } => {
            let r = serde_json::from_str(&patch)
                .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))
                .and_then(|v| core.write_material(&path, v));
            if ui.report(r, |_| format!("Saved {path}")).is_some() {
                ui.previews.invalidate(&path);
            }
        }
        MaterialRequest::CopyShader { id, preset } => {
            let result = super::shader_ui::apply_copy(core, &preset).and_then(|path| {
                core.edit("Use shader copy", |w, _| {
                    if let Some(mut mr) = w.get_mut::<MeshRenderer>(id) {
                        mr.material.shader = Some(path.clone());
                    }
                    Ok(())
                })
                .map(|()| path)
                .map_err(|e| e.to_string())
            });
            match result {
                Ok(path) => ui.status(format!("Created {path}")),
                Err(e) => ui.error(e),
            }
        }
    }
}

/// Applies a tag edit made on the primary entity (`before` → `after`) to
/// another selected entity's tags: tags the user added are added, tags the
/// user removed are removed, the entity's other tags are kept.
pub fn merge_tag_edit(current: &[String], before: &[String], after: &[String]) -> Vec<String> {
    let mut out: Vec<String> = current
        .iter()
        .filter(|t| !(before.contains(t) && !after.contains(t)))
        .cloned()
        .collect();
    for t in after {
        if !before.contains(t) && !out.contains(t) {
            out.push(t.clone());
        }
    }
    out
}

/// For the transform rows (position, rotation, scale): which axes of the
/// other selected entities hold different values than the primary's (bit `i`
/// = axis `i`; rotation compared as the Euler angles the inspector shows).
fn mixed_transform_rows(core: &EditorCore, id: EntityId, t: &Transform) -> [u8; 3] {
    let world = core.active_world();
    let mut out = [0u8; 3];
    let e = t.euler_degrees();
    for &o in core.selection.ids() {
        if o == id {
            continue;
        }
        let Some(ot) = world.get::<Transform>(o).map(|x| *x) else {
            continue;
        };
        let oe = ot.euler_degrees();
        for i in 0..3 {
            if (ot.translation[i] - t.translation[i]).abs() > 1e-4 {
                out[0] |= 1 << i;
            }
            if (oe[i] - e[i]).abs() > 1e-3 {
                out[1] |= 1 << i;
            }
            if (ot.scale[i] - t.scale[i]).abs() > 1e-4 {
                out[2] |= 1 << i;
            }
        }
    }
    out
}

/// The fields of component `kind` whose values differ between the primary
/// entity `id` (JSON `primary`) and the `others` selected with it.
fn card_mixed_rows(
    core: &EditorCore,
    id: EntityId,
    others: &[EntityId],
    kind: ComponentKind,
    primary: Option<&Json>,
) -> super::mixed::MixedRows {
    use super::mixed::{MixedRow, MixedRows};
    let world = core.active_world();
    if kind.name() == "transform" {
        let Some(t) = world.get::<Transform>(id).map(|t| *t) else {
            return MixedRows::default();
        };
        let m = mixed_transform_rows(core, id, &t);
        let rows = ["position", "rotation", "scale"]
            .iter()
            .zip(m)
            .filter(|(_, mask)| *mask != 0)
            .map(|(label, mask)| MixedRow {
                label: (*label).to_string(),
                mask,
                paths: Vec::new(),
            })
            .collect();
        return MixedRows { rows };
    }
    let Some(primary) = primary else {
        return MixedRows::default();
    };
    let script = kind.name() == "script";
    let effective = |j: &Json| {
        if script {
            super::inspector_script::effective_json(core, j)
        } else {
            j.clone()
        }
    };
    let others: Vec<Json> = others
        .iter()
        .filter_map(|&o| world.get_component_json(o, kind).ok())
        .map(|j| effective(&j))
        .collect();
    super::mixed::mixed_rows(&effective(primary), &others, |path| {
        Some(super::prefab_ui::row_label(kind.name(), path))
    })
}

/// A transform after a multi-object edit, with the axes the user typed into a
/// mixed Position, Rotation or Scale row set to the primary's values (`after`)
/// instead of offset.
fn typed_transform_axes(
    mut t: Transform,
    after: &Transform,
    touches: &[super::mixed::Touch],
) -> Transform {
    let axes = |mask: u8| (0..3).filter(move |i| super::mixed::axis_mixed(mask, *i as u8));
    for touch in touches.iter().filter(|t| t.typed) {
        match touch.label.as_str() {
            "position" => {
                for i in axes(touch.mask) {
                    t.translation[i] = after.translation[i];
                }
            }
            "rotation" => {
                let mut e = t.euler_degrees();
                let ea = after.euler_degrees();
                for i in axes(touch.mask) {
                    e[i] = ea[i];
                }
                t.set_euler_degrees(e);
            }
            "scale" => {
                for i in axes(touch.mask) {
                    t.scale[i] = after.scale[i];
                }
            }
            _ => {}
        }
    }
    t
}

/// Applies the change `before -> after` (made on the primary entity) to
/// `other` relatively: translation and Euler angles are offset, scale is
/// multiplied per axis.
pub fn relative_transform(before: &Transform, after: &Transform, other: &Transform) -> Transform {
    let mut t = *other;
    t.translation += after.translation - before.translation;
    let (eb, ea) = (before.euler_degrees(), after.euler_degrees());
    if (ea - eb).length_squared() > 1e-10 {
        let eo = other.euler_degrees();
        t.set_euler_degrees(eo + (ea - eb));
    }
    for i in 0..3 {
        if after.scale[i] != before.scale[i] {
            t.scale[i] = if before.scale[i].abs() > 1e-6 {
                other.scale[i] * after.scale[i] / before.scale[i]
            } else {
                after.scale[i]
            };
        }
    }
    if !(t.translation.is_finite() && t.rotation.is_finite() && t.scale.is_finite()) {
        return *other;
    }
    t
}

fn rec_kind_known(k: ComponentKind) -> bool {
    matches!(
        k.name(),
        "transform"
            | "camera"
            | "mesh_renderer"
            | "directional_light"
            | "point_light"
            | "spot_light"
            | "rigid_body"
            | "velocity"
            | "collider"
            | "script"
            | "audio_source"
            | "audio_listener"
            | "joint"
            | "animator"
            | "blockout"
    )
}

pub(super) enum InspectorAction {
    FitCollider,
    AddFittedCollider,
    /// Stretch a flat trigger so things over it touch it.
    TriggerReachUp,
    /// Give a body-less collider moved by its script a kinematic body.
    MakeKinematic,
    OpenScript(String),
    /// Open a script at a 1-based line and column (its first compile error).
    OpenScriptAt(String, usize, usize),
    NewScript,
    /// Add a project script to the end of the entity's list (its own undo step).
    AddScript(String),
    AlignWithView(Transform),
    PreviewAnimation(Option<String>, f32),
    LookThrough,
    /// A helper button of a component (bake, native size) that runs an editor command.
    Command(commands::Command),
    /// Rebuild the parts of the selected blockout pieces.
    RegenerateBlockout,
    /// A particle preview control (not an edit).
    Particles(crate::core::ParticleAction),
    /// A shared-effect operation (its own undo step).
    Effect(super::inspector_effect::EffectRequest),
    /// A level-of-detail preview in the editor (not an edit; `None` = automatic).
    LodPreview(Option<u32>),
    /// A material operation (extraction, opening a material asset); not an inline edit.
    Material(super::material_ui::MaterialRequest),
    /// Load or save a post-process volume's grading profile (its own undo step).
    Grading(super::inspector_render::GradingAction),
    /// Open an animation graph in its editor.
    OpenAnimGraph(String),
    /// Create an animation graph for the entity's model and assign it.
    NewAnimGraph(String),
    /// Open a model's import settings (where it borrows other models' animations).
    ModelSettings(String),
    /// Solid / Visible / Transparency / Colour set on an object's parts.
    PieceLook(crate::core::piece_look::PieceLook),
}

/// The kind of shape "Fit to mesh" gives `id`'s collider: a primitive's own
/// shape (a ball gets a sphere), else the collider's current kind (a capsule
/// on a character model stays a capsule), else the best kind for the
/// meshes ([`EditorCore::fitted_collider_shape`]).
fn fit_kind(
    world: &World,
    id: EntityId,
    collider: Option<&Collider>,
) -> Option<crate::core::FitShape> {
    let primitive = world
        .get::<MeshRenderer>(id)
        .is_some_and(|m| matches!(m.mesh, MeshSource::Primitive(_)));
    if primitive {
        return None;
    }
    collider.map(|c| crate::core::FitShape::of(&c.shape))
}

/// Whether `id` or one of its descendants draws a mesh (a collider can be
/// fitted to it).
fn has_mesh(world: &World, id: EntityId) -> bool {
    std::iter::once(id)
        .chain(world.descendants(id))
        .any(|e| world.has::<MeshRenderer>(e))
}

#[allow(clippy::too_many_arguments)]
fn component_body(
    u: &mut Ui,
    core: &EditorCore,
    ui_tools: &super::ui_tools::UiToolsState,
    id: EntityId,
    kind: ComponentKind,
    rec: &mut EntityRecord,
    json: &mut BTreeMap<ComponentKind, Json>,
    ctx: &mut FieldCtx<'_>,
    live_fields: &mut Vec<super::inspector_script::LiveField>,
    actions: &mut Vec<InspectorAction>,
    scale_linked: &mut bool,
    editing_mesh: bool,
) -> bool {
    let mut c = false;
    match kind.name() {
        "transform" => {
            if let Some(t) = &mut rec.transform {
                // With several objects selected, rows whose values differ
                // show "—" (see `card_mixed_rows`); edits there offset each
                // object (see `relative_transform`), typed values set it.
                clean_vec(&mut t.translation);
                let before_t = t.translation;
                c |= row(u, "Position", |u| {
                    widgets::vec3_fields(u, &mut t.translation, 0.02)
                });
                let mut euler = t.euler_degrees();
                clean_vec(&mut euler);
                let before = euler;
                if row(u, "Rotation", |u| widgets::vec3_fields(u, &mut euler, 0.5))
                    && euler != before
                    && euler.is_finite()
                {
                    t.set_euler_degrees(euler);
                    c = true;
                }
                let mut s = t.scale;
                clean_vec(&mut s);
                if row(u, "Scale", |u| {
                    widgets::scale_fields(u, &mut s, scale_linked)
                }) && s.is_finite()
                {
                    t.scale = s;
                    c = true;
                }
                if let Some(note) = zero_scale_note(t.scale) {
                    u.horizontal_wrapped(|u| {
                        u.add_space(widgets::label_width(u.available_width()) + 6.0);
                        u.label(RichText::new(note).small().color(PALETTE.warning));
                    });
                }
                if !t.translation.is_finite() {
                    t.translation = before_t;
                }
            }
        }
        "camera" => {
            if let Some(cam) = &mut rec.camera {
                c |= row_with_tip(
                    u,
                    "Field of view",
                    Some("Vertical field of view in degrees."),
                    |u| {
                        widgets::add_slider(
                            u,
                            egui::Slider::new(&mut cam.fov_y_degrees, 10.0..=150.0)
                                .suffix("°")
                                .max_decimals(1),
                        )
                        .changed()
                    },
                );
                c |= widgets::f32_row(u, "Near clip", &mut cam.near, 0.01, 0.001..=1e4);
                c |= widgets::f32_row(u, "Far clip", &mut cam.far, 1.0, 0.01..=1e6);
                c |= row_with_tip(
                    u,
                    "Primary",
                    Some("The primary camera renders the game when playing."),
                    |u| widgets::checkbox(u, &mut cam.primary).changed(),
                );
                if simple_mode::show_advanced(u, cam.depth_of_field == DepthOfField::default()) {
                    c |= super::inspector_render::depth_of_field_ui(u, id, &mut cam.depth_of_field);
                }
                camera_buttons(u, core, actions);
            }
        }
        "mesh_renderer" => {
            if let Some(mr) = &mut rec.mesh_renderer {
                match &mut mr.mesh {
                    MeshSource::Primitive(p) => {
                        let mut idx = Primitive::ALL.iter().position(|x| x == p).unwrap_or(0);
                        let names: Vec<&str> =
                            Primitive::ALL.iter().map(|p| primitive_name(*p)).collect();
                        if widgets::combo_row(u, "Mesh", ("mesh", id.0), &mut idx, &names) {
                            *p = Primitive::ALL[idx];
                            c = true;
                        }
                    }
                    MeshSource::Gltf { path, node } => {
                        row(u, "Model", |u| {
                            // The file name, cut to the column (the tooltip has the path):
                            // a deep folder must not widen the whole inspector.
                            let file = path.rsplit('/').next().unwrap_or(path.as_str());
                            u.add(
                                egui::Label::new(
                                    RichText::new(format!("{}  {file}", icons::CUBE_TRANSPARENT))
                                        .color(PALETTE.text),
                                )
                                .truncate(),
                            )
                            .on_hover_text(format!("{path}, node {node}"));
                        });
                    }
                    MeshSource::Editable(mesh) => {
                        let (v, f) = (mesh.vertices.len(), mesh.faces.len());
                        row(u, "Mesh", |u| {
                            u.label(
                                RichText::new(format!(
                                    "{}  Editable · {v} vertices, {f} faces",
                                    icons::POLYGON
                                ))
                                .color(PALETTE.text),
                            );
                        });
                        row(u, "", |u| {
                            let text = if editing_mesh {
                                format!("{}  Done editing", icons::CHECK)
                            } else {
                                format!("{}  Edit mesh", icons::PENCIL_SIMPLE)
                            };
                            if u.button(text)
                                .on_hover_text(
                                    "Edit its vertices, edges and faces in the scene view (Ctrl+E)",
                                )
                                .clicked()
                            {
                                actions.push(InspectorAction::Command(commands::Command::Mesh(
                                    super::mesh_edit_ui::MeshCmd::Edit,
                                )));
                            }
                        });
                    }
                    MeshSource::Generated(mesh) => {
                        let (v, t) = (mesh.positions.len(), mesh.triangle_count());
                        row(u, "Mesh", |u| {
                            // Cut to the column like a model path; the tooltip has it all.
                            u.add(
                                egui::Label::new(
                                    RichText::new(format!(
                                        "{}  Generated · {t} tris",
                                        icons::POLYGON
                                    ))
                                    .color(PALETTE.text),
                                )
                                .truncate(),
                            )
                            .on_hover_text(format!(
                                "Built by a script at run time (entity.set_mesh_data): \
                                 {v} vertices, {t} triangles. It cannot be edited here."
                            ));
                        });
                    }
                    #[allow(unreachable_patterns)]
                    _ => {}
                }
                c |= row_with_tip(
                    u,
                    "Visible",
                    Some("Hidden meshes are not drawn (H in the hierarchy)."),
                    |u| widgets::checkbox(u, &mut mr.visible).changed(),
                );
                let blended = matches!(mr.material.alpha_mode, AlphaMode::Blend);
                c |= row_with_tip(
                    u,
                    "Cast shadows",
                    Some("Transparent (blended) surfaces never cast shadows."),
                    |u| {
                        u.add_enabled(
                            !blended,
                            egui::Checkbox::new(
                                &mut mr.cast_shadows,
                                if blended { "not for transparent" } else { "" },
                            ),
                        )
                        .changed()
                    },
                );
                let casts = mr.cast_shadows && !blended;
                let defaults = MeshRenderer::default();
                if simple_mode::show_advanced(
                    u,
                    mr.double_sided_shadows == defaults.double_sided_shadows,
                ) {
                    c |= row_with_tip(
                        u,
                        "Double-sided shadows",
                        Some(
                            "On: both faces cast shadows. Off: faces turned away from the light cast none (unless the material is double sided), so an open-topped mesh such as a roof tile lets light through its open side, like Godot's default. Closed meshes look the same either way.",
                        ),
                        |u| {
                            u.add_enabled(
                                casts,
                                egui::Checkbox::new(&mut mr.double_sided_shadows, ""),
                            )
                            .changed()
                        },
                    );
                }
                if simple_mode::show_advanced(u, mr.decal_layers == defaults.decal_layers) {
                    c |= super::inspector_decal::decal_layers_row(
                        u,
                        "Decal layers",
                        "Decal layers this mesh is on: a decal paints it only when the decal's cull mask shares one. None keeps every decal off it.",
                        (id.0, "decal_layers"),
                        &mut mr.decal_layers,
                    );
                }
                c |= super::lightmap_ui::mesh_rows(u, core.active_world(), id, &mut mr.lightmap);
                let mut paint = false;
                c |= super::paint_tool::mesh_rows(u, &mut mr.vertex_paint, &mut paint);
                if paint {
                    actions.push(InspectorAction::Command(commands::Command::PaintTool));
                }
                let mut requests = Vec::new();
                c |= super::material_ui::mesh_section(u, core, id, mr, ctx, &mut requests);
                actions.extend(requests.into_iter().map(InspectorAction::Material));
            }
        }
        "directional_light" => {
            let parent = super::inspector_lights::parent_rotation(core.active_world(), id);
            if let EntityRecord {
                directional_light: Some(l),
                transform,
                ..
            } = rec
            {
                c |= super::inspector_lights::directional_ui(u, l, transform.as_mut(), parent);
                super::inspector_lights::aim_hint(u);
            }
        }
        "point_light" => {
            if let Some(l) = &mut rec.point_light {
                c |= super::inspector_lights::point_ui(u, l);
            }
        }
        "spot_light" => {
            let parent = super::inspector_lights::parent_rotation(core.active_world(), id);
            if let EntityRecord {
                spot_light: Some(l),
                transform,
                ..
            } = rec
            {
                c |= super::inspector_lights::spot_ui(u, l, transform.as_mut(), parent);
                super::inspector_lights::aim_hint(u);
            }
        }
        "rigid_body" => {
            if let Some(rb) = &mut rec.rigid_body {
                let types = [
                    BodyType::Dynamic,
                    BodyType::Fixed,
                    BodyType::KinematicPosition,
                    BodyType::KinematicVelocity,
                ];
                let names = BODY_TYPE_NAMES.map(|(name, _)| name);
                let mut idx = types.iter().position(|t| *t == rb.body_type).unwrap_or(0);
                if widgets::combo_row(u, "Type", ("bodytype", id.0), &mut idx, &names) {
                    rb.body_type = types[idx];
                    c = true;
                }
                // What the chosen type means, in the words of the games it is for.
                if let Some((_, what)) = BODY_TYPE_NAMES.get(idx) {
                    widgets::hint(u, what);
                }
                // A script moves this Static object: say so, with the fix.
                if rb.body_type == BodyType::Fixed
                    && super::trigger_note::show_static_mover(u, core, id)
                {
                    rb.body_type = BodyType::KinematicPosition;
                    c = true;
                }
                // Forces only move dynamic bodies: the rest is disabled, not hidden.
                let dynamic = rb.body_type == BodyType::Dynamic;
                let rb_defaults = RigidBody::default();
                u.add_enabled_ui(dynamic, |u| {
                    c |= row_with_tip(
                        u,
                        "Extra mass",
                        Some("Added to the mass computed from the colliders' density (kg)."),
                        |u| widgets::drag_f32(u, &mut rb.additional_mass, 0.05, 0.0..=1e6).changed(),
                    );
                    c |= row_with_tip(
                        u,
                        "Drag",
                        Some("Slows movement over time, like air resistance (linear damping). 0 = none."),
                        |u| widgets::drag_f32(u, &mut rb.linear_damping, 0.01, 0.0..=100.0).changed(),
                    );
                    c |= row_with_tip(
                        u,
                        "Spin drag",
                        Some("Slows rotation over time (angular damping). 0 = spins forever."),
                        |u| widgets::drag_f32(u, &mut rb.angular_damping, 0.01, 0.0..=100.0).changed(),
                    );
                    c |= row_with_tip(
                        u,
                        "Gravity scale",
                        Some("1 = normal gravity, 0 = floats, negative = falls up."),
                        |u| widgets::drag_f32(u, &mut rb.gravity_scale, 0.05, -100.0..=100.0).changed(),
                    );
                    c |= row_with_tip(
                        u,
                        "Stay upright",
                        Some("Never tips over or spins (lock rotation): typical for characters."),
                        |u| widgets::checkbox(u, &mut rb.lock_rotations).changed(),
                    );
                    if simple_mode::show_advanced(u, rb.ccd == rb_defaults.ccd) {
                        c |= row_with_tip(
                            u,
                            "Fast-moving",
                            Some("Continuous collision: stops fast objects (bullets) from passing through thin walls. Costs more."),
                            |u| widgets::checkbox(u, &mut rb.ccd).changed(),
                        );
                    }
                    if simple_mode::show_advanced(u, rb.can_sleep == rb_defaults.can_sleep) {
                        c |= row_with_tip(
                            u,
                            "Sleep when resting",
                            Some("Resting bodies stop simulating until something touches them (saves time)."),
                            |u| widgets::checkbox(u, &mut rb.can_sleep).changed(),
                        );
                    }
                });
                let constraints_default = rb.lock_translation == rb_defaults.lock_translation
                    && rb.lock_rotation == rb_defaults.lock_rotation
                    && rb.mass == rb_defaults.mass
                    && rb.center_of_mass == rb_defaults.center_of_mass
                    && rb.interpolate == rb_defaults.interpolate;
                if simple_mode::show_advanced(u, constraints_default) {
                    egui::CollapsingHeader::new(
                        RichText::new(format!("{}  Constraints & mass", icons::LOCK))
                            .color(PALETTE.text_dim),
                    )
                    .id_salt(("rb_more", id.0))
                    .show(u, |u| {
                        for (label, tip, axes) in [
                            (
                                "Freeze position",
                                "Stops movement along these world axes.",
                                &mut rb.lock_translation,
                            ),
                            (
                                "Freeze rotation",
                                "Stops rotation around these axes.",
                                &mut rb.lock_rotation,
                            ),
                        ] {
                            c |= row_with_tip(u, label, Some(tip), |u| {
                                let mut ch = false;
                                for (i, a) in ["X", "Y", "Z"].iter().enumerate() {
                                    ch |= u.checkbox(&mut axes[i], *a).changed();
                                }
                                ch
                            });
                        }
                        c |= row_with_tip(
                            u,
                            "Mass",
                            Some("Explicit mass in kg. 0 = computed from the colliders' density."),
                            |u| widgets::drag_f32(u, &mut rb.mass, 0.05, 0.0..=1e7).changed(),
                        );
                        let mut has_com = rb.center_of_mass.is_some();
                        c |= row_with_tip(
                            u,
                            "Custom center of mass",
                            Some("Off: computed from the colliders."),
                            |u| {
                                let ch = widgets::checkbox(u, &mut has_com).changed();
                                if ch {
                                    rb.center_of_mass = has_com.then_some(Vec3::ZERO);
                                }
                                ch
                            },
                        );
                        if let Some(com) = &mut rb.center_of_mass {
                            c |= widgets::vec3_row(u, "Center of mass", com, 0.01);
                        }
                        c |= row_with_tip(
                            u,
                            "Interpolate",
                            Some("Smooths motion between physics steps on high-refresh displays."),
                            |u| widgets::checkbox(u, &mut rb.interpolate).changed(),
                        );
                    });
                }
                if rec.collider.is_none() && !has_child_collider(core.active_world(), id) {
                    u.add_space(2.0);
                    egui::Frame::new()
                        .fill(PALETTE.accent_bg)
                        .corner_radius(4)
                        .inner_margin(6)
                        .show(u, |u| {
                            u.horizontal_wrapped(|u| {
                                u.label(
                                    RichText::new(format!(
                                        "{}  No collider: this body will fall through everything.",
                                        icons::WARNING
                                    ))
                                    .small(),
                                );
                                if u.small_button("Add fitted collider").clicked() {
                                    actions.push(InspectorAction::AddFittedCollider);
                                }
                            });
                        });
                }
            }
        }
        "velocity" => {
            if let Some(v) = &mut rec.velocity {
                c |= widgets::vec3_row(u, "Linear", &mut v.linear, 0.05);
                c |= widgets::vec3_row(u, "Angular", &mut v.angular, 0.05);
            }
        }
        "collider" => {
            if let Some(col) = &mut rec.collider {
                let scale = super::trigger_note::world_scale(core.active_world(), id);
                c |= collider_ui(
                    u,
                    id,
                    col,
                    &core.manifest.simulation.collision_layers,
                    scale,
                );
                if super::trigger_note::show(u, core, id) {
                    actions.push(InspectorAction::TriggerReachUp);
                }
                // A body-less collider is static scenery: moved by its script, it needs a
                // kinematic body.
                if rec.rigid_body.is_none() && super::trigger_note::show_static_mover(u, core, id) {
                    actions.push(InspectorAction::MakeKinematic);
                    c = true;
                }
                if has_mesh(core.active_world(), id)
                    && u.small_button(format!("{}  Fit to mesh", icons::BOUNDING_BOX))
                        .on_hover_text(
                            "Size and centre the collider on the object's meshes, its children's included (a trigger made to reach up keeps its reach)",
                        )
                        .clicked()
                {
                    actions.push(InspectorAction::FitCollider);
                }
            }
        }
        "script" => {
            if let Some(s) = &mut rec.script {
                c |= super::inspector_script::script_ui(u, core, id, s, ctx, live_fields, actions);
            }
        }
        "audio_source" => {
            if let Some(a) = &mut rec.audio_source {
                super::sound_status::show(u, core, id);
                let mut p = (!a.path.is_empty()).then(|| a.path.clone());
                if row(u, "Clip", |u| {
                    reflect::asset_field(
                        u,
                        ("clip", id.0),
                        &mut p,
                        &[".wav", ".ogg", ".mp3", ".flac"],
                        ctx,
                    )
                }) {
                    a.path = p.unwrap_or_default();
                    c = true;
                }
                c |= widgets::slider_row(u, "Volume", &mut a.volume, 0.0..=2.0);
                c |= widgets::f32_row(u, "Pitch", &mut a.pitch, 0.01, 0.01..=10.0);
                c |= widgets::bool_row(u, "Loop", &mut a.looping);
                c |= row_with_tip(
                    u,
                    "Spatial (3D)",
                    Some("Volume and panning follow the listener's position."),
                    |u| widgets::checkbox(u, &mut a.spatial).changed(),
                );
                if a.spatial {
                    c |= widgets::f32_row(u, "Max distance", &mut a.max_distance, 0.1, 0.1..=1e4);
                }
                c |= widgets::bool_row(u, "Play on start", &mut a.play_on_start);
                // Mixer routing.
                let mut buses: Vec<String> = ["sfx", "music", "voice", "ui", "master"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect();
                for b in &core.manifest.audio.buses {
                    if !buses.contains(&b.name) {
                        buses.push(b.name.clone());
                    }
                }
                let current = if a.bus.is_empty() {
                    "sfx".to_string()
                } else {
                    a.bus.clone()
                };
                if !buses.contains(&current) {
                    buses.push(current.clone());
                }
                let mut idx = buses.iter().position(|b| *b == current).unwrap_or(0);
                let refs: Vec<&str> = buses.iter().map(String::as_str).collect();
                let ad = AudioSource::default();
                if simple_mode::show_advanced(u, current == "sfx")
                    && row_with_tip(
                        u,
                        "Bus",
                        Some("Mixer bus this sound plays on (volume, effects, pausing)."),
                        |u| widgets::combo(u, ("bus", id.0), &mut idx, &refs),
                    )
                {
                    a.bus = buses[idx].clone();
                    c = true;
                }
                let playback_default = a.stream == ad.stream
                    && a.priority == ad.priority
                    && a.max_instances == ad.max_instances
                    && a.refuse_over_limit == ad.refuse_over_limit
                    && a.fade_in == ad.fade_in;
                if simple_mode::show_advanced(u, playback_default) {
                    egui::CollapsingHeader::new(RichText::new(format!("{}  Playback", icons::SLIDERS)).color(PALETTE.text_dim))
                    .id_salt(("audio_more", id.0))
                    .show(u, |u| {
                        c |= row_with_tip(u, "Stream", Some("Stream from disk instead of decoding into memory (long music/ambience). Long clips stream automatically."), |u| widgets::checkbox(u, &mut a.stream).changed());
                        c |= row_with_tip(u, "Priority", Some("-1000..1000. Past the voice limit, new sounds replace the lowest-priority, oldest voice."), |u| {
                            widgets::number(u, egui::DragValue::new(&mut a.priority).range(-1000..=1000)).changed()
                        });
                        c |= row_with_tip(u, "Max instances", Some("Most simultaneous copies of this clip (0 = unlimited); one more recycles the oldest."), |u| {
                            widgets::number(u, egui::DragValue::new(&mut a.max_instances).range(0..=256)).changed()
                        });
                        if a.max_instances > 0 {
                            c |= row_with_tip(u, "Over limit", Some("What happens when one more copy starts: recycle the oldest copy, or refuse the new one."), |u| {
                                let mut i = usize::from(a.refuse_over_limit);
                                let changed = widgets::combo(u, ("over_limit", id.0), &mut i, &["Recycle oldest", "Refuse new"]);
                                a.refuse_over_limit = i == 1;
                                changed
                            });
                        }
                        c |= row_with_tip(u, "Fade in", Some("Seconds to fade in when the sound starts."), |u| {
                            widgets::drag_f32(u, &mut a.fade_in, 0.01, 0.0..=60.0).changed()
                        });
                    });
                }
                let spatial_default = a.rolloff == ad.rolloff
                    && a.rolloff_factor == ad.rolloff_factor
                    && a.min_distance == ad.min_distance
                    && a.doppler == ad.doppler
                    && a.cone_inner_angle == ad.cone_inner_angle
                    && a.cone_outer_angle == ad.cone_outer_angle
                    && a.cone_outer_volume == ad.cone_outer_volume;
                if a.spatial && simple_mode::show_advanced(u, spatial_default) {
                    egui::CollapsingHeader::new(RichText::new(format!("{}  3D sound", icons::EAR)).color(PALETTE.text_dim))
                        .id_salt(("audio_3d", id.0))
                        .show(u, |u| {
                            let models = ember_runtime::core::AudioRolloff::ALL;
                            let names = models.map(rolloff_label);
                            let mut i = models.iter().position(|m| *m == a.rolloff).unwrap_or(0);
                            if widgets::combo_row(u, "Falloff", ("rolloff", id.0), &mut i, &names) {
                                a.rolloff = models[i];
                                c = true;
                            }
                            c |= widgets::f32_row(u, "Falloff factor", &mut a.rolloff_factor, 0.01, 0.01..=10.0);
                            c |= row_with_tip(u, "Min distance", Some("Full volume within this distance (m)."), |u| {
                                widgets::drag_f32(u, &mut a.min_distance, 0.05, 0.01..=1e4).changed()
                            });
                            c |= row_with_tip(u, "Doppler", Some("0 = off, 1 = physically accurate pitch shift with motion."), |u| {
                                widgets::drag_f32(u, &mut a.doppler, 0.01, 0.0..=10.0).changed()
                            });
                            c |= row_with_tip(u, "Cone inner", Some("Full-volume cone angle around the entity's forward axis (360 = all around)."), |u| {
                                widgets::drag_f32(u, &mut a.cone_inner_angle, 1.0, 0.0..=360.0).changed()
                            });
                            c |= widgets::f32_row(u, "Cone outer", &mut a.cone_outer_angle, 1.0, 0.0..=360.0);
                            c |= widgets::slider_row(u, "Outer volume", &mut a.cone_outer_volume, 0.0..=1.0);
                        });
                }
            }
        }
        "audio_listener" => {
            if let Some(l) = &mut rec.audio_listener {
                c |= widgets::slider_row(u, "Volume", &mut l.volume, 0.0..=2.0);
            }
        }
        "joint" => {
            if let Some(j) = &mut rec.joint {
                c |= joint_ui(u, id, j, ctx);
            }
        }
        "animator" => {
            if let Some(a) = &mut rec.animator {
                c |= animator_ui(u, core, id, a, ctx, actions);
            }
        }
        "blockout" => {
            if let Some(b) = &mut rec.blockout {
                let e = super::blockout_ui::edit(u, id, b);
                c |= e.changed;
                // A new pivot keeps the geometry where it is: the entity moves.
                if e.shift != Vec3::ZERO
                    && let Some(t) = &mut rec.transform
                {
                    *t = crate::core::blockout::shifted(*t, e.shift);
                }
                if e.changed || e.rebuild {
                    actions.push(InspectorAction::RegenerateBlockout);
                }
            }
        }
        "particle_emitter" => {
            if let Some(j) = json.get_mut(&kind) {
                if let Ok(e) =
                    serde_json::from_value::<ember_runtime::core::ParticleEmitter>(j.clone())
                {
                    actions.extend(
                        super::inspector_effect::effect_strip(u, core, id, &e)
                            .map(InspectorAction::Effect),
                    );
                }
                let (changed, action) =
                    super::inspector_vfx::particle_emitter_ui(u, core, id, j, ctx);
                c |= changed;
                actions.extend(action.map(InspectorAction::Particles));
            }
        }
        "lod" => {
            if let Some(j) = json.get_mut(&kind) {
                let (changed, preview) = super::inspector_vfx::lod_ui(u, core, id, j, ctx);
                c |= changed;
                actions.extend(preview.map(InspectorAction::LodPreview));
            }
        }
        "reflection_probe" => {
            if let Some(j) = json.get_mut(&kind) {
                let (changed, cmd) = super::inspector_render::reflection_probe_ui(u, id, j, ctx);
                c |= changed;
                actions.extend(cmd.map(InspectorAction::Command));
            }
        }
        "decal" => {
            if let Some(j) = json.get_mut(&kind) {
                c |= super::inspector_decal::decal_ui(u, id.0, j, ctx);
            }
        }
        "mesh_collider" => {
            if let Some(j) = json.get_mut(&kind) {
                c |= super::inspector_mesh_collider::mesh_collider_ui(
                    u,
                    rec.mesh_collider.as_ref(),
                    j,
                    ctx,
                );
            }
        }
        "irradiance_volume" => {
            if let Some(j) = json.get_mut(&kind) {
                let (changed, cmd) = super::lighting_ui::irradiance_volume_ui(u, core, id, j, ctx);
                c |= changed;
                actions.extend(cmd.map(InspectorAction::Command));
            }
        }
        "area_light" => {
            if let Some(j) = json.get_mut(&kind) {
                let scale = core
                    .active_world()
                    .get::<ember_runtime::core::GlobalTransform>(id)
                    .map_or((1.0, 1.0), |g| {
                        let (s, _, _) = g.0.to_scale_rotation_translation();
                        (s.x, s.y)
                    });
                c |= super::lighting_ui::area_light_ui(u, id, j, scale, ctx);
            }
        }
        "spline" | "path_follower" | "nav_patrol" => {
            if let Some(j) = json.get_mut(&kind) {
                let world = core.active_world();
                let mut cmds = Vec::new();
                c |= match kind.name() {
                    "spline" => super::inspector_paths::spline_ui(u, world, id, j, ctx, &mut cmds),
                    "path_follower" => {
                        super::inspector_paths::path_follower_ui(u, world, id, j, ctx, &mut cmds)
                    }
                    _ => super::inspector_paths::nav_patrol_ui(u, world, id, j, ctx, &mut cmds),
                };
                actions.extend(cmds.into_iter().map(InspectorAction::Command));
            }
        }
        "two_bone_ik" => {
            if let Some(j) = json.get_mut(&kind) {
                c |= super::inspector_ik::two_bone_ik_ui(u, core.active_world(), id, j, ctx);
            }
        }
        "look_at_ik" => {
            if let Some(j) = json.get_mut(&kind) {
                c |= super::inspector_ik::look_at_ik_ui(u, core.active_world(), id, j, ctx);
            }
        }
        "sequence_player" => {
            if let Some(j) = json.get_mut(&kind) {
                c |= super::sequence_ui::player_ui(u, id, j, ctx);
            }
        }
        "foot_ik" => {
            if let Some(j) = json.get_mut(&kind) {
                let layers = &core.manifest.simulation.collision_layers;
                c |= super::inspector_ik::foot_ik_ui(u, core.active_world(), id, j, layers, ctx);
            }
        }
        "light_profile" => {
            if let Some(j) = json.get_mut(&kind) {
                c |= super::lighting_ui::light_profile_ui(u, core.active_world(), id, j, ctx);
            }
        }
        "light_cookie" => {
            if let Some(j) = json.get_mut(&kind) {
                c |= super::lighting_ui::light_cookie_ui(u, core.active_world(), id, j, ctx);
            }
        }
        "post_process_volume" => {
            if let Some(j) = json.get_mut(&kind) {
                let name = core.active_world().name(id);
                let (changed, action) =
                    super::inspector_render::post_process_volume_ui(u, id, &name, j, ctx);
                c |= changed;
                actions.extend(action.map(InspectorAction::Grading));
            }
        }
        _ => {
            if let Some(changed) =
                super::ui_tools::component_body(u, core, ui_tools, id, kind.name(), rec)
            {
                return changed;
            }
            if let Some(j) = json.get_mut(&kind) {
                c |= reflect::edit_object(u, kind.name(), j, ctx);
            }
            let mut cmds = Vec::new();
            super::ui_tools::extra_rows(u, core, id, kind.name(), &mut cmds);
            if kind.name() == "nav_mesh_surface" {
                super::nav_tools::surface_rows(u, core, id, &mut cmds);
            }
            actions.extend(cmds.into_iter().map(InspectorAction::Command));
        }
    }
    c
}

fn animator_ui(
    u: &mut Ui,
    core: &EditorCore,
    id: EntityId,
    a: &mut ember_runtime::core::Animator,
    ctx: &mut FieldCtx<'_>,
    actions: &mut Vec<InspectorAction>,
) -> bool {
    let mut c = false;
    let mut src = (!a.source.is_empty()).then(|| a.source.clone());
    if row_with_tip(
        u,
        "Model",
        Some("The glTF/GLB file whose clips play here."),
        |u| reflect::asset_field(u, ("anim_src", id.0), &mut src, &[".glb", ".gltf"], ctx),
    ) {
        a.source = src.unwrap_or_default();
        c = true;
    }
    let mut graph = (!a.graph.is_empty()).then(|| a.graph.clone());
    if row_with_tip(
        u,
        "Graph",
        Some(
            "An animation graph (state machine) that picks and blends the clips from parameters scripts set. Without one, scripts play clips directly.",
        ),
        |u| {
            reflect::asset_field(
                u,
                ("anim_graph", id.0),
                &mut graph,
                &[ember_runtime::core::anim_graph::ANIM_GRAPH_EXTENSION],
                ctx,
            )
        },
    ) {
        a.graph = graph.unwrap_or_default();
        c = true;
    }
    if !a.graph.is_empty() {
        row(u, "", |u| {
            if widgets::icon_text_button(u, icons::GRAPH, "Open graph editor").clicked() {
                actions.push(InspectorAction::OpenAnimGraph(a.graph.clone()));
            }
        });
    } else if !a.source.is_empty() {
        row(u, "", |u| {
            if widgets::icon_text_button(u, icons::PLUS, "New graph…")
                .on_hover_text("Create a state machine with a state per clip (and a locomotion blend space when the model walks and runs) and use it here")
                .clicked()
            {
                actions.push(InspectorAction::NewAnimGraph(a.source.clone()));
            }
        });
    }
    if !a.source.is_empty() {
        row(u, "More clips", |u| {
            if widgets::icon_text_button(u, icons::PERSON_SIMPLE_RUN, "From other models…")
                .on_hover_text("Play another model's animations on this one, retargeted onto its skeleton (in the model's import settings)")
                .clicked()
            {
                actions.push(InspectorAction::ModelSettings(a.source.clone()));
            }
        });
    }
    // Clip list from the model (with the model a borrowed clip comes from).
    let clips: Vec<(String, f64, Option<String>)> = core
        .animation_clips(id)
        .ok()
        .and_then(|v| v.get("clips").and_then(|c| c.as_array()).cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|c| {
            Some((
                c.get("name")?.as_str()?.to_string(),
                c.get("duration").and_then(|d| d.as_f64()).unwrap_or(0.0),
                c.get("from")
                    .and_then(|f| f.as_str())
                    .map(|f| f.rsplit('/').next().unwrap_or(f).to_string()),
            ))
        })
        .collect();
    let mut names: Vec<String> = vec!["(none)".to_string()];
    names.extend(clips.iter().map(|(n, d, from)| match from {
        Some(f) => format!("{n}  ({d:.2}s, from {f})"),
        None => format!("{n}  ({d:.2}s)"),
    }));
    let mut idx = clips
        .iter()
        .position(|(n, _, _)| *n == a.autoplay)
        .map_or(0, |i| i + 1);
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    if a.graph.is_empty() {
        if row_with_tip(
            u,
            "Autoplay",
            Some("Clip that starts when the game starts."),
            |u| widgets::combo(u, ("autoplay", id.0), &mut idx, &refs),
        ) {
            a.autoplay = if idx == 0 {
                String::new()
            } else {
                clips[idx - 1].0.clone()
            };
            c = true;
        }
        c |= widgets::bool_row(u, "Loop", &mut a.looping);
    } else {
        widgets::hint(
            u,
            "The graph picks and loops the clips (Autoplay and Loop are not used).",
        );
    }
    c |= row_with_tip(
        u,
        "Speed",
        Some("Playback speed; negative plays backwards."),
        |u| widgets::drag_f32(u, &mut a.speed, 0.01, -10.0..=10.0).changed(),
    );
    c |= row_with_tip(
        u,
        "Root motion",
        Some(
            "Move the entity by the root bone's horizontal motion instead of animating it in place.",
        ),
        |u| widgets::checkbox(u, &mut a.root_motion).changed(),
    );
    if a.root_motion {
        c |= row_with_tip(
            u,
            "Turn with root",
            Some("Also turn the entity by the root bone's rotation around the up axis."),
            |u| widgets::checkbox(u, &mut a.root_motion_yaw).changed(),
        );
        c |= row_with_tip(
            u,
            "Script applies",
            Some(
                "Compute the motion but don't move the entity: scripts read root_motion_delta() and move it themselves (character controllers, physics).",
            ),
            |u| widgets::checkbox(u, &mut a.root_motion_manual).changed(),
        );
    }
    c |= row_with_tip(
        u,
        "Ignore pause",
        Some(
            "Keep animating with real time while the game is paused (time scale 0), e.g. for pause menus.",
        ),
        |u| widgets::checkbox(u, &mut a.unscaled_time).changed(),
    );
    if !a.graph.is_empty() || !a.drivers.is_empty() {
        c |= super::inspector_drivers::drivers_section(u, core, id, a);
    }
    if !a.events.is_empty() && core.is_playing() {
        widgets::hint(
            u,
            &format!(
                "{} animation event marker(s): stop the game to edit them on the clip's timeline.",
                a.events.len()
            ),
        );
    }
    if clips.is_empty() {
        if !a.source.is_empty() {
            widgets::hint(u, "This model has no animation clips.");
        }
        return c;
    }
    // Preview (edit mode): pose the model at a clip time, or play it; undoable.
    if !core.is_playing() {
        egui::CollapsingHeader::new(
            RichText::new(format!("{}  Preview", icons::PLAY)).color(PALETTE.text_dim),
        )
        .id_salt(("anim_preview", id.0))
        .default_open(true)
        .show(u, |u| {
            let key = u.make_persistent_id(("anim_prev_state", id.0));
            let mut p: ClipPreview = u.data_mut(|d| d.get_temp(key)).unwrap_or_default();
            p.clip = p.clip.min(clips.len() - 1);
            let mut changed = false;
            // Every clip with its length; clicking one previews it.
            for (i, (name, duration, from)) in clips.iter().enumerate() {
                // A borrowed clip is marked with a link; where it comes from is on hover
                // (a model name could widen the column).
                let text = match from {
                    Some(_) => format!("{}  {name}  ·  {duration:.2} s", icons::LINK),
                    None => format!("{name}  ·  {duration:.2} s"),
                };
                let r = u.selectable_label(i == p.clip, text);
                let r = match from {
                    Some(f) => r.on_hover_text(format!("Retargeted from {f}")),
                    None => r,
                };
                if r.clicked() && i != p.clip {
                    p.clip = i;
                    p.time = 0.0;
                    changed = true;
                }
            }
            let dur = clips[p.clip].1.max(0.0) as f32;
            u.horizontal(|u| {
                let (icon, tip) = if p.playing {
                    (icons::PAUSE, "Pause")
                } else {
                    (icons::PLAY, "Play the clip on the model")
                };
                if u.button(icon).on_hover_text(tip).clicked() {
                    p.playing = !p.playing;
                    if p.playing && !p.looping && p.time >= dur {
                        p.time = 0.0;
                    }
                }
                u.checkbox(&mut p.looping, "Loop")
                    .on_hover_text("Start over at the end (otherwise stop there)");
                u.label(RichText::new("Speed").color(PALETTE.text_dim));
                widgets::number(u,
                    egui::DragValue::new(&mut p.speed)
                        .range(-4.0..=4.0)
                        .speed(0.01)
                        .suffix("×"),
                )
                .on_hover_text("Playback speed of the preview (negative plays backwards)");
            });
            changed |= row(u, "Time", |u| {
                u.spacing_mut().slider_width = (u.available_width() - 72.0).max(40.0);
                widgets::add_slider(u,
                    egui::Slider::new(&mut p.time, 0.0..=dur.max(0.001))
                        .suffix(" s")
                        .max_decimals(2),
                )
                .changed()
            });
            if p.playing {
                let dt = u.input(|i| i.stable_dt).min(0.1);
                let (time, playing) = advance_preview(p.time, dt, p.speed, dur, p.looping);
                p.time = time;
                p.playing = playing;
                changed = true;
                u.ctx().request_repaint();
            }
            if changed {
                actions.push(InspectorAction::PreviewAnimation(
                    Some(clips[p.clip].0.clone()),
                    p.time,
                ));
            }
            if u.small_button(format!("{}  Rest pose", icons::ARROW_COUNTER_CLOCKWISE))
                .clicked()
            {
                p.playing = false;
                actions.push(InspectorAction::PreviewAnimation(None, 0.0));
            }
            // Event markers (notifies) of the previewed clip on its timeline; the
            // playhead is the preview time.
            u.add_space(6.0);
            u.label(
                RichText::new(format!("{}  Events on {}", icons::FLAG, clips[p.clip].0))
                    .color(PALETTE.text_dim),
            )
            .on_hover_text("Crossing a marker calls the script hook on_animation_event(name) on this entity: footsteps, sounds, hit frames");
            let tkey = u.make_persistent_id(("anim_events_timeline", id.0));
            let mut t: super::anim_graph_ui::TimelineState =
                u.data_mut(|d| d.get_temp(tkey)).unwrap_or_default();
            t.playhead = p.time;
            if super::anim_graph_ui::notify_timeline(
                u,
                ("anim_events", id.0),
                &mut a.events,
                &clips[p.clip].0,
                dur,
                &mut t,
            ) {
                c = true;
            }
            if (t.playhead - p.time).abs() > 1e-6 {
                p.time = t.playhead;
                p.playing = false;
                actions.push(InspectorAction::PreviewAnimation(
                    Some(clips[p.clip].0.clone()),
                    p.time,
                ));
            }
            u.data_mut(|d| d.insert_temp(tkey, t));
            u.data_mut(|d| d.insert_temp(key, p));
        });
    }
    c
}

/// The warning under a scale with an axis at 0 (the object is flattened to
/// nothing: invisible, and its collider stops working), if it has one.
pub(super) fn zero_scale_note(scale: Vec3) -> Option<String> {
    let zero: Vec<&str> = ["X", "Y", "Z"]
        .iter()
        .zip(scale.to_array())
        .filter(|(_, v)| v.abs() < 1e-6)
        .map(|(a, _)| *a)
        .collect();
    (!zero.is_empty()).then(|| {
        format!(
            "{}  Scale {} is 0: the object is flattened to nothing (invisible, and its collider stops working). Use a small value such as 0.01.",
            icons::WARNING,
            zero.join(", ")
        )
    })
}

/// The yellow "not set" line under an entity field the script uses while
/// no entity is assigned to it.
pub(super) fn unset_entity_note(u: &mut Ui, name: &str) {
    u.label(
        RichText::new(format!(
            "{}  `{name}` is not set: the script uses it. Pick an entity (or drag one here from the hierarchy).",
            icons::WARNING
        ))
        .small()
        .color(PALETTE.warning),
    )
    .on_hover_text(format!(
        "Until an entity is assigned, `{name}.send(...)` reaches no one and reading `{name}.position` stops the hook with an error."
    ));
}

/// The animator inspector's clip preview: which clip, where, and whether it plays.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ClipPreview {
    clip: usize,
    time: f32,
    playing: bool,
    looping: bool,
    speed: f32,
}

impl Default for ClipPreview {
    fn default() -> Self {
        Self {
            clip: 0,
            time: 0.0,
            playing: false,
            looping: true,
            speed: 1.0,
        }
    }
}

/// Advances a playing clip preview by `dt` seconds at `speed` within a clip of `duration`:
/// the new time and whether it still plays (a clip that does not loop stops at its end, or
/// its start when playing backwards).
fn advance_preview(time: f32, dt: f32, speed: f32, duration: f32, looping: bool) -> (f32, bool) {
    let (dt, speed) = (finite(dt), finite(speed));
    if duration <= 0.0 || !duration.is_finite() {
        return (0.0, false);
    }
    let t = finite(time) + dt * speed;
    if looping {
        (t.rem_euclid(duration), true)
    } else if t >= duration {
        (duration, false)
    } else if t <= 0.0 && speed < 0.0 {
        (0.0, false)
    } else {
        (t.max(0.0), true)
    }
}

/// `v`, or 0 when it is not finite.
fn finite(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

fn joint_ui(u: &mut Ui, id: EntityId, j: &mut Joint, ctx: &mut FieldCtx<'_>) -> bool {
    use ember_runtime::core::{JointKind, JointMotor};
    let mut c = false;
    let names = [
        "Fixed",
        "Hinge",
        "Slider",
        "Ball",
        "Distance",
        "Spring",
        "Limited ball",
    ];
    let cur = match j.kind {
        JointKind::Fixed => 0,
        JointKind::Hinge { .. } => 1,
        JointKind::Slider { .. } => 2,
        JointKind::Ball => 3,
        JointKind::Distance { .. } => 4,
        JointKind::Spring { .. } => 5,
        JointKind::LimitedBall { .. } => 6,
    };
    let mut sel = cur;
    if widgets::combo_row(u, "Type", ("jointkind", id.0), &mut sel, &names) && sel != cur {
        j.kind = match sel {
            0 => JointKind::Fixed,
            1 => JointKind::Hinge {
                axis: Vec3::Y,
                limits: None,
                motor: JointMotor::default(),
            },
            2 => JointKind::Slider {
                axis: Vec3::X,
                limits: None,
                motor: JointMotor::default(),
            },
            3 => JointKind::Ball,
            4 => JointKind::Distance { min: 0.0, max: 1.0 },
            6 => JointKind::LimitedBall {
                x: [-0.5, 0.5],
                y: [-0.5, 0.5],
                z: [0.0, 0.0],
            },
            _ => JointKind::Spring {
                rest_length: 1.0,
                stiffness: 50.0,
                damping: 2.0,
            },
        };
        c = true;
    }
    let mut target = j.target.is_valid().then_some(j.target);
    if row_with_tip(
        u,
        "Connected to",
        Some("The other entity's body. None = fixed to the world."),
        |u| reflect::entity_field(u, ("jtarget", id.0), &mut target, ctx),
    ) {
        j.target = target.unwrap_or(EntityId::INVALID);
        c = true;
    }
    c |= widgets::vec3_row(u, "Anchor", &mut j.anchor, 0.01);
    c |= widgets::vec3_row(u, "Connected anchor", &mut j.target_anchor, 0.01);
    match &mut j.kind {
        JointKind::Hinge {
            axis,
            limits,
            motor,
        }
        | JointKind::Slider {
            axis,
            limits,
            motor,
        } => {
            c |= widgets::vec3_row(u, "Axis", axis, 0.01);
            let mut has = limits.is_some();
            c |= row_with_tip(
                u,
                "Limits",
                Some("Hinge: angles in radians. Slider: distances in metres."),
                |u| {
                    let ch = widgets::checkbox(u, &mut has).changed();
                    if ch {
                        *limits = has.then_some([-1.0, 1.0]);
                    }
                    ch
                },
            );
            if let Some(l) = limits {
                c |= row(u, "Min / max", |u| {
                    widgets::drag_f32(u, &mut l[0], 0.01, -1e6..=1e6).changed()
                        | widgets::drag_f32(u, &mut l[1], 0.01, -1e6..=1e6).changed()
                });
            }
            let mut json = serde_json::to_value(*motor).unwrap_or_default();
            egui::CollapsingHeader::new(
                RichText::new(format!("{}  Motor", icons::GAUGE)).color(PALETTE.text_dim),
            )
            .id_salt(("motor", id.0))
            .show(u, |u| {
                if reflect::edit_object(u, "motor", &mut json, ctx)
                    && let Ok(m) = serde_json::from_value(json.clone())
                {
                    *motor = m;
                    c = true;
                }
            });
        }
        JointKind::Distance { min, max } => {
            c |= widgets::f32_row(u, "Min distance", min, 0.01, 0.0..=1e6);
            c |= widgets::f32_row(u, "Max distance", max, 0.01, 0.0..=1e6);
        }
        JointKind::Spring {
            rest_length,
            stiffness,
            damping,
        } => {
            c |= widgets::f32_row(u, "Rest length", rest_length, 0.01, 0.0..=1e6);
            c |= widgets::f32_row(u, "Stiffness", stiffness, 0.5, 0.0..=1e9);
            c |= widgets::f32_row(u, "Damping", damping, 0.05, 0.0..=1e9);
        }
        JointKind::LimitedBall { x, y, z } => {
            let pi = std::f32::consts::PI;
            for (label, l) in [("Pitch (X)", x), ("Yaw (Y)", y), ("Roll (Z)", z)] {
                c |= row_with_tip(
                    u,
                    label,
                    Some("Min / max rotation about this local axis, radians. 0 / 0 locks it."),
                    |u| {
                        widgets::drag_f32(u, &mut l[0], 0.01, -pi..=pi).changed()
                            | widgets::drag_f32(u, &mut l[1], 0.01, -pi..=pi).changed()
                    },
                );
            }
        }
        _ => {}
    }
    c |= widgets::bool_row(u, "Collide connected", &mut j.collide_connected);
    c |= row_with_tip(
        u,
        "Break force",
        Some("The joint breaks above this force (N). 0 = unbreakable."),
        |u| widgets::drag_f32(u, &mut j.break_force, 1.0, 0.0..=1e12).changed(),
    );
    c |= row_with_tip(
        u,
        "Break torque",
        Some("The joint breaks above this torque (N·m). 0 = unbreakable."),
        |u| widgets::drag_f32(u, &mut j.break_torque, 1.0, 0.0..=1e12).changed(),
    );
    c
}

fn has_child_collider(world: &World, id: EntityId) -> bool {
    world
        .descendants(id)
        .into_iter()
        .any(|d| world.has::<Collider>(d))
}

fn camera_buttons(u: &mut Ui, core: &EditorCore, actions: &mut Vec<InspectorAction>) {
    u.horizontal(|u| {
        if u.small_button(format!("{}  Align with view", icons::VIDEO_CAMERA))
            .on_hover_text("Move this camera to the editor viewpoint")
            .clicked()
        {
            let cam = &core.editor_camera;
            let t = Transform {
                translation: cam.position(),
                rotation: cam.rotation(),
                scale: Vec3::ONE,
            };
            actions.push(InspectorAction::AlignWithView(t));
        }
        if u.small_button(format!("{}  Look through", icons::EYE))
            .on_hover_text("Move the editor view to this camera")
            .clicked()
        {
            actions.push(InspectorAction::LookThrough);
        }
    });
}

/// A row of per-layer checkboxes editing a 32-bit layer mask.
pub(super) fn layer_mask_row(
    u: &mut Ui,
    label: &str,
    tip: &str,
    id: (u64, &str),
    mask: &mut u32,
    names: &[String],
) -> bool {
    let mut changed = false;
    row_with_tip(u, label, Some(tip), |u| {
        let shown: Vec<String> = names
            .iter()
            .enumerate()
            .filter(|(i, _)| *mask & (1u32 << i) != 0)
            .map(|(_, n)| n.clone())
            .collect();
        let text = if *mask == u32::MAX {
            "Everything".to_string()
        } else if *mask == 0 {
            "Nothing".to_string()
        } else if shown.is_empty() {
            format!("0x{:08X}", *mask)
        } else {
            shown.join(", ")
        };
        egui::ComboBox::from_id_salt(id)
            .selected_text(text)
            .truncate()
            .width((u.available_width() - 30.0).clamp(60.0, 240.0))
            .show_ui(u, |u| {
                if u.button("Everything").clicked() {
                    *mask = u32::MAX;
                    changed = true;
                }
                if u.button("Nothing").clicked() {
                    *mask = 0;
                    changed = true;
                }
                u.separator();
                for (i, n) in names.iter().enumerate().take(32) {
                    let bit = 1u32 << i;
                    let mut on = *mask & bit != 0;
                    if u.checkbox(&mut on, n.as_str()).changed() {
                        if on {
                            *mask |= bit;
                        } else {
                            *mask &= !bit;
                        }
                        changed = true;
                    }
                }
                widgets::hint(
                    u,
                    "Name layers in the project's simulation settings (collision_layers).",
                );
            });
    });
    changed
}

/// The collider's rows. `scale` is the entity's world scale when it is
/// scaled: the sizes are in its own units, so World rows next to them edit
/// the size in metres (what the physics builds), the way a level designer
/// thinks about a plate scaled 0.1 tall.
fn collider_ui(
    u: &mut Ui,
    id: EntityId,
    col: &mut Collider,
    layer_names: &[String],
    scale: Option<Vec3>,
) -> bool {
    let mut c = false;
    let defaults = Collider::default();
    let names = ["Box", "Sphere", "Capsule", "Cylinder"];
    let kind = match col.shape {
        ColliderShape::Box { .. } => 0,
        ColliderShape::Sphere { .. } => 1,
        ColliderShape::Capsule { .. } => 2,
        ColliderShape::Cylinder { .. } => 3,
        #[allow(unreachable_patterns)]
        _ => usize::MAX,
    };
    if kind == usize::MAX {
        widgets::hint(u, "This collider shape is edited in its JSON form below.");
        return false;
    }
    let mut new_kind = kind;
    if widgets::combo_row(u, "Shape", ("shape", id.0), &mut new_kind, &names) && new_kind != kind {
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
            let mut size = *half_extents * 2.0;
            if widgets::vec3_row(u, "Size", &mut size, 0.01) {
                *half_extents = size.max(Vec3::splat(1e-4)) * 0.5;
                c = true;
            }
        }
        ColliderShape::Sphere { radius } => {
            c |= widgets::f32_row(u, "Radius", radius, 0.01, 1e-4..=1e4)
        }
        ColliderShape::Capsule {
            half_height,
            radius,
        }
        | ColliderShape::Cylinder {
            half_height,
            radius,
        } => {
            let mut h = *half_height * 2.0;
            if widgets::f32_row(u, "Height", &mut h, 0.01, 0.0..=2e4) {
                *half_height = h * 0.5;
                c = true;
            }
            c |= widgets::f32_row(u, "Radius", radius, 0.01, 1e-4..=1e4);
        }
        #[allow(unreachable_patterns)]
        _ => {}
    }
    if let Some(scale) = scale {
        c |= collider_world_rows(u, col, scale);
    }
    c |= widgets::vec3_row(u, "Center offset", &mut col.offset, 0.01);
    let mut e = {
        let (x, y, z) = col.rotation.to_euler(EulerRot::YXZ);
        Vec3::new(y.to_degrees(), x.to_degrees(), z.to_degrees())
    };
    clean_vec(&mut e);
    let before = e;
    if widgets::vec3_row(u, "Rotation", &mut e, 0.5) && e != before {
        col.rotation = Quat::from_euler(
            EulerRot::YXZ,
            e.y.to_radians(),
            e.x.to_radians(),
            e.z.to_radians(),
        )
        .normalize();
        c = true;
    }
    c |= row_with_tip(
        u,
        "Is trigger",
        Some("Triggers (sensors) report overlaps (on_collision) but don't block movement."),
        |u| widgets::checkbox(u, &mut col.is_sensor).changed(),
    );
    egui::CollapsingHeader::new(
        RichText::new(format!("{}  Surface", icons::SLIDERS)).color(PALETTE.text_dim),
    )
    .id_salt(("surface", id.0))
    .show(u, |u| {
        c |= row_with_tip(u, "Friction", Some("0 = ice, 1 = rubber."), |u| {
            widgets::drag_f32(u, &mut col.friction, 0.01, 0.0..=10.0).changed()
        });
        if simple_mode::show_advanced(u, col.friction_combine == defaults.friction_combine) {
            let rules = CombineRule::ALL;
            let rnames: Vec<String> = rules.iter().map(|r| format!("{r:?}")).collect();
            let rrefs: Vec<&str> = rnames.iter().map(String::as_str).collect();
            let mut idx = rules
                .iter()
                .position(|r| *r == col.friction_combine)
                .unwrap_or(0);
            if widgets::combo_row(u, "Friction combine", ("fc", id.0), &mut idx, &rrefs) {
                col.friction_combine = rules[idx];
                c = true;
            }
        }
        c |= row_with_tip(
            u,
            "Bounciness",
            Some("Restitution: 0 = no bounce, 1 = perfectly elastic."),
            |u| widgets::drag_f32(u, &mut col.restitution, 0.01, 0.0..=1.0).changed(),
        );
        c |= row_with_tip(
            u,
            "Density",
            Some("Mass per cubic metre; with the size, determines the body's mass."),
            |u| widgets::drag_f32(u, &mut col.density, 0.01, 0.0..=1e5).changed(),
        );
        if simple_mode::show_advanced(u, col.contact_force_threshold == defaults.contact_force_threshold) {
            c |= row_with_tip(u, "Contact threshold", Some("on_contact fires when the contact force rises above this (N). 0 reports every new impact."), |u| {
                widgets::drag_f32(u, &mut col.contact_force_threshold, 0.1, 0.0..=1e9).changed()
            });
        }
    });
    if simple_mode::show_advanced(
        u,
        col.layers == defaults.layers && col.mask == defaults.mask,
    ) {
        egui::CollapsingHeader::new(RichText::new(format!("{}  Layers", icons::STACK)).color(PALETTE.text_dim))
            .id_salt(("collision_layers", id.0))
            .show(u, |u| {
                c |= layer_mask_row(u, "Belongs to", "Layers this collider is on.", (id.0, "layers"), &mut col.layers, layer_names);
                c |= layer_mask_row(u, "Collides with", "Layers this collider touches. Two colliders interact only if each one's layers are in the other's mask.", (id.0, "mask"), &mut col.mask, layer_names);
            });
    }
    c
}

/// The World rows of a collider on an entity scaled `scale`: its sizes in
/// metres, editable (converted back to the entity's units), and what the
/// rows above are in.
fn collider_world_rows(u: &mut Ui, col: &mut Collider, scale: Vec3) -> bool {
    use super::trigger_note::scaled_collider;
    let mut world = scaled_collider(col.shape, scale, true);
    let mut c = false;
    match &mut world {
        ColliderShape::Box { half_extents } => {
            let mut size = *half_extents * 2.0;
            if widgets::vec3_row(u, "World size", &mut size, 0.01) {
                *half_extents = size.max(Vec3::splat(1e-4)) * 0.5;
                c = true;
            }
        }
        ColliderShape::Sphere { radius } => {
            c |= widgets::f32_row(u, "World radius", radius, 0.01, 1e-4..=1e5);
        }
        ColliderShape::Capsule {
            half_height,
            radius,
        }
        | ColliderShape::Cylinder {
            half_height,
            radius,
        } => {
            let mut h = *half_height * 2.0;
            if widgets::f32_row(u, "World height", &mut h, 0.01, 0.0..=2e5) {
                *half_height = h * 0.5;
                c = true;
            }
            c |= widgets::f32_row(u, "World radius", radius, 0.01, 1e-4..=1e5);
        }
        #[allow(unreachable_patterns)]
        _ => {}
    }
    if c {
        col.shape = scaled_collider(world, scale, false);
    }
    let g = |v: f32| {
        let s = format!("{v:.3}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    };
    widgets::hint(
        u,
        &format!(
            "The entity is scaled {} × {} × {}: sizes above are in its own units, World ones in metres.",
            g(scale.x),
            g(scale.y),
            g(scale.z)
        ),
    );
    c
}

/// A script value's inspector row (an exported field or a connection
/// argument). `asset` is the field's asset type (`export var enemy:
/// prefab`): a file picker limited to that kind replaces the text box.
/// Payload-free enums are a dropdown of their variants. Returns whether
/// the value changed.
pub(super) fn value_edit(
    u: &mut Ui,
    id: EntityId,
    name: &str,
    ty: &Type,
    asset: Option<&str>,
    value: &mut Value,
    ctx: &mut FieldCtx<'_>,
) -> bool {
    let label = reflect::pretty(name);
    if let (Some(kind), Type::Str, Value::Str(s)) = (asset, ty, &*value) {
        let exts = ember_runtime::bindings::asset_type_extensions(kind).unwrap_or(&[""]);
        let mut path = (!s.is_empty()).then(|| s.to_string());
        let changed = row(u, &label, |u| {
            reflect::asset_field(u, ("afield", id.0, name), &mut path, exts, ctx)
        });
        if changed {
            *value = Value::str(&path.unwrap_or_default());
        }
        return changed;
    }
    // `export var tint: color`: a colour picker and hex field (linear, like
    // the material colours scripts usually feed it into).
    if let (Some(kind), Value::Vec3(v)) = (asset, &mut *value)
        && ember_runtime::bindings::is_value_type(kind)
        && kind == "color"
    {
        let salt = format!("cfield.{}.{name}", id.0);
        return row(u, &label, |u| {
            super::color_field::color3(u, &salt, v, super::color_field::ColorSpace::Linear)
        });
    }
    if let (Type::Enum(en), Value::Enum(cur)) = (ty, &*value)
        && en.is_fieldless()
    {
        let names: Vec<&str> = en.variants().iter().map(|v| v.name()).collect();
        let mut idx = cur.tag() as usize;
        let changed = widgets::combo_row(u, &label, ("enum", id.0, name), &mut idx, &names);
        if changed && let Some(v) = Value::new_enum(en, idx, &[]) {
            *value = v;
            return true;
        }
        return false;
    }
    match (ty, value) {
        (Type::Bool, Value::Bool(b)) => widgets::bool_row(u, &label, b),
        (Type::Int, Value::Int(i)) => row(u, &label, |u| {
            widgets::number(u, egui::DragValue::new(i)).changed()
        }),
        (Type::Float, Value::Float(f)) => {
            let mut x = *f as f32;
            let ch = row(u, &label, |u| {
                widgets::drag_f32(u, &mut x, 0.05, f32::MIN..=f32::MAX).changed()
            });
            if ch {
                *f = widgets::short_f64(x);
            }
            ch
        }
        (Type::Str, Value::Str(s)) => {
            let mut text = s.to_string();
            let changed = row(u, &label, |u| {
                reflect::commit_text(u, &format!("field.{}.{name}", id.0), &mut text)
            });
            if changed {
                *s = text.as_str().into();
            }
            changed
        }
        (Type::Vec2, Value::Vec2(v)) => row(u, &label, |u| {
            widgets::drag_f32(u, &mut v.x, 0.05, f32::MIN..=f32::MAX).changed()
                | widgets::drag_f32(u, &mut v.y, 0.05, f32::MIN..=f32::MAX).changed()
        }),
        (Type::Vec3, Value::Vec3(v)) => widgets::vec3_row(u, &label, v, 0.05),
        (Type::Entity | Type::Script(_), Value::Entity(e)) => {
            let mut sel = (*e != spark::INVALID_ENTITY).then_some(EntityId(*e));
            let ch = row(u, &label, |u| {
                reflect::entity_field(u, ("efield", id.0, name), &mut sel, ctx)
            });
            if ch {
                *e = sel.map_or(spark::INVALID_ENTITY, |s| s.0);
            }
            ch
        }
        (_, v) => {
            row(u, &label, |u| {
                u.label(RichText::new(v.to_string()).color(PALETTE.text_faint));
            });
            false
        }
    }
}

/// Score of component `kind` for the Add Component search `query` (`None`
/// = not offered): an exact title (or internal name) first, then titles
/// starting with the query, words starting with it, titles containing it,
/// fuzzy title matches, and last the description mentioning it, so
/// "Collider" + Enter adds the Collider, never a component whose
/// description happens to mention colliders.
pub fn component_search_score(kind: ComponentKind, query: &str) -> Option<i32> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Some(0);
    }
    let info = component_info(kind);
    let title = info.title.to_lowercase();
    let short = title.len() as i32;
    if title == q {
        return Some(10_000);
    }
    if kind.name() == q.replace(' ', "_") {
        return Some(9_500);
    }
    if title.starts_with(&q) {
        return Some(8_000 - short);
    }
    if title.split_whitespace().any(|w| w.starts_with(&q)) {
        return Some(6_000 - short);
    }
    if title.contains(&q) || kind.name().contains(&q.replace(' ', "_")) {
        return Some(5_000 - short);
    }
    if let Some(s) = commands::fuzzy_score(&q, &info.title) {
        return Some(3_000 + s.min(1_000));
    }
    if info.description.to_lowercase().contains(&q) {
        return Some(1_000 - short);
    }
    None
}

/// The components offered for `query`, best match first (see
/// [`component_search_score`]); ties in title order.
pub fn ranked_components(query: &str) -> Vec<ComponentKind> {
    let mut v: Vec<(i32, String, ComponentKind)> = ComponentKind::ALL
        .iter()
        .filter(|k| !hidden_kind(**k))
        .filter_map(|&k| component_search_score(k, query).map(|s| (s, component_info(k).title, k)))
        .collect();
    v.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    v.into_iter().map(|(_, _, k)| k).collect()
}

fn add_component_button(
    u: &mut Ui,
    rec: &EntityRecord,
    filter: &mut String,
) -> Option<ComponentKind> {
    let mut picked = None;
    u.vertical_centered(|u| {
        let b = egui::Button::new(RichText::new(format!("{}  Add Component", icons::PLUS)))
            .min_size(egui::vec2(u.available_width().min(260.0), 28.0));
        let resp = u.add(b);
        let popup_id = u.make_persistent_id("add_component_popup");
        let highlight_id = popup_id.with("highlight");
        if resp.clicked() {
            filter.clear();
        }
        egui::Popup::from_toggle_button_response(&resp)
            .id(popup_id)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .width(280.0)
            .show(|u| {
                widgets::search_field(u, filter, "Search components").request_focus();
                u.separator();
                let present = rec.kinds();
                // The highlighted entry: the best match until the arrow keys
                // move it; typing starts again from the best match.
                let (last_filter, mut highlight) = u
                    .data(|d| d.get_temp::<(String, usize)>(highlight_id))
                    .unwrap_or_default();
                if last_filter != *filter {
                    highlight = 0;
                }
                let searching = !filter.trim().is_empty();
                // What the user can pick, in list order.
                let order: Vec<(ComponentKind, ComponentInfo)> = if searching {
                    ranked_components(filter)
                        .into_iter()
                        .map(|k| (k, component_info(k)))
                        .collect()
                } else {
                    let mut by_cat: BTreeMap<&str, Vec<(ComponentKind, ComponentInfo)>> =
                        BTreeMap::new();
                    for &k in ComponentKind::ALL {
                        if !hidden_kind(k) {
                            let info = component_info(k);
                            by_cat.entry(info.category).or_default().push((k, info));
                        }
                    }
                    by_cat.into_values().flatten().collect()
                };
                let pickable: Vec<ComponentKind> = order
                    .iter()
                    .map(|(k, _)| *k)
                    .filter(|k| !present.contains(k))
                    .collect();
                let (down, up) = u.input(|i| {
                    (
                        i.key_pressed(egui::Key::ArrowDown),
                        i.key_pressed(egui::Key::ArrowUp),
                    )
                });
                if down {
                    highlight += 1;
                }
                if up {
                    highlight = highlight.saturating_sub(1);
                }
                highlight = highlight.min(pickable.len().saturating_sub(1));
                let current = (searching || down || up || highlight > 0)
                    .then(|| pickable.get(highlight).copied())
                    .flatten();
                egui::ScrollArea::vertical().max_height(320.0).show(u, |u| {
                    if searching && order.is_empty() {
                        u.label(RichText::new("No component matches").color(PALETTE.text_dim));
                    }
                    let mut last_cat = "";
                    for (k, info) in &order {
                        if !searching && info.category != last_cat {
                            u.label(
                                RichText::new(info.category)
                                    .small()
                                    .color(PALETTE.text_faint),
                            );
                            last_cat = info.category;
                        }
                        let has = present.contains(k);
                        let on = current == Some(*k);
                        let mut text = format!("{}  {}", info.icon, info.title);
                        if searching {
                            text = format!("{text}   ·  {}", info.category);
                        }
                        let r = u
                            .add_enabled(!has, egui::Button::new(text).frame(on).selected(on))
                            .on_hover_text(if has {
                                "Already added".to_string()
                            } else {
                                info.description.to_string()
                            });
                        if on && (down || up) {
                            r.scroll_to_me(None);
                        }
                        if r.clicked() {
                            picked = Some(*k);
                            egui::Popup::close_id(u.ctx(), popup_id);
                        }
                    }
                });
                if u.input(|i| i.key_pressed(egui::Key::Enter))
                    && let Some(k) = current.or_else(|| pickable.first().copied())
                {
                    picked = Some(k);
                    egui::Popup::close_id(u.ctx(), popup_id);
                }
                u.data_mut(|d| d.insert_temp(highlight_id, (filter.clone(), highlight)));
            });
    });
    picked
}

fn add_component(
    core: &mut EditorCore,
    ui: &mut UiState,
    id: EntityId,
    others: &[EntityId],
    kind: ComponentKind,
    original: &EntityRecord,
) {
    let targets: Vec<EntityId> = std::iter::once(id).chain(others.iter().copied()).collect();
    let _ = original;
    add_component_to(core, ui, &targets, kind);
}

/// Adds a default `kind` component (with the inspector's smart defaults:
/// fitted collider shapes, a first camera becomes primary) to every target
/// that lacks one, as one undo step. Used by the inspector and the command
/// palette.
pub fn add_component_to(
    core: &mut EditorCore,
    ui: &mut UiState,
    targets: &[EntityId],
    kind: ComponentKind,
) {
    let title = component_info(kind).title;
    // A new collider fits the object's meshes (a model's live on its children).
    let fits: BTreeMap<EntityId, (ColliderShape, Vec3)> = if kind.name() == "collider" {
        targets
            .iter()
            .filter_map(|&t| Some((t, core.fitted_collider_shape(t, None)?)))
            .collect()
    } else {
        BTreeMap::new()
    };
    // A new light is sized for the scene's exposure, as Create sizes it.
    let light_intensity = crate::core::light_defaults::NewLightKind::from_name(kind.name())
        .map(|k| core.new_light_intensity(k, k.default_distance()));
    let r = core.edit(&format!("Add {title}"), |w, _| {
        for &t in targets {
            if w.has_component(t, kind) {
                continue;
            }
            w.add_default_component(t, kind)
                .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))?;
            // Smart defaults.
            if let Some((shape, offset)) = fits.get(&t)
                && let Some(mut c) = w.get_mut::<Collider>(t)
            {
                c.shape = *shape;
                c.offset = *offset;
            }
            if kind.name() == "camera"
                && !w.ecs().query::<&Camera>().iter().any(|c| c.primary)
                && let Some(mut c) = w.get_mut::<Camera>(t)
            {
                c.primary = true;
            }
            // An emitter that reads on the default scene (the data default is the plain
            // starting point saved scenes rely on; see `ParticleEmitter::starter`).
            if kind.name() == "particle_emitter" {
                let _ = w.insert(t, ember_runtime::core::ParticleEmitter::starter());
            }
            // New lights as the Create menu makes them: shadows on, an
            // intensity that suits the scene's exposure.
            if kind.name() == "point_light" {
                let _ = w.insert(t, commands::new_point_light());
            }
            if kind.name() == "area_light"
                && let Some(light) = commands::area_light_preset("Area Light")
            {
                let _ = w.insert(t, light);
            }
            if let Some(intensity) = light_intensity {
                use ember_runtime::core::lighting::AreaLight;
                use ember_runtime::core::{DirectionalLight, PointLight, SpotLight};
                // Only the light just added: the entity may hold others.
                match kind.name() {
                    "point_light" => {
                        if let Some(mut l) = w.get_mut::<PointLight>(t) {
                            l.intensity = intensity;
                        }
                    }
                    "spot_light" => {
                        if let Some(mut l) = w.get_mut::<SpotLight>(t) {
                            l.intensity = intensity;
                        }
                    }
                    "directional_light" => {
                        if let Some(mut l) = w.get_mut::<DirectionalLight>(t) {
                            l.intensity = intensity;
                        }
                    }
                    "area_light" => {
                        if let Some(mut l) = w.get_mut::<AreaLight>(t) {
                            l.intensity = intensity;
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    });
    ui.report(r, |_| format!("Added {title}"));
}

fn end_if_idle(u: &Ui, core: &mut EditorCore, ui: &mut UiState) {
    let idle =
        u.ctx().input(|i| !i.pointer.any_down()) && u.ctx().memory(|m| m.focused().is_none());
    if ui.inspector.editing && idle {
        core.end_edit();
        ui.inspector.editing = false;
    }
}

/// Display name of a distance falloff model in the audio source inspector.
fn rolloff_label(model: ember_runtime::core::AudioRolloff) -> &'static str {
    use ember_runtime::core::AudioRolloff as R;
    match model {
        R::LinearDb => "Smooth (dB, default)",
        R::Linear => "Linear",
        R::Inverse => "Inverse (natural)",
        R::Exponential => "Exponential",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_previews_play_loop_and_stop() {
        // Plays forward at the speed.
        assert_eq!(advance_preview(0.5, 0.1, 2.0, 2.0, false), (0.7, true));
        // Without loop it stops at the end, with loop it wraps.
        assert_eq!(advance_preview(1.95, 0.1, 1.0, 2.0, false), (2.0, false));
        let (t, playing) = advance_preview(1.95, 0.1, 1.0, 2.0, true);
        assert!(playing && (t - 0.05).abs() < 1e-5, "{t}");
        // Backwards: wraps to the end with loop, stops at the start without.
        let (t, _) = advance_preview(0.05, 0.1, -1.0, 2.0, true);
        assert!((t - 1.95).abs() < 1e-5, "{t}");
        assert_eq!(advance_preview(0.05, 0.1, -1.0, 2.0, false), (0.0, false));
        // Empty clips and bad numbers never play or produce NaN.
        assert_eq!(advance_preview(0.0, 0.1, 1.0, 0.0, true), (0.0, false));
        let (t, _) = advance_preview(f32::NAN, f32::INFINITY, 1.0, 2.0, true);
        assert!(t.is_finite());
    }

    #[test]
    fn an_added_particle_emitter_starts_visible_not_from_the_data_default() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        let id = core.edit("Spawn", |w, _| Ok(w.spawn_named("Fx"))).unwrap();
        let kind = ComponentKind::from_name("particle_emitter").unwrap();
        add_component_to(&mut core, &mut ui, &[id], kind);
        let e = core
            .world
            .get::<ember_runtime::core::ParticleEmitter>(id)
            .map(|e| (*e).clone());
        assert_eq!(e, Some(ember_runtime::core::ParticleEmitter::starter()));
    }

    #[test]
    fn added_lights_cast_shadows_and_area_lights_are_visible() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        let id = core
            .edit("Spawn", |w, _| Ok(w.spawn_named("Lamp")))
            .unwrap();
        for name in ["point_light", "area_light"] {
            add_component_to(
                &mut core,
                &mut ui,
                &[id],
                ComponentKind::from_name(name).unwrap(),
            );
        }
        assert!(
            core.world
                .get::<ember_runtime::core::PointLight>(id)
                .unwrap()
                .cast_shadows
        );
        let area = *core
            .world
            .get::<ember_runtime::core::lighting::AreaLight>(id)
            .unwrap();
        assert!(area.cast_shadows);
        use crate::core::light_defaults::NewLightKind;
        assert_eq!(
            area.intensity,
            core.new_light_intensity(NewLightKind::Area, 2.5)
        );
        // The point light added first kept its own intensity.
        assert_eq!(
            core.world
                .get::<ember_runtime::core::PointLight>(id)
                .unwrap()
                .intensity,
            core.new_light_intensity(NewLightKind::Point, 2.0)
        );
        // In a darker scene (exposure +6 EV) a new light is 64 times dimmer,
        // so it does not blow the frame out.
        core.settings.environment.exposure_ev = 6.0;
        let lamp = core
            .edit("Spawn", |w, _| Ok(w.spawn_named("Night lamp")))
            .unwrap();
        add_component_to(
            &mut core,
            &mut ui,
            &[lamp],
            ComponentKind::from_name("spot_light").unwrap(),
        );
        let spot = core
            .world
            .get::<ember_runtime::core::SpotLight>(lamp)
            .unwrap()
            .intensity;
        let day = crate::core::light_defaults::new_light_intensity(NewLightKind::Spot, 0.0, 3.0);
        let ratio = day / spot;
        assert!((40.0..=100.0).contains(&ratio), "{ratio}");
    }

    #[test]
    fn tag_edits_apply_to_the_whole_selection() {
        let v = |x: &[&str]| x.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // Adding "coin" on the primary adds it to another entity, keeping its own tags.
        assert_eq!(
            merge_tag_edit(&v(&["gold"]), &v(&[]), &v(&["coin"])),
            v(&["gold", "coin"])
        );
        // No duplicates.
        assert_eq!(
            merge_tag_edit(&v(&["coin"]), &v(&[]), &v(&["coin"])),
            v(&["coin"])
        );
        // Removing a tag removes it everywhere, other tags stay.
        assert_eq!(
            merge_tag_edit(&v(&["coin", "gold"]), &v(&["coin"]), &v(&[])),
            v(&["gold"])
        );
    }

    #[test]
    fn header_owned_components_are_not_listed_as_cards() {
        // The header edits these (name, tags, active flag) or the prefab bar
        // shows them; a second, generic card would be confusing.
        for name in [
            "name",
            "tags",
            "parent",
            "sibling_order",
            "prefab_instance",
            "inactive",
        ] {
            let kind = ComponentKind::from_name(name).unwrap();
            assert!(hidden_kind(kind), "{name}");
        }
        assert!(!hidden_kind(ComponentKind::from_name("transform").unwrap()));
        assert!(!hidden_kind(
            ComponentKind::from_name("persistent").unwrap()
        ));
    }

    #[test]
    fn every_rolloff_model_has_a_distinct_label() {
        let labels = ember_runtime::core::AudioRolloff::ALL.map(rolloff_label);
        for (i, a) in labels.iter().enumerate() {
            assert!(
                labels[i + 1..].iter().all(|b| b != a),
                "duplicate label {a}"
            );
        }
        // The default model is listed first so a new source shows it selected.
        assert_eq!(
            ember_runtime::core::AudioRolloff::ALL[0],
            ember_runtime::core::AudioRolloff::default()
        );
    }

    #[test]
    fn every_kind_has_a_title_and_category() {
        for &k in ComponentKind::ALL {
            let i = component_info(k);
            assert!(!i.title.is_empty());
            assert!(!i.category.is_empty());
            assert!(!i.title.contains('_'), "{} should be prettified", i.title);
        }
    }

    #[test]
    fn multi_edit_transforms_are_relative() {
        let before = Transform::from_translation(Vec3::new(1.0, 0.0, 0.0));
        let mut after = before;
        after.translation.x = 3.0;
        after.scale = Vec3::new(2.0, 1.0, 1.0);
        let other = Transform {
            translation: Vec3::new(10.0, 5.0, 0.0),
            scale: Vec3::new(3.0, 1.0, 1.0),
            ..Transform::IDENTITY
        };
        let n = relative_transform(&before, &after, &other);
        assert_eq!(n.translation, Vec3::new(12.0, 5.0, 0.0));
        assert_eq!(n.scale, Vec3::new(6.0, 1.0, 1.0));
        let mut rotated = before;
        rotated.set_euler_degrees(Vec3::new(0.0, 30.0, 0.0));
        let r = relative_transform(&before, &rotated, &other);
        assert!((r.euler_degrees().y - 30.0).abs() < 1e-3);
    }

    #[test]
    fn mixed_rows_detect_differences() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let a = core
            .create_entity("A", None, Some(Transform::from_translation(Vec3::X)))
            .unwrap();
        let b = core
            .create_entity("B", None, Some(Transform::from_translation(Vec3::Y)))
            .unwrap();
        core.selection.set_many([b, a]);
        let t = *core.world.get::<Transform>(a).unwrap();
        // X and Y of the position differ, Z does not.
        assert_eq!(mixed_transform_rows(&core, a, &t), [0b011, 0, 0]);
        core.selection.set(Some(a));
        assert_eq!(mixed_transform_rows(&core, a, &t), [0, 0, 0]);
    }

    #[test]
    fn negative_zero_is_cleaned() {
        let mut v = Vec3::new(-0.0, 1.0, -0.0);
        clean_vec(&mut v);
        assert!(v.x.is_sign_positive() && v.z.is_sign_positive());
    }

    #[test]
    fn fit_to_mesh_keeps_a_model_collider_kind_and_gives_primitives_their_own() {
        let mut w = World::new();
        let ball = w.spawn_named("s");
        w.insert(
            ball,
            MeshRenderer::primitive(Primitive::Sphere, ember_runtime::core::Material::default()),
        )
        .unwrap();
        let capsule = Collider {
            shape: ColliderShape::Capsule {
                half_height: 0.5,
                radius: 0.3,
            },
            ..Collider::default()
        };
        assert_eq!(fit_kind(&w, ball, Some(&capsule)), None);
        let model = w.spawn_named("model");
        let part = w.spawn_named("part");
        w.insert(part, ember_runtime::core::Parent(model)).unwrap();
        assert!(!has_mesh(&w, model));
        w.insert(
            part,
            MeshRenderer::primitive(Primitive::Cube, ember_runtime::core::Material::default()),
        )
        .unwrap();
        assert!(has_mesh(&w, model));
        assert_eq!(
            fit_kind(&w, model, Some(&capsule)),
            Some(crate::core::FitShape::Capsule)
        );
        assert_eq!(fit_kind(&w, model, None), None);
    }

    #[test]
    fn adding_collider_fits_mesh_and_applies_to_selection() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        commands::create_preset(&mut core, &mut ui, "Sphere", None);
        let a = core.selection.primary().unwrap();
        commands::create_preset(&mut core, &mut ui, "Cube", None);
        let b = core.selection.primary().unwrap();
        let rec = core.world.record(a).unwrap();
        let kind = ComponentKind::from_name("collider").unwrap();
        add_component(&mut core, &mut ui, a, &[b], kind, &rec);
        assert!(matches!(
            core.world.get::<Collider>(a).unwrap().shape,
            ColliderShape::Sphere { .. }
        ));
        assert!(matches!(
            core.world.get::<Collider>(b).unwrap().shape,
            ColliderShape::Box { .. }
        ));
        // One undo step removes both.
        core.undo().unwrap();
        assert!(!core.world.has::<Collider>(a) && !core.world.has::<Collider>(b));
        // A model (meshes on its children) gets a box around them, not the 1 m default.
        let model = core
            .edit("Spawn", |w, _| {
                let root = w.spawn_named("gem");
                w.insert(root, Transform::default()).unwrap();
                let part = w.spawn_named("mesh");
                w.insert(part, ember_runtime::core::Parent(root)).unwrap();
                w.insert(
                    part,
                    Transform {
                        translation: Vec3::new(0.0, 0.25, 0.0),
                        scale: Vec3::new(0.3, 0.5, 0.3),
                        ..Transform::default()
                    },
                )
                .unwrap();
                w.insert(
                    part,
                    MeshRenderer::primitive(
                        Primitive::Cube,
                        ember_runtime::core::Material::default(),
                    ),
                )
                .unwrap();
                Ok(root)
            })
            .unwrap();
        add_component_to(&mut core, &mut ui, &[model], kind);
        let c = *core.world.get::<Collider>(model).unwrap();
        match c.shape {
            ColliderShape::Box { half_extents } => {
                assert!(half_extents.abs_diff_eq(Vec3::new(0.15, 0.25, 0.15), 1e-4))
            }
            other => panic!("{other:?}"),
        }
        assert!(c.offset.abs_diff_eq(Vec3::new(0.0, 0.25, 0.0), 1e-4));
    }
}
