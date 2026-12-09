//! Render scale: the live frame rendered at a fraction (or multiple) of the output size and
//! resampled to it.
//!
//! Games offer a "render scale" or "resolution scale" option so slow GPUs can render fewer
//! pixels (0.5 shades a quarter of them) while the window, and the HUD drawn over the frame
//! afterwards, keep their full, sharp resolution; fast GPUs can supersample (2.0) instead.
//! Every size-dependent target of the frame (depth, normals, HDR, SSAO, bloom, depth of
//! field, temporal history) follows the scaled size, so the saving is real. The finished,
//! tonemapped frame is rendered into an intermediate texture of the output format and one
//! fullscreen pass resamples it into the output: Catmull-Rom when upscaling (sharper than
//! bilinear), bilinear when downscaling (an exact 2x2 box at 2.0).
//!
//! The scale applies to [`Renderer::prepare`](super::Renderer::prepare) /
//! [`Renderer::record`](super::Renderer::record) only, the path of the game's live view.
//! Screenshots, probe captures and bakes always render at the requested size.

use crate::targets::bind_group;

/// Smallest render scale (a sixteenth of the pixels).
pub const MIN_RENDER_SCALE: f32 = 0.25;
/// Largest render scale (four times the pixels).
pub const MAX_RENDER_SCALE: f32 = 2.0;

/// Clamps a requested render scale into the supported range; non-finite values mean 1.
#[must_use]
pub fn clamp_render_scale(scale: f32) -> f32 {
    if scale.is_finite() {
        scale.clamp(MIN_RENDER_SCALE, MAX_RENDER_SCALE)
    } else {
        1.0
    }
}

/// The size the scene is rendered at for an output of `width` x `height` at `scale`: rounded
/// to whole pixels, at least one pixel and at most `max` per side (the device's texture
/// limit). Scales within half a pixel of 1 give the output size itself.
#[must_use]
pub fn scaled_size(width: u32, height: u32, scale: f32, max: u32) -> (u32, u32) {
    let scale = clamp_render_scale(scale);
    let side = |n: u32| ((n as f32 * scale).round() as u32).clamp(1, max.max(1));
    (side(width), side(height))
}

/// The intermediate color target a scaled frame is rendered into.
#[derive(Debug)]
pub(super) struct ScaledOutput {
    pub size: (u32, u32),
    pub format: wgpu::TextureFormat,
    pub view: wgpu::TextureView,
    /// The resampling pass's source (texture and linear sampler).
    pub group: wgpu::BindGroup,
}

impl ScaledOutput {
    pub fn new(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
        size: (u32, u32),
        format: wgpu::TextureFormat,
    ) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("render scale target"),
            size: wgpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let group = bind_group(
            device,
            "render scale bind group",
            layout,
            &[
                wgpu::BindingResource::TextureView(&view),
                wgpu::BindingResource::Sampler(sampler),
            ],
        );
        Self {
            size,
            format,
            view,
            group,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaled_sizes() {
        assert_eq!(scaled_size(1920, 1080, 1.0, 8192), (1920, 1080));
        assert_eq!(scaled_size(1920, 1080, 0.5, 8192), (960, 540));
        assert_eq!(scaled_size(1920, 1080, 0.75, 8192), (1440, 810));
        assert_eq!(scaled_size(1280, 720, 2.0, 8192), (2560, 1440));
        assert_eq!(scaled_size(1281, 721, 0.5, 8192), (641, 361), "rounded");
        assert_eq!(scaled_size(1, 1, 0.25, 8192), (1, 1), "never empty");
        assert_eq!(
            scaled_size(5000, 100, 2.0, 8192),
            (8192, 200),
            "device limit"
        );
        assert_eq!(
            scaled_size(100, 100, 9.0, 8192),
            (200, 200),
            "clamped scale"
        );
        assert_eq!(scaled_size(100, 100, 0.0, 8192), (25, 25), "clamped scale");
        assert_eq!(scaled_size(100, 100, f32::NAN, 8192), (100, 100));
    }

    #[test]
    fn scale_clamping() {
        assert_eq!(clamp_render_scale(0.1), MIN_RENDER_SCALE);
        assert_eq!(clamp_render_scale(3.0), MAX_RENDER_SCALE);
        assert_eq!(clamp_render_scale(0.8), 0.8);
        assert_eq!(clamp_render_scale(f32::INFINITY), 1.0);
        assert_eq!(clamp_render_scale(f32::NEG_INFINITY), 1.0);
    }
}
