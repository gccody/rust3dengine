//! GPU particle pools: their buffers, the simulation's compute passes and the bind groups
//! the particle pass draws them with (see [`crate::gpu_particles`] for what a frame sends).
//!
//! Each pool is a storage buffer of [`GpuParticleRaw`] slots plus a uniform with the
//! emitter's parameters and a growable spawn buffer. A frame writes the parameters and the
//! spawns (`queue.write_buffer`), then [`GpuParticleRenderer::encode`] records two compute
//! passes per pool before the forward pass: `cs_advance` over the active slots, then
//! `cs_spawn` over the spawns (separate passes, so the writes of the first are visible to
//! the second). The particle pass draws `active` instances of six vertices straight from
//! the pool (`vs_gpu_particle`). Nothing is read back: the runtime keeps the counts.
//!
//! Pools are created on first mention, recreated when the capacity changes, and freed
//! after [`GPU_POOL_GRACE_FRAMES`] frames without a mention, so a removed emitter or an
//! ended play session gives its memory back.

use std::collections::HashMap;

use glam::Vec3;

use crate::frame::TextureHandle;
use crate::gpu_particles::{
    GPU_CURVE_SAMPLES, GPU_POOL_GRACE_FRAMES, GpuParticleEmitter, born_after,
};
use crate::gpu_util::{self, float_texture, sampler_entry, src, storage_entry, uniform_entry};
use crate::particles::ParticleBlendMode;

/// Threads per workgroup of the simulation shaders.
const WORKGROUP: u32 = 64;

/// One pool slot as the shaders read it (`GpuParticle` in `gpu_particle_types.wgsl`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub(super) struct GpuParticleRaw {
    pos_age: [f32; 4],
    vel_life: [f32; 4],
    color: [f32; 4],
    misc: [f32; 4],
}

/// A spawn as the shaders read it (`GpuSpawn`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
struct GpuSpawnRaw {
    particle: GpuParticleRaw,
    slot: [u32; 4],
}

/// An emitter's parameters as the shaders read them (`GpuParticleParams`).
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct GpuParamsRaw {
    gravity_drag: [f32; 4],
    noise: [f32; 4],
    step: [f32; 4],
    counts: [u32; 4],
    look: [f32; 4],
    to_world: [[f32; 4]; 4],
    speed: [[f32; 4]; GPU_CURVE_SAMPLES / 4],
    spin: [[f32; 4]; GPU_CURVE_SAMPLES / 4],
    size: [[f32; 4]; GPU_CURVE_SAMPLES / 4],
    color: [[f32; 4]; GPU_CURVE_SAMPLES],
}

const GP_SPEED: u32 = 1;
const GP_SPIN: u32 = 2;
const GP_SIZE: u32 = 4;
const GP_COLOR: u32 = 8;
const GP_RESET: u32 = 16;

/// Packs scalar curve samples four to a vector.
fn pack(samples: &[f32; GPU_CURVE_SAMPLES]) -> [[f32; 4]; GPU_CURVE_SAMPLES / 4] {
    let mut out = [[0.0; 4]; GPU_CURVE_SAMPLES / 4];
    for (i, v) in samples.iter().enumerate() {
        out[i / 4][i % 4] = if v.is_finite() { *v } else { 0.0 };
    }
    out
}

/// A finite value or `fallback`.
fn finite(v: f32, fallback: f32) -> f32 {
    if v.is_finite() { v } else { fallback }
}

/// The shader parameters of `e`, advancing `slots` slots by `dt` and writing `spawns`
/// spawns.
fn params(e: &GpuParticleEmitter, slots: u32, dt: f32, spawns: u32, reset: bool) -> GpuParamsRaw {
    let c = &e.curves;
    let mut flags = 0;
    if c.speed.is_some() {
        flags |= GP_SPEED;
    }
    if c.spin.is_some() {
        flags |= GP_SPIN;
    }
    if c.size.is_some() {
        flags |= GP_SIZE;
    }
    if c.color.is_some() {
        flags |= GP_COLOR;
    }
    if reset {
        flags |= GP_RESET;
    }
    let gravity = if e.gravity.is_finite() {
        e.gravity
    } else {
        Vec3::ZERO
    };
    let n = &e.noise;
    let to_world = if e.to_world.is_finite() {
        e.to_world
    } else {
        glam::Mat4::IDENTITY
    };
    let (columns, rows) = (
        e.flipbook.0.clamp(1, crate::particles::MAX_FLIPBOOK_EDGE),
        e.flipbook.1.clamp(1, crate::particles::MAX_FLIPBOOK_EDGE),
    );
    let mut color = [[1.0; 4]; GPU_CURVE_SAMPLES];
    if let Some(samples) = &c.color {
        for (dst, src) in color.iter_mut().zip(samples) {
            *dst = if src.is_finite() {
                src.to_array()
            } else {
                [1.0; 4]
            };
        }
    }
    GpuParamsRaw {
        gravity_drag: [
            gravity.x,
            gravity.y,
            gravity.z,
            finite(e.drag, 0.0).clamp(0.0, 1000.0),
        ],
        noise: [
            finite(n.strength, 0.0).clamp(-1000.0, 1000.0),
            finite(n.frequency, 0.0).clamp(0.0, 100.0),
            finite(n.scroll, 0.0).clamp(-100.0, 100.0),
            finite(n.time, 0.0),
        ],
        step: [
            dt,
            finite(e.intensity, 1.0).clamp(0.0, 1.0e4),
            finite(e.flipbook_fps, 0.0).max(0.0),
            finite(e.soft_distance, 0.0).clamp(0.0, crate::particles::MAX_SOFT_DISTANCE),
        ],
        counts: [slots, spawns, flags, n.octaves.clamp(1, 4)],
        look: [
            columns as f32,
            rows as f32,
            if e.texture.is_some() { 1.0 } else { 0.0 },
            finite(e.lit, 0.0).clamp(0.0, 1.0),
        ],
        to_world: to_world.to_cols_array_2d(),
        speed: c
            .speed
            .as_ref()
            .map_or([[1.0; 4]; GPU_CURVE_SAMPLES / 4], pack),
        spin: c
            .spin
            .as_ref()
            .map_or([[1.0; 4]; GPU_CURVE_SAMPLES / 4], pack),
        size: c
            .size
            .as_ref()
            .map_or([[1.0; 4]; GPU_CURVE_SAMPLES / 4], pack),
        color,
    }
}

/// One emitter's buffers.
#[derive(Debug)]
struct Pool {
    capacity: u32,
    /// The slots (`capacity` × [`GpuParticleRaw`]).
    particles: wgpu::Buffer,
    /// Parameters of the simulation (written every frame).
    sim_params: wgpu::Buffer,
    /// Parameters of the draw (the simulation's, without the reset flag and with the
    /// active slots as the instance count).
    draw_params: wgpu::Buffer,
    spawns: wgpu::Buffer,
    /// Spawns the spawn buffer holds.
    spawn_capacity: u32,
    compute_group: wgpu::BindGroup,
    /// The draw's bind group and the texture it was made for.
    draw_group: Option<(Option<TextureHandle>, wgpu::BindGroup)>,
    /// Most slots ever active (a reset clears them all).
    high_water: u32,
    /// The emitter clock the pool was advanced to.
    clock: f64,
    /// The emitter generation the pool holds.
    generation: u32,
    /// The last birth written (`None`: none yet).
    last_serial: Option<u32>,
    /// The last frame that mentioned the pool.
    last_frame: u64,
    /// This frame's work: slots to advance and spawns to write.
    advance: u32,
    spawn_count: u32,
}

/// One GPU emitter drawn this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct GpuDraw {
    pub pool: u64,
    pub blend: ParticleBlendMode,
    pub texture: Option<TextureHandle>,
    /// Instances (active slots).
    pub count: u32,
    /// Depth of the effect along the view direction (sort key).
    pub depth: f32,
}

/// The GPU particle pools and the simulation pipelines (created on first use).
#[derive(Debug)]
pub(super) struct GpuParticleRenderer {
    compute_layout: wgpu::BindGroupLayout,
    /// Group 1 of the GPU billboard pipelines: texture, sampler, parameters, pool.
    pub draw_layout: wgpu::BindGroupLayout,
    advance: Option<(wgpu::ComputePipeline, wgpu::ComputePipeline)>,
    pools: HashMap<u64, Pool>,
    pub draws: Vec<GpuDraw>,
    frame: u64,
    staging: Vec<GpuSpawnRaw>,
}

impl GpuParticleRenderer {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        let cs = wgpu::ShaderStages::COMPUTE;
        let compute_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gpu particle sim layout"),
            entries: &[
                uniform_entry(0, cs, false),
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: cs,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                storage_entry(2, cs),
            ],
        });
        let fs = wgpu::ShaderStages::FRAGMENT;
        let vs = wgpu::ShaderStages::VERTEX;
        let draw_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gpu particle draw layout"),
            entries: &[
                float_texture(7, fs, true),
                sampler_entry(8, fs, wgpu::SamplerBindingType::Filtering),
                uniform_entry(9, vs, false),
                storage_entry(10, vs),
            ],
        });
        Self {
            compute_layout,
            draw_layout,
            advance: None,
            pools: HashMap::new(),
            draws: Vec::new(),
            frame: 0,
            staging: Vec::new(),
        }
    }

    /// Pools alive (for tests and statistics).
    pub(super) fn pool_count(&self) -> usize {
        self.pools.len()
    }

    /// Forgets draw bind groups made with `texture` (destroyed).
    pub(super) fn forget_texture(&mut self, texture: TextureHandle) {
        for pool in self.pools.values_mut() {
            if pool
                .draw_group
                .as_ref()
                .is_some_and(|(t, _)| *t == Some(texture))
            {
                pool.draw_group = None;
            }
        }
    }

    /// Writes this frame's parameters and spawns of `emitters` and lists their draws;
    /// `depth_of` gives an effect's depth along the view, `texture_view` the view of a
    /// texture (the white fallback for `None` or a stale handle). Pools not mentioned for
    /// [`GPU_POOL_GRACE_FRAMES`] frames are freed.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        emitters: &[GpuParticleEmitter],
        spawns: &[crate::gpu_particles::GpuParticleSpawn],
        depth_of: &dyn Fn(Vec3) -> f32,
        texture_view: &dyn Fn(Option<TextureHandle>) -> wgpu::TextureView,
        sampler: &wgpu::Sampler,
    ) {
        self.frame += 1;
        self.draws.clear();
        for pool in self.pools.values_mut() {
            pool.advance = 0;
            pool.spawn_count = 0;
        }
        for e in emitters {
            let capacity = e.capacity_clamped();
            if self
                .pools
                .get(&e.pool)
                .is_some_and(|p| p.capacity != capacity)
            {
                self.pools.remove(&e.pool);
            }
            let layout = &self.compute_layout;
            let pool = self
                .pools
                .entry(e.pool)
                .or_insert_with(|| Pool::new(device, layout, capacity));
            if pool.last_frame == self.frame {
                // The same pool twice in one frame: the first mention wins.
                continue;
            }
            pool.last_frame = self.frame;
            let fresh = pool.last_serial.is_none() && pool.high_water == 0;
            let active = e.active_clamped();
            // A cleared effect empties the pool (every slot ever used).
            let reset = !fresh && e.generation != pool.generation;
            let slots = if reset {
                pool.high_water.max(active)
            } else {
                active
            };
            let dt = if fresh || reset {
                0.0
            } else {
                e.step_since(pool.clock)
            };
            pool.clock = e.clock;
            pool.generation = e.generation;
            pool.high_water = pool.high_water.max(active);
            // The births the pool does not hold yet, clipped to the pool.
            let last = pool.last_serial;
            self.staging.clear();
            for s in e.spawns(spawns) {
                if s.slot >= capacity || last.is_some_and(|l| !born_after(s.serial, l)) {
                    continue;
                }
                pool.last_serial = Some(match pool.last_serial {
                    Some(l) if !born_after(s.serial, l) => l,
                    _ => s.serial,
                });
                self.staging.push(GpuSpawnRaw {
                    particle: GpuParticleRaw {
                        pos_age: [s.position.x, s.position.y, s.position.z, s.age],
                        vel_life: [s.velocity.x, s.velocity.y, s.velocity.z, s.lifetime],
                        color: s.color.to_array(),
                        misc: [s.size, s.rotation, s.spin, s.start_frame as f32],
                    },
                    slot: [s.slot, 0, 0, 0],
                });
            }
            self.staging.truncate(capacity as usize);
            let spawn_count = self.staging.len() as u32;
            if spawn_count > pool.spawn_capacity {
                pool.grow_spawns(device, &self.compute_layout, spawn_count);
            }
            if spawn_count > 0 {
                queue.write_buffer(&pool.spawns, 0, bytemuck::cast_slice(&self.staging));
            }
            let sim = params(e, slots, dt, spawn_count, reset);
            queue.write_buffer(&pool.sim_params, 0, bytemuck::bytes_of(&sim));
            let draw = params(e, active, 0.0, 0, false);
            queue.write_buffer(&pool.draw_params, 0, bytemuck::bytes_of(&draw));
            pool.advance = if dt > 0.0 || reset { slots } else { 0 };
            pool.spawn_count = spawn_count;
            if pool
                .draw_group
                .as_ref()
                .is_none_or(|(t, _)| *t != e.texture)
            {
                let view = texture_view(e.texture);
                let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("gpu particle draw group"),
                    layout: &self.draw_layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 7,
                            resource: wgpu::BindingResource::TextureView(&view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 8,
                            resource: wgpu::BindingResource::Sampler(sampler),
                        },
                        wgpu::BindGroupEntry {
                            binding: 9,
                            resource: pool.draw_params.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 10,
                            resource: pool.particles.as_entire_binding(),
                        },
                    ],
                });
                pool.draw_group = Some((e.texture, group));
            }
            if active > 0 {
                self.draws.push(GpuDraw {
                    pool: e.pool,
                    blend: e.blend,
                    texture: e.texture,
                    count: active,
                    depth: depth_of(e.center),
                });
            }
        }
        let frame = self.frame;
        self.pools
            .retain(|_, p| frame.saturating_sub(p.last_frame) <= GPU_POOL_GRACE_FRAMES);
        // Back to front by effect, like the CPU batches.
        self.draws
            .sort_by(|a, b| b.depth.total_cmp(&a.depth).then(a.pool.cmp(&b.pool)));
        if self.advance.is_none() && self.pools.values().any(|p| p.advance + p.spawn_count > 0) {
            let module = gpu_util::shader(
                device,
                "gpu particle sim",
                &[src::GPU_PARTICLE_TYPES, src::GPU_PARTICLE_SIM],
            );
            let layout = gpu_util::layout(device, "gpu particle sim pl", &[&self.compute_layout]);
            self.advance = Some((
                gpu_util::compute_pipeline(
                    device,
                    "gpu particle advance",
                    &layout,
                    &module,
                    "cs_advance",
                ),
                gpu_util::compute_pipeline(
                    device,
                    "gpu particle spawn",
                    &layout,
                    &module,
                    "cs_spawn",
                ),
            ));
        }
    }

    /// Records this frame's simulation: the advance pass of every pool, then the spawn pass.
    pub(super) fn encode(&self, encoder: &mut wgpu::CommandEncoder) {
        let Some((advance, spawn)) = &self.advance else {
            return;
        };
        let work = |f: fn(&Pool) -> u32| {
            self.pools
                .values()
                .filter(move |p| p.last_frame == self.frame && f(p) > 0)
        };
        if work(|p| p.advance).next().is_some() {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("gpu particle advance"),
                timestamp_writes: None,
            });
            pass.set_pipeline(advance);
            for p in work(|p| p.advance) {
                pass.set_bind_group(0, &p.compute_group, &[]);
                pass.dispatch_workgroups(p.advance.div_ceil(WORKGROUP), 1, 1);
            }
        }
        if work(|p| p.spawn_count).next().is_some() {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("gpu particle spawn"),
                timestamp_writes: None,
            });
            pass.set_pipeline(spawn);
            for p in work(|p| p.spawn_count) {
                pass.set_bind_group(0, &p.compute_group, &[]);
                pass.dispatch_workgroups(p.spawn_count.div_ceil(WORKGROUP), 1, 1);
            }
        }
    }

    /// The draw bind group of pool `pool`.
    pub(super) fn draw_group(&self, pool: u64) -> Option<&wgpu::BindGroup> {
        self.pools
            .get(&pool)
            .and_then(|p| p.draw_group.as_ref().map(|(_, g)| g))
    }

    /// Slots drawn by the last frame (live or free: the pools' active slots).
    pub(super) fn drawn_slots(&self) -> usize {
        self.draws.iter().map(|d| d.count as usize).sum()
    }
}

impl Pool {
    fn new(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, capacity: u32) -> Self {
        // Zeroed at creation: every slot starts free (lifetime 0).
        let particles = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu particle pool"),
            size: u64::from(capacity) * size_of::<GpuParticleRaw>() as u64,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let uniform = |label| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: size_of::<GpuParamsRaw>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let sim_params = uniform("gpu particle sim params");
        let draw_params = uniform("gpu particle draw params");
        let spawn_capacity = 64;
        let spawns = spawn_buffer(device, spawn_capacity);
        let compute_group = compute_group(device, layout, &sim_params, &particles, &spawns);
        Self {
            capacity,
            particles,
            sim_params,
            draw_params,
            spawns,
            spawn_capacity,
            compute_group,
            draw_group: None,
            high_water: 0,
            clock: 0.0,
            generation: 0,
            last_serial: None,
            last_frame: 0,
            advance: 0,
            spawn_count: 0,
        }
    }

    fn grow_spawns(&mut self, device: &wgpu::Device, layout: &wgpu::BindGroupLayout, n: u32) {
        self.spawn_capacity = n.next_power_of_two().min(self.capacity.next_power_of_two());
        self.spawns = spawn_buffer(device, self.spawn_capacity);
        self.compute_group = compute_group(
            device,
            layout,
            &self.sim_params,
            &self.particles,
            &self.spawns,
        );
    }
}

fn spawn_buffer(device: &wgpu::Device, n: u32) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("gpu particle spawns"),
        size: u64::from(n.max(1)) * size_of::<GpuSpawnRaw>() as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn compute_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    params: &wgpu::Buffer,
    particles: &wgpu::Buffer,
    spawns: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("gpu particle sim group"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: params.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: particles.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: spawns.as_entire_binding(),
            },
        ],
    })
}

#[cfg(test)]
mod tests {
    use glam::{Mat4, Vec4};

    use super::*;
    use crate::gpu_particles::{GpuParticleCurves, GpuParticleNoise, sample_curve};

    #[test]
    fn layouts_match_the_shader_structs() {
        assert_eq!(size_of::<GpuParticleRaw>(), 64);
        assert_eq!(size_of::<GpuSpawnRaw>(), 80);
        // 5 vec4 + mat4 + 3 × 8 vec4 + 32 vec4.
        assert_eq!(size_of::<GpuParamsRaw>(), (5 + 4 + 24 + 32) * 16);
    }

    #[test]
    fn parameters_carry_flags_and_sanitized_values() {
        let e = GpuParticleEmitter {
            capacity: 100,
            active: 40,
            gravity: Vec3::new(0.0, f32::NAN, 0.0),
            drag: -3.0,
            noise: GpuParticleNoise {
                strength: 2.0,
                frequency: 1e9,
                scroll: 1.0,
                octaves: 9,
                time: 3.0,
            },
            curves: GpuParticleCurves {
                size: Some(sample_curve(|t| t)),
                color: Some(sample_curve(|_| Vec4::new(1.0, 0.5, f32::NAN, 1.0))),
                ..GpuParticleCurves::default()
            },
            to_world: Mat4::from_translation(Vec3::X),
            flipbook: (0, 200),
            ..GpuParticleEmitter::default()
        };
        let p = params(&e, 40, 0.5, 3, true);
        assert_eq!(
            p.gravity_drag,
            [0.0, 0.0, 0.0, 0.0],
            "non-finite gravity, negative drag"
        );
        assert_eq!(p.noise, [2.0, 100.0, 1.0, 3.0]);
        assert_eq!(p.counts, [40, 3, GP_SIZE | GP_COLOR | GP_RESET, 4]);
        assert_eq!(p.step[0], 0.5);
        assert_eq!(p.look[0], 1.0);
        assert_eq!(p.look[1], crate::particles::MAX_FLIPBOOK_EDGE as f32);
        assert_eq!(p.size[7][3], 1.0, "the last size sample");
        assert_eq!(
            p.color[0], [1.0; 4],
            "a non-finite colour sample reads as 1"
        );
        assert_eq!(p.speed, [[1.0; 4]; 8], "unused curves are 1");
        assert_eq!(p.to_world[3][0], 1.0);
    }
}
