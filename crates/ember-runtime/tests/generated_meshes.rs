//! Meshes scripts build at run time (`entity.set_mesh_data`): the mesh
//! reaches the entity's renderer, a mesh collider built from it follows each
//! new version, bad arrays are script errors, and the scene renderer draws
//! the versions with their vertex colours and frees the GPU meshes of
//! replaced ones instead of piling them up. The GPU test skips without an
//! adapter.

use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::generated_mesh::GeneratedMesh;
use ember_runtime::core::glam::{Quat, Vec2, Vec3, Vec4};
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{
    DirectionalLight, Material, MeshCollider, MeshColliderShape, MeshRenderer, MeshSource, Script,
    Transform, World,
};
use ember_runtime::render::SceneRenderer;
use ember_runtime::renderer::{CameraDesc, GpuContext, wgpu};
use ember_runtime::{LogLevel, Simulation};

fn assets(files: &[(&str, &str)]) -> Arc<dyn AssetSource> {
    let mut w = PakWriter::new();
    for (p, text) in files {
        w.add(p, text.as_bytes().to_vec()).unwrap();
    }
    Arc::new(PakAssetSource::from_bytes(w.to_bytes()).unwrap())
}

/// A simulation of one entity running `script`.
fn sim(script: &str) -> Simulation {
    let mut w = World::new();
    let e = w.spawn_named("Builder");
    w.insert(e, Transform::default()).unwrap();
    w.insert(e, Script::new("scripts/main.spk")).unwrap();
    let scene = SceneFile::from_world(&w, "Test", SceneSettings::default());
    let mut sim = Simulation::new(
        &scene,
        assets(&[("scripts/main.spk", script)]),
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    sim.start();
    sim
}

fn errors(sim: &Simulation) -> Vec<String> {
    sim.state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Error)
        .map(|e| e.message.clone())
        .collect()
}

const BUILDER: &str = r#"
export var first_hit: float = -1.0
export var second_hit: float = -1.0
var frames = 0

fn quad(y: float) {
    let p = [vec3(-1, y, -1), vec3(-1, y, 1), vec3(1, y, 1), vec3(1, y, -1)]
    let n: [vec3] = []
    let red = vec3(1, 0, 0)
    self.set_mesh_data(p, n, [vec2(0, 0), vec2(0, 1), vec2(1, 1), vec2(1, 0)], [red, red, red, red], [0, 1, 2, 0, 2, 3])
}

fn on_start() {
    quad(1.0)
    self.add_mesh_collider("trimesh")
}

fn on_update(dt: float) {
    frames += 1
    if frames == 3 {
        if physics.raycast(vec3(0, 10, 0), vec3(0, -1, 0), 20.0) { first_hit = physics.hit_point().y }
        quad(2.0)
    }
    if frames == 6 {
        if physics.raycast(vec3(0, 10, 0), vec3(0, -1, 0), 20.0) { second_hit = physics.hit_point().y }
    }
}
"#;

#[test]
fn script_mesh_is_drawn_and_its_collider_follows_new_versions() {
    let mut sim = sim(BUILDER);
    sim.step_frames(8, 1.0 / 60.0);
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
    let id = sim.state.world.find_by_name("Builder").unwrap();
    let get = |name: &str| {
        sim.state
            .script_export(id, name)
            .unwrap()
            .as_float()
            .unwrap()
    };
    assert!(
        (get("first_hit") - 1.0).abs() < 1e-3,
        "{}",
        get("first_hit")
    );
    assert!(
        (get("second_hit") - 2.0).abs() < 1e-3,
        "the collider follows the new mesh: {}",
        get("second_hit")
    );
    let mr = sim.state.world.get::<MeshRenderer>(id).unwrap();
    let MeshSource::Generated(mesh) = &mr.mesh else {
        panic!("not a generated mesh: {:?}", mr.mesh);
    };
    assert_eq!(mesh.triangle_count(), 2);
    assert_eq!(mesh.colors[0], Vec4::new(1.0, 0.0, 0.0, 1.0));
    let collider = sim.state.world.get::<MeshCollider>(id).unwrap();
    assert!(
        matches!(&collider.shape, MeshColliderShape::TriMesh { mesh: m } if *m == mr.mesh),
        "the collider uses the current version"
    );
}

#[test]
fn bad_mesh_data_is_a_script_error() {
    let cases = [
        (
            "self.set_mesh_data(p, n, uv, c, [0, 1, 7])",
            "set_mesh_data: index 2 is 7, but the mesh has 3 vertices",
        ),
        (
            "self.set_mesh_data(p, n, uv, c, [0, 1])",
            "not a multiple of 3",
        ),
        (
            "self.set_mesh_data(p, [vec3(0, 1, 0)], uv, c, [0, 1, 2])",
            "normals has 1 entries",
        ),
        (
            "self.set_mesh_data(p, n, uv, c, [0, -1, 2])",
            "index 1 is not a non-negative int",
        ),
        (
            "self.set_mesh_data([vec3(0, 0, 0), vec3(1, 0, 0), vec3(0, 0, 1.0 / zero)], n, uv, c, [0, 1, 2])",
            "positions must be finite",
        ),
        (
            "self.set_mesh_data(p, n, [vec2(0, 0), vec2(1.0 / zero, 0), vec2(0, 1)], c, [0, 1, 2])",
            "uvs 1 is not a finite vec2",
        ),
    ];
    for (call, expected) in cases {
        let script = format!(
            "var zero = 0.0\nfn on_start() {{\n    let p = [vec3(0, 0, 0), vec3(1, 0, 0), vec3(0, 0, 1)]\n    let n: [vec3] = []\n    let uv: [vec2] = []\n    let c: [vec3] = []\n    {call}\n}}\n"
        );
        let mut sim = sim(&script);
        sim.step_frames(2, 1.0 / 60.0);
        let errors = errors(&sim);
        assert!(
            errors.iter().any(|e| e.contains(expected)),
            "{call}: expected an error containing {expected:?}, got {errors:?}"
        );
        let id = sim.state.world.find_by_name("Builder").unwrap();
        assert!(
            !sim.state.world.has::<MeshRenderer>(id),
            "{call}: nothing was set"
        );
    }
}

fn quad(y: f32, color: Vec4) -> MeshSource {
    MeshSource::Generated(Arc::new(
        GeneratedMesh::new(
            vec![
                Vec3::new(-2.0, y, -2.0),
                Vec3::new(-2.0, y, 2.0),
                Vec3::new(2.0, y, 2.0),
                Vec3::new(2.0, y, -2.0),
            ],
            Vec::new(),
            vec![Vec2::ZERO; 4],
            vec![color; 4],
            vec![0, 1, 2, 0, 2, 3],
        )
        .unwrap(),
    ))
}

#[test]
fn renderer_draws_vertex_colours_and_frees_replaced_versions() {
    let ctx = match GpuContext::new_headless() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("skipping GPU test: {e}");
            return;
        }
    };
    let dir = tempfile::tempdir().unwrap();
    let files = FsAssetSource::new(dir.path());
    let mut settings = SceneSettings::default();
    let env = &mut settings.environment;
    env.show_skybox = false;
    env.clear_color = Vec3::ZERO;
    env.bloom.enabled = false;
    env.ssao.enabled = false;
    env.auto_exposure.enabled = false;
    let mut world = World::new();
    let e = world.spawn_named("Chunk");
    world.insert(e, Transform::default()).unwrap();
    let sun = world.spawn_named("Sun");
    world.insert(sun, DirectionalLight::default()).unwrap();
    world
        .insert(
            sun,
            Transform {
                rotation: Quat::from_rotation_x(-1.2),
                ..Transform::default()
            },
        )
        .unwrap();
    let material = Material {
        base_color: Vec4::ONE,
        ..Material::default()
    };
    world
        .insert(
            e,
            MeshRenderer {
                mesh: quad(0.0, Vec4::new(1.0, 0.0, 0.0, 1.0)),
                material,
                ..MeshRenderer::default()
            },
        )
        .unwrap();
    world.update_global_transforms();
    let camera = CameraDesc::look_at(Vec3::new(0.0, 6.0, 0.01), Vec3::ZERO, 0.9, 0.1, 100.0);
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    const SIZE: u32 = 32;
    let shoot = |renderer: &mut SceneRenderer, world: &World| {
        renderer
            .render_to_rgba(&ctx, world, &settings, &files, camera, &[], &[], SIZE, SIZE)
            .unwrap()
    };
    let centre = |img: &[u8]| {
        let i = ((SIZE / 2 * SIZE + SIZE / 2) * 4) as usize;
        [img[i], img[i + 1], img[i + 2]]
    };
    // Which channel clearly leads at the centre pixel (0 red, 1 green, 2
    // blue; tone mapping pulls bright colours towards white).
    let dominant = |img: &[u8]| {
        let c = centre(img);
        let k = (0..3).max_by_key(|&k| c[k]).unwrap();
        assert!(
            c[k] > 60 && (0..3).all(|j| j == k || u16::from(c[j]) + 40 < u16::from(c[k])),
            "no clear colour: {c:?}"
        );
        k
    };
    let red = shoot(&mut renderer, &world);
    assert_eq!(dominant(&red), 0, "red vertex colours");
    shoot(&mut renderer, &world);
    let invalidations = renderer.draw_cache_invalidations();

    // Replace the mesh again and again (a chunk remeshed on every block placed).
    for i in 0..10 {
        let color = if i % 2 == 0 {
            Vec4::new(0.0, 1.0, 0.0, 1.0)
        } else {
            Vec4::new(0.0, 0.0, 1.0, 1.0)
        };
        world.get_mut::<MeshRenderer>(e).unwrap().mesh = quad(0.0, color);
        let img = shoot(&mut renderer, &world);
        assert_eq!(dominant(&img), if i % 2 == 0 { 1 } else { 2 }, "frame {i}");
        assert!(
            renderer.generated_gpu_meshes() <= 2,
            "frame {i}: replaced versions are freed, {} kept",
            renderer.generated_gpu_meshes()
        );
    }
    // Freeing the replaced versions left the other cached draws valid (it
    // used to make the next frame resolve every entity again).
    assert_eq!(renderer.draw_cache_invalidations(), invalidations);
    // A fresh renderer draws the same picture as the one that kept its draws.
    let kept = shoot(&mut renderer, &world);
    let mut fresh = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    assert_eq!(centre(&kept), centre(&shoot(&mut fresh, &world)));
    // (Its cache holds the version too.)
    drop(fresh);
    // Despawned: its GPU mesh goes too.
    world.despawn(e).unwrap();
    shoot(&mut renderer, &world);
    shoot(&mut renderer, &world);
    assert_eq!(renderer.generated_gpu_meshes(), 0);
    assert!(renderer.take_errors().is_empty());
}

/// A generated mesh that stays on screen is uploaded once. Frames that keep
/// the last frame's draws never ask the generated-mesh cache for it, and the
/// cache used to take that for "unused": every few hundred frames it freed
/// every chunk of a block world, and the next frame uploaded them all again
/// (an 80 ms hitch with a few hundred chunks). Hidden meshes are still freed.
#[test]
fn meshes_on_screen_are_uploaded_once_and_hidden_ones_freed() {
    let ctx = match GpuContext::new_headless() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("skipping GPU test: {e}");
            return;
        }
    };
    let dir = tempfile::tempdir().unwrap();
    let files = FsAssetSource::new(dir.path());
    let mut settings = SceneSettings::default();
    let env = &mut settings.environment;
    env.show_skybox = false;
    env.bloom.enabled = false;
    env.ssao.enabled = false;
    env.auto_exposure.enabled = false;
    let mut world = World::new();
    let e = world.spawn_named("Chunk");
    world.insert(e, Transform::default()).unwrap();
    world
        .insert(
            e,
            MeshRenderer {
                mesh: quad(0.0, Vec4::ONE),
                ..MeshRenderer::default()
            },
        )
        .unwrap();
    world.update_global_transforms();
    let camera = CameraDesc::look_at(Vec3::new(0.0, 6.0, 0.01), Vec3::ZERO, 0.9, 0.1, 100.0);
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let shoot = |renderer: &mut SceneRenderer, world: &World, frames: usize| {
        for _ in 0..frames {
            renderer
                .render_to_rgba(&ctx, world, &settings, &files, camera, &[], &[], 4, 4)
                .unwrap();
        }
    };
    // Well past the cache's "unused for a while" (600 frames, checked every 256).
    shoot(&mut renderer, &world, 1000);
    assert_eq!(renderer.generated_uploads(), 1, "uploaded once");
    assert_eq!(renderer.generated_gpu_meshes(), 1);
    // Hidden, the entity still holds the mesh, but it is not drawn: freed.
    world.get_mut::<MeshRenderer>(e).unwrap().visible = false;
    shoot(&mut renderer, &world, 1000);
    assert_eq!(
        renderer.generated_gpu_meshes(),
        0,
        "hidden meshes are freed"
    );
    // Shown again: uploaded again.
    world.get_mut::<MeshRenderer>(e).unwrap().visible = true;
    shoot(&mut renderer, &world, 1);
    assert_eq!(renderer.generated_uploads(), 2);
    assert!(renderer.take_errors().is_empty());
}

/// A script cross-fades two meshes (an old level of detail and its
/// replacement) with `fade`: at `t` and `-t` they split the pixels between
/// them, every pixel drawn by exactly one, and a change of the fade reaches
/// the renderer's kept draws on the next frame.
#[test]
fn complementary_fades_split_the_pixels_between_two_meshes() {
    let ctx = match GpuContext::new_headless() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("skipping GPU test: {e}");
            return;
        }
    };
    let dir = tempfile::tempdir().unwrap();
    let files = FsAssetSource::new(dir.path());
    let mut settings = SceneSettings::default();
    let env = &mut settings.environment;
    env.show_skybox = false;
    env.clear_color = Vec3::ZERO;
    env.bloom.enabled = false;
    env.ssao.enabled = false;
    env.auto_exposure.enabled = false;
    let mut world = World::new();
    let sun = world.spawn_named("Sun");
    world.insert(sun, DirectionalLight::default()).unwrap();
    world
        .insert(
            sun,
            Transform {
                rotation: Quat::from_rotation_x(-1.2),
                ..Transform::default()
            },
        )
        .unwrap();
    let material = Material {
        base_color: Vec4::ONE,
        ..Material::default()
    };
    // The new mesh above the old one: unfaded, it would hide it.
    let mut layer = |name: &str, y: f32, color: Vec4| {
        let e = world.spawn_named(name);
        world.insert(e, Transform::default()).unwrap();
        world
            .insert(
                e,
                MeshRenderer {
                    mesh: quad(y, color),
                    material: material.clone(),
                    ..MeshRenderer::default()
                },
            )
            .unwrap();
        e
    };
    let new = layer("New", 0.0, Vec4::new(1.0, 0.0, 0.0, 1.0));
    let old = layer("Old", -0.5, Vec4::new(0.0, 1.0, 0.0, 1.0));
    world.update_global_transforms();
    let camera = CameraDesc::look_at(Vec3::new(0.0, 6.0, 0.01), Vec3::ZERO, 0.5, 0.1, 100.0);
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    const SIZE: u32 = 32;
    // (red, green, black) pixels: the quads fill the whole view, so black
    // ones are holes (anti-aliasing blends neighbouring dither cells into
    // pixels that are neither red nor green, which is fine).
    let mut shoot = |world: &World| {
        let img = renderer
            .render_to_rgba(&ctx, world, &settings, &files, camera, &[], &[], SIZE, SIZE)
            .unwrap();
        let (mut red, mut green, mut black) = (0, 0, 0);
        for px in img.as_chunks::<4>().0 {
            if px[0] > 40 && px[0] > px[1] + 30 {
                red += 1;
            } else if px[1] > 40 && px[1] > px[0] + 30 {
                green += 1;
            } else if u16::from(px[0]) + u16::from(px[1]) < 40 {
                black += 1;
            }
        }
        (red, green, black)
    };
    let all = (SIZE * SIZE) as i32;
    assert_eq!(
        shoot(&world),
        (all, 0, 0),
        "unfaded, the new mesh hides the old"
    );
    let set = |world: &World, t: f32| {
        world.get_mut::<MeshRenderer>(new).unwrap().fade = t;
        world.get_mut::<MeshRenderer>(old).unwrap().fade = -t;
    };
    set(&world, 0.25);
    let (red, green, black) = shoot(&world);
    assert_eq!(black, 0, "every pixel is drawn");
    assert!(
        red > all / 8 && green > all / 2 && red < green,
        "a quarter in: {red} red, {green} green"
    );
    set(&world, 0.75);
    let (red, green, black) = shoot(&world);
    assert_eq!(black, 0);
    assert!(
        red > green && green > all / 8,
        "three quarters in: {red} red, {green} green"
    );
    // Done: the old mesh goes, the new one is whole again.
    world.get_mut::<MeshRenderer>(old).unwrap().visible = false;
    world.get_mut::<MeshRenderer>(new).unwrap().fade = 0.0;
    assert_eq!(shoot(&world), (all, 0, 0));
    assert!(renderer.take_errors().is_empty());
}
