//! Test-build check that every shader the renderer builds translates to the shading language
//! of every backend wgpu can run it on, not just the one the test machine uses.
//!
//! A test run on one machine only compiles shaders for its own backend (SPIR-V on a Linux
//! Vulkan driver), so WGSL that naga cannot express in HLSL (DirectX 12), MSL (Metal) or
//! GLSL ES (the OpenGL fallback of older GPUs) passes every test here and fails at startup
//! on someone else's machine. The renderer once refused to start on OpenGL this way
//! (`textureLoad` from a `texture_depth_2d`). In this crate's unit tests and wherever the
//! `shader-check` feature is on (the dev-dependencies of this crate, ember-runtime and
//! ember-editor switch it on for their tests: a single crate's `cargo test -p` leaves the
//! others' dev-dependencies out), `gpu_util::shader` and the custom-material path run each
//! composed module through all three backends, so every test that creates a pipeline also
//! proves it portable. Each distinct source is checked once per process. Machines without
//! a GPU skip the GPU tests, so the `without_a_gpu` tests build every pass on wgpu's noop backend.
//!
//! The targets are the oldest each backend accepts: HLSL shader model 5.1 (the FXC
//! compiler), MSL 2.1 (macOS 10.14 / iOS 12, older than any Apple OS Rust still targets;
//! the mesh shader's `@invariant` position needs it) and GLSL ES 3.10 (compute shaders need
//! 3.1). Pipeline overrides are resolved first, as wgpu does, with each override's default
//! (or zero where it has none: pipelines always pass those).

use std::borrow::Cow;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::sync::{Mutex, PoisonError};

use naga::back::pipeline_constants::process_overrides;
use naga::back::{PipelineConstants, glsl, hlsl, msl};
use naga::valid::{Capabilities, ModuleInfo, ValidationFlags, Validator};

/// Parses `source` and checks it with [`check_module`]. Panics with every failure.
pub(crate) fn check_source(label: &str, source: &str) {
    if !first_time(source) {
        return;
    }
    #[cfg(test)]
    CHECKED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(source.to_owned());
    let module = match naga::front::wgsl::parse_str(source) {
        Ok(module) => module,
        // The device reports parse errors itself, with better context.
        Err(_) => return,
    };
    check_module(label, &module);
}

/// Every source [`check_source`] checked in this process (the unit tests' coverage check).
#[cfg(test)]
static CHECKED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Whether `source` has not been checked yet in this process (pipeline variants share
/// their modules' sources).
fn first_time(source: &str) -> bool {
    static SEEN: Mutex<Option<HashSet<u64>>> = Mutex::new(None);
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    source.hash(&mut hasher);
    SEEN.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_with(HashSet::new)
        .insert(hasher.finish())
}

/// Translates `module` to HLSL, MSL and GLSL ES. Panics listing every backend that fails.
pub(crate) fn check_module(label: &str, module: &naga::Module) {
    if !first_time(&format!("{module:?}")) {
        return;
    }
    let errors = translation_errors(module);
    assert!(
        errors.is_empty(),
        "shader '{label}' does not translate to every backend:\n{}",
        errors.join("\n")
    );
}

/// Every backend translation of `module` that fails, as "backend: error" lines (empty when
/// the module is portable or does not validate at all).
pub(crate) fn translation_errors(module: &naga::Module) -> Vec<String> {
    // The capabilities the device is created with (see `custom_shader::capabilities`).
    let Ok(info) =
        Validator::new(ValidationFlags::all(), Capabilities::CUBE_ARRAY_TEXTURES).validate(module)
    else {
        return Vec::new();
    };
    let constants: PipelineConstants = module
        .overrides
        .iter()
        .filter(|(_, o)| o.init.is_none())
        .filter_map(|(_, o)| Some((o.name.clone()?, 0.0)))
        .collect();
    let mut errors = Vec::new();
    match resolve(module, &info, None, &constants) {
        Ok((module, info)) => {
            if let Err(e) = to_hlsl(&module, &info) {
                errors.push(format!("HLSL (DirectX 12): {e}"));
            }
            if let Err(e) = to_msl(&module, &info) {
                errors.push(format!("MSL (Metal): {e}"));
            }
        }
        Err(e) => errors.push(e),
    }
    for ep in &module.entry_points {
        let result = resolve(module, &info, Some((ep.stage, &ep.name)), &constants)
            .and_then(|(module, info)| to_glsl(&module, &info, ep.stage, &ep.name));
        if let Err(e) = result {
            errors.push(format!("GLSL ES (OpenGL), entry point '{}': {e}", ep.name));
        }
    }
    errors
}

type Resolved<'a> = (Cow<'a, naga::Module>, Cow<'a, ModuleInfo>);

fn resolve<'a>(
    module: &'a naga::Module,
    info: &'a ModuleInfo,
    entry_point: Option<(naga::ShaderStage, &str)>,
    constants: &PipelineConstants,
) -> Result<Resolved<'a>, String> {
    process_overrides(module, info, entry_point, constants).map_err(|e| format!("overrides: {e}"))
}

fn to_hlsl(module: &naga::Module, info: &ModuleInfo) -> Result<(), String> {
    let options = hlsl::Options {
        shader_model: hlsl::ShaderModel::V5_1,
        fake_missing_bindings: true,
        ..hlsl::Options::default()
    };
    let pipeline = hlsl::PipelineOptions::default();
    let mut out = String::new();
    hlsl::Writer::new(&mut out, &options, &pipeline)
        .write(module, info, None)
        .map(drop)
        .map_err(|e| e.to_string())
}

fn to_msl(module: &naga::Module, info: &ModuleInfo) -> Result<(), String> {
    let options = msl::Options {
        lang_version: (2, 1),
        fake_missing_bindings: true,
        ..msl::Options::default()
    };
    msl::write_string(module, info, &options, &msl::PipelineOptions::default())
        .map(drop)
        .map_err(|e| e.to_string())
}

fn to_glsl(
    module: &naga::Module,
    info: &ModuleInfo,
    stage: naga::ShaderStage,
    entry_point: &str,
) -> Result<(), String> {
    let options = glsl::Options {
        version: glsl::Version::Embedded {
            version: 310,
            is_webgl: false,
        },
        ..glsl::Options::default()
    };
    let pipeline = glsl::PipelineOptions {
        shader_stage: stage,
        entry_point: entry_point.to_owned(),
        multiview: None,
    };
    let mut out = String::new();
    glsl::Writer::new(
        &mut out,
        module,
        info,
        &options,
        &pipeline,
        naga::proc::BoundsCheckPolicies::default(),
    )
    .and_then(|mut writer| writer.write())
    .map(drop)
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn errors(source: &str) -> Vec<String> {
        translation_errors(&naga::front::wgsl::parse_str(source).unwrap())
    }

    #[test]
    fn depth_textures_loaded_as_floats_translate_everywhere() {
        let source = "
@group(0) @binding(0) var t: texture_2d<f32>;
@fragment fn fs(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    return vec4<f32>(textureLoad(t, vec2<i32>(p.xy), 0).r);
}";
        assert_eq!(errors(source), Vec::<String>::new());
    }

    #[test]
    fn loads_from_depth_textures_are_reported_for_opengl() {
        let source = "
@group(0) @binding(0) var t: texture_depth_2d;
@fragment fn fs(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    return vec4<f32>(textureLoad(t, vec2<i32>(p.xy), 0));
}";
        let errors = errors(source);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].starts_with("GLSL ES (OpenGL), entry point 'fs'"));
    }
}

/// The check without a GPU: wgpu's noop backend validates everything a real device does
/// (and runs the check on every module the renderer builds) but draws nothing, so these
/// tests run on any machine, unlike the GPU tests that skip without an adapter.
#[cfg(test)]
mod without_a_gpu {
    use glam::{Mat4, Vec2, Vec3, Vec4};

    use super::CHECKED;
    use crate::frame::{CameraDesc, DEFAULT_DECAL_LAYERS, DrawItem};
    use crate::{AlphaMode, FrameDesc, GpuContext, MaterialParams, MeshData, Renderer};

    /// A device of wgpu's noop backend with the renderer's limits (and WebGPU's format
    /// capabilities: the noop adapter reports no format features of its own).
    fn noop_context() -> GpuContext {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::NOOP,
            backend_options: wgpu::BackendOptions {
                noop: wgpu::NoopBackendOptions {
                    enable: true,
                    ..Default::default()
                },
                ..Default::default()
            },
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapter =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
                .unwrap();
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_features: wgpu::Features::TEXTURE_COMPRESSION_BC,
            required_limits: GpuContext::required_limits(&adapter),
            ..Default::default()
        }))
        .unwrap();
        GpuContext::from_parts(instance, adapter, device, queue)
    }

    fn draw(mesh: crate::MeshHandle, material: MaterialParams, transform: Mat4) -> DrawItem {
        DrawItem {
            mesh,
            material,
            transform,
            cast_shadows: true,
            single_sided_shadows: false,
            decal_layers: DEFAULT_DECAL_LAYERS,
            deform: None,
            fade: 0.0,
            lod: crate::frame::DrawLod::ALL,
            lightmap: None,
        }
    }

    /// Renders frames that build every pass's shaders, then checks that every shader file
    /// of the renderer was part of a module the check translated.
    #[test]
    fn every_shader_translates_to_every_backend() {
        let ctx = noop_context();
        let mut renderer = Renderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
        let plane = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::splat(2.0), 4));
        let sphere = renderer.create_mesh(&ctx, &MeshData::uv_sphere(1.0, 16, 8));
        let outlined = |alpha_mode| MaterialParams {
            alpha_mode,
            stylized: crate::StylizedShading {
                outline_width: 4.0,
                ..Default::default()
            },
            ..MaterialParams::color(Vec4::new(0.8, 0.2, 0.2, 0.5), 0.0, 0.5)
        };
        let draws = [
            draw(sphere, outlined(AlphaMode::Opaque), Mat4::IDENTITY),
            draw(
                plane,
                outlined(AlphaMode::Mask(0.5)),
                Mat4::from_translation(Vec3::X * 2.0),
            ),
            draw(
                sphere,
                outlined(AlphaMode::Blend),
                Mat4::from_translation(-Vec3::X * 2.0),
            ),
        ];
        // Every preset, through the custom-material path.
        let mut draws = draws.to_vec();
        for preset in crate::custom_shader::PRESETS {
            let compiled = crate::custom_shader::compile(preset.source).unwrap();
            let params = compiled.info().pack(|_| None);
            let shader = renderer.create_custom_shader(&ctx, &compiled).unwrap();
            let mut material = outlined(AlphaMode::Opaque);
            material.custom = Some(crate::CustomShading::new(shader, params));
            draws.push(draw(
                sphere,
                material,
                Mat4::from_translation(Vec3::Y * 2.0),
            ));
        }
        let particles = [crate::ParticleInstance::default(); 4];
        let particle_batches = [crate::ParticleBatch {
            count: 4,
            ..Default::default()
        }];
        let trail_points: Vec<_> = (0..4)
            .map(|i| crate::trails::TrailPoint {
                position: Vec3::X * i as f32,
                ..Default::default()
            })
            .collect();
        let trail_strips = [crate::trails::TrailStrip { first: 0, count: 4 }];
        let trail_batches = [crate::trails::TrailBatch {
            count: 1,
            ..Default::default()
        }];
        // A GPU-simulated emitter: its compute passes and pool billboards.
        let gpu_particles = [crate::GpuParticleEmitter {
            pool: 1,
            capacity: 8,
            active: 2,
            clock: 0.1,
            spawns_count: 2,
            noise: crate::GpuParticleNoise {
                strength: 1.0,
                frequency: 1.0,
                ..Default::default()
            },
            ..Default::default()
        }];
        let gpu_spawns = [crate::GpuParticleSpawn {
            slot: 0,
            serial: 0,
            position: Vec3::ZERO,
            velocity: Vec3::Y,
            age: 0.0,
            lifetime: 1.0,
            size: 0.5,
            rotation: 0.0,
            spin: 0.0,
            color: Vec4::ONE,
            start_frame: 0,
        }; 2];
        let mut settings = crate::RenderSettings::default();
        settings.auto_exposure.enabled = true;
        settings.depth_of_field.enabled = true;
        settings.volumetric_fog.enabled = true;
        settings.ssr.enabled = true;
        settings.ssgi.enabled = true;
        settings.fog.enabled = true;
        let camera = CameraDesc::look_at(Vec3::new(0.0, 1.0, 6.0), Vec3::ZERO, 0.9, 0.1, 100.0);
        for samples in [1, 4] {
            settings.msaa_samples = samples;
            let frame = FrameDesc {
                draws: &draws,
                particles: &particles,
                particle_batches: &particle_batches,
                trail_points: &trail_points,
                trail_strips: &trail_strips,
                trail_batches: &trail_batches,
                gpu_particles: &gpu_particles,
                gpu_particle_spawns: &gpu_spawns,
                ..FrameDesc::new(camera, &settings)
            };
            renderer.render_to_rgba(&ctx, &frame, 64, 48).unwrap();
        }
        // Irradiance volumes project their captures in a compute pass of their own.
        let bake = crate::IrradianceBakeSettings {
            transform: Mat4::from_scale(Vec3::splat(4.0)),
            counts: [2, 1, 1],
            bounces: 1,
            resolution: 8,
            surfaces: false,
        };
        renderer
            .start_irradiance_bake(&ctx, &bake, &settings)
            .unwrap();
        let frame = FrameDesc {
            draws: &draws,
            ..FrameDesc::new(camera, &settings)
        };
        let baked = renderer.finish_irradiance_bake(&ctx, &frame).unwrap();
        // Dynamic volumes blend their relit probes in with another one.
        let volume = renderer.create_irradiance_volume(&ctx, &baked).unwrap();
        let relight = crate::IrradianceRelightRequest {
            volume,
            transform: bake.transform,
            probes: 2,
            captures: 2,
            refresh: false,
            resolution: 8,
            bounces: 1,
            restart: false,
            skip_buried: false,
        };
        for step in renderer.relight_irradiance_volumes(&ctx, &frame, &[relight], 0.1, 0.5) {
            step.unwrap();
        }

        let checked = CHECKED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/shaders");
        // The isolated module user shaders are validated in, never built on a device.
        let mut missing = Vec::new();
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|e| e == "wgsl")
                && !path.ends_with("custom_bind_stub.wgsl")
            {
                let text = std::fs::read_to_string(&path).unwrap();
                if !checked.iter().any(|s| s.contains(text.trim())) {
                    missing.push(path.file_name().unwrap().to_string_lossy().into_owned());
                }
            }
        }
        missing.sort();
        assert!(missing.is_empty(), "never checked: {missing:?}");
    }
}
