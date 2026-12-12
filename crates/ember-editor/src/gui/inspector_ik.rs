//! Inspector sections and viewport helpers of the IK components (Two Bone IK, Look At IK,
//! Foot IK).
//!
//! The components sit on a bone, and the bones they move are its parents, so every section
//! starts by naming the chain it found ("Shoulder → Elbow → Hand") or saying why there is
//! none: that is what users get wrong first (putting the component on the root of a model
//! or on the elbow). The viewport draws the chain, the line to the target and the pole,
//! the look direction, and the foot's ground ray for the selected entity
//! ([`gizmo_lines`]), so a rig can be set up without pressing Play. Choices that are not
//! plain widgets (the chain text, the gizmo segments) are small functions with unit tests.

use egui::{RichText, Ui};
use ember_runtime::core::glam::{Vec3, Vec4};
use ember_runtime::core::ik::{AimAxis, FootIk, LookAtIk, MAX_LOOK_AT_CHAIN, TwoBoneIk};
use ember_runtime::core::{EntityId, World};
use ember_runtime::ik::{look_at_chain, two_bone_chain};
use serde_json::Value as Json;

use super::icons;
use super::reflect::{self, FieldCtx};
use super::theme::PALETTE;
use super::widgets::{self, row_with_tip};

/// Colour of the IK chain in the viewport.
pub const CHAIN_COLOR: Vec4 = Vec4::new(1.0, 0.85, 0.2, 1.0);
/// Colour of the line to an IK target.
pub const TARGET_COLOR: Vec4 = Vec4::new(0.3, 0.9, 1.0, 1.0);
/// Colour of the line to a pole.
pub const POLE_COLOR: Vec4 = Vec4::new(1.0, 0.45, 0.9, 1.0);

/// Inspector metadata of the IK components: `(title, icon, category, description)`.
#[must_use]
pub fn component_info(
    kind: &str,
) -> Option<(&'static str, &'static str, &'static str, &'static str)> {
    match kind {
        "two_bone_ik" => Some((
            "Two Bone IK",
            icons::HAND_GRABBING,
            "Animation",
            "Put on a hand or foot bone: bends the limb (its parent and grandparent) so it reaches a target, with an optional pole for the elbow or knee.",
        )),
        "look_at_ik" => Some((
            "Look At IK",
            icons::EYE,
            "Animation",
            "Put on a head, eye or turret bone: turns it towards a target within a cone, optionally sharing the turn with the neck and spine.",
        )),
        "foot_ik" => Some((
            "Foot IK",
            icons::PERSON_SIMPLE_RUN,
            "Animation",
            "Put on each foot bone: plants the foot on the colliders under it (steps, slopes) and lowers the hips so the other foot reaches.",
        )),
        _ => None,
    }
}

/// The chain an IK component on `id` moves, as `Root → Mid → Tip` names, or why it has
/// none: `(found, text)`.
#[must_use]
pub fn chain_text(world: &World, id: EntityId) -> (bool, String) {
    match two_bone_chain(world, id) {
        Some((mid, root)) => (
            true,
            format!(
                "Chain: {} → {} → {}",
                world.name(root),
                world.name(mid),
                world.name(id)
            ),
        ),
        None => (
            false,
            "Needs a parent and a grandparent bone: put it on the hand or foot of a skeleton, not on the model's root.".to_string(),
        ),
    }
}

/// Shows a found chain as a hint, a missing one as a warning.
fn chain_row(u: &mut Ui, found: bool, text: &str) {
    if found {
        widgets::hint(u, text);
    } else {
        u.label(RichText::new(format!("{}  {text}", icons::WARNING)).color(PALETTE.warning));
    }
}

/// A weight slider row. Returns whether it changed.
fn weight_row(u: &mut Ui, tip: &str, weight: &mut f32) -> bool {
    row_with_tip(u, "Weight", Some(tip), |u| {
        u.spacing_mut().slider_width = (u.available_width() - 72.0).max(40.0);
        u.add(egui::Slider::new(weight, 0.0..=1.0).max_decimals(2))
            .changed()
    })
}

/// The target rows shared by Two Bone IK and Look At IK: an entity, or a world position
/// when there is none. Returns whether they changed.
fn target_rows(
    u: &mut Ui,
    key: (&str, u64),
    target: &mut EntityId,
    position: &mut Option<Vec3>,
    ctx: &mut FieldCtx<'_>,
) -> bool {
    let mut c = false;
    let mut picked = target.is_valid().then_some(*target);
    if row_with_tip(
        u,
        "Target",
        Some(
            "The entity to reach for or look at (drag one from the Hierarchy). Usually an empty you move, or a prop.",
        ),
        |u| reflect::entity_field(u, (key.0, "target", key.1), &mut picked, ctx),
    ) {
        *target = picked.unwrap_or(EntityId::INVALID);
        c = true;
    }
    if !target.is_valid() {
        let mut fixed = position.is_some();
        if row_with_tip(
            u,
            "Position",
            Some(
                "Without a target entity, aim at a fixed world position (scripts set it with set_ik_target).",
            ),
            |u| u.checkbox(&mut fixed, "").changed(),
        ) {
            *position = fixed.then_some(Vec3::ZERO);
            c = true;
        }
        if let Some(p) = position {
            c |= widgets::vec3_row(u, "World position", p, 0.01);
        }
    }
    c
}

/// Writes `value` back into `json` when `changed`.
fn store<T: serde::Serialize>(json: &mut Json, value: &T, changed: bool) -> bool {
    if changed && let Ok(v) = serde_json::to_value(value) {
        *json = v;
    }
    changed
}

/// The Two Bone IK section. Returns whether the component changed.
pub fn two_bone_ik_ui(
    u: &mut Ui,
    world: &World,
    id: EntityId,
    json: &mut Json,
    ctx: &mut FieldCtx<'_>,
) -> bool {
    let Ok(mut ik) = serde_json::from_value::<TwoBoneIk>(json.clone()) else {
        return reflect::edit_object(u, "two_bone_ik", json, ctx);
    };
    let (found, text) = chain_text(world, id);
    chain_row(u, found, &text);
    let mut c = weight_row(
        u,
        "0 = the animation's pose, 1 = on the target. Blend it from scripts with set_ik_weight.",
        &mut ik.weight,
    );
    c |= target_rows(
        u,
        ("two_bone_ik", id.0),
        &mut ik.target,
        &mut ik.target_position,
        ctx,
    );
    let mut pole = ik.pole.is_valid().then_some(ik.pole);
    if row_with_tip(
        u,
        "Pole",
        Some(
            "An entity the elbow or knee points towards (place an empty in front of the knee or behind the elbow). Empty: keep the animation's bend.",
        ),
        |u| reflect::entity_field(u, ("two_bone_ik", "pole", id.0), &mut pole, ctx),
    ) {
        ik.pole = pole.unwrap_or(EntityId::INVALID);
        c = true;
    }
    c |= row_with_tip(
        u,
        "Match rotation",
        Some("Also turn the hand to the target entity's rotation (hands on a wheel or a grip)."),
        |u| u.checkbox(&mut ik.match_target_rotation, "").changed(),
    );
    widgets::hint(
        u,
        "Solved in play mode after the animation; the viewport shows the chain and its target.",
    );
    store(json, &ik, c)
}

/// The Look At IK section. Returns whether the component changed.
pub fn look_at_ik_ui(
    u: &mut Ui,
    world: &World,
    id: EntityId,
    json: &mut Json,
    ctx: &mut FieldCtx<'_>,
) -> bool {
    let Ok(mut ik) = serde_json::from_value::<LookAtIk>(json.clone()) else {
        return reflect::edit_object(u, "look_at_ik", json, ctx);
    };
    let mut c = weight_row(
        u,
        "0 = the animation's direction, 1 = fully towards the target (within Max angle).",
        &mut ik.weight,
    );
    c |= target_rows(
        u,
        ("look_at_ik", id.0),
        &mut ik.target,
        &mut ik.target_position,
        ctx,
    );
    let mut axis = AimAxis::ALL
        .iter()
        .position(|a| *a == ik.aim_axis)
        .unwrap_or(0);
    let labels = AimAxis::ALL.map(AimAxis::label);
    if row_with_tip(
        u,
        "Aim axis",
        Some(
            "The bone's axis that should point at the target: +Z for glTF characters, -Z for Ember entities. The viewport draws it.",
        ),
        |u| widgets::combo(u, ("look_at_axis", id.0), &mut axis, &labels),
    ) {
        ik.aim_axis = AimAxis::ALL[axis];
        c = true;
    }
    c |= row_with_tip(
        u,
        "Max angle",
        Some("Largest turn away from the animated direction, in degrees (a head turns about 70°)."),
        |u| widgets::drag_f32(u, &mut ik.max_angle, 0.5, 0.0..=180.0).changed(),
    );
    c |= row_with_tip(
        u,
        "Bones",
        Some(
            "How many bones share the turn, counting this one: 3 turns the head, neck and chest a third each.",
        ),
        |u| {
            u.add(egui::DragValue::new(&mut ik.chain).range(1..=MAX_LOOK_AT_CHAIN))
                .changed()
        },
    );
    let bones = look_at_chain(world, id, ik.chain_clamped());
    let names: Vec<String> = bones.iter().map(|&b| world.name(b)).collect();
    widgets::hint(u, &format!("Turns: {}", names.join(" → ")));
    store(json, &ik, c)
}

/// The Foot IK section. `layers` names the project's physics layers. Returns whether the
/// component changed.
pub fn foot_ik_ui(
    u: &mut Ui,
    world: &World,
    id: EntityId,
    json: &mut Json,
    layers: &[String],
    ctx: &mut FieldCtx<'_>,
) -> bool {
    let Ok(mut ik) = serde_json::from_value::<FootIk>(json.clone()) else {
        return reflect::edit_object(u, "foot_ik", json, ctx);
    };
    let (found, text) = chain_text(world, id);
    chain_row(u, found, &text);
    let mut c = weight_row(
        u,
        "0 = the animation's pose, 1 = planted on the ground.",
        &mut ik.weight,
    );
    c |= row_with_tip(
        u,
        "Step height",
        Some(
            "How far above the animated foot the ground may be (m): the highest step the foot climbs onto.",
        ),
        |u| widgets::drag_f32(u, &mut ik.ray_height, 0.01, 0.0..=10.0).changed(),
    );
    c |= row_with_tip(
        u,
        "Reach down",
        Some(
            "How far below the animated foot the ground may be (m): the deepest dip the foot steps into.",
        ),
        |u| widgets::drag_f32(u, &mut ik.ray_depth, 0.01, 0.0..=10.0).changed(),
    );
    c |= super::inspector::layer_mask_row(
        u,
        "Ground layers",
        "Physics layers the feet stand on. The character's own colliders are always ignored.",
        (id.0, "foot_ik_layers"),
        &mut ik.layers,
        layers,
    );
    c |= row_with_tip(
        u,
        "Align to slope",
        Some("Tilt the foot onto the slope under it."),
        |u| u.checkbox(&mut ik.align_to_ground, "").changed(),
    );
    if ik.align_to_ground {
        c |= row_with_tip(
            u,
            "Max slope",
            Some("Steepest slope the foot tilts onto, in degrees."),
            |u| widgets::drag_f32(u, &mut ik.max_slope, 0.5, 0.0..=90.0).changed(),
        );
    }
    let mut pelvis = ik.pelvis.is_valid().then_some(ik.pelvis);
    if row_with_tip(
        u,
        "Pelvis",
        Some(
            "The hip bone to lower when a foot has to reach down (give both feet the same one). Empty: the hips stay where the animation has them.",
        ),
        |u| reflect::entity_field(u, ("foot_ik", "pelvis", id.0), &mut pelvis, ctx),
    ) {
        ik.pelvis = pelvis.unwrap_or(EntityId::INVALID);
        c = true;
    }
    c |= row_with_tip(
        u,
        "Speed",
        Some("How fast feet and hips follow the ground (per second; 0 = at once). Smooths stairs."),
        |u| widgets::drag_f32(u, &mut ik.speed, 0.1, 0.0..=1000.0).changed(),
    );
    store(json, &ik, c)
}

/// A small three-axis cross marking a target or pole at `p`.
fn cross(out: &mut Vec<(Vec3, Vec3, Vec4)>, p: Vec3, color: Vec4) {
    const R: f32 = 0.08;
    for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
        out.push((p - axis * R, p + axis * R, color));
    }
}

/// World position of `id` from the current local transforms.
fn at(world: &World, id: EntityId) -> Vec3 {
    world.compute_global_transform(id).translation()
}

/// The viewport helper segments of the IK components on `id`: the bone chain, the line
/// from the tip to its target and from the middle joint to its pole, the look direction,
/// and each foot's ground ray.
#[must_use]
pub fn gizmo_lines(world: &World, id: EntityId) -> Vec<(Vec3, Vec3, Vec4)> {
    let mut out = Vec::new();
    let target_of = |target: EntityId, position: Option<Vec3>| {
        if target.is_valid() && world.contains(target) {
            Some(at(world, target))
        } else {
            position.filter(|p| p.is_finite())
        }
    };
    let tip = at(world, id);
    let chain = |out: &mut Vec<(Vec3, Vec3, Vec4)>| {
        if let Some((mid, root)) = two_bone_chain(world, id) {
            let (a, b) = (at(world, root), at(world, mid));
            out.push((a, b, CHAIN_COLOR));
            out.push((b, tip, CHAIN_COLOR));
            Some(b)
        } else {
            None
        }
    };
    if let Some(ik) = world.get::<TwoBoneIk>(id).map(|i| *i) {
        let mid = chain(&mut out);
        if let Some(t) = target_of(ik.target, ik.target_position) {
            out.push((tip, t, TARGET_COLOR));
            cross(&mut out, t, TARGET_COLOR);
        }
        if let Some(b) = mid
            && ik.pole.is_valid()
            && world.contains(ik.pole)
        {
            let p = at(world, ik.pole);
            out.push((b, p, POLE_COLOR));
            cross(&mut out, p, POLE_COLOR);
        }
    }
    if let Some(ik) = world.get::<LookAtIk>(id).map(|i| *i) {
        let rot = world.compute_global_transform(id).to_transform().rotation;
        let aim = rot * ik.aim_axis.vector();
        out.push((tip, tip + aim * 0.5, CHAIN_COLOR));
        if let Some(t) = target_of(ik.target, ik.target_position) {
            out.push((tip, t, TARGET_COLOR));
            cross(&mut out, t, TARGET_COLOR);
        }
        let bones = look_at_chain(world, id, ik.chain_clamped());
        for pair in bones.windows(2) {
            out.push((at(world, pair[0]), at(world, pair[1]), CHAIN_COLOR));
        }
    }
    if let Some(ik) = world.get::<FootIk>(id).map(|i| *i) {
        if world.get::<TwoBoneIk>(id).is_none() {
            chain(&mut out);
        }
        let (up, down) = ik.ray_clamped();
        out.push((tip + Vec3::Y * up, tip - Vec3::Y * down, TARGET_COLOR));
    }
    out
}

#[cfg(test)]
mod tests {
    use ember_runtime::core::Transform;

    use super::*;

    fn arm() -> (World, EntityId, EntityId, EntityId) {
        let mut w = World::new();
        let shoulder = w.spawn_named("Shoulder");
        let elbow = w.spawn_named("Elbow");
        let hand = w.spawn_named("Hand");
        w.insert(
            shoulder,
            Transform::from_translation(Vec3::new(0.0, 2.0, 0.0)),
        )
        .unwrap();
        for (child, parent) in [(elbow, shoulder), (hand, elbow)] {
            w.insert(
                child,
                Transform::from_translation(Vec3::new(0.0, -1.0, 0.0)),
            )
            .unwrap();
            w.set_parent(child, Some(parent)).unwrap();
        }
        (w, shoulder, elbow, hand)
    }

    #[test]
    fn components_have_inspector_info() {
        for kind in ["two_bone_ik", "look_at_ik", "foot_ik"] {
            let (title, _, category, description) = component_info(kind).unwrap();
            assert!(title.ends_with("IK") && !description.is_empty());
            assert_eq!(category, "Animation");
        }
        assert!(component_info("animator").is_none());
    }

    #[test]
    fn the_chain_is_named_or_its_absence_explained() {
        let (w, shoulder, _, hand) = arm();
        let (found, text) = chain_text(&w, hand);
        assert!(found);
        assert_eq!(text, "Chain: Shoulder → Elbow → Hand");
        let (found, text) = chain_text(&w, shoulder);
        assert!(!found && text.contains("hand or foot"), "{text}");
    }

    #[test]
    fn gizmos_draw_the_chain_target_pole_and_ray() {
        let (mut w, _, elbow, hand) = arm();
        let pole = w.spawn_named("Pole");
        w.insert(pole, Transform::from_translation(Vec3::new(0.0, 1.0, 2.0)))
            .unwrap();
        w.insert(
            hand,
            TwoBoneIk {
                target_position: Some(Vec3::new(1.0, 1.0, 0.0)),
                pole,
                ..TwoBoneIk::default()
            },
        )
        .unwrap();
        let lines = gizmo_lines(&w, hand);
        assert_eq!(
            lines.len(),
            10,
            "chain, target and pole lines and crosses: {lines:?}"
        );
        assert!(lines.contains(&(Vec3::ZERO, Vec3::new(1.0, 1.0, 0.0), TARGET_COLOR)));
        assert!(lines.contains(&(
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(0.0, 1.0, 2.0),
            POLE_COLOR
        )));
        w.remove::<TwoBoneIk>(hand);
        w.insert(hand, FootIk::default()).unwrap();
        let lines = gizmo_lines(&w, hand);
        assert!(lines.contains(&(
            Vec3::new(0.0, 0.5, 0.0),
            Vec3::new(0.0, -0.5, 0.0),
            TARGET_COLOR
        )));
        w.insert(
            elbow,
            LookAtIk {
                target_position: Some(Vec3::new(0.0, 1.0, 5.0)),
                chain: 2,
                ..LookAtIk::default()
            },
        )
        .unwrap();
        let lines = gizmo_lines(&w, elbow);
        assert_eq!(
            lines.len(),
            6,
            "aim, target, its cross and one chain segment: {lines:?}"
        );
        assert!(gizmo_lines(&w, w.parent(elbow).unwrap()).is_empty());
    }
}
