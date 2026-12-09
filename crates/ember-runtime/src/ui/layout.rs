//! The UI layout pass: from components to rects.
//!
//! Every frame the runtime (and the editor, for any screen size it asks about) turns the UI
//! components of a world into a [`ComputedLayout`]: one [`UiNode`] per visible element with its
//! rect, transform, clip rect and group state, in draw order. Nothing is written back to the
//! world, so the pass is a pure function of the world, the screen size and the DPI scale
//! factor, and the editor can call it for any resolution without touching the scene.
//!
//! The model is uGUI's, in top-left-origin coordinates:
//!
//! * A canvas maps *canvas units* to pixels ([`canvas_scale`]); its rect is the whole screen
//!   (screen overlay) or its reference resolution (world space).
//! * An element's rect comes from its parent's rect, anchors, pivot, position and size
//!   ([`anchored_rect`]): the anchors pick a reference rect inside the parent, `size` is added
//!   to its extent and the pivot is placed `position` away from the pivot-weighted reference
//!   point. Rotation and scale are applied about the pivot afterwards and never affect layout.
//! * A [`UiLayout`] parent places its children itself from their minimum, preferred and
//!   flexible sizes (measured bottom-up: widths first, then heights for the assigned widths, so
//!   wrapped text gets the right height), and a [`UiContentFit`] resizes an element to its
//!   content.
//! * Widgets drive a few derived values without touching the world: a slider's fill and handle
//!   anchors, a toggle's checkmark visibility, a scroll view's content offset and the text shown
//!   by a text field.
//!
//! Entities that are not active in the hierarchy (an [`Inactive`] entity and its subtree) are
//! left out entirely: they are not laid out, drawn or hit, like in every other system.
//!
//! Determinism: canvases are processed in (sort order, entity id) order and children in
//! (z order, sibling order, entity id) order; maps are only used for lookups.

use std::collections::{HashMap, HashSet};

use ember_core::assets::AssetSource;
use ember_core::glam::{Affine2, Affine3A, Mat4, Quat, Vec2, Vec3, Vec4};
use ember_core::ui::{
    UiCanvas, UiContentFit, UiDropdown, UiFit, UiImage, UiLayout, UiLayoutElement, UiLayoutKind,
    UiRect, UiRenderMode, UiScaleMode, UiScrollView, UiSlider, UiSliderDirection, UiText,
    UiTextField, UiToggle,
};
use ember_core::world::Uid;
use ember_core::{EntityId, Inactive, Parent, SiblingOrder, World};
use ember_renderer::CameraDesc;
use serde::Serialize;

use super::clip::{ClipShape, HalfPlane};
use super::image::UiImages;
use super::text::{TextMeasurer, TextSection, TextStyle, UiFont, UiFonts, parse_rich_text};

/// An axis-aligned rectangle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Rect2 {
    /// Top-left corner.
    pub min: Vec2,
    /// Bottom-right corner.
    pub max: Vec2,
}

impl Rect2 {
    /// A rect from its corner and size.
    pub fn from_min_size(min: Vec2, size: Vec2) -> Self {
        Self {
            min,
            max: min + size,
        }
    }

    /// Width and height.
    pub fn size(&self) -> Vec2 {
        self.max - self.min
    }

    /// Centre point.
    pub fn center(&self) -> Vec2 {
        (self.min + self.max) * 0.5
    }

    /// Contains `p` (edges included).
    pub fn contains(&self, p: Vec2) -> bool {
        p.x >= self.min.x && p.y >= self.min.y && p.x <= self.max.x && p.y <= self.max.y
    }

    /// The overlap of two rects (a zero-size rect when they do not overlap).
    pub fn intersect(&self, o: &Rect2) -> Rect2 {
        let min = self.min.max(o.min);
        let max = self.max.min(o.max).max(min);
        Rect2 { min, max }
    }

    /// The smallest rect containing `points`.
    pub fn bounding(points: &[Vec2]) -> Rect2 {
        let mut min = Vec2::splat(f32::INFINITY);
        let mut max = Vec2::splat(f32::NEG_INFINITY);
        for p in points {
            min = min.min(*p);
            max = max.max(*p);
        }
        if min.x > max.x {
            return Rect2::default();
        }
        Rect2 { min, max }
    }

    /// The rect moved by `d`.
    pub fn translate(&self, d: Vec2) -> Rect2 {
        Rect2 {
            min: self.min + d,
            max: self.max + d,
        }
    }

    /// The four corners: top-left, top-right, bottom-right, bottom-left.
    pub fn corners(&self) -> [Vec2; 4] {
        [
            self.min,
            Vec2::new(self.max.x, self.min.y),
            self.max,
            Vec2::new(self.min.x, self.max.y),
        ]
    }

    /// Point at normalized coordinates (0, 0) top-left … (1, 1) bottom-right.
    pub fn at(&self, t: Vec2) -> Vec2 {
        self.min + self.size() * t
    }
}

/// Logical pixels per canvas unit of a screen canvas, for a game view of `screen` logical
/// pixels on a display with scale factor `dpi` (physical pixels per logical pixel).
pub fn canvas_scale(canvas: &UiCanvas, screen: Vec2, dpi: f32) -> f32 {
    let extra = if canvas.scale_factor.is_finite() && canvas.scale_factor > 0.0 {
        canvas.scale_factor
    } else {
        1.0
    };
    let dpi = if dpi.is_finite() && dpi > 0.0 {
        dpi
    } else {
        1.0
    };
    let scale = match canvas.scale_mode {
        // Logical pixels already include the scale factor.
        UiScaleMode::ConstantPixelSize => extra / dpi,
        UiScaleMode::ConstantPhysicalSize => extra,
        UiScaleMode::ScaleWithScreenSize => {
            let reference = canvas.reference_resolution.max(Vec2::ONE);
            let screen = screen.max(Vec2::ONE);
            let lw = (screen.x / reference.x).log2();
            let lh = (screen.y / reference.y).log2();
            let m = canvas.match_width_or_height.clamp(0.0, 1.0);
            2f32.powf(lw + (lh - lw) * m) * extra
        }
    };
    if scale.is_finite() && scale > 1e-4 {
        scale
    } else {
        1.0
    }
}

/// The rect of an element with `rect` inside `parent` (canvas units), before rotation and
/// scale. `size_override` replaces the final size on an axis (content fitting).
pub fn anchored_rect(parent: Rect2, rect: &UiRect, size_override: [Option<f32>; 2]) -> Rect2 {
    anchored_rect_with(
        parent,
        rect.anchor_min,
        rect.anchor_max,
        rect.pivot,
        rect.position,
        rect.size,
        size_override,
    )
}

fn sanitize(v: Vec2, fallback: Vec2) -> Vec2 {
    if v.is_finite() { v } else { fallback }
}

fn anchored_rect_with(
    parent: Rect2,
    anchor_min: Vec2,
    anchor_max: Vec2,
    pivot: Vec2,
    position: Vec2,
    size: Vec2,
    size_override: [Option<f32>; 2],
) -> Rect2 {
    let anchor_min = sanitize(anchor_min, Vec2::splat(0.5));
    let anchor_max = sanitize(anchor_max, anchor_min);
    let pivot = sanitize(pivot, Vec2::splat(0.5));
    let position = sanitize(position, Vec2::ZERO);
    let size = sanitize(size, Vec2::ZERO);
    let amin = parent.at(anchor_min);
    let amax = parent.at(anchor_max);
    let mut final_size = (amax - amin) + size;
    for (axis, o) in size_override.iter().enumerate() {
        if let Some(v) = o {
            final_size[axis] = *v;
        }
    }
    let final_size = final_size.max(Vec2::ZERO);
    let pivot_pos = amin + (amax - amin) * pivot + position;
    Rect2::from_min_size(pivot_pos - final_size * pivot, final_size)
}

/// The `position` and `size` that put an element with `rect`'s anchors and pivot exactly at
/// `target` inside `parent` (the inverse of [`anchored_rect`]).
pub fn solve_position_size(parent: Rect2, rect: &UiRect, target: Rect2) -> (Vec2, Vec2) {
    let amin = parent.at(rect.anchor_min);
    let amax = parent.at(rect.anchor_max);
    let size = target.size() - (amax - amin);
    let pivot_target = target.at(rect.pivot);
    let position = pivot_target - (amin + (amax - amin) * rect.pivot);
    (position, size)
}

/// Unity-style anchor presets for the editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum AnchorPreset {
    /// Top-left corner.
    TopLeft,
    /// Top edge centre.
    Top,
    /// Top-right corner.
    TopRight,
    /// Left edge middle.
    Left,
    /// Centre.
    Center,
    /// Right edge middle.
    Right,
    /// Bottom-left corner.
    BottomLeft,
    /// Bottom edge centre.
    Bottom,
    /// Bottom-right corner.
    BottomRight,
    /// Full width along the top.
    StretchTop,
    /// Full width through the middle.
    StretchMiddle,
    /// Full width along the bottom.
    StretchBottom,
    /// Full height along the left.
    StretchLeft,
    /// Full height through the centre.
    StretchCenter,
    /// Full height along the right.
    StretchRight,
    /// Fill the parent.
    StretchAll,
}

impl AnchorPreset {
    /// Every preset (in the order of Unity's 4×4 preset grid, row by row).
    pub const ALL: [AnchorPreset; 16] = [
        AnchorPreset::TopLeft,
        AnchorPreset::Top,
        AnchorPreset::TopRight,
        AnchorPreset::StretchTop,
        AnchorPreset::Left,
        AnchorPreset::Center,
        AnchorPreset::Right,
        AnchorPreset::StretchMiddle,
        AnchorPreset::BottomLeft,
        AnchorPreset::Bottom,
        AnchorPreset::BottomRight,
        AnchorPreset::StretchBottom,
        AnchorPreset::StretchLeft,
        AnchorPreset::StretchCenter,
        AnchorPreset::StretchRight,
        AnchorPreset::StretchAll,
    ];

    /// snake_case name (`"top_left"`, `"stretch_all"`, ...).
    pub fn name(self) -> &'static str {
        match self {
            AnchorPreset::TopLeft => "top_left",
            AnchorPreset::Top => "top",
            AnchorPreset::TopRight => "top_right",
            AnchorPreset::Left => "left",
            AnchorPreset::Center => "center",
            AnchorPreset::Right => "right",
            AnchorPreset::BottomLeft => "bottom_left",
            AnchorPreset::Bottom => "bottom",
            AnchorPreset::BottomRight => "bottom_right",
            AnchorPreset::StretchTop => "stretch_top",
            AnchorPreset::StretchMiddle => "stretch_middle",
            AnchorPreset::StretchBottom => "stretch_bottom",
            AnchorPreset::StretchLeft => "stretch_left",
            AnchorPreset::StretchCenter => "stretch_center",
            AnchorPreset::StretchRight => "stretch_right",
            AnchorPreset::StretchAll => "stretch_all",
        }
    }

    /// Parses a name produced by [`AnchorPreset::name`].
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.name() == name)
    }

    /// `(anchor_min, anchor_max)` of the preset.
    pub fn anchors(self) -> (Vec2, Vec2) {
        let p = |a: f32, b: f32, c: f32, d: f32| (Vec2::new(a, b), Vec2::new(c, d));
        match self {
            AnchorPreset::TopLeft => p(0.0, 0.0, 0.0, 0.0),
            AnchorPreset::Top => p(0.5, 0.0, 0.5, 0.0),
            AnchorPreset::TopRight => p(1.0, 0.0, 1.0, 0.0),
            AnchorPreset::Left => p(0.0, 0.5, 0.0, 0.5),
            AnchorPreset::Center => p(0.5, 0.5, 0.5, 0.5),
            AnchorPreset::Right => p(1.0, 0.5, 1.0, 0.5),
            AnchorPreset::BottomLeft => p(0.0, 1.0, 0.0, 1.0),
            AnchorPreset::Bottom => p(0.5, 1.0, 0.5, 1.0),
            AnchorPreset::BottomRight => p(1.0, 1.0, 1.0, 1.0),
            AnchorPreset::StretchTop => p(0.0, 0.0, 1.0, 0.0),
            AnchorPreset::StretchMiddle => p(0.0, 0.5, 1.0, 0.5),
            AnchorPreset::StretchBottom => p(0.0, 1.0, 1.0, 1.0),
            AnchorPreset::StretchLeft => p(0.0, 0.0, 0.0, 1.0),
            AnchorPreset::StretchCenter => p(0.5, 0.0, 0.5, 1.0),
            AnchorPreset::StretchRight => p(1.0, 0.0, 1.0, 1.0),
            AnchorPreset::StretchAll => p(0.0, 0.0, 1.0, 1.0),
        }
    }

    /// The pivot matching the preset (used when the pivot is set too).
    pub fn pivot(self) -> Vec2 {
        let (a, b) = self.anchors();
        let mid = |lo: f32, hi: f32| if lo == hi { lo } else { 0.5 };
        Vec2::new(mid(a.x, b.x), mid(a.y, b.y))
    }
}

/// Applies an anchor preset to `rect`, whose current rect inside `parent` is `current`
/// (canvas units). The element keeps its on-screen rect unless `snap` is set, which moves it
/// onto the anchors (zero margins on stretched axes, zero offset on fixed ones);
/// `set_pivot` also moves the pivot to the preset's.
pub fn apply_anchor_preset(
    rect: &UiRect,
    preset: AnchorPreset,
    parent: Rect2,
    current: Rect2,
    set_pivot: bool,
    snap: bool,
) -> UiRect {
    let mut out = rect.clone();
    let (amin, amax) = preset.anchors();
    out.anchor_min = amin;
    out.anchor_max = amax;
    if set_pivot {
        out.pivot = preset.pivot();
    }
    let (position, size) = solve_position_size(parent, &out, current);
    out.position = position;
    out.size = size;
    if snap {
        for axis in 0..2 {
            out.position[axis] = 0.0;
            if amin[axis] != amax[axis] {
                out.size[axis] = 0.0;
            } else {
                out.size[axis] = current.size()[axis];
            }
        }
    }
    out
}

/// Projection of a world-space canvas onto the screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorldMap {
    /// Canvas units (x right, y down, origin at the canvas' top-left corner) to world space.
    pub plane_to_world: Affine3A,
    /// The camera's view-projection matrix.
    pub view_proj: Mat4,
    /// Screen size in pixels.
    pub screen: Vec2,
    /// Smallest clip-space `w` drawn: the camera's near distance for perspective cameras.
    /// Geometry closer than that is cut off ([`WorldMap::visible_half_plane`]).
    pub near_w: f32,
}

impl WorldMap {
    /// Clip-space `w` of a canvas point (its distance in front of a perspective camera).
    pub fn w_at(&self, p: Vec2) -> f32 {
        let w = self.plane_to_world.transform_point3(p.extend(0.0));
        self.view_proj.row(3).dot(w.extend(1.0))
    }

    /// The canvas points at least `near_w` in front of the camera, as a half-plane of canvas
    /// space (`w` is affine across the plane). `None` when `w` is the same everywhere on the
    /// canvas plane (it faces the camera squarely, or the camera is orthographic): then the
    /// whole plane is in front or behind.
    pub fn visible_half_plane(&self) -> Option<HalfPlane> {
        let c = self.w_at(Vec2::ZERO);
        let a = Vec2::new(self.w_at(Vec2::X) - c, self.w_at(Vec2::Y) - c);
        // Below a millionth of the depth range per canvas unit the plane is square on.
        if a.length() <= 1e-6 * c.abs().max(self.near_w) {
            return None;
        }
        HalfPlane::new(a, c - self.near_w)
    }

    /// Screen pixel of a canvas point; `None` behind the camera.
    pub fn project(&self, p: Vec2) -> Option<Vec2> {
        let w = self.plane_to_world.transform_point3(p.extend(0.0));
        let clip = self.view_proj * w.extend(1.0);
        if clip.w <= 1e-4 {
            return None;
        }
        let ndc = clip.truncate() / clip.w;
        Some(Vec2::new(
            (ndc.x + 1.0) * 0.5 * self.screen.x,
            (1.0 - ndc.y) * 0.5 * self.screen.y,
        ))
    }

    /// Depth of the canvas plane on screen: the normalized device depth at a screen pixel
    /// `(x, y)` of any point on the plane is `a·x + b·y + c` (perspective division keeps
    /// depth affine in screen space across a plane). Solved from three points of the `size`
    /// canvas in front of the camera (corners, or points around the centre when a corner is
    /// behind it). `None` when the plane is seen edge-on or no such points exist.
    pub fn depth_plane(&self, size: Vec2) -> Option<crate::hud::DepthPlane> {
        let c = size * 0.5;
        let q = size * 0.25;
        let triples = [
            [Vec2::ZERO, Vec2::new(size.x, 0.0), Vec2::new(0.0, size.y)],
            [c, c + Vec2::new(q.x, 0.0), c + Vec2::new(0.0, q.y)],
        ];
        triples.iter().find_map(|t| self.plane_through(t))
    }

    /// The screen-space depth plane through three canvas points (all in front of the camera).
    fn plane_through(&self, points: &[Vec2; 3]) -> Option<crate::hud::DepthPlane> {
        let mut s = [Vec3::ZERO; 3];
        for (k, p) in points.iter().enumerate() {
            let w = self.plane_to_world.transform_point3(p.extend(0.0));
            let clip = self.view_proj * w.extend(1.0);
            if clip.w <= 1e-4 {
                return None;
            }
            let ndc = clip.truncate() / clip.w;
            s[k] = Vec3::new(
                (ndc.x + 1.0) * 0.5 * self.screen.x,
                (1.0 - ndc.y) * 0.5 * self.screen.y,
                ndc.z,
            );
        }
        // Relative to the first point, so large pixel coordinates cost no precision.
        let (d1, d2) = (s[1] - s[0], s[2] - s[0]);
        let det = d1.x * d2.y - d2.x * d1.y;
        // Under a square pixel of projected area: edge-on.
        if det.abs() < 1.0 {
            return None;
        }
        let a = (d1.z * d2.y - d2.z * d1.y) / det;
        let b = (d1.x * d2.z - d2.x * d1.z) / det;
        let coeffs = Vec3::new(a, b, s[0].z - a * s[0].x - b * s[0].y);
        coeffs
            .is_finite()
            .then_some(crate::hud::DepthPlane { coeffs })
    }

    /// The canvas point under a screen pixel (ray–plane intersection); `None` when the ray
    /// misses the canvas plane.
    pub fn unproject(&self, s: Vec2) -> Option<Vec2> {
        let ndc = Vec2::new(
            s.x / self.screen.x.max(1.0) * 2.0 - 1.0,
            1.0 - s.y / self.screen.y.max(1.0) * 2.0,
        );
        let inv = self.view_proj.inverse();
        let a = inv.project_point3(ndc.extend(0.1));
        let b = inv.project_point3(ndc.extend(0.9));
        let dir = b - a;
        let origin = Vec3::from(self.plane_to_world.translation);
        let normal = Vec3::from(self.plane_to_world.matrix3.z_axis).normalize_or_zero();
        let denom = dir.dot(normal);
        if denom.abs() < 1e-9 || !dir.is_finite() {
            return None;
        }
        let t = (origin - a).dot(normal) / denom;
        let hit = a + dir * t;
        if self.plane_to_world.matrix3.determinant().abs() < 1e-12 {
            return None;
        }
        // The ray's line also meets planes behind the camera.
        if self.view_proj.row(3).dot(hit.extend(1.0)) <= 1e-4 {
            return None;
        }
        let local = self.plane_to_world.inverse().transform_point3(hit);
        local.is_finite().then(|| Vec2::new(local.x, local.y))
    }
}

/// How a canvas' units reach the screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CanvasMap {
    /// Screen overlay: pixels = units × scale.
    Screen {
        /// Pixels per canvas unit.
        scale: f32,
    },
    /// World space.
    World(WorldMap),
}

impl CanvasMap {
    /// Screen pixel of a canvas point.
    pub fn to_screen(&self, p: Vec2) -> Option<Vec2> {
        match self {
            CanvasMap::Screen { scale } => Some(p * *scale),
            CanvasMap::World(w) => w.project(p),
        }
    }

    /// Canvas point under a screen pixel.
    pub fn from_screen(&self, s: Vec2) -> Option<Vec2> {
        match self {
            CanvasMap::Screen { scale } => Some(s / *scale),
            CanvasMap::World(w) => w.unproject(s),
        }
    }
}

/// One laid-out canvas.
#[derive(Clone, Debug, PartialEq)]
pub struct CanvasInfo {
    /// The canvas entity.
    pub entity: EntityId,
    /// Mapping to the screen.
    pub map: CanvasMap,
    /// Pixels per canvas unit (approximate for world canvases, measured at their centre):
    /// the scale text is rasterized at.
    pub scale: f32,
    /// Canvas size in canvas units.
    pub size: Vec2,
    /// Sort order (draw and input order).
    pub sort_order: i32,
    /// The canvas plane's depth on screen when the canvas is depth tested (world space with
    /// [`UiCanvas::depth_test`]).
    pub depth: Option<crate::hud::DepthPlane>,
}

/// One visible UI element.
#[derive(Clone, Debug, PartialEq)]
pub struct UiNode {
    /// The element.
    pub entity: EntityId,
    /// Index of its canvas in [`ComputedLayout::canvases`].
    pub canvas: usize,
    /// Index of the closest ancestor node.
    pub parent: Option<usize>,
    /// The element's rect in canvas units before rotation and scale.
    pub rect: Rect2,
    /// The rect its anchors are relative to (canvas units).
    pub parent_rect: Rect2,
    /// Element space (canvas units) to canvas space: the rotation and scale of the element
    /// and its ancestors.
    pub xform: Affine2,
    /// Screen-space clip rect from clipping ancestors (`None`: unclipped): the bounding box
    /// of `clip_shape` when there is one.
    pub clip: Option<Rect2>,
    /// The exact clip region when a clipping ancestor is not axis-aligned on screen (rotated,
    /// or on a tilted world-space canvas): `clip` alone would let the element show past
    /// that ancestor's edges. `None` when `clip` is exact.
    pub clip_shape: Option<ClipShape>,
    /// Opacity from groups.
    pub alpha: f32,
    /// Groups allow interaction.
    pub interactable: bool,
    /// Groups let it receive pointer hits.
    pub blocks_raycasts: bool,
    /// Depth below the canvas (direct children are 1).
    pub depth: u32,
    /// Index of its last descendant node (itself when it has none).
    pub last_descendant: usize,
    /// Placed by a parent [`UiLayout`] (its anchors and size are overridden).
    pub controlled: bool,
}

/// Scroll state resolved by the layout.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScrollInfo {
    /// The content entity.
    pub content: EntityId,
    /// Offset after clamping.
    pub offset: Vec2,
    /// Largest offset on each axis.
    pub max: Vec2,
    /// The viewport rect (canvas units).
    pub viewport: Rect2,
    /// The content's size (canvas units).
    pub content_size: Vec2,
}

/// Text a widget shows in another element (a text field's value or placeholder, a
/// dropdown's selected option or placeholder).
#[derive(Clone, Debug, PartialEq)]
pub struct DrivenText {
    /// The text field or dropdown.
    pub field: EntityId,
    /// The characters to show (masked for passwords).
    pub text: String,
    /// Showing the placeholder.
    pub placeholder: bool,
    /// Placeholder color.
    pub placeholder_color: Vec4,
}

/// Color of a dropdown label showing the placeholder (nothing selected).
pub const DROPDOWN_PLACEHOLDER_COLOR: Vec4 = Vec4::new(0.6, 0.6, 0.6, 0.8);

/// Values widgets impose on other elements.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Drives {
    /// Anchor overrides (slider fill and handle).
    pub anchors: HashMap<EntityId, (Vec2, Vec2)>,
    /// Hidden elements (unchecked toggle graphics).
    pub hidden: HashSet<EntityId>,
    /// Scroll view of each scrolled content element.
    pub scrolled: HashMap<EntityId, EntityId>,
    /// Text shown by text-field text elements and dropdown labels.
    pub text: HashMap<EntityId, DrivenText>,
}

impl Drives {
    /// Collects the drives of every widget in `world`.
    pub fn collect(world: &World) -> Self {
        let mut d = Drives::default();
        for s in world.ecs().query::<&UiSlider>().iter() {
            let t = slider_t(s);
            let (fill, handle) = match s.direction {
                UiSliderDirection::LeftToRight => (
                    (Vec2::new(0.0, 0.0), Vec2::new(t, 1.0)),
                    (Vec2::new(t, 0.0), Vec2::new(t, 1.0)),
                ),
                UiSliderDirection::RightToLeft => (
                    (Vec2::new(1.0 - t, 0.0), Vec2::new(1.0, 1.0)),
                    (Vec2::new(1.0 - t, 0.0), Vec2::new(1.0 - t, 1.0)),
                ),
                UiSliderDirection::TopToBottom => (
                    (Vec2::new(0.0, 0.0), Vec2::new(1.0, t)),
                    (Vec2::new(0.0, t), Vec2::new(1.0, t)),
                ),
                UiSliderDirection::BottomToTop => (
                    (Vec2::new(0.0, 1.0 - t), Vec2::new(1.0, 1.0)),
                    (Vec2::new(0.0, 1.0 - t), Vec2::new(1.0, 1.0 - t)),
                ),
            };
            if s.fill.is_valid() {
                d.anchors.insert(s.fill, fill);
            }
            if s.handle.is_valid() {
                d.anchors.insert(s.handle, handle);
            }
        }
        for t in world.ecs().query::<&UiToggle>().iter() {
            if t.graphic.is_valid() && !t.is_on {
                d.hidden.insert(t.graphic);
            }
        }
        for (u, s) in world.ecs().query::<(&Uid, &UiScrollView)>().iter() {
            if s.content.is_valid() {
                d.scrolled.insert(s.content, u.0);
            }
        }
        for (u, f) in world.ecs().query::<(&Uid, &UiTextField)>().iter() {
            if !f.text_entity.is_valid() {
                continue;
            }
            let placeholder = f.text.is_empty();
            let text = if placeholder {
                f.placeholder.clone()
            } else if f.password {
                "•".repeat(f.text.chars().count())
            } else {
                f.text.clone()
            };
            d.text.insert(
                f.text_entity,
                DrivenText {
                    field: u.0,
                    text,
                    placeholder,
                    placeholder_color: f.placeholder_color,
                },
            );
        }
        for (u, dd) in world.ecs().query::<(&Uid, &UiDropdown)>().iter() {
            if !dd.label.is_valid() {
                continue;
            }
            let (text, placeholder) = match dd.selected_text() {
                Some(t) => (t.to_string(), false),
                None => (dd.placeholder.clone(), true),
            };
            d.text.insert(
                dd.label,
                DrivenText {
                    field: u.0,
                    text,
                    placeholder,
                    placeholder_color: DROPDOWN_PLACEHOLDER_COLOR,
                },
            );
        }
        d
    }
}

/// A slider's value as a fraction of its range (0..1).
pub fn slider_t(s: &UiSlider) -> f32 {
    let range = s.max - s.min;
    if !range.is_finite() || range.abs() < 1e-12 || !s.value.is_finite() {
        return 0.0;
    }
    ((s.value - s.min) / range).clamp(0.0, 1.0)
}

/// Fonts, images and text measurement shared by layout and drawing.
#[derive(Debug, Default)]
pub struct UiResources {
    /// Fonts loaded from the assets.
    pub fonts: UiFonts,
    /// Images loaded from the assets.
    pub images: UiImages,
    /// Text measurement.
    pub measurer: TextMeasurer,
}

impl UiResources {
    /// Asset errors since the last call (each reported once).
    pub fn take_errors(&mut self) -> Vec<String> {
        let mut e = self.fonts.take_errors();
        e.extend(self.images.take_errors());
        e
    }

    /// Drops cached fonts and images (they reload on next use).
    pub fn clear(&mut self) {
        self.fonts.clear();
        self.images.clear();
    }
}

/// The colored sections an element's [`UiText`] shows (driven text, rich text or plain).
pub fn text_sections(text: &UiText, driven: Option<&DrivenText>) -> Vec<TextSection> {
    match driven {
        Some(d) => vec![TextSection {
            text: super::text::bounded(&d.text).to_string(),
            color: if d.placeholder {
                d.placeholder_color
            } else {
                text.color
            },
        }],
        None if text.rich_text => parse_rich_text(super::text::bounded(&text.text), text.color),
        None => vec![TextSection {
            text: super::text::bounded(&text.text).to_string(),
            color: text.color,
        }],
    }
}

/// The text style of an element at `px_per_unit` pixels per canvas unit, wrapping at
/// `wrap_width_px` when the text wraps (text-field text never wraps).
pub fn element_text_style(
    text: &UiText,
    driven: Option<&DrivenText>,
    font: Option<UiFont>,
    px_per_unit: f32,
    wrap_width_px: Option<f32>,
) -> TextStyle {
    let size = if text.size.is_finite() {
        text.size.max(0.0)
    } else {
        24.0
    };
    TextStyle {
        sections: text_sections(text, driven),
        font,
        size: size * px_per_unit,
        line_spacing: if text.line_spacing.is_finite() {
            text.line_spacing
        } else {
            1.0
        },
        wrap_width: match wrap_width_px {
            Some(w) if text.wrap && driven.is_none() => w.max(1.0),
            _ => f32::INFINITY,
        },
        max_rows: 0,
        ellipsis: false,
        align: text.align,
        direction: text.direction,
        visual: false,
    }
}

/// The result of the layout pass.
#[derive(Clone, Debug, Default)]
pub struct ComputedLayout {
    /// Screen size in pixels.
    pub screen: Vec2,
    /// DPI scale factor.
    pub dpi: f32,
    /// Canvases in draw order.
    pub canvases: Vec<CanvasInfo>,
    /// Visible elements in draw order (back to front).
    pub nodes: Vec<UiNode>,
    /// Resolved scroll state per scroll view.
    pub scroll: HashMap<EntityId, ScrollInfo>,
    /// The widget drives used.
    pub drives: Drives,
    index: HashMap<EntityId, usize>,
}

impl ComputedLayout {
    /// The node of an entity.
    pub fn node(&self, e: EntityId) -> Option<&UiNode> {
        self.index.get(&e).map(|&i| &self.nodes[i])
    }

    /// The node index of an entity.
    pub fn index_of(&self, e: EntityId) -> Option<usize> {
        self.index.get(&e).copied()
    }

    /// Screen position of a point in element space of node `i`.
    pub fn to_screen(&self, i: usize, p: Vec2) -> Option<Vec2> {
        let n = &self.nodes[i];
        self.canvases[n.canvas]
            .map
            .to_screen(n.xform.transform_point2(p))
    }

    /// The node's corners on screen (top-left, top-right, bottom-right, bottom-left).
    pub fn screen_corners(&self, i: usize) -> Option<[Vec2; 4]> {
        let c = self.nodes[i].rect.corners();
        Some([
            self.to_screen(i, c[0])?,
            self.to_screen(i, c[1])?,
            self.to_screen(i, c[2])?,
            self.to_screen(i, c[3])?,
        ])
    }

    /// The near-plane cut of node `i`'s element space: the points far enough in front of
    /// the camera to be drawn (`None`: everything is, or the canvas is a screen overlay).
    pub fn visible_half_plane(&self, i: usize) -> Option<HalfPlane> {
        let n = &self.nodes[i];
        let CanvasMap::World(map) = &self.canvases[n.canvas].map else {
            return None;
        };
        let h = map.visible_half_plane()?;
        // Canvas point = xform · element point, so n·(M q + t) + d = (Mᵀ n)·q + (n·t + d).
        let m = n.xform.matrix2;
        HalfPlane::new(
            m.transpose() * h.normal,
            h.normal.dot(n.xform.translation) + h.offset,
        )
    }

    /// The visible part of node `i`'s rect on screen: its corners, cut at the near plane
    /// on world-space canvases. Empty when nothing of it is in front of the camera.
    pub fn screen_polygon(&self, i: usize) -> Vec<Vec2> {
        self.rect_screen_polygon(i, self.nodes[i].rect)
    }

    /// The visible part of rect `r` of node `i`'s element space on screen (see
    /// [`ComputedLayout::screen_polygon`]).
    pub fn rect_screen_polygon(&self, i: usize, r: Rect2) -> Vec<Vec2> {
        let corners = r.corners();
        let poly = match self.visible_half_plane(i) {
            Some(h) => super::clip::cut_polygon(&corners, h),
            None => corners.to_vec(),
        };
        poly.iter().filter_map(|p| self.to_screen(i, *p)).collect()
    }

    /// The node's screen-space bounding rect (of its visible part on world canvases).
    pub fn screen_rect(&self, i: usize) -> Rect2 {
        let poly = self.screen_polygon(i);
        if poly.is_empty() {
            return Rect2::default();
        }
        Rect2::bounding(&poly)
    }

    /// The point of node `i`'s element space under a screen pixel.
    pub fn from_screen(&self, i: usize, s: Vec2) -> Option<Vec2> {
        let n = &self.nodes[i];
        let canvas_point = self.canvases[n.canvas].map.from_screen(s)?;
        if n.xform.matrix2.determinant().abs() < 1e-12 {
            return None;
        }
        Some(n.xform.inverse().transform_point2(canvas_point))
    }

    /// The topmost node under screen pixel `p` accepted by `filter` (clip rects respected).
    pub fn hit_test(&self, p: Vec2, mut filter: impl FnMut(&UiNode) -> bool) -> Option<usize> {
        for i in (0..self.nodes.len()).rev() {
            let n = &self.nodes[i];
            if !filter(n) {
                continue;
            }
            if let Some(clip) = n.clip
                && !clip.contains(p)
            {
                continue;
            }
            if let Some(shape) = &n.clip_shape
                && !shape.contains(p)
            {
                continue;
            }
            if let Some(q) = self.from_screen(i, p)
                && n.rect.contains(q)
            {
                return Some(i);
            }
        }
        None
    }

    /// Ancestor chain of node `i` (itself first).
    pub fn chain(&self, i: usize) -> Vec<usize> {
        let mut out = vec![i];
        let mut cur = self.nodes[i].parent;
        while let Some(p) = cur {
            out.push(p);
            cur = self.nodes[p].parent;
        }
        out
    }
}

/// Inputs of the layout pass.
#[derive(Debug, Clone, Copy)]
pub struct LayoutParams<'a> {
    /// Screen (game view) size in physical pixels.
    pub screen: Vec2,
    /// Display DPI scale factor (1 = 96 DPI).
    pub dpi: f32,
    /// Camera for world-space canvases.
    pub camera: &'a CameraDesc,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Sizes {
    min: f32,
    pref: f32,
    flex: f32,
}

struct Pass<'a> {
    world: &'a World,
    assets: &'a dyn AssetSource,
    res: &'a mut UiResources,
    drives: &'a Drives,
    children: &'a HashMap<EntityId, Vec<EntityId>>,
    /// Logical pixels per unit of the canvas being laid out.
    scale: f32,
    /// Physical pixels per logical pixel (text is measured at `scale * dpi`).
    dpi: f32,
    cache_x: HashMap<EntityId, Sizes>,
    cache_y: HashMap<(EntityId, u32), Sizes>,
    out: ComputedLayout,
    /// Scroll views being laid out: content → (scroll view, viewport).
    pending_scroll: HashMap<EntityId, (EntityId, Rect2)>,
}

/// Maximum hierarchy depth the layout follows (deeper elements are ignored).
const MAX_DEPTH: u32 = 64;
/// Most UI nodes laid out per frame.
pub const MAX_NODES: usize = 20_000;

/// Children of every entity in authoring order (sibling order, then id). Inactive entities
/// are left out, which removes their whole subtree from the pass (it only descends through
/// this map).
fn children_map(world: &World) -> HashMap<EntityId, Vec<EntityId>> {
    let mut map: HashMap<EntityId, Vec<(u8, i64, EntityId)>> = HashMap::new();
    for (u, p, o, inactive) in world
        .ecs()
        .query::<(&Uid, &Parent, Option<&SiblingOrder>, Option<&Inactive>)>()
        .iter()
    {
        if inactive.is_some() {
            continue;
        }
        let key = match o {
            Some(o) => (0u8, i64::from(o.0)),
            None => (1u8, u.0.0 as i64),
        };
        map.entry(p.0).or_default().push((key.0, key.1, u.0));
    }
    map.into_iter()
        .map(|(k, mut v)| {
            v.sort_unstable();
            (k, v.into_iter().map(|(_, _, e)| e).collect())
        })
        .collect()
}

/// Lays out every canvas of `world`.
pub fn compute_layout(
    world: &World,
    assets: &dyn AssetSource,
    res: &mut UiResources,
    params: &LayoutParams<'_>,
) -> ComputedLayout {
    let screen = params.screen.max(Vec2::ONE);
    let mut canvases: Vec<(i32, EntityId, UiCanvas)> = world
        .ecs()
        .query::<(&Uid, &UiCanvas)>()
        .iter()
        .map(|(u, c)| (c.sort_order, u.0, c.clone()))
        .collect();
    canvases.retain(|(_, e, _)| world.is_active(*e));
    if canvases.is_empty() {
        // Scenes without UI pay nothing.
        return ComputedLayout {
            screen,
            dpi: params.dpi,
            ..ComputedLayout::default()
        };
    }
    canvases.sort_by_key(|(o, e, _)| (*o, *e));
    // Resolve fonts first so the measurer knows every family.
    let texts: Vec<(String, Vec<String>)> = world
        .ecs()
        .query::<&UiText>()
        .iter()
        .filter(|t| !t.font.is_empty() || !t.fallback_fonts.is_empty())
        .map(|t| (t.font.clone(), t.fallback_fonts.clone()))
        .collect();
    for (font, fallbacks) in texts {
        res.fonts.chain(assets, &font, &fallbacks);
    }
    let fonts = res.fonts.all();
    res.measurer.set_fonts(&fonts);

    let drives = Drives::collect(world);
    let children = children_map(world);
    // Nested canvases are ordinary elements of their outer canvas.
    canvases.retain(|(_, e, _)| {
        let mut cur = world.parent(*e);
        let mut guard = 0;
        while let Some(p) = cur {
            if world.has::<UiCanvas>(p) || guard > 1024 {
                return false;
            }
            guard += 1;
            cur = world.parent(p);
        }
        true
    });

    let mut pass = Pass {
        world,
        assets,
        res,
        drives: &drives,
        children: &children,
        scale: 1.0,
        dpi: if params.dpi.is_finite() && params.dpi > 0.0 {
            params.dpi
        } else {
            1.0
        },
        cache_x: HashMap::new(),
        cache_y: HashMap::new(),
        out: ComputedLayout {
            screen,
            dpi: params.dpi,
            ..ComputedLayout::default()
        },
        pending_scroll: HashMap::new(),
    };
    for (order, entity, canvas) in canvases {
        let Some(info) = canvas_info(world, entity, &canvas, order, screen, params) else {
            continue;
        };
        pass.scale = info.scale;
        pass.cache_x.clear();
        pass.cache_y.clear();
        let index = pass.out.canvases.len();
        let rect = Rect2::from_min_size(Vec2::ZERO, info.size);
        pass.out.canvases.push(info);
        let group = GroupState {
            alpha: 1.0,
            interactable: true,
            blocks: true,
        };
        pass.arrange_children(
            entity,
            index,
            None,
            rect,
            Affine2::IDENTITY,
            NodeClip::default(),
            group,
            1,
        );
    }
    pass.res.measurer.finish();
    let mut out = pass.out;
    out.drives = drives;
    out
}

fn canvas_info(
    world: &World,
    entity: EntityId,
    canvas: &UiCanvas,
    sort_order: i32,
    screen: Vec2,
    params: &LayoutParams<'_>,
) -> Option<CanvasInfo> {
    match canvas.render_mode {
        UiRenderMode::ScreenOverlay => {
            let scale = canvas_scale(canvas, screen, params.dpi);
            Some(CanvasInfo {
                entity,
                map: CanvasMap::Screen { scale },
                scale,
                size: screen / scale,
                sort_order,
                depth: None,
            })
        }
        UiRenderMode::WorldSpace => {
            let size =
                sanitize(canvas.reference_resolution, Vec2::new(100.0, 100.0)).max(Vec2::ONE);
            let ws = if canvas.world_scale.is_finite() && canvas.world_scale > 0.0 {
                canvas.world_scale
            } else {
                0.01
            };
            let global = world.compute_global_transform(entity).0;
            let entity_world = if canvas.billboard {
                let (scale, _, translation) = global.to_scale_rotation_translation();
                let cam_rot = Quat::from_mat4(&params.camera.view.inverse());
                Affine3A::from_scale_rotation_translation(scale, cam_rot.normalize(), translation)
            } else {
                global
            };
            let plane_to_world = entity_world
                * Affine3A::from_scale(Vec3::new(ws, -ws, ws))
                * Affine3A::from_translation(Vec3::new(-size.x * 0.5, -size.y * 0.5, 0.0));
            if !plane_to_world.is_finite() {
                return None;
            }
            let aspect = screen.x / screen.y;
            let near_w = if params.camera.ortho_half_height.is_some() {
                // Orthographic: w is 1 everywhere.
                1e-4
            } else if params.camera.near.is_finite() && params.camera.near > 1e-4 {
                params.camera.near
            } else {
                1e-4
            };
            let map = WorldMap {
                plane_to_world,
                view_proj: params.camera.projection(aspect) * params.camera.view,
                screen,
                near_w,
            };
            // Canvases entirely behind the near plane are not drawn; ones partly behind it
            // are cut at it (geometry by `draw`, rects by `screen_polygon`).
            let corners = Rect2::from_min_size(Vec2::ZERO, size).corners();
            let visible = match map.visible_half_plane() {
                Some(h) => super::clip::cut_polygon(&corners, h),
                None if map.w_at(Vec2::ZERO) >= near_w => corners.to_vec(),
                None => Vec::new(),
            };
            if visible.is_empty() {
                return None;
            }
            // Text is rasterized at the scale of the canvas centre, or of the middle of its
            // visible part when the centre is behind the camera.
            let centre = size * 0.5;
            let c = if map.w_at(centre) >= near_w {
                centre
            } else {
                visible.iter().copied().sum::<Vec2>() / visible.len() as f32
            };
            let p0 = map.project(c)?;
            let px = map.project(c + Vec2::X)?;
            let py = map.project(c + Vec2::Y)?;
            let scale = ((px - p0).length() + (py - p0).length()) * 0.5;
            if !(scale.is_finite() && scale > 1e-4) {
                return None;
            }
            Some(CanvasInfo {
                entity,
                map: CanvasMap::World(map),
                scale,
                size,
                sort_order,
                depth: if canvas.depth_test {
                    map.depth_plane(size)
                } else {
                    None
                },
            })
        }
    }
}

/// A clip region: the scissor rect and, when that is not exact, the convex shape.
#[derive(Clone, Debug, Default)]
pub(super) struct NodeClip {
    /// Scissor rect (`None`: unclipped).
    pub rect: Option<Rect2>,
    /// Exact region when `rect` is not.
    pub shape: Option<ClipShape>,
}

impl NodeClip {
    /// The clip of node `n`.
    pub fn of(n: &UiNode) -> Self {
        Self {
            rect: n.clip,
            shape: n.clip_shape.clone(),
        }
    }

    /// This clip narrowed to the convex screen polygon `poly` of a clipping element.
    pub fn within(&self, poly: &[Vec2]) -> NodeClip {
        let aabb = if poly.is_empty() {
            Rect2::default()
        } else {
            Rect2::bounding(poly)
        };
        let rect = match self.rect {
            Some(p) => p.intersect(&aabb),
            None => aabb,
        };
        // A rotated (or perspective) clipper, or one inside such a clipper, needs the shape;
        // nothing visible (an empty or edge-on polygon) is already an empty scissor rect.
        let own = ClipShape::from_convex(poly);
        let exact = own.as_ref().is_none_or(ClipShape::is_axis_aligned);
        let shape = if self.shape.is_none() && exact {
            None
        } else {
            let own = own.unwrap_or_else(ClipShape::empty);
            Some(match &self.shape {
                Some(s) => s.intersect(&own),
                None => match self.rect {
                    Some(r) => ClipShape::from_rect(r).intersect(&own),
                    None => own,
                },
            })
        };
        NodeClip {
            rect: Some(rect),
            shape,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct GroupState {
    alpha: f32,
    interactable: bool,
    blocks: bool,
}

fn rotation_scale(rect: &UiRect, r: Rect2) -> Option<Affine2> {
    let angle = if rect.rotation.is_finite() {
        rect.rotation.to_radians()
    } else {
        0.0
    };
    let scale = sanitize(rect.scale, Vec2::ONE);
    if angle == 0.0 && scale == Vec2::ONE {
        return None;
    }
    let p = r.at(sanitize(rect.pivot, Vec2::splat(0.5)));
    Some(
        Affine2::from_translation(p)
            * Affine2::from_angle(angle)
            * Affine2::from_scale(scale)
            * Affine2::from_translation(-p),
    )
}

impl Pass<'_> {
    fn kids(&self, e: EntityId) -> &[EntityId] {
        self.children.get(&e).map(Vec::as_slice).unwrap_or(&[])
    }

    fn visible(&self, e: EntityId) -> bool {
        if self.drives.hidden.contains(&e) {
            return false;
        }
        self.world.get::<UiRect>(e).is_none_or(|r| r.visible)
    }

    /// Children arranged by `e`'s layout (visible, with a rect, not ignoring layout).
    fn layout_kids(&self, e: EntityId) -> Vec<EntityId> {
        let mut v: Vec<EntityId> = self
            .kids(e)
            .iter()
            .copied()
            .filter(|&c| {
                self.world.has::<UiRect>(c)
                    && self.visible(c)
                    && self
                        .world
                        .get::<UiLayoutElement>(c)
                        .is_none_or(|le| !le.ignore_layout)
            })
            .collect();
        if self.world.get::<UiLayout>(e).is_some_and(|l| l.reverse) {
            v.reverse();
        }
        v
    }

    fn own_size(&self, e: EntityId) -> Vec2 {
        self.world
            .get::<UiRect>(e)
            .map(|r| sanitize(r.size, Vec2::ZERO).max(Vec2::ZERO))
            .unwrap_or(Vec2::ZERO)
    }

    fn font_of(&mut self, text: &UiText) -> Option<UiFont> {
        self.res.fonts.for_text(self.assets, text)
    }

    /// Text extent in canvas units.
    fn text_extent(&mut self, e: EntityId, width: Option<f32>) -> Option<Vec2> {
        let text = self.world.get::<UiText>(e)?.clone();
        let font = self.font_of(&text);
        let style = element_text_style(
            &text,
            self.drives.text.get(&e),
            font,
            self.scale * self.dpi,
            width.map(|w| w * self.scale * self.dpi),
        );
        if style.sections.iter().all(|s| s.text.is_empty()) {
            return Some(Vec2::ZERO);
        }
        let m = self.res.measurer.measure(&style);
        Some(m.size / (self.scale * self.dpi))
    }

    fn image_native(&mut self, e: EntityId) -> Option<Vec2> {
        let img = self.world.get::<UiImage>(e)?.clone();
        if img.image.is_empty() {
            return None;
        }
        let data = self.res.images.get(self.assets, &img.image)?;
        let uv = sanitize(Vec2::new(img.uv_rect.z, img.uv_rect.w), Vec2::ONE).abs();
        Some(Vec2::new(data.width() as f32, data.height() as f32) * uv)
    }

    fn apply_element(&self, e: EntityId, axis: usize, mut s: Sizes) -> Sizes {
        if let Some(le) = self.world.get::<UiLayoutElement>(e) {
            let pick = |v: Vec2| -> Option<f32> {
                let x = v[axis];
                (x.is_finite() && x >= 0.0).then_some(x)
            };
            if let Some(m) = pick(le.min_size) {
                s.min = m;
            }
            if let Some(p) = pick(le.preferred_size) {
                s.pref = p;
            }
            if let Some(f) = pick(le.flexible) {
                s.flex = f;
            }
        }
        s.pref = s.pref.max(s.min);
        s
    }

    fn measure_x(&mut self, e: EntityId, depth: u32) -> Sizes {
        if let Some(s) = self.cache_x.get(&e) {
            return *s;
        }
        let content = if depth > MAX_DEPTH {
            Sizes::default()
        } else if let Some(layout) = self.world.get::<UiLayout>(e).map(|l| (*l).clone()) {
            self.layout_measure_x(e, &layout, depth)
        } else if let Some(t) = self.text_extent(e, None) {
            Sizes {
                min: 0.0,
                pref: t.x,
                flex: 0.0,
            }
        } else if let Some(n) = self.image_native(e) {
            Sizes {
                min: 0.0,
                pref: n.x,
                flex: 0.0,
            }
        } else {
            Sizes {
                min: 0.0,
                pref: self.own_size(e).x,
                flex: 0.0,
            }
        };
        let s = self.apply_element(e, 0, content);
        self.cache_x.insert(e, s);
        s
    }

    fn measure_y(&mut self, e: EntityId, width: f32, depth: u32) -> Sizes {
        let key = (e, width.to_bits());
        if let Some(s) = self.cache_y.get(&key) {
            return *s;
        }
        let content = if depth > MAX_DEPTH {
            Sizes::default()
        } else if let Some(layout) = self.world.get::<UiLayout>(e).map(|l| (*l).clone()) {
            self.layout_measure_y(e, &layout, width, depth)
        } else if let Some(t) = self.text_extent(e, Some(width)) {
            Sizes {
                min: 0.0,
                pref: t.y,
                flex: 0.0,
            }
        } else if let Some(n) = self.image_native(e) {
            let preserve = self
                .world
                .get::<UiImage>(e)
                .is_some_and(|i| i.preserve_aspect);
            let pref = if preserve && n.x > 0.0 {
                width * n.y / n.x
            } else {
                n.y
            };
            Sizes {
                min: 0.0,
                pref,
                flex: 0.0,
            }
        } else {
            Sizes {
                min: 0.0,
                pref: self.own_size(e).y,
                flex: 0.0,
            }
        };
        let s = self.apply_element(e, 1, content);
        self.cache_y.insert(key, s);
        s
    }

    fn child_x(&mut self, c: EntityId, control: bool, depth: u32) -> Sizes {
        if control {
            self.measure_x(c, depth + 1)
        } else {
            let w = self.own_size(c).x;
            Sizes {
                min: w,
                pref: w,
                flex: 0.0,
            }
        }
    }

    fn child_y(&mut self, c: EntityId, width: f32, control: bool, depth: u32) -> Sizes {
        if control {
            self.measure_y(c, width, depth + 1)
        } else {
            let h = self.own_size(c).y;
            Sizes {
                min: h,
                pref: h,
                flex: 0.0,
            }
        }
    }

    fn layout_measure_x(&mut self, e: EntityId, l: &UiLayout, depth: u32) -> Sizes {
        let kids = self.layout_kids(e);
        let pad = l.padding.x + l.padding.z;
        let n = kids.len();
        match l.kind {
            UiLayoutKind::Horizontal => {
                let gaps = l.spacing.x * n.saturating_sub(1) as f32;
                let mut s = Sizes {
                    min: pad + gaps,
                    pref: pad + gaps,
                    flex: 0.0,
                };
                for c in kids {
                    let k = self.child_x(c, l.control_width, depth);
                    s.min += k.min;
                    s.pref += k.pref;
                }
                s
            }
            UiLayoutKind::Vertical => {
                let mut s = Sizes {
                    min: pad,
                    pref: pad,
                    flex: 0.0,
                };
                let (mut min, mut pref) = (0f32, 0f32);
                for c in kids {
                    let k = self.child_x(c, l.control_width, depth);
                    min = min.max(k.min);
                    pref = pref.max(k.pref);
                }
                s.min += min;
                s.pref += pref;
                s
            }
            UiLayoutKind::Grid => {
                let cell = l.cell_size.max(Vec2::ZERO);
                let cols = if l.columns > 0 {
                    l.columns as usize
                } else {
                    n.max(1)
                };
                Sizes {
                    min: pad + cell.x,
                    pref: pad + cols as f32 * cell.x + l.spacing.x * cols.saturating_sub(1) as f32,
                    flex: 0.0,
                }
            }
        }
    }

    fn grid_columns(l: &UiLayout, inner_width: f32, n: usize) -> usize {
        if l.columns > 0 {
            return l.columns as usize;
        }
        let cell = l.cell_size.x.max(1e-3) + l.spacing.x;
        (((inner_width + l.spacing.x) / cell).floor() as usize).clamp(1, n.max(1))
    }

    fn layout_measure_y(&mut self, e: EntityId, l: &UiLayout, width: f32, depth: u32) -> Sizes {
        let kids = self.layout_kids(e);
        let pad = l.padding.y + l.padding.w;
        let inner_w = (width - l.padding.x - l.padding.z).max(0.0);
        let n = kids.len();
        match l.kind {
            UiLayoutKind::Horizontal => {
                let widths = self.main_sizes_x(&kids, l, inner_w, depth);
                let (mut min, mut pref) = (0f32, 0f32);
                for (c, w) in kids.iter().zip(widths) {
                    let k = self.child_y(*c, w, l.control_height, depth);
                    min = min.max(k.min);
                    pref = pref.max(k.pref);
                }
                Sizes {
                    min: pad + min,
                    pref: pad + pref,
                    flex: 0.0,
                }
            }
            UiLayoutKind::Vertical => {
                let gaps = l.spacing.y * n.saturating_sub(1) as f32;
                let mut s = Sizes {
                    min: pad + gaps,
                    pref: pad + gaps,
                    flex: 0.0,
                };
                for c in kids {
                    let w = self.cross_size_x(c, l, inner_w, depth);
                    let k = self.child_y(c, w, l.control_height, depth);
                    s.min += k.min;
                    s.pref += k.pref;
                }
                s
            }
            UiLayoutKind::Grid => {
                let cols = Self::grid_columns(l, inner_w, n);
                let rows = n.div_ceil(cols);
                let h = rows as f32 * l.cell_size.y.max(0.0)
                    + l.spacing.y * rows.saturating_sub(1) as f32;
                Sizes {
                    min: pad + h,
                    pref: pad + h,
                    flex: 0.0,
                }
            }
        }
    }

    /// Widths of a horizontal layout's children for an inner width.
    fn main_sizes_x(
        &mut self,
        kids: &[EntityId],
        l: &UiLayout,
        inner_w: f32,
        depth: u32,
    ) -> Vec<f32> {
        let sizes: Vec<Sizes> = kids
            .iter()
            .map(|&c| self.child_x(c, l.control_width, depth))
            .collect();
        if !l.control_width {
            return sizes.iter().map(|s| s.pref).collect();
        }
        let gaps = l.spacing.x * kids.len().saturating_sub(1) as f32;
        distribute(&sizes, inner_w - gaps, l.expand_width)
    }

    /// Width of a vertical layout's child.
    fn cross_size_x(&mut self, c: EntityId, l: &UiLayout, inner_w: f32, depth: u32) -> f32 {
        let s = self.child_x(c, l.control_width, depth);
        if !l.control_width {
            return s.pref;
        }
        cross_size(s, inner_w, l.expand_width)
    }

    fn content_fit_size(&mut self, e: EntityId, base: Rect2, depth: u32) -> [Option<f32>; 2] {
        let Some(fit) = self.world.get::<UiContentFit>(e).map(|f| (*f).clone()) else {
            return [None, None];
        };
        let pick = |s: Sizes, f: UiFit| match f {
            UiFit::Unconstrained => None,
            UiFit::Min => Some(s.min),
            UiFit::Preferred => Some(s.pref),
        };
        let w = pick(self.measure_x(e, depth), fit.horizontal);
        let width = w.unwrap_or(base.size().x);
        let h = pick(self.measure_y(e, width, depth), fit.vertical);
        [w, h]
    }

    /// Rect of a child placed by its own anchors.
    fn anchored(&mut self, c: EntityId, parent: Rect2, depth: u32) -> Rect2 {
        let Some(rect) = self.world.get::<UiRect>(c).map(|r| (*r).clone()) else {
            return parent;
        };
        let (amin, amax) = self
            .drives
            .anchors
            .get(&c)
            .copied()
            .unwrap_or((rect.anchor_min, rect.anchor_max));
        let base = anchored_rect_with(
            parent,
            amin,
            amax,
            rect.pivot,
            rect.position,
            rect.size,
            [None, None],
        );
        let fit = self.content_fit_size(c, base, depth);
        if fit == [None, None] {
            return base;
        }
        anchored_rect_with(
            parent,
            amin,
            amax,
            rect.pivot,
            rect.position,
            rect.size,
            fit,
        )
    }

    /// Rects of the children a layout places.
    fn layout_rects(
        &mut self,
        e: EntityId,
        l: &UiLayout,
        rect: Rect2,
        depth: u32,
    ) -> Vec<(EntityId, Rect2)> {
        let kids = self.layout_kids(e);
        if kids.is_empty() {
            return Vec::new();
        }
        let inner = Rect2 {
            min: rect.min + Vec2::new(l.padding.x, l.padding.y),
            max: (rect.max - Vec2::new(l.padding.z, l.padding.w))
                .max(rect.min + Vec2::new(l.padding.x, l.padding.y)),
        };
        let isz = inner.size();
        let align = l.child_align.factors();
        let mut out = Vec::with_capacity(kids.len());
        match l.kind {
            UiLayoutKind::Horizontal => {
                let widths = self.main_sizes_x(&kids, l, isz.x, depth);
                let total: f32 =
                    widths.iter().sum::<f32>() + l.spacing.x * kids.len().saturating_sub(1) as f32;
                let mut x = inner.min.x + (isz.x - total).max(0.0) * align.x;
                for (c, w) in kids.iter().zip(widths) {
                    let ys = self.child_y(*c, w, l.control_height, depth);
                    let h = if l.control_height {
                        cross_size(ys, isz.y, l.expand_height)
                    } else {
                        ys.pref
                    };
                    let y = inner.min.y + (isz.y - h) * align.y;
                    out.push((*c, Rect2::from_min_size(Vec2::new(x, y), Vec2::new(w, h))));
                    x += w + l.spacing.x;
                }
            }
            UiLayoutKind::Vertical => {
                let widths: Vec<f32> = kids
                    .iter()
                    .map(|&c| self.cross_size_x(c, l, isz.x, depth))
                    .collect();
                let ysizes: Vec<Sizes> = kids
                    .iter()
                    .zip(&widths)
                    .map(|(&c, &w)| self.child_y(c, w, l.control_height, depth))
                    .collect();
                let gaps = l.spacing.y * kids.len().saturating_sub(1) as f32;
                let heights = if l.control_height {
                    distribute(&ysizes, isz.y - gaps, l.expand_height)
                } else {
                    ysizes.iter().map(|s| s.pref).collect()
                };
                let total: f32 = heights.iter().sum::<f32>() + gaps;
                let mut y = inner.min.y + (isz.y - total).max(0.0) * align.y;
                for ((c, w), h) in kids.iter().zip(widths).zip(heights) {
                    let x = inner.min.x + (isz.x - w) * align.x;
                    out.push((*c, Rect2::from_min_size(Vec2::new(x, y), Vec2::new(w, h))));
                    y += h + l.spacing.y;
                }
            }
            UiLayoutKind::Grid => {
                let n = kids.len();
                let cols = Self::grid_columns(l, isz.x, n);
                let rows = n.div_ceil(cols);
                let cell = l.cell_size.max(Vec2::ZERO);
                let used_cols = cols.min(n);
                let block = Vec2::new(
                    used_cols as f32 * cell.x + l.spacing.x * used_cols.saturating_sub(1) as f32,
                    rows as f32 * cell.y + l.spacing.y * rows.saturating_sub(1) as f32,
                );
                let origin = inner.min + (isz - block).max(Vec2::ZERO) * align;
                for (i, c) in kids.iter().enumerate() {
                    let (col, row) = (i % cols, i / cols);
                    let p = origin
                        + Vec2::new(
                            col as f32 * (cell.x + l.spacing.x),
                            row as f32 * (cell.y + l.spacing.y),
                        );
                    out.push((*c, Rect2::from_min_size(p, cell)));
                }
            }
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn arrange_children(
        &mut self,
        e: EntityId,
        canvas: usize,
        parent_node: Option<usize>,
        rect: Rect2,
        xform: Affine2,
        clip: NodeClip,
        group: GroupState,
        depth: u32,
    ) {
        if depth > MAX_DEPTH {
            return;
        }
        let placed: HashMap<EntityId, Rect2> =
            match self.world.get::<UiLayout>(e).map(|l| (*l).clone()) {
                Some(l) => self.layout_rects(e, &l, rect, depth).into_iter().collect(),
                None => HashMap::new(),
            };
        let mut kids: Vec<(i32, usize, EntityId)> = self
            .kids(e)
            .iter()
            .enumerate()
            .map(|(i, &c)| {
                let z = self.world.get::<UiRect>(c).map_or(0, |r| r.z_order);
                (z, i, c)
            })
            .collect();
        kids.sort_unstable();
        for (_, _, c) in kids {
            if !self.visible(c) {
                continue;
            }
            if self.world.has::<UiCanvas>(c) && !self.world.has::<UiRect>(c) {
                continue;
            }
            if !self.world.has::<UiRect>(c) {
                // Organizational entities pass their parent's rect through.
                self.arrange_children(
                    c,
                    canvas,
                    parent_node,
                    rect,
                    xform,
                    clip.clone(),
                    group,
                    depth + 1,
                );
                continue;
            }
            let controlled = placed.contains_key(&c);
            let mut r = match placed.get(&c) {
                Some(r) => *r,
                None => self.anchored(c, rect, depth),
            };
            if let Some(&(sv, viewport)) = self.pending_scroll.get(&c) {
                r = self.apply_scroll(sv, c, r, viewport);
            }
            self.place(
                c,
                canvas,
                parent_node,
                r,
                rect,
                xform,
                clip.clone(),
                group,
                depth,
                controlled,
            );
        }
    }

    fn apply_scroll(
        &mut self,
        sv: EntityId,
        content: EntityId,
        r: Rect2,
        viewport: Rect2,
    ) -> Rect2 {
        let Some(view) = self.world.get::<UiScrollView>(sv).map(|s| (*s).clone()) else {
            return r;
        };
        let max = (r.size() - viewport.size()).max(Vec2::ZERO);
        let mut offset = sanitize(view.offset, Vec2::ZERO).clamp(Vec2::ZERO, max);
        if !view.horizontal {
            offset.x = 0.0;
        }
        if !view.vertical {
            offset.y = 0.0;
        }
        self.out.scroll.insert(
            sv,
            ScrollInfo {
                content,
                offset,
                max: Vec2::new(
                    if view.horizontal { max.x } else { 0.0 },
                    if view.vertical { max.y } else { 0.0 },
                ),
                viewport,
                content_size: r.size(),
            },
        );
        r.translate(-offset)
    }

    #[allow(clippy::too_many_arguments)]
    fn place(
        &mut self,
        c: EntityId,
        canvas: usize,
        parent_node: Option<usize>,
        r: Rect2,
        parent_rect: Rect2,
        parent_xform: Affine2,
        clip: NodeClip,
        group: GroupState,
        depth: u32,
        controlled: bool,
    ) {
        if self.out.nodes.len() >= MAX_NODES {
            return;
        }
        let rect_c = self
            .world
            .get::<UiRect>(c)
            .map(|r| (*r).clone())
            .unwrap_or_default();
        let xform = match rotation_scale(&rect_c, r) {
            Some(local) => parent_xform * local,
            None => parent_xform,
        };
        let mut g = group;
        if let Some(ug) = self.world.get::<ember_core::ui::UiGroup>(c) {
            let alpha = if ug.alpha.is_finite() {
                ug.alpha.clamp(0.0, 1.0)
            } else {
                1.0
            };
            if ug.ignore_parent_groups {
                g = GroupState {
                    alpha,
                    interactable: ug.interactable,
                    blocks: ug.blocks_raycasts,
                };
            } else {
                g.alpha *= alpha;
                g.interactable &= ug.interactable;
                g.blocks &= ug.blocks_raycasts;
            }
        }
        let index = self.out.nodes.len();
        self.out.nodes.push(UiNode {
            entity: c,
            canvas,
            parent: parent_node,
            rect: r,
            parent_rect,
            xform,
            clip: clip.rect,
            clip_shape: clip.shape.clone(),
            alpha: g.alpha,
            interactable: g.interactable,
            blocks_raycasts: g.blocks,
            depth,
            last_descendant: index,
            controlled,
        });
        self.out.index.insert(c, index);
        let is_scroll = self.world.has::<UiScrollView>(c);
        let child_clip = if rect_c.clip_children || is_scroll {
            clip.within(&self.out.screen_polygon(index))
        } else {
            clip
        };
        if is_scroll
            && let Some(content) = self.world.get::<UiScrollView>(c).map(|s| s.content)
            && content.is_valid()
        {
            self.pending_scroll.insert(content, (c, r));
        }
        self.arrange_children(c, canvas, Some(index), r, xform, child_clip, g, depth + 1);
        let last = self.out.nodes.len() - 1;
        self.out.nodes[index].last_descendant = last;
    }
}

/// Splits `available` between children with the given sizes (uGUI semantics): below the
/// preferred total, sizes interpolate from minimum to preferred; above it, the spare space goes
/// to flexible children (every child counts as flexible 1 with `expand`).
fn distribute(sizes: &[Sizes], available: f32, expand: bool) -> Vec<f32> {
    let total_min: f32 = sizes.iter().map(|s| s.min).sum();
    let total_pref: f32 = sizes.iter().map(|s| s.pref).sum();
    if available < total_pref {
        let t = if total_pref > total_min {
            ((available - total_min) / (total_pref - total_min)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        return sizes.iter().map(|s| s.min + (s.pref - s.min) * t).collect();
    }
    let extra = available - total_pref;
    let flex: Vec<f32> = sizes
        .iter()
        .map(|s| {
            if expand {
                s.flex.max(1.0)
            } else {
                s.flex.max(0.0)
            }
        })
        .collect();
    let total_flex: f32 = flex.iter().sum();
    sizes
        .iter()
        .zip(flex)
        .map(|(s, f)| {
            if total_flex > 0.0 {
                s.pref + extra * f / total_flex
            } else {
                s.pref
            }
        })
        .collect()
}

/// Cross-axis size of a controlled child.
fn cross_size(s: Sizes, inner: f32, expand: bool) -> f32 {
    let upper = if expand || s.flex > 0.0 {
        inner
    } else {
        s.pref
    };
    inner.clamp(s.min, upper.max(s.min))
}

#[cfg(test)]
mod tests;
