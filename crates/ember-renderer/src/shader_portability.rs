//! Test-build check that every shader the renderer builds translates to the shading language
//! of every backend wgpu can run it on, not just the one the test machine uses.
//!
//! A test run on one machine only compiles shaders for its own backend (SPIR-V on a Linux
//! Vulkan driver), so WGSL that naga cannot express in HLSL (DirectX 12), MSL (Metal) or
//! GLSL ES (the OpenGL fallback of older GPUs) passes every test here and fails at startup
//! on someone else's machine. The renderer once refused to start on OpenGL this way
//! (`textureLoad` from a `texture_depth_2d`). In this crate's unit tests and wherever the
//! `shader-check` feature is on (ember-runtime's dev-dependencies switch it on for the
//! workspace's tests), `gpu_util::shader` and the custom-material path run each composed
//! module through all three backends, so every test that creates a pipeline also proves it
//! portable. Each distinct source is checked once per process.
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
    let module = match naga::front::wgsl::parse_str(source) {
        Ok(module) => module,
        // The device reports parse errors itself, with better context.
        Err(_) => return,
    };
    check_module(label, &module);
}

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
