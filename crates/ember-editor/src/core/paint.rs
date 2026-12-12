//! Mesh painting: vertex colours and textures painted with a brush in the scene view,
//! like Unreal's mesh paint mode or Blender's vertex and texture paint.
//!
//! Two targets share one brush (radius in metres, strength, falloff, colour, channel
//! mask, front faces only):
//!
//! * **Vertex colours** paint the selected objects' own colours
//!   ([`ember_runtime::core::vertex_paint`]): masks for layered materials (the
//!   `builtin:vertex_blend` shader, a material graph's Vertex Color node), tints, dirt.
//!   They are part of the object in the scene, so a stroke is one ordinary undo step
//!   (a long edit, [`EditorCore::begin_edit`]).
//! * **Textures** paint into a PNG a material of the object uses (its base colour, a mask
//!   a material graph reads, ...), through the mesh's UVs: every texel whose surface point
//!   lies inside the brush sphere is blended. The picture is kept in memory during a
//!   stroke and shown live ([`EditorCore::take_texture_previews`], drawn by the scene
//!   view's renderer); the stroke's end saves the PNG as one undo step that restores the
//!   file. [`EditorCore::create_paint_texture`] makes a fresh texture and assigns it.
//!
//! The brush is a sphere: what it touches does not depend on the camera, only "front
//! faces only" uses the view direction (so painting the near side of a thin wall leaves
//! its back alone). The geometry is the mesh the renderer draws
//! ([`ember_runtime::paint_mesh::paint_parts`]), cached per object.
//!
//! Everything here is reachable over RPC (`paint.*`); the GUI tool is
//! `gui::paint_tool`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::{Affine3A, Vec2, Vec3};
use ember_runtime::core::lookdev;
use ember_runtime::core::vertex_paint::{VertexColors, VertexPaint};
use ember_runtime::core::{EntityId, Material, MeshRenderer, MeshSource, Name, Skin};
use ember_runtime::paint_mesh::paint_parts;
use ember_runtime::renderer::MeshData;
use serde::{Deserialize, Serialize};

use super::materials::MaterialSource;
use super::{EditorCore, EditorResult, invalid};

/// Smallest brush radius (metres).
pub const MIN_RADIUS: f32 = 0.005;
/// Largest brush radius (metres).
pub const MAX_RADIUS: f32 = 500.0;
/// Largest texture painting works on (pixels per side).
pub const MAX_TEXTURE_SIZE: u32 = 8192;
/// Sizes offered for new paint textures.
pub const TEXTURE_SIZES: [u32; 5] = [256, 512, 1024, 2048, 4096];
/// Most dabs one stroke request may carry (RPC).
pub const MAX_STROKE_DABS: usize = 10_000;
/// Largest UV area (texels) one triangle may cover in one dab; bigger ones are skipped
/// (degenerate UVs that would stall the editor).
const MAX_TRIANGLE_TEXELS: u64 = 1 << 26;

/// What a stroke paints.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaintMode {
    /// The objects' vertex colours.
    #[default]
    Vertex,
    /// A texture the objects' materials use.
    Texture,
}

impl PaintMode {
    /// Display name.
    pub fn label(self) -> &'static str {
        match self {
            PaintMode::Vertex => "Vertex colours",
            PaintMode::Texture => "Texture",
        }
    }
}

/// How the brush fades from its centre to its edge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Falloff {
    /// Full in the middle, easing out to nothing at the edge.
    #[default]
    Smooth,
    /// Straight from full in the middle to nothing at the edge.
    Linear,
    /// Full strength everywhere inside (hard edge).
    Constant,
}

impl Falloff {
    /// Every falloff, in menu order.
    pub const ALL: [Falloff; 3] = [Falloff::Smooth, Falloff::Linear, Falloff::Constant];

    /// Display name.
    pub fn label(self) -> &'static str {
        match self {
            Falloff::Smooth => "Smooth",
            Falloff::Linear => "Linear",
            Falloff::Constant => "Hard",
        }
    }

    /// The weight at `t` = distance / radius (1 at the centre, 0 at and past the edge).
    pub fn weight(self, t: f32) -> f32 {
        if !(0.0..1.0).contains(&t) {
            return if t < 0.0 { 1.0 } else { 0.0 };
        }
        match self {
            Falloff::Smooth => {
                let k = 1.0 - t * t;
                k * k
            }
            Falloff::Linear => 1.0 - t,
            Falloff::Constant => 1.0,
        }
    }
}

/// The brush. Colours are 8-bit values written as they are (50% grey is a 0.5 mask, in a
/// texture and in vertex colours alike).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PaintBrush {
    /// Radius in metres.
    pub radius: f32,
    /// How much one dab moves a texel or vertex towards the colour (0–1).
    pub strength: f32,
    /// Fade towards the edge.
    pub falloff: Falloff,
    /// The colour painted.
    pub color: [u8; 4],
    /// The colour erasing (Shift) paints.
    pub erase_color: [u8; 4],
    /// Which channels (R, G, B, A) change.
    pub channels: [bool; 4],
    /// Only surfaces facing the view are painted (needs a view direction).
    pub front_only: bool,
}

impl Default for PaintBrush {
    fn default() -> Self {
        Self {
            radius: 0.5,
            strength: 0.5,
            falloff: Falloff::Smooth,
            color: [255, 255, 255, 255],
            erase_color: [0, 0, 0, 255],
            channels: [true, true, true, false],
            front_only: true,
        }
    }
}

impl PaintBrush {
    /// The brush with its numbers clamped to their ranges.
    ///
    /// # Errors
    /// A non-finite radius or strength, or no channel to paint.
    pub fn validated(mut self) -> EditorResult<Self> {
        if !self.radius.is_finite() || !self.strength.is_finite() {
            return Err(invalid(
                "the brush radius and strength must be finite numbers",
            ));
        }
        if !self.channels.iter().any(|c| *c) {
            return Err(invalid("pick at least one channel (R, G, B or A) to paint"));
        }
        self.radius = self.radius.clamp(MIN_RADIUS, MAX_RADIUS);
        self.strength = self.strength.clamp(0.0, 1.0);
        Ok(self)
    }
}

/// A texture an object's materials use that can be painted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PaintableTexture {
    /// The PNG (project path).
    pub path: String,
    /// What uses it ("Base colour", a shader parameter's name, ...).
    pub slot: String,
}

/// A texture slot [`EditorCore::create_paint_texture`] can fill.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextureSlot {
    /// The base colour texture.
    BaseColor,
    /// The metallic (B) / roughness (G) texture.
    MetallicRoughness,
    /// The ambient occlusion texture.
    Occlusion,
    /// A custom shader's (or material graph's) texture parameter.
    Shader(String),
}

impl TextureSlot {
    /// Parses `base_color`, `metallic_roughness`, `occlusion` or `shader:<name>`.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "base_color" => Some(Self::BaseColor),
            "metallic_roughness" => Some(Self::MetallicRoughness),
            "occlusion" => Some(Self::Occlusion),
            _ => s
                .strip_prefix("shader:")
                .filter(|n| !n.is_empty() && n.len() <= 64)
                .map(|n| Self::Shader(n.to_string())),
        }
    }

    /// The material field (or `shader_textures.<name>` entry) it sets.
    pub fn field(&self) -> String {
        match self {
            Self::BaseColor => "base_color_texture".into(),
            Self::MetallicRoughness => "metallic_roughness_texture".into(),
            Self::Occlusion => "occlusion_texture".into(),
            Self::Shader(n) => format!("shader_textures.{n}"),
        }
    }

    /// Display name.
    pub fn label(&self) -> String {
        match self {
            Self::BaseColor => "Base colour".into(),
            Self::MetallicRoughness => "Metallic/roughness".into(),
            Self::Occlusion => "Occlusion".into(),
            Self::Shader(n) => n.clone(),
        }
    }

    /// The colour a new texture for it starts with: white (no change) for colour and
    /// occlusion, roughness 1 / metallic 0, black (nothing painted yet) for shader masks.
    pub fn initial_color(&self) -> [u8; 4] {
        match self {
            Self::BaseColor | Self::Occlusion => [255, 255, 255, 255],
            Self::MetallicRoughness => [0, 255, 0, 255],
            Self::Shader(_) => [0, 0, 0, 255],
        }
    }

    fn set(&self, m: &mut Material, path: &str) {
        match self {
            Self::BaseColor => m.base_color_texture = Some(path.into()),
            Self::MetallicRoughness => m.metallic_roughness_texture = Some(path.into()),
            Self::Occlusion => m.occlusion_texture = Some(path.into()),
            Self::Shader(n) => {
                m.shader_textures.insert(n.clone(), path.into());
            }
        }
    }
}

/// A picture being painted (kept between strokes; reloaded when the file changes).
#[derive(Clone, Debug)]
struct Canvas {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    /// Hash of the file bytes the pixels came from (or were saved as).
    file_hash: u64,
}

/// The mesh geometry of one painted object.
#[derive(Debug)]
struct Geometry {
    mesh: MeshSource,
    parts: Arc<Vec<MeshData>>,
}

/// Painting state kept by the editor between dabs.
#[derive(Debug, Default)]
pub struct PaintState {
    geometry: HashMap<EntityId, Geometry>,
    canvases: HashMap<String, Canvas>,
    /// Texture paths painted since the scene view last drew them.
    previews: BTreeSet<String>,
}

/// A stroke in progress: [`EditorCore::begin_paint_stroke`], dabs, then
/// [`EditorCore::end_paint_stroke`].
#[derive(Clone, Debug)]
pub struct PaintStroke {
    /// What it paints.
    pub mode: PaintMode,
    /// The texture (texture mode).
    pub texture: Option<String>,
    /// The brush (validated).
    pub brush: PaintBrush,
    /// Whether it paints the erase colour.
    pub erasing: bool,
    /// The objects it paints.
    pub targets: Vec<EntityId>,
    /// Vertices or texels changed so far.
    pub changed: usize,
}

impl PaintStroke {
    fn target_color(&self) -> [u8; 4] {
        if self.erasing {
            self.brush.erase_color
        } else {
            self.brush.color
        }
    }
}

/// Moves `c` towards `target` by `w` (0–1) in the channels of `mask`, at least one step
/// when `w` > 0 so light strokes still arrive. Returns whether it changed.
pub fn blend(c: &mut [u8; 4], target: [u8; 4], w: f32, mask: [bool; 4]) -> bool {
    let mut changed = false;
    for i in 0..4 {
        if !mask[i] || c[i] == target[i] || w <= 0.0 {
            continue;
        }
        let from = f32::from(c[i]);
        let to = f32::from(target[i]);
        let mut v = (from + (to - from) * w.min(1.0)).round() as i32;
        if v == i32::from(c[i]) {
            v += if to > from { 1 } else { -1 };
        }
        c[i] = v.clamp(0, 255) as u8;
        changed = true;
    }
    changed
}

/// The colour of `v` as 8-bit values.
fn vertex_color(v: &ember_runtime::renderer::Vertex) -> [u8; 4] {
    v.color.map(|x| (x.clamp(0.0, 1.0) * 255.0).round() as u8)
}

/// One vertex dab on one part: moves the colours of the vertices inside the brush sphere
/// (centre `centre`, world space; `to_world` places the part). Returns how many changed.
pub fn dab_vertices(
    part: &MeshData,
    colors: &mut [[u8; 4]],
    to_world: &Affine3A,
    centre: Vec3,
    view_dir: Option<Vec3>,
    brush: &PaintBrush,
    target: [u8; 4],
) -> usize {
    let normal_matrix = to_world.matrix3.inverse().transpose();
    let mut n = 0;
    for (v, c) in part.vertices.iter().zip(colors.iter_mut()) {
        let p = to_world.transform_point3(Vec3::from(v.position));
        let d = p.distance(centre);
        if d >= brush.radius {
            continue;
        }
        if brush.front_only
            && let Some(view) = view_dir
            && (normal_matrix * Vec3::from(v.normal)).dot(view) > 0.0
        {
            continue;
        }
        let w = brush.strength * brush.falloff.weight(d / brush.radius);
        if blend(c, target, w, brush.channels) {
            n += 1;
        }
    }
    n
}

/// One texture dab on one part: blends every texel (of a `width` × `height` RGBA8 image)
/// whose surface point lies inside the brush sphere. UVs outside 0–1 wrap (tiling).
/// Returns how many texels changed.
#[allow(clippy::too_many_arguments)]
pub fn dab_texture(
    part: &MeshData,
    pixels: &mut [u8],
    width: u32,
    height: u32,
    to_world: &Affine3A,
    centre: Vec3,
    view_dir: Option<Vec3>,
    brush: &PaintBrush,
    target: [u8; 4],
    painted: &mut [u64],
) -> usize {
    let (w, h) = (width as f32, height as f32);
    let r = brush.radius;
    let mut n = 0;
    for tri in part.indices.as_chunks::<3>().0 {
        let Some(vs) = tri
            .iter()
            .map(|&i| part.vertices.get(i as usize))
            .collect::<Option<Vec<_>>>()
        else {
            continue;
        };
        let p = [0, 1, 2].map(|k| to_world.transform_point3(Vec3::from(vs[k].position)));
        // Far from the sphere: skip.
        let lo = p[0].min(p[1]).min(p[2]) - Vec3::splat(r);
        let hi = p[0].max(p[1]).max(p[2]) + Vec3::splat(r);
        if centre.cmplt(lo).any() || centre.cmpgt(hi).any() {
            continue;
        }
        let normal = (p[1] - p[0]).cross(p[2] - p[0]);
        if normal.length_squared() < 1e-20 {
            continue;
        }
        if brush.front_only
            && let Some(view) = view_dir
            && normal.dot(view) > 0.0
        {
            continue;
        }
        let uv = [0, 1, 2].map(|k| Vec2::new(vs[k].uv[0] * w, vs[k].uv[1] * h));
        let det = (uv[1] - uv[0]).perp_dot(uv[2] - uv[0]);
        if det.abs() < 1e-8 || !det.is_finite() {
            continue;
        }
        // The texel box: the triangle's, cut to where the sphere can reach (positions are
        // affine in UV, so the sphere is an ellipse there).
        let e1 = p[1] - p[0];
        let e2 = p[2] - p[0];
        let d1 = uv[1] - uv[0];
        let d2 = uv[2] - uv[0];
        // World offset per texel step in u and in v (the inverse of the UV map).
        let inv = 1.0 / det;
        let du = (e1 * d2.y - e2 * d1.y) * inv;
        let dv = (e2 * d1.x - e1 * d2.x) * inv;
        let mut lo = uv[0].min(uv[1]).min(uv[2]).floor();
        let mut hi = uv[0].max(uv[1]).max(uv[2]).ceil();
        // Where the centre's projection lands in UV, and how far the sphere reaches.
        let gram = [du.dot(du), du.dot(dv), dv.dot(dv)];
        let gdet = gram[0] * gram[2] - gram[1] * gram[1];
        if gdet > 1e-20 {
            let q = centre - p[0];
            let (a, b) = (q.dot(du), q.dot(dv));
            let s = (gram[2] * a - gram[1] * b) / gdet;
            let t = (gram[0] * b - gram[1] * a) / gdet;
            let at = uv[0] + Vec2::new(s, t);
            let reach =
                Vec2::new(r * (gram[2] / gdet).sqrt(), r * (gram[0] / gdet).sqrt()) + Vec2::ONE;
            lo = lo.max((at - reach).floor());
            hi = hi.min((at + reach).ceil());
        }
        if lo.x >= hi.x || lo.y >= hi.y {
            continue;
        }
        let area = (hi.x - lo.x) as u64 * (hi.y - lo.y) as u64;
        if area > MAX_TRIANGLE_TEXELS {
            continue;
        }
        // Texels within ~¾ texel of the triangle count too, so seams get no gaps.
        let lens = [
            (uv[2] - uv[1]).length(),
            (uv[0] - uv[2]).length(),
            (uv[1] - uv[0]).length(),
        ];
        let tol = lens.map(|l| -0.75 * l / det.abs());
        for y in lo.y as i64..hi.y as i64 {
            for x in lo.x as i64..hi.x as i64 {
                let c = Vec2::new(x as f32 + 0.5, y as f32 + 0.5);
                let b1 = (c - uv[0]).perp_dot(d2) * inv;
                let b2 = d1.perp_dot(c - uv[0]) * inv;
                let b0 = 1.0 - b1 - b2;
                if b0 < tol[0] || b1 < tol[1] || b2 < tol[2] {
                    continue;
                }
                let (b1, b2) = (b1.clamp(0.0, 1.0), b2.clamp(0.0, 1.0));
                let world = p[0] + e1 * b1 + e2 * b2;
                let d = world.distance(centre);
                if d >= r {
                    continue;
                }
                let tx = x.rem_euclid(i64::from(width)) as usize;
                let ty = y.rem_euclid(i64::from(height)) as usize;
                let index = ty * width as usize + tx;
                let (word, bit) = (index / 64, 1u64 << (index % 64));
                if painted[word] & bit != 0 {
                    continue;
                }
                painted[word] |= bit;
                let px = &mut pixels[index * 4..index * 4 + 4];
                let mut c4 = [px[0], px[1], px[2], px[3]];
                let weight = brush.strength * brush.falloff.weight(d / r);
                if blend(&mut c4, target, weight, brush.channels) {
                    px.copy_from_slice(&c4);
                    n += 1;
                }
            }
        }
    }
    n
}

/// The closest point to `p` on triangle `abc` and its barycentric weights.
fn closest_on_triangle(p: Vec3, a: Vec3, b: Vec3, c: Vec3) -> (Vec3, [f32; 3]) {
    let ab = b - a;
    let ac = c - a;
    let ap = p - a;
    let d1 = ab.dot(ap);
    let d2 = ac.dot(ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return (a, [1.0, 0.0, 0.0]);
    }
    let bp = p - b;
    let d3 = ab.dot(bp);
    let d4 = ac.dot(bp);
    if d3 >= 0.0 && d4 <= d3 {
        return (b, [0.0, 1.0, 0.0]);
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        return (a + ab * v, [1.0 - v, v, 0.0]);
    }
    let cp = p - c;
    let d5 = ab.dot(cp);
    let d6 = ac.dot(cp);
    if d6 >= 0.0 && d5 <= d6 {
        return (c, [0.0, 0.0, 1.0]);
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        return (a + ac * w, [1.0 - w, 0.0, w]);
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        return (b + (c - b) * w, [0.0, 1.0 - w, w]);
    }
    let denom = 1.0 / (va + vb + vc);
    let v = vb * denom;
    let w = vc * denom;
    (a + ab * v + ac * w, [1.0 - v - w, v, w])
}

/// The triangle of `parts` closest to world point `p`: (part, three vertex indices,
/// barycentric weights, distance).
fn closest_triangle(
    parts: &[MeshData],
    to_world: &Affine3A,
    p: Vec3,
) -> Option<(usize, [usize; 3], [f32; 3], f32)> {
    let mut best: Option<(usize, [usize; 3], [f32; 3], f32)> = None;
    for (pi, part) in parts.iter().enumerate() {
        for tri in part.indices.as_chunks::<3>().0 {
            let idx = [tri[0] as usize, tri[1] as usize, tri[2] as usize];
            if idx.iter().any(|&i| i >= part.vertices.len()) {
                continue;
            }
            let [a, b, c] =
                idx.map(|i| to_world.transform_point3(Vec3::from(part.vertices[i].position)));
            let (q, bary) = closest_on_triangle(p, a, b, c);
            let d = q.distance(p);
            if best.is_none_or(|b| d < b.3) {
                best = Some((pi, idx, bary, d));
            }
        }
    }
    best
}

/// Decodes an image file to RGBA8.
fn decode(path: &str, bytes: &[u8]) -> EditorResult<Canvas> {
    let img = image::load_from_memory(bytes)
        .map_err(|e| invalid(format!("{path}: cannot read the image ({e})")))?
        .to_rgba8();
    let (width, height) = img.dimensions();
    if width > MAX_TEXTURE_SIZE || height > MAX_TEXTURE_SIZE {
        return Err(invalid(format!(
            "{path} is {width}×{height}: painting works on textures up to {MAX_TEXTURE_SIZE} pixels"
        )));
    }
    Ok(Canvas {
        width,
        height,
        pixels: img.into_raw(),
        file_hash: hash_bytes(bytes),
    })
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

/// Encodes RGBA8 pixels as PNG.
fn encode_png(width: u32, height: u32, pixels: &[u8]) -> EditorResult<Vec<u8>> {
    use image::ImageEncoder;
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new(&mut out)
        .write_image(pixels, width, height, image::ExtendedColorType::Rgba8)
        .map_err(|e| invalid(format!("cannot encode the texture: {e}")))?;
    Ok(out)
}

/// Whether `path` is a texture painting can save back (PNG).
pub fn is_paintable_texture(path: &str) -> bool {
    path.to_ascii_lowercase().ends_with(".png")
}

impl EditorCore {
    /// The geometry painting uses for `id` (cached until its mesh changes).
    fn paint_geometry(&mut self, id: EntityId) -> EditorResult<Arc<Vec<MeshData>>> {
        let mr = self
            .world
            .get::<MeshRenderer>(id)
            .ok_or_else(|| invalid(format!("{id} has no mesh to paint")))?;
        let mesh = mr.mesh.clone();
        drop(mr);
        if self.world.has::<Skin>(id) {
            return Err(invalid(
                "skinned (animated) meshes cannot be painted: paint their model in a modelling tool",
            ));
        }
        if let Some(g) = self.paint.geometry.get(&id)
            && g.mesh == mesh
        {
            return Ok(Arc::clone(&g.parts));
        }
        let parts =
            Arc::new(paint_parts(self.assets.as_ref(), &mesh).map_err(|e| invalid(e.to_string()))?);
        self.paint.geometry.insert(
            id,
            Geometry {
                mesh,
                parts: Arc::clone(&parts),
            },
        );
        Ok(parts)
    }

    /// The textures of `id`'s materials that can be painted (PNG files of the project),
    /// one entry per texture.
    pub fn paintable_textures(&self, id: EntityId) -> EditorResult<Vec<PaintableTexture>> {
        let mut out: Vec<PaintableTexture> = Vec::new();
        for m in self.effective_materials(id)? {
            let m = m.material;
            let mut slots: Vec<(String, Option<String>)> = vec![
                ("Base colour".into(), m.base_color_texture.clone()),
                (
                    "Metallic/roughness".into(),
                    m.metallic_roughness_texture.clone(),
                ),
                ("Occlusion".into(), m.occlusion_texture.clone()),
                ("Emissive".into(), m.emissive_texture.clone()),
            ];
            slots.extend(
                m.shader_textures
                    .iter()
                    .map(|(k, v)| (k.clone(), Some(v.clone()))),
            );
            for (slot, path) in slots {
                let Some(path) = path else { continue };
                if is_paintable_texture(&path)
                    && self.assets.exists(&path)
                    && !out.iter().any(|t| t.path == path)
                {
                    out.push(PaintableTexture { path, slot });
                }
            }
        }
        Ok(out)
    }

    /// The selected objects a brush can paint (with a mesh renderer).
    pub fn paint_targets(&self) -> Vec<EntityId> {
        let mut ids: Vec<EntityId> = self
            .selection
            .ids()
            .iter()
            .copied()
            .filter(|&id| self.world.has::<MeshRenderer>(id))
            .collect();
        ids.sort_unstable();
        ids
    }

    /// Starts a stroke painting `targets` (a texture stroke paints those whose materials
    /// use `texture`). Vertex strokes open a long edit; [`Self::end_paint_stroke`] closes
    /// it.
    ///
    /// # Errors
    /// Play mode, a bad brush, no target that can be painted, or an unreadable texture.
    pub fn begin_paint_stroke(
        &mut self,
        mode: PaintMode,
        texture: Option<&str>,
        brush: PaintBrush,
        erasing: bool,
        targets: &[EntityId],
    ) -> EditorResult<PaintStroke> {
        if self.is_playing() {
            return Err(invalid("stop the game to paint"));
        }
        let brush = brush.validated()?;
        let mut ids: Vec<EntityId> = targets
            .iter()
            .copied()
            .filter(|&id| self.world.has::<MeshRenderer>(id))
            .collect();
        ids.sort_unstable();
        ids.dedup();
        let texture = match mode {
            PaintMode::Vertex => None,
            PaintMode::Texture => {
                let path = texture
                    .ok_or_else(|| invalid("pick the texture to paint"))
                    .and_then(|p| {
                        ember_runtime::core::assets::normalize_path(p)
                            .map_err(|e| invalid(e.to_string()))
                    })?;
                if !is_paintable_texture(&path) {
                    return Err(invalid(format!("{path}: only PNG textures can be painted")));
                }
                ids.retain(|&id| {
                    self.paintable_textures(id)
                        .is_ok_and(|t| t.iter().any(|t| t.path == path))
                });
                if ids.is_empty() {
                    return Err(invalid(format!(
                        "none of the objects to paint uses {path}: pick one whose material does"
                    )));
                }
                self.paint_canvas(&path)?;
                Some(path)
            }
        };
        if ids.is_empty() {
            return Err(invalid("select the objects to paint (objects with a mesh)"));
        }
        for &id in &ids {
            self.paint_geometry(id)?;
        }
        if mode == PaintMode::Vertex {
            self.begin_edit(if erasing {
                "Erase vertex colours"
            } else {
                "Paint vertex colours"
            });
        }
        Ok(PaintStroke {
            mode,
            texture,
            brush,
            erasing,
            targets: ids,
            changed: 0,
        })
    }

    /// The picture of `path`, loaded (again, when the file changed since).
    fn paint_canvas(&mut self, path: &str) -> EditorResult<()> {
        let bytes = self
            .assets
            .read(path)
            .map_err(|e| invalid(format!("{path}: {e}")))?;
        let hash = hash_bytes(&bytes);
        if self
            .paint
            .canvases
            .get(path)
            .is_none_or(|c| c.file_hash != hash)
        {
            let canvas = decode(path, &bytes)?;
            self.paint.canvases.insert(path.to_string(), canvas);
        }
        Ok(())
    }

    /// One dab of `stroke` at world point `centre`; `view_dir` (from the eye towards the
    /// point) enables "front faces only". Returns how many vertices or texels changed.
    ///
    /// # Errors
    /// A non-finite point, or a target whose geometry cannot be read.
    pub fn paint_dab(
        &mut self,
        stroke: &mut PaintStroke,
        centre: Vec3,
        view_dir: Option<Vec3>,
    ) -> EditorResult<usize> {
        if !centre.is_finite() || view_dir.is_some_and(|v| !v.is_finite()) {
            return Err(invalid("the brush needs a finite point"));
        }
        let view_dir = view_dir.map(Vec3::normalize_or_zero);
        let target = stroke.target_color();
        let mut changed = 0;
        for &id in &stroke.targets.clone() {
            if !self.world.contains(id) {
                continue;
            }
            let parts = self.paint_geometry(id)?;
            let to_world = self.world.compute_global_transform(id).0;
            match stroke.mode {
                PaintMode::Vertex => {
                    let Some(mut mr) = self.world.get_mut::<MeshRenderer>(id) else {
                        continue;
                    };
                    let mut paint = mr.vertex_paint.clone();
                    let mut touched = false;
                    for (pi, part) in parts.iter().enumerate() {
                        if paint.parts.len() <= pi {
                            paint.parts.resize(pi + 1, VertexColors::default());
                        }
                        let mut colors: Vec<[u8; 4]> = match paint.part(pi, part.vertices.len()) {
                            Some(c) => c.0.as_ref().clone(),
                            None => part.vertices.iter().map(vertex_color).collect(),
                        };
                        let n = dab_vertices(
                            part,
                            &mut colors,
                            &to_world,
                            centre,
                            view_dir,
                            &stroke.brush,
                            target,
                        );
                        if n > 0 {
                            paint.parts[pi] = VertexColors(Arc::new(colors));
                            changed += n;
                            touched = true;
                        }
                    }
                    if touched {
                        paint.parts.truncate(parts.len());
                        mr.vertex_paint = paint;
                    }
                }
                PaintMode::Texture => {
                    let Some(path) = stroke.texture.clone() else {
                        continue;
                    };
                    let Some(canvas) = self.paint.canvases.get_mut(&path) else {
                        continue;
                    };
                    let mut painted =
                        vec![0u64; (canvas.width as usize * canvas.height as usize).div_ceil(64)];
                    for part in parts.iter() {
                        changed += dab_texture(
                            part,
                            &mut canvas.pixels,
                            canvas.width,
                            canvas.height,
                            &to_world,
                            centre,
                            view_dir,
                            &stroke.brush,
                            target,
                            &mut painted,
                        );
                    }
                    if changed > 0 {
                        self.paint.previews.insert(path);
                    }
                }
            }
        }
        stroke.changed += changed;
        if changed > 0 && stroke.mode == PaintMode::Vertex {
            self.dirty = true;
        }
        Ok(changed)
    }

    /// Ends a stroke: a vertex stroke's long edit becomes one undo step; a texture stroke
    /// saves the PNG as one undo step (undo restores the file).
    ///
    /// # Errors
    /// The texture cannot be encoded or written.
    pub fn end_paint_stroke(&mut self, stroke: PaintStroke) -> EditorResult<()> {
        match stroke.mode {
            PaintMode::Vertex => {
                self.end_edit();
                Ok(())
            }
            PaintMode::Texture => {
                let Some(path) = stroke.texture else {
                    return Ok(());
                };
                if stroke.changed == 0 {
                    return Ok(());
                }
                self.save_canvas(
                    &path,
                    if stroke.erasing {
                        "Erase texture"
                    } else {
                        "Paint texture"
                    },
                )
            }
        }
    }

    /// Writes the in-memory picture of `path` to the file as one undo step.
    fn save_canvas(&mut self, path: &str, label: &str) -> EditorResult<()> {
        let Some(canvas) = self.paint.canvases.get(path) else {
            return Ok(());
        };
        let png = encode_png(canvas.width, canvas.height, &canvas.pixels)?;
        let hash = hash_bytes(&png);
        let name = path.rsplit('/').next().unwrap_or(path);
        self.edit_assets(&format!("{label} {name}"), |_, _, files| {
            files.write(path, &png)
        })?;
        if let Some(c) = self.paint.canvases.get_mut(path) {
            c.file_hash = hash;
        }
        self.paint.previews.remove(path);
        Ok(())
    }

    /// A whole stroke in one call (automation): dabs at `points` with `brush`, one undo
    /// step. Returns how many vertices or texels changed.
    ///
    /// # Errors
    /// See [`Self::begin_paint_stroke`] and [`Self::paint_dab`]; too many points.
    #[allow(clippy::too_many_arguments)]
    pub fn paint_stroke(
        &mut self,
        targets: &[EntityId],
        mode: PaintMode,
        texture: Option<&str>,
        brush: PaintBrush,
        erasing: bool,
        points: &[Vec3],
        view_dir: Option<Vec3>,
    ) -> EditorResult<usize> {
        if points.len() > MAX_STROKE_DABS {
            return Err(invalid(format!(
                "a stroke has at most {MAX_STROKE_DABS} points"
            )));
        }
        let mut stroke = self.begin_paint_stroke(mode, texture, brush, erasing, targets)?;
        for p in points {
            if let Err(e) = self.paint_dab(&mut stroke, *p, view_dir) {
                if mode == PaintMode::Vertex {
                    self.cancel_edit();
                }
                return Err(e);
            }
        }
        let changed = stroke.changed;
        self.end_paint_stroke(stroke)?;
        Ok(changed)
    }

    /// Fills `targets` (their vertex colours, or the whole `texture`) with `color` in the
    /// channels of `channels`, as one undo step.
    ///
    /// # Errors
    /// See [`Self::begin_paint_stroke`].
    pub fn paint_fill(
        &mut self,
        targets: &[EntityId],
        mode: PaintMode,
        texture: Option<&str>,
        color: [u8; 4],
        channels: [bool; 4],
    ) -> EditorResult<usize> {
        let brush = PaintBrush {
            color,
            channels,
            strength: 1.0,
            ..PaintBrush::default()
        };
        let mut stroke = self.begin_paint_stroke(mode, texture, brush, false, targets)?;
        match mode {
            PaintMode::Vertex => {
                for &id in &stroke.targets.clone() {
                    let parts = self.paint_geometry(id)?;
                    let Some(mut mr) = self.world.get_mut::<MeshRenderer>(id) else {
                        continue;
                    };
                    let mut paint = VertexPaint::default();
                    for (pi, part) in parts.iter().enumerate() {
                        let mut colors: Vec<[u8; 4]> =
                            match mr.vertex_paint.part(pi, part.vertices.len()) {
                                Some(c) => c.0.as_ref().clone(),
                                None => part.vertices.iter().map(vertex_color).collect(),
                            };
                        for c in &mut colors {
                            if blend(c, color, 1.0, channels) {
                                stroke.changed += 1;
                            }
                        }
                        paint.parts.push(VertexColors(Arc::new(colors)));
                    }
                    mr.vertex_paint = paint;
                }
            }
            PaintMode::Texture => {
                if let Some(path) = stroke.texture.clone()
                    && let Some(canvas) = self.paint.canvases.get_mut(&path)
                {
                    for px in canvas.pixels.as_chunks_mut::<4>().0 {
                        if blend(px, color, 1.0, channels) {
                            stroke.changed += 1;
                        }
                    }
                }
            }
        }
        let changed = stroke.changed;
        if mode == PaintMode::Texture {
            if let Some(path) = stroke.texture.clone()
                && changed > 0
            {
                self.save_canvas(&path, "Fill texture")?;
            }
        } else {
            self.end_paint_stroke(stroke)?;
        }
        Ok(changed)
    }

    /// Removes the vertex colours painted onto `targets` (one undo step). Returns how
    /// many objects had some.
    ///
    /// # Errors
    /// Play mode.
    pub fn clear_vertex_paint(&mut self, targets: &[EntityId]) -> EditorResult<usize> {
        if self.is_playing() {
            return Err(invalid("stop the game to paint"));
        }
        let targets = targets.to_vec();
        self.edit("Clear vertex colours", |w, _| {
            let mut n = 0;
            for id in targets {
                if let Some(mut mr) = w.get_mut::<MeshRenderer>(id)
                    && !mr.vertex_paint.is_empty()
                {
                    mr.vertex_paint = VertexPaint::default();
                    n += 1;
                }
            }
            Ok(n)
        })
    }

    /// The colour at world point `at` on `id` (the closest point of its surface): its
    /// vertex colour (blended across the triangle), or the texel of `texture` there.
    ///
    /// # Errors
    /// No mesh, or the texture cannot be read.
    pub fn paint_sample(
        &mut self,
        id: EntityId,
        mode: PaintMode,
        texture: Option<&str>,
        at: Vec3,
    ) -> EditorResult<[u8; 4]> {
        if !at.is_finite() {
            return Err(invalid("the point must be finite"));
        }
        let parts = self.paint_geometry(id)?;
        let to_world = self.world.compute_global_transform(id).0;
        let (pi, idx, bary, _) = closest_triangle(&parts, &to_world, at)
            .ok_or_else(|| invalid(format!("{id} has no triangles")))?;
        let part = &parts[pi];
        match mode {
            PaintMode::Vertex => {
                let paint = self
                    .world
                    .get::<MeshRenderer>(id)
                    .map(|m| m.vertex_paint.clone())
                    .unwrap_or_default();
                let color = |i: usize| match paint.part(pi, part.vertices.len()) {
                    Some(c) => c.0[i],
                    None => vertex_color(&part.vertices[i]),
                };
                let mut out = [0f32; 4];
                for (k, &i) in idx.iter().enumerate() {
                    for (o, c) in out.iter_mut().zip(color(i)) {
                        *o += f32::from(c) * bary[k];
                    }
                }
                Ok(out.map(|v| v.round().clamp(0.0, 255.0) as u8))
            }
            PaintMode::Texture => {
                let path = texture.ok_or_else(|| invalid("pick the texture to sample"))?;
                let path = ember_runtime::core::assets::normalize_path(path)
                    .map_err(|e| invalid(e.to_string()))?;
                self.paint_canvas(&path)?;
                let canvas = &self.paint.canvases[&path];
                let mut uv = Vec2::ZERO;
                for (k, &i) in idx.iter().enumerate() {
                    uv += Vec2::from(part.vertices[i].uv) * bary[k];
                }
                let x = ((uv.x * canvas.width as f32).floor() as i64)
                    .rem_euclid(i64::from(canvas.width)) as usize;
                let y = ((uv.y * canvas.height as f32).floor() as i64)
                    .rem_euclid(i64::from(canvas.height)) as usize;
                let i = (y * canvas.width as usize + x) * 4;
                Ok([
                    canvas.pixels[i],
                    canvas.pixels[i + 1],
                    canvas.pixels[i + 2],
                    canvas.pixels[i + 3],
                ])
            }
        }
    }

    /// Textures painted since the scene view last showed them, with their pixels
    /// (`(path, width, height, RGBA8)`); the scene view hands them to its renderer
    /// ([`ember_runtime::render::SceneRenderer::preview_texture`]).
    pub fn take_texture_previews(&mut self) -> Vec<(String, u32, u32, Vec<u8>)> {
        let paths = std::mem::take(&mut self.paint.previews);
        paths
            .into_iter()
            .filter_map(|p| {
                let c = self.paint.canvases.get(&p)?;
                Some((p, c.width, c.height, c.pixels.clone()))
            })
            .collect()
    }

    /// Creates a `size` × `size` PNG for `slot` of `id`'s material (named after the object,
    /// in `assets/textures/`) filled with the slot's starting colour, and assigns it: in
    /// the object's material asset when it has one (every object using that material gets
    /// it), else in its own material. One undo step. Returns the texture's path.
    ///
    /// # Errors
    /// No mesh, a size out of range, or a glTF model's own material (extract the model's
    /// materials first).
    pub fn create_paint_texture(
        &mut self,
        id: EntityId,
        slot: &TextureSlot,
        size: u32,
    ) -> EditorResult<String> {
        if self.is_playing() {
            return Err(invalid("stop the game to paint"));
        }
        if !(16..=MAX_TEXTURE_SIZE).contains(&size) {
            return Err(invalid(format!(
                "a paint texture is 16 to {MAX_TEXTURE_SIZE} pixels wide"
            )));
        }
        let materials = self.effective_materials(id)?;
        let first = materials
            .first()
            .ok_or_else(|| invalid(format!("{id} has no material to paint")))?;
        let name = self
            .world
            .get::<Name>(id)
            .map(|n| n.0.clone())
            .unwrap_or_default();
        let stem = super::materials::project_file_stem(&name);
        let suffix = match slot {
            TextureSlot::BaseColor => "color".to_string(),
            TextureSlot::MetallicRoughness => "mr".to_string(),
            TextureSlot::Occlusion => "ao".to_string(),
            TextureSlot::Shader(n) => super::materials::project_file_stem(n),
        };
        let mut path = format!("assets/textures/{stem}_{suffix}.png");
        let mut k = 2;
        while self.assets.exists(&path) {
            path = format!("assets/textures/{stem}_{suffix}_{k}.png");
            k += 1;
        }
        let fill = slot.initial_color();
        let pixels: Vec<u8> = std::iter::repeat_n(fill, (size * size) as usize)
            .flatten()
            .collect();
        let png = encode_png(size, size, &pixels)?;
        let file_hash = hash_bytes(&png);
        // Where the texture is assigned.
        let material_file = match first.source {
            MaterialSource::Slot | MaterialSource::Asset | MaterialSource::Remap => {
                let asset =
                    lookdev::material_path(&first.label).map_err(|e| invalid(e.to_string()))?;
                let mut m = self.read_material(&asset)?;
                slot.set(&mut m, &path);
                if m.parent.is_some() {
                    m.overrides.insert(slot.field());
                }
                let text = lookdev::material_to_ron(&m).map_err(|e| invalid(e.to_string()))?;
                Some((asset, text))
            }
            MaterialSource::Inline => None,
            MaterialSource::Model => {
                return Err(invalid(
                    "this model uses the materials inside its file: extract them first (Materials → Extract) so a texture can be assigned",
                ));
            }
        };
        let label = format!(
            "Create paint texture {}",
            path.rsplit('/').next().unwrap_or(&path)
        );
        let p = path.clone();
        self.edit_assets(&label, move |world, _, files| {
            files.write(&p, &png)?;
            match material_file {
                Some((asset, text)) => files.write(&asset, text.as_bytes())?,
                None => {
                    if let Some(mut mr) = world.get_mut::<MeshRenderer>(id) {
                        slot.set(&mut mr.material, &p);
                    }
                }
            }
            Ok(())
        })?;
        self.paint.canvases.insert(
            path.clone(),
            Canvas {
                width: size,
                height: size,
                pixels,
                file_hash,
            },
        );
        Ok(path)
    }

    /// The objects with painted vertex colours and how many vertices they paint.
    pub fn vertex_painted_objects(&self) -> BTreeMap<EntityId, usize> {
        let mut out = BTreeMap::new();
        for id in self.world.entities() {
            if let Some(mr) = self.world.get::<MeshRenderer>(id)
                && !mr.vertex_paint.is_empty()
            {
                out.insert(
                    id,
                    mr.vertex_paint.parts.iter().map(VertexColors::len).sum(),
                );
            }
        }
        out
    }
}

#[cfg(test)]
#[path = "paint_tests.rs"]
mod tests;
