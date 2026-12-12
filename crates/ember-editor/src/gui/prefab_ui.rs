//! Linked prefabs in the GUI: the inspector's prefab bar (which prefab an
//! entity comes from, its overrides, apply/revert/unpack), the per-component
//! override strips, hierarchy colouring and the prefab edit-mode banner.
//!
//! All operations go through [`EditorCore`] (one undo step each, prefab files
//! included), so the GUI never edits prefab files itself. Listing overrides
//! diffs the instance against its prefab, so the result is cached for a
//! fraction of a second instead of being recomputed every frame.

use egui::{Color32, RichText, Ui};
use ember_runtime::core::prefab::{OverrideInfo, OverrideKind, PrefabMembership};
use ember_runtime::core::{ComponentKind, EntityId};

use super::commands;
use super::icons;
use super::state::{Dialog, PendingAction, UiState};
use super::theme::PALETTE;
use super::widgets;
use crate::core::EditorCore;

/// How long (seconds) a listed set of overrides is reused.
const OVERRIDE_CACHE_SECONDS: f64 = 0.3;

/// Most instances whose overrides are cached at once (a selection of
/// more still works, recomputing the rest).
const MAX_CACHED_INSTANCES: usize = 64;

/// Cached overrides of the selected instances.
#[derive(Debug, Default)]
pub struct PrefabUi {
    cache: std::collections::BTreeMap<EntityId, OverrideCache>,
}

#[derive(Debug)]
struct OverrideCache {
    time: f64,
    overrides: Vec<OverrideInfo>,
}

impl PrefabUi {
    /// Forgets the cached overrides (after an operation changed them).
    pub fn invalidate(&mut self) {
        self.cache.clear();
    }
}

/// A prefab operation requested by a widget, performed after drawing.
#[derive(Clone, Debug, PartialEq)]
pub enum PrefabAction {
    /// Open the prefab for editing.
    Open(String),
    /// Show the prefab file in the Assets panel.
    Reveal(String),
    /// Select the instance root.
    SelectRoot(EntityId),
    /// Apply overrides to the prefab (`key`/`component`/`field` narrow
    /// the set).
    Apply {
        /// An entity of the instance.
        id: EntityId,
        /// Prefab entity key.
        key: Option<String>,
        /// Component.
        component: Option<ComponentKind>,
        /// One overridden field of the component (an override path).
        field: Option<String>,
    },
    /// Revert overrides (same selection as `Apply`).
    Revert {
        /// An entity of the instance.
        id: EntityId,
        /// Prefab entity key.
        key: Option<String>,
        /// Component.
        component: Option<ComponentKind>,
        /// One overridden field of the component (an override path).
        field: Option<String>,
    },
    /// Apply every visible override (see
    /// [`crate::core::visible_overrides`]) of these instances (an entity of
    /// each), as one undo step.
    ApplyAll(Vec<EntityId>),
    /// Revert every visible override of these instances, as one undo step.
    RevertAll(Vec<EntityId>),
    /// Save the instance (its root) as a variant of its prefab.
    CreateVariant(EntityId),
    /// Lock (`locked`) or unlock the instance's children (Godot's
    /// Editable Children off/on).
    LockChildren {
        /// The instance root.
        root: EntityId,
        /// Lock them.
        locked: bool,
    },
    /// Break the link (`completely`: nested prefabs too).
    Unpack {
        /// The instance root.
        id: EntityId,
        /// Also unpack nested instances.
        completely: bool,
    },
}

/// The instance `id` belongs to, if any.
pub fn membership(core: &EditorCore, id: EntityId) -> Option<PrefabMembership> {
    core.prefab_info(id)
}

/// The overrides of the instance rooted at `root` (cached briefly).
pub fn overrides(
    core: &mut EditorCore,
    ui: &mut UiState,
    root: EntityId,
    now: f64,
) -> Vec<OverrideInfo> {
    if core.is_playing() {
        return Vec::new();
    }
    if let Some(c) = ui.prefab.cache.get(&root)
        && now - c.time < OVERRIDE_CACHE_SECONDS
        && now >= c.time
    {
        return c.overrides.clone();
    }
    let list = core.prefab_visible_overrides(root).unwrap_or_default();
    if ui.prefab.cache.len() >= MAX_CACHED_INSTANCES {
        ui.prefab.cache.clear();
    }
    ui.prefab.cache.insert(
        root,
        OverrideCache {
            time: now,
            overrides: list.clone(),
        },
    );
    list
}

/// File name of a prefab path, for compact labels.
pub fn short_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// A one-line description of an override in the words of the inspector,
/// e.g. `Script › Open Height, Speed` or `Transform › Scale`.
pub fn describe(o: &OverrideInfo) -> String {
    let what = o
        .component
        .as_deref()
        .map(component_title)
        .unwrap_or_default();
    match &o.kind {
        OverrideKind::Modified { fields } => {
            let component = o.component.as_deref().unwrap_or("");
            let fields: Vec<String> = fields.iter().map(|f| field_name(component, f)).collect();
            format!("{what} › {}", fields.join(", "))
        }
        OverrideKind::Added => format!("{what} added"),
        OverrideKind::Removed => format!("{what} removed"),
        OverrideKind::EntityRemoved => format!("{} deleted", entity_label(o)),
        OverrideKind::EntityAdded => format!("{} added", entity_label(o)),
    }
}

/// The prefab entity an override is about, by its prefab name path
/// (`Gate/Panel`), never a bare key.
fn entity_label(o: &OverrideInfo) -> String {
    if o.label.is_empty() {
        "Entity".to_string()
    } else {
        o.label.clone()
    }
}

/// The inspector's name of an override field path of `component`:
/// `fields/open_height` of a script → "Open Height", `translation` →
/// "Position", `material/base_color` → "Material › Base Color". Array
/// indices and enum variant tags are left out.
pub fn field_name(component: &str, path: &str) -> String {
    let parts: Vec<String> = path
        .split('/')
        .enumerate()
        .filter(|(i, seg)| {
            !seg.is_empty()
                && seg.parse::<usize>().is_err()
                && !seg.chars().next().is_some_and(char::is_uppercase)
                // A script's exported fields live in its `fields` map.
                && !(*i == 0 && component == "script" && *seg == "fields")
        })
        .map(|(_, seg)| match seg {
            "translation" => "Position".to_string(),
            other => component_title(other),
        })
        .collect();
    if parts.is_empty() {
        "Value".to_string()
    } else {
        parts.join(" › ")
    }
}

/// The overridden fields of `kind` on entity `id` with the label of their
/// inspector row (lower-case, for matching: see [`widgets::OverrideRows`])
/// and their override path.
pub fn overridden_rows(
    id: EntityId,
    kind: ComponentKind,
    list: &[OverrideInfo],
) -> Vec<(String, String)> {
    list.iter()
        .filter(|o| o.entity == Some(id) && o.component.as_deref() == Some(kind.name()))
        .flat_map(|o| match &o.kind {
            OverrideKind::Modified { fields } => fields.clone(),
            _ => Vec::new(),
        })
        .filter(|f| !f.is_empty())
        .map(|f| (row_label(kind.name(), &f), f))
        .collect()
}

/// The inspector row label (lower case) that edits the field at `path` of a
/// `component`: the last named part of the path (a script field, `Range`), or
/// the hand-made inspector's own wording where it differs from the field name
/// (`linear_damping` is edited as "Drag"). Used to mark overridden and mixed rows.
pub fn row_label(component: &str, path: &str) -> String {
    let key = path
        .split('/')
        .rev()
        .find(|seg| {
            !seg.is_empty()
                && seg.parse::<usize>().is_err()
                && !seg.chars().next().is_some_and(char::is_uppercase)
        })
        .unwrap_or("");
    let alias = match (component, key) {
        ("camera", "fov_y_degrees") => Some("Field of view"),
        ("camera", "near") => Some("Near clip"),
        ("camera", "far") => Some("Far clip"),
        ("rigid_body", "body_type") => Some("Type"),
        ("rigid_body", "additional_mass") => Some("Extra mass"),
        ("rigid_body", "linear_damping") => Some("Drag"),
        ("rigid_body", "angular_damping") => Some("Spin drag"),
        ("rigid_body", "lock_rotations") => Some("Stay upright"),
        ("rigid_body", "ccd") => Some("Fast-moving"),
        ("rigid_body", "can_sleep") => Some("Sleep when resting"),
        ("rigid_body", "lock_translation") => Some("Freeze position"),
        ("rigid_body", "lock_rotation") => Some("Freeze rotation"),
        ("collider", "half_extents") => Some("Size"),
        ("collider", "half_height") => Some("Height"),
        ("collider", "offset") => Some("Center offset"),
        ("collider", "is_sensor") => Some("Is trigger"),
        ("collider", "restitution") => Some("Bounciness"),
        ("collider", "contact_force_threshold") => Some("Contact threshold"),
        ("collider", "layers") => Some("Belongs to"),
        ("collider", "mask") => Some("Collides with"),
        ("audio_source", "spatial") => Some("Spatial (3D)"),
        ("audio_source", "rolloff") => Some("Falloff"),
        ("audio_source", "rolloff_factor") => Some("Falloff factor"),
        ("audio_source", "cone_inner_angle") => Some("Cone inner"),
        ("audio_source", "cone_outer_angle") => Some("Cone outer"),
        ("audio_source", "cone_outer_volume") => Some("Outer volume"),
        ("animator", "unscaled_time") => Some("Ignore pause"),
        ("animator", "root_motion_yaw") => Some("Turn with root"),
        ("animator", "root_motion_manual") => Some("Script applies"),
        ("script", "disabled") => Some("Enabled"),
        ("script", "path") => Some("Script"),
        (_, "looping") => Some("Loop"),
        (_, "translation") => Some("Position"),
        _ => None,
    };
    match alias {
        Some(a) => a.to_lowercase(),
        None => {
            let name = field_name(component, path);
            name.rsplit(" › ").next().unwrap_or(&name).to_lowercase()
        }
    }
}

/// Human title of a component name (`rigid_body` → `Rigid Body`).
fn component_title(name: &str) -> String {
    name.split('_')
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_uppercase().chain(c).collect::<String>(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The prefab bar in the inspector header. Returns the requested actions.
///
/// `instances` are the roots of every selected prefab instance (`m.root`
/// first): with several, the bar says how many have overrides, lists them
/// per instance, and Apply all / Revert all cover all of them.
pub fn inspector_bar(
    u: &mut Ui,
    core: &mut EditorCore,
    ui: &mut UiState,
    id: EntityId,
    m: &PrefabMembership,
    instances: &[EntityId],
) -> Vec<PrefabAction> {
    let mut actions = Vec::new();
    let now = u.input(|i| i.time);
    let list = overrides(core, ui, m.root, now);
    let many: Vec<(EntityId, Vec<OverrideInfo>)> = if instances.len() > 1 {
        instances
            .iter()
            .map(|&r| (r, overrides(core, ui, r, now)))
            .collect()
    } else {
        Vec::new()
    };
    let playing = core.is_playing();
    egui::Frame::new()
        .fill(PALETTE.prefab.gamma_multiply(0.14))
        .stroke(egui::Stroke::new(1.0, PALETTE.prefab.gamma_multiply(0.45)))
        .corner_radius(4)
        .inner_margin(egui::Margin::symmetric(6, 4))
        .show(u, |u| {
            u.horizontal(|u| {
                u.label(RichText::new(icons::PACKAGE).color(PALETTE.prefab));
                // The file name gives way (shortened with "…") to the menu
                // button, so a narrow inspector never scrolls sideways.
                let room = (u.available_width() - 28.0).max(40.0);
                let link = u
                    .scope(|u| {
                        u.set_max_width(room);
                        u.add(
                            egui::Label::new(
                                RichText::new(short_name(&m.path))
                                    .color(PALETTE.prefab)
                                    .strong(),
                            )
                            .truncate()
                            .sense(egui::Sense::click()),
                        )
                    })
                    .inner
                    .on_hover_text(format!(
                        "{}\nLinked prefab instance: changes to the prefab update this entity, and your edits here are kept as overrides. Click to show the file.",
                        m.path
                    ));
                if link.clicked() {
                    actions.push(PrefabAction::Reveal(m.path.clone()));
                }
                u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
                    if playing {
                        return;
                    }
                u.menu_button(icons::DOTS_THREE, |mm| {
                        if mm.button(format!("{}  Show prefab file", icons::FOLDER_OPEN)).clicked() {
                            actions.push(PrefabAction::Reveal(m.path.clone()));
                            mm.close();
                        }
                        if !m.is_root && mm.button(format!("{}  Select instance root", icons::ARROW_U_UP_LEFT)).clicked() {
                            actions.push(PrefabAction::SelectRoot(m.root));
                            mm.close();
                        }
                        let mut editable = !super::hierarchy::children_locked(core.active_world(), m.root);
                        if mm.checkbox(&mut editable, "Editable Children")
                            .on_hover_text("On: the instance's parts are listed and can be selected and changed (changes are overrides). Off: it is edited as one piece, so its parts cannot be changed or deleted by accident")
                            .clicked()
                        {
                            actions.push(PrefabAction::LockChildren { root: m.root, locked: !editable });
                            mm.close();
                        }
                        mm.separator();
                        if mm.button(format!("{}  Unpack", icons::LINK_BREAK))
                            .on_hover_text("Turn the instance into ordinary entities (nested prefabs stay linked)")
                            .clicked()
                        {
                            actions.push(PrefabAction::Unpack { id: m.root, completely: false });
                            mm.close();
                        }
                        if mm.button(format!("{}  Unpack completely", icons::LINK_BREAK))
                            .on_hover_text("Also unpack every prefab nested in it")
                            .clicked()
                        {
                            actions.push(PrefabAction::Unpack { id: m.root, completely: true });
                            mm.close();
                        }
                    });
                });
            });
            if playing {
                widgets::hint(u, "Prefab overrides are edited outside play mode.");
                return;
            }
            u.horizontal_wrapped(|u| {
                if !m.is_root {
                    let root_name = core.active_world().name(m.root);
                    if u
                        .button(format!("{}  {root_name}", icons::ARROW_U_UP_LEFT))
                        .on_hover_text(format!(
                            "Part of the instance {root_name}: click to select its root"
                        ))
                        .clicked()
                    {
                        actions.push(PrefabAction::SelectRoot(m.root));
                    }
                }
                // A missing prefab cannot be opened (see the banner above).
                let usable = core.prefab_problem(m.root).is_none();
                if u.add_enabled(usable, egui::Button::new(format!("{}  Open", icons::PENCIL_SIMPLE)))
                    .on_hover_text("Edit the prefab itself; saving updates every instance")
                    .on_disabled_hover_text("The prefab file cannot be loaded; relink or unpack the instance")
                    .clicked()
                {
                    actions.push(PrefabAction::Open(m.path.clone()));
                }
                let (has, targets, apply_tip, revert_tip) = if many.is_empty() {
                    let label = match list.len() {
                        0 => "No overrides".to_string(),
                        1 => "1 override".to_string(),
                        n => format!("{n} overrides"),
                    };
                    let resp = u
                        .add_enabled(!list.is_empty(), egui::Button::new(format!("{label}  {}", icons::CARET_DOWN)))
                        .on_hover_text("Changes this instance makes to the prefab");
                    egui::Popup::from_toggle_button_response(&resp)
                        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                        .show(|u| {
                            u.set_min_width(300.0);
                            overrides_list(u, core, id, &list, &mut actions);
                        });
                    (
                        !list.is_empty(),
                        vec![id],
                        "Write every override into the prefab (updates all instances)",
                        "Discard every override of this instance",
                    )
                } else {
                    let label = many_label(&many);
                    let with = many.iter().filter(|(_, l)| !l.is_empty()).count();
                    let resp = u
                        .add_enabled(with > 0, egui::Button::new(format!("{label}  {}", icons::CARET_DOWN)))
                        .on_hover_text("The selected prefab instances and the changes each makes to its prefab");
                    egui::Popup::from_toggle_button_response(&resp)
                        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                        .show(|u| {
                            u.set_min_width(300.0);
                            instances_list(u, core, &many, &mut actions);
                        });
                    (
                        with > 0,
                        many.iter().map(|(r, _)| *r).collect(),
                        "Write the overrides of every selected instance into their prefabs (one undo step)",
                        "Discard the overrides of every selected instance (one undo step)",
                    )
                };
                if u.add_enabled(has, egui::Button::new("Apply all"))
                    .on_hover_text(apply_tip)
                    .clicked()
                {
                    actions.push(PrefabAction::ApplyAll(targets.clone()));
                }
                if u.add_enabled(has, egui::Button::new("Revert all"))
                    .on_hover_text(revert_tip)
                    .clicked()
                {
                    actions.push(PrefabAction::RevertAll(targets));
                }
                if many.is_empty() && u.add_enabled(usable, egui::Button::new(format!("{}  Variant…", icons::PACKAGE)))
                    .on_hover_text("Save this instance as a prefab variant: a new prefab that inherits from this one. The instance's overrides become the variant's own, and later edits of this prefab still reach it")
                    .on_disabled_hover_text("The prefab file cannot be loaded; relink or unpack the instance")
                    .clicked()
                {
                    actions.push(PrefabAction::CreateVariant(m.root));
                }
            });
        });
    actions
}

/// The override button's label for several selected instances: "2
/// instances · 1 with overrides".
pub fn many_label(many: &[(EntityId, Vec<OverrideInfo>)]) -> String {
    let with = many.iter().filter(|(_, l)| !l.is_empty()).count();
    let n = many.len();
    match with {
        0 => format!("{n} instances · no overrides"),
        w if w == n => format!("{n} instances · all with overrides"),
        w => format!("{n} instances · {w} with overrides"),
    }
}

/// The popup of several selected instances: each with its override count,
/// a button selecting it and its own Apply all / Revert all.
fn instances_list(
    u: &mut Ui,
    core: &EditorCore,
    many: &[(EntityId, Vec<OverrideInfo>)],
    actions: &mut Vec<PrefabAction>,
) {
    egui::ScrollArea::vertical().max_height(320.0).show(u, |u| {
        for (root, list) in many {
            let world = core.active_world();
            let name = world.name(*root);
            let path = core.prefab_info(*root).map(|m| m.path).unwrap_or_default();
            u.horizontal(|u| {
                if u.add(
                    egui::Label::new(RichText::new(&name).strong()).sense(egui::Sense::click()),
                )
                .on_hover_text(format!("{path}\nClick to select this instance"))
                .clicked()
                {
                    actions.push(PrefabAction::SelectRoot(*root));
                }
                u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
                    let has = !list.is_empty();
                    if u.add_enabled(has, egui::Button::new("Revert").small())
                        .on_hover_text("Discard this instance's overrides")
                        .clicked()
                    {
                        actions.push(PrefabAction::RevertAll(vec![*root]));
                    }
                    if u.add_enabled(has, egui::Button::new("Apply").small())
                        .on_hover_text("Write this instance's overrides into its prefab")
                        .clicked()
                    {
                        actions.push(PrefabAction::ApplyAll(vec![*root]));
                    }
                });
            });
            let text = match list.len() {
                0 => "No overrides".to_string(),
                1 => format!("1 override · {}", short_name(&path)),
                n => format!("{n} overrides · {}", short_name(&path)),
            };
            u.label(RichText::new(text).small().color(PALETTE.text_dim));
            for o in list.iter().take(8) {
                u.label(
                    RichText::new(format!("   {}", describe(o)))
                        .small()
                        .color(PALETTE.text_faint),
                );
            }
            if list.len() > 8 {
                u.label(
                    RichText::new(format!("   … and {} more", list.len() - 8))
                        .small()
                        .color(PALETTE.text_faint),
                );
            }
            u.separator();
        }
    });
}

fn overrides_list(
    u: &mut Ui,
    core: &EditorCore,
    id: EntityId,
    list: &[OverrideInfo],
    actions: &mut Vec<PrefabAction>,
) {
    egui::ScrollArea::vertical().max_height(320.0).show(u, |u| {
        for o in list {
            let who = o
                .entity
                .filter(|e| core.active_world().contains(*e))
                .map(|e| core.active_world().name(e))
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| entity_label(o));
            let component = o.component.as_deref().and_then(ComponentKind::from_name);
            // A modified component lists each field with its own Apply and
            // Revert; anything else is one entry.
            let rows: Vec<(String, Option<String>)> = match &o.kind {
                OverrideKind::Modified { fields } if fields.iter().all(|f| !f.is_empty()) => {
                    let title = o
                        .component
                        .as_deref()
                        .map(component_title)
                        .unwrap_or_default();
                    fields
                        .iter()
                        .map(|f| {
                            let c = o.component.as_deref().unwrap_or("");
                            (format!("{title} › {}", field_name(c, f)), Some(f.clone()))
                        })
                        .collect()
                }
                _ => vec![(describe(o), None)],
            };
            u.label(RichText::new(who).strong());
            for (text, field) in rows {
                u.horizontal(|u| {
                    u.label(RichText::new(text).small().color(PALETTE.text_dim));
                    u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
                        if u.small_button("Revert")
                            .on_hover_text("Back to the prefab's value")
                            .clicked()
                        {
                            actions.push(PrefabAction::Revert {
                                id,
                                key: Some(o.key.clone()),
                                component,
                                field: field.clone(),
                            });
                        }
                        if u.small_button("Apply")
                            .on_hover_text("Write it into the prefab (updates all instances)")
                            .clicked()
                        {
                            actions.push(PrefabAction::Apply {
                                id,
                                key: Some(o.key.clone()),
                                component,
                                field: field.clone(),
                            });
                        }
                    });
                });
            }
            u.separator();
        }
    });
}

/// What the override badge of a component card says: the short label and
/// the whole story for its tooltip. `None` when `kind` of `id` is as in the
/// prefab.
pub fn override_badge_text(
    id: EntityId,
    kind: ComponentKind,
    list: &[OverrideInfo],
) -> Option<(String, String)> {
    let o = list
        .iter()
        .find(|o| o.entity == Some(id) && o.component.as_deref() == Some(kind.name()))?;
    Some(match &o.kind {
        OverrideKind::Modified { fields } => {
            // As the rows are labelled ("Swing degrees").
            let mut names: Vec<String> = fields
                .iter()
                .map(|f| {
                    let l = row_label(kind.name(), f);
                    let mut c = l.chars();
                    c.next()
                        .map(|first| first.to_uppercase().chain(c).collect())
                        .unwrap_or(l)
                })
                .collect();
            names.dedup();
            let short = match names.len() {
                1 => "Overridden".to_string(),
                n => format!("{n} overridden"),
            };
            (
                short,
                format!(
                    "Overridden in this instance: {}.\nThe fields are marked; right-click one to apply or revert it alone.",
                    names.join(", ")
                ),
            )
        }
        OverrideKind::Added => (
            "Added here".to_string(),
            "This component was added in this instance (the prefab has none).".to_string(),
        ),
        _ => ("Overridden".to_string(), describe(o)),
    })
}

/// The override badge in the header of a component card of a prefab
/// instance, with apply and revert buttons, if `kind` of `id` is
/// overridden. In the header row (laid out right to left), so it never
/// moves the card's fields and never needs truncating: the full list is in
/// its tooltip and on the fields themselves. Returns the requested
/// actions.
pub fn override_badge(
    u: &mut Ui,
    id: EntityId,
    key: &str,
    kind: ComponentKind,
    list: &[OverrideInfo],
) -> Vec<PrefabAction> {
    let mut actions = Vec::new();
    let Some((short, tip)) = override_badge_text(id, kind, list) else {
        return actions;
    };
    let target = (Some(key.to_string()), Some(kind));
    if u.small_button(RichText::new(icons::ARROW_COUNTER_CLOCKWISE).color(PALETTE.prefab))
        .on_hover_text("Revert this component to the prefab's values (a script field's grey U-turn arrow resets just that field to the script's default)")
        .clicked()
    {
        actions.push(PrefabAction::Revert {
            id,
            key: target.0.clone(),
            component: target.1,
            field: None,
        });
    }
    if u.small_button(RichText::new(icons::ARROW_FAT_UP).color(PALETTE.prefab))
        .on_hover_text("Apply this component's values to the prefab (updates all instances)")
        .clicked()
    {
        actions.push(PrefabAction::Apply {
            id,
            key: target.0,
            component: target.1,
            field: None,
        });
    }
    // In a narrow inspector the words would run over the card's title:
    // then the chip keeps its icon (and the count), the tooltip says the rest.
    let full = format!("{}  {short}", icons::PACKAGE);
    let font = egui::TextStyle::Small.resolve(u.style());
    let need = u
        .painter()
        .layout_no_wrap(full.clone(), font, PALETTE.prefab)
        .size()
        .x
        + 10.0;
    let text = if u.available_width() >= need {
        full
    } else {
        badge_compact(&short)
    };
    egui::Frame::new()
        .fill(PALETTE.prefab.gamma_multiply(0.15))
        .corner_radius(3)
        .inner_margin(egui::Margin::symmetric(5, 1))
        .show(u, |u| {
            u.label(RichText::new(text).small().color(PALETTE.prefab))
        })
        .response
        .on_hover_text(tip);
    actions
}

/// The override chip without its words: the icon, and the count when
/// several fields are overridden ("3 overridden" → "⬡ 3").
fn badge_compact(short: &str) -> String {
    let count: String = short.chars().take_while(char::is_ascii_digit).collect();
    if count.is_empty() {
        icons::PACKAGE.to_string()
    } else {
        format!("{} {count}", icons::PACKAGE)
    }
}

/// Performs a prefab action and reports the outcome.
pub fn perform(core: &mut EditorCore, ui: &mut UiState, action: PrefabAction) {
    ui.prefab.invalidate();
    match action {
        PrefabAction::Open(path) => open(core, ui, &path),
        PrefabAction::Reveal(path) => super::assets::reveal(ui, &path),
        PrefabAction::SelectRoot(root) => {
            core.selection.set(Some(root));
            super::hierarchy::reveal(core.active_world(), ui, root);
        }
        PrefabAction::Apply {
            id,
            key,
            component,
            field,
        } => {
            let r = core.apply_prefab_field(id, key.as_deref(), component, field.as_deref());
            ui.report(r, |n| match n {
                1 => "Applied 1 override to the prefab".to_string(),
                n => format!("Applied {n} overrides to the prefab"),
            });
        }
        PrefabAction::Revert {
            id,
            key,
            component,
            field,
        } => {
            let r = core.revert_prefab_field(id, key.as_deref(), component, field.as_deref());
            ui.report(r, |n| match n {
                1 => "Reverted 1 override".to_string(),
                n => format!("Reverted {n} overrides"),
            });
        }
        PrefabAction::ApplyAll(ids) => all_overrides(core, ui, &ids, true),
        PrefabAction::RevertAll(ids) => all_overrides(core, ui, &ids, false),
        PrefabAction::CreateVariant(root) => {
            if let Some(m) = core.prefab_info(root) {
                commands::open_variant_dialog(core, ui, m.root, &m.path);
            }
        }
        PrefabAction::LockChildren { root, locked } => {
            commands::set_children_locked(core, ui, root, locked);
        }
        PrefabAction::Unpack { id, completely } => {
            let r = core.unpack_prefab(id, completely);
            ui.report(r, |_| "Unpacked the prefab instance".to_string());
        }
    }
}

/// Applies (or reverts) every visible override of the instances `ids`
/// belong to, as one undo step (see [`EditorCore::grouped`]).
fn all_overrides(core: &mut EditorCore, ui: &mut UiState, ids: &[EntityId], apply: bool) {
    let mut roots: Vec<EntityId> = Vec::new();
    for id in ids {
        if let Some(m) = core.prefab_info(*id)
            && !roots.contains(&m.root)
        {
            roots.push(m.root);
        }
    }
    let verb = if apply { "Applied" } else { "Reverted" };
    let label = format!(
        "{} Overrides of {} Instances",
        if apply { "Apply" } else { "Revert" },
        roots.len()
    );
    let result = if roots.len() > 1 {
        core.grouped(&label, |core| {
            let mut n = 0;
            for root in &roots {
                n += instance_overrides(core, *root, apply)?;
            }
            Ok(n)
        })
    } else {
        match roots.first() {
            Some(root) => instance_overrides(core, *root, apply),
            None => return,
        }
    };
    ui.report(result, |n| match roots.len() {
        1 => format!("{verb} {n} override(s)"),
        k => format!("{verb} {n} override(s) of {k} instances"),
    });
}

/// Applies (or reverts) every visible override of the instance `id`
/// belongs to: in one step when nothing is hidden, otherwise per entity and
/// component so the root's placement is kept. Returns how many.
fn instance_overrides(
    core: &mut EditorCore,
    id: EntityId,
    apply: bool,
) -> crate::core::EditorResult<usize> {
    let Some(m) = core.prefab_info(id) else {
        return Ok(0);
    };
    let all = core.prefab_overrides(m.root).unwrap_or_default();
    let visible = core.prefab_visible_overrides(m.root).unwrap_or_default();
    if visible.is_empty() {
        return Ok(0);
    }
    let run = |core: &mut EditorCore, key: Option<&str>, component: Option<ComponentKind>| {
        if apply {
            core.apply_prefab_overrides(id, key, component)
        } else {
            core.revert_prefab_overrides(id, key, component)
        }
    };
    if visible.len() == all.len() && visible == all {
        run(core, None, None)
    } else {
        let mut targets: Vec<(String, Option<ComponentKind>)> = visible
            .iter()
            .map(|o| {
                (
                    o.key.clone(),
                    o.component.as_deref().and_then(ComponentKind::from_name),
                )
            })
            .collect();
        targets.dedup();
        let mut n = 0;
        let mut err = None;
        for (key, component) in targets {
            match run(core, Some(&key), component) {
                Ok(k) => n += k,
                Err(e) => {
                    err = Some(e);
                    break;
                }
            }
        }
        match err {
            Some(e) => Err(e),
            None => Ok(n),
        }
    }
}

/// Opens a prefab for editing (asks first if another prefab has unsaved
/// changes).
pub fn open(core: &mut EditorCore, ui: &mut UiState, path: &str) {
    if core.is_playing() {
        ui.error("Stop play mode before editing a prefab");
        return;
    }
    if core.prefab_mode().is_some_and(|p| p != path) && core.dirty {
        ui.error("Save or close the open prefab first");
        return;
    }
    // A prefab opened before shows the view it was left with; a new one is
    // framed. Closing it returns to the scene's view (see `core::prefabs`).
    let remembered = core.has_prefab_view(path);
    let r = core.open_prefab(path);
    if let Some(root) = ui.report(r, |_| format!("Editing prefab {path}")) {
        if !remembered {
            ui.actions.push(super::state::Action::FrameSelection);
        }
        super::hierarchy::reveal(core.active_world(), ui, root);
    }
}

/// Leaves prefab edit mode, asking first when the prefab has unsaved
/// changes.
pub fn request_close(core: &mut EditorCore, ui: &mut UiState) {
    if core.dirty {
        ui.dialog = Some(Dialog::UnsavedChanges(PendingAction::ClosePrefab));
    } else {
        close(core, ui, false);
    }
}

/// Leaves prefab edit mode (saving first if `save`).
pub fn close(core: &mut EditorCore, ui: &mut UiState, save: bool) {
    let r = core.close_prefab(save);
    let back = format!("Back to {}", core_scene_label(core));
    // Saving over a prefab file changed on disk asks (Reload / Overwrite /
    // Cancel); overwriting then closes the prefab.
    super::data_safety::report_save(core, ui, r, Some(PendingAction::ClosePrefab), |_| back);
    ui.prefab.invalidate();
}

fn core_scene_label(core: &EditorCore) -> String {
    core.scene_name.clone()
}

/// The banner shown while a prefab is open for editing.
pub fn mode_banner(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    let Some(path) = core.prefab_mode().map(str::to_string) else {
        return;
    };
    u.horizontal(|u| {
        u.label(
            RichText::new(icons::PACKAGE)
                .size(16.0)
                .color(Color32::WHITE),
        );
        u.label(
            RichText::new("Editing prefab")
                .color(Color32::WHITE)
                .strong(),
        );
        u.label(RichText::new(&path).color(Color32::WHITE).monospace());
        u.label(
            RichText::new("Saving updates every instance in the scene.")
                .color(Color32::from_white_alpha(170))
                .small(),
        );
        u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
            if u.button(format!("{}  Back to scene", icons::ARROW_LEFT))
                .on_hover_text("Return to the scene (asks to save unsaved prefab changes)")
                .clicked()
            {
                request_close(core, ui);
            }
            let label = if core.dirty {
                "Save prefab ●"
            } else {
                "Save prefab"
            };
            if u.add_enabled(
                core.dirty,
                egui::Button::new(format!("{}  {label}", icons::FLOPPY_DISK)),
            )
            .on_hover_text(commands::Command::Save.tip(u.ctx(), "Save the prefab"))
            .clicked()
            {
                let ctx = u.ctx().clone();
                commands::run(commands::Command::Save, &ctx, core, ui);
            }
        });
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_narrow_override_chip_keeps_its_icon_and_count() {
        let icon = icons::PACKAGE;
        assert_eq!(badge_compact("Overridden"), icon);
        assert_eq!(badge_compact("Added here"), icon);
        assert_eq!(badge_compact("12 overridden"), format!("{icon} 12"));
    }

    use super::*;

    use crate::core::EditorCore;

    /// A project with a linked instance of `prefabs/crate.prefab.ron`.
    fn project_with_instance() -> (tempfile::TempDir, EditorCore, UiState, EntityId) {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let ui = UiState::default();
        let id = core.create_entity("Crate", None, None).unwrap();
        core.create_prefab(id, "prefabs/crate.prefab.ron").unwrap();
        (dir, core, ui, id)
    }

    #[test]
    fn create_variant_from_the_header_the_command_and_the_assets_menu() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        let id = core.create_entity("Crate", None, None).unwrap();
        core.create_entity("Lid", Some(id), None).unwrap();
        core.create_prefab(id, "prefabs/crate.prefab.ron").unwrap();
        let child = core.world.children(id)[0];
        // Nothing selected: the command is off.
        core.selection.set(None);
        assert!(!commands::Command::CreatePrefabVariant.enabled(&core));
        // Any entity of one instance selects that instance.
        core.selection.set(Some(child));
        assert!(commands::Command::CreatePrefabVariant.enabled(&core));
        commands::create_prefab_variant(&mut core, &mut ui);
        match ui.dialog.take() {
            Some(Dialog::CreatePrefab(root, path)) => {
                assert_eq!(root, id);
                assert_eq!(path, "prefabs/crate_variant.prefab.ron");
            }
            other => panic!("expected the save dialog, got {other:?}"),
        }
        // The header's menu action opens the same dialog.
        perform(&mut core, &mut ui, PrefabAction::CreateVariant(id));
        assert!(matches!(ui.dialog.take(), Some(Dialog::CreatePrefab(r, _)) if r == id));
        // Saving it (what the dialog does) makes a variant the instance now
        // follows.
        core.create_prefab_with(id, "prefabs/crate_variant.prefab.ron", false)
            .unwrap();
        let m = membership(&core, id).unwrap();
        assert_eq!(m.path, "prefabs/crate_variant.prefab.ron");
        assert_eq!(
            core.prefab_base("prefabs/crate_variant.prefab.ron")
                .unwrap()
                .as_deref(),
            Some("prefabs/crate.prefab.ron")
        );
        // The next suggestion does not overwrite it.
        commands::create_prefab_variant(&mut core, &mut ui);
        assert!(matches!(ui.dialog.take(),
            Some(Dialog::CreatePrefab(_, p)) if p == "prefabs/crate_variant_variant.prefab.ron"));
        // From the Assets panel: a variant next to the base, selected.
        super::super::assets::create_prefab_variant(&mut core, &mut ui, "prefabs/crate.prefab.ron");
        assert_eq!(
            ui.assets.selected.as_deref(),
            Some("prefabs/crate_variant (2).prefab.ron")
        );
        assert_eq!(
            core.prefab_base("prefabs/crate_variant (2).prefab.ron")
                .unwrap()
                .as_deref(),
            Some("prefabs/crate.prefab.ron")
        );
        // Several instances selected: no single prefab to vary.
        let other = core
            .instantiate_prefab("prefabs/crate.prefab.ron", None, None)
            .unwrap();
        core.selection.set_many([id, other]);
        assert!(!commands::Command::CreatePrefabVariant.enabled(&core));
    }

    #[test]
    fn inspector_overrides_follow_edits_and_actions() {
        let (_dir, mut core, mut ui, id) = project_with_instance();
        let m = membership(&core, id).expect("linked instance");
        assert!(m.is_root);
        assert!(overrides(&mut core, &mut ui, m.root, 0.0).is_empty());
        // Moving the instance root is its placement, not an override;
        // scaling it is (after the cache expires or is invalidated).
        core.edit("Move", |w, _| {
            if let Some(mut t) = w.get_mut::<ember_runtime::core::Transform>(id) {
                t.translation.x += 3.0;
                t.scale = glam::Vec3::splat(2.0);
            }
            Ok(())
        })
        .unwrap();
        ui.prefab.invalidate();
        let list = overrides(&mut core, &mut ui, m.root, 1.0);
        assert!(
            list.iter()
                .any(|o| o.component.as_deref() == Some("transform"))
        );
        // Revert through the GUI action restores the prefab's values.
        perform(
            &mut core,
            &mut ui,
            PrefabAction::Revert {
                id,
                key: None,
                component: None,
                field: None,
            },
        );
        assert!(overrides(&mut core, &mut ui, m.root, 2.0).is_empty());
        // Unpacking breaks the link.
        perform(
            &mut core,
            &mut ui,
            PrefabAction::Unpack {
                id,
                completely: true,
            },
        );
        assert!(membership(&core, id).is_none());
    }

    #[test]
    fn overrides_read_like_the_inspector_and_revert_one_field() {
        assert_eq!(field_name("script", "fields/open_height"), "Open Height");
        assert_eq!(field_name("transform", "translation"), "Position");
        assert_eq!(
            field_name("mesh_renderer", "material/base_color"),
            "Material › Base Color"
        );
        assert_eq!(
            field_name("collider", "shape/Box/half_extents"),
            "Shape › Half Extents"
        );
        let (_dir, mut core, mut ui, id) = project_with_instance();
        // A child with a light whose range and intensity are overridden.
        let m = membership(&core, id).unwrap();
        core.edit("Scale and turn", |w, _| {
            if let Some(mut t) = w.get_mut::<ember_runtime::core::Transform>(id) {
                t.scale = glam::Vec3::splat(2.0);
                t.rotation = glam::Quat::from_rotation_y(1.0);
            }
            Ok(())
        })
        .unwrap();
        ui.prefab.invalidate();
        let list = overrides(&mut core, &mut ui, m.root, 0.0);
        let text: Vec<String> = list.iter().map(describe).collect();
        assert!(text.iter().any(|t| t == "Transform › Scale"), "{text:?}");
        let kind = ComponentKind::from_name("transform").unwrap();
        let rows = overridden_rows(id, kind, &list);
        assert_eq!(rows, vec![("scale".to_string(), "scale".to_string())]);
        // Revert just the scale.
        perform(
            &mut core,
            &mut ui,
            PrefabAction::Revert {
                id,
                key: Some(m.key.clone()),
                component: Some(kind),
                field: Some("scale".into()),
            },
        );
        let t = *core
            .world
            .get::<ember_runtime::core::Transform>(id)
            .unwrap();
        assert_eq!(t.scale, glam::Vec3::ONE);
        assert!(overrides(&mut core, &mut ui, m.root, 5.0).is_empty());
    }

    #[test]
    fn prefab_mode_blocks_play_and_discard_returns_to_the_scene() {
        let (_dir, mut core, mut ui, _id) = project_with_instance();
        let scene = core.scene_path.clone();
        open(&mut core, &mut ui, "prefabs/crate.prefab.ron");
        assert_eq!(core.prefab_mode(), Some("prefabs/crate.prefab.ron"));
        assert!(!commands::Command::PlayToggle.enabled(&core));
        assert!(!commands::Command::Export.enabled(&core));
        // An unsaved prefab edit asks before leaving.
        core.dirty = true;
        request_close(&mut core, &mut ui);
        assert!(matches!(
            ui.dialog,
            Some(Dialog::UnsavedChanges(PendingAction::ClosePrefab))
        ));
        commands::discard_changes(&mut core);
        assert!(core.prefab_mode().is_none());
        assert_eq!(core.scene_path, scene);
        assert!(commands::Command::PlayToggle.enabled(&core));
    }

    #[test]
    fn coming_back_from_a_prefab_keeps_the_scene_view() {
        use super::super::state::Action;
        let (_dir, mut core, mut ui, _id) = project_with_instance();
        let scene_view = crate::camera::EditorCamera {
            focus: glam::Vec3::new(25.0, 0.0, 8.0),
            distance: 40.0,
            ..Default::default()
        };
        core.editor_camera = scene_view;
        open(&mut core, &mut ui, "prefabs/crate.prefab.ron");
        assert!(
            ui.actions
                .iter()
                .any(|a| matches!(a, Action::FrameSelection)),
            "a prefab opened the first time is framed"
        );
        ui.actions.clear();
        core.editor_camera.distance = 2.5;
        let prefab_view = core.editor_camera;
        close(&mut core, &mut ui, false);
        assert_eq!(core.editor_camera, scene_view);
        // Reopened: its own view again, not framed anew.
        open(&mut core, &mut ui, "prefabs/crate.prefab.ron");
        assert_eq!(core.editor_camera, prefab_view);
        assert!(
            !ui.actions
                .iter()
                .any(|a| matches!(a, Action::FrameSelection))
        );
        close(&mut core, &mut ui, false);
        assert_eq!(core.editor_camera, scene_view);
    }

    #[test]
    fn short_names_and_titles() {
        assert_eq!(short_name("prefabs/crate.prefab.ron"), "crate.prefab.ron");
        assert_eq!(short_name("crate.prefab.ron"), "crate.prefab.ron");
        assert_eq!(component_title("rigid_body"), "Rigid Body");
        assert_eq!(component_title("transform"), "Transform");
    }

    #[test]
    fn describes_every_kind_of_override() {
        let o = |component: Option<&str>, kind| OverrideInfo {
            key: "1".into(),
            entity: None,
            component: component.map(str::to_string),
            label: "Gate/Panel".into(),
            kind,
        };
        assert_eq!(
            describe(&o(
                Some("transform"),
                OverrideKind::Modified {
                    fields: vec!["position".into(), "".into()]
                }
            )),
            "Transform › Position, Value"
        );
        assert_eq!(
            describe(&o(Some("collider"), OverrideKind::Added)),
            "Collider added"
        );
        assert_eq!(
            describe(&o(Some("rigid_body"), OverrideKind::Removed)),
            "Rigid Body removed"
        );
        assert_eq!(
            describe(&o(None, OverrideKind::EntityRemoved)),
            "Gate/Panel deleted"
        );
        assert_eq!(
            describe(&o(None, OverrideKind::EntityAdded)),
            "Gate/Panel added"
        );
    }
}
