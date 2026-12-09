//! The scene renderer keeps its draws between frames and extracts again only the entities
//! the world's change log lists (see `RetainedDraws` in `render.rs`). Every kind of edit
//! must still show: moved entities and parents, material edits, spawned, despawned,
//! deactivated, reactivated and hidden entities, and transforms whose world transforms
//! are only updated after a frame was drawn. Each frame is compared with a fresh
//! renderer's. GPU tests; they skip without an adapter.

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

    // Entities that start or stop being drawn change the list: all again. (Each edit is
    // followed by a transform update, as in a frame of the game loop.)
    let spawned = cube(&mut world, "Spawned", Vec3::new(2.5, 0.0, 0.0), Vec4::ONE);
    world.update_global_transforms();
    let (with_spawned, re) = frames.frame(&world, "spawned entity");
    assert_eq!(re, None);
    assert!(differs(&late, &with_spawned));
    world.despawn(spawned).unwrap();
    world.update_global_transforms();
    let (despawned, re) = frames.frame(&world, "despawned entity");
    assert_eq!(re, None);
    assert!(!differs(&late, &despawned));
    world.set_active(group, false).unwrap();
    world.update_global_transforms();
    let (inactive, _) = frames.frame(&world, "deactivated parent");
    assert!(differs(&despawned, &inactive));
    world.set_active(group, true).unwrap();
    world.update_global_transforms();
    let (active, _) = frames.frame(&world, "reactivated parent");
    assert!(!differs(&despawned, &active));
    world.get_mut::<MeshRenderer>(children[1]).unwrap().visible = false;
    world.update_global_transforms();
    let (hidden, _) = frames.frame(&world, "hidden entity");
    assert!(differs(&active, &hidden));
    world.get_mut::<MeshRenderer>(children[1]).unwrap().visible = true;
    world.update_global_transforms();
    frames.frame(&world, "shown again");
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
