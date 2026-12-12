//! Playback state: layers of clips with speed, looping and crossfades.
//!
//! An [`AnimationPlayer`] owns up to [`MAX_LAYERS`] [`Layer`]s, plus [`MAX_SLOT_LAYERS`]
//! *slot* layers above them (from [`SLOT_LAYER_BASE`]): hosts play one-shot clips there over
//! whatever the regular layers do (Unreal's montage slots), and unlike regular upper layers,
//! slot layers take part in root motion (see [`crate::pose::root_motion_delta`]), so an
//! attack lunge played on a full-body slot moves the character. Each layer plays one current
//! clip and, while a crossfade is running, the clips it fades out of. Crossfade weights always
//! sum to the weight the layer had before the fade started (1 for a layer that was playing),
//! even when a new crossfade interrupts a running one: the interrupted blend is frozen with its
//! current weights and faded out as a whole. Layers are evaluated bottom to top by
//! [`crate::pose::evaluate`], either overriding the result below them or adding to it.
//!
//! The player stores clip *indices*, not clips, so one immutable clip library can be shared by
//! any number of players and replaced (e.g. on asset reload) without touching their state.
//!
//! A playback may also play one of the player's [`BlendSpace`]s instead of a single clip: its
//! "clip" index is then [`BLEND_SPACE_BASE`] plus the blend space's index (a *motion* index;
//! plain clip indices are motions too). Layers, crossfades and masks treat a blend space like
//! any clip. Its playback time is the normalised phase (`0..=1`) shared by its member clips,
//! advanced at the rate of their weighted average duration; [`AnimationPlayer::members`]
//! resolves a playback into the clips, times and weights that pose evaluation, root motion and
//! events sample.

use glam::Vec2;

use crate::blend::BlendSpace;
use crate::clip::{Clip, wrap_time};

/// Maximum number of regular layers per player (`0..MAX_LAYERS`).
pub const MAX_LAYERS: usize = 8;
/// Index of the first slot layer (see the module documentation).
pub const SLOT_LAYER_BASE: usize = MAX_LAYERS;
/// Maximum number of slot layers per player (`SLOT_LAYER_BASE..SLOT_LAYER_BASE + MAX_SLOT_LAYERS`).
pub const MAX_SLOT_LAYERS: usize = 8;

/// Whether layer `index` is a slot layer.
#[must_use]
pub fn is_slot_layer(index: usize) -> bool {
    (SLOT_LAYER_BASE..SLOT_LAYER_BASE + MAX_SLOT_LAYERS).contains(&index)
}
/// Maximum number of clips fading out on one layer; the faintest are dropped beyond it.
pub const MAX_FADING: usize = 8;
/// Motion index of the player's first blend space (see the module documentation): blend space
/// `k` is played as motion `BLEND_SPACE_BASE + k`. Far beyond any clip library.
pub const BLEND_SPACE_BASE: usize = 1 << 24;
/// Maximum number of blend spaces per player.
pub const MAX_BLEND_SPACES: usize = 64;

/// How a layer combines with the layers below it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlendMode {
    /// Blend towards this layer's pose by the layer weight.
    #[default]
    Override,
    /// Add this layer's motion relative to each clip's first frame, scaled by the layer
    /// weight (e.g. breathing or recoil on top of locomotion).
    Additive,
}

impl BlendMode {
    /// Parses `"override"` or `"additive"`.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "override" => Some(Self::Override),
            "additive" => Some(Self::Additive),
            _ => None,
        }
    }

    /// Lowercase name.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Override => "override",
            Self::Additive => "additive",
        }
    }
}

/// One clip being played.
#[derive(Clone, Debug, PartialEq)]
pub struct Playback {
    /// Index of the clip in the library the player is advanced with.
    pub clip: usize,
    /// Current clip time in `[0, duration]`.
    pub time: f32,
    /// Playback speed (negative plays in reverse).
    pub speed: f32,
    /// Wrap around at the end instead of holding the last frame.
    pub looping: bool,
    /// Blend weight within the layer (crossfades move it between 0 and 1).
    pub weight: f32,
    /// Clip time before the last [`AnimationPlayer::advance`].
    pub prev_time: f32,
    /// Signed clip-time advance of the last [`AnimationPlayer::advance`] (before wrapping;
    /// zero after a seek or once a non-looping clip has finished).
    pub last_delta: f32,
    /// The clip runs backwards (its speed times the player's time step is negative), so a
    /// non-looping clip finishes at its start.
    pub reversed: bool,
    /// Not advanced yet: a non-looping clip whose first step runs backwards starts at its end.
    fresh: bool,
    /// A non-looping clip reached its end during an advance (and has not moved since).
    ended: bool,
}

impl Playback {
    fn new(clip: usize, looping: bool, speed: f32, weight: f32) -> Self {
        Self {
            clip,
            time: 0.0,
            speed: sanitize_speed(speed),
            looping,
            weight,
            prev_time: 0.0,
            last_delta: 0.0,
            reversed: speed < 0.0,
            fresh: true,
            ended: false,
        }
    }

    /// Returns `true` when a non-looping clip has reached its end (its start when playing in
    /// reverse) and holds its last frame.
    #[must_use]
    pub fn finished(&self, duration: f32) -> bool {
        !self.looping
            && ((!self.reversed && self.time >= duration) || (self.reversed && self.time <= 0.0))
    }

    fn advance(&mut self, dt: f32, duration: f32) {
        self.prev_time = self.time;
        let delta = dt * self.speed;
        if duration <= 0.0 {
            // A pose clip: nothing to advance; a non-looping one is done at once.
            self.last_delta = 0.0;
            self.ended = !self.looping;
            return;
        }
        if !delta.is_finite() || delta == 0.0 {
            self.last_delta = 0.0;
            return;
        }
        self.reversed = delta < 0.0;
        if std::mem::take(&mut self.fresh) && self.reversed && !self.looping && self.time <= 0.0 {
            // Played backwards from the start: begin at the end, as a reversed clip should.
            self.time = duration;
            self.prev_time = duration;
        }
        if self.finished(duration) {
            self.last_delta = 0.0;
            self.ended = true;
            return;
        }
        self.last_delta = delta;
        self.time = wrap_time(self.time + delta, duration, self.looping);
        self.ended = self.finished(duration);
    }
}

fn sanitize_speed(speed: f32) -> f32 {
    if speed.is_finite() {
        speed.clamp(-100.0, 100.0)
    } else {
        1.0
    }
}

fn sanitize_unit(v: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        fallback
    }
}

/// A fade-out entry: the playback and its weight when the fade started.
#[derive(Clone, Debug, PartialEq)]
struct Fading {
    playback: Playback,
    start_weight: f32,
}

/// Progress of a running crossfade.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Fade {
    elapsed: f32,
    duration: f32,
    /// Weight of the current playback when the fade started (0 for a new clip, more when a
    /// clip that was fading out is resumed).
    current_start: f32,
}

/// Minimum effective weight (playback weight × layer weight) a playback needs to fire
/// animation events.
pub const EVENT_WEIGHT_THRESHOLD: f32 = 0.1;

/// One layer of an [`AnimationPlayer`].
#[derive(Clone, Debug, PartialEq)]
pub struct Layer {
    weight: f32,
    mode: BlendMode,
    current: Option<Playback>,
    fading: Vec<Fading>,
    fade: Option<Fade>,
    /// Nodes this layer may animate (indexed by node; `None` = every node).
    mask: Option<Vec<bool>>,
}

impl Default for Layer {
    fn default() -> Self {
        Self {
            weight: 1.0,
            mode: BlendMode::Override,
            current: None,
            fading: Vec::new(),
            fade: None,
            mask: None,
        }
    }
}

impl Layer {
    /// Layer weight in `[0, 1]`.
    #[must_use]
    pub fn weight(&self) -> f32 {
        self.weight
    }

    /// Sets the layer weight (clamped to `[0, 1]`; non-finite values are ignored).
    pub fn set_weight(&mut self, weight: f32) {
        self.weight = sanitize_unit(weight, self.weight);
    }

    /// Blend mode.
    #[must_use]
    pub fn mode(&self) -> BlendMode {
        self.mode
    }

    /// Sets the blend mode.
    pub fn set_mode(&mut self, mode: BlendMode) {
        self.mode = mode;
    }

    /// The bone mask: `mask[node]` tells whether the layer animates `node` (`None`: every
    /// node). Nodes beyond the mask's length are excluded.
    #[must_use]
    pub fn mask(&self) -> Option<&[bool]> {
        self.mask.as_deref()
    }

    /// Restricts the layer to the nodes whose entry is `true` (an upper-body layer masks
    /// the spine subtree), or lifts the restriction with `None`.
    pub fn set_mask(&mut self, mask: Option<Vec<bool>>) {
        self.mask = mask;
    }

    /// Returns `true` when the mask lets the layer animate `node`.
    #[must_use]
    pub fn includes(&self, node: usize) -> bool {
        self.mask
            .as_ref()
            .is_none_or(|m| m.get(node).copied().unwrap_or(false))
    }

    /// The clip the layer is playing (or fading into).
    #[must_use]
    pub fn current(&self) -> Option<&Playback> {
        self.current.as_ref()
    }

    /// Mutable access to the current playback (seek, speed, looping).
    pub fn current_mut(&mut self) -> Option<&mut Playback> {
        self.current.as_mut()
    }

    /// Returns `true` while a crossfade (or a fade-out) is running.
    #[must_use]
    pub fn is_fading(&self) -> bool {
        self.fade.is_some()
    }

    /// Every playback with its weight within the layer: the fading-out clips first, then the
    /// current one.
    pub fn playbacks(&self) -> impl Iterator<Item = &Playback> {
        self.fading
            .iter()
            .map(|f| &f.playback)
            .chain(self.current.iter())
    }

    /// The playback that fires this layer's animation events: the heaviest one (the current
    /// clip on ties), provided its effective weight reaches [`EVENT_WEIGHT_THRESHOLD`]. One
    /// playback per layer avoids doubled footsteps during crossfades while never losing the
    /// events of the dominant clip, even when it is the one fading out.
    #[must_use]
    pub fn event_playback(&self) -> Option<&Playback> {
        let mut best: Option<&Playback> = None;
        for p in self.playbacks() {
            if best.is_none_or(|b| p.weight >= b.weight) {
                best = Some(p);
            }
        }
        best.filter(|p| p.weight * self.weight >= EVENT_WEIGHT_THRESHOLD)
    }

    /// Sum of the playback weights (1 for a layer that plays and is not fading in from
    /// nothing).
    #[must_use]
    pub fn total_weight(&self) -> f32 {
        self.playbacks().map(|p| p.weight).sum()
    }

    /// Starts `clip` from its beginning at full weight, cutting off everything else (calling
    /// it again restarts the clip; use [`Self::crossfade`] for "keep playing" requests).
    pub fn play(&mut self, clip: usize, looping: bool, speed: f32) {
        self.fading.clear();
        self.fade = None;
        self.current = Some(Playback::new(clip, looping, speed, 1.0));
    }

    /// Fades from whatever the layer plays into `clip` over `duration` seconds. A duration
    /// of zero (or less) is a hard cut ([`Self::play`]).
    ///
    /// Requests are idempotent, so calling this every frame (input-driven locomotion) is
    /// fine: when `clip` is already the current clip and has not finished, only its looping
    /// and speed change and a running fade simply continues; when `clip` is fading out, it
    /// is resumed from its current time and weight. A finished non-looping clip is faded in
    /// again from its start.
    pub fn crossfade(&mut self, clip: usize, duration: f32, looping: bool, speed: f32) {
        self.crossfade_with(clip, duration, looping, speed, false);
    }

    /// Fades from whatever the layer plays into `clip` started from its beginning, over
    /// `duration` seconds (zero or less cuts): unlike [`Self::crossfade`], a `clip` that is
    /// already playing or fading out is not resumed but faded out while a fresh playback of
    /// it fades in. State machines enter states this way, so a state always starts at its
    /// first frame.
    pub fn crossfade_restart(&mut self, clip: usize, duration: f32, looping: bool, speed: f32) {
        self.crossfade_with(clip, duration, looping, speed, true);
    }

    /// [`Self::crossfade`] and [`Self::crossfade_restart`]. Works in place on the layer's
    /// lists, so once they have grown it does not allocate.
    fn crossfade_with(
        &mut self,
        clip: usize,
        duration: f32,
        looping: bool,
        speed: f32,
        restart: bool,
    ) {
        if !(duration.is_finite() && duration > 0.0) {
            self.play(clip, looping, speed);
            return;
        }
        if !restart
            && let Some(current) = &mut self.current
            && current.clip == clip
            && !current.ended
        {
            current.looping = looping;
            current.speed = sanitize_speed(speed);
            return;
        }
        let resumed = if restart {
            None
        } else {
            self.fading
                .iter()
                .position(|f| f.playback.clip == clip && !f.playback.ended)
        };
        // Freeze the present blend: its weights become the fade-out start weights.
        let incoming = resumed.map(|i| self.fading.remove(i).playback);
        for f in &mut self.fading {
            f.start_weight = f.playback.weight;
        }
        if let Some(current) = self.current.take() {
            self.fading.push(Fading {
                start_weight: current.weight,
                playback: current,
            });
        }
        self.fading.retain(|f| f.start_weight > 0.0);
        if self.fading.len() > MAX_FADING {
            // Drop the faintest clips and give their weight to the strongest one, so the
            // total stays unchanged (a stable sort of a few entries does not allocate).
            let total: f32 = self.fading.iter().map(|f| f.start_weight).sum();
            self.fading
                .sort_by(|a, b| b.start_weight.total_cmp(&a.start_weight));
            self.fading.truncate(MAX_FADING);
            let kept: f32 = self.fading.iter().map(|f| f.start_weight).sum();
            self.fading[0].start_weight += total - kept;
            self.fading[0].playback.weight = self.fading[0].start_weight;
        }
        let current = match incoming {
            Some(mut p) => {
                p.looping = looping;
                p.speed = sanitize_speed(speed);
                p
            }
            None => Playback::new(clip, looping, speed, 0.0),
        };
        self.fade = Some(Fade {
            elapsed: 0.0,
            duration,
            current_start: current.weight,
        });
        self.current = Some(current);
    }

    /// Stops everything on the layer immediately.
    pub fn stop(&mut self) {
        self.current = None;
        self.fading.clear();
        self.fade = None;
    }

    /// Fades the whole layer out over `duration` seconds (the clips keep playing while they
    /// fade). A duration of zero (or less) stops immediately.
    pub fn fade_out(&mut self, duration: f32) {
        if !(duration.is_finite() && duration > 0.0) {
            self.stop();
            return;
        }
        // In place: no allocation once the list has grown.
        for f in &mut self.fading {
            f.start_weight = f.playback.weight;
        }
        if let Some(current) = self.current.take() {
            self.fading.push(Fading {
                start_weight: current.weight,
                playback: current,
            });
        }
        self.fading.retain(|f| f.start_weight > 0.0);
        self.fade = Some(Fade {
            elapsed: 0.0,
            duration,
            current_start: 0.0,
        });
    }

    /// Advances every playback by `dt` seconds (already scaled by any global speed; negative
    /// plays backwards) and the crossfade by `|dt|`. Playbacks whose clip index is not in
    /// `clips` are dropped (blend spaces too: advance them through
    /// [`AnimationPlayer::advance`], which knows the player's blend spaces).
    pub fn advance(&mut self, dt: f32, clips: &[Clip]) {
        self.advance_with(dt, |motion| clips.get(motion).map(|c| (c.duration(), 1.0)));
    }

    /// [`Self::advance`] with `timing(motion)` giving each motion's `(duration, rate)`: its
    /// playback advances by `dt * rate` within `0..=duration`; `None` drops it.
    fn advance_with(&mut self, dt: f32, timing: impl Fn(usize) -> Option<(f32, f32)>) {
        let dt = if dt.is_finite() { dt } else { 0.0 };
        if self
            .current
            .as_ref()
            .is_some_and(|p| timing(p.clip).is_none())
        {
            self.current = None;
        }
        self.fading.retain(|f| timing(f.playback.clip).is_some());
        if let Some(p) = &mut self.current
            && let Some((d, rate)) = timing(p.clip)
        {
            p.advance(dt * rate, d);
        }
        for f in &mut self.fading {
            if let Some((d, rate)) = timing(f.playback.clip) {
                f.playback.advance(dt * rate, d);
            }
        }
        if let Some(fade) = &mut self.fade {
            fade.elapsed += dt.abs();
            let progress = (fade.elapsed / fade.duration).clamp(0.0, 1.0);
            if progress >= 1.0 {
                self.fade = None;
                self.fading.clear();
                if let Some(p) = &mut self.current {
                    p.weight = 1.0;
                }
            } else {
                let start = fade.current_start;
                if let Some(p) = &mut self.current {
                    p.weight = start + (1.0 - start) * progress;
                }
                for f in &mut self.fading {
                    f.playback.weight = f.start_weight * (1.0 - progress);
                }
            }
        }
    }
}

/// The playback state of one animated hierarchy.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AnimationPlayer {
    layers: Vec<Layer>,
    blend_spaces: Vec<BlendSlot>,
}

/// A blend space of a player with its parameter and the weights it gives.
#[derive(Clone, Debug, PartialEq)]
struct BlendSlot {
    space: BlendSpace,
    position: Vec2,
    weights: Vec<f32>,
}

/// One clip sampled for a playback (see [`AnimationPlayer::members`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MemberSample {
    /// Clip index in the library.
    pub clip: usize,
    /// Clip time to sample.
    pub time: f32,
    /// Clip time before the last advance.
    pub prev_time: f32,
    /// Signed clip-time advance of the last advance (before wrapping).
    pub delta: f32,
    /// Weight of the clip within the playback (1 for a plain clip; the blend weights, which
    /// sum to 1, for a blend space). Multiply by the playback weight for the layer weight.
    pub weight: f32,
}

impl AnimationPlayer {
    /// A player without layers (they are created on first use).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The layers created so far, bottom first.
    #[must_use]
    pub fn layers(&self) -> &[Layer] {
        &self.layers
    }

    /// Layer `index`, if it exists.
    #[must_use]
    pub fn layer(&self, index: usize) -> Option<&Layer> {
        self.layers.get(index)
    }

    /// Layer `index`, created (with all layers below it) when missing: a regular layer
    /// (`0..MAX_LAYERS`) or a slot layer ([`is_slot_layer`]). `None` beyond them.
    pub fn layer_mut(&mut self, index: usize) -> Option<&mut Layer> {
        if index >= SLOT_LAYER_BASE + MAX_SLOT_LAYERS {
            return None;
        }
        while self.layers.len() <= index {
            self.layers.push(Layer::default());
        }
        self.layers.get_mut(index)
    }

    /// Stops every layer.
    pub fn stop_all(&mut self) {
        for layer in &mut self.layers {
            layer.stop();
        }
    }

    /// Advances every layer by `dt` seconds.
    pub fn advance(&mut self, dt: f32, clips: &[Clip]) {
        let blend = &self.blend_spaces;
        for layer in &mut self.layers {
            layer.advance_with(dt, |motion| timing(blend, motion, clips));
        }
    }

    /// Returns `true` when any layer has a current clip that has not finished.
    #[must_use]
    pub fn is_playing(&self, clips: &[Clip]) -> bool {
        self.layers.iter().any(|l| {
            l.current().is_some_and(|p| {
                self.motion_duration(p.clip, clips)
                    .is_some_and(|d| !p.finished(d))
            })
        })
    }

    /// Adds a blend space (at parameter zero) and returns its motion index
    /// (`BLEND_SPACE_BASE + k`), to [`Layer::play`] or [`Layer::crossfade`] like a clip.
    /// `None` once the player holds [`MAX_BLEND_SPACES`].
    pub fn add_blend_space(&mut self, space: BlendSpace) -> Option<usize> {
        if self.blend_spaces.len() >= MAX_BLEND_SPACES {
            return None;
        }
        let mut weights = Vec::new();
        space.weights(Vec2::ZERO, &mut weights);
        self.blend_spaces.push(BlendSlot {
            space,
            position: Vec2::ZERO,
            weights,
        });
        Some(BLEND_SPACE_BASE + self.blend_spaces.len() - 1)
    }

    /// Replaces the blend space of motion index `motion`, keeping its parameter. Returns
    /// `false` when `motion` is not one of the player's blend spaces.
    pub fn replace_blend_space(&mut self, motion: usize, space: BlendSpace) -> bool {
        let Some(slot) = motion
            .checked_sub(BLEND_SPACE_BASE)
            .and_then(|k| self.blend_spaces.get_mut(k))
        else {
            return false;
        };
        space.weights(slot.position, &mut slot.weights);
        slot.space = space;
        true
    }

    /// The blend space of motion index `motion`.
    #[must_use]
    pub fn blend_space(&self, motion: usize) -> Option<&BlendSpace> {
        self.slot(motion).map(|s| &s.space)
    }

    /// The parameter of blend space `motion`.
    #[must_use]
    pub fn blend_position(&self, motion: usize) -> Option<Vec2> {
        self.slot(motion).map(|s| s.position)
    }

    /// Sets the parameter of blend space `motion` (non-finite components count as zero).
    /// Returns `false` when `motion` is not one of the player's blend spaces.
    pub fn set_blend_position(&mut self, motion: usize, position: Vec2) -> bool {
        let Some(slot) = motion
            .checked_sub(BLEND_SPACE_BASE)
            .and_then(|k| self.blend_spaces.get_mut(k))
        else {
            return false;
        };
        let position = Vec2::new(
            if position.x.is_finite() {
                position.x
            } else {
                0.0
            },
            if position.y.is_finite() {
                position.y
            } else {
                0.0
            },
        );
        slot.position = position;
        slot.space.weights(position, &mut slot.weights);
        true
    }

    /// The weight of each member clip of blend space `motion` at its current parameter.
    #[must_use]
    pub fn blend_weights(&self, motion: usize) -> Option<&[f32]> {
        self.slot(motion).map(|s| s.weights.as_slice())
    }

    fn slot(&self, motion: usize) -> Option<&BlendSlot> {
        motion
            .checked_sub(BLEND_SPACE_BASE)
            .and_then(|k| self.blend_spaces.get(k))
    }

    /// The playback duration of `motion`: the clip's duration, 1 for a blend space (its
    /// playback time is a phase), `None` for an unknown motion.
    #[must_use]
    pub fn motion_duration(&self, motion: usize, clips: &[Clip]) -> Option<f32> {
        timing(&self.blend_spaces, motion, clips).map(|(d, _)| d)
    }

    /// Calls `f(clip, sample)` for every clip `playback` samples: its clip, or the member
    /// clips of its blend space that have weight, at the phase-matched clip times. Unknown
    /// clips are skipped.
    pub fn members(
        &self,
        playback: &Playback,
        clips: &[Clip],
        mut f: impl FnMut(&Clip, MemberSample),
    ) {
        if let Some(clip) = clips.get(playback.clip) {
            f(
                clip,
                MemberSample {
                    clip: playback.clip,
                    time: playback.time,
                    prev_time: playback.prev_time,
                    delta: playback.last_delta,
                    weight: 1.0,
                },
            );
            return;
        }
        let Some(slot) = self.slot(playback.clip) else {
            return;
        };
        for (point, &weight) in slot.space.points().iter().zip(&slot.weights) {
            if weight <= 0.0 {
                continue;
            }
            let Some(clip) = clips.get(point.clip) else {
                continue;
            };
            let d = clip.duration();
            f(
                clip,
                MemberSample {
                    clip: point.clip,
                    time: playback.time * d,
                    prev_time: playback.prev_time * d,
                    delta: playback.last_delta * d,
                    weight,
                },
            );
        }
    }

    /// The heaviest clip `playback` samples (the first on ties), e.g. the one whose
    /// animation events fire.
    #[must_use]
    pub fn dominant_member(&self, playback: &Playback, clips: &[Clip]) -> Option<MemberSample> {
        let mut best: Option<MemberSample> = None;
        self.members(playback, clips, |_, m| {
            if best.is_none_or(|b| m.weight > b.weight) {
                best = Some(m);
            }
        });
        best
    }
}

/// `(duration, rate)` of `motion`: a clip plays its duration at rate 1; a blend space plays a
/// phase (duration 1) at the inverse of its members' weighted average duration (0 when they
/// are all single poses).
fn timing(blend: &[BlendSlot], motion: usize, clips: &[Clip]) -> Option<(f32, f32)> {
    if let Some(c) = clips.get(motion) {
        return Some((c.duration(), 1.0));
    }
    let slot = blend.get(motion.checked_sub(BLEND_SPACE_BASE)?)?;
    let cycle: f32 = slot
        .space
        .points()
        .iter()
        .zip(&slot.weights)
        .map(|(p, w)| clips.get(p.clip).map_or(0.0, |c| c.duration() * w))
        .sum();
    Some((1.0, if cycle > 1e-6 { 1.0 / cycle } else { 0.0 }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clip::{Channel, Interpolation};
    use glam::Vec3;

    fn clip(name: &str, duration: f32) -> Clip {
        let ch = Channel::translation(
            0,
            Interpolation::Linear,
            vec![0.0, duration],
            &[Vec3::ZERO, Vec3::X],
        )
        .unwrap();
        Clip::new(name, vec![ch], 1).unwrap()
    }

    fn lib() -> Vec<Clip> {
        vec![clip("a", 1.0), clip("b", 2.0), clip("c", 0.5)]
    }

    #[test]
    fn play_advances_loops_and_finishes() {
        let clips = lib();
        let mut p = AnimationPlayer::new();
        p.layer_mut(0).unwrap().play(0, true, 1.0);
        p.advance(0.25, &clips);
        let cur = p.layer(0).unwrap().current().unwrap();
        assert_eq!(cur.time, 0.25);
        assert_eq!(cur.prev_time, 0.0);
        assert_eq!(cur.last_delta, 0.25);
        // Looping wraps exactly at the length.
        p.advance(0.75, &clips);
        assert_eq!(p.layer(0).unwrap().current().unwrap().time, 0.0);
        assert!(p.is_playing(&clips));
        // Non-looping holds the end and reports finished.
        p.layer_mut(0).unwrap().play(1, false, 2.0);
        p.advance(5.0, &clips);
        let cur = p.layer(0).unwrap().current().unwrap();
        assert_eq!(cur.time, 2.0);
        assert!(cur.finished(2.0));
        assert!(!p.is_playing(&clips));
        p.advance(1.0, &clips);
        assert_eq!(p.layer(0).unwrap().current().unwrap().last_delta, 0.0);
        // Reverse playback finishes at 0.
        p.layer_mut(0).unwrap().play(1, false, -1.0);
        p.layer_mut(0).unwrap().current_mut().unwrap().time = 1.0;
        p.advance(3.0, &clips);
        assert_eq!(p.layer(0).unwrap().current().unwrap().time, 0.0);
        assert!(!p.is_playing(&clips));
        // So does a forward clip advanced with a negative step (a negative global speed),
        // and crossfades still progress.
        p.layer_mut(0).unwrap().play(1, false, 1.0);
        p.layer_mut(0).unwrap().current_mut().unwrap().time = 1.5;
        p.layer_mut(0).unwrap().crossfade(0, 1.0, false, 1.0);
        p.layer_mut(0).unwrap().current_mut().unwrap().time = 0.75;
        p.advance(-0.5, &clips);
        let layer = p.layer(0).unwrap();
        assert_eq!(layer.current().unwrap().time, 0.25);
        assert!(layer.current().unwrap().reversed);
        assert!((layer.current().unwrap().weight - 0.5).abs() < 1e-6);
        p.advance(-1.0, &clips);
        let cur = p.layer(0).unwrap().current().unwrap();
        assert_eq!(cur.time, 0.0);
        assert!(cur.finished(1.0));
        p.advance(-1.0, &clips);
        assert_eq!(p.layer(0).unwrap().current().unwrap().last_delta, 0.0);
    }

    #[test]
    fn reversed_non_looping_clips_start_at_their_end() {
        let clips = lib();
        let mut p = AnimationPlayer::new();
        p.layer_mut(0).unwrap().play(1, false, 1.0);
        p.advance(-0.5, &clips);
        let cur = p.layer(0).unwrap().current().unwrap();
        assert_eq!(cur.prev_time, 2.0);
        assert_eq!(cur.time, 1.5);
        assert!(p.is_playing(&clips));
        // A clip with negative speed advanced forwards behaves the same.
        p.layer_mut(0).unwrap().play(1, false, -1.0);
        p.advance(0.25, &clips);
        assert_eq!(p.layer(0).unwrap().current().unwrap().time, 1.75);
    }

    #[test]
    fn crossfading_into_a_finished_clip_restarts_it() {
        let clips = lib();
        let mut p = AnimationPlayer::new();
        p.layer_mut(0).unwrap().play(0, false, 1.0);
        p.advance(2.0, &clips);
        assert!(!p.is_playing(&clips));
        p.layer_mut(0).unwrap().crossfade(0, 0.2, false, 1.0);
        assert!(p.layer(0).unwrap().is_fading());
        assert_eq!(p.layer(0).unwrap().current().unwrap().time, 0.0);
        p.advance(0.1, &clips);
        assert!(p.is_playing(&clips));
    }

    #[test]
    fn crossfading_every_frame_completes_and_resumes_fading_clips() {
        let clips = lib();
        let mut p = AnimationPlayer::new();
        p.layer_mut(0).unwrap().play(0, true, 1.0);
        // "Hold W": request the same crossfade every frame for one second.
        for _ in 0..60 {
            p.layer_mut(0).unwrap().crossfade(1, 0.25, true, 1.0);
            p.advance(1.0 / 60.0, &clips);
        }
        let layer = p.layer(0).unwrap();
        assert!(!layer.is_fading());
        assert_eq!(layer.playbacks().count(), 1);
        let cur = layer.current().unwrap();
        assert_eq!((cur.clip, cur.weight), (1, 1.0));
        assert!(
            (cur.time - 1.0).abs() < 1e-3,
            "kept advancing: {}",
            cur.time
        );

        // Release W halfway through a fade back: the fading-out clip is resumed, keeping its
        // time and weight, and the weights still sum to one.
        p.layer_mut(0).unwrap().crossfade(0, 0.5, true, 1.0);
        p.advance(0.1, &clips);
        let walk_time = p.layer(0).unwrap().playbacks().next().unwrap().time;
        p.layer_mut(0).unwrap().crossfade(1, 0.5, true, 1.0);
        let layer = p.layer(0).unwrap();
        let cur = layer.current().unwrap();
        assert_eq!(cur.clip, 1);
        assert_eq!(cur.time, walk_time, "resumed, not restarted");
        assert!((cur.weight - 0.8).abs() < 1e-5);
        assert!((layer.total_weight() - 1.0).abs() < 1e-5);
        for _ in 0..10 {
            p.advance(0.02, &clips);
            assert!((p.layer(0).unwrap().total_weight() - 1.0).abs() < 1e-5);
        }
        p.advance(1.0, &clips);
        assert_eq!(p.layer(0).unwrap().playbacks().count(), 1);
    }

    #[test]
    fn restarting_crossfades_start_fresh_and_keep_the_total_weight() {
        let clips = lib();
        let mut p = AnimationPlayer::new();
        p.layer_mut(0).unwrap().play(0, true, 1.0);
        p.advance(0.4, &clips);
        // Re-entering the playing clip fades a fresh copy in over the old one.
        p.layer_mut(0).unwrap().crossfade_restart(0, 0.5, true, 1.0);
        let layer = p.layer(0).unwrap();
        assert_eq!(layer.playbacks().count(), 2);
        assert_eq!(layer.current().unwrap().time, 0.0);
        p.advance(0.25, &clips);
        let layer = p.layer(0).unwrap();
        assert!((layer.total_weight() - 1.0).abs() < 1e-5);
        assert_eq!(layer.current().unwrap().time, 0.25);
        // A clip fading out is not resumed either.
        p.layer_mut(0).unwrap().crossfade(1, 0.5, true, 1.0);
        p.advance(0.1, &clips);
        p.layer_mut(0).unwrap().crossfade_restart(0, 0.5, true, 1.0);
        let layer = p.layer(0).unwrap();
        assert_eq!(layer.current().unwrap().time, 0.0);
        assert!((layer.total_weight() - 1.0).abs() < 1e-5);
        p.advance(1.0, &clips);
        assert_eq!(p.layer(0).unwrap().playbacks().count(), 1);
        // Zero duration cuts.
        p.layer_mut(0)
            .unwrap()
            .crossfade_restart(2, 0.0, false, 1.0);
        assert_eq!(p.layer(0).unwrap().playbacks().count(), 1);
    }

    #[test]
    fn fade_out_masks_and_event_playbacks() {
        let clips = lib();
        let mut p = AnimationPlayer::new();
        let layer = p.layer_mut(0).unwrap();
        layer.play(0, true, 1.0);
        assert_eq!(layer.event_playback().unwrap().clip, 0);
        layer.crossfade(1, 1.0, true, 1.0);
        p.advance(0.4, &clips);
        // The fading-out clip still dominates (weight 0.6) and fires the events.
        assert_eq!(p.layer(0).unwrap().event_playback().unwrap().clip, 0);
        p.advance(0.2, &clips);
        assert_eq!(p.layer(0).unwrap().event_playback().unwrap().clip, 1);
        // A weightless layer fires nothing.
        p.layer_mut(0).unwrap().set_weight(0.0);
        assert!(p.layer(0).unwrap().event_playback().is_none());
        p.layer_mut(0).unwrap().set_weight(1.0);
        // Fading the layer out: weights drop to zero, then the layer is empty.
        p.layer_mut(0).unwrap().fade_out(0.5);
        p.advance(0.25, &clips);
        let w = p.layer(0).unwrap().total_weight();
        assert!((w - 0.5).abs() < 1e-5, "{w}");
        assert!(p.layer(0).unwrap().current().is_none());
        p.advance(0.5, &clips);
        assert_eq!(p.layer(0).unwrap().playbacks().count(), 0);
        p.layer_mut(0).unwrap().fade_out(0.0);
        // Masks.
        let layer = p.layer_mut(1).unwrap();
        assert!(layer.includes(5));
        layer.set_mask(Some(vec![false, true]));
        assert!(layer.includes(1) && !layer.includes(0) && !layer.includes(7));
        assert_eq!(layer.mask(), Some(&[false, true][..]));
        layer.set_mask(None);
        assert!(layer.includes(0));
    }

    #[test]
    fn crossfade_weights_sum_to_one() {
        let clips = lib();
        let mut p = AnimationPlayer::new();
        let layer = p.layer_mut(0).unwrap();
        layer.play(0, true, 1.0);
        layer.crossfade(1, 1.0, true, 1.0);
        let mut steps = 0;
        while p.layer(0).unwrap().is_fading() {
            p.advance(0.1, &clips);
            let total = p.layer(0).unwrap().total_weight();
            assert!((total - 1.0).abs() < 1e-5, "step {steps}: {total}");
            steps += 1;
            if steps == 4 {
                // Interrupt the running fade with a third clip.
                p.layer_mut(0).unwrap().crossfade(2, 0.5, true, 1.0);
                let total = p.layer(0).unwrap().total_weight();
                assert!((total - 1.0).abs() < 1e-5);
                assert_eq!(p.layer(0).unwrap().playbacks().count(), 3);
            }
            assert!(steps < 100);
        }
        let layer = p.layer(0).unwrap();
        assert_eq!(layer.playbacks().count(), 1);
        assert_eq!(layer.current().unwrap().clip, 2);
        assert_eq!(layer.current().unwrap().weight, 1.0);
    }

    #[test]
    fn crossfade_from_nothing_fades_in_and_zero_duration_cuts() {
        let clips = lib();
        let mut p = AnimationPlayer::new();
        p.layer_mut(0).unwrap().crossfade(0, 1.0, true, 1.0);
        p.advance(0.5, &clips);
        let w = p.layer(0).unwrap().total_weight();
        assert!((w - 0.5).abs() < 1e-6, "{w}");
        p.layer_mut(0).unwrap().crossfade(1, 0.0, true, 1.0);
        assert!(!p.layer(0).unwrap().is_fading());
        assert_eq!(p.layer(0).unwrap().total_weight(), 1.0);
        // Crossfading into the clip already playing keeps its time.
        p.advance(0.5, &clips);
        p.layer_mut(0).unwrap().crossfade(1, 0.3, false, 2.0);
        let cur = p.layer(0).unwrap().current().unwrap();
        assert_eq!(cur.time, 0.5);
        assert!(!cur.looping);
        assert_eq!(cur.speed, 2.0);
        assert!(!p.layer(0).unwrap().is_fading());
    }

    #[test]
    fn many_interrupted_fades_stay_bounded_and_normalized() {
        let clips = lib();
        let mut p = AnimationPlayer::new();
        p.layer_mut(0).unwrap().play(0, true, 1.0);
        for i in 0..50 {
            p.layer_mut(0).unwrap().crossfade(i % 3, 10.0, true, 1.0);
            p.advance(0.01, &clips);
            let layer = p.layer(0).unwrap();
            assert!(layer.playbacks().count() <= MAX_FADING + 1);
            assert!((layer.total_weight() - 1.0).abs() < 1e-4);
        }
    }

    #[test]
    fn layers_are_bounded_and_sanitized() {
        let clips = lib();
        let mut p = AnimationPlayer::new();
        assert!(p.layer_mut(SLOT_LAYER_BASE + MAX_SLOT_LAYERS).is_none());
        assert!(is_slot_layer(SLOT_LAYER_BASE) && !is_slot_layer(MAX_LAYERS - 1));
        assert!(p.layer_mut(SLOT_LAYER_BASE + MAX_SLOT_LAYERS - 1).is_some());
        p.stop_all();
        let mut p = AnimationPlayer::new();
        let top = p.layer_mut(MAX_LAYERS - 1).unwrap();
        top.set_weight(f32::NAN);
        assert_eq!(top.weight(), 1.0);
        top.set_weight(3.0);
        assert_eq!(top.weight(), 1.0);
        top.set_weight(-1.0);
        assert_eq!(top.weight(), 0.0);
        top.set_mode(BlendMode::Additive);
        assert_eq!(p.layers().len(), MAX_LAYERS);
        // A clip index missing from the library is dropped instead of panicking.
        p.layer_mut(1).unwrap().play(42, true, f32::INFINITY);
        assert_eq!(p.layer(1).unwrap().current().unwrap().speed, 1.0);
        p.advance(0.1, &clips);
        assert!(p.layer(1).unwrap().current().is_none());
        p.layer_mut(0).unwrap().play(0, true, 1.0);
        p.stop_all();
        assert!(p.layers().iter().all(|l| l.current().is_none()));
        assert_eq!(BlendMode::from_name("Additive"), Some(BlendMode::Additive));
        assert_eq!(BlendMode::from_name("x"), None);
        assert_eq!(BlendMode::Override.name(), "override");
    }
}
