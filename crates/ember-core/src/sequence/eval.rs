//! Sampling a sequence at a time and applying the values to a world.
//!
//! The runtime's sequence players and the editor's timeline preview both go through these
//! functions, so scrubbing in the editor shows exactly what the game plays. Sampling is
//! pure; applying writes components through their typed form (transforms) or their JSON
//! reflection (any other component field), the same path the inspector and the RPC server
//! use, so every animatable number is reachable without per-component code.

use glam::{Quat, Vec3};
use serde_json::Value;

use super::{
    AnimSection, AudioSection, CameraCutTrack, EventKey, PropertyTrack, Sequence, Track, TrackKind,
    TransformTrack,
};
use crate::scene::SceneSettings;
use crate::{Camera, ComponentKind, EntityId, Transform, World};

/// The value of one track at a time.
#[derive(Clone, Debug, PartialEq)]
pub enum TrackValue {
    /// Transform channels (`None`: the channel has no keys).
    Transform {
        /// Position x, y, z.
        position: [Option<f32>; 3],
        /// Euler degrees x, y, z (YXZ order).
        rotation: [Option<f32>; 3],
        /// Scale x, y, z.
        scale: [Option<f32>; 3],
    },
    /// Property channels (`None`: the channel has no keys).
    Property(Vec<Option<f32>>),
    /// The camera to look through.
    Camera(CameraShot),
    /// The clip and clip time the animator shows.
    Animation {
        /// Clip name.
        clip: String,
        /// Clip time (seconds).
        time: f32,
    },
}

/// Which camera a camera-cut track looks through at a time.
#[derive(Clone, Debug, PartialEq)]
pub struct CameraShot {
    /// The previous cut's camera while blending from it.
    pub from: Option<String>,
    /// The current cut's camera.
    pub to: String,
    /// Blend progress from `from` to `to` (1: fully `to`).
    pub blend: f32,
}

impl Track {
    /// The track's value at `time`, `None` when it has nothing to say then (muted, no keys,
    /// between animation sections, before the first cut, audio and event tracks).
    #[must_use]
    pub fn sample(&self, time: f32) -> Option<TrackValue> {
        if self.muted {
            return None;
        }
        match &self.kind {
            TrackKind::Transform(t) => sample_transform(t, time),
            TrackKind::Property(p) => sample_property(p, time),
            TrackKind::CameraCuts(c) => sample_cuts(c, time).map(TrackValue::Camera),
            TrackKind::Animation(a) => {
                active_section(&a.sections, time).map(|s| TrackValue::Animation {
                    clip: s.clip.clone(),
                    time: section_time(s, time),
                })
            }
            TrackKind::Audio(_) | TrackKind::Event(_) => None,
        }
    }
}

fn sample_transform(t: &TransformTrack, time: f32) -> Option<TrackValue> {
    let s = |c: &[super::Curve; 3]| [c[0].sample(time), c[1].sample(time), c[2].sample(time)];
    let (position, rotation, scale) = (s(&t.position), s(&t.rotation), s(&t.scale));
    let any = |a: &[Option<f32>; 3]| a.iter().any(Option::is_some);
    (any(&position) || any(&rotation) || any(&scale)).then_some(TrackValue::Transform {
        position,
        rotation,
        scale,
    })
}

fn sample_property(p: &PropertyTrack, time: f32) -> Option<TrackValue> {
    let values: Vec<Option<f32>> = p.channels.iter().map(|c| c.sample(time)).collect();
    values
        .iter()
        .any(Option::is_some)
        .then_some(TrackValue::Property(values))
}

/// The cut showing at `time` and the blend from the one before it.
fn sample_cuts(c: &CameraCutTrack, time: f32) -> Option<CameraShot> {
    let i = c.cuts.iter().rposition(|cut| cut.start <= time)?;
    let cut = &c.cuts[i];
    let prev = i.checked_sub(1).map(|j| &c.cuts[j]);
    let (from, blend) = match prev {
        Some(p) if cut.blend > 0.0 && time < cut.start + cut.blend && p.camera != cut.camera => {
            let u = ((time - cut.start) / cut.blend).clamp(0.0, 1.0);
            (Some(p.camera.clone()), u * u * (3.0 - 2.0 * u))
        }
        _ => (None, 1.0),
    };
    Some(CameraShot {
        from,
        to: cut.camera.clone(),
        blend,
    })
}

/// The animation section playing at `time` (the last one that started, if not ended).
fn active_section(sections: &[AnimSection], time: f32) -> Option<&AnimSection> {
    sections
        .iter()
        .rev()
        .find(|s| s.start <= time && time <= s.end && !s.clip.is_empty())
}

/// The clip time of section `s` at sequence time `time`.
fn section_time(s: &AnimSection, time: f32) -> f32 {
    (s.offset + (time - s.start) * s.speed).max(0.0)
}

/// Whether moving the playhead from `prev` to `now` passes `t` (`prev < t <= now`).
/// Playing from the start uses a `prev` below 0, so keys at 0 fire.
#[must_use]
pub fn crossed(prev: f32, now: f32, t: f32) -> bool {
    prev < t && t <= now
}

impl Sequence {
    /// The event keys passed when the playhead moves from `prev` to `now`, with their track
    /// index, in time order (tracks in order for equal times).
    #[must_use]
    pub fn events_between(&self, prev: f32, now: f32) -> Vec<(usize, &EventKey)> {
        let mut out: Vec<(usize, &EventKey)> = Vec::new();
        for (i, t) in self.tracks.iter().enumerate() {
            if let (false, TrackKind::Event(e)) = (t.muted, &t.kind) {
                out.extend(
                    e.keys
                        .iter()
                        .filter(|k| crossed(prev, now, k.time))
                        .map(|k| (i, k)),
                );
            }
        }
        out.sort_by(|a, b| a.1.time.total_cmp(&b.1.time).then(a.0.cmp(&b.0)));
        out
    }

    /// The sounds that start when the playhead moves from `prev` to `now`, with their track
    /// index.
    #[must_use]
    pub fn sounds_between(&self, prev: f32, now: f32) -> Vec<(usize, &AudioSection)> {
        let mut out = Vec::new();
        for (i, t) in self.tracks.iter().enumerate() {
            if let (false, TrackKind::Audio(a)) = (t.muted, &t.kind) {
                out.extend(
                    a.sections
                        .iter()
                        .filter(|s| crossed(prev, now, s.start) && !s.clip.is_empty())
                        .map(|s| (i, s)),
                );
            }
        }
        out.sort_by(|a, b| a.1.start.total_cmp(&b.1.start).then(a.0.cmp(&b.0)));
        out
    }

    /// The camera shot of the first unmuted camera-cut track at `time`.
    #[must_use]
    pub fn camera_at(&self, time: f32) -> Option<CameraShot> {
        self.tracks.iter().find_map(|t| match (&t.kind, t.muted) {
            (TrackKind::CameraCuts(c), false) => sample_cuts(c, time),
            _ => None,
        })
    }

    /// Whether any unmuted track cuts cameras.
    #[must_use]
    pub fn has_camera_cuts(&self) -> bool {
        self.tracks
            .iter()
            .any(|t| !t.muted && matches!(t.kind, TrackKind::CameraCuts(_)))
    }
}

/// The entity at `path`: names from a root down the hierarchy separated by `/`
/// (`"Car/Body"`). When no root has the first name, the first entity (lowest id) of that
/// name anywhere starts the path, so a unique name alone always works. Among siblings of
/// the same name the lowest id wins.
#[must_use]
pub fn resolve_path(world: &World, path: &str) -> Option<EntityId> {
    let mut parts = path.split('/').filter(|p| !p.is_empty());
    let first = parts.next()?;
    let mut current = world
        .roots()
        .into_iter()
        .filter(|&r| world.name(r) == first)
        .min()
        .or_else(|| world.find_by_name(first))?;
    for part in parts {
        current = world
            .children(current)
            .into_iter()
            .filter(|&c| world.name(c) == part)
            .min()?;
    }
    Some(current)
}

/// The path [`resolve_path`] finds `id` by: its names from the root down. Unnamed entities
/// (or ones whose name contains `/`) cannot be addressed and give `None`.
#[must_use]
pub fn entity_path(world: &World, id: EntityId) -> Option<String> {
    let mut names = Vec::new();
    let mut cursor = Some(id);
    for _ in 0..256 {
        let Some(e) = cursor else { break };
        let n = world.name(e);
        if n.is_empty() || n.contains('/') {
            return None;
        }
        names.push(n);
        cursor = world.parent(e);
    }
    names.reverse();
    let path = names.join("/");
    // The full path must lead back to this entity; else the bare name may (it is
    // found anywhere when unique).
    if resolve_path(world, &path) == Some(id) {
        Some(path)
    } else {
        let name = world.name(id);
        (resolve_path(world, &name) == Some(id)).then_some(name)
    }
}

/// Writes a transform sample into `id`'s local transform (channels without keys keep
/// their value). Returns whether it was written (the entity has a transform and the
/// result is finite).
pub fn apply_transform(world: &mut World, id: EntityId, value: &TrackValue) -> bool {
    let TrackValue::Transform {
        position,
        rotation,
        scale,
    } = value
    else {
        return false;
    };
    let Some(mut t) = world.get::<Transform>(id).map(|t| *t) else {
        return false;
    };
    let mut p = t.translation.to_array();
    let mut s = t.scale.to_array();
    for i in 0..3 {
        if let Some(v) = position[i] {
            p[i] = v;
        }
        if let Some(v) = scale[i] {
            s[i] = v;
        }
    }
    t.translation = Vec3::from_array(p);
    t.scale = Vec3::from_array(s);
    if rotation.iter().any(Option::is_some) {
        let mut e = t.euler_degrees().to_array();
        for i in 0..3 {
            if let Some(v) = rotation[i] {
                e[i] = v;
            }
        }
        t.set_euler_degrees(Vec3::from_array(e));
    }
    t.translation.is_finite()
        && t.scale.is_finite()
        && t.rotation.is_finite()
        && world.insert(id, t).is_ok()
}

/// Sets the number(s) at dot path `field` of `json` to `values` (a number takes channel 0,
/// an array its first channels). Returns whether something changed.
fn set_field(json: &mut Value, field: &str, values: &[Option<f32>]) -> Result<bool, String> {
    let mut node = json;
    for part in field.split('.') {
        node = match node {
            Value::Object(map) => map
                .get_mut(part)
                .ok_or_else(|| format!("no field `{part}`"))?,
            Value::Array(list) => {
                let i: usize = part
                    .parse()
                    .map_err(|_| format!("`{part}` is not an index"))?;
                list.get_mut(i).ok_or_else(|| format!("no element {i}"))?
            }
            _ => return Err(format!("`{part}` is inside a value that has no fields")),
        };
    }
    let num = |v: f32| serde_json::Number::from_f64(f64::from(v)).map(Value::Number);
    match node {
        Value::Number(_) => {
            if let Some(n) = values.first().copied().flatten().and_then(num) {
                *node = n;
                return Ok(true);
            }
            Ok(false)
        }
        Value::Array(list) => {
            let mut changed = false;
            for (slot, v) in list.iter_mut().zip(values) {
                if let (Some(n), true) = (v.and_then(num), slot.is_number()) {
                    *slot = n;
                    changed = true;
                }
            }
            Ok(changed)
        }
        _ => Err(format!("`{field}` is not a number or a vector")),
    }
}

/// Writes a property sample into field `field` of `id`'s `component` through its JSON
/// reflection.
///
/// # Errors
/// A message when the entity lacks the component or the field is not numeric.
pub fn apply_property(
    world: &mut World,
    id: EntityId,
    component: &str,
    field: &str,
    values: &[Option<f32>],
) -> Result<(), String> {
    let kind = ComponentKind::from_name(component)
        .ok_or_else(|| format!("unknown component `{component}`"))?;
    let mut json = world
        .get_component_json(id, kind)
        .map_err(|e| e.to_string())?;
    if set_field(&mut json, field, values)? {
        world
            .set_component_json(id, kind, json)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Writes a property sample into field `field` of the scene settings.
///
/// # Errors
/// A message when the field is not numeric or the result is not valid settings.
pub fn apply_settings_property(
    settings: &mut SceneSettings,
    field: &str,
    values: &[Option<f32>],
) -> Result<(), String> {
    let mut json = serde_json::to_value(&*settings).map_err(|e| e.to_string())?;
    if set_field(&mut json, field, values)? {
        *settings = serde_json::from_value(json).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// The numeric fields of a component's JSON that a property track can animate: dot paths
/// with their channel count (1 for a number, 2–4 for an array of numbers), depth first in
/// field order, at most 4 levels deep.
#[must_use]
pub fn numeric_fields(json: &Value) -> Vec<(String, usize)> {
    fn walk(v: &Value, path: &str, depth: usize, out: &mut Vec<(String, usize)>) {
        match v {
            Value::Number(_) if !path.is_empty() => out.push((path.to_string(), 1)),
            Value::Array(list)
                if !path.is_empty()
                    && (2..=super::MAX_CHANNELS).contains(&list.len())
                    && list.iter().all(Value::is_number) =>
            {
                out.push((path.to_string(), list.len()));
            }
            Value::Object(map) if depth < 4 => {
                for (k, child) in map {
                    let p = if path.is_empty() {
                        k.clone()
                    } else {
                        format!("{path}.{k}")
                    };
                    walk(child, &p, depth + 1, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(json, "", 0, &mut out);
    out
}

/// The numbers at dot path `field` of `json` (a number, or an array of numbers).
#[must_use]
pub fn field_values(json: &Value, field: &str) -> Option<Vec<f32>> {
    let mut node = json;
    for part in field.split('.') {
        node = match node {
            Value::Object(map) => map.get(part)?,
            Value::Array(list) => list.get(part.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    match node {
        Value::Number(n) => Some(vec![n.as_f64()? as f32]),
        Value::Array(list) => list.iter().map(|v| v.as_f64().map(|f| f as f32)).collect(),
        _ => None,
    }
}

/// The view of a camera shot: the world transform and camera settings, blending position,
/// rotation (shortest arc), field of view and the near/far planes from `from` to `to`.
/// `None` when the `to` camera does not exist or has no camera component.
#[must_use]
pub fn blended_camera(
    world: &World,
    from: Option<EntityId>,
    to: EntityId,
    blend: f32,
) -> Option<(Transform, Camera)> {
    let cam_to = world.get::<Camera>(to).map(|c| *c)?;
    let t_to = world.global_transform(to).to_transform();
    let Some(from) = from.filter(|&f| f != to && blend < 1.0) else {
        return Some((t_to, cam_to));
    };
    let Some(cam_from) = world.get::<Camera>(from).map(|c| *c) else {
        return Some((t_to, cam_to));
    };
    let t_from = world.global_transform(from).to_transform();
    let b = blend.clamp(0.0, 1.0);
    let rotation: Quat = t_from.rotation.slerp(t_to.rotation, b).normalize();
    let t = Transform {
        translation: t_from.translation.lerp(t_to.translation, b),
        rotation,
        scale: Vec3::ONE,
    };
    let mut cam = cam_to;
    cam.fov_y_degrees = cam_from.fov_y_degrees + (cam.fov_y_degrees - cam_from.fov_y_degrees) * b;
    cam.near = cam_from.near + (cam.near - cam_from.near) * b;
    cam.far = cam_from.far + (cam.far - cam_from.far) * b;
    Some((t, cam))
}
