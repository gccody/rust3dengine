//! Particle trails and ribbons: what a frame tells the renderer about them, and the CPU
//! expansion of a trail into a camera-facing strip.
//!
//! A trail is a polyline the runtime recorded (a particle's past positions, or a ribbon
//! through an emitter's particles); only the camera knows which way the strip must face,
//! so the renderer widens each polyline here every frame: at every point the strip spreads
//! sideways, perpendicular to both the polyline and the direction to the eye, by the
//! point's width. Each point becomes two vertices and each segment two triangles of one
//! indexed draw per batch, drawn in the particle pass with the particle shading (soft
//! fade, optional lighting, fog, additive or alpha blending).
//!
//! The expansion is plain CPU code so its geometry is unit tested without a GPU; the GPU
//! side lives in `renderer/trails.rs`.

use glam::{Vec3, Vec4};

use crate::frame::TextureHandle;
use crate::particles::{MAX_SOFT_DISTANCE, ParticleBlendMode};

/// Most trail points expanded per frame; the rest are skipped (logged once).
pub const MAX_TRAIL_POINTS_PER_FRAME: usize = 1 << 19;
/// Largest strip width accepted (world units).
const MAX_WIDTH: f32 = 1.0e4;

/// One point of a trail, in world space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrailPoint {
    /// Position on the trail's centre line.
    pub position: Vec3,
    /// Strip width at this point (world units; 0 pinches the strip).
    pub width: f32,
    /// Linear RGBA colour (HDR allowed); alpha is coverage.
    pub color: Vec4,
    /// Texture coordinate along the trail.
    pub u: f32,
}

impl Default for TrailPoint {
    fn default() -> Self {
        Self {
            position: Vec3::ZERO,
            width: 0.1,
            color: Vec4::ONE,
            u: 0.0,
        }
    }
}

impl TrailPoint {
    /// Whether the point can be drawn (finite position, width and colour).
    #[must_use]
    pub fn is_drawable(&self) -> bool {
        self.position.is_finite()
            && self.width.is_finite()
            && self.width >= 0.0
            && self.color.is_finite()
            && self.u.is_finite()
    }
}

/// One trail: `FrameDesc::trail_points[first .. first + count]`, head first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TrailStrip {
    /// First point.
    pub first: u32,
    /// Number of points (ranges outside the slice are clipped; fewer than two drawable
    /// points draw nothing).
    pub count: u32,
}

impl TrailStrip {
    /// The strip's points within `all` (clipped to the slice).
    #[must_use]
    pub fn points<'a>(&self, all: &'a [TrailPoint]) -> &'a [TrailPoint] {
        let start = (self.first as usize).min(all.len());
        let end = start.saturating_add(self.count as usize).min(all.len());
        &all[start..end]
    }
}

/// The trails of one emitter: `FrameDesc::trail_strips[first .. first + count]`, sharing
/// a texture, blend mode and shading.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrailBatch {
    /// sRGB colour texture (U along the trail, repeating; V across). `None` draws a
    /// strip with soft edges.
    pub texture: Option<TextureHandle>,
    /// Additive or alpha blending (alpha batches sort their strips back to front).
    pub blend: ParticleBlendMode,
    /// First strip.
    pub first: u32,
    /// Number of strips.
    pub count: u32,
    /// Soft fade distance in front of opaque geometry (see `ParticleBatch`).
    pub soft_distance: f32,
    /// How much scene light shades the strip (0 emissive … 1 lit).
    pub lit: f32,
}

impl Default for TrailBatch {
    fn default() -> Self {
        Self {
            texture: None,
            blend: ParticleBlendMode::Additive,
            first: 0,
            count: 0,
            soft_distance: 0.0,
            lit: 0.0,
        }
    }
}

impl TrailBatch {
    /// The batch's strips within `all` (clipped to the slice).
    #[must_use]
    pub fn strips<'a>(&self, all: &'a [TrailStrip]) -> &'a [TrailStrip] {
        let start = (self.first as usize).min(all.len());
        let end = start.saturating_add(self.count as usize).min(all.len());
        &all[start..end]
    }

    /// `(soft distance, lit)` sanitized like `ParticleBatch::shading`.
    #[must_use]
    pub fn shading(&self) -> (f32, f32) {
        let finite = |v: f32| if v.is_finite() { v } else { 0.0 };
        (
            finite(self.soft_distance).clamp(0.0, MAX_SOFT_DISTANCE),
            finite(self.lit).clamp(0.0, 1.0),
        )
    }
}

/// One expanded strip vertex.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StripVertex {
    /// World position (already offset sideways).
    pub position: Vec3,
    /// -0.5 on the left edge, 0.5 on the right.
    pub across: f32,
    /// The point's colour.
    pub color: Vec4,
    /// Texture coordinate along the trail.
    pub u: f32,
}

/// Where the strip faces: the eye position of a perspective camera, or the view direction
/// of an orthographic one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Facing {
    /// Perspective: towards this eye position.
    Eye(Vec3),
    /// Orthographic: against this forward direction.
    Forward(Vec3),
}

impl Facing {
    fn to_viewer(self, p: Vec3) -> Vec3 {
        match self {
            Self::Eye(eye) => eye - p,
            Self::Forward(f) => -f,
        }
    }
}

/// A unit vector perpendicular to `v` (any one).
fn any_perpendicular(v: Vec3) -> Vec3 {
    let other = if v.x.abs() < 0.9 { Vec3::X } else { Vec3::Y };
    v.cross(other).try_normalize().unwrap_or(Vec3::X)
}

/// Expands the drawable points of one trail into a camera-facing strip: two vertices per
/// point pushed to `out`, returns how many points were used (0 or at least 2). Points that
/// are not drawable or repeat the previous position are skipped; the side direction keeps
/// its orientation from point to point so the strip never twists through itself, and
/// where the trail points straight at the viewer the previous side is kept.
pub fn expand_strip(points: &[TrailPoint], facing: Facing, out: &mut Vec<StripVertex>) -> usize {
    let start = out.len();
    let used = expand_strip_with(points, facing, |left, right| {
        out.push(left);
        out.push(right);
    });
    if used < 2 {
        out.truncate(start);
        return 0;
    }
    used
}

/// [`expand_strip`] handing each point's left and right vertex to `emit` instead of
/// pushing them (the renderer writes them straight into its upload slots). Returns how
/// many points were emitted, which can be 1 (the caller drops such a strip).
pub fn expand_strip_with(
    points: &[TrailPoint],
    facing: Facing,
    mut emit: impl FnMut(StripVertex, StripVertex),
) -> usize {
    let mut used = 0usize;
    let mut prev_pos: Option<Vec3> = None;
    let mut prev_side: Option<Vec3> = None;
    // Walk the drawable, de-duplicated points with a one-point look-ahead.
    let mut iter = points
        .iter()
        .filter(|p| p.is_drawable())
        .copied()
        .peekable();
    let mut last_kept: Option<Vec3> = None;
    while let Some(p) = iter.next() {
        if last_kept.is_some_and(|q| q.distance_squared(p.position) < 1e-12) {
            continue;
        }
        last_kept = Some(p.position);
        // The next distinct point, for the tangent.
        let next = loop {
            match iter.peek() {
                Some(n) if n.position.distance_squared(p.position) < 1e-12 => {
                    iter.next();
                }
                Some(n) => break Some(n.position),
                None => break None,
            }
        };
        let tangent = match (prev_pos, next) {
            (Some(a), Some(b)) => b - a,
            (None, Some(b)) => b - p.position,
            (Some(a), None) => p.position - a,
            (None, None) => Vec3::ZERO,
        };
        let to_viewer = facing.to_viewer(p.position);
        let mut side = tangent
            .cross(to_viewer)
            .try_normalize()
            .or(prev_side)
            .unwrap_or_else(|| any_perpendicular(tangent));
        if let Some(prev) = prev_side
            && side.dot(prev) < 0.0
        {
            side = -side;
        }
        prev_side = Some(side);
        prev_pos = Some(p.position);
        let half = side * (p.width.min(MAX_WIDTH) * 0.5);
        emit(
            StripVertex {
                position: p.position - half,
                across: -0.5,
                color: p.color,
                u: p.u,
            },
            StripVertex {
                position: p.position + half,
                across: 0.5,
                color: p.color,
                u: p.u,
            },
        );
        used += 1;
    }
    used
}

/// Appends the indices of a strip of `points` points whose first vertex is `base` (two
/// triangles per segment).
pub fn strip_indices(base: u32, points: usize, out: &mut Vec<u32>) {
    for i in 0..points.saturating_sub(1) as u32 {
        let (l0, r0, l1, r1) = (
            base + 2 * i,
            base + 2 * i + 1,
            base + 2 * i + 2,
            base + 2 * i + 3,
        );
        out.extend_from_slice(&[l0, r0, r1, l0, r1, l1]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(x: f32, z: f32) -> TrailPoint {
        TrailPoint {
            position: Vec3::new(x, 0.0, z),
            width: 1.0,
            ..TrailPoint::default()
        }
    }

    #[test]
    fn strips_face_the_viewer_and_have_the_width() {
        // A trail along +X seen from above: the strip spreads along Z.
        let pts = [pt(0.0, 0.0), pt(1.0, 0.0), pt(2.0, 0.0)];
        let mut out = Vec::new();
        let used = expand_strip(&pts, Facing::Eye(Vec3::new(1.0, 10.0, 0.0)), &mut out);
        assert_eq!(used, 3);
        assert_eq!(out.len(), 6);
        for pair in out.chunks(2) {
            let d = pair[1].position - pair[0].position;
            assert!((d.length() - 1.0).abs() < 1e-5, "width 1: {d}");
            assert!(d.x.abs() < 1e-5 && d.y.abs() < 1e-5, "spread along z: {d}");
            assert_eq!((pair[0].across, pair[1].across), (-0.5, 0.5));
        }
        let mut idx = Vec::new();
        strip_indices(10, used, &mut idx);
        assert_eq!(idx, vec![10, 11, 13, 10, 13, 12, 12, 13, 15, 12, 15, 14]);
        // Orthographic facing gives the same strip.
        let mut ortho = Vec::new();
        expand_strip(&pts, Facing::Forward(Vec3::NEG_Y), &mut ortho);
        for (a, b) in out.iter().zip(&ortho) {
            assert!(a.position.abs_diff_eq(b.position, 1e-5));
        }
    }

    #[test]
    fn bad_and_repeated_points_are_skipped() {
        let mut nan = pt(5.0, 0.0);
        nan.position.y = f32::NAN;
        let mut wide = pt(3.0, 0.0);
        wide.width = f32::INFINITY;
        let pts = [
            pt(0.0, 0.0),
            pt(0.0, 0.0),
            nan,
            pt(1.0, 0.0),
            wide,
            pt(2.0, 0.0),
        ];
        let mut out = Vec::new();
        assert_eq!(
            expand_strip(&pts, Facing::Eye(Vec3::new(0.0, 10.0, 0.0)), &mut out),
            3
        );
        assert!(out.iter().all(|v| v.position.is_finite()));
        // Fewer than two usable points draw nothing and leave the output untouched.
        let mut out = vec![StripVertex {
            position: Vec3::ONE,
            across: 0.0,
            color: Vec4::ONE,
            u: 0.0,
        }];
        assert_eq!(
            expand_strip(&[pt(0.0, 0.0), nan], Facing::Eye(Vec3::Y), &mut out),
            0
        );
        assert_eq!(out.len(), 1);
        let mut idx = Vec::new();
        strip_indices(0, 1, &mut idx);
        assert!(idx.is_empty());
    }

    #[test]
    fn strips_do_not_twist_when_seen_end_on() {
        // A zig-zag trail; the middle segment points straight at the eye.
        let eye = Vec3::new(1.0, 0.0, 100.0);
        let pts = [
            pt(0.0, 0.0),
            TrailPoint {
                position: Vec3::new(1.0, 0.0, 0.0),
                ..pt(0.0, 0.0)
            },
            TrailPoint {
                position: Vec3::new(1.0, 0.0, 5.0),
                ..pt(0.0, 0.0)
            },
            pt(2.0, 5.0),
        ];
        let mut out = Vec::new();
        assert_eq!(expand_strip(&pts, Facing::Eye(eye), &mut out), 4);
        let sides: Vec<Vec3> = out
            .chunks(2)
            .map(|p| (p[1].position - p[0].position).normalize())
            .collect();
        for w in sides.windows(2) {
            assert!(w[0].dot(w[1]) >= 0.0, "no flip: {w:?}");
        }
    }

    #[test]
    fn ranges_clip_and_shading_sanitizes() {
        let pts = [TrailPoint::default(); 3];
        assert_eq!(TrailStrip { first: 2, count: 9 }.points(&pts).len(), 1);
        assert!(
            TrailStrip {
                first: 9,
                count: u32::MAX
            }
            .points(&pts)
            .is_empty()
        );
        let strips = [TrailStrip::default(); 2];
        let b = TrailBatch {
            first: 1,
            count: 5,
            soft_distance: f32::NAN,
            lit: 7.0,
            ..TrailBatch::default()
        };
        assert_eq!(b.strips(&strips).len(), 1);
        assert_eq!(b.shading(), (0.0, 1.0));
    }
}
