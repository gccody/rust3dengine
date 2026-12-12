//! Light cookies and IES profiles from scene data to pixels: a spot light's cookie masks
//! the floor, a missing file is reported once and leaves the light unshaped, and an IES
//! profile darkens a point light where the file says it does not shine. Particles with
//! lights light the floor around them through the same path. Skips without a GPU adapter.

use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::glam::Vec4;
use ember_runtime::core::glam::{Quat, Vec3};
use ember_runtime::core::particles::FloatRange;
use ember_runtime::core::scene::{SceneSettings, Tonemapping};
use ember_runtime::core::{
    LightCookie, LightProfile, Material, MeshRenderer, ParticleEmitter, ParticleGradient,
    ParticleLights, PointLight, Primitive, SpotLight, Transform, World,
};
use ember_runtime::particles::ParticleSystem;
use ember_runtime::render::SceneRenderer;
use ember_runtime::renderer::{CameraDesc, GpuContext, glb::encode_png, wgpu};

const SIZE: u32 = 64;

fn settings() -> SceneSettings {
    let mut s = SceneSettings::default();
    let env = &mut s.environment;
    env.show_skybox = false;
    env.clear_color = Vec3::ZERO;
    env.ibl_intensity = 0.0;
    env.bloom.enabled = false;
    env.ssao.enabled = false;
    env.fxaa = false;
    env.tonemapping = Tonemapping::None;
    s
}

/// A grey floor and one light 3 m above its centre (pointing down).
fn scene(light: impl FnOnce(&mut World, ember_runtime::core::EntityId)) -> World {
    let mut world = World::new();
    let floor = world.spawn_named("Floor");
    let mut t = Transform::from_translation(Vec3::new(0.0, -0.1, 0.0));
    t.scale = Vec3::new(20.0, 0.2, 20.0);
    world.insert(floor, t).unwrap();
    world
        .insert(
            floor,
            MeshRenderer::primitive(Primitive::Cube, Material::color(Vec3::splat(0.8))),
        )
        .unwrap();
    let id = world.spawn_named("Light");
    world
        .insert(
            id,
            Transform {
                translation: Vec3::new(0.0, 3.0, 0.0),
                rotation: Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2),
                ..Transform::default()
            },
        )
        .unwrap();
    light(&mut world, id);
    world.update_global_transforms();
    world
}

fn shoot(
    renderer: &mut SceneRenderer,
    ctx: &GpuContext,
    world: &World,
    assets: &dyn AssetSource,
) -> Vec<u8> {
    let camera = CameraDesc::look_at(Vec3::new(0.0, 8.0, 0.01), Vec3::ZERO, 0.9, 0.1, 50.0);
    renderer
        .render_to_rgba(
            ctx,
            world,
            &settings(),
            assets,
            camera,
            &[],
            &[],
            SIZE,
            SIZE,
        )
        .unwrap()
}

/// Red channel at a pixel.
fn red(img: &[u8], x: u32, y: u32) -> u8 {
    img[((y * SIZE + x) * 4) as usize]
}

#[test]
fn cookies_and_profiles_shape_scene_lights() {
    let ctx = match GpuContext::new_headless() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("skipping GPU test: {e}");
            return;
        }
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("lights")).unwrap();
    // Left half white, right half black.
    let mut rgba = Vec::new();
    for _ in 0..8 {
        for x in 0..8 {
            let v = if x < 4 { 255 } else { 0 };
            rgba.extend_from_slice(&[v, v, v, 255]);
        }
    }
    std::fs::write(
        dir.path().join("lights/halves.png"),
        encode_png(8, 8, &rgba).unwrap(),
    )
    .unwrap();
    // A downlight: full to 20°, nothing from 30°.
    std::fs::write(
        dir.path().join("lights/narrow.ies"),
        "IESNA:LM-63-2002\nTILT=NONE\n1 1000 1 4 1 1 2 0 0 0\n1 1 40\n0 20 30 90\n0\n900 900 0 0\n",
    )
    .unwrap();
    let assets = FsAssetSource::new(dir.path());
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let c = SIZE / 2;

    let spot = |cookie: &str| {
        let cookie = cookie.to_string();
        scene(move |w, id| {
            w.insert(
                id,
                SpotLight {
                    intensity: 30.0,
                    outer_angle: 40.0,
                    inner_angle: 35.0,
                    cast_shadows: false,
                    ..SpotLight::default()
                },
            )
            .unwrap();
            w.insert(
                id,
                LightCookie {
                    texture: cookie,
                    ..Default::default()
                },
            )
            .unwrap();
        })
    };
    let img = shoot(&mut renderer, &ctx, &spot("lights/halves.png"), &assets);
    let (left, right) = (red(&img, c - 8, c), red(&img, c + 8, c));
    assert!(left > 40 && right < 5, "masked: left {left}, right {right}");
    assert!(renderer.take_errors().is_empty());

    // A missing cookie: reported once, the light shines unmasked.
    let world = spot("lights/missing.png");
    let img = shoot(&mut renderer, &ctx, &world, &assets);
    assert!(red(&img, c + 8, c) > 40, "unmasked");
    let errors = renderer.take_errors();
    assert!(
        errors.iter().any(|e| e.contains("lights/missing.png")),
        "{errors:?}"
    );
    shoot(&mut renderer, &ctx, &world, &assets);
    assert!(renderer.take_errors().is_empty(), "reported once");

    // A point light pointing its profile down: lit below, dark 45° off.
    let point = |profile: Option<&str>| {
        let profile = profile.map(str::to_string);
        scene(move |w, id| {
            w.insert(
                id,
                PointLight {
                    intensity: 30.0,
                    range: 30.0,
                    ..PointLight::default()
                },
            )
            .unwrap();
            if let Some(ies) = profile {
                w.insert(id, LightProfile { ies }).unwrap();
            }
            // Point profiles aim along local -Y: undo the spot's downward tilt.
            w.insert(id, Transform::from_translation(Vec3::new(0.0, 3.0, 0.0)))
                .unwrap();
        })
    };
    let bare = shoot(&mut renderer, &ctx, &point(None), &assets);
    let shaped = shoot(
        &mut renderer,
        &ctx,
        &point(Some("lights/narrow.ies")),
        &assets,
    );
    assert!(renderer.take_errors().is_empty());
    // 3 m off centre on a 3 m tall light is 45° from the nadir; the frame shows about
    // 7.7 m across 64 pixels.
    let off = c + (3.0 / 7.7 * SIZE as f32) as u32;
    assert!(red(&bare, c, c).abs_diff(red(&shaped, c, c)) < 6);
    assert!(red(&bare, off, c) > 20, "{}", red(&bare, off, c));
    assert!(red(&shaped, off, c) < 3, "{}", red(&shaped, off, c));

    // Red sparks 0.5 m above the floor carrying lights: the floor around them turns red.
    let sparks = |lights: bool| {
        let mut world = scene(|w, id| {
            w.insert(
                id,
                ParticleEmitter {
                    rate: 0.0,
                    speed: FloatRange::constant(0.0),
                    lifetime: FloatRange::constant(5.0),
                    size: FloatRange::constant(0.02),
                    color: Vec4::new(1.0, 0.0, 0.0, 1.0),
                    color_over_lifetime: ParticleGradient::from_keys(&[(0.0, Vec4::ONE)]),
                    lights: ParticleLights {
                        enabled: lights,
                        intensity: 6.0,
                        range: 4.0,
                        ..ParticleLights::default()
                    },
                    ..ParticleEmitter::default()
                },
            )
            .unwrap();
            w.insert(id, Transform::from_translation(Vec3::new(0.0, 0.5, 0.0)))
                .unwrap();
        });
        world.update_global_transforms();
        let id = world.find_by_name("Light").unwrap();
        let mut system = ParticleSystem::new();
        system.update(&mut world, 0.0, 0.0);
        ember_runtime::particles::burst(&mut world, id, 3).unwrap();
        world
    };
    let dark = shoot(&mut renderer, &ctx, &sparks(false), &assets);
    let lit = shoot(&mut renderer, &ctx, &sparks(true), &assets);
    assert!(renderer.take_errors().is_empty());
    assert!(red(&dark, c + 6, c) < 3, "{}", red(&dark, c + 6, c));
    assert!(red(&lit, c + 6, c) > 30, "{}", red(&lit, c + 6, c));
    let green = lit[((c * SIZE + c + 6) * 4 + 1) as usize];
    assert!(green < 3, "the light takes the particle's colour: {green}");
}
