//! GPU-visible data layouts (must match the WGSL structs) and the CPU-side frame preparation
//! helpers that fill them: draw batching, point light selection, SSAO kernel generation.

use bytemuck::{Pod, Zeroable};
use glam::{Mat3, Mat4, Vec3};

use crate::frame::{DrawItem, PointLightDesc};
use crate::math::Frustum;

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
/// Number of SSAO kernel vectors uploaded.
pub(crate) const SSAO_KERNEL_SIZE: usize = 32;
/// Number of SSAO samples taken per pixel.
pub(crate) const SSAO_SAMPLES: u32 = 16;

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
}

impl ViewUniform {
    pub(crate) fn new(view: Mat4, proj: Mat4, camera_pos: Vec3, width: u32, height: u32) -> Self {
        let view_proj = proj * view;
        let (w, h) = (width.max(1) as f32, height.max(1) as f32);
        Self {
            view_proj: view_proj.to_cols_array_2d(),
            view: view.to_cols_array_2d(),
            proj: proj.to_cols_array_2d(),
            inv_proj: proj.inverse().to_cols_array_2d(),
            inv_view_proj: view_proj.inverse().to_cols_array_2d(),
            camera_pos: camera_pos.extend(1.0).to_array(),
            viewport: [w, h, 1.0 / w, 1.0 / h],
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
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct GpuDraw {
    pub model: [[f32; 4]; 4],
    pub normal_matrix: [[f32; 4]; 4],
    pub base_color: [f32; 4],
    pub emissive: [f32; 4],
    pub params: [f32; 4],
    /// Alpha cutoff, alpha mode id, per-vertex facing flag (deformed draws whose joints mix
    /// mirrored and unmirrored transforms), unused.
    pub alpha: [f32; 4],
    /// First joint matrix, joint count, first morph weight, morph target count (all zero for
    /// rigid draws).
    pub deform: [u32; 4],
}

impl GpuDraw {
    pub(crate) fn new(item: &DrawItem) -> Self {
        let m = &item.material;
        let model = item.transform;
        let m3 = Mat3::from_mat4(model);
        let det = m3.determinant();
        let normal = if det.abs() > 1e-20 && det.is_finite() {
            m3.inverse().transpose()
        } else {
            m3
        };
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
        Self {
            model: model.to_cols_array_2d(),
            normal_matrix: Mat4::from_mat3(normal).to_cols_array_2d(),
            base_color: base.to_array(),
            emissive: emissive.extend(0.0).to_array(),
            params: [
                sanitize(m.metallic, 0.0, 1.0, 0.0),
                sanitize(m.roughness, 0.0, 1.0, 0.5),
                sanitize(m.normal_scale, -10.0, 10.0, 1.0),
                sanitize(m.occlusion_strength, 0.0, 1.0, 1.0),
            ],
            alpha: [m.alpha_mode.cutoff(), m.alpha_mode.shader_id(), 0.0, 0.0],
            deform: [0; 4],
        }
    }
}

/// Per-frame UV transform rows of one material bind group (5 textures × 2 rows).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct UvTransformUniform {
    pub rows: [[f32; 4]; 10],
}

impl UvTransformUniform {
    pub(crate) fn new(transforms: &[crate::frame::UvTransform; 5]) -> Self {
        let mut rows = [[0.0; 4]; 10];
        for (i, t) in transforms.iter().enumerate() {
            let [r0, r1] = t.rows();
            rows[i * 2] = [r0[0], r0[1], r0[2], 0.0];
            rows[i * 2 + 1] = [r1[0], r1[1], r1[2], 0.0];
        }
        Self { rows }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub(crate) struct GpuPointLight {
    pub position_range: [f32; 4],
    pub color: [f32; 4],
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
    pub env_params: [f32; 4],
    pub counts: [u32; 4],
    pub points: [GpuPointLight; MAX_POINT_LIGHTS],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct SsaoUniform {
    pub proj: [[f32; 4]; 4],
    pub inv_proj: [[f32; 4]; 4],
    pub kernel: [[f32; 4]; SSAO_KERNEL_SIZE],
    pub params: [f32; 4],
}

/// Small `vec4` parameter blocks (bloom, tonemap, sky).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct Params4 {
    pub params: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct LineVertex {
    pub position: [f32; 3],
    pub color: [f32; 4],
}

/// Deterministic xorshift PRNG (stable SSAO kernels across runs and platforms).
#[derive(Debug)]
pub(crate) struct XorShift(u32);

impl XorShift {
    pub(crate) fn new(seed: u32) -> Self {
        Self(seed.max(1))
    }

    /// Uniform value in `[0, 1)`.
    pub(crate) fn next_f32(&mut self) -> f32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        (x >> 8) as f32 / (1u32 << 24) as f32
    }
}

/// Hemisphere kernel (z >= 0) with samples concentrated near the origin.
pub(crate) fn ssao_kernel() -> [[f32; 4]; SSAO_KERNEL_SIZE] {
    let mut rng = XorShift::new(0x5EED_A0A0);
    let mut kernel = [[0.0; 4]; SSAO_KERNEL_SIZE];
    for (i, k) in kernel.iter_mut().enumerate() {
        let v = loop {
            let v = Vec3::new(
                rng.next_f32() * 2.0 - 1.0,
                rng.next_f32() * 2.0 - 1.0,
                rng.next_f32().max(0.05),
            );
            if v.length_squared() <= 1.0 && v.length_squared() > 1e-4 {
                break v.normalize();
            }
        };
        let t = i as f32 / SSAO_KERNEL_SIZE as f32;
        let scale = 0.1 + 0.9 * t * t;
        let s = v * scale * (0.5 + 0.5 * rng.next_f32());
        *k = [s.x, s.y, s.z, 0.0];
    }
    kernel
}

/// 4x4 tile of random rotation vectors in the XY plane (RGBA32F texels).
pub(crate) fn ssao_noise() -> Vec<f32> {
    let mut rng = XorShift::new(0xC0FF_EE11);
    (0..16)
        .flat_map(|_| {
            let a = rng.next_f32() * std::f32::consts::TAU;
            [a.cos(), a.sin(), 0.0, 0.0]
        })
        .collect()
}

/// Picks the point lights to shade: those whose range sphere intersects the view frustum,
/// nearest first when there are more than [`MAX_POINT_LIGHTS`].
pub(crate) fn select_point_lights(
    lights: &[PointLightDesc],
    frustum: &Frustum,
    camera_pos: Vec3,
) -> Vec<GpuPointLight> {
    let mut candidates: Vec<(f32, GpuPointLight)> = lights
        .iter()
        .filter(|l| {
            l.position.is_finite()
                && l.color.is_finite()
                && l.intensity.is_finite()
                && l.intensity > 0.0
                && l.range.is_finite()
                && l.range > 0.0
                && frustum.intersects_sphere(l.position, l.range)
        })
        .map(|l| {
            let dist = (l.position - camera_pos).length() - l.range;
            let color = clamp_radiance(l.color.max(Vec3::ZERO) * l.intensity);
            (
                dist,
                GpuPointLight {
                    position_range: l.position.extend(l.range).to_array(),
                    color: color.extend(0.0).to_array(),
                },
            )
        })
        .collect();
    if candidates.len() > MAX_POINT_LIGHTS {
        candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
        candidates.truncate(MAX_POINT_LIGHTS);
    }
    candidates.into_iter().map(|(_, l)| l).collect()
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
    pub material: usize,
    pub mesh: usize,
    pub draw: u32,
}

/// Sorts `items` by (cull mode, winding, material, mesh), appends their draw indices to `instances`
/// and returns the merged batches.
pub(crate) fn build_batches(items: &mut [SortItem], instances: &mut Vec<u32>) -> Vec<Batch> {
    items.sort_unstable_by_key(|i| {
        (
            i.double_sided,
            i.mirrored,
            i.masked,
            i.deformed,
            i.material,
            i.mesh,
            i.draw,
        )
    });
    merge_batches(items, instances)
}

/// Appends the draws of `items` to `instances` in the given order and merges consecutive
/// draws with identical state into instanced batches (no reordering: used for back-to-front
/// sorted transparent draws, where instance order equals draw order).
pub(crate) fn merge_batches(items: &[SortItem], instances: &mut Vec<u32>) -> Vec<Batch> {
    let mut batches: Vec<Batch> = Vec::new();
    for item in items.iter() {
        let index = instances.len() as u32;
        instances.push(item.draw);
        match batches.last_mut() {
            Some(b)
                if b.mesh == item.mesh
                    && b.material == item.material
                    && b.double_sided == item.double_sided
                    && b.mirrored == item.mirrored
                    && b.masked == item.masked
                    && b.deformed == item.deformed =>
            {
                b.count += 1;
            }
            _ => batches.push(Batch {
                mesh: item.mesh,
                material: item.material,
                double_sided: item.double_sided,
                mirrored: item.mirrored,
                masked: item.masked,
                deformed: item.deformed,
                first: index,
                count: 1,
            }),
        }
    }
    batches
}

/// Number of bloom mips for a half-resolution chain of the given size (0 = no bloom).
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
    use crate::frame::{CameraDesc, MaterialParams, MeshHandle};
    use glam::Vec4;

    #[test]
    fn layouts_match_wgsl() {
        assert_eq!(size_of::<ViewUniform>(), 352);
        assert_eq!(size_of::<GpuDraw>(), 208);
        assert_eq!(size_of::<UvTransformUniform>(), 160);
        assert_eq!(size_of::<GpuPointLight>(), 32);
        assert_eq!(size_of::<LightsUniform>(), 32 + 256 + 6 * 16 + 16 + 64 * 32);
        assert_eq!(size_of::<SsaoUniform>(), 128 + 32 * 16 + 16);
        assert_eq!(size_of::<LineVertex>(), 28);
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
            deform: None,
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
            deform: None,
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
            deform: None,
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
                material: 1,
                mesh: 5,
                draw: 0,
            },
            SortItem {
                double_sided: false,
                mirrored: false,
                masked: false,
                deformed: false,
                material: 0,
                mesh: 5,
                draw: 1,
            },
            SortItem {
                double_sided: false,
                mirrored: false,
                masked: false,
                deformed: false,
                material: 1,
                mesh: 5,
                draw: 2,
            },
            SortItem {
                double_sided: true,
                mirrored: false,
                masked: false,
                deformed: false,
                material: 1,
                mesh: 5,
                draw: 3,
            },
            SortItem {
                double_sided: false,
                mirrored: false,
                masked: false,
                deformed: false,
                material: 1,
                mesh: 2,
                draw: 4,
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
    fn point_light_selection() {
        let cam = CameraDesc::look_at(Vec3::ZERO, Vec3::NEG_Z, 1.0, 0.1, 100.0);
        let frustum = Frustum::from_view_proj(&(cam.projection(1.0) * cam.view));
        let light = |z: f32| PointLightDesc {
            position: Vec3::new(0.0, 0.0, z),
            color: Vec3::ONE,
            intensity: 1.0,
            range: 1.0,
        };
        let mut lights: Vec<PointLightDesc> =
            (0..100).map(|i| light(-2.0 - i as f32 * 0.5)).collect();
        lights.push(light(50.0)); // behind the camera
        lights.push(PointLightDesc {
            intensity: f32::NAN,
            ..light(-3.0)
        });
        lights.push(PointLightDesc {
            range: 0.0,
            ..light(-3.0)
        });
        let selected = select_point_lights(&lights, &frustum, Vec3::ZERO);
        assert_eq!(selected.len(), MAX_POINT_LIGHTS);
        // The nearest lights are kept.
        let max_z = selected
            .iter()
            .map(|l| -l.position_range[2])
            .fold(0.0, f32::max);
        assert!(max_z <= 2.0 + 0.5 * (MAX_POINT_LIGHTS as f32 - 1.0) + 1e-3);
        assert!(selected.iter().all(|l| l.position_range[2] < 0.0));
        assert_eq!(
            select_point_lights(&lights[..3], &frustum, Vec3::ZERO).len(),
            3
        );
    }

    #[test]
    fn ssao_kernel_is_a_hemisphere() {
        let k = ssao_kernel();
        for v in k {
            let v = Vec3::from_slice(&v[..3]);
            assert!(v.z > 0.0);
            assert!(v.length() <= 1.0 + 1e-5 && v.length() > 0.0);
        }
        assert_eq!(k, ssao_kernel(), "deterministic");
        let noise = ssao_noise();
        assert_eq!(noise.len(), 64);
        for n in noise.chunks(4) {
            assert!((Vec3::new(n[0], n[1], n[2]).length() - 1.0).abs() < 1e-5);
        }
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
            deform: None,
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
            material: 0,
            mesh,
            draw,
        };
        let mut instances = Vec::new();
        let batches = merge_batches(&[s(1, 5), s(1, 2), s(2, 0), s(1, 9)], &mut instances);
        assert_eq!(instances, vec![5, 2, 0, 9]);
        assert_eq!(batches.len(), 3);
        assert_eq!((batches[0].first, batches[0].count), (0, 2));
    }
}
