//! Spark bindings for custom material shaders: choosing an entity's shader, animating
//! its parameters (a dissolve's `amount`, a wind's `strength`) and swapping its textures.
//!
//! Parameters are stored on the entity's inline material
//! ([`ember_core::Material::shader_params`]) and win over a material asset's values, so a
//! script animates one entity without touching the shared asset. Every value is checked:
//! entities must be alive with a mesh renderer, numbers finite, shader references valid
//! (`builtin:<id>` of an existing preset or an existing project `.wgsl` file), parameter
//! and texture names must be declared by the entity's shader and texture paths must name
//! existing project files, so a typo is an error instead of a silent no-op.

use ember_core::glam::Vec4;
use ember_core::material_shader::{self, ShaderRef};
use ember_core::{EntityId, MeshRenderer};
use ember_renderer::custom_shader;
use spark::{HostRegistry, Type, Value};

use crate::bindings::{alive, entity, finite_f32, finite3, float, string, unit, vec3};
use crate::state::GameState;

type R = Result<Value, String>;

macro_rules! reg {
    ($e:expr) => {
        $e.map_err(|e| e.to_string())?
    };
}

fn mesh_renderer(s: &GameState, id: EntityId) -> Result<MeshRenderer, String> {
    alive(s, id)?;
    s.world
        .get::<MeshRenderer>(id)
        .map(|m| (*m).clone())
        .ok_or_else(|| format!("entity {id} has no mesh_renderer"))
}

/// The declaration of parameter `name` of the entity's shader: `(components, default)`.
fn declared(s: &mut GameState, id: EntityId, name: &str) -> Result<(usize, Vec4), String> {
    let mr = mesh_renderer(s, id)?;
    let assets = s.assets.clone();
    let reference = s
        .shader_infos
        .effective_shader(assets.as_ref(), &mr)
        .ok_or_else(|| format!("entity {id} has no custom shader (set `shader` first)"))?;
    let info = s.shader_infos.info(assets.as_ref(), &reference)?;
    let param = info.param(name).ok_or_else(|| {
        let names: Vec<&str> = info.params.iter().map(|p| p.name.as_str()).collect();
        format!(
            "shader `{reference}` has no parameter `{name}` (it has: {})",
            if names.is_empty() {
                "none".to_string()
            } else {
                names.join(", ")
            }
        )
    })?;
    Ok((param.kind.components(), Vec4::from_array(param.default)))
}

/// Checks that the entity's shader declares texture `name`.
fn declared_texture(s: &mut GameState, id: EntityId, name: &str) -> Result<(), String> {
    let mr = mesh_renderer(s, id)?;
    let assets = s.assets.clone();
    let reference = s
        .shader_infos
        .effective_shader(assets.as_ref(), &mr)
        .ok_or_else(|| format!("entity {id} has no custom shader (set `shader` first)"))?;
    let info = s.shader_infos.info(assets.as_ref(), &reference)?;
    if info.texture(name).is_some() {
        return Ok(());
    }
    let names: Vec<&str> = info.textures.iter().map(|t| t.name.as_str()).collect();
    Err(format!(
        "shader `{reference}` has no texture `{name}` (it has: {})",
        if names.is_empty() {
            "none".to_string()
        } else {
            names.join(", ")
        }
    ))
}

fn set_texture(s: &mut GameState, id: EntityId, name: &str, path: &str) -> R {
    declared_texture(s, id, name)?;
    if !path.is_empty() {
        let normalized = ember_core::assets::normalize_path(path)
            .map_err(|_| format!("`{path}` is not a valid texture path"))?;
        if !s.assets.exists(&normalized) {
            return Err(format!("texture `{normalized}` not found"));
        }
    }
    let mut mr = s
        .world
        .get_mut::<MeshRenderer>(id)
        .ok_or_else(|| format!("entity {id} has no mesh_renderer"))?;
    material_shader::set_texture(&mut mr.material.shader_textures, name, Some(path))
        .map_err(|e| e.to_string())?;
    unit()
}

fn set_param(s: &mut GameState, id: EntityId, name: &str, value: Vec4) -> R {
    declared(s, id, name)?;
    let mut mr = s
        .world
        .get_mut::<MeshRenderer>(id)
        .ok_or_else(|| format!("entity {id} has no mesh_renderer"))?;
    material_shader::set_param(&mut mr.material.shader_params, name, value)
        .map_err(|e| e.to_string())?;
    unit()
}

/// Validates a shader reference a script sets (`""` clears it).
fn checked_reference(s: &GameState, raw: &str) -> Result<Option<String>, String> {
    if raw.is_empty() {
        return Ok(None);
    }
    let parsed = material_shader::parse_shader_ref(raw).map_err(|e| e.to_string())?;
    match &parsed {
        ShaderRef::Builtin(id) => {
            if custom_shader::preset(id).is_none() {
                let known: Vec<&str> = custom_shader::PRESETS.iter().map(|p| p.id).collect();
                return Err(format!(
                    "unknown built-in shader `{id}` (known: {})",
                    known.join(", ")
                ));
            }
        }
        ShaderRef::Asset(path) => {
            if !s.assets.exists(path) {
                return Err(format!("shader `{path}` not found"));
            }
        }
    }
    Ok(Some(parsed.to_reference()))
}

/// Registers the custom shader bindings.
pub(crate) fn register(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    let e = Type::Entity;
    reg!(r.property(
        e.clone(),
        "shader",
        Type::Str,
        |s: &mut GameState, a: &[Value]| {
            let mr = mesh_renderer(s, entity(a, 0)?)?;
            Ok(Value::Str(mr.material.shader.unwrap_or_default().into()))
        },
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let reference = checked_reference(s, string(a, 1)?)?;
            let mut mr = s
                .world
                .get_mut::<MeshRenderer>(id)
                .ok_or_else(|| format!("entity {id} has no mesh_renderer"))?;
            mr.material.shader = reference;
            unit()
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_shader_param",
        &[Type::Str, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let v = finite_f32(float(a, 2)?, "value")?;
            set_param(s, entity(a, 0)?, string(a, 1)?, Vec4::splat(v))
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_shader_vector",
        &[Type::Str, Type::Vec3],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let v = finite3(vec3(a, 2)?, "value")?;
            set_param(s, entity(a, 0)?, string(a, 1)?, v.extend(1.0))
        }
    ));
    reg!(r.method(
        e.clone(),
        "shader_param",
        &[Type::Str],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            let name = string(a, 1)?;
            let (_, default) = declared(s, id, name)?;
            let mr = mesh_renderer(s, id)?;
            let v = mr
                .material
                .shader_params
                .get(name)
                .copied()
                .unwrap_or(default);
            Ok(Value::Float(f64::from(v.x)))
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_shader_texture",
        &[Type::Str, Type::Str],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            set_texture(s, entity(a, 0)?, string(a, 1)?, string(a, 2)?)
        }
    ));
    reg!(r.method(
        e.clone(),
        "shader_texture",
        &[Type::Str],
        Type::Str,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            let name = string(a, 1)?;
            declared_texture(s, id, name)?;
            let mr = mesh_renderer(s, id)?;
            let path = mr.material.shader_textures.get(name).cloned();
            Ok(Value::Str(path.unwrap_or_default().into()))
        }
    ));
    reg!(r.method(
        e,
        "shader_vector",
        &[Type::Str],
        Type::Vec3,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            let name = string(a, 1)?;
            let (_, default) = declared(s, id, name)?;
            let mr = mesh_renderer(s, id)?;
            let v = mr
                .material
                .shader_params
                .get(name)
                .copied()
                .unwrap_or(default);
            Ok(Value::Vec3(v.truncate()))
        }
    ));
    Ok(())
}
