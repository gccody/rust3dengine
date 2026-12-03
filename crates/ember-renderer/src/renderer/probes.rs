//! Reflection probes: capture into prefiltered cubemaps and per-frame selection.
//!
//! A capture renders the scene six times (one 90° view per cube face) with the regular
//! frame graph into a small HDR target, with the tonemap pass switched to a raw-radiance
//! pass-through, and reads the faces back. They are resampled into a lat-long panorama and
//! handed to the same IBL generator the sky uses, so a probe gets exactly the sky's
//! processing (environment mips, irradiance convolution, GGX prefiltering) and the shader
//! treats both alike. Captures are rare (editor bakes, scene loads), so the read-back stall
//! is acceptable and keeps all of this simple and testable.
//!
//! The capture runs on the renderer's own pipelines; the size-dependent targets of the
//! regular view are set aside during the capture and restored afterwards, so capturing does
//! not disturb the next frame. Probes are captured without other probes (one bounce) and
//! without particles, debug lines, bloom, eye adaptation or depth of field.
//!
//! Every probe keeps its own cubemaps, but the shader samples the (up to four) probes of a
//! frame from two cube arrays, the probe atlas: separate cubemaps would need eight more
//! sampled textures than the WebGPU per-stage limit leaves. A probe is copied into its atlas
//! slot when it becomes bound, so a steady view copies nothing. The atlas is allocated the
//! first time a probe is drawn; scenes without probes only hold a placeholder.

use bytemuck::Zeroable;
use glam::Vec3;

use super::Renderer;
use super::passes::finite_or;
use crate::context::GpuContext;
use crate::effects::{
    MAX_FRAME_PROBES, PROBE_RESOLUTION_RANGE, ProbeHandle, cube_face_basis, cube_face_coords,
    equirect_dir, select_probes,
};
use crate::error::RenderError;
use crate::frame::{CameraDesc, DebugView, FrameDesc};
use crate::gpu_util::HDR_FORMAT;
use crate::ibl::{Environment, IRRADIANCE_SIZE, PROBE_PREFILTER_MIPS, PROBE_PREFILTER_SIZE};
use crate::image_data::RgbaF32Image;
use crate::math::Frustum;
use crate::uniforms::{GpuProbe, MAX_HALF, ProbesUniform, padded_bytes_per_row};

/// Near plane of the capture cameras.
const CAPTURE_NEAR: f32 = 0.05;

/// The cube arrays the shader reads probes from: slot `i` is layers `6i..6i + 6`.
#[derive(Debug)]
pub(super) struct ProbeAtlas {
    specular: wgpu::Texture,
    irradiance: wgpu::Texture,
    pub(super) specular_view: wgpu::TextureView,
    pub(super) irradiance_view: wgpu::TextureView,
    /// The probe copied into each slot.
    slots: [Option<ProbeHandle>; MAX_FRAME_PROBES],
    /// False for the 1×1 placeholder bound until a frame draws a probe.
    allocated: bool,
}

impl ProbeAtlas {
    /// A minimal atlas to bind while no probe is drawn (never sampled: the probe count is 0).
    pub(super) fn placeholder(device: &wgpu::Device) -> Self {
        Self::create(device, (1, 1), (1, 1), false)
    }

    fn allocate(device: &wgpu::Device) -> Self {
        Self::create(
            device,
            (PROBE_PREFILTER_SIZE, PROBE_PREFILTER_MIPS),
            (IRRADIANCE_SIZE, 1),
            true,
        )
    }

    fn create(
        device: &wgpu::Device,
        specular: (u32, u32),
        irradiance: (u32, u32),
        allocated: bool,
    ) -> Self {
        let layers = if allocated {
            6 * MAX_FRAME_PROBES as u32
        } else {
            6
        };
        let texture = |label: &str, (size, mips): (u32, u32)| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: size,
                    height: size,
                    depth_or_array_layers: layers,
                },
                mip_level_count: mips,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: HDR_FORMAT,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            })
        };
        let view = |texture: &wgpu::Texture| {
            texture.create_view(&wgpu::TextureViewDescriptor {
                label: Some("probe atlas view"),
                dimension: Some(wgpu::TextureViewDimension::CubeArray),
                array_layer_count: Some(layers),
                ..Default::default()
            })
        };
        let specular = texture("probe atlas (prefiltered)", specular);
        let irradiance = texture("probe atlas (irradiance)", irradiance);
        Self {
            specular_view: view(&specular),
            irradiance_view: view(&irradiance),
            specular,
            irradiance,
            slots: [None; MAX_FRAME_PROBES],
            allocated,
        }
    }

    /// Records copies of `env`'s cubemaps into `slot`.
    fn copy_into(&mut self, encoder: &mut wgpu::CommandEncoder, slot: usize, env: &Environment) {
        let layer = 6 * slot as u32;
        let copy = |encoder: &mut wgpu::CommandEncoder,
                    source: &wgpu::Texture,
                    target: &wgpu::Texture,
                    mips: u32| {
            for mip in 0..mips.min(source.mip_level_count()) {
                let size = (target.width() >> mip).max(1);
                encoder.copy_texture_to_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: source,
                        mip_level: mip,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    wgpu::TexelCopyTextureInfo {
                        texture: target,
                        mip_level: mip,
                        origin: wgpu::Origin3d {
                            x: 0,
                            y: 0,
                            z: layer,
                        },
                        aspect: wgpu::TextureAspect::All,
                    },
                    wgpu::Extent3d {
                        width: size,
                        height: size,
                        depth_or_array_layers: 6,
                    },
                );
            }
        };
        copy(
            encoder,
            &env.prefiltered_texture,
            &self.specular,
            PROBE_PREFILTER_MIPS,
        );
        copy(encoder, &env.irradiance_texture, &self.irradiance, 1);
    }
}

impl Renderer {
    /// Captures a reflection probe at `position`: renders `frame`'s draws and lights in all
    /// six directions into `resolution`² cube faces (clamped to
    /// [`PROBE_RESOLUTION_RANGE`], rounded to a power of two) and prefilters them like the
    /// sky. The frame's camera, debug view, particles, lines and probes are ignored.
    pub fn capture_reflection_probe(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        position: Vec3,
        resolution: u32,
    ) -> Result<ProbeHandle, RenderError> {
        let environment = self.capture_environment(ctx, frame, position, resolution)?;
        let (index, generation) = self.probe_envs.insert(environment);
        Ok(ProbeHandle { index, generation })
    }

    /// Frees a captured probe. Returns `false` if the handle was already invalid.
    pub fn destroy_reflection_probe(&mut self, probe: ProbeHandle) -> bool {
        let removed = self
            .probe_envs
            .remove(probe.index, probe.generation)
            .is_some();
        // A new probe may reuse the slot of the pool: forget the copy.
        for slot in &mut self.probe_atlas.slots {
            if *slot == Some(probe) {
                *slot = None;
            }
        }
        removed
    }

    /// Number of live reflection probes.
    #[must_use]
    pub fn reflection_probe_count(&self) -> usize {
        self.probe_envs.len()
    }

    /// Whether `probe` refers to a live capture.
    #[must_use]
    pub fn is_reflection_probe(&self, probe: ProbeHandle) -> bool {
        self.probe_envs.get(probe.index, probe.generation).is_some()
    }

    fn capture_environment(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        position: Vec3,
        resolution: u32,
    ) -> Result<Environment, RenderError> {
        if !position.is_finite() {
            return Err(RenderError::InvalidInput(
                "reflection probe position is not finite".into(),
            ));
        }
        let size = resolution
            .clamp(PROBE_RESOLUTION_RANGE.0, PROBE_RESOLUTION_RANGE.1)
            .next_power_of_two()
            .min(PROBE_RESOLUTION_RANGE.1);
        let mut settings = frame.settings.clone();
        settings.auto_exposure.enabled = false;
        settings.bloom.enabled = false;
        settings.fxaa = false;
        settings.msaa_samples = 1;
        settings.depth_of_field.enabled = false;
        let (_, far, _) = frame.camera.sanitized();

        // Set the regular view's targets aside; capture-sized ones are created on demand.
        let saved_targets = self.targets.take();
        self.lighting_group = None;
        self.tonemap_group = None;
        self.tonemap_dof_group = None;
        self.capturing = true;
        let faces = (0..6)
            .map(|face| {
                let (forward, up) = cube_face_basis(face);
                let camera = CameraDesc {
                    view: glam::camera::rh::view::look_at_mat4(position, position + forward, up),
                    position,
                    fov_y_radians: std::f32::consts::FRAC_PI_2,
                    near: CAPTURE_NEAR,
                    far: far.max(CAPTURE_NEAR * 2.0),
                    ortho_half_height: None,
                    exposure_compensation: 0.0,
                    grading: None,
                    depth_of_field: None,
                };
                let face_frame = FrameDesc {
                    camera,
                    settings: &settings,
                    debug_lines: &[],
                    debug_view: DebugView::Lit,
                    delta_time: 0.0,
                    particle_batches: &[],
                    particles: &[],
                    reflection_probes: &[],
                    ..*frame
                };
                self.render_capture_face(ctx, &face_frame, size)
            })
            .collect::<Result<Vec<_>, _>>();
        self.capturing = false;
        self.targets = saved_targets;
        self.lighting_group = None;
        self.tonemap_group = None;
        self.tonemap_dof_group = None;
        let faces = faces?;
        let panorama = cube_faces_to_equirect(&faces, size);
        self.ibl.generate_probe(&ctx.device, &ctx.queue, &panorama)
    }

    /// Renders one face into an HDR target and reads it back as linear RGBA floats (top row
    /// first).
    fn render_capture_face(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        size: u32,
    ) -> Result<Vec<f32>, RenderError> {
        let device = &ctx.device;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("probe capture face"),
            size: wgpu::Extent3d {
                width: size,
                height: size,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: HDR_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let padded = padded_bytes_per_row(size, 8);
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("probe capture readback"),
            size: u64::from(padded) * u64::from(size),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("probe capture face"),
        });
        self.encode_frame(ctx, &mut encoder, frame, &view, HDR_FORMAT, size, size);
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded),
                    rows_per_image: Some(size),
                },
            },
            wgpu::Extent3d {
                width: size,
                height: size,
                depth_or_array_layers: 1,
            },
        );
        // Submitted per face: every face rewrites the same uniform buffers.
        ctx.queue.submit([encoder.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        buffer.map_async(wgpu::MapMode::Read, .., move |result| {
            // The receiver only disappears if this function already returned.
            let _ = tx.send(result);
        });
        device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| RenderError::Readback(e.to_string()))?;
        rx.recv()
            .map_err(|e| RenderError::Readback(e.to_string()))?
            .map_err(|e| RenderError::Readback(e.to_string()))?;
        let mut pixels = Vec::with_capacity(size as usize * size as usize * 4);
        {
            let mapped = buffer
                .get_mapped_range(..)
                .map_err(|e| RenderError::Readback(e.to_string()))?;
            let row = size as usize * 8;
            for chunk in mapped.chunks(padded as usize).take(size as usize) {
                for half in chunk[..row].as_chunks::<2>().0 {
                    pixels.push(f16_to_f32(u16::from_le_bytes(*half)));
                }
            }
        }
        buffer.unmap();
        Ok(pixels)
    }

    /// Picks this frame's probes, uploads their parameters and copies newly bound probes
    /// into the atlas (allocating it, and rebinding the lighting group, on first use).
    pub(super) fn prepare_probes(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        eye: Vec3,
        frustum: &Frustum,
    ) {
        let mut uniform = ProbesUniform::zeroed();
        let mut bound = [None; MAX_FRAME_PROBES];
        let live: Vec<_> = frame
            .reflection_probes
            .iter()
            .filter(|p| self.is_reflection_probe(p.probe))
            .copied()
            .collect();
        let selected = select_probes(&live, eye, &|b| frustum.intersects_aabb(b));
        for (slot, index) in selected.into_iter().enumerate() {
            let p = &live[index];
            let Some(env) = self.probe_envs.get(p.probe.index, p.probe.generation) else {
                continue;
            };
            let h = p.half_extents();
            uniform.probes[slot] = GpuProbe {
                world_to_box: p.transform.inverse().to_cols_array_2d(),
                capture_mips: p
                    .capture_position
                    .extend((env.prefiltered_mips.saturating_sub(1)) as f32)
                    .to_array(),
                extents_blend: h
                    .extend(finite_or(p.blend_distance, 0.0).clamp(0.0, 1e4))
                    .to_array(),
                params: [
                    finite_or(p.intensity, 1.0).clamp(0.0, MAX_HALF),
                    if p.box_projection { 1.0 } else { 0.0 },
                    0.0,
                    0.0,
                ],
            };
            bound[slot] = Some(p.probe);
            uniform.count[0] = slot as u32 + 1;
        }
        // Capture positions outside the finite range would poison the shader math.
        for probe in &mut uniform.probes[..uniform.count[0] as usize] {
            if !probe.capture_mips.iter().all(|v| v.is_finite()) {
                probe.params[1] = 0.0;
            }
        }
        ctx.queue
            .write_buffer(&self.probes_buffer, 0, bytemuck::bytes_of(&uniform));
        if uniform.count[0] == 0 {
            return;
        }
        if !self.probe_atlas.allocated {
            self.probe_atlas = ProbeAtlas::allocate(&ctx.device);
            self.lighting_group = None;
        }
        let mut encoder = None;
        for (slot, probe) in bound.iter().enumerate() {
            let Some(probe) = *probe else { continue };
            if self.probe_atlas.slots[slot] == Some(probe) {
                continue;
            }
            let Some(env) = self.probe_envs.get(probe.index, probe.generation) else {
                continue;
            };
            let encoder = encoder.get_or_insert_with(|| {
                ctx.device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("probe atlas update"),
                    })
            });
            self.probe_atlas.copy_into(encoder, slot, env);
            self.probe_atlas.slots[slot] = Some(probe);
        }
        // Submitted now: queue order puts the copies before the frame that samples them.
        if let Some(encoder) = encoder {
            ctx.queue.submit([encoder.finish()]);
        }
    }

    /// Whether the frame being encoded is a probe capture (raw radiance output).
    pub(super) fn is_capturing(&self) -> bool {
        self.capturing
    }
}

/// Resamples six rendered cube faces (`size`², RGBA floats, top row first, cameras of
/// [`cube_face_basis`]) into a `4·size × 2·size` lat-long panorama.
fn cube_faces_to_equirect(faces: &[Vec<f32>], size: u32) -> RgbaF32Image {
    let (width, height) = (size * 4, size * 2);
    let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
    let n = size as usize;
    let texel = |face: usize, x: usize, y: usize| -> [f32; 4] {
        let i = (y.min(n - 1) * n + x.min(n - 1)) * 4;
        faces
            .get(face)
            .and_then(|f| f.get(i..i + 4))
            .map_or([0.0; 4], |p| [p[0], p[1], p[2], p[3]])
    };
    for py in 0..height {
        for px in 0..width {
            let dir = equirect_dir(
                (px as f32 + 0.5) / width as f32,
                (py as f32 + 0.5) / height as f32,
            );
            let (face, x, y) = cube_face_coords(dir);
            // Image coordinates of the pixel centres (bilinear, clamped to the face).
            let fx = ((x + 1.0) * 0.5 * size as f32 - 0.5).clamp(0.0, size as f32 - 1.0);
            let fy = ((1.0 - y) * 0.5 * size as f32 - 0.5).clamp(0.0, size as f32 - 1.0);
            let (x0, y0) = (fx.floor() as usize, fy.floor() as usize);
            let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
            let (a, b) = (texel(face, x0, y0), texel(face, x0 + 1, y0));
            let (c, d) = (texel(face, x0, y0 + 1), texel(face, x0 + 1, y0 + 1));
            for k in 0..3 {
                let top = a[k] + (b[k] - a[k]) * tx;
                let bottom = c[k] + (d[k] - c[k]) * tx;
                let v = top + (bottom - top) * ty;
                pixels.push(if v.is_finite() { v.max(0.0) } else { 0.0 });
            }
            pixels.push(1.0);
        }
    }
    RgbaF32Image {
        width,
        height,
        pixels,
    }
}

/// IEEE 754 half to single precision.
fn f16_to_f32(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exponent = i32::from((h >> 10) & 0x1f);
    let mantissa = f32::from(h & 0x3ff);
    match exponent {
        0 => sign * mantissa * 2f32.powi(-24),
        31 if mantissa == 0.0 => sign * f32::INFINITY,
        31 => f32::NAN,
        _ => sign * (1.0 + mantissa / 1024.0) * 2f32.powi(exponent - 15),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn halves_decode() {
        assert_eq!(f16_to_f32(0x3c00), 1.0);
        assert_eq!(f16_to_f32(0xc000), -2.0);
        assert_eq!(f16_to_f32(0x0000), 0.0);
        assert_eq!(f16_to_f32(0x7bff), 65504.0);
        assert_eq!(f16_to_f32(0x0001), 2f32.powi(-24));
        assert!(f16_to_f32(0x7c00).is_infinite() && f16_to_f32(0x7e00).is_nan());
        assert_eq!(f16_to_f32(0x3555), 0.333_251_95);
    }

    #[test]
    fn faces_land_in_the_right_panorama_directions() {
        // Each face a flat color (its index + 1): every panorama pixel shows the face its
        // direction points through.
        let size = 8;
        let faces: Vec<Vec<f32>> = (0..6)
            .map(|f| {
                let v = f as f32 + 1.0;
                [v, v, v, 1.0].repeat((size * size) as usize)
            })
            .collect();
        let pano = cube_faces_to_equirect(&faces, size);
        assert_eq!((pano.width, pano.height), (32, 16));
        let at = |u: f32, v: f32| {
            let x = (u * pano.width as f32) as usize;
            let y = (v * pano.height as f32) as usize;
            pano.pixels[(y * pano.width as usize + x) * 4]
        };
        // u = 0.5 is +X, v = 0 the zenith (+Y), u = 0.75 is +Z, u = 0.25 is −Z.
        assert_eq!(at(0.5, 0.5), 1.0);
        assert_eq!(at(0.01, 0.5), 2.0);
        assert_eq!(at(0.5, 0.02), 3.0);
        assert_eq!(at(0.5, 0.98), 4.0);
        assert_eq!(at(0.75, 0.5), 5.0);
        assert_eq!(at(0.25, 0.5), 6.0);
        // Garbage texels never reach the IBL generator.
        let mut bad = faces.clone();
        bad[0][0] = f32::NAN;
        bad[0][1] = -5.0;
        let pano = cube_faces_to_equirect(&bad, size);
        assert!(pano.pixels.iter().all(|v| v.is_finite() && *v >= 0.0));
    }
}
