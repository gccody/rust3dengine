//! The scene renderer keeps its draws between frames and extracts again only the entities
//! the world's change log lists (see `RetainedDraws` in `render.rs`). Every kind of edit
//! must still show: moved entities and parents, material edits, spawned, despawned,
//! deactivated, reactivated and hidden entities (spliced into the kept list: holes and
//! appended draws), levels of detail that change their number of draws, and transforms
//! whose world transforms are only updated after a frame was drawn. Each frame is compared
//! with a fresh renderer's. GPU tests; they skip without an adapter.

use std::sync::OnceLock;

use ember_runtime::core::assets::FsAssetSource;
use ember_runtime::core::glam::{Quat, Vec3, Vec4};
use ember_runtime::core::scene::SceneSettings;
use ember_runtime::core::{
    DirectionalLight, EntityId, Material, MeshRenderer, Primitive, Transform, World,
};
use ember_runtime::render::SceneRenderer;
use ember_runtime::renderer::{CameraDesc, GpuContext, wgpu};

const SIZE: u32 = 96;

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

fn settings() -> SceneSettings {
    let mut s = SceneSettings::default();
    let env = &mut s.environment;
    env.show_skybox = false;
    env.clear_color = Vec3::ZERO;
    env.bloom.enabled = false;
    env.ssao.enabled = false;
    env.auto_exposure.enabled = false;
    s
}

fn camera() -> CameraDesc {
    CameraDesc::look_at(Vec3::new(0.0, 6.0, 9.0), Vec3::ZERO, 0.9, 0.1, 100.0)
}

fn cube(world: &mut World, name: &str, at: Vec3, color: Vec4) -> EntityId {
    let id = world.spawn_named(name);
    world.insert(id, Transform::from_translation(at)).unwrap();
    let material = Material {
        base_color: color,
        ..Material::default()
    };
    world
        .insert(id, MeshRenderer::primitive(Primitive::Cube, material))
        .unwrap();
    id
}

/// Renders frames of one world through a renderer that keeps its draws, checking each
/// against a fresh renderer's.
struct Frames {
    ctx: GpuContext,
    renderer: SceneRenderer,
    assets: FsAssetSource,
    _dir: tempfile::TempDir,
}

impl Frames {
    fn new(ctx: GpuContext) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let assets = FsAssetSource::new(dir.path());
        let renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
        Self {
            ctx,
            renderer,
            assets,
            _dir: dir,
        }
    }

    fn shoot(
        renderer: &mut SceneRenderer,
        ctx: &GpuContext,
        assets: &FsAssetSource,
        world: &World,
    ) -> Vec<u8> {
        renderer
            .render_to_rgba(
                ctx,
                world,
                &settings(),
                assets,
                camera(),
                &[],
                &[],
                SIZE,
                SIZE,
            )
            .unwrap()
    }

    /// Draws `world`, checks it looks as a fresh renderer draws it, and returns the image
    /// and how many draws were extracted again (`None`: all).
    fn frame(&mut self, world: &World, what: &str) -> (Vec<u8>, Option<usize>) {
        let image = Self::shoot(&mut self.renderer, &self.ctx, &self.assets, world);
        let reextracted = self.renderer.reextracted_draws();
        let mut fresh = SceneRenderer::new(&self.ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
        let expected = Self::shoot(&mut fresh, &self.ctx, &self.assets, world);
        let difference = image
            .iter()
            .zip(&expected)
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap_or(0);
        assert!(
            difference <= 2,
            "{what}: differs from a fresh renderer by {difference}"
        );
        assert!(self.renderer.take_errors().is_empty());
        (image, reextracted)
    }
}

fn differs(a: &[u8], b: &[u8]) -> bool {
    a.iter().zip(b).any(|(x, y)| x.abs_diff(*y) > 40)
}

#[test]
fn kept_draws_follow_every_edit() {
    let Some(ctx) = gpu() else {
        return;
    };
    let mut world = World::new();
    let sun = world.spawn_named("Sun");
    world.insert(sun, DirectionalLight::default()).unwrap();
    world
        .insert(
            sun,
            Transform {
                rotation: Quat::from_rotation_x(-1.0),
                ..Transform::default()
            },
        )
        .unwrap();
    let group = world.spawn_named("Group");
    let mut children = Vec::new();
    for i in 0..3 {
        let c = cube(
            &mut world,
            "Child",
            Vec3::new(i as f32 * 1.5 - 1.5, 0.0, -2.0),
            Vec4::new(0.9, 0.9, 0.9, 1.0),
        );
        world.set_parent(c, Some(group)).unwrap();
        children.push(c);
    }
    let lone = cube(
        &mut world,
        "Lone",
        Vec3::new(0.0, 0.0, 2.0),
        Vec4::new(0.2, 0.8, 0.2, 1.0),
    );
    world.update_global_transforms();
    let mut frames = Frames::new(ctx);

    let (first, re) = frames.frame(&world, "first frame");
    assert_eq!(re, None, "the first frame extracts everything");
    let (idle, re) = frames.frame(&world, "idle frame");
    assert_eq!(re, Some(0), "an idle frame extracts nothing");
    assert!(!differs(&first, &idle));

    // A moved entity: only its draw.
    world.get_mut::<Transform>(lone).unwrap().translation = Vec3::new(2.5, 0.0, 2.0);
    world.update_global_transforms();
    let (moved, re) = frames.frame(&world, "moved entity");
    assert_eq!(re, Some(1));
    assert!(differs(&idle, &moved));

    // A moved parent: its children's draws (their world transforms follow it).
    world.get_mut::<Transform>(group).unwrap().translation = Vec3::new(0.0, 1.0, 0.0);
    world.update_global_transforms();
    let (lifted, re) = frames.frame(&world, "moved parent");
    assert_eq!(re, Some(3));
    assert!(differs(&moved, &lifted));

    // A material edit.
    world
        .get_mut::<MeshRenderer>(lone)
        .unwrap()
        .material
        .base_color = Vec4::new(0.9, 0.1, 0.1, 1.0);
    let (red, re) = frames.frame(&world, "material edit");
    assert_eq!(re, Some(1));
    assert!(differs(&lifted, &red));

    // An edit drawn before the world transforms are updated (the stale transform, as any
    // renderer draws it) shows once they are.
    world.get_mut::<Transform>(lone).unwrap().translation = Vec3::new(-2.5, 0.0, 2.0);
    frames.frame(&world, "edit before the transform update");
    world.update_global_transforms();
    let (late, re) = frames.frame(&world, "after the transform update");
    assert_eq!(re, Some(1), "the edit is read again once transforms follow");
    assert!(differs(&red, &late));

    // Entities that start or stop being drawn are spliced in and out: only their draws.
    // (Each edit is followed by a transform update, as in a frame of the game loop.)
    let spawned = cube(&mut world, "Spawned", Vec3::new(2.5, 0.0, 0.0), Vec4::ONE);
    world.update_global_transforms();
    let (with_spawned, re) = frames.frame(&world, "spawned entity");
    assert_eq!(re, Some(1));
    assert!(differs(&late, &with_spawned));
    world.despawn(spawned).unwrap();
    world.update_global_transforms();
    let (despawned, re) = frames.frame(&world, "despawned entity");
    assert_eq!(re, Some(1), "its draw becomes a hole");
    assert!(!differs(&late, &despawned));
    world.set_active(group, false).unwrap();
    world.update_global_transforms();
    let (inactive, re) = frames.frame(&world, "deactivated parent");
    assert_eq!(re, Some(3));
    assert!(differs(&despawned, &inactive));
    world.set_active(group, true).unwrap();
    world.update_global_transforms();
    let (active, re) = frames.frame(&world, "reactivated parent");
    assert_eq!(re, Some(3), "back into the holes");
    assert!(!differs(&despawned, &active));
    world.get_mut::<MeshRenderer>(children[1]).unwrap().visible = false;
    world.update_global_transforms();
    let (hidden, re) = frames.frame(&world, "hidden entity");
    assert_eq!(re, Some(1));
    assert!(differs(&active, &hidden));
    world.get_mut::<MeshRenderer>(children[1]).unwrap().visible = true;
    world.update_global_transforms();
    let (_, re) = frames.frame(&world, "shown again");
    assert_eq!(re, Some(1));
    let (_, re) = frames.frame(&world, "idle again");
    assert_eq!(re, Some(0));

    // Another world (a scene change) starts over.
    let mut other = World::new();
    cube(&mut other, "Other", Vec3::ZERO, Vec4::ONE);
    other.update_global_transforms();
    let (_, re) = frames.frame(&other, "another world");
    assert_eq!(re, None);
}

/// A crowd whose every entity moved (a moved root) is extracted in full, and when all of
/// its draws come from the draw cache they are copied on the thread pool (from 1024
/// draws): the frames still match a fresh renderer's, before and after a material edit
/// sends one entity through the resolving path.
#[test]
fn moved_crowds_copy_their_cached_draws() {
    let Some(ctx) = gpu() else {
        return;
    };
    let mut world = World::new();
    let sun = world.spawn_named("Sun");
    world.insert(sun, DirectionalLight::default()).unwrap();
    let group = world.spawn_named("Crowd");
    let mut cubes = Vec::new();
    for i in 0..40 {
        for j in 0..40 {
            let color = if (i + j) % 2 == 0 {
                Vec4::new(0.9, 0.9, 0.9, 1.0)
            } else {
                Vec4::new(0.1, 0.3, 0.9, 1.0)
            };
            let at = Vec3::new(i as f32 * 0.2 - 4.0, 0.0, j as f32 * 0.2 - 4.0);
            let c = cube(&mut world, "Cell", at, color);
            world.get_mut::<Transform>(c).unwrap().scale = Vec3::splat(0.15);
            world.set_parent(c, Some(group)).unwrap();
            cubes.push(c);
        }
    }
    world.update_global_transforms();
    let mut frames = Frames::new(ctx);
    let (first, re) = frames.frame(&world, "first frame");
    assert_eq!(re, None);
    let mut last = first;
    for (step, recolor) in [(1, false), (2, true), (3, false)] {
        world.get_mut::<Transform>(group).unwrap().rotation =
            Quat::from_rotation_y(0.3 * step as f32);
        if recolor {
            world
                .get_mut::<MeshRenderer>(cubes[777])
                .unwrap()
                .material
                .base_color = Vec4::new(0.9, 0.1, 0.1, 1.0);
        }
        world.update_global_transforms();
        let (image, re) = frames.frame(&world, &format!("turned crowd {step}"));
        assert_eq!(re, None, "every draw moved: a full extraction");
        assert!(differs(&last, &image), "step {step} shows");
        last = image;
    }
}

/// Edits of entities that are not drawn (an animated skeleton's bones) count against the
/// world's size, not the drawn entities': a few drawn props next to a rig of 100 bones
/// moving every frame still extract only what changed.
#[test]
fn bone_edits_keep_the_incremental_path() {
    let Some(ctx) = gpu() else {
        return;
    };
    let mut world = World::new();
    let sun = world.spawn_named("Sun");
    world.insert(sun, DirectionalLight::default()).unwrap();
    let mut props = Vec::new();
    for i in 0..20 {
        let at = Vec3::new((i % 5) as f32 - 2.0, 0.0, (i / 5) as f32 - 2.0);
        let c = cube(&mut world, "Prop", at, Vec4::new(0.8, 0.8, 0.8, 1.0));
        world.get_mut::<Transform>(c).unwrap().scale = Vec3::splat(0.5);
        props.push(c);
    }
    let rig = world.spawn_named("Rig");
    world.insert(rig, Transform::default()).unwrap();
    let mut bones = Vec::new();
    for _ in 0..100 {
        let bone = world.spawn_named("Bone");
        world.insert(bone, Transform::default()).unwrap();
        world.set_parent(bone, Some(rig)).unwrap();
        bones.push(bone);
    }
    world.update_global_transforms();
    let mut frames = Frames::new(ctx);
    frames.frame(&world, "first frame");
    for (step, &prop) in props.iter().enumerate().take(4).skip(1) {
        for &bone in &bones {
            world.get_mut::<Transform>(bone).unwrap().rotation =
                Quat::from_rotation_y(0.1 * step as f32);
        }
        world.get_mut::<Transform>(prop).unwrap().translation.y = 0.5;
        world.update_global_transforms();
        let (_, re) = frames.frame(&world, &format!("bones moved {step}"));
        assert_eq!(re, Some(1), "step {step}: only the moved prop");
    }
}

/// Entities spawned and despawned every frame reuse the holes their predecessors left, so
/// the kept list does not grow, and once holes make up more than a quarter of the list, a
/// full extraction packs it again.
#[test]
fn spliced_draws_reuse_holes_and_pack() {
    let Some(ctx) = gpu() else {
        return;
    };
    let mut world = World::new();
    let sun = world.spawn_named("Sun");
    world.insert(sun, DirectionalLight::default()).unwrap();
    world
        .insert(
            sun,
            Transform {
                rotation: Quat::from_rotation_x(-1.0),
                ..Transform::default()
            },
        )
        .unwrap();
    let mut cubes = Vec::new();
    for i in 0..12 {
        for j in 0..12 {
            let at = Vec3::new(i as f32 * 0.5 - 3.0, 0.0, j as f32 * 0.5 - 3.0);
            let color = Vec4::new(0.2 + 0.05 * i as f32, 0.5, 0.2 + 0.05 * j as f32, 1.0);
            let c = cube(&mut world, "Cell", at, color);
            world.get_mut::<Transform>(c).unwrap().scale = Vec3::splat(0.4);
            cubes.push(c);
        }
    }
    world.update_global_transforms();
    let mut frames = Frames::new(ctx);
    let (_, re) = frames.frame(&world, "first frame");
    assert_eq!(re, None);
    let (slots, holes) = frames.renderer.retained_draw_slots().unwrap();
    assert_eq!((slots, holes), (144, 0));

    // Projectiles: one spawned and one despawned every frame.
    let mut shots = Vec::new();
    for step in 0..8 {
        let at = Vec3::new(step as f32 * 0.7 - 2.5, 1.5, 0.0);
        let color = Vec4::new(0.9, 0.2 + 0.1 * step as f32, 0.1, 1.0);
        // Small enough not to overlap (coplanar faces would z-fight by draw order).
        let shot = cube(&mut world, "Shot", at, color);
        world.get_mut::<Transform>(shot).unwrap().scale = Vec3::splat(0.4);
        shots.push(shot);
        if shots.len() > 2 {
            world.despawn(shots.remove(0)).unwrap();
        }
        world.update_global_transforms();
        let (_, re) = frames.frame(&world, &format!("projectiles {step}"));
        // From the third, the new shot's draw takes the place of the despawned one's.
        assert_eq!(re, Some(1), "step {step}");
    }
    let (slots, holes) = frames.renderer.retained_draw_slots().unwrap();
    assert_eq!((slots, holes), (146, 0), "holes are reused");

    // A busy frame: spawns, despawns, a hidden and a deactivated entity at once.
    for k in 0..3 {
        let late = cube(
            &mut world,
            "Late",
            Vec3::new(k as f32 - 1.0, 0.8, 2.5),
            Vec4::new(0.1, 0.1, 0.9, 1.0),
        );
        world.get_mut::<Transform>(late).unwrap().scale = Vec3::splat(0.6);
    }
    world.despawn(cubes[10]).unwrap();
    world.despawn(cubes[20]).unwrap();
    world.get_mut::<MeshRenderer>(cubes[30]).unwrap().visible = false;
    world.set_active(cubes[40], false).unwrap();
    world.update_global_transforms();
    let (_, re) = frames.frame(&world, "busy frame");
    assert_eq!(re, Some(4), "four holes, three filled again");
    assert_eq!(frames.renderer.retained_draw_slots(), Some((146, 1)));

    // Despawning most of the cubes fragments the list: a full extraction packs it.
    for &c in &cubes[50..140] {
        world.despawn(c).unwrap();
    }
    world.update_global_transforms();
    let (_, re) = frames.frame(&world, "many despawned");
    assert_eq!(re, None, "packed by a full extraction");
    let (slots, holes) = frames.renderer.retained_draw_slots().unwrap();
    assert_eq!(holes, 0);
    assert_eq!(slots, 144 - 90 - 4 + 2 + 3);
    let (_, re) = frames.frame(&world, "idle after packing");
    assert_eq!(re, Some(0));
}

/// A level of detail whose number of draws changes (culled: none) is spliced like an
/// entity that starts or stops being drawn.
#[test]
fn levels_of_detail_change_their_number_of_draws_in_place() {
    use ember_runtime::core::Lod;
    use ember_runtime::render::{instantiate_model, load_model_nodes};
    use ember_runtime::renderer::samples;
    let Some(ctx) = gpu() else {
        return;
    };
    let mut frames = Frames::new(ctx);
    std::fs::write(
        frames._dir.path().join("rock.glb"),
        samples::lod_rock_glb().unwrap(),
    )
    .unwrap();
    let mut world = World::new();
    let sun = world.spawn_named("Sun");
    world.insert(sun, DirectionalLight::default()).unwrap();
    let layout = load_model_nodes(&frames.assets, "rock.glb").unwrap();
    instantiate_model(&mut world, &layout, "rock.glb", "Rock");
    world.update_global_transforms();
    let rock = world
        .entities()
        .into_iter()
        .find(|&id| world.get::<Lod>(id).is_some())
        .unwrap();
    for i in 0..4 {
        cube(
            &mut world,
            "Cell",
            Vec3::new(i as f32 - 1.5, 0.0, -1.5),
            Vec4::new(0.8, 0.8, 0.8, 1.0),
        );
    }
    world.update_global_transforms();
    frames.frame(&world, "rock and cubes");
    // Culled (no draw), then shown again.
    world.get_mut::<Lod>(rock).unwrap().cull_distance = 1.0;
    let (_, re) = frames.frame(&world, "culled level of detail");
    assert!(re.is_some(), "spliced, not extracted in full");
    world.get_mut::<Lod>(rock).unwrap().cull_distance = 0.0;
    let (_, re) = frames.frame(&world, "level of detail shown again");
    assert!(re.is_some());
    // Another level: the same number of draws, rewritten in place.
    world.get_mut::<Lod>(rock).unwrap().force_level = Some(2);
    let (_, re) = frames.frame(&world, "forced level");
    assert!(re.is_some());
    let (_, holes) = frames.renderer.retained_draw_slots().unwrap();
    assert_eq!(holes, 0, "the level took its hole back");
}

/// CPU cost (extraction and preparation) of frames that start or stop drawing one entity
/// in a level of 20,000 boxes (the physics_tests broadphase grid), against an idle frame.
/// Run with `cargo test --release -p ember-runtime --test render_reuse -- --ignored
/// --nocapture layout_change_cost`.
#[test]
#[ignore = "performance measurement"]
#[allow(clippy::print_stdout)]
fn layout_change_cost() {
    let Some(ctx) = gpu() else {
        return;
    };
    let mut world = World::new();
    let sun = world.spawn_named("Sun");
    world.insert(sun, DirectionalLight::default()).unwrap();
    world
        .insert(
            sun,
            Transform {
                rotation: Quat::from_rotation_x(-1.0),
                ..Transform::default()
            },
        )
        .unwrap();
    let mut boxes = Vec::new();
    for x in 0..20 {
        for y in 0..20 {
            for z in 0..50 {
                let at = Vec3::new(x as f32 - 10.0, y as f32, -(z as f32));
                let c = cube(&mut world, "Box", at, Vec4::new(0.8, 0.8, 0.8, 1.0));
                world.get_mut::<Transform>(c).unwrap().scale = Vec3::splat(0.8);
                boxes.push(c);
            }
        }
    }
    world.update_global_transforms();
    let dir = tempfile::tempdir().unwrap();
    let assets = FsAssetSource::new(dir.path());
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let (width, height) = (1280, 720);
    let target = ctx.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("perf target"),
        size: wgpu::Extent3d {
            width,
            height,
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
    let camera = CameraDesc::look_at(
        Vec3::new(0.0, 30.0, 40.0),
        Vec3::new(0.0, 0.0, -25.0),
        0.9,
        0.1,
        300.0,
    );
    let settings = settings();
    // The CPU time of one frame's extraction, of its extraction and preparation, and of
    // the renderer's culling (`prepare: collect draws`) and shadow caster phases, waited for
    // on the GPU.
    let mut frame = |world: &World| {
        let start = std::time::Instant::now();
        let extracted = renderer.extract_frame(&ctx, world, &settings, &assets, camera, &[], &[]);
        let extract = start.elapsed().as_secs_f64() * 1e3;
        let prepared = renderer.prepare_extracted(&ctx, &extracted, width, height);
        let total = start.elapsed().as_secs_f64() * 1e3;
        let encoder = renderer.record(&ctx, prepared, &[], &view);
        ctx.queue.submit([encoder.finish()]);
        renderer.submitted(std::time::Instant::now(), std::time::Duration::ZERO);
        ctx.device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        let phase = |name: &str| {
            renderer
                .frame_stats()
                .cpu
                .iter()
                .find(|t| t.name == name)
                .map_or(0.0, |t| t.duration.as_secs_f64() * 1e3)
        };
        [
            extract,
            total,
            phase("prepare: collect draws"),
            phase("prepare: shadow batches"),
        ]
    };
    let median = |v: &[[f64; 4]], part: usize| {
        let mut v: Vec<f64> = v.iter().map(|t| t[part]).collect();
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    for _ in 0..10 {
        frame(&world);
    }
    const NAMES: [&str; 7] = [
        "idle",
        "spawn one",
        "despawn one",
        "hide one",
        "show one",
        "deactivate one",
        "reactivate one",
    ];
    let rounds = 40;
    let mut times: [Vec<[f64; 4]>; 7] = Default::default();
    for round in 0..rounds {
        times[0].push(frame(&world));
        let extra = cube(&mut world, "Extra", Vec3::new(0.0, 25.0, 0.0), Vec4::ONE);
        world.update_global_transforms();
        times[1].push(frame(&world));
        world.despawn(extra).unwrap();
        world.update_global_transforms();
        times[2].push(frame(&world));
        let target = boxes[(round * 97) % boxes.len()];
        world.get_mut::<MeshRenderer>(target).unwrap().visible = false;
        times[3].push(frame(&world));
        world.get_mut::<MeshRenderer>(target).unwrap().visible = true;
        times[4].push(frame(&world));
        world.set_active(target, false).unwrap();
        world.update_global_transforms();
        times[5].push(frame(&world));
        world.set_active(target, true).unwrap();
        world.update_global_transforms();
        times[6].push(frame(&world));
    }
    println!("20,000 boxes, median CPU ms per frame over {rounds} rounds:");
    for (name, times) in NAMES.iter().zip(times) {
        println!(
            "  {name}: {:.3} (extract {:.3}, cull {:.3}, shadow casters {:.3})",
            median(&times, 1),
            median(&times, 0),
            median(&times, 2),
            median(&times, 3)
        );
    }
}
