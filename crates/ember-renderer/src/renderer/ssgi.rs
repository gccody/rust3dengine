//! Screen-space global illumination ([`crate::ScreenSpaceGiSettings`]): one bounce of the
//! light on screen, in four compute passes before the forward pass.
//!
//! The forward renderer has no G-buffer of albedo, so the bounce is not composited after
//! the fact: the passes produce *irradiance*, and the forward shader multiplies it by the
//! surface's diffuse colour like any other diffuse light. And since its fragment stage
//! already samples the 16 textures WebGPU allows, the result takes the SSAO target's slot:
//! with SSGI on, binding 7 of the lighting group is this effect's full-resolution RGBA16F
//! image instead of the R8 occlusion, and SSAO does not run (the rays' misses are the
//! visibility it would estimate; Unreal's SSGI replaces its AO the same way).
//!
//! * **Trace** (half resolution): a few cosine-weighted rays per pixel are marched through
//!   the linear depth buffer the screen effects already write. A hit reads the previous
//!   frame's HDR image (the reflection history, reprojected, from a blurred mip), so what
//!   the bounce sees includes last frame's bounce: light keeps bouncing over frames. A miss
//!   counts for the probes: `rgb` is the hits' light averaged over every ray, `a` the
//!   fraction that missed, and the forward shader computes
//!   `irradiance = rgb + a × (volume, probe or sky irradiance)`, so screen-space and probe
//!   light blend ray by ray rather than one replacing the other.
//! * **Temporal** (half resolution): the result is reprojected to where each surface was
//!   last frame and averaged with it exponentially; taps whose depth shows another surface
//!   are rejected, so disocclusions start over instead of smearing.
//! * **Denoise** (half resolution, twice): an edge-aware à-trous filter, steps 1 and 2.
//! * **Resolve** (full resolution): depth-guided upsampling into the image the forward pass
//!   reads.
//!
//! Half-resolution data lives in storage buffers (RGBA16F packed in two words), which every
//! backend can write. The targets exist only while a frame uses the effect, are sized with
//! the view and dropped (with the lighting group rebuilt) when it is turned off.

use bytemuck::{Pod, Zeroable};
use glam::Mat4;

use super::Renderer;
use super::passes::finite_or;
use crate::gpu_util::{
    self, HDR_FORMAT, layout, sampler_entry, src, storage_entry, storage_texture_entry,
    texture_entry, uniform_entry,
};
use crate::lighting::ScreenSpaceGiSettings;
use crate::pipelines::storage_rw_entry;
use crate::targets::{Targets, bind_group};

const CS: wgpu::ShaderStages = wgpu::ShaderStages::COMPUTE;
/// Weight of the reprojected history in the temporal accumulation (about 12 frames) while
/// the view or the scene changes.
pub(crate) const SSGI_HISTORY_WEIGHT: f32 = 0.92;
/// Weight of the history once the view has been still for a while (about 40 frames): a
/// still view keeps refining its average, so the few rays per pixel stop showing as
/// blotches up close, where the denoiser's footprint covers little of the surface.
pub(crate) const SSGI_STILL_HISTORY_WEIGHT: f32 = 0.975;

/// The history weight after `still` frames of an unchanged view and scene: a running
/// average (`1 - 1 / (n + 2)`, every frame weighs the same) between the moving weight and
/// the still one, so the result converges as fast as an average can and then keeps
/// [`SSGI_STILL_HISTORY_WEIGHT`]'s long memory.
#[must_use]
pub(crate) fn history_weight(still: u32) -> f32 {
    (1.0 - 1.0 / (still as f32 + 2.0)).clamp(SSGI_HISTORY_WEIGHT, SSGI_STILL_HISTORY_WEIGHT)
}
/// Bytes per half-resolution texel of an RGBA16F buffer.
const TEXEL_BYTES: u64 = 8;

/// Parameters of the SSGI passes (`Ssgi` in `ssgi_common.wgsl`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(crate) struct SsgiUniform {
    pub proj: [[f32; 4]; 4],
    pub inv_proj: [[f32; 4]; 4],
    pub reproject: [[f32; 4]; 4],
    pub to_prev_view: [[f32; 4]; 4],
    /// Full width and height, half width and height.
    pub size: [u32; 4],
    /// x: max distance, y: thickness, z: history weight, w: highest history mip.
    pub params: [f32; 4],
    /// x: rays, y: steps, z: noise offset, w: 1 when the history image is valid.
    pub params2: [f32; 4],
}

/// The compute pipelines (built the first time a frame enables the effect).
#[derive(Debug)]
pub(super) struct SsgiPipelines {
    trace_layout: wgpu::BindGroupLayout,
    temporal_layout: wgpu::BindGroupLayout,
    denoise_layout: wgpu::BindGroupLayout,
    resolve_layout: wgpu::BindGroupLayout,
    trace: wgpu::ComputePipeline,
    temporal: wgpu::ComputePipeline,
    denoise: wgpu::ComputePipeline,
    resolve: wgpu::ComputePipeline,
    /// The parameters of every pass.
    pub(super) uniform: wgpu::Buffer,
    /// The denoiser's step (1 and 2), one small uniform per pass.
    steps: [wgpu::Buffer; 2],
}

impl SsgiPipelines {
    pub(super) fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let float = wgpu::TextureSampleType::Float { filterable: true };
        let d2 = wgpu::TextureViewDimension::D2;
        let trace_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ssgi trace layout"),
            entries: &[
                uniform_entry(0, CS, false),
                storage_entry(1, CS),
                texture_entry(2, CS, float, d2),
                texture_entry(3, CS, float, d2),
                sampler_entry(4, CS, wgpu::SamplerBindingType::Filtering),
                storage_rw_entry(5, CS),
                storage_rw_entry(6, CS),
            ],
        });
        let temporal_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ssgi temporal layout"),
            entries: &[
                uniform_entry(0, CS, false),
                storage_entry(1, CS),
                storage_entry(2, CS),
                storage_entry(3, CS),
                storage_entry(4, CS),
                storage_rw_entry(5, CS),
            ],
        });
        let denoise_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ssgi denoise layout"),
            entries: &[
                uniform_entry(0, CS, false),
                storage_entry(1, CS),
                storage_entry(2, CS),
                texture_entry(3, CS, float, d2),
                storage_rw_entry(4, CS),
                uniform_entry(5, CS, false),
            ],
        });
        let resolve_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ssgi resolve layout"),
            entries: &[
                uniform_entry(0, CS, false),
                storage_entry(1, CS),
                storage_entry(2, CS),
                storage_entry(3, CS),
                storage_texture_entry(4, d2),
            ],
        });
        let pipeline = |label: &str, bind: &wgpu::BindGroupLayout, pass: &str, entry: &str| {
            let module = gpu_util::shader(
                device,
                label,
                &[src::FX_COMMON, src::NORMAL_PACK, src::SSGI_COMMON, pass],
            );
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(label),
                layout: Some(&layout(device, label, &[bind])),
                module: &module,
                entry_point: Some(entry),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                cache: None,
            })
        };
        let trace = pipeline("ssgi trace", &trace_layout, src::SSGI_TRACE, "cs_trace");
        let temporal = pipeline(
            "ssgi temporal",
            &temporal_layout,
            src::SSGI_TEMPORAL,
            "cs_temporal",
        );
        let denoise = pipeline(
            "ssgi denoise",
            &denoise_layout,
            src::SSGI_DENOISE,
            "cs_denoise",
        );
        let resolve = pipeline(
            "ssgi resolve",
            &resolve_layout,
            src::SSGI_RESOLVE,
            "cs_resolve",
        );
        let steps = [1u32, 2].map(|s| {
            let b = super::uniform_buffer(device, "ssgi denoise step", 16);
            queue.write_buffer(&b, 0, bytemuck::cast_slice(&[s, 0, 0, 0]));
            b
        });
        Self {
            uniform: super::uniform_buffer(
                device,
                "ssgi parameters",
                size_of::<SsgiUniform>() as u64,
            ),
            trace_layout,
            temporal_layout,
            denoise_layout,
            resolve_layout,
            trace,
            temporal,
            denoise,
            resolve,
            steps,
        }
    }
}

/// The effect's buffers and bind groups for one view size.
#[derive(Debug)]
pub(crate) struct SsgiTargets {
    /// Full-resolution result read by the forward pass (lighting group binding 7).
    pub output: wgpu::TextureView,
    /// Half-resolution size.
    half: (u32, u32),
    /// Trace writing depth `i` (`[i]`).
    trace: [wgpu::BindGroup; 2],
    /// Accumulation into `accum[i]` from `accum[1 - i]`.
    temporal: [wgpu::BindGroup; 2],
    /// Denoise pass 1 (`accum[i]` → scratch) and pass 2 (scratch → raw).
    denoise: [wgpu::BindGroup; 2],
    /// Denoise pass 2 reading depth `[i]`.
    denoise2: [wgpu::BindGroup; 2],
    /// Resolve of `[i][denoised]`.
    resolve: [[wgpu::BindGroup; 2]; 2],
    /// Which accumulation buffer the next frame writes.
    current: usize,
    /// Main frame that last accumulated (its result is the next frame's history).
    pub(super) last_frame: Option<u64>,
    /// Whether that frame's rays could read a previous image (else its result is only
    /// misses, which would linger in the average).
    last_traced: bool,
    /// Bytes of GPU memory.
    pub(super) bytes: u64,
}

impl SsgiTargets {
    /// Buffers for the view of `targets`, reading its normals and its screen effects'
    /// linear depth and history (`None` until those exist).
    pub(super) fn new(
        device: &wgpu::Device,
        pipelines: &SsgiPipelines,
        targets: &Targets,
        sampler: &wgpu::Sampler,
    ) -> Option<Self> {
        let fx = targets.fx.as_ref()?;
        let history = &fx.history.as_ref()?.view;
        let size = (targets.width.max(1), targets.height.max(1));
        let half = (size.0.div_ceil(2), size.1.div_ceil(2));
        let texels = u64::from(half.0) * u64::from(half.1);
        let buffer = |label: &str, bytes: u64| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: bytes.max(16),
                usage: wgpu::BufferUsages::STORAGE,
                mapped_at_creation: false,
            })
        };
        let raw = buffer("ssgi raw", texels * TEXEL_BYTES);
        let scratch = buffer("ssgi scratch", texels * TEXEL_BYTES);
        let accum = [
            buffer("ssgi accumulation a", texels * TEXEL_BYTES),
            buffer("ssgi accumulation b", texels * TEXEL_BYTES),
        ];
        let depth = [
            buffer("ssgi depth a", texels * 4),
            buffer("ssgi depth b", texels * 4),
        ];
        let output = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("ssgi output"),
                size: wgpu::Extent3d {
                    width: size.0,
                    height: size.1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: HDR_FORMAT,
                usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&wgpu::TextureViewDescriptor::default());
        let u = || pipelines.uniform.as_entire_binding();
        let view = wgpu::BindingResource::TextureView;
        let trace = [0, 1].map(|i| {
            bind_group(
                device,
                "ssgi trace group",
                &pipelines.trace_layout,
                &[
                    u(),
                    fx.linear_depth.as_entire_binding(),
                    view(&targets.normal_view),
                    view(history),
                    wgpu::BindingResource::Sampler(sampler),
                    raw.as_entire_binding(),
                    depth[i].as_entire_binding(),
                ],
            )
        });
        let temporal = [0, 1].map(|i| {
            bind_group(
                device,
                "ssgi temporal group",
                &pipelines.temporal_layout,
                &[
                    u(),
                    raw.as_entire_binding(),
                    depth[i].as_entire_binding(),
                    accum[1 - i].as_entire_binding(),
                    depth[1 - i].as_entire_binding(),
                    accum[i].as_entire_binding(),
                ],
            )
        });
        let denoise = [0, 1].map(|i| {
            bind_group(
                device,
                "ssgi denoise group",
                &pipelines.denoise_layout,
                &[
                    u(),
                    accum[i].as_entire_binding(),
                    depth[i].as_entire_binding(),
                    view(&targets.normal_view),
                    scratch.as_entire_binding(),
                    pipelines.steps[0].as_entire_binding(),
                ],
            )
        });
        // The second pass needs this frame's depth too: both depth buffers get a group.
        let denoise2 = [0, 1].map(|i| {
            bind_group(
                device,
                "ssgi denoise group (step 2)",
                &pipelines.denoise_layout,
                &[
                    u(),
                    scratch.as_entire_binding(),
                    depth[i].as_entire_binding(),
                    view(&targets.normal_view),
                    raw.as_entire_binding(),
                    pipelines.steps[1].as_entire_binding(),
                ],
            )
        });
        let resolve = [0, 1].map(|i| {
            [false, true].map(|denoised| {
                bind_group(
                    device,
                    "ssgi resolve group",
                    &pipelines.resolve_layout,
                    &[
                        u(),
                        if denoised {
                            raw.as_entire_binding()
                        } else {
                            accum[i].as_entire_binding()
                        },
                        depth[i].as_entire_binding(),
                        fx.linear_depth.as_entire_binding(),
                        view(&output),
                    ],
                )
            })
        });
        let bytes = texels * (TEXEL_BYTES * 4 + 8) + u64::from(size.0) * u64::from(size.1) * 8;
        Some(Self {
            output,
            half,
            trace,
            temporal,
            denoise,
            denoise2,
            resolve,
            current: 0,
            last_frame: None,
            last_traced: false,
            bytes,
        })
    }
}

/// What a frame's SSGI passes do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct SsgiPlan {
    /// The buffer pair this frame writes.
    pub current: usize,
    /// The denoiser runs.
    pub denoise: bool,
}

/// Whether `settings` turn SSGI on for a frame that is not a capture or a data view.
#[must_use]
pub(super) fn wanted(settings: &ScreenSpaceGiSettings, allowed: bool) -> bool {
    allowed && settings.is_active()
}

impl Renderer {
    /// Uploads the frame's SSGI parameters and picks its buffers (the targets exist).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn prepare_ssgi(
        &mut self,
        ctx: &crate::context::GpuContext,
        settings: &ScreenSpaceGiSettings,
        camera: &super::screen_fx::FxCamera,
        prev: Option<(Mat4, Mat4)>,
        history_valid: bool,
        history_mips: u32,
        frame_number: u64,
    ) -> Option<SsgiPlan> {
        let still = self.settle.frames();
        let pipelines = self.fx.ssgi_pipelines.as_ref()?;
        let targets = self.targets.as_mut()?.fx.as_mut()?.ssgi.as_mut()?;
        let current = targets.current;
        targets.current ^= 1;
        let accumulate = settings.temporal
            && prev.is_some()
            && targets.last_traced
            && targets.last_frame.is_some_and(|f| f + 1 == frame_number);
        targets.last_frame = Some(frame_number);
        targets.last_traced = history_valid;
        let (rays, steps) = settings.quality.gi_rays();
        let inv_view = camera.view.inverse();
        let (prev_view, prev_proj) = prev.unwrap_or((camera.view, camera.proj));
        let uniform = SsgiUniform {
            proj: camera.proj.to_cols_array_2d(),
            inv_proj: camera.proj.inverse().to_cols_array_2d(),
            reproject: (prev_proj * prev_view * inv_view).to_cols_array_2d(),
            to_prev_view: (prev_view * inv_view).to_cols_array_2d(),
            size: [camera.width, camera.height, targets.half.0, targets.half.1],
            params: [
                finite_or(settings.max_distance, 6.0).clamp(0.1, 1e4),
                finite_or(settings.thickness, 0.5).clamp(1e-3, 1e3),
                if accumulate {
                    history_weight(still)
                } else {
                    0.0
                },
                history_mips.saturating_sub(1) as f32,
            ],
            params2: [
                rays as f32,
                steps as f32,
                // A new noise every frame when the frames are averaged, a fixed one
                // otherwise (a still image stays still).
                if settings.temporal {
                    (frame_number % 1024) as f32
                } else {
                    0.0
                },
                if history_valid { 1.0 } else { 0.0 },
            ],
        };
        ctx.queue
            .write_buffer(&pipelines.uniform, 0, bytemuck::bytes_of(&uniform));
        Some(SsgiPlan {
            current,
            denoise: settings.denoise,
        })
    }

    /// Records the SSGI passes (after the linear depth pass, before the forward pass).
    pub(super) fn encode_ssgi(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        plan: Option<SsgiPlan>,
        targets: &Targets,
    ) {
        let (Some(plan), Some(pipelines), Some(t)) = (
            plan,
            &self.fx.ssgi_pipelines,
            targets.fx.as_ref().and_then(|f| f.ssgi.as_ref()),
        ) else {
            return;
        };
        let i = plan.current;
        let (hw, hh) = t.half;
        let half_groups = (hw.div_ceil(8), hh.div_ceil(8));
        let mut pass = |label: &str,
                        pipeline: &wgpu::ComputePipeline,
                        group: &wgpu::BindGroup,
                        groups: (u32, u32)| {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some(label),
                timestamp_writes: self.compute_timestamps(),
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, group, &[]);
            pass.dispatch_workgroups(groups.0, groups.1, 1);
        };
        pass("ssgi trace", &pipelines.trace, &t.trace[i], half_groups);
        pass(
            "ssgi temporal",
            &pipelines.temporal,
            &t.temporal[i],
            half_groups,
        );
        if plan.denoise {
            pass(
                "ssgi denoise",
                &pipelines.denoise,
                &t.denoise[i],
                half_groups,
            );
            pass(
                "ssgi denoise (step 2)",
                &pipelines.denoise,
                &t.denoise2[i],
                half_groups,
            );
        }
        pass(
            "ssgi resolve",
            &pipelines.resolve,
            &t.resolve[i][usize::from(plan.denoise)],
            (targets.width.div_ceil(8), targets.height.div_ceil(8)),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lighting::LightingQuality;

    #[test]
    fn the_uniform_matches_the_shader_struct() {
        // `Ssgi` in ssgi_common.wgsl: four matrices, then three vec4s.
        assert_eq!(size_of::<SsgiUniform>(), 4 * 64 + 3 * 16);
    }

    #[test]
    fn only_active_settings_outside_captures_want_the_passes() {
        let mut s = ScreenSpaceGiSettings {
            enabled: true,
            ..ScreenSpaceGiSettings::default()
        };
        assert!(wanted(&s, true));
        assert!(!wanted(&s, false), "captures and data views skip it");
        s.intensity = 0.0;
        assert!(!wanted(&s, true), "zero intensity is off");
        s.intensity = f32::NAN;
        assert!(!wanted(&s, true));
        assert_eq!(LightingQuality::Low.gi_rays(), (2, 12));
    }

    /// A moving view keeps a short memory; a still one averages every frame evenly, then
    /// keeps the long one, never past it.
    #[test]
    fn a_still_view_remembers_more_frames() {
        assert_eq!(history_weight(0), SSGI_HISTORY_WEIGHT);
        let mut last = 0.0;
        for n in 0..200 {
            let w = history_weight(n);
            assert!(w >= last, "never forgets faster as the view stays still");
            assert!((SSGI_HISTORY_WEIGHT..=SSGI_STILL_HISTORY_WEIGHT).contains(&w));
            last = w;
        }
        assert!(
            (history_weight(20) - (1.0 - 1.0 / 22.0)).abs() < 1e-6,
            "an even average"
        );
        assert_eq!(history_weight(u32::MAX), SSGI_STILL_HISTORY_WEIGHT);
        assert!(
            history_weight(super::super::settle::TEMPORAL_SETTLE_FRAMES)
                >= SSGI_STILL_HISTORY_WEIGHT,
            "the long memory is reached before the view counts as settled"
        );
    }
}
