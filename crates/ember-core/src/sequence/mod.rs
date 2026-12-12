//! Sequences (`.sequence` assets): keyframed cinematics in the spirit of Unreal's Sequencer
//! and Unity's Timeline.
//!
//! A sequence is a list of tracks over a time span. Each track drives one thing of the
//! scene it plays in: an entity's transform, any number or colour of one of its components
//! (a light's intensity, a material parameter, a post-process volume's exposure), which
//! camera the game looks through (camera cuts, with blends), the clip an animator plays,
//! sounds, and events that call script functions at given times. A `SequencePlayer`
//! component ([`SequencePlayer`]) plays a sequence in a running game; the editor's timeline
//! panel edits it and previews it in the viewport while scrubbing; movie mode renders it.
//!
//! Tracks name their entity by **path** (`"Car/Body"`: names from a root down the
//! hierarchy, see [`resolve_path`]), not by id: a sequence is an asset of its own and the
//! same cinematic can play in several scenes. An empty target means the entity carrying the
//! Sequence Player.
//!
//! Everything here is plain data plus pure functions: sampling a sequence at a time
//! ([`eval`]) gives the same values on every run and machine, and applying them to a world
//! ([`eval::apply_transform`], [`eval::apply_property`]) is shared by the runtime and the
//! editor preview, so what the timeline shows is what the game plays. Files are untrusted:
//! sizes are bounded ([`MAX_SEQUENCE_BYTES`], [`MAX_TRACKS`], [`MAX_KEYS`], [`MAX_ITEMS`]),
//! every number must be finite and keys are sorted when read.

mod curve;
pub mod eval;

use serde::{Deserialize, Serialize};

pub use curve::{Curve, Interp, KEY_EPSILON, Key};
pub use eval::{
    CameraShot, TrackValue, apply_property, apply_settings_property, apply_transform,
    blended_camera, entity_path, field_values, numeric_fields, resolve_path,
};

/// File extension of sequence assets.
pub const SEQUENCE_EXTENSION: &str = ".sequence";
/// Largest sequence file accepted (bytes).
pub const MAX_SEQUENCE_BYTES: usize = 8 * 1024 * 1024;
/// Most tracks of one sequence.
pub const MAX_TRACKS: usize = 512;
/// Most keys of one curve.
pub const MAX_KEYS: usize = 20_000;
/// Most sections, cuts or event keys of one track.
pub const MAX_ITEMS: usize = 4096;
/// Longest sequence (seconds).
pub const MAX_DURATION: f32 = 3600.0;
/// Frame rates the timeline snaps to.
pub const FRAME_RATES: std::ops::RangeInclusive<f32> = 1.0..=240.0;
/// Longest name, path or field (characters).
pub const MAX_NAME: usize = 256;
/// Largest magnitude of a keyed value.
pub const VALUE_LIMIT: f32 = 1.0e7;
/// Most channels of a property track (a vec4 or RGBA colour).
pub const MAX_CHANNELS: usize = 4;
/// Component name of property tracks that animate the scene settings
/// (`environment.exposure_ev`, ...), which belong to no entity.
pub const SCENE_SETTINGS: &str = "scene";

/// A sequence: tracks over `duration` seconds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Sequence {
    /// What the sequence is, shown in the asset browser.
    pub description: String,
    /// Length in seconds (the player stops, or loops, at the end).
    pub duration: f32,
    /// Frames per second the timeline snaps keys to and movie mode renders at.
    pub frame_rate: f32,
    /// Start of the loop range (seconds).
    pub loop_start: f32,
    /// End of the loop range (seconds; 0 means the end of the sequence).
    pub loop_end: f32,
    /// The tracks, drawn top to bottom.
    pub tracks: Vec<Track>,
}

impl Default for Sequence {
    fn default() -> Self {
        Self {
            description: String::new(),
            duration: 5.0,
            frame_rate: 30.0,
            loop_start: 0.0,
            loop_end: 0.0,
            tracks: Vec::new(),
        }
    }
}

/// One track: what it drives and its keys.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Track {
    /// Name shown in the timeline (defaults to what it drives).
    pub name: String,
    /// Path of the entity it drives ([`resolve_path`]); empty: the player's own entity.
    pub target: String,
    /// Muted tracks do nothing.
    pub muted: bool,
    /// What the track drives.
    pub kind: TrackKind,
}

impl Default for Track {
    fn default() -> Self {
        Self {
            name: String::new(),
            target: String::new(),
            muted: false,
            kind: TrackKind::Transform(TransformTrack::default()),
        }
    }
}

/// What a track drives.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum TrackKind {
    /// The target's local position, rotation (Euler degrees, as the inspector shows them)
    /// and scale.
    Transform(TransformTrack),
    /// One number or vector of one of the target's components.
    Property(PropertyTrack),
    /// Which camera the game looks through.
    CameraCuts(CameraCutTrack),
    /// Clips the target's animator plays.
    Animation(AnimationTrack),
    /// Sounds (from the target when it is set, else not spatial).
    Audio(AudioTrack),
    /// Script calls at given times.
    Event(EventTrack),
}

impl TrackKind {
    /// The kind's label.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::Transform(_) => "Transform",
            Self::Property(_) => "Property",
            Self::CameraCuts(_) => "Camera Cuts",
            Self::Animation(_) => "Animation",
            Self::Audio(_) => "Audio",
            Self::Event(_) => "Events",
        }
    }
}

/// Position, rotation and scale curves (x, y, z each); empty curves leave that channel.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TransformTrack {
    /// Local position (metres).
    pub position: [Curve; 3],
    /// Local rotation as Euler degrees (pitch x, yaw y, roll z; YXZ order). Keys may pass
    /// 360 for full turns.
    pub rotation: [Curve; 3],
    /// Local scale.
    pub scale: [Curve; 3],
}

impl TransformTrack {
    /// The nine curves with their labels.
    pub fn channels(&self) -> [(&'static str, &Curve); 9] {
        let [px, py, pz] = &self.position;
        let [rx, ry, rz] = &self.rotation;
        let [sx, sy, sz] = &self.scale;
        [
            ("Position X", px),
            ("Position Y", py),
            ("Position Z", pz),
            ("Rotation X", rx),
            ("Rotation Y", ry),
            ("Rotation Z", rz),
            ("Scale X", sx),
            ("Scale Y", sy),
            ("Scale Z", sz),
        ]
    }

    /// The nine curves, mutable, in [`TransformTrack::channels`] order.
    pub fn channels_mut(&mut self) -> [&mut Curve; 9] {
        let [px, py, pz] = &mut self.position;
        let [rx, ry, rz] = &mut self.rotation;
        let [sx, sy, sz] = &mut self.scale;
        [px, py, pz, rx, ry, rz, sx, sy, sz]
    }
}

/// One numeric field of a component: `field` is a dot path into its JSON
/// (`intensity`, `color`, `material.shader_params.glow`), with one curve per channel (1 for a
/// number, 2–4 for a vector or colour).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PropertyTrack {
    /// Component name (`point_light`, `mesh_renderer`, `post_process_volume`), or
    /// [`SCENE_SETTINGS`] for the scene settings.
    pub component: String,
    /// Dot path of the field in the component.
    pub field: String,
    /// One curve per channel.
    pub channels: Vec<Curve>,
}

/// A camera cut: from `start` on, the game looks through `camera`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CameraCut {
    /// When the cut starts (seconds).
    pub start: f32,
    /// Path of the camera entity.
    pub camera: String,
    /// Seconds to blend from the previous cut's camera (0: a hard cut).
    pub blend: f32,
}

/// Camera cuts, sorted by start; each lasts until the next.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CameraCutTrack {
    /// The cuts.
    pub cuts: Vec<CameraCut>,
}

/// A clip played by the target's animator from `start` to `end`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AnimSection {
    /// Start in the sequence (seconds).
    pub start: f32,
    /// End in the sequence (seconds).
    pub end: f32,
    /// Clip name.
    pub clip: String,
    /// Clip time at the section's start (seconds).
    pub offset: f32,
    /// Playback speed.
    pub speed: f32,
    /// Loop the clip within the section (else it holds its last frame).
    pub looping: bool,
}

impl Default for AnimSection {
    fn default() -> Self {
        Self {
            start: 0.0,
            end: 1.0,
            clip: String::new(),
            offset: 0.0,
            speed: 1.0,
            looping: true,
        }
    }
}

/// Animation sections, sorted by start.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AnimationTrack {
    /// The sections.
    pub sections: Vec<AnimSection>,
}

/// A sound started at `start`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AudioSection {
    /// When it starts (seconds).
    pub start: f32,
    /// Audio clip path.
    pub clip: String,
    /// Volume (1 = as recorded).
    pub volume: f32,
}

impl Default for AudioSection {
    fn default() -> Self {
        Self {
            start: 0.0,
            clip: String::new(),
            volume: 1.0,
        }
    }
}

/// Sounds, sorted by start.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AudioTrack {
    /// The sounds.
    pub sections: Vec<AudioSection>,
}

/// An event: at `time` the player's scripts get `on_sequence_event(name)`, and when
/// `function` is set, that `pub fn` of the track's target runs (with `argument` when it
/// takes a `str`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EventKey {
    /// When it fires (seconds).
    pub time: f32,
    /// Event name passed to `on_sequence_event`.
    pub name: String,
    /// A `pub fn` of the target's scripts to call (empty: none).
    pub function: String,
    /// Passed to `function` when it takes one `str` parameter.
    pub argument: String,
}

/// Event keys, sorted by time.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EventTrack {
    /// The events.
    pub keys: Vec<EventKey>,
}

/// Plays a sequence in a running game: tracks with an empty target drive this entity.
/// Scripts control it with `play_sequence`, `stop_sequence`, `seek_sequence`, and hear about
/// it through `on_sequence_finished` and `on_sequence_event`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SequencePlayer {
    /// The `.sequence` asset.
    pub sequence: String,
    /// Start playing when the game starts (or the entity is spawned).
    pub play_on_start: bool,
    /// Loop the sequence's loop range instead of stopping at the end.
    pub looping: bool,
    /// Playback speed (1 = real time).
    pub speed: f32,
    /// At the end (without looping), keep looking through the last cut's camera instead of
    /// handing the view back to the scene's own camera. Driven properties keep the values
    /// the sequence wrote last either way.
    pub hold_last_frame: bool,
}

impl Default for SequencePlayer {
    fn default() -> Self {
        Self {
            sequence: String::new(),
            play_on_start: true,
            looping: false,
            speed: 1.0,
            hold_last_frame: false,
        }
    }
}

/// Errors reading or editing a sequence.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum SequenceError {
    /// The file is larger than [`MAX_SEQUENCE_BYTES`].
    #[error("sequence is {0} bytes, more than the {MAX_SEQUENCE_BYTES} allowed")]
    TooLarge(usize),
    /// The RON text is malformed.
    #[error("not a valid sequence: {0}")]
    Parse(String),
    /// The path does not name a `.sequence` file.
    #[error("`{0}` is not a sequence path (it must end in .sequence)")]
    BadPath(String),
    /// A value is out of range.
    #[error("{0}")]
    Invalid(String),
}

impl Sequence {
    /// The end of the loop range.
    #[must_use]
    pub fn loop_end_time(&self) -> f32 {
        if self.loop_end > self.loop_start && self.loop_end <= self.duration {
            self.loop_end
        } else {
            self.duration
        }
    }

    /// The start of the loop range (clamped into the sequence).
    #[must_use]
    pub fn loop_start_time(&self) -> f32 {
        self.loop_start.clamp(0.0, self.loop_end_time())
    }

    /// Rounds `time` to the nearest frame.
    #[must_use]
    pub fn snap(&self, time: f32) -> f32 {
        let fps = self
            .frame_rate
            .clamp(*FRAME_RATES.start(), *FRAME_RATES.end());
        ((time * fps).round() / fps).clamp(0.0, self.duration)
    }

    /// Sorts every track's keys, sections, cuts and events by time (stable, so equal times
    /// keep their order).
    pub fn sort(&mut self) {
        for t in &mut self.tracks {
            match &mut t.kind {
                TrackKind::Transform(tr) => {
                    for c in tr.channels_mut() {
                        sort_curve(c);
                    }
                }
                TrackKind::Property(p) => p.channels.iter_mut().for_each(sort_curve),
                TrackKind::CameraCuts(c) => c.cuts.sort_by(|a, b| a.start.total_cmp(&b.start)),
                TrackKind::Animation(a) => {
                    a.sections.sort_by(|x, y| x.start.total_cmp(&y.start));
                }
                TrackKind::Audio(a) => a.sections.sort_by(|x, y| x.start.total_cmp(&y.start)),
                TrackKind::Event(e) => e.keys.sort_by(|x, y| x.time.total_cmp(&y.time)),
            }
        }
    }

    /// Checks sizes, names and numbers.
    ///
    /// # Errors
    /// [`SequenceError::Invalid`] naming the first problem.
    pub fn check(&self) -> Result<(), SequenceError> {
        let bad = |m: String| Err(SequenceError::Invalid(m));
        if !(self.duration.is_finite() && self.duration > 0.0 && self.duration <= MAX_DURATION) {
            return bad(format!(
                "duration must be between 0 and {MAX_DURATION} seconds, got {}",
                self.duration
            ));
        }
        if !FRAME_RATES.contains(&self.frame_rate) {
            return bad(format!(
                "frame_rate must be between 1 and 240, got {}",
                self.frame_rate
            ));
        }
        if !(self.loop_start.is_finite() && self.loop_end.is_finite())
            || self.loop_start < 0.0
            || self.loop_end < 0.0
        {
            return bad("the loop range must be finite and not negative".into());
        }
        if self.description.chars().count() > 4 * MAX_NAME {
            return bad("the description is too long".into());
        }
        if self.tracks.len() > MAX_TRACKS {
            return bad(format!("a sequence has at most {MAX_TRACKS} tracks"));
        }
        for (i, t) in self.tracks.iter().enumerate() {
            check_track(t)
                .map_err(|m| SequenceError::Invalid(format!("track {i} ({}): {m}", t.name)))?;
        }
        Ok(())
    }
}

fn sort_curve(c: &mut Curve) {
    c.keys.sort_by(|a, b| a.time.total_cmp(&b.time));
    c.keys
        .dedup_by(|b, a| (b.time - a.time).abs() < KEY_EPSILON);
}

fn name_ok(s: &str) -> bool {
    s.chars().count() <= MAX_NAME
}

fn time_ok(t: f32) -> bool {
    t.is_finite() && (0.0..=MAX_DURATION).contains(&t)
}

fn value_ok(v: f32) -> bool {
    v.is_finite() && v.abs() <= VALUE_LIMIT
}

fn check_curve(c: &Curve) -> Result<(), String> {
    if c.keys.len() > MAX_KEYS {
        return Err(format!("a curve has at most {MAX_KEYS} keys"));
    }
    for k in &c.keys {
        if !time_ok(k.time) {
            return Err(format!("key time {} is outside 0..{MAX_DURATION}", k.time));
        }
        if !value_ok(k.value)
            || !k.in_tangent.is_finite()
            || !k.out_tangent.is_finite()
            || k.in_tangent.abs().max_element() > VALUE_LIMIT
            || k.out_tangent.abs().max_element() > VALUE_LIMIT
        {
            return Err(format!(
                "key at {}s has a value that is not a finite number",
                k.time
            ));
        }
    }
    Ok(())
}

fn check_track(t: &Track) -> Result<(), String> {
    if !name_ok(&t.name) || !name_ok(&t.target) {
        return Err("name or target is too long".into());
    }
    let items = |n: usize| {
        if n > MAX_ITEMS {
            Err(format!(
                "a track has at most {MAX_ITEMS} sections, cuts or events"
            ))
        } else {
            Ok(())
        }
    };
    match &t.kind {
        TrackKind::Transform(tr) => {
            for (_, c) in tr.channels() {
                check_curve(c)?;
            }
        }
        TrackKind::Property(p) => {
            if p.component.is_empty() || !name_ok(&p.component) {
                return Err("a property track needs a component".into());
            }
            if p.field.is_empty() || !name_ok(&p.field) {
                return Err("a property track needs a field".into());
            }
            if p.channels.is_empty() || p.channels.len() > MAX_CHANNELS {
                return Err(format!("a property track has 1 to {MAX_CHANNELS} channels"));
            }
            for c in &p.channels {
                check_curve(c)?;
            }
        }
        TrackKind::CameraCuts(c) => {
            items(c.cuts.len())?;
            for cut in &c.cuts {
                if !time_ok(cut.start)
                    || !(cut.blend.is_finite() && (0.0..=60.0).contains(&cut.blend))
                {
                    return Err("cut start and blend must be finite, blend at most 60 s".into());
                }
                if !name_ok(&cut.camera) {
                    return Err("camera path is too long".into());
                }
            }
        }
        TrackKind::Animation(a) => {
            items(a.sections.len())?;
            for s in &a.sections {
                if !time_ok(s.start) || !time_ok(s.end) || s.end < s.start {
                    return Err("an animation section needs 0 <= start <= end".into());
                }
                if !(s.offset.is_finite() && s.speed.is_finite() && s.speed.abs() <= 100.0) {
                    return Err(
                        "animation offset and speed must be finite (speed within ±100)".into(),
                    );
                }
                if !name_ok(&s.clip) {
                    return Err("clip name is too long".into());
                }
            }
        }
        TrackKind::Audio(a) => {
            items(a.sections.len())?;
            for s in &a.sections {
                if !time_ok(s.start) || !(s.volume.is_finite() && (0.0..=16.0).contains(&s.volume))
                {
                    return Err("sound start must be in the sequence, volume within 0..16".into());
                }
                if !name_ok(&s.clip) {
                    return Err("clip path is too long".into());
                }
            }
        }
        TrackKind::Event(e) => {
            items(e.keys.len())?;
            for k in &e.keys {
                if !time_ok(k.time) {
                    return Err("event time is outside the sequence limits".into());
                }
                if !name_ok(&k.name)
                    || !name_ok(&k.function)
                    || k.argument.chars().count() > 4 * MAX_NAME
                {
                    return Err("event name, function or argument is too long".into());
                }
            }
        }
    }
    Ok(())
}

/// Normalizes `path` and checks it names a `.sequence` file.
///
/// # Errors
/// [`SequenceError::BadPath`] otherwise.
pub fn sequence_path(path: &str) -> Result<String, SequenceError> {
    let p = crate::assets::normalize_path(path)
        .map_err(|_| SequenceError::BadPath(path.to_string()))?;
    let file = p.rsplit('/').next().unwrap_or("");
    if file.to_ascii_lowercase().ends_with(SEQUENCE_EXTENSION)
        && file.len() > SEQUENCE_EXTENSION.len()
    {
        Ok(p)
    } else {
        Err(SequenceError::BadPath(path.to_string()))
    }
}

/// Whether `path` names a sequence (by extension).
#[must_use]
pub fn is_sequence_path(path: &str) -> bool {
    path.to_ascii_lowercase().ends_with(SEQUENCE_EXTENSION)
}

/// Reads a sequence from RON text, sorting its keys and checking its limits.
///
/// # Errors
/// [`SequenceError`] for oversized, malformed or out-of-range sequences.
pub fn parse_sequence(text: &str) -> Result<Sequence, SequenceError> {
    if text.len() > MAX_SEQUENCE_BYTES {
        return Err(SequenceError::TooLarge(text.len()));
    }
    let mut seq: Sequence = ron::Options::default()
        .with_default_extension(ron::extensions::Extensions::IMPLICIT_SOME)
        .from_str(text)
        .map_err(|e| SequenceError::Parse(e.to_string()))?;
    seq.check()?;
    seq.sort();
    Ok(seq)
}

/// The RON text of a sequence (pretty, stable field order).
///
/// # Errors
/// [`SequenceError::Parse`] when serialization fails (it does not for valid data).
pub fn sequence_to_ron(seq: &Sequence) -> Result<String, SequenceError> {
    let config = ron::ser::PrettyConfig::default()
        .struct_names(false)
        .indentor("  ".to_string())
        .extensions(ron::extensions::Extensions::IMPLICIT_SOME);
    ron::ser::to_string_pretty(seq, config).map_err(|e| SequenceError::Parse(e.to_string()))
}

#[cfg(test)]
mod tests;
