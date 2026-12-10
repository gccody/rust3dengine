//! The [`Lod`] component (level of detail) and the level selection rule.
//!
//! Distant objects cover few pixels, so drawing their full-detail mesh wastes vertex work
//! and causes shimmering. A `Lod` component lists coarser meshes for an entity's
//! [`MeshRenderer`](crate::MeshRenderer) together with the *screen size* below which each
//! one takes over. Screen size is the fraction of the view's height covered by the mesh's
//! bounding sphere (1 = as tall as the screen), so thresholds do not depend on resolution.
//!
//! Selection ([`Lod::select`]) is plain math, kept here so the renderer bridge, the editor
//! and tests share it without a GPU. Switching levels exactly at a threshold would make an
//! object hovering around it flicker between two meshes every frame ("popping"), so the
//! rule has **hysteresis**: an object only switches back to a *finer* level once its screen
//! size exceeds the threshold by `hysteresis` (10 % by default). The renderer bridge keeps
//! the previous choice per entity and view.
//!
//! A switch still swaps one mesh for another in a single frame, which reads as a pop on
//! large objects. With `fade_time` above 0 the live view **cross-fades** instead: for that
//! long both levels draw, the new one dithered in and the old one dithered out over
//! complementary pixels (a screen-door fade, so both stay opaque and depth-correct, with no
//! transparency sorting). Screenshots and other offscreen captures switch instantly.
//!
//! Reflection probes and irradiance captures look at the scene from elsewhere than the
//! camera, so they choose their own levels: [`Lod::capture_range`] turns the thresholds
//! into the distances from a 90° cube face at which each level is drawn.

use serde::{Deserialize, Serialize};

use crate::components::MeshSource;

/// Levels beyond this many (after LOD 0) are ignored.
pub const MAX_LOD_LEVELS: usize = 8;
/// Default [`Lod::fade_time`] (seconds): short enough that the two levels are rarely seen
/// together, long enough to hide the switch.
pub const DEFAULT_LOD_FADE_TIME: f32 = 0.25;
/// Longest [`Lod::fade_time`] honoured (seconds).
pub const MAX_LOD_FADE_TIME: f32 = 5.0;

/// One coarser mesh of a [`Lod`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LodLevel {
    /// The mesh drawn at this level (the mesh renderer's material applies).
    pub mesh: MeshSource,
    /// This level is used while the object's screen size is below this value.
    pub screen_size: f32,
}

impl Default for LodLevel {
    fn default() -> Self {
        Self {
            mesh: MeshSource::default(),
            screen_size: 0.25,
        }
    }
}

/// Level of detail for the entity's mesh renderer: its own mesh is LOD 0, `levels` are
/// coarser replacements used as the object gets smaller on screen, and it can be culled
/// when tiny or far away.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Lod {
    /// Coarser meshes, finest first, with decreasing screen sizes.
    pub levels: Vec<LodLevel>,
    /// Below this screen size nothing is drawn (0 = never culled by size).
    pub cull_screen_size: f32,
    /// Beyond this distance from the camera nothing is drawn (m; 0 = no limit).
    pub cull_distance: f32,
    /// How far (as a fraction) the screen size must rise past a threshold before a finer
    /// level comes back; prevents flickering at the boundary.
    pub hysteresis: f32,
    /// Always draw this level (0 = the mesh renderer's own mesh), e.g. to inspect one in
    /// the editor; `None` selects automatically.
    pub force_level: Option<u32>,
    /// Seconds a level switch cross-fades over in the live view (0 = switch instantly).
    pub fade_time: f32,
}

impl Default for Lod {
    fn default() -> Self {
        Self {
            levels: Vec::new(),
            cull_screen_size: 0.0,
            cull_distance: 0.0,
            hysteresis: 0.1,
            force_level: None,
            fade_time: DEFAULT_LOD_FADE_TIME,
        }
    }
}

/// What a [`Lod`] draws this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LodChoice {
    /// Draw this level: 0 is the mesh renderer's mesh, `i` is `levels[i - 1]`.
    Level(usize),
    /// Draw nothing.
    Culled,
}

impl LodChoice {
    /// Position on the detail scale: levels in order, culled last.
    fn rank(self, levels: usize) -> usize {
        match self {
            Self::Level(i) => i.min(levels),
            Self::Culled => levels + 1,
        }
    }
}

impl Lod {
    /// Number of usable coarser levels (at most [`MAX_LOD_LEVELS`]).
    #[must_use]
    pub fn level_count(&self) -> usize {
        self.levels.len().min(MAX_LOD_LEVELS)
    }

    /// The mesh of level `i` (0 is `lod0`, the mesh renderer's own mesh).
    #[must_use]
    pub fn mesh<'a>(&'a self, i: usize, lod0: &'a MeshSource) -> Option<&'a MeshSource> {
        match i {
            0 => Some(lod0),
            _ if i <= self.level_count() => self.levels.get(i - 1).map(|l| &l.mesh),
            _ => None,
        }
    }

    /// Sanitized hysteresis fraction in `0..=1`.
    #[must_use]
    pub fn hysteresis_clamped(&self) -> f32 {
        if self.hysteresis.is_finite() {
            self.hysteresis.clamp(0.0, 1.0)
        } else {
            0.1
        }
    }

    /// Sanitized cross-fade time in seconds, `0..=MAX_LOD_FADE_TIME` (non-finite = 0).
    #[must_use]
    pub fn fade_time_clamped(&self) -> f32 {
        if self.fade_time.is_finite() {
            self.fade_time.clamp(0.0, MAX_LOD_FADE_TIME)
        } else {
            0.0
        }
    }

    /// Threshold `b` (0-based) between choice rank `b` and `b + 1`: the level screen sizes,
    /// then the cull size. Non-finite or negative values count as 0, and each threshold is
    /// capped by the previous one, so the sequence never increases.
    fn threshold(&self, b: usize) -> f32 {
        let clean = |v: f32| if v.is_finite() { v.max(0.0) } else { 0.0 };
        let mut cap = f32::INFINITY;
        for (i, level) in self.levels.iter().take(self.level_count()).enumerate() {
            cap = cap.min(clean(level.screen_size));
            if i == b {
                return cap;
            }
        }
        cap.min(clean(self.cull_screen_size))
    }

    /// Chooses what to draw for an object with the given screen size (fraction of the view
    /// height its bounding sphere covers) at `distance` metres from the camera, given what
    /// was drawn last frame (`None` for the first frame, which switches without hysteresis).
    #[must_use]
    pub fn select(
        &self,
        screen_size: f32,
        distance: f32,
        previous: Option<LodChoice>,
    ) -> LodChoice {
        let levels = self.level_count();
        if let Some(forced) = self.force_level {
            return LodChoice::Level((forced as usize).min(levels));
        }
        let size = if screen_size.is_nan() {
            0.0
        } else {
            screen_size.max(0.0)
        };
        let h = 1.0 + self.hysteresis_clamped();
        let prev_rank = previous.map(|p| p.rank(levels));
        // Distance culling, with the same hysteresis when coming back into range.
        if self.cull_distance.is_finite() && self.cull_distance > 0.0 && distance.is_finite() {
            let limit = if previous == Some(LodChoice::Culled) {
                self.cull_distance / h
            } else {
                self.cull_distance
            };
            if distance > limit {
                return LodChoice::Culled;
            }
        }
        // Count the thresholds the size is below. Thresholds that lead to a finer level
        // than last frame's need the size to exceed them by the hysteresis.
        let mut rank = 0;
        for b in 0..=levels {
            let mut threshold = self.threshold(b);
            if prev_rank.is_some_and(|p| b < p) {
                threshold *= h;
            }
            if size < threshold {
                rank = b + 1;
            } else {
                break;
            }
        }
        if rank > levels {
            LodChoice::Culled
        } else {
            LodChoice::Level(rank)
        }
    }
}

impl Lod {
    /// The distances from a 90° view (a reflection probe's or irradiance capture's cube
    /// face) at which [`Self::select`] picks `level` (0 is the mesh renderer's own mesh) for
    /// an object whose bounding sphere has radius `radius`, without hysteresis: `[near,
    /// far)` in metres from the sphere's centre. Such a view sees the sphere at screen size
    /// `radius / distance` (infinite inside it). The ranges of consecutive levels meet, and
    /// `cull_distance` and `cull_screen_size` end the last; a level that is never picked
    /// (beyond the level count, or not the forced one) gets an empty range at infinity. A
    /// radius that is not finite or not positive counts as 0 (the coarsest level, like
    /// [`Self::select`] measuring a size of 0).
    #[must_use]
    pub fn capture_range(&self, level: usize, radius: f32) -> (f32, f32) {
        const NEVER: (f32, f32) = (f32::INFINITY, f32::INFINITY);
        let levels = self.level_count();
        if let Some(forced) = self.force_level {
            return if (forced as usize).min(levels) == level {
                (0.0, f32::INFINITY)
            } else {
                NEVER
            };
        }
        if level > levels {
            return NEVER;
        }
        let r = if radius.is_finite() && radius > 0.0 {
            radius
        } else {
            0.0
        };
        // Where the size crosses threshold `b`: below it beyond this distance.
        let boundary = |b: usize| {
            let t = self.threshold(b);
            if t > 0.0 { r.max(r / t) } else { f32::INFINITY }
        };
        let near = if level == 0 { 0.0 } else { boundary(level - 1) };
        let mut far = boundary(level);
        if self.cull_distance.is_finite() && self.cull_distance > 0.0 {
            far = far.min(self.cull_distance);
        }
        if near >= far { NEVER } else { (near, far) }
    }

    /// The screen sizes `[from, below)` at which [`Self::select`] picks `choice` again when
    /// it was the previous frame's (distance culling aside: a level also needs the
    /// distance within `cull_distance`, and `Culled` stays culled beyond `cull_distance`
    /// over one plus the hysteresis at any size). Sizes as `select` sanitizes them (never
    /// negative or NaN). A forced level is picked at every size, anything else at none.
    ///
    /// The render bridge uses it to tell how far a camera may move before an object's
    /// level of detail could change, and skips choosing it again until then.
    #[must_use]
    pub fn kept_sizes(&self, choice: LodChoice) -> (f32, f32) {
        let levels = self.level_count();
        if let Some(forced) = self.force_level {
            return if choice == LodChoice::Level((forced as usize).min(levels)) {
                (f32::NEG_INFINITY, f32::INFINITY)
            } else {
                (f32::INFINITY, f32::INFINITY)
            };
        }
        let rank = choice.rank(levels);
        let h = 1.0 + self.hysteresis_clamped();
        // `select` counts the thresholds the size is below; those leading to a finer level
        // than `choice` need the size to exceed them by the hysteresis. They never
        // increase, so `rank` is chosen exactly between these two.
        let from = if rank <= levels {
            self.threshold(rank)
        } else {
            f32::NEG_INFINITY
        };
        let below = if rank > 0 {
            self.threshold(rank - 1) * h
        } else {
            f32::INFINITY
        };
        (from, below)
    }
}

/// Suffix rule for level-of-detail meshes in imported models: a node named `<base>_LOD<n>`
/// (case-insensitive `lod`, `n` decimal) is level `n` of `<base>`. Returns `(base, n)`.
#[must_use]
pub fn parse_lod_suffix(name: &str) -> Option<(&str, u32)> {
    let idx = name.rfind('_')?;
    let (base, suffix) = (&name[..idx], &name[idx + 1..]);
    let digits = suffix.get(3..)?;
    if base.is_empty()
        || !suffix.get(..3)?.eq_ignore_ascii_case("lod")
        || digits.is_empty()
        || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some((base, digits.parse().ok()?))
}

/// Default screen size of imported level `n` (n ≥ 1): each level takes over at half the
/// size of the previous one (0.5, 0.25, 0.125, ...).
#[must_use]
pub fn default_screen_size(n: usize) -> f32 {
    0.5f32.powi(n.clamp(1, 30) as i32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::Primitive;

    fn lod(sizes: &[f32], cull: f32) -> Lod {
        Lod {
            levels: sizes
                .iter()
                .map(|&s| LodLevel {
                    mesh: MeshSource::Primitive(Primitive::Cube),
                    screen_size: s,
                })
                .collect(),
            cull_screen_size: cull,
            ..Lod::default()
        }
    }

    #[test]
    fn kept_sizes_are_where_the_selection_stands() {
        let cases = [
            lod(&[0.5, 0.25], 0.0),
            lod(&[0.5, 0.25], 0.05),
            lod(&[0.4, 0.4, 0.1], 0.02),
            Lod {
                hysteresis: 0.5,
                ..lod(&[2.0, 0.5], 0.01)
            },
            Lod {
                force_level: Some(1),
                ..lod(&[0.5, 0.25], 0.05)
            },
        ];
        for l in &cases {
            for choice in (0..=l.level_count())
                .map(LodChoice::Level)
                .chain([LodChoice::Culled])
            {
                let (from, below) = l.kept_sizes(choice);
                for step in 0..3000 {
                    let size = step as f32 * 0.001;
                    let kept = l.select(size, 1.0, Some(choice)) == choice;
                    assert_eq!(
                        kept,
                        size >= from && size < below,
                        "{l:?} {choice:?} at {size}: [{from}, {below})"
                    );
                }
            }
        }
    }

    #[test]
    fn capture_ranges_agree_with_the_selection_at_90_degrees() {
        // A 90° view sees a sphere of radius r at distance d at size r / d.
        let size = |r: f32, d: f32| if d <= r { f32::INFINITY } else { r / d };
        let cases = [
            lod(&[0.5, 0.25], 0.0),
            lod(&[0.5, 0.25], 0.05),
            lod(&[0.4, 0.4, 0.1], 0.02),
            // Thresholds above 1 (inside the sphere is still the finest level).
            lod(&[2.0, 0.5], 0.0),
            Lod {
                cull_distance: 30.0,
                ..lod(&[0.5, 0.25], 0.01)
            },
        ];
        for l in &cases {
            for r in [0.5f32, 2.0, 7.3] {
                for step in 0..2000 {
                    let d = 0.0137 + step as f32 * 0.05173;
                    let chosen = l.select(size(r, d), d, None);
                    for level in 0..=l.level_count() + 1 {
                        let (near, far) = l.capture_range(level, r);
                        let inside = d >= near && d < far;
                        assert_eq!(
                            inside,
                            chosen == LodChoice::Level(level),
                            "{l:?} r {r} d {d} level {level}: {near}..{far}, chose {chosen:?}"
                        );
                    }
                }
            }
        }
        // A forced level covers every distance; the others none.
        let forced = Lod {
            force_level: Some(1),
            ..lod(&[0.5, 0.25], 0.05)
        };
        assert_eq!(forced.capture_range(1, 1.0), (0.0, f32::INFINITY));
        assert_eq!(forced.capture_range(0, 1.0).0, f32::INFINITY);
        // Bad radii count as 0: the coarsest level everywhere.
        let l = lod(&[0.5, 0.25], 0.0);
        assert_eq!(l.capture_range(2, f32::NAN), (0.0, f32::INFINITY));
        assert_eq!(l.capture_range(0, -1.0).0, f32::INFINITY);
    }

    #[test]
    fn selects_by_screen_size() {
        let l = lod(&[0.5, 0.25], 0.05);
        assert_eq!(l.select(1.0, 1.0, None), LodChoice::Level(0));
        assert_eq!(l.select(0.4, 1.0, None), LodChoice::Level(1));
        assert_eq!(l.select(0.1, 1.0, None), LodChoice::Level(2));
        assert_eq!(l.select(0.01, 1.0, None), LodChoice::Culled);
        assert_eq!(l.select(f32::NAN, 1.0, None), LodChoice::Culled);
        assert_eq!(l.select(f32::INFINITY, 1.0, None), LodChoice::Level(0));
        // Without a cull size nothing is ever culled by size.
        assert_eq!(lod(&[0.5], 0.0).select(0.0, 1.0, None), LodChoice::Level(1));
        // Without levels the mesh renderer's mesh is always drawn.
        assert_eq!(
            Lod::default().select(0.0001, 1e6, None),
            LodChoice::Level(0)
        );
    }

    #[test]
    fn fade_time_is_sanitized_and_defaults_for_old_scenes() {
        assert_eq!(Lod::default().fade_time_clamped(), DEFAULT_LOD_FADE_TIME);
        let at = |fade_time| {
            Lod {
                fade_time,
                ..Lod::default()
            }
            .fade_time_clamped()
        };
        assert_eq!(at(-1.0), 0.0);
        assert_eq!(at(f32::NAN), 0.0);
        assert_eq!(at(f32::INFINITY), 0.0);
        assert_eq!(at(60.0), MAX_LOD_FADE_TIME);
        // Scenes saved before cross-fades get the default.
        let old: Lod = ron::from_str("(cull_distance: 50.0)").unwrap();
        assert_eq!(old.fade_time, DEFAULT_LOD_FADE_TIME);
    }

    #[test]
    fn hysteresis_prevents_popping() {
        let l = lod(&[0.5, 0.25], 0.0);
        // Coarsening happens exactly at the threshold...
        assert_eq!(
            l.select(0.49, 1.0, Some(LodChoice::Level(0))),
            LodChoice::Level(1)
        );
        // ...but going back needs 10 % more.
        assert_eq!(
            l.select(0.52, 1.0, Some(LodChoice::Level(1))),
            LodChoice::Level(1)
        );
        assert_eq!(
            l.select(0.56, 1.0, Some(LodChoice::Level(1))),
            LodChoice::Level(0)
        );
        // An object oscillating around the threshold settles instead of flickering.
        let mut prev = None;
        let mut switches = 0;
        for i in 0..100 {
            let size = 0.5 + if i % 2 == 0 { 0.02 } else { -0.02 };
            let c = l.select(size, 1.0, prev);
            if prev.is_some_and(|p| p != c) {
                switches += 1;
            }
            prev = Some(c);
        }
        assert!(switches <= 1, "{switches} switches");
        // No hysteresis: switches both ways at the threshold.
        let strict = Lod {
            hysteresis: 0.0,
            ..l.clone()
        };
        assert_eq!(
            strict.select(0.51, 1.0, Some(LodChoice::Level(1))),
            LodChoice::Level(0)
        );
        // Jumping several levels at once still works.
        assert_eq!(
            l.select(2.0, 1.0, Some(LodChoice::Culled)),
            LodChoice::Level(0)
        );
    }

    #[test]
    fn distance_culling_with_hysteresis() {
        let l = Lod {
            cull_distance: 100.0,
            ..lod(&[0.5], 0.0)
        };
        assert_eq!(l.select(1.0, 99.0, None), LodChoice::Level(0));
        assert_eq!(l.select(1.0, 101.0, None), LodChoice::Culled);
        assert_eq!(
            l.select(1.0, 95.0, Some(LodChoice::Culled)),
            LodChoice::Culled,
            "comes back only well inside the range"
        );
        assert_eq!(
            l.select(1.0, 90.0, Some(LodChoice::Culled)),
            LodChoice::Level(0)
        );
        let garbage = Lod {
            cull_distance: f32::NAN,
            ..l
        };
        assert_eq!(garbage.select(1.0, 1e9, None), LodChoice::Level(0));
    }

    #[test]
    fn garbage_thresholds_are_sanitized() {
        // Increasing thresholds are capped to keep the order.
        let l = lod(&[0.2, 0.6], 0.1);
        assert_eq!(l.select(0.5, 1.0, None), LodChoice::Level(0));
        assert_eq!(l.select(0.15, 1.0, None), LodChoice::Level(2));
        assert_eq!(l.select(0.05, 1.0, None), LodChoice::Culled);
        // A non-finite threshold counts as 0: that level and everything after it is
        // never reached.
        let nan = lod(&[0.5, f32::NAN], 0.1);
        assert_eq!(nan.select(0.01, 1.0, None), LodChoice::Level(1));
        let mut many = lod(&[0.5; 20], 0.0);
        assert_eq!(many.level_count(), MAX_LOD_LEVELS);
        assert_eq!(
            many.select(0.0, 1.0, None),
            LodChoice::Level(MAX_LOD_LEVELS)
        );
        many.force_level = Some(1000);
        assert_eq!(
            many.select(1.0, 1.0, None),
            LodChoice::Level(MAX_LOD_LEVELS)
        );
        many.hysteresis = f32::NAN;
        assert_eq!(many.hysteresis_clamped(), 0.1);
    }

    #[test]
    fn meshes_by_level() {
        let l = lod(&[0.5], 0.0);
        let lod0 = MeshSource::Primitive(Primitive::Sphere);
        assert_eq!(l.mesh(0, &lod0), Some(&lod0));
        assert_eq!(
            l.mesh(1, &lod0),
            Some(&MeshSource::Primitive(Primitive::Cube))
        );
        assert_eq!(l.mesh(2, &lod0), None);
    }

    #[test]
    fn lod_suffixes() {
        assert_eq!(parse_lod_suffix("Rock_LOD0"), Some(("Rock", 0)));
        assert_eq!(parse_lod_suffix("big_tree_lod12"), Some(("big_tree", 12)));
        assert_eq!(parse_lod_suffix("Rock_Lod"), None);
        assert_eq!(parse_lod_suffix("_LOD1"), None);
        assert_eq!(parse_lod_suffix("RockLOD1"), None);
        assert_eq!(parse_lod_suffix("Rock_LOD1a"), None);
        assert_eq!(parse_lod_suffix("Rock_LODé"), None);
        assert_eq!(parse_lod_suffix("Rock_LOD99999999999"), None);
        assert_eq!(default_screen_size(1), 0.5);
        assert_eq!(default_screen_size(3), 0.125);
    }

    #[test]
    fn ron_round_trip() {
        let l = Lod {
            force_level: Some(1),
            cull_distance: 50.0,
            ..lod(&[0.5, 0.2], 0.01)
        };
        let text = ron::to_string(&l).unwrap();
        assert_eq!(ron::from_str::<Lod>(&text).unwrap(), l);
        let sparse: Lod = ron::from_str("(levels: [(screen_size: 0.3)])").unwrap();
        assert_eq!(sparse.levels[0].mesh, MeshSource::default());
        assert_eq!(sparse.hysteresis, 0.1);
    }
}
