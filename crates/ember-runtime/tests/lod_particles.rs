//! Level of detail and particles from scene data to pixels: glTF `_LOD<n>` meshes become one
//! entity with a `Lod`, the scene renderer picks the level per frame (with hysteresis and a
//! cull distance, cross-fading switches in the live view), particle emitters simulate through the game loop (honouring time scale and
//! inactive entities) and draw as billboards, meshes or trails. GPU tests skip without an
//! adapter.

use std::sync::{Arc, OnceLock};

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::{Vec3, Vec4};
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{
    DirectionalLight, EmitterShape, EntityId, FloatRange, Inactive, Lod, LodChoice, MeshRenderer,
    MeshSource, Name, ParticleEmitter, ParticleGradient, ParticleMesh, ParticleTrails, Transform,
    World,
};
use ember_runtime::render::{SceneRenderer, instantiate_model, load_model_nodes};
use ember_runtime::renderer::{CameraDesc, GpuContext, samples, wgpu};
use ember_runtime::{Simulation, particles};

const ROCK: &str = "models/lod_rock.glb";

/// One GPU device for the whole test binary, for speed (a device takes a few hundred
/// milliseconds to create). Per-test devices would be safe too: `GpuContext` serialises
/// device creation and teardown process-wide (`ember-renderer/tests/device_lifecycle.rs`).
fn gpu() -> Option<GpuContext> {
    static CTX: OnceLock<Option<GpuContext>> = OnceLock::new();
    CTX.get_or_init(|| match GpuContext::new_headless() {
        Ok(c) => Some(c),
        Err(e) => {
            eprintln!("skipping GPU test: {e}");
            None
        }
    })
    .clone()
}

fn assets() -> Arc<dyn AssetSource> {
    let mut w = PakWriter::new();
    w.add(ROCK, samples::lod_rock_glb().unwrap()).unwrap();
    w.add("textures/smoke.png", samples::smoke_flipbook_png().unwrap())
        .unwrap();
    Arc::new(PakAssetSource::from_bytes(w.to_bytes()).unwrap())
}

fn named(world: &World, name: &str) -> Vec<EntityId> {
    world
        .entities()
        .into_iter()
        .filter(|&id| world.get::<Name>(id).is_some_and(|n| n.0 == name))
        .collect()
}

fn dark_settings() -> SceneSettings {
    let mut s = SceneSettings::default();
    s.environment.show_skybox = false;
    s.environment.clear_color = Vec3::ZERO;
    s.environment.bloom.enabled = false;
    s.environment.ssao.enabled = false;
    s
}

/// A rock instantiated from the sample model, lit from the camera's side.
fn rock_world(assets: &dyn AssetSource) -> (World, EntityId) {
    let mut world = World::new();
    let layout = load_model_nodes(assets, ROCK).unwrap();
    instantiate_model(&mut world, &layout, ROCK, "Rock");
    let sun = world.spawn_named("Sun");
    world.insert(sun, DirectionalLight::default()).unwrap();
    world.update_global_transforms();
    let lod0 = named(&world, "Rock_LOD0")[0];
    (world, lod0)
}

#[test]
fn lod_meshes_import_as_one_entity() {
    let assets = assets();
    let (world, lod0) = rock_world(assets.as_ref());
    assert!(
        named(&world, "Rock_LOD1").is_empty(),
        "coarser levels need no entity"
    );
    assert!(named(&world, "Rock_LOD2").is_empty());
    let mr = world.get::<MeshRenderer>(lod0).unwrap();
    assert_eq!(
        mr.mesh,
        MeshSource::Gltf {
            path: ROCK.into(),
            node: 0
        }
    );
    let lod = world.get::<Lod>(lod0).unwrap();
    assert_eq!(lod.level_count(), 2);
    assert_eq!(
        lod.levels[1].mesh,
        MeshSource::Gltf {
            path: ROCK.into(),
            node: 2
        }
    );
    assert_eq!(lod.levels[0].screen_size, 0.5);
    // The Lod survives a scene round trip.
    let scene = SceneFile::from_world(&world, "Rocks", SceneSettings::default());
    let text = scene.to_ron().unwrap();
    let back = SceneFile::from_ron(&text).unwrap().to_world().unwrap();
    let id = named(&back, "Rock_LOD0")[0];
    assert_eq!(back.get::<Lod>(id).unwrap().levels, lod.levels);
}

#[test]
fn scene_renderer_switches_levels_with_distance() {
    let Some(ctx) = gpu() else { return };
    let assets = assets();
    let (mut world, rock) = rock_world(assets.as_ref());
    let settings = dark_settings();
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let (w, h) = (64u32, 64u32);
    let shoot = |renderer: &mut SceneRenderer, world: &World, distance: f32| {
        let camera = CameraDesc::look_at(
            Vec3::new(0.0, 0.5, distance),
            Vec3::new(0.0, 0.5, 0.0),
            0.6,
            0.1,
            500.0,
        );
        let px = renderer
            .render_to_rgba(
                &ctx,
                world,
                &settings,
                assets.as_ref(),
                camera,
                &[],
                &[],
                w,
                h,
            )
            .unwrap();
        let i = ((h / 2 * w + w / 2) * 4) as usize;
        ([px[i], px[i + 1], px[i + 2]], renderer.lod_choice(rock))
    };
    let dominant = |p: [u8; 3]| (0..3).max_by_key(|&c| p[c]).unwrap();

    let (near, choice) = shoot(&mut renderer, &world, 3.0);
    assert_eq!(choice, Some(LodChoice::Level(0)));
    assert_eq!(dominant(near), 0, "LOD0 is red: {near:?}");
    let (mid, choice) = shoot(&mut renderer, &world, 9.0);
    assert_eq!(choice, Some(LodChoice::Level(1)));
    assert_eq!(dominant(mid), 1, "LOD1 is green: {mid:?}");
    let (far, choice) = shoot(&mut renderer, &world, 30.0);
    assert_eq!(choice, Some(LodChoice::Level(2)));
    assert_eq!(dominant(far), 2, "LOD2 is blue: {far:?}");

    // Hysteresis: just inside the LOD1 threshold coming from farther away stays coarse.
    let (_, from_far) = shoot(&mut renderer, &world, 13.0);
    assert_eq!(from_far, Some(LodChoice::Level(2)));
    let (_, back) = shoot(&mut renderer, &world, 11.9);
    assert_eq!(
        back,
        Some(LodChoice::Level(2)),
        "within the hysteresis band"
    );
    let (_, closer) = shoot(&mut renderer, &world, 10.0);
    assert_eq!(closer, Some(LodChoice::Level(1)));

    // A cull distance hides the object entirely.
    world.get_mut::<Lod>(rock).unwrap().cull_distance = 50.0;
    let (culled, choice) = shoot(&mut renderer, &world, 60.0);
    assert_eq!(choice, Some(LodChoice::Culled));
    assert_eq!(culled, [0, 0, 0]);

    // A forced level ignores distance (authored data, shipped with the game).
    world.get_mut::<Lod>(rock).unwrap().force_level = Some(2);
    let (forced, choice) = shoot(&mut renderer, &world, 3.0);
    assert_eq!(choice, Some(LodChoice::Level(2)));
    assert_eq!(dominant(forced), 2);
    world.get_mut::<Lod>(rock).unwrap().force_level = None;

    // The editor's preview override wins without touching the component.
    let mut overrides = std::collections::BTreeMap::new();
    overrides.insert(rock, 1);
    renderer.set_lod_overrides(&overrides);
    let (previewed, choice) = shoot(&mut renderer, &world, 3.0);
    assert_eq!(choice, Some(LodChoice::Level(1)));
    assert_eq!(dominant(previewed), 1);
    overrides.insert(rock, 99);
    renderer.set_lod_overrides(&overrides);
    assert_eq!(
        shoot(&mut renderer, &world, 3.0).1,
        Some(LodChoice::Level(2)),
        "clamped"
    );
    renderer.set_lod_overrides(&Default::default());
    assert_eq!(
        shoot(&mut renderer, &world, 3.0).1,
        Some(LodChoice::Level(0))
    );
    assert_eq!(world.get::<Lod>(rock).unwrap().force_level, None);

    // Entities without a Lod report none.
    let other = world.spawn_named("Plain");
    assert_eq!(renderer.lod_choice(other), None);
}

#[test]
fn level_hysteresis_is_remembered_per_view() {
    let Some(ctx) = gpu() else { return };
    let assets = assets();
    let (world, rock) = rock_world(assets.as_ref());
    let settings = dark_settings();
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let mut renderer = SceneRenderer::new(&ctx, format).unwrap();
    let (w, h) = (64u32, 64u32);
    let target = ctx.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("live view"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let camera = |distance: f32| {
        CameraDesc::look_at(
            Vec3::new(0.0, 0.5, distance),
            Vec3::new(0.0, 0.5, 0.0),
            0.6,
            0.1,
            500.0,
        )
    };
    let live = |renderer: &mut SceneRenderer, distance: f32| {
        renderer.render(
            &ctx,
            &world,
            &settings,
            assets.as_ref(),
            camera(distance),
            &[],
            &[],
            &[],
            &view,
            w,
            h,
        );
        renderer.lod_choice(rock)
    };
    assert_eq!(live(&mut renderer, 30.0), Some(LodChoice::Level(2)));
    // A close-up screenshot from another camera ...
    renderer
        .render_to_rgba(
            &ctx,
            &world,
            &settings,
            assets.as_ref(),
            camera(3.0),
            &[],
            &[],
            w,
            h,
        )
        .unwrap();
    assert_eq!(renderer.lod_choice(rock), Some(LodChoice::Level(0)));
    // ... does not reset the live view's memory: within the band it stays coarse.
    assert_eq!(live(&mut renderer, 11.9), Some(LodChoice::Level(2)));
}

/// Frames that keep their draws skip choosing the levels of rocks the camera cannot have
/// changed (it stayed within their slack): along a walk back and forth with steps of every
/// size, a change of field of view, an editor override and a moved rock, every rock draws
/// what choosing every frame (`Lod::select` with the last frame's choice) would.
#[test]
fn kept_levels_match_choosing_every_frame() {
    use ember_runtime::lod::{bounding_sphere, screen_size};
    let Some(ctx) = gpu() else { return };
    let assets = assets();
    let (mut world, rock) = rock_world(assets.as_ref());
    let mr = MeshRenderer::clone(&world.get::<MeshRenderer>(rock).unwrap());
    let lod = Lod::clone(&world.get::<Lod>(rock).unwrap());
    let mut rocks = vec![rock];
    for i in 1..12 {
        let e = world.spawn_named("Rock");
        world
            .insert(
                e,
                Transform {
                    translation: Vec3::new(i as f32 * 1.7 - 9.0, 0.0, -(i as f32) * 2.3),
                    ..Transform::default()
                },
            )
            .unwrap();
        world.insert(e, mr.clone()).unwrap();
        world.insert(e, lod.clone()).unwrap();
        rocks.push(e);
    }
    world.update_global_transforms();
    let settings = dark_settings();
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let mut renderer = SceneRenderer::new(&ctx, format).unwrap();
    let (w, h) = (32u32, 32u32);
    let target = ctx.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("live view"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    // The camera walks away and back, in steps from 1 cm to 4 m.
    let mut path = Vec::new();
    let mut z = 2.0f32;
    for step in 0..240 {
        let size = [0.01, 0.05, 0.3, 1.0, 4.0][step / 12 % 5];
        z += if step < 120 { size } else { -size };
        path.push(z.max(0.5));
    }
    let mut previous: Vec<Option<LodChoice>> = vec![None; rocks.len()];
    let mut seen = std::collections::HashSet::new();
    for (frame, &z) in path.iter().enumerate() {
        // The field of view narrows for a while, and one rock is previewed at level 1.
        let fov = if (100..130).contains(&frame) {
            0.3
        } else {
            0.8
        };
        let mut overrides = std::collections::BTreeMap::new();
        if (150..170).contains(&frame) {
            overrides.insert(rocks[3], 1u32);
        }
        renderer.set_lod_overrides(&overrides);
        if frame == 60 {
            world.get_mut::<Transform>(rocks[5]).unwrap().translation.z += 6.0;
            world.update_global_transforms();
        }
        let camera = CameraDesc::look_at(
            Vec3::new(0.3, 1.0, z),
            Vec3::new(0.0, 0.5, -10.0),
            fov,
            0.1,
            500.0,
        );
        renderer.render(
            &ctx,
            &world,
            &settings,
            assets.as_ref(),
            camera,
            &[],
            &[],
            &[],
            &view,
            w,
            h,
        );
        for (k, &id) in rocks.iter().enumerate() {
            let expected = match overrides.get(&id) {
                Some(&level) => LodChoice::Level(level as usize),
                None => {
                    let bounds = renderer
                        .local_bounds(&ctx, assets.as_ref(), &world, id)
                        .unwrap();
                    let transform = world.global_transform(id).matrix();
                    let (centre, radius) = bounding_sphere(&bounds, &transform);
                    let (size, distance) = screen_size(&camera, centre, radius);
                    lod.select(size, distance, previous[k])
                }
            };
            assert_eq!(
                renderer.lod_choice(id),
                Some(expected),
                "frame {frame} (camera at {z}), rock {k}"
            );
            previous[k] = Some(expected);
            seen.insert(expected);
        }
    }
    assert!(seen.len() >= 3, "the walk crosses levels: {seen:?}");
}

/// Captures choose levels of detail from where they capture, not from the camera: an
/// irradiance bake whose camera (at the volume's centre, inside the rock) draws the red
/// LOD 0 sees the blue LOD 2 from its probes about eight metres away.
#[test]
fn captures_choose_levels_from_their_own_position() {
    // Plain, and drawn by a custom shader (whose draws are resolved every frame).
    for shader in [None, Some("builtin:wind")] {
        captured_levels(shader);
    }
}

fn captured_levels(shader: Option<&str>) {
    use ember_runtime::core::lighting::IrradianceVolume;
    use ember_runtime::renderer::BakeStatus;
    let Some(ctx) = gpu() else { return };
    let assets = assets();
    let (mut world, rock) = rock_world(assets.as_ref());
    if let Some(shader) = shader {
        let mut mr = world.get_mut::<MeshRenderer>(rock).unwrap();
        mr.material.shader = Some(shader.into());
        // Still: the wind sways nothing.
        mr.material
            .shader_params
            .insert("strength".into(), Vec4::ZERO);
    }
    let volume = world.spawn_named("Volume");
    world
        .insert(
            volume,
            IrradianceVolume {
                size: Vec3::new(24.0, 4.0, 24.0),
                probe_counts: [2, 2, 2],
                bounces: 1,
                resolution: 16,
                ..IrradianceVolume::default()
            },
        )
        .unwrap();
    world.update_global_transforms();
    let settings = dark_settings();
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    renderer
        .start_irradiance_bake(&ctx, &world, &settings, volume)
        .unwrap();
    let data = loop {
        match renderer
            .step_irradiance_bake(&ctx, &world, &settings, assets.as_ref(), 8)
            .unwrap()
        {
            BakeStatus::Finished(data) => break data,
            BakeStatus::Running(_) => {}
            BakeStatus::Idle => panic!("the bake stopped"),
        }
    };
    assert_eq!(renderer.lod_choice(rock), Some(LodChoice::Level(0)));
    // The sun's light off the blue level (0.3, 0.45, 0.9), not the red one
    // (0.85, 0.3, 0.25), where a probe sees the lit side.
    let mut lit = 0;
    for probe in &data.probes {
        let light = probe.coefficients[0];
        if light.z > 0.0 {
            lit += 1;
            assert!(
                light.z > 1.5 * light.x && light.z > 1.2 * light.y,
                "the probes see the blue level ({shader:?}): {light}"
            );
        }
    }
    assert!(lit >= 2, "{lit} probes see the rock");
}

/// Renders a live frame (the view that cross-fades) of `world` and reads it back.
#[allow(clippy::too_many_arguments)]
fn live_pixels(
    ctx: &GpuContext,
    renderer: &mut SceneRenderer,
    world: &World,
    settings: &SceneSettings,
    assets: &dyn AssetSource,
    camera: CameraDesc,
    w: u32,
    h: u32,
) -> Vec<u8> {
    let target = ctx.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("live view"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    renderer.render(
        ctx,
        world,
        settings,
        assets,
        camera,
        &[],
        &[],
        &[],
        &view,
        w,
        h,
    );
    let row = (w * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buffer = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("live readback"),
        size: u64::from(row * h),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = ctx
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    encoder.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: Some(h),
            },
        },
        wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
    );
    ctx.queue.submit([encoder.finish()]);
    buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
    ctx.device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    let data = buffer.slice(..).get_mapped_range().unwrap();
    (0..h as usize)
        .flat_map(|y| {
            let start = y * row as usize;
            data[start..start + w as usize * 4].to_vec()
        })
        .collect()
}

#[test]
fn live_level_switches_cross_fade() {
    let Some(ctx) = gpu() else { return };
    let assets = assets();
    let (world, rock) = rock_world(assets.as_ref());
    world.get_mut::<Lod>(rock).unwrap().fade_time = 0.4;
    let settings = dark_settings();
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    renderer.set_lod_fade_step(Some(0.1));
    let (w, h) = (64u32, 64u32);
    let camera = |distance: f32| {
        CameraDesc::look_at(
            Vec3::new(0.0, 0.5, distance),
            Vec3::new(0.0, 0.5, 0.0),
            0.6,
            0.1,
            500.0,
        )
    };
    // (red-dominant, green-dominant) pixels around the rock's centre.
    let shoot = |renderer: &mut SceneRenderer, world: &World, distance: f32| {
        let px = live_pixels(
            &ctx,
            renderer,
            world,
            &settings,
            assets.as_ref(),
            camera(distance),
            w,
            h,
        );
        let (mut red, mut green) = (0, 0);
        for y in h / 2 - 3..=h / 2 + 3 {
            for x in w / 2 - 3..=w / 2 + 3 {
                let i = ((y * w + x) * 4) as usize;
                let (r, g, b) = (px[i], px[i + 1], px[i + 2]);
                if r > g && r > b {
                    red += 1;
                } else if g > r && g > b {
                    green += 1;
                }
            }
        }
        (red, green)
    };
    let (red, green) = shoot(&mut renderer, &world, 3.0);
    assert!(
        red > 40 && green == 0,
        "LOD0 alone: {red} red, {green} green"
    );
    assert_eq!(
        renderer.lod_fade(rock),
        None,
        "the first frame does not fade"
    );

    // Switching to LOD1 fades over 0.4 s (four frames of 0.1 s), both levels meanwhile.
    let (red, green) = shoot(&mut renderer, &world, 9.0);
    let fade = renderer.lod_fade(rock).unwrap();
    assert_eq!(fade.from, LodChoice::Level(0));
    assert!((fade.progress - 0.25).abs() < 1e-5, "{fade:?}");
    assert!(
        red > 0 && green > 0,
        "both levels: {red} red, {green} green"
    );
    let (_, mid_green) = shoot(&mut renderer, &world, 9.0);
    let (_, late_green) = shoot(&mut renderer, &world, 9.0);
    assert!(
        late_green > mid_green,
        "LOD1 takes over: {mid_green} → {late_green}"
    );
    let (red, green) = shoot(&mut renderer, &world, 9.0);
    assert_eq!(renderer.lod_fade(rock), None, "complete");
    assert!(
        red == 0 && green > 40,
        "LOD1 alone: {red} red, {green} green"
    );

    // Screenshots switch at once and leave the live fade state alone.
    renderer
        .render_to_rgba(
            &ctx,
            &world,
            &settings,
            assets.as_ref(),
            camera(3.0),
            &[],
            &[],
            w,
            h,
        )
        .unwrap();
    assert_eq!(renderer.lod_choice(rock), Some(LodChoice::Level(0)));
    assert_eq!(renderer.lod_fade(rock), None);

    // A fade time of 0 switches instantly.
    world.get_mut::<Lod>(rock).unwrap().fade_time = 0.0;
    let (red, green) = shoot(&mut renderer, &world, 3.0);
    assert_eq!(renderer.lod_fade(rock), None);
    assert!(red > 40 && green == 0, "{red} red, {green} green");
}

fn emitter() -> ParticleEmitter {
    ParticleEmitter {
        rate: 200.0,
        lifetime: FloatRange { min: 1.0, max: 1.0 },
        speed: FloatRange { min: 0.0, max: 0.2 },
        shape: EmitterShape::Point,
        size: FloatRange { min: 0.6, max: 0.6 },
        color: Vec4::new(1.0, 0.6, 0.2, 1.0),
        color_over_lifetime: ParticleGradient::default(),
        seed: 7,
        ..ParticleEmitter::default()
    }
}

#[test]
fn particles_render_as_billboards() {
    let Some(ctx) = gpu() else { return };
    let assets = assets();
    let mut world = World::new();
    let id = world.spawn_named("Sparks");
    world.insert(id, Transform::default()).unwrap();
    world.insert(id, emitter()).unwrap();
    let smoke = world.spawn_named("Smoke");
    world
        .insert(smoke, Transform::from_translation(Vec3::new(1.5, 0.0, 0.0)))
        .unwrap();
    world
        .insert(
            smoke,
            ParticleEmitter {
                texture: Some("textures/smoke.png".into()),
                flipbook: ember_runtime::core::Flipbook {
                    columns: 4,
                    rows: 4,
                    fps: 0.0,
                    random_start: false,
                },
                blend: ember_runtime::core::ParticleBlend::Alpha,
                ..emitter()
            },
        )
        .unwrap();
    world.update_global_transforms();
    let mut system = particles::ParticleSystem::new();
    for _ in 0..30 {
        system.update(&mut world, 1.0 / 60.0, 1.0 / 60.0);
    }
    let (playing, count) = particles::status(&world, id);
    assert!(playing && count > 50, "{count} particles");

    let settings = dark_settings();
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let camera = CameraDesc::look_at(Vec3::new(0.0, 0.0, 5.0), Vec3::ZERO, 0.8, 0.1, 100.0);
    let (w, h) = (64u32, 64u32);
    let mut shoot = |world: &World| {
        let px = renderer
            .render_to_rgba(
                &ctx,
                world,
                &settings,
                assets.as_ref(),
                camera,
                &[],
                &[],
                w,
                h,
            )
            .unwrap();
        let i = ((h / 2 * w + w / 2) * 4) as usize;
        (
            [px[i], px[i + 1], px[i + 2]],
            renderer.drawn_particle_count(),
        )
    };
    let (centre, drawn) = shoot(&world);
    assert!(drawn >= 2 * count - 10, "both emitters draw: {drawn}");
    assert!(
        centre[0] > 100 && centre[0] >= centre[2],
        "bright additive glow at the emitter: {centre:?}"
    );

    // Inactive emitters draw nothing (and keep their particles for later).
    world.insert(id, Inactive {}).unwrap();
    world.insert(smoke, Inactive {}).unwrap();
    let (dark, drawn) = shoot(&world);
    assert_eq!(drawn, 0);
    assert_eq!(dark, [0, 0, 0]);
}

/// Mesh particles draw as lit meshes (no billboards); trails draw strips (and, with
/// `show_particles` off, no billboards either). Both honour activation.
#[test]
fn mesh_particles_and_trails_render() {
    let Some(ctx) = gpu() else { return };
    let assets = assets();
    let mut world = World::new();
    let sun = world.spawn_named("Sun");
    world.insert(sun, DirectionalLight::default()).unwrap();
    let debris = world.spawn_named("Debris");
    world.insert(debris, Transform::default()).unwrap();
    world
        .insert(
            debris,
            ParticleEmitter {
                size: FloatRange { min: 0.4, max: 0.4 },
                mesh: Some(ParticleMesh::default()),
                ..emitter()
            },
        )
        .unwrap();
    let sparks = world.spawn_named("Sparks");
    world.insert(sparks, Transform::default()).unwrap();
    world
        .insert(
            sparks,
            ParticleEmitter {
                speed: FloatRange { min: 1.0, max: 1.0 },
                shape: EmitterShape::Cone {
                    angle: 20.0,
                    radius: 0.0,
                },
                trails: ParticleTrails {
                    enabled: true,
                    min_distance: 0.02,
                    width: 0.1,
                    show_particles: false,
                    ..ParticleTrails::default()
                },
                ..emitter()
            },
        )
        .unwrap();
    world.insert(sparks, Inactive {}).unwrap();
    world.update_global_transforms();
    let mut system = particles::ParticleSystem::new();
    let mut step = |world: &mut World| {
        for _ in 0..30 {
            system.update(world, 1.0 / 60.0, 1.0 / 60.0);
        }
    };
    step(&mut world);

    let settings = dark_settings();
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let camera = CameraDesc::look_at(Vec3::new(0.0, 0.0, 5.0), Vec3::ZERO, 0.8, 0.1, 100.0);
    let (w, h) = (64u32, 64u32);
    let mut shoot = |world: &World| {
        let px = renderer
            .render_to_rgba(
                &ctx,
                world,
                &settings,
                assets.as_ref(),
                camera,
                &[],
                &[],
                w,
                h,
            )
            .unwrap();
        let lit = px.chunks(4).filter(|p| p[0] > 20).count();
        (
            lit,
            renderer.drawn_particle_count(),
            renderer.drawn_trail_vertex_count(),
        )
    };
    let (lit, billboards, trails) = shoot(&world);
    assert!(lit > 20, "the cubes show: {lit} lit pixels");
    assert_eq!((billboards, trails), (0, 0), "meshes are not billboards");

    world.insert(debris, Inactive {}).unwrap();
    world.remove::<Inactive>(sparks);
    step(&mut world);
    let (lit, billboards, trails) = shoot(&world);
    assert!(lit > 10, "the trails show: {lit} lit pixels");
    assert_eq!(billboards, 0, "trails only");
    assert!(trails > 100, "{trails} trail vertices");

    world.insert(sparks, Inactive {}).unwrap();
    let (lit, billboards, trails) = shoot(&world);
    assert_eq!((lit, billboards, trails), (0, 0, 0));
}

fn sim_with_emitter(emitter: ParticleEmitter) -> (Simulation, EntityId) {
    let mut world = World::new();
    let id = world.spawn_named("Emitter");
    world.insert(id, Transform::default()).unwrap();
    world.insert(id, emitter).unwrap();
    let scene = SceneFile::from_world(&world, "Test", SceneSettings::default());
    let sim = Simulation::new(
        &scene,
        assets(),
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    let id = sim
        .state
        .world
        .entities()
        .into_iter()
        .find(|&e| sim.state.world.has::<ParticleEmitter>(e))
        .unwrap();
    (sim, id)
}

#[test]
fn the_game_loop_simulates_particles_on_game_time() {
    let (mut sim, id) = sim_with_emitter(emitter());
    sim.step_frames(30, 1.0 / 60.0);
    let (playing, count) = particles::status(&sim.state.world, id);
    assert!(playing);
    assert!((95..=105).contains(&count), "200/s for 0.5 s: {count}");

    // Time scale 0 freezes the simulation: nothing spawns, nothing ages.
    sim.state.time.time_scale = 0.0;
    sim.step_frames(120, 1.0 / 60.0);
    assert_eq!(particles::status(&sim.state.world, id).1, count);

    // Unscaled emitters (pause-menu effects) keep running.
    let (mut sim, id) = sim_with_emitter(ParticleEmitter {
        unscaled_time: true,
        ..emitter()
    });
    sim.state.time.time_scale = 0.0;
    sim.step_frames(30, 1.0 / 60.0);
    assert!(particles::status(&sim.state.world, id).1 > 90);
}

#[test]
fn particle_state_is_deterministic_and_seeded() {
    let run = |seed: u64| {
        let (mut sim, id) = sim_with_emitter(ParticleEmitter {
            seed,
            speed: FloatRange { min: 1.0, max: 3.0 },
            shape: EmitterShape::Sphere {
                radius: 1.0,
                surface: false,
            },
            ..emitter()
        });
        sim.step_frames(20, 1.0 / 60.0);
        let state = sim.state.world.get::<particles::ParticleState>(id).unwrap();
        state
            .particles()
            .iter()
            .map(|p| p.position)
            .collect::<Vec<_>>()
    };
    assert_eq!(run(3), run(3));
    assert_ne!(run(3), run(4));
}

/// In the game loop particles collide with the physics colliders (a static box under the
/// emitter) and fire collision sub-emitters; without the collider they fall through.
#[test]
fn game_particles_land_on_colliders_and_fire_sub_emitters() {
    use ember_runtime::core::{
        Collider, ColliderShape, ParticleBurst, ParticleCollision, SubEmitter, SubEmitterTrigger,
    };
    let run = |with_ground: bool| {
        let mut world = World::new();
        let splash = world.spawn_named("Splash");
        world.insert(splash, Transform::default()).unwrap();
        world
            .insert(
                splash,
                ParticleEmitter {
                    play_on_start: false,
                    rate: 0.0,
                    lifetime: FloatRange { min: 5.0, max: 5.0 },
                    speed: FloatRange { min: 0.0, max: 0.0 },
                    ..ParticleEmitter::default()
                },
            )
            .unwrap();
        let drops = world.spawn_named("Rain");
        world
            .insert(
                drops,
                Transform {
                    translation: Vec3::new(0.0, 3.0, 0.0),
                    ..Transform::default()
                },
            )
            .unwrap();
        world
            .insert(
                drops,
                ParticleEmitter {
                    rate: 0.0,
                    looping: false,
                    bursts: vec![ParticleBurst {
                        count: 8,
                        ..ParticleBurst::default()
                    }],
                    lifetime: FloatRange { min: 4.0, max: 4.0 },
                    speed: FloatRange { min: 0.0, max: 0.0 },
                    gravity: Vec3::new(0.0, -9.81, 0.0),
                    collision: ParticleCollision {
                        enabled: true,
                        kill_on_hit: true,
                        ..ParticleCollision::default()
                    },
                    sub_emitters: vec![SubEmitter {
                        trigger: SubEmitterTrigger::Collision,
                        emitter: splash,
                        count: 2,
                        ..SubEmitter::default()
                    }],
                    ..ParticleEmitter::default()
                },
            )
            .unwrap();
        if with_ground {
            let ground = world.spawn_named("Ground");
            world.insert(ground, Transform::default()).unwrap();
            world
                .insert(
                    ground,
                    Collider {
                        shape: ColliderShape::Box {
                            half_extents: Vec3::new(5.0, 0.5, 5.0),
                        },
                        ..Collider::default()
                    },
                )
                .unwrap();
        }
        let scene = SceneFile::from_world(&world, "Rain", SceneSettings::default());
        let mut sim = Simulation::new(
            &scene,
            assets(),
            Audio::silent(),
            &SimulationSettings::default(),
        )
        .unwrap();
        let find = |sim: &Simulation, name: &str| named(&sim.state.world, name)[0];
        let (rain, splash) = (find(&sim, "Rain"), find(&sim, "Splash"));
        sim.step_frames(60, 1.0 / 60.0);
        let rain_left = particles::status(&sim.state.world, rain).1;
        let state = sim.state.world.get::<particles::ParticleState>(splash);
        let splashes: Vec<Vec3> = state
            .map(|s| s.particles().iter().map(|p| p.position).collect())
            .unwrap_or_default();
        (rain_left, splashes)
    };
    let (left, splashes) = run(true);
    assert_eq!(left, 0, "every drop hit the ground and died");
    assert_eq!(splashes.len(), 16, "two splash particles per drop");
    for p in &splashes {
        assert!((p.y - 0.55).abs() < 0.1, "splash on the box top: {p}");
    }
    let (left, splashes) = run(false);
    assert_eq!(left, 8, "no ground: the drops keep falling");
    assert!(splashes.is_empty());
}

/// CPU cost of mesh particles per frame (extraction and renderer preparation, the part that
/// grows with the particle count), against the same scene without them. Prints the cost per
/// thousand particles. Run with
/// `cargo test --release -p ember-runtime --test lod_particles -- --ignored --nocapture mesh_particle_cpu_cost`.
#[test]
#[ignore = "performance measurement"]
fn mesh_particle_cpu_cost() {
    let Some(ctx) = gpu() else { return };
    let assets = assets();
    let settings = dark_settings();
    let camera = CameraDesc::look_at(Vec3::new(0.0, 4.0, 30.0), Vec3::ZERO, 0.8, 0.1, 200.0);
    let measure = |count: u32| {
        let mut world = World::new();
        let sun = world.spawn_named("Sun");
        world.insert(sun, DirectionalLight::default()).unwrap();
        let debris = world.spawn_named("Debris");
        world.insert(debris, Transform::default()).unwrap();
        world
            .insert(
                debris,
                ParticleEmitter {
                    rate: 0.0,
                    looping: false,
                    bursts: vec![ember_runtime::core::ParticleBurst {
                        count,
                        ..Default::default()
                    }],
                    max_particles: count.max(1),
                    lifetime: FloatRange {
                        min: 100.0,
                        max: 100.0,
                    },
                    speed: FloatRange { min: 0.0, max: 0.0 },
                    shape: EmitterShape::Box {
                        half_extents: Vec3::splat(10.0),
                    },
                    size: FloatRange { min: 0.2, max: 0.4 },
                    angular_velocity: FloatRange {
                        min: -90.0,
                        max: 90.0,
                    },
                    mesh: Some(ParticleMesh::default()),
                    ..ParticleEmitter::default()
                },
            )
            .unwrap();
        world.update_global_transforms();
        let mut system = particles::ParticleSystem::new();
        system.update(&mut world, 1.0 / 60.0, 1.0 / 60.0);
        let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
        let target = ctx.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("perf target"),
            size: wgpu::Extent3d {
                width: 640,
                height: 360,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        let mut times = Vec::new();
        let frames = 60;
        for frame in 0..frames + 10 {
            // The particles spin every frame, so nothing can be reused.
            system.update(&mut world, 1.0 / 60.0, 1.0 / 60.0);
            let start = std::time::Instant::now();
            let prepared = renderer.prepare(
                &ctx,
                &world,
                &settings,
                assets.as_ref(),
                camera,
                &[],
                &[],
                640,
                360,
            );
            let cpu = start.elapsed().as_secs_f64();
            let encoder = renderer.record(&ctx, prepared, &[], &view);
            ctx.queue.submit([encoder.finish()]);
            let _ = ctx.device.poll(wgpu::PollType::wait_indefinitely());
            if frame >= 10 {
                times.push(cpu);
            }
        }
        times.sort_by(f64::total_cmp);
        times[times.len() / 2] * 1000.0
    };
    let base = measure(0);
    for count in [2_000u32, 10_000, 50_000] {
        let ms = measure(count);
        eprintln!(
            "{count} mesh particles: {ms:.2} ms (empty {base:.2} ms) -> {:.3} ms per thousand",
            (ms - base) / f64::from(count) * 1000.0
        );
    }
}

/// CPU cost of choosing the camera's level of detail: extraction of a field of 4096 LOD
/// rocks with a camera that moves every frame, against the same field without `Lod`
/// components (whose draws are only kept); extraction only, the frames are rendered too.
/// Prints the cost per `Lod` entity. Run with
/// `cargo test --release -p ember-runtime --test lod_particles -- --ignored --nocapture lod_choice_cpu_cost`.
#[test]
#[ignore = "performance measurement"]
fn lod_choice_cpu_cost() {
    let Some(ctx) = gpu() else { return };
    let assets = assets();
    let settings = dark_settings();
    const SIDE: i32 = 64;
    let field = |with_lod: bool| {
        let (mut world, rock) = rock_world(assets.as_ref());
        let mr = MeshRenderer::clone(&world.get::<MeshRenderer>(rock).unwrap());
        let lod = Lod::clone(&world.get::<Lod>(rock).unwrap());
        world.despawn(rock).unwrap();
        for x in 0..SIDE {
            for z in 0..SIDE {
                let e = world.spawn_named("Rock");
                world
                    .insert(
                        e,
                        Transform {
                            translation: Vec3::new(x as f32 * 3.0, 0.0, -z as f32 * 3.0),
                            ..Transform::default()
                        },
                    )
                    .unwrap();
                world.insert(e, mr.clone()).unwrap();
                if with_lod {
                    world.insert(e, lod.clone()).unwrap();
                }
            }
        }
        world.update_global_transforms();
        world
    };
    let target = ctx.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("perf target"),
        size: wgpu::Extent3d {
            width: 320,
            height: 180,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let measure = |world: &World, moving: bool| {
        let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
        let mut times = Vec::new();
        for frame in 0..130 {
            let t = if moving { frame as f32 * 0.02 } else { 0.0 };
            let camera = CameraDesc::look_at(
                Vec3::new(90.0 + t, 6.0, 20.0 - t),
                Vec3::new(96.0, 0.0, -96.0),
                0.8,
                0.1,
                500.0,
            );
            let start = std::time::Instant::now();
            let extracted =
                renderer.extract_frame(&ctx, world, &settings, assets.as_ref(), camera, &[], &[]);
            let cpu = start.elapsed().as_secs_f64();
            let prepared = renderer.prepare_extracted(&ctx, &extracted, 320, 180);
            let encoder = renderer.record(&ctx, prepared, &[], &view);
            ctx.queue.submit([encoder.finish()]);
            let _ = ctx.device.poll(wgpu::PollType::wait_indefinitely());
            if frame >= 30 {
                times.push(cpu);
            }
        }
        times.sort_by(f64::total_cmp);
        times[times.len() / 2] * 1000.0
    };
    let count = f64::from(SIDE * SIDE);
    let plain = field(false);
    let lods = field(true);
    for moving in [false, true] {
        let base = measure(&plain, moving);
        let ms = measure(&lods, moving);
        eprintln!(
            "{} camera: {count} LOD rocks {ms:.3} ms, without Lod {base:.3} ms -> {:.3} µs per Lod entity",
            if moving { "moving" } else { "still" },
            (ms - base) / count * 1000.0
        );
    }
}
