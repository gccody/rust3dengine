//! Spark bindings for look development: light temperature, shadows and spot cones, material
//! assets, orthographic cameras, camera depth of field (focus pulls for hero shots) and the
//! scene environment (fog, color grading, LUT, sky and eye adaptation).
//!
//! Scripts animate the mood of a scene (a day/night cycle, an explosion's flash, a damage
//! vignette) through these. Environment changes made while playing affect the running game
//! only. Every value is validated: entities must be alive and carry the right component,
//! floats must be finite and are clamped to their documented ranges, and asset paths must be
//! valid project paths of existing files of the right type.

use ember_core::assets::{extension, normalize_path};
use ember_core::glam::Vec3;
use ember_core::lighting::AreaLight;
use ember_core::lookdev::{self, SkyGradient, SpotLight};
use ember_core::scene::{MAX_FLAT_AMBIENT_INTENSITY, MAX_IBL_RADIANCE, MIN_IBL_RADIANCE};
use ember_core::{Camera, DirectionalLight, EntityId, MeshRenderer, PointLight};
use spark::{HostRegistry, Type, Value};

use crate::bindings::{alive, boolean, entity, finite_f32, finite3, float, string, unit, vec3};
use crate::state::GameState;

type R = Result<Value, String>;

macro_rules! reg {
    ($e:expr) => {
        $e.map_err(|e| e.to_string())?
    };
}

/// Lowest accepted light temperature (Kelvin).
const MIN_KELVIN: f32 = 1000.0;
/// Highest accepted light temperature (Kelvin).
const MAX_KELVIN: f32 = 40000.0;
/// Largest spot cone angle (degrees from the axis).
const MAX_SPOT_ANGLE: f32 = 89.0;

/// Registers every look-development binding.
pub fn register(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    register_lights(r)?;
    register_material_and_camera(r)?;
    register_environment(r)?;
    Ok(())
}

fn finite(a: &[Value], i: usize, what: &str) -> Result<f32, String> {
    finite_f32(float(a, i)?, what)
}

fn f(v: f32) -> Value {
    Value::Float(f64::from(v))
}

/// Applies `edit` to whichever light component the entity has (point, spot, directional).
fn edit_light(
    s: &mut GameState,
    id: EntityId,
    mut point: impl FnMut(&mut PointLight),
    mut spot: impl FnMut(&mut SpotLight),
    mut sun: impl FnMut(&mut DirectionalLight),
) -> R {
    alive(s, id)?;
    let mut found = false;
    if let Some(mut l) = s.world.get_mut::<PointLight>(id) {
        point(&mut l);
        found = true;
    }
    if let Some(mut l) = s.world.get_mut::<SpotLight>(id) {
        spot(&mut l);
        found = true;
    }
    if let Some(mut l) = s.world.get_mut::<DirectionalLight>(id) {
        sun(&mut l);
        found = true;
    }
    if found {
        unit()
    } else {
        Err(format!("entity {id} has no light"))
    }
}

/// `(use_temperature, temperature)` of the entity's light, area lights included.
fn light_temperature(s: &GameState, id: EntityId) -> Result<(bool, f32), String> {
    light_flags(s, id).map(|(enabled, kelvin, _)| (enabled, kelvin))
}

/// `(use_temperature, temperature, cast_shadows)` of the entity's light (point, spot,
/// directional or area light, in that order).
fn light_flags(s: &GameState, id: EntityId) -> Result<(bool, f32, bool), String> {
    alive(s, id)?;
    if let Some(l) = s.world.get::<PointLight>(id) {
        return Ok((l.use_temperature, l.temperature, l.cast_shadows));
    }
    if let Some(l) = s.world.get::<SpotLight>(id) {
        return Ok((l.use_temperature, l.temperature, l.cast_shadows));
    }
    if let Some(l) = s.world.get::<DirectionalLight>(id) {
        return Ok((l.use_temperature, l.temperature, l.cast_shadows));
    }
    if let Some(l) = s.world.get::<AreaLight>(id) {
        return Ok((l.use_temperature, l.temperature, l.cast_shadows));
    }
    Err(format!("entity {id} has no light"))
}

fn spot(s: &GameState, id: EntityId) -> Result<SpotLight, String> {
    alive(s, id)?;
    s.world
        .get::<SpotLight>(id)
        .map(|l| *l)
        .ok_or_else(|| format!("entity {id} has no spot_light"))
}

fn edit_spot(s: &mut GameState, id: EntityId, edit: impl FnOnce(&mut SpotLight)) -> R {
    alive(s, id)?;
    let mut l = s
        .world
        .get_mut::<SpotLight>(id)
        .ok_or_else(|| format!("entity {id} has no spot_light"))?;
    edit(&mut l);
    unit()
}

fn register_lights(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    let e = Type::Entity;
    reg!(r.property(
        e.clone(),
        "light_temperature",
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let (enabled, kelvin) = light_temperature(s, entity(a, 0)?)?;
            Ok(f(if enabled {
                kelvin.clamp(MIN_KELVIN, MAX_KELVIN)
            } else {
                0.0
            }))
        },
        |s: &mut GameState, a: &[Value]| {
            let k = finite(a, 1, "light_temperature")?;
            let (enabled, kelvin) = if k <= 0.0 {
                (false, lookdev::DEFAULT_TEMPERATURE)
            } else {
                (true, k.clamp(MIN_KELVIN, MAX_KELVIN))
            };
            let id = entity(a, 0)?;
            let area = match s.world.get_mut::<AreaLight>(id) {
                Some(mut l) => {
                    (l.use_temperature, l.temperature) = (enabled, kelvin);
                    true
                }
                None => false,
            };
            match edit_light(
                s,
                id,
                |l| (l.use_temperature, l.temperature) = (enabled, kelvin),
                |l| (l.use_temperature, l.temperature) = (enabled, kelvin),
                |l| (l.use_temperature, l.temperature) = (enabled, kelvin),
            ) {
                Err(_) if area => unit(),
                Err(_) => Err(format!("entity {id} has no light")),
                ok => ok,
            }
        }
    ));
    reg!(r.property(
        e.clone(),
        "light_shadows",
        Type::Bool,
        |s: &mut GameState, a: &[Value]| Ok(Value::Bool(light_flags(s, entity(a, 0)?)?.2)),
        |s: &mut GameState, a: &[Value]| {
            let v = boolean(a, 1)?;
            let id = entity(a, 0)?;
            let area = match s.world.get_mut::<AreaLight>(id) {
                Some(mut l) => {
                    l.cast_shadows = v;
                    true
                }
                None => false,
            };
            match edit_light(
                s,
                id,
                |l| l.cast_shadows = v,
                |l| l.cast_shadows = v,
                |l| l.cast_shadows = v,
            ) {
                Err(_) if area => unit(),
                result => result,
            }
        }
    ));
    reg!(r.property(
        e.clone(),
        "spot_inner_angle",
        Type::Float,
        |s: &mut GameState, a: &[Value]| Ok(f(spot(s, entity(a, 0)?)?.inner_angle)),
        |s: &mut GameState, a: &[Value]| {
            let v = finite(a, 1, "spot_inner_angle")?.clamp(0.0, MAX_SPOT_ANGLE);
            edit_spot(s, entity(a, 0)?, |l| {
                l.inner_angle = v;
                l.outer_angle = l.outer_angle.max(v);
            })
        }
    ));
    reg!(r.property(
        e.clone(),
        "spot_outer_angle",
        Type::Float,
        |s: &mut GameState, a: &[Value]| Ok(f(spot(s, entity(a, 0)?)?.outer_angle)),
        |s: &mut GameState, a: &[Value]| {
            let v = finite(a, 1, "spot_outer_angle")?.clamp(0.1, MAX_SPOT_ANGLE);
            edit_spot(s, entity(a, 0)?, |l| {
                l.outer_angle = v;
                l.inner_angle = l.inner_angle.min(v);
            })
        }
    ));
    Ok(())
}

fn camera(s: &GameState, id: EntityId) -> Result<Camera, String> {
    alive(s, id)?;
    s.world
        .get::<Camera>(id)
        .map(|c| *c)
        .ok_or_else(|| format!("entity {id} has no camera"))
}

fn edit_camera(s: &mut GameState, id: EntityId, edit: impl FnOnce(&mut Camera)) -> R {
    alive(s, id)?;
    let mut c = s
        .world
        .get_mut::<Camera>(id)
        .ok_or_else(|| format!("entity {id} has no camera"))?;
    edit(&mut c);
    unit()
}

fn register_material_and_camera(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    let e = Type::Entity;
    reg!(r.property(
        e.clone(),
        "material_asset",
        Type::Str,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let mr = s
                .world
                .get::<MeshRenderer>(id)
                .ok_or_else(|| format!("entity {id} has no mesh_renderer"))?;
            Ok(Value::Str(
                mr.material_asset.clone().unwrap_or_default().into(),
            ))
        },
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let raw = string(a, 1)?;
            let path = if raw.is_empty() {
                None
            } else {
                let p = lookdev::material_path(raw).map_err(|e| e.to_string())?;
                if !s.assets.exists(&p) {
                    return Err(format!("material asset `{p}` not found"));
                }
                Some(p)
            };
            let mut mr = s
                .world
                .get_mut::<MeshRenderer>(id)
                .ok_or_else(|| format!("entity {id} has no mesh_renderer"))?;
            mr.material_asset = path;
            unit()
        }
    ));
    reg!(r.property(
        e.clone(),
        "camera_orthographic",
        Type::Bool,
        |s: &mut GameState, a: &[Value]| Ok(Value::Bool(camera(s, entity(a, 0)?)?.orthographic)),
        |s: &mut GameState, a: &[Value]| {
            let v = boolean(a, 1)?;
            edit_camera(s, entity(a, 0)?, |c| c.orthographic = v)
        }
    ));
    reg!(r.property(
        e.clone(),
        "camera_ortho_size",
        Type::Float,
        |s: &mut GameState, a: &[Value]| Ok(f(camera(s, entity(a, 0)?)?.ortho_size)),
        |s: &mut GameState, a: &[Value]| {
            let v = finite(a, 1, "camera_ortho_size")?.clamp(1e-3, 1e5);
            edit_camera(s, entity(a, 0)?, |c| c.ortho_size = v)
        }
    ));
    reg!(r.property(
        e.clone(),
        "camera_exposure",
        Type::Float,
        |s: &mut GameState, a: &[Value]| Ok(f(camera(s, entity(a, 0)?)?.exposure_compensation)),
        |s: &mut GameState, a: &[Value]| {
            let v = finite(a, 1, "camera_exposure")?.clamp(-16.0, 16.0);
            edit_camera(s, entity(a, 0)?, |c| c.exposure_compensation = v)
        }
    ));
    reg!(r.property(
        e.clone(),
        "camera_dof",
        Type::Bool,
        |s: &mut GameState, a: &[Value]| Ok(Value::Bool(
            camera(s, entity(a, 0)?)?.depth_of_field.enabled
        )),
        |s: &mut GameState, a: &[Value]| {
            let v = boolean(a, 1)?;
            edit_camera(s, entity(a, 0)?, |c| c.depth_of_field.enabled = v)
        }
    ));
    reg!(r.property(
        e.clone(),
        "camera_focus_distance",
        Type::Float,
        |s: &mut GameState, a: &[Value]| Ok(f(
            camera(s, entity(a, 0)?)?.depth_of_field.focus_distance
        )),
        |s: &mut GameState, a: &[Value]| {
            let v = finite(a, 1, "camera_focus_distance")?.clamp(0.01, 1.0e6);
            edit_camera(s, entity(a, 0)?, |c| c.depth_of_field.focus_distance = v)
        }
    ));
    reg!(r.property(
        e.clone(),
        "camera_f_stop",
        Type::Float,
        |s: &mut GameState, a: &[Value]| Ok(f(camera(s, entity(a, 0)?)?.depth_of_field.f_stop)),
        |s: &mut GameState, a: &[Value]| {
            let v = finite(a, 1, "camera_f_stop")?.clamp(0.7, 64.0);
            edit_camera(s, entity(a, 0)?, |c| c.depth_of_field.f_stop = v)
        }
    ));
    Ok(())
}

/// Registers a float getter/setter pair `env.<name>()` / `env.set_<name>(v)` on a field of
/// the scene environment, clamping to `lo..=hi`.
macro_rules! env_float {
    ($r:expr, $name:literal, $set:literal, $lo:expr, $hi:expr, |$env:ident| $field:expr) => {
        reg!($r.function(
            "env",
            $name,
            &[],
            Type::Float,
            |s: &mut GameState, _a: &[Value]| {
                let $env = &mut s.settings.environment;
                Ok(f($field))
            }
        ));
        reg!($r.function(
            "env",
            $set,
            &[Type::Float],
            Type::Unit,
            |s: &mut GameState, a: &[Value]| {
                let v = finite(a, 0, $name)?.clamp($lo, $hi);
                let $env = &mut s.settings.environment;
                $field = v;
                unit()
            }
        ));
    };
}

/// Registers a bool getter/setter pair.
macro_rules! env_bool {
    ($r:expr, $name:literal, $set:literal, |$env:ident| $field:expr) => {
        reg!($r.function(
            "env",
            $name,
            &[],
            Type::Bool,
            |s: &mut GameState, _a: &[Value]| {
                let $env = &mut s.settings.environment;
                Ok(Value::Bool($field))
            }
        ));
        reg!($r.function(
            "env",
            $set,
            &[Type::Bool],
            Type::Unit,
            |s: &mut GameState, a: &[Value]| {
                let v = boolean(a, 0)?;
                let $env = &mut s.settings.environment;
                $field = v;
                unit()
            }
        ));
    };
}

/// Registers a non-negative color getter/setter pair.
macro_rules! env_color {
    ($r:expr, $name:literal, $set:literal, |$env:ident| $field:expr) => {
        reg!($r.function(
            "env",
            $name,
            &[],
            Type::Vec3,
            |s: &mut GameState, _a: &[Value]| {
                let $env = &mut s.settings.environment;
                Ok(Value::Vec3($field))
            }
        ));
        reg!($r.function(
            "env",
            $set,
            &[Type::Vec3],
            Type::Unit,
            |s: &mut GameState, a: &[Value]| {
                let v = finite3(vec3(a, 0)?, $name)?.clamp(Vec3::ZERO, Vec3::splat(64.0));
                let $env = &mut s.settings.environment;
                $field = v;
                unit()
            }
        ));
    };
}

/// The procedural sky's colours (`env.set_sky_colors` and friends): a day/night
/// cycle or mood switch recolours the sky without an HDRI.
fn register_sky_gradient(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    let color = |a: &[Value], i: usize, what: &str| -> Result<Vec3, String> {
        Ok(finite3(vec3(a, i)?, what)?.clamp(Vec3::ZERO, Vec3::splat(64.0)))
    };
    reg!(r.function(
        "env",
        "set_sky_colors",
        &[Type::Vec3, Type::Vec3, Type::Vec3, Type::Vec3],
        Type::Unit,
        move |s: &mut GameState, a: &[Value]| {
            let top = color(a, 0, "sky top colour")?;
            let horizon = color(a, 1, "sky horizon colour")?;
            let ground_horizon = color(a, 2, "ground horizon colour")?;
            let ground_bottom = color(a, 3, "ground colour")?;
            let g = s
                .settings
                .environment
                .sky_gradient
                .get_or_insert_with(SkyGradient::default);
            g.top = top;
            g.horizon = horizon;
            g.ground_horizon = ground_horizon;
            g.ground_bottom = ground_bottom;
            unit()
        }
    ));
    reg!(r.function(
        "env",
        "set_sky_curves",
        &[Type::Float, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let sky = finite(a, 0, "sky curve")?;
            let ground = finite(a, 1, "ground curve")?;
            for (what, v) in [("sky curve", sky), ("ground curve", ground)] {
                if !(0.001..=1.0).contains(&v) {
                    return Err(format!("{what} must be between 0.001 and 1, got {v}"));
                }
            }
            let g = s
                .settings
                .environment
                .sky_gradient
                .get_or_insert_with(SkyGradient::default);
            g.curve = sky;
            g.ground_curve = ground;
            unit()
        }
    ));
    reg!(r.function(
        "env",
        "sky_top_color",
        &[],
        Type::Vec3,
        |s: &mut GameState, _a: &[Value]| {
            Ok(Value::Vec3(
                s.settings
                    .environment
                    .sky_gradient
                    .map_or(Vec3::ZERO, |g| g.top),
            ))
        }
    ));
    reg!(r.function(
        "env",
        "clear_sky_colors",
        &[],
        Type::Unit,
        |s: &mut GameState, _a: &[Value]| {
            s.settings.environment.sky_gradient = None;
            unit()
        }
    ));
    Ok(())
}

fn register_environment(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    // Sky and environment.
    env_float!(r, "sky_intensity", "set_sky_intensity", 0.0, 1000.0, |e| e
        .sky_intensity);
    env_color!(r, "sky_tint", "set_sky_tint", |e| e.sky_tint);
    // Ambient light: the sky's tint and clamp, and the flat ambient term.
    env_color!(r, "ibl_tint", "set_ibl_tint", |e| e.ibl_tint);
    env_color!(r, "flat_ambient_color", "set_flat_ambient_color", |e| e
        .flat_ambient_color);
    env_float!(
        r,
        "flat_ambient_intensity",
        "set_flat_ambient_intensity",
        0.0,
        MAX_FLAT_AMBIENT_INTENSITY,
        |e| e.flat_ambient_intensity
    );
    reg!(r.function(
        "env",
        "ibl_max_radiance",
        &[],
        Type::Float,
        |s: &mut GameState, _a: &[Value]| {
            Ok(f(s.settings.environment.ibl_max_radiance.unwrap_or(0.0)))
        }
    ));
    reg!(r.function(
        "env",
        "set_ibl_max_radiance",
        &[Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let v = finite(a, 0, "ibl_max_radiance")?;
            s.settings.environment.ibl_max_radiance =
                (v > 0.0).then(|| v.clamp(MIN_IBL_RADIANCE, MAX_IBL_RADIANCE));
            unit()
        }
    ));
    env_float!(
        r,
        "hdri_rotation",
        "set_hdri_rotation",
        -36000.0,
        36000.0,
        |e| e.hdri_rotation
    );
    register_sky_gradient(r)?;
    // Fog.
    env_bool!(r, "fog_enabled", "set_fog_enabled", |e| e.fog.enabled);
    env_float!(r, "fog_density", "set_fog_density", 0.0, 100.0, |e| e
        .fog
        .density);
    env_color!(r, "fog_color", "set_fog_color", |e| e.fog.color);
    reg!(r.function(
        "env",
        "fog_start",
        &[],
        Type::Float,
        |s: &mut GameState, _a: &[Value]| Ok(f(s.settings.environment.fog.start))
    ));
    reg!(r.function(
        "env",
        "fog_end",
        &[],
        Type::Float,
        |s: &mut GameState, _a: &[Value]| Ok(f(s.settings.environment.fog.end))
    ));
    reg!(r.function(
        "env",
        "set_fog_distance",
        &[Type::Float, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let start = finite(a, 0, "fog start")?.max(0.0);
            let end = finite(a, 1, "fog end")?;
            if end <= start {
                return Err(format!(
                    "fog end ({end}) must be greater than start ({start})"
                ));
            }
            let fog = &mut s.settings.environment.fog;
            fog.start = start;
            fog.end = end;
            unit()
        }
    ));
    reg!(r.function(
        "env",
        "set_fog_mode",
        &[Type::Str],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let name = string(a, 0)?;
            s.settings.environment.fog.mode = match name {
                "linear" => lookdev::FogMode::Linear,
                "exponential" => lookdev::FogMode::Exponential,
                "exponential_squared" => lookdev::FogMode::ExponentialSquared,
                other => {
                    return Err(format!(
                        "unknown fog mode `{other}` (linear, exponential, exponential_squared)"
                    ));
                }
            };
            unit()
        }
    ));
    reg!(r.function(
        "env",
        "fog_mode",
        &[],
        Type::Str,
        |s: &mut GameState, _a: &[Value]| {
            Ok(Value::Str(
                match s.settings.environment.fog.mode {
                    lookdev::FogMode::Linear => "linear",
                    lookdev::FogMode::Exponential => "exponential",
                    lookdev::FogMode::ExponentialSquared => "exponential_squared",
                }
                .into(),
            ))
        }
    ));
    reg!(r.function(
        "env",
        "set_height_fog",
        &[Type::Bool, Type::Float, Type::Float, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let enabled = boolean(a, 0)?;
            let height = finite(a, 1, "height fog height")?.clamp(-1e7, 1e7);
            let density = finite(a, 2, "height fog density")?.clamp(0.0, 100.0);
            let falloff = finite(a, 3, "height fog falloff")?.clamp(1e-4, 100.0);
            let fog = &mut s.settings.environment.fog;
            fog.height_fog = enabled;
            fog.height = height;
            fog.height_density = density;
            fog.height_falloff = falloff;
            unit()
        }
    ));
    env_float!(
        r,
        "height_fog_density",
        "set_height_fog_density",
        0.0,
        100.0,
        |e| e.fog.height_density
    );
    // Color grading.
    env_float!(
        r,
        "exposure_compensation",
        "set_exposure_compensation",
        -16.0,
        16.0,
        |e| e.grading.exposure_compensation
    );
    env_float!(r, "saturation", "set_saturation", 0.0, 4.0, |e| e
        .grading
        .saturation);
    env_float!(r, "contrast", "set_contrast", 0.0, 4.0, |e| e
        .grading
        .contrast);
    env_float!(
        r,
        "white_balance",
        "set_white_balance",
        -100.0,
        100.0,
        |e| e.grading.temperature
    );
    env_float!(r, "tint", "set_tint", -100.0, 100.0, |e| e.grading.tint);
    env_float!(r, "vignette", "set_vignette", 0.0, 1.0, |e| e
        .grading
        .vignette_intensity);
    env_float!(r, "lut_strength", "set_lut_strength", 0.0, 1.0, |e| e
        .grading
        .lut_strength);
    env_float!(
        r,
        "chromatic_aberration",
        "set_chromatic_aberration",
        0.0,
        1.0,
        |e| e.grading.chromatic_aberration
    );
    env_float!(r, "film_grain", "set_film_grain", 0.0, 1.0, |e| e
        .grading
        .grain_intensity);
    env_color!(r, "lift", "set_lift", |e| e.grading.lift);
    env_color!(r, "gamma", "set_gamma", |e| e.grading.gamma);
    env_color!(r, "gain", "set_gain", |e| e.grading.gain);
    reg!(r.function(
        "env",
        "color_lut",
        &[],
        Type::Str,
        |s: &mut GameState, _a: &[Value]| {
            Ok(Value::Str(
                s.settings
                    .environment
                    .color_lut
                    .clone()
                    .unwrap_or_default()
                    .into(),
            ))
        }
    ));
    reg!(r.function(
        "env",
        "set_color_lut",
        &[Type::Str],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let raw = string(a, 0)?;
            if raw.is_empty() {
                s.settings.environment.color_lut = None;
                return unit();
            }
            let path = normalize_path(raw).map_err(|e| e.to_string())?;
            if !matches!(
                extension(&path).as_deref(),
                Some("cube" | "png" | "jpg" | "jpeg")
            ) {
                return Err(format!(
                    "`{path}` is not a color LUT (a .cube file or a PNG/JPEG strip)"
                ));
            }
            if !s.assets.exists(&path) {
                return Err(format!("color LUT `{path}` not found"));
            }
            s.settings.environment.color_lut = Some(path);
            unit()
        }
    ));
    // Sun shadows: how far from the camera the cascades reach (Bevy's
    // `CascadeShadowConfig::maximum_distance`, Godot's
    // `directional_shadow_max_distance`), e.g. to fit a level that grows.
    env_float!(
        r,
        "shadow_distance",
        "set_shadow_distance",
        1.0,
        10_000.0,
        |e| e.shadows.max_distance
    );
    // Eye adaptation and anti-aliasing.
    env_bool!(r, "auto_exposure", "set_auto_exposure", |e| e
        .auto_exposure
        .enabled);
    reg!(r.function(
        "env",
        "msaa_samples",
        &[],
        Type::Int,
        |s: &mut GameState, _a: &[Value]| Ok(Value::Int(i64::from(
            s.settings.environment.msaa_samples
        )))
    ));
    reg!(r.function(
        "env",
        "set_msaa_samples",
        &[Type::Int],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let n = crate::bindings::int(a, 0)?;
            if !matches!(n, 1 | 2 | 4 | 8) {
                return Err(format!("MSAA samples must be 1, 2, 4 or 8, got {n}"));
            }
            s.settings.environment.msaa_samples = n as u32;
            unit()
        }
    ));
    Ok(())
}
