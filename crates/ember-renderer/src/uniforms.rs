//! GPU-visible data layouts (must match the WGSL structs) and the CPU-side frame preparation
//! helpers that fill them: draw batching, point light selection, SSAO kernel generation.

use bytemuck::{Pod, Zeroable};
use glam::{Mat3, Mat4, Vec3};

use crate::frame::DrawItem;

/// Largest finite half-float value: HDR render targets are `Rgba16Float`.
pub(crate) const MAX_HALF: f32 = 65504.0;

/// Clamps a non-negative radiance/color product into the half-float range, mapping NaN to 0.
pub(crate) fn clamp_radiance(c: Vec3) -> Vec3 {
    Vec3::from_array(c.to_array().map(|v| {
        if v.is_nan() {
            0.0
        } else {
            v.clamp(0.0, MAX_HALF)
        }
    }))
}

/// Maximum number of point lights shaded per frame (the most relevant ones are kept).
pub const MAX_POINT_LIGHTS: usize = 64;
/// Maximum number of spot lights shaded per frame (the most relevant ones are kept).
pub const MAX_SPOT_LIGHTS: usize = 64;
/// Size of the GPU local light array (point lights + spot lights).
pub(crate) const MAX_LOCAL_LIGHTS: usize = MAX_POINT_LIGHTS + MAX_SPOT_LIGHTS;
/// Maximum number of additional (unshadowed) directional lights besides the primary sun.
pub const MAX_DIRECTIONAL_LIGHTS: usize = 4;
/// Number of local-light shadow atlas tiles the lighting uniform can describe.
pub const MAX_SHADOW_TILES: usize = 64;
/// Most SSAO samples per pixel.
pub(crate) const MAX_SSAO_SAMPLES: u32 = 32;

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct ViewUniform {
    pub view_proj: [[f32; 4]; 4],
    pub view: [[f32; 4]; 4],
    pub proj: [[f32; 4]; 4],
    pub inv_proj: [[f32; 4]; 4],
    pub inv_view_proj: [[f32; 4]; 4],
    pub camera_pos: [f32; 4],
    pub viewport: [f32; 4],
    /// x: seconds ([`crate::FrameDesc::time`], read by custom material shaders).
    pub time: [f32; 4],
}

impl ViewUniform {
    /// The same view at time `seconds` (non-finite values become 0).
    pub(crate) fn with_time(mut self, seconds: f32) -> Self {
        self.time = [
            if seconds.is_finite() { seconds } else { 0.0 },
            0.0,
            0.0,
            0.0,
        ];
        self
    }

    /// The camera view. `camera_pos.w` is 1 for perspective and 0 for orthographic
    /// projections (parallel view rays).
    pub(crate) fn new(
        view: Mat4,
        proj: Mat4,
        camera_pos: Vec3,
        orthographic: bool,
        width: u32,
        height: u32,
    ) -> Self {
        let view_proj = proj * view;
        let (w, h) = (width.max(1) as f32, height.max(1) as f32);
        Self {
            view_proj: view_proj.to_cols_array_2d(),
            view: view.to_cols_array_2d(),
            proj: proj.to_cols_array_2d(),
            inv_proj: proj.inverse().to_cols_array_2d(),
            inv_view_proj: view_proj.inverse().to_cols_array_2d(),
            camera_pos: camera_pos
                .extend(if orthographic { 0.0 } else { 1.0 })
                .to_array(),
            viewport: [w, h, 1.0 / w, 1.0 / h],
            time: [0.0; 4],
        }
    }

    /// A view used only for its `view_proj` (shadow cascades).
    pub(crate) fn from_view_proj(view_proj: Mat4) -> Self {
        let m = view_proj.to_cols_array_2d();
        Self {
            view_proj: m,
            view: Mat4::IDENTITY.to_cols_array_2d(),
            proj: m,
            inv_proj: Mat4::IDENTITY.to_cols_array_2d(),
            inv_view_proj: Mat4::IDENTITY.to_cols_array_2d(),
            camera_pos: [0.0; 4],
            viewport: [1.0; 4],
            time: [0.0; 4],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct GpuDraw {
    pub model: [[f32; 4]; 4],
    pub normal_matrix: [[f32; 4]; 4],
    pub base_color: [f32; 4],
    /// rgb: emissive × strength, w: decal layer bits (`DrawItem::decal_layers`).
    pub emissive: [f32; 4],
    pub params: [f32; 4],
    /// Alpha cutoff, alpha mode id, per-vertex facing flag (deformed draws whose joints mix
    /// mirrored and unmirrored transforms), double-sided material (irradiance bakes flag
    /// the back faces of the others).
    pub alpha: [f32; 4],
    /// First joint matrix, joint count, first morph weight, morph target count (all zero for
    /// rigid draws).
    pub deform: [u32; 4],
    /// Toon shading: bands (0 = PBR), band smoothness, highlight strength; w: the LOD
    /// cross-fade of the draw ([`crate::DrawItem::fade`], sanitized).
    pub toon: [f32; 4],
    /// Rim light: rgb color × strength, w falloff power.
    pub rim: [f32; 4],
    /// Outline: rgb color, w width in pixels (0 = none).
    pub outline: [f32; 4],
    /// Parameters of the material's custom shader (see [`crate::CustomShading`]).
    pub custom: [[f32; 4]; 4],
    /// Clearcoat, clearcoat roughness, sheen roughness, unused
    /// ([`crate::MaterialLayers::packed`]).
    pub coat: [f32; 4],
    /// Sheen color, unused.
    pub sheen: [f32; 4],
    /// Dielectric head-on reflectance (rgb) and specular strength (w).
    pub specular: [f32; 4],
    /// Lightmap: first UV ([`NO_LIGHTMAP`]: none), the mesh's base vertex (filled in when
    /// the draw is prepared), first texel of its page, page size.
    pub lightmap: [u32; 4],
}

/// [`GpuDraw::lightmap`] of draws without a lightmap (`NO_LIGHTMAP` in `common.wgsl`).
pub(crate) const NO_LIGHTMAP: u32 = u32::MAX;

impl GpuDraw {
    /// The model and normal matrices of `model`.
    pub(crate) fn matrices(model: &Mat4) -> ([[f32; 4]; 4], [[f32; 4]; 4]) {
        let m3 = Mat3::from_mat4(*model);
        let det = m3.determinant();
        let normal = if det.abs() > 1e-20 && det.is_finite() {
            m3.inverse().transpose()
        } else {
            m3
        };
        (
            model.to_cols_array_2d(),
            Mat4::from_mat3(normal).to_cols_array_2d(),
        )
    }

    pub(crate) fn new(item: &DrawItem) -> Self {
        let m = &item.material;
        let (model, normal_matrix) = Self::matrices(&item.transform);
        let sanitize = |v: f32, lo: f32, hi: f32, fallback: f32| {
            if v.is_finite() {
                v.clamp(lo, hi)
            } else {
                fallback
            }
        };
        // Each component independently: NaN/inf fall back, everything is clamped to the
        // physically meaningful range so HDR targets (half floats) never see inf or NaN.
        let base =
            glam::Vec4::from_array(m.base_color.to_array().map(|c| sanitize(c, 0.0, 1.0, 1.0)));
        let strength = sanitize(m.emissive_strength, 0.0, MAX_HALF, 1.0);
        let emissive = Vec3::from_array(
            m.emissive
                .to_array()
                .map(|c| sanitize(c, 0.0, MAX_HALF, 0.0)),
        );
        let emissive = clamp_radiance(emissive * strength);
        let stylized = m.stylized.packed();
        let layers = m.layers.packed();
        let mut toon = stylized[0];
        toon[3] = crate::frame::sanitized_fade(item.fade);
        Self {
            model,
            normal_matrix,
            base_color: base.to_array(),
            // w: the decal layers, which the prepass stores next to the normal.
            emissive: emissive.extend(f32::from(item.decal_layers)).to_array(),
            params: [
                sanitize(m.metallic, 0.0, 1.0, 0.0),
                sanitize(m.roughness, 0.0, 1.0, 0.5),
                sanitize(m.normal_scale, -10.0, 10.0, 1.0),
                sanitize(m.occlusion_strength, 0.0, 1.0, 1.0),
            ],
            alpha: [
                m.alpha_mode.cutoff(),
                m.alpha_mode.shader_id(),
                0.0,
                if m.double_sided { 1.0 } else { 0.0 },
            ],
            deform: [0; 4],
            toon,
            rim: stylized[1],
            outline: stylized[2],
            custom: m
                .custom
                .as_ref()
                .map_or([[0.0; 4]; 4], crate::CustomShading::packed_params),
            coat: layers[0],
            sheen: layers[1],
            specular: layers[2],
            lightmap: match item.lightmap {
                Some(l) if l.page_size > 0 && l.first_uv != NO_LIGHTMAP => {
                    [l.first_uv, 0, l.first_texel, l.page_size]
                }
                _ => [NO_LIGHTMAP, 0, 0, 0],
            },
        }
    }
}

/// Per-frame UV transform rows of one material bind group (5 textures × 2 rows). The `w`
/// of rows 0, 1 and 2 hold the [`crate::frame::TextureAtlas`] columns, rows and inset
/// (columns 0: no atlas).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct UvTransformUniform {
    pub rows: [[f32; 4]; 10],
}

impl UvTransformUniform {
    pub(crate) fn new(material: &crate::frame::MaterialParams) -> Self {
        let mut rows = [[0.0; 4]; 10];
        for (i, [r0, r1]) in material.slot_uv_rows().into_iter().enumerate() {
            rows[i * 2] = [r0[0], r0[1], r0[2], 0.0];
            rows[i * 2 + 1] = [r1[0], r1[1], r1[2], 0.0];
        }
        if let Some(atlas) = material.atlas.map(crate::frame::TextureAtlas::sanitized) {
            rows[0][3] = atlas.columns as f32;
            rows[1][3] = atlas.rows as f32;
            rows[2][3] = atlas.inset;
        }
        Self { rows }
    }
}

/// A point or spot light as the forward shader sees it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(crate) struct GpuLocalLight {
    /// xyz: position, w: range.
    pub position_range: [f32; 4],
    /// rgb: color × intensity, w: first shadow tile index or -1.
    pub color_shadow: [f32; 4],
    /// xyz: spot axis (direction the light shines), w: 0 point, 1 spot.
    pub direction_kind: [f32; 4],
    /// x: cone scale `1 / (cos inner − cos outer)`, y: cone offset `−cos outer × scale`
    /// (point lights: 0 and 1, so the cone factor is always 1), z: IES profile layer, w:
    /// cookie layer (light texture indices, −1 for none).
    pub cone: [f32; 4],
    /// xyz: the light's right axis (the profile's 0° horizontal angle, the cookie's +u),
    /// square to `direction_kind.xyz` (the profile's nadir: the spot axis, a point
    /// light's local −Y); w: `1 / tan(outer angle)` (cookie projection).
    pub basis: [f32; 4],
}

/// Additional (unshadowed) directional light.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(crate) struct GpuDirLight {
    /// xyz: unit vector towards the light.
    pub direction: [f32; 4],
    /// rgb: color × intensity.
    pub color: [f32; 4],
}

/// One tile of the local-light shadow atlas.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(crate) struct GpuShadowTile {
    /// World to the tile's clip space (standard depth, 0 at the light's near plane).
    pub view_proj: [[f32; 4]; 4],
    /// x, y: atlas UV of the tile's top-left corner, z: tile size in UV, w: unused.
    pub rect: [f32; 4],
    /// x: world size of one texel at distance 1 along the tile's axis, y: depth bias
    /// (texels), z: normal bias (texels), w: unused.
    pub params: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct LightsUniform {
    pub sun_direction: [f32; 4],
    pub sun_color: [f32; 4],
    pub cascade_view_proj: [[[f32; 4]; 4]; 4],
    pub cascade_splits: [f32; 4],
    pub cascade_texel: [f32; 4],
    pub cascade_bias: [f32; 4],
    pub shadow_params: [f32; 4],
    pub shadow_fade: [f32; 4],
    /// x: IBL intensity, y: max prefiltered mip, z: SSAO enabled, w: SSAO direct-light
    /// strength.
    pub env_params: [f32; 4],
    /// x, y: cos/sin of the environment rotation, z: debug view id, w: unused.
    pub env_rotation: [f32; 4],
    /// rgb: environment (visible sky) tint, used for the fog's sky colour.
    pub env_tint: [f32; 4],
    /// rgb: tint × intensity of the image-based light (`sky_tint × ibl_tint ×
    /// ibl_intensity`).
    pub ibl_tint: [f32; 4],
    /// rgb: flat ambient radiance added everywhere (`RenderSettings::ambient_light`).
    pub ambient_light: [f32; 4],
    /// x: local light count, y: additional directional light count.
    pub counts: [u32; 4],
    /// x: local PCF radius (atlas texels), y: 1 / atlas size.
    pub local_shadow: [f32; 4],
    /// The primary sun's cookie: u = dot(world, xyz) + w.
    pub sun_cookie_u: [f32; 4],
    /// v = dot(world, xyz) + w.
    pub sun_cookie_v: [f32; 4],
    /// x: cookie layer (light texture index, −1 for none).
    pub sun_cookie: [f32; 4],
    pub dir_lights: [GpuDirLight; MAX_DIRECTIONAL_LIGHTS],
    pub local_lights: [GpuLocalLight; MAX_LOCAL_LIGHTS],
    pub shadow_tiles: [GpuShadowTile; MAX_SHADOW_TILES],
}

/// One reflection probe as the forward shader sees it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(crate) struct GpuProbe {
    /// World to the unit box `[-1, 1]³`.
    pub world_to_box: [[f32; 4]; 4],
    /// xyz: capture position, w: highest prefiltered mip.
    pub capture_mips: [f32; 4],
    /// xyz: world half extents, w: blend distance.
    pub extents_blend: [f32; 4],
    /// x: intensity, y: 1 with box projection.
    pub params: [f32; 4],
}

/// The frame's reflection probes, highest priority first.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(crate) struct ProbesUniform {
    /// x: probe count.
    pub count: [u32; 4],
    pub probes: [GpuProbe; crate::effects::MAX_FRAME_PROBES],
}

/// Depth-of-field gather parameters.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(crate) struct DofUniform {
    pub inv_proj: [[f32; 4]; 4],
    /// x: CoC scale (px), y: focus distance, z: max radius (px), w: sample count.
    pub params: [f32; 4],
    /// x, y: size in pixels, z: tile size (px), w: tile dilation range (tiles).
    pub screen: [f32; 4],
}

/// Fog parameters shared by the forward and sky shaders.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(crate) struct FogUniform {
    /// rgb: fog color, w: mode (0 linear, 1 exp, 2 exp²).
    pub color_mode: [f32; 4],
    /// x: density, y: start, z: end, w: max opacity.
    pub params: [f32; 4],
    /// x: height fog enabled, y: reference height, z: height density, w: falloff.
    pub height: [f32; 4],
    /// x: fog enabled, y: sky tint, z: sun scattering, w: sky amount.
    pub extra: [f32; 4],
    /// xyz: unit vector towards the primary sun, w: 1 when there is a sun.
    pub sun_direction: [f32; 4],
    /// rgb: sun color × intensity.
    pub sun_color: [f32; 4],
}

/// Skybox parameters.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(crate) struct SkyUniform {
    /// x: intensity, y, z: cos/sin of the environment rotation, w: 1 for data debug views
    /// (the sky is black).
    pub params: [f32; 4],
    /// rgb: tint.
    pub tint: [f32; 4],
    /// x: the last mip of the prefiltered environment (the fog colour samples it). Passed
    /// rather than queried with `textureNumLevels`, which GLSL ES cannot express.
    pub mips: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct SsaoUniform {
    pub proj: [[f32; 4]; 4],
    pub inv_proj: [[f32; 4]; 4],
    /// x: radius (view-space units), y: bias, z: intensity (power), w: sample count.
    pub params: [f32; 4],
    /// x, y: target size in pixels, z, w: their reciprocals.
    pub screen: [f32; 4],
}

/// Tonemapping, color grading and lens effects.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(crate) struct TonemapUniform {
    /// x: exposure (manual × 2^compensation), y: tonemapper, z: bloom intensity / mips,
    /// w: bloom enabled.
    pub params: [f32; 4],
    /// Columns of the white balance matrix.
    pub white_balance: [[f32; 4]; 3],
    /// x: contrast, y: saturation, z: LUT strength (0 without a LUT), w: LUT size.
    pub grade: [f32; 4],
    /// rgb: lift, w: vignette intensity.
    pub lift: [f32; 4],
    /// rgb: 1 / gamma, w: vignette smoothness.
    pub inv_gamma: [f32; 4],
    /// rgb: gain, w: chromatic aberration.
    pub gain: [f32; 4],
    /// x: grain intensity, y: frame seed, z: auto exposure enabled, w: debug view id.
    pub misc: [f32; 4],
    /// rgb: LUT domain minimum.
    pub lut_min: [f32; 4],
    /// rgb: `1 / (domain max − domain min)`, w: lens dirt intensity (0 without dirt).
    pub lut_scale: [f32; 4],
}

/// Bloom pass parameters.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(crate) struct BloomUniform {
    /// x: threshold, y: knee, z: upsample radius (texels), w: exposure.
    pub params: [f32; 4],
    /// x: auto exposure enabled, y: spread (weight of each coarser level in the upsample).
    pub auto: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct LineVertex {
    pub position: [f32; 3],
    pub color: [f32; 4],
}

/// Eye adaptation compute parameters.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(crate) struct ExposureUniform {
    /// x: min EV, y: max EV, z: low percent, w: high percent.
    pub range: [f32; 4],
    /// x: speed up, y: speed down, z: delta time, w: 1 to adapt instantly.
    pub adapt: [f32; 4],
}

/// One instanced draw call: `count` consecutive entries of the instance index buffer starting
/// at `first`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Batch {
    pub mesh: usize,
    pub material: usize,
    pub double_sided: bool,
    /// The draws' transforms have a negative determinant (mirrored winding).
    pub mirrored: bool,
    /// Alpha-tested material (needs the material bind group in depth-only passes).
    pub masked: bool,
    /// Skinned / morphed draws (deformed pipelines, second vertex stream, group 3).
    pub deformed: bool,
    /// Custom shader pipelines of the draws (0: built-in shading, else the shader's pool
    /// index + 1).
    pub shader: u32,
    pub first: u32,
    pub count: u32,
}

impl Batch {
    /// Pipeline variant index: bit 0 = double sided, bit 1 = mirrored.
    pub(crate) fn variant(&self) -> usize {
        usize::from(self.double_sided) | usize::from(self.mirrored) << 1
    }
}

/// A visible draw prepared for sorting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SortItem {
    pub double_sided: bool,
    pub mirrored: bool,
    pub masked: bool,
    pub deformed: bool,
    /// See [`Batch::shader`].
    pub shader: u32,
    pub material: usize,
    pub mesh: usize,
    /// The first draw.
    pub draw: u32,
    /// Number of consecutive draws from `draw` (1, or the instances of an
    /// [`crate::InstanceBatch`]).
    pub count: u32,
}

/// Sorts `items` by (cull mode, winding, material, mesh), appends their draw indices to `instances`
/// and returns the merged batches.
#[cfg(test)]
pub(crate) fn build_batches(items: &mut [SortItem], instances: &mut Vec<u32>) -> Vec<Batch> {
    sort_items(items);
    merge_batches(items, instances)
}

/// The batch order of a draw: (cull mode, winding, material, mesh), then draw.
#[inline]
pub(crate) fn sort_key(i: &SortItem) -> (bool, bool, bool, bool, u32, usize, usize, u32) {
    (
        i.double_sided,
        i.mirrored,
        i.masked,
        i.deformed,
        i.shader,
        i.material,
        i.mesh,
        i.draw,
    )
}

/// Sorts `items` into batch order (see [`sort_key`]).
pub(crate) fn sort_items(items: &mut [SortItem]) {
    items.sort_unstable_by_key(sort_key);
}

/// Appends the draws of `items` to `instances` in the given order and merges consecutive
/// draws with identical state into instanced batches (no reordering: used for back-to-front
/// sorted transparent draws, where instance order equals draw order).
pub(crate) fn merge_batches(items: &[SortItem], instances: &mut Vec<u32>) -> Vec<Batch> {
    // Scanned run by run, each run's draws compared with its first: a level's 20,000
    // draws merge several times faster than through a per-item batch comparison.
    let same = |a: &SortItem, b: &SortItem| {
        a.mesh == b.mesh
            && a.material == b.material
            && a.shader == b.shader
            && a.double_sided == b.double_sided
            && a.mirrored == b.mirrored
            && a.masked == b.masked
            && a.deformed == b.deformed
    };
    let mut batches: Vec<Batch> = Vec::new();
    instances.reserve(items.len());
    let mut rest = items;
    while let Some(first) = rest.first() {
        let run = rest
            .iter()
            .position(|i| !same(i, first))
            .unwrap_or(rest.len());
        let index = instances.len() as u32;
        let mut count = 0u32;
        for item in &rest[..run] {
            if item.count == 1 {
                instances.push(item.draw);
            } else {
                instances.extend(item.draw..item.draw.saturating_add(item.count));
            }
            count = count.saturating_add(item.count);
        }
        batches.push(Batch {
            mesh: first.mesh,
            material: first.material,
            double_sided: first.double_sided,
            mirrored: first.mirrored,
            masked: first.masked,
            deformed: first.deformed,
            shader: first.shader,
            first: index,
            count,
        });
        rest = &rest[run..];
    }
    batches
}

/// Number of bloom mips for a half-resolution chain of the given size (0 = no bloom).
/// The weight of the whole bloom chain when each coarser of its `levels` adds `spread`
/// times the finer one: the glow is divided by it so its total does not depend on the
/// spread (`levels` for a spread of 1).
pub(crate) fn bloom_chain_weight(levels: usize, spread: f32) -> f32 {
    (0..levels.max(1)).map(|k| spread.powi(k as i32)).sum()
}

pub(crate) fn bloom_mip_count(width: u32, height: u32, max_mips: u32) -> u32 {
    let (w, h) = (width / 2, height / 2);
    if w < 4 || h < 4 {
        return 0;
    }
    // Stop before the smallest mip drops below 4 pixels.
    let levels = 32 - w.min(h).leading_zeros() - 2;
    levels.clamp(1, max_mips)
}

/// Row pitch for texture-to-buffer copies (multiple of 256 bytes).
pub(crate) fn padded_bytes_per_row(width: u32, bytes_per_pixel: u32) -> u32 {
    let unpadded = width * bytes_per_pixel;
    unpadded.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{MaterialParams, MeshHandle};
    use glam::Vec4;

    #[test]
    fn material_layers_pack_reflectance_and_stay_finite() {
        use crate::frame::MaterialLayers;
        let [coat, sheen, spec] = MaterialLayers::default().packed();
        assert_eq!(coat, [0.0; 4]);
        assert_eq!(sheen, [0.0; 4]);
        // IOR 1.5: 4 % head-on, the core glTF material.
        for c in &spec[..3] {
            assert!((c - 0.04).abs() < 1e-6, "{spec:?}");
        }
        assert_eq!(spec[3], 1.0);
        let water = MaterialLayers {
            ior: 1.33,
            specular_color: Vec3::new(1.0, 0.5, 0.0),
            ..MaterialLayers::default()
        };
        let spec = water.packed()[2];
        assert!((spec[0] - 0.02).abs() < 1e-3 && (spec[1] - 0.01).abs() < 1e-3);
        assert_eq!(spec[2], 0.0);
        let nan = MaterialLayers {
            clearcoat: f32::NAN,
            clearcoat_roughness: f32::INFINITY,
            sheen_color: Vec3::splat(f32::NAN),
            sheen_roughness: -3.0,
            specular: f32::NAN,
            specular_color: Vec3::splat(1e30),
            ior: f32::NAN,
        };
        let packed = nan.packed();
        assert!(packed.iter().flatten().all(|v| v.is_finite()), "{packed:?}");
        assert!(packed[2][..3].iter().all(|v| *v <= 1.0));
        // The draw carries them.
        let item = DrawItem {
            mesh: MeshHandle {
                index: 0,
                generation: 0,
            },
            material: MaterialParams {
                layers: MaterialLayers {
                    clearcoat: 0.5,
                    ..MaterialLayers::default()
                },
                ..MaterialParams::default()
            },
            transform: Mat4::IDENTITY,
            cast_shadows: false,
            single_sided_shadows: false,
            decal_layers: 1,
            deform: None,
            fade: 0.0,
            lod: crate::frame::DrawLod::ALL,
            lightmap: None,
        };
        assert_eq!(GpuDraw::new(&item).coat[0], 0.5);
    }

    #[test]
    fn layouts_match_wgsl() {
        assert_eq!(size_of::<ViewUniform>(), 368);
        assert_eq!(size_of::<GpuDraw>(), 384);
        assert_eq!(size_of::<UvTransformUniform>(), 160);
        assert_eq!(size_of::<GpuLocalLight>(), 80);
        assert_eq!(size_of::<GpuDirLight>(), 32);
        assert_eq!(size_of::<GpuShadowTile>(), 96);
        // Must match `struct Lights` in mesh.wgsl: 2 + 16 + 5 + 10 vec4s, then the arrays.
        assert_eq!(
            size_of::<LightsUniform>(),
            32 + 256
                + 5 * 16
                + 10 * 16
                + MAX_DIRECTIONAL_LIGHTS * 32
                + MAX_LOCAL_LIGHTS * 80
                + MAX_SHADOW_TILES * 96
        );
        // Uniform blocks stay below the guaranteed 64 KiB binding size.
        assert!(size_of::<LightsUniform>() <= 65536);
        assert_eq!(size_of::<FogUniform>(), 6 * 16);
        assert_eq!(size_of::<SkyUniform>(), 3 * 16);
        assert_eq!(size_of::<SsaoUniform>(), 128 + 2 * 16);
        assert_eq!(size_of::<TonemapUniform>(), 11 * 16);
        assert_eq!(size_of::<BloomUniform>(), 2 * 16);
        assert_eq!(size_of::<ExposureUniform>(), 2 * 16);
        assert_eq!(size_of::<LineVertex>(), 28);
        assert_eq!(size_of::<GpuProbe>(), 112);
        assert_eq!(size_of::<ProbesUniform>(), 16 + 8 * 112);
        assert_eq!(size_of::<DofUniform>(), 64 + 32);
    }

    #[test]
    fn normal_matrix_handles_non_uniform_scale() {
        let item = DrawItem {
            mesh: MeshHandle {
                index: 0,
                generation: 0,
            },
            material: MaterialParams::default(),
            transform: Mat4::from_scale(Vec3::new(2.0, 1.0, 1.0)),
            cast_shadows: true,
            single_sided_shadows: false,
            decal_layers: crate::frame::DEFAULT_DECAL_LAYERS,
            deform: None,
            fade: 0.0,
            lod: crate::frame::DrawLod::ALL,
            lightmap: None,
        };
        let d = GpuDraw::new(&item);
        let n = Mat4::from_cols_array_2d(&d.normal_matrix);
        // A 45-degree normal in the XY plane must tilt towards +Y after stretching along X.
        let transformed = n.transform_vector3(Vec3::new(1.0, 1.0, 0.0).normalize());
        assert!(transformed.y > transformed.x);
        // Degenerate (zero scale) transforms never produce NaN.
        let degenerate = DrawItem {
            transform: Mat4::from_scale(Vec3::ZERO),
            ..item
        };
        let d = GpuDraw::new(&degenerate);
        assert!(d.normal_matrix.iter().flatten().all(|v| v.is_finite()));
    }

    #[test]
    fn draw_data_sanitizes_material() {
        let material = MaterialParams {
            metallic: f32::NAN,
            roughness: 7.0,
            emissive: Vec3::new(1.0, 2.0, 3.0),
            emissive_strength: 2.0,
            ..MaterialParams::default()
        };
        let item = DrawItem {
            mesh: MeshHandle {
                index: 0,
                generation: 0,
            },
            material,
            transform: Mat4::IDENTITY,
            cast_shadows: false,
            single_sided_shadows: false,
            decal_layers: crate::frame::DEFAULT_DECAL_LAYERS,
            deform: None,
            fade: 0.0,
            lod: crate::frame::DrawLod::ALL,
            lightmap: None,
        };
        let d = GpuDraw::new(&item);
        assert_eq!(d.params[0], 0.0);
        assert_eq!(d.params[1], 1.0);
        assert_eq!(&d.emissive[..3], &[2.0, 4.0, 6.0]);
    }

    #[test]
    fn huge_and_invalid_material_values_stay_in_half_range() {
        let material = MaterialParams {
            base_color: Vec4::new(f32::NAN, 7.0, -1.0, f32::INFINITY),
            emissive: Vec3::new(1e30, f32::NAN, f32::INFINITY),
            emissive_strength: 1e9,
            ..MaterialParams::default()
        };
        let item = DrawItem {
            mesh: MeshHandle {
                index: 0,
                generation: 0,
            },
            material,
            transform: Mat4::IDENTITY,
            cast_shadows: false,
            single_sided_shadows: false,
            decal_layers: crate::frame::DEFAULT_DECAL_LAYERS,
            deform: None,
            fade: 0.0,
            lod: crate::frame::DrawLod::ALL,
            lightmap: None,
        };
        let d = GpuDraw::new(&item);
        assert_eq!(d.base_color, [1.0, 1.0, 0.0, 1.0]);
        // Non-finite components fall back to 0, huge ones saturate.
        assert_eq!(d.emissive[..3], [MAX_HALF, 0.0, 0.0]);
        assert!(
            d.emissive
                .iter()
                .chain(&d.base_color)
                .all(|v| v.is_finite())
        );
        assert_eq!(
            clamp_radiance(Vec3::new(f32::NAN, -1.0, 1e9)),
            Vec3::new(0.0, 0.0, MAX_HALF)
        );
    }

    #[test]
    fn batching_merges_identical_meshes_and_materials() {
        let mut items = vec![
            SortItem {
                double_sided: false,
                mirrored: false,
                masked: false,
                deformed: false,
                shader: 0,
                material: 1,
                mesh: 5,
                draw: 0,
                count: 1,
            },
            SortItem {
                double_sided: false,
                mirrored: false,
                masked: false,
                deformed: false,
                shader: 0,
                material: 0,
                mesh: 5,
                draw: 1,
                count: 1,
            },
            SortItem {
                double_sided: false,
                mirrored: false,
                masked: false,
                deformed: false,
                shader: 0,
                material: 1,
                mesh: 5,
                draw: 2,
                count: 1,
            },
            SortItem {
                double_sided: true,
                mirrored: false,
                masked: false,
                deformed: false,
                shader: 0,
                material: 1,
                mesh: 5,
                draw: 3,
                count: 1,
            },
            SortItem {
                double_sided: false,
                mirrored: false,
                masked: false,
                deformed: false,
                shader: 0,
                material: 1,
                mesh: 2,
                draw: 4,
                count: 1,
            },
        ];
        let mut instances = vec![99];
        let batches = build_batches(&mut items, &mut instances);
        assert_eq!(batches.len(), 4);
        let total: u32 = batches.iter().map(|b| b.count).sum();
        assert_eq!(total, 5);
        assert_eq!(instances.len(), 6);
        let merged = batches.iter().find(|b| b.count == 2).unwrap();
        assert_eq!(
            (merged.mesh, merged.material, merged.double_sided),
            (5, 1, false)
        );
        let firsts: Vec<u32> = merged_range(merged, &instances);
        assert_eq!(firsts, vec![0, 2]);
        assert!(batches.iter().all(|b| b.first >= 1));
        assert!(build_batches(&mut [], &mut instances).is_empty());
    }

    fn merged_range(b: &Batch, instances: &[u32]) -> Vec<u32> {
        instances[b.first as usize..(b.first + b.count) as usize].to_vec()
    }

    #[test]
    fn bloom_chain_weights_keep_the_total() {
        assert_eq!(bloom_chain_weight(6, 1.0), 6.0);
        assert_eq!(bloom_chain_weight(0, 1.0), 1.0);
        assert!((bloom_chain_weight(3, 2.0) - 7.0).abs() < 1e-6);
        assert!((bloom_chain_weight(3, 0.5) - 1.75).abs() < 1e-6);
    }

    #[test]
    fn bloom_mips_and_row_padding() {
        assert_eq!(bloom_mip_count(4, 4, 6), 0);
        assert_eq!(bloom_mip_count(16, 16, 6), 2);
        assert_eq!(bloom_mip_count(1920, 1080, 6), 6);
        assert_eq!(bloom_mip_count(64, 8, 6), 1);
        assert_eq!(padded_bytes_per_row(1, 4), 256);
        assert_eq!(padded_bytes_per_row(64, 4), 256);
        assert_eq!(padded_bytes_per_row(65, 4), 512);
    }

    #[test]
    fn alpha_mode_reaches_draw_data_and_ordered_merging() {
        use crate::frame::AlphaMode;
        let item = |alpha_mode| DrawItem {
            mesh: MeshHandle {
                index: 0,
                generation: 0,
            },
            material: MaterialParams {
                alpha_mode,
                ..MaterialParams::default()
            },
            transform: Mat4::IDENTITY,
            cast_shadows: true,
            single_sided_shadows: false,
            decal_layers: crate::frame::DEFAULT_DECAL_LAYERS,
            deform: None,
            fade: 0.0,
            lod: crate::frame::DrawLod::ALL,
            lightmap: None,
        };
        assert_eq!(
            GpuDraw::new(&item(AlphaMode::Opaque)).alpha[..2],
            [0.0, 0.0]
        );
        assert_eq!(
            GpuDraw::new(&item(AlphaMode::Mask(0.25))).alpha[..2],
            [0.25, 1.0]
        );
        assert_eq!(
            GpuDraw::new(&item(AlphaMode::Mask(f32::NAN))).alpha[..2],
            [0.5, 1.0]
        );
        assert_eq!(GpuDraw::new(&item(AlphaMode::Blend)).alpha[1], 2.0);

        // merge_batches keeps the given order and only merges neighbours.
        let s = |mesh, draw| SortItem {
            double_sided: false,
            mirrored: false,
            masked: false,
            deformed: false,
            shader: 0,
            material: 0,
            mesh,
            draw,
            count: 1,
        };
        // Draws with different custom shaders never share a call.
        let mut instances = Vec::new();
        let custom = SortItem {
            shader: 3,
            ..s(1, 7)
        };
        let batches = merge_batches(&[s(1, 6), custom, s(1, 8)], &mut instances);
        assert_eq!(batches.len(), 3);
        assert_eq!(batches[1].shader, 3);
        let mut items = [s(1, 6), custom, s(1, 8)];
        let batches = build_batches(&mut items, &mut instances);
        assert_eq!(batches.len(), 2);
        let mut instances = Vec::new();
        let batches = merge_batches(&[s(1, 5), s(1, 2), s(2, 0), s(1, 9)], &mut instances);
        assert_eq!(instances, vec![5, 2, 0, 9]);
        assert_eq!(batches.len(), 3);
        assert_eq!((batches[0].first, batches[0].count), (0, 2));
        // An instanced item covers its run of consecutive draws and merges like any other.
        let mut instances = Vec::new();
        let run = SortItem {
            count: 3,
            ..s(1, 10)
        };
        let batches = merge_batches(&[s(1, 4), run, s(2, 0)], &mut instances);
        assert_eq!(instances, vec![4, 10, 11, 12, 0]);
        assert_eq!((batches[0].first, batches[0].count), (0, 4));
        assert_eq!((batches[1].first, batches[1].count), (4, 1));
    }

    #[test]
    fn lod_fades_are_packed_sanitized() {
        let item = |fade| DrawItem {
            mesh: MeshHandle {
                index: 0,
                generation: 0,
            },
            material: MaterialParams::default(),
            transform: Mat4::IDENTITY,
            cast_shadows: true,
            single_sided_shadows: false,
            decal_layers: 1,
            deform: None,
            fade,
            lod: crate::frame::DrawLod::ALL,
            lightmap: None,
        };
        assert_eq!(GpuDraw::new(&item(0.0)).toon[3], 0.0);
        assert_eq!(GpuDraw::new(&item(0.5)).toon[3], 0.5);
        assert_eq!(GpuDraw::new(&item(-0.25)).toon[3], -0.25);
        // Tiny fades still dither; garbage and full values draw everything.
        assert_eq!(GpuDraw::new(&item(1e-6)).toon[3], 1.0 / 256.0);
        assert_eq!(GpuDraw::new(&item(-1e-6)).toon[3], -1.0 / 256.0);
        for v in [1.0, -1.0, 7.0, f32::NAN, f32::INFINITY] {
            assert_eq!(GpuDraw::new(&item(v)).toon[3], 0.0, "{v}");
        }
    }
}
