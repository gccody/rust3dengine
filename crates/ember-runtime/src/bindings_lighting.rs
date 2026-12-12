//! Spark bindings for the indirect, area and volumetric lighting: area light shape and size,
//! the brightness and update mode of irradiance volumes, the scene's volumetric fog,
//! screen-space reflections and screen-space GI, and the reflection probe and dynamic GI
//! budgets.
//!
//! Gameplay drives these for mood and for graphics options: a power cut dims a room's
//! bounce light, a door opening onto a dusty hall thickens its fog, an options menu turns
//! reflections off on slow machines. Area lights also answer the generic `light_color`,
//! `light_intensity` and `light_range` properties. Environment changes made while playing
//! affect the running game only. Every value is validated: entities must be alive and
//! carry the right component, floats must be finite and are clamped to their documented
//! ranges.

use ember_core::EntityId;
use ember_core::glam::{Vec2, Vec3};
use ember_core::lighting::{
    AreaLight, AreaLightShape, GiUpdate, IrradianceVolume, LightingQuality, MAX_GI_BLEND_TIME,
    MAX_LIGHT_SIZE, MAX_RELIGHT_PROBES_PER_FRAME, MAX_SURFACE_CAPTURES_PER_FRAME,
};
use ember_core::render_features::{MAX_FRAME_PROBES, MAX_PROBE_FACE_BUDGET};
use spark::{HostRegistry, Type, Value};

use crate::bindings::{
    alive, boolean, entity, finite_f32, finite3, float, string, unit, vec2, vec3,
};
use crate::state::GameState;

type R = Result<Value, String>;

macro_rules! reg {
    ($e:expr) => {
        $e.map_err(|e| e.to_string())?
    };
}

/// The scene's lighting scenarios (`ember_core::lighting_scenarios`): which is active, all
/// their names, and switching (the sky, exposure, post, lights and baked bounce light of
/// the scenario take over at once; the running game only).
fn register_scenarios(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "env",
        "lighting_scenario",
        &[],
        Type::Str,
        |s: &mut GameState, _a: &[Value]| {
            Ok(Value::str(
                s.settings.lighting_scenarios.active_name().unwrap_or(""),
            ))
        }
    ));
    reg!(r.function(
        "env",
        "lighting_scenarios",
        &[],
        Type::array(Type::Str),
        |s: &mut GameState, _a: &[Value]| {
            Ok(Value::array(
                s.settings
                    .lighting_scenarios
                    .names()
                    .map(Value::str)
                    .collect(),
            ))
        }
    ));
    reg!(r.function(
        "env",
        "set_lighting_scenario",
        &[Type::Str],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let name = string(a, 0)?;
            let GameState {
                settings, world, ..
            } = s;
            settings
                .lighting_scenarios
                .switch(name, world, &mut settings.environment)
                .map_err(|e| {
                    let known: Vec<&str> = settings.lighting_scenarios.names().collect();
                    if known.is_empty() {
                        format!("{e}: this scene has no lighting scenarios")
                    } else {
                        format!("{e} (the scene has: {})", known.join(", "))
                    }
                })?;
            unit()
        }
    ));
    Ok(())
}

/// Registers the lighting bindings.
pub(crate) fn register(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    register_entities(r)?;
    register_environment(r)?;
    Ok(())
}

fn f(v: f32) -> Value {
    Value::Float(f64::from(v))
}

fn finite(a: &[Value], i: usize, what: &str) -> Result<f32, String> {
    finite_f32(float(a, i)?, what)
}

/// Reads the area light of the live entity in argument 0, as the renderer uses it
/// (clamped to its documented ranges, so getters never return what a scene file or the
/// inspector wrote out of range).
fn area_light(s: &GameState, a: &[Value]) -> Result<(EntityId, AreaLight), String> {
    let id = entity(a, 0)?;
    alive(s, id)?;
    let light = s
        .world
        .get::<AreaLight>(id)
        .map(|l| l.sanitized())
        .ok_or_else(|| format!("entity {id} has no area_light"))?;
    Ok((id, light))
}

fn edit_area_light(s: &mut GameState, a: &[Value], edit: impl FnOnce(&mut AreaLight)) -> R {
    let (id, _) = area_light(s, a)?;
    if let Some(mut l) = s.world.get_mut::<AreaLight>(id) {
        edit(&mut l);
    }
    unit()
}

fn edit_volume(s: &mut GameState, a: &[Value], edit: impl FnOnce(&mut IrradianceVolume)) -> R {
    let id = entity(a, 0)?;
    alive(s, id)?;
    let mut v = s
        .world
        .get_mut::<IrradianceVolume>(id)
        .ok_or_else(|| format!("entity {id} has no irradiance_volume"))?;
    edit(&mut v);
    unit()
}

fn quality(name: &str) -> Result<LightingQuality, String> {
    LightingQuality::from_name(name)
        .ok_or_else(|| format!("unknown quality `{name}` (low, medium, high)"))
}

fn register_entities(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    let e = Type::Entity;
    reg!(r.property(
        e.clone(),
        "area_light_size",
        Type::Vec2,
        |s: &mut GameState, a: &[Value]| {
            let (_, l) = area_light(s, a)?;
            Ok(Value::Vec2(Vec2::new(l.width, l.height)))
        },
        |s: &mut GameState, a: &[Value]| {
            let v = vec2(a, 1)?;
            if !v.is_finite() {
                return Err("area_light_size must be finite".into());
            }
            let v = v
                .abs()
                .clamp(Vec2::splat(1e-3), Vec2::splat(MAX_LIGHT_SIZE));
            edit_area_light(s, a, |l| {
                l.width = v.x;
                l.height = v.y;
            })
        }
    ));
    reg!(r.property(
        e.clone(),
        "area_light_shape",
        Type::Str,
        |s: &mut GameState, a: &[Value]| {
            let (_, l) = area_light(s, a)?;
            Ok(Value::Str(l.shape.name().into()))
        },
        |s: &mut GameState, a: &[Value]| {
            let name = string(a, 1)?;
            let shape = AreaLightShape::from_name(name)
                .ok_or_else(|| format!("unknown area light shape `{name}` (rectangle, disc)"))?;
            edit_area_light(s, a, |l| l.shape = shape)
        }
    ));
    reg!(r.property(
        e.clone(),
        "area_light_two_sided",
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let (_, l) = area_light(s, a)?;
            Ok(Value::Bool(l.two_sided))
        },
        |s: &mut GameState, a: &[Value]| {
            let v = boolean(a, 1)?;
            edit_area_light(s, a, |l| l.two_sided = v)
        }
    ));
    reg!(r.property(
        e.clone(),
        "irradiance_intensity",
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            s.world
                .get::<IrradianceVolume>(id)
                .map(|v| f(v.intensity_clamped()))
                .ok_or_else(|| format!("entity {id} has no irradiance_volume"))
        },
        |s: &mut GameState, a: &[Value]| {
            let v = finite(a, 1, "irradiance_intensity")?.clamp(0.0, 64.0);
            edit_volume(s, a, |vol| vol.intensity = v)
        }
    ));
    reg!(r.property(
        e,
        "irradiance_update",
        Type::Str,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            s.world
                .get::<IrradianceVolume>(id)
                .map(|v| Value::Str(v.update.name().into()))
                .ok_or_else(|| format!("entity {id} has no irradiance_volume"))
        },
        |s: &mut GameState, a: &[Value]| {
            let name = string(a, 1)?;
            let mode = GiUpdate::from_name(name).ok_or_else(|| {
                format!("unknown irradiance update `{name}` (static, on_light_change, realtime)")
            })?;
            edit_volume(s, a, |vol| vol.update = mode)
        }
    ));
    Ok(())
}

/// Registers `env.<get>()` / `env.<set>(v)` over a field of the environment.
macro_rules! env_pair {
    ($r:expr, $get:literal, $set:literal, $ty:expr, |$env:ident| $read:expr, |$env2:ident, $a:ident| $write:block) => {
        reg!($r.function(
            "env",
            $get,
            &[],
            $ty,
            |s: &mut GameState, _a: &[Value]| {
                let $env = &s.settings.environment;
                Ok($read)
            }
        ));
        reg!($r.function(
            "env",
            $set,
            &[$ty],
            Type::Unit,
            |s: &mut GameState, $a: &[Value]| {
                let $env2 = &mut s.settings.environment;
                $write
                unit()
            }
        ));
    };
}

fn register_environment(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    register_scenarios(r)?;
    env_pair!(
        r,
        "volumetric_fog_enabled",
        "set_volumetric_fog_enabled",
        Type::Bool,
        |e| Value::Bool(e.volumetric_fog.enabled),
        |e, a| {
            e.volumetric_fog.enabled = boolean(a, 0)?;
        }
    );
    env_pair!(
        r,
        "volumetric_fog_density",
        "set_volumetric_fog_density",
        Type::Float,
        |e| f(e.volumetric_fog.density),
        |e, a| {
            e.volumetric_fog.density = finite(a, 0, "volumetric_fog_density")?.clamp(0.0, 10.0);
        }
    );
    env_pair!(
        r,
        "volumetric_fog_color",
        "set_volumetric_fog_color",
        Type::Vec3,
        |e| Value::Vec3(e.volumetric_fog.albedo),
        |e, a| {
            e.volumetric_fog.albedo =
                finite3(vec3(a, 0)?, "volumetric_fog_color")?.clamp(Vec3::ZERO, Vec3::ONE);
        }
    );
    env_pair!(
        r,
        "volumetric_fog_quality",
        "set_volumetric_fog_quality",
        Type::Str,
        |e| Value::Str(e.volumetric_fog.quality.name().into()),
        |e, a| {
            e.volumetric_fog.quality = quality(string(a, 0)?)?;
        }
    );
    env_pair!(
        r,
        "ssr_enabled",
        "set_ssr_enabled",
        Type::Bool,
        |e| Value::Bool(e.ssr.enabled),
        |e, a| {
            e.ssr.enabled = boolean(a, 0)?;
        }
    );
    env_pair!(
        r,
        "ssr_quality",
        "set_ssr_quality",
        Type::Str,
        |e| Value::Str(e.ssr.quality.name().into()),
        |e, a| {
            e.ssr.quality = quality(string(a, 0)?)?;
        }
    );
    env_pair!(
        r,
        "ssgi_enabled",
        "set_ssgi_enabled",
        Type::Bool,
        |e| Value::Bool(e.ssgi.enabled),
        |e, a| {
            e.ssgi.enabled = boolean(a, 0)?;
        }
    );
    env_pair!(
        r,
        "ssgi_quality",
        "set_ssgi_quality",
        Type::Str,
        |e| Value::Str(e.ssgi.quality.name().into()),
        |e, a| {
            e.ssgi.quality = quality(string(a, 0)?)?;
        }
    );
    env_pair!(
        r,
        "ssgi_intensity",
        "set_ssgi_intensity",
        Type::Float,
        |e| f(e.ssgi.intensity),
        |e, a| {
            e.ssgi.intensity = finite(a, 0, "ssgi_intensity")?.clamp(0.0, 1.0);
        }
    );
    env_pair!(
        r,
        "reflection_probes_per_frame",
        "set_reflection_probes_per_frame",
        Type::Int,
        |e| Value::Int(i64::from(e.reflection_probes.max_per_frame_clamped())),
        |e, a| {
            let n = crate::bindings::int(a, 0)?.clamp(1, i64::from(MAX_FRAME_PROBES));
            e.reflection_probes.max_per_frame = n as u32;
        }
    );
    env_pair!(
        r,
        "probe_face_budget",
        "set_probe_face_budget",
        Type::Int,
        |e| Value::Int(i64::from(e.reflection_probes.face_budget_clamped())),
        |e, a| {
            let n = crate::bindings::int(a, 0)?.clamp(0, i64::from(MAX_PROBE_FACE_BUDGET));
            e.reflection_probes.face_budget = n as u32;
        }
    );
    env_pair!(
        r,
        "gi_probes_per_frame",
        "set_gi_probes_per_frame",
        Type::Int,
        |e| Value::Int(i64::from(e.dynamic_gi.probes_per_frame_clamped())),
        |e, a| {
            let n = crate::bindings::int(a, 0)?.clamp(0, i64::from(MAX_RELIGHT_PROBES_PER_FRAME));
            e.dynamic_gi.probes_per_frame = n as u32;
        }
    );
    env_pair!(
        r,
        "gi_captures_per_frame",
        "set_gi_captures_per_frame",
        Type::Int,
        |e| Value::Int(i64::from(e.dynamic_gi.captures_per_frame_clamped())),
        |e, a| {
            let n = crate::bindings::int(a, 0)?.clamp(0, i64::from(MAX_SURFACE_CAPTURES_PER_FRAME));
            e.dynamic_gi.captures_per_frame = n as u32;
        }
    );
    env_pair!(
        r,
        "gi_quality",
        "set_gi_quality",
        Type::Str,
        |e| Value::Str(e.dynamic_gi.preset().map_or("custom", |q| q.name()).into()),
        |e, a| {
            e.dynamic_gi = quality(string(a, 0)?)?.dynamic_gi();
        }
    );
    env_pair!(
        r,
        "gi_blend_time",
        "set_gi_blend_time",
        Type::Float,
        |e| f(e.dynamic_gi.blend_time_clamped()),
        |e, a| {
            e.dynamic_gi.blend_time = finite(a, 0, "gi_blend_time")?.clamp(0.0, MAX_GI_BLEND_TIME);
        }
    );
    Ok(())
}
