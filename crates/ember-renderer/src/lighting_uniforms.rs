//! GPU layouts of the indirect, area and volumetric lighting data (see [`crate::lighting`]).
//! Each struct mirrors a WGSL struct in `gi.wgsl`, `area.wgsl`, `fx_common.wgsl`,
//! `vfog.wgsl`, `sh_project.wgsl` or `gi_reshade.wgsl`; the layout test pins their sizes.

use bytemuck::{Pod, Zeroable};

use crate::lighting::{MAX_AREA_LIGHTS, MAX_FRAME_VOLUMES};

/// One irradiance volume as the forward shader sees it (`GiVolume`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(crate) struct GpuGiVolume {
    /// World to the unit box `[-1, 1]³`.
    pub world_to_box: [[f32; 4]; 4],
    /// The unit box to the world.
    pub box_to_world: [[f32; 4]; 4],
    /// xyz: probe counts, w: first probe in the frame's probe buffer.
    pub counts_offset: [u32; 4],
    /// x: intensity, y: blend distance, z: normal bias.
    pub params: [f32; 4],
    /// xyz: world half extents.
    pub extents: [f32; 4],
}

/// The frame's irradiance volumes, in layering order (`Gi`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(crate) struct GiUniform {
    /// x: volume count, y: 1 while a bake captures (back faces are flagged in alpha).
    pub count: [u32; 4],
    pub volumes: [GpuGiVolume; MAX_FRAME_VOLUMES],
}

/// One area light (`AreaLight`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(crate) struct GpuAreaLight {
    /// xyz: centre, w: range.
    pub position_range: [f32; 4],
    /// xyz: half-width vector, w: shape (0 rectangle, 1 disc).
    pub right: [f32; 4],
    /// xyz: half-height vector, w: 1 when two-sided.
    pub up: [f32; 4],
    /// rgb: emitted radiance (color × intensity / area), w: index of the first shadow tile
    /// (−1: unshadowed).
    pub radiance: [f32; 4],
}

/// The frame's area lights (`AreaLights`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(crate) struct AreaUniform {
    /// x: light count.
    pub count: [u32; 4],
    pub lights: [GpuAreaLight; MAX_AREA_LIGHTS],
}

/// Screen-space reflections and the application of volumetric fog (`ScreenFx`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(crate) struct ScreenFxUniform {
    /// View space of this frame to clip space of the previous one.
    pub reproject: [[f32; 4]; 4],
    /// Inverse projection (linear depth reconstruction).
    pub inv_proj: [[f32; 4]; 4],
    /// x: reflections on, y: max roughness, z: thickness, w: max distance.
    pub ssr: [f32; 4],
    /// x: steps, y: intensity, z: highest history mip, w: noise offset.
    pub ssr2: [f32; 4],
    /// x: volumetric fog on, y: distance, z: depth slices.
    pub vfog: [f32; 4],
    /// xy: reciprocal of the froxel grid's size in pixels, z: frame width in pixels (the row
    /// length of the linear depth buffer).
    pub vfog_grid: [f32; 4],
    /// x: screen-space GI replaces SSAO (lighting binding 7 holds its irradiance), y:
    /// intensity.
    pub ssgi: [f32; 4],
}

/// Parameters of the volumetric fog compute passes (`Vfog`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(crate) struct VfogUniform {
    pub inv_proj: [[f32; 4]; 4],
    /// View to world (the camera transform).
    pub inv_view: [[f32; 4]; 4],
    /// World to the previous frame's view and its projection (temporal reprojection).
    pub prev_view: [[f32; 4]; 4],
    pub prev_proj: [[f32; 4]; 4],
    /// x, y: froxel columns and rows, z: depth slices, w: frame index.
    pub grid: [u32; 4],
    /// x: distance, y: density, z: height falloff, w: base height.
    pub medium: [f32; 4],
    /// rgb: albedo, w: anisotropy.
    pub albedo: [f32; 4],
    /// x: sun, y: local lights, z: ambient intensity, w: history weight (0: no history).
    pub intensity: [f32; 4],
    /// x, y: viewport size, z: tile size in pixels, w: depth jitter (0..1).
    pub screen: [f32; 4],
}

/// One spherical-harmonics projection dispatch (`ShParams`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(crate) struct ShProjectUniform {
    /// x: probe index, y: face size.
    pub probe: [u32; 4],
    /// Forward vector of each cube face's capture camera.
    pub forward: [[f32; 4]; 6],
    /// Up vector of each cube face's capture camera.
    pub up: [[f32; 4]; 6],
}

/// One relight dispatch of dynamic irradiance volumes (`ReshadeParams` in
/// `gi_reshade.wgsl`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(crate) struct ReshadeUniform {
    /// x: surface face size, y: first job of the dispatch.
    pub size: [u32; 4],
    /// x: sky intensity, y: 1 when the sky shows.
    pub sky: [f32; 4],
    /// rgb: sky tint.
    pub sky_tint: [f32; 4],
    /// rgb: clear colour.
    pub clear: [f32; 4],
    /// Forward vector of each cube face's capture camera.
    pub forward: [[f32; 4]; 6],
    /// Up vector of each cube face's capture camera.
    pub up: [[f32; 4]; 6],
}

/// One probe of a relight dispatch (`RelightJob` in `gi_reshade.wgsl`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(crate) struct RelightJob {
    /// x: probe index, y: surface cache slot.
    pub ids: [u32; 4],
    /// xyz: world position of the probe.
    pub position: [f32; 4],
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_match_wgsl() {
        assert_eq!(size_of::<GpuGiVolume>(), 64 + 64 + 3 * 16);
        assert_eq!(size_of::<GiUniform>(), 16 + MAX_FRAME_VOLUMES * 176);
        assert_eq!(size_of::<GpuAreaLight>(), 4 * 16);
        assert_eq!(size_of::<AreaUniform>(), 16 + MAX_AREA_LIGHTS * 64);
        assert_eq!(size_of::<ScreenFxUniform>(), 128 + 5 * 16);
        assert_eq!(size_of::<VfogUniform>(), 256 + 5 * 16);
        assert_eq!(size_of::<ShProjectUniform>(), 16 + 12 * 16);
        assert_eq!(size_of::<ReshadeUniform>(), 4 * 16 + 12 * 16);
        assert_eq!(size_of::<RelightJob>(), 32);
    }
}
