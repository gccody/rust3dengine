//! Frames that say which draws are unchanged ([`DrawChanges`]) reuse what the renderer
//! derived from the others (packed draw data, bounds, sort keys, the uploaded draw buffer)
//! and, for a still view, the culled lists and batches. Each must render exactly like the
//! same draws prepared from scratch: after moved and recoloured draws, appended ones,
//! draws removed in place (holes of `MeshHandle::NONE`) and draws filling those holes, a
//! still or a moving camera, a skipped revision, and a destroyed mesh whose slot a new one
//! took. A still view over a few changed draws patches its culled lists, batches and
//! cascade caster lists (culling only the changed draws): opaque, masked, blended and
//! outlined draws leaving, entering and moving between batches must render the same. The
//! shadow casters are patched whatever the view (the cascades' and the local lights'
//! shadow tiles' lists too), so a moving camera over changing casters must as well.

mod common;

use common::*;
use ember_renderer::glam::{Mat4, Vec2, Vec3, Vec4};
use ember_renderer::{
    AlphaMode, CameraDesc, DirectionalLightDesc, DrawChanges, DrawItem, FrameDesc, MaterialParams,
    MeshData, MeshHandle, PointLightDesc, RenderSettings, Renderer, SpotLightDesc, StylizedShading,
};

fn max_channel_difference(a: &Image, b: &Image) -> u8 {
    a.pixels
        .iter()
        .zip(&b.pixels)
        .map(|(x, y)| x.abs_diff(*y))
        .max()
        .unwrap_or(0)
}

fn settings() -> RenderSettings {
    let mut s = plain_settings();
    // Shadow casters go through the reused lists too.
    s.shadows.enabled = true;
    s
}

fn frame<'a>(
    camera: CameraDesc,
    settings: &'a RenderSettings,
    draws: &'a [DrawItem],
    draw_changes: Option<DrawChanges<'a>>,
) -> FrameDesc<'a> {
    FrameDesc {
        sun: Some(DirectionalLightDesc {
            direction: Vec3::new(-0.4, -1.0, -0.3),
            color: Vec3::ONE,
            intensity: 3.0,
            cast_shadows: true,
            ..Default::default()
        }),
        draws,
        draw_changes,
        ..FrameDesc::new(camera, settings)
    }
}

/// Renders `draws` through `hinted` with `changes` and through `reference` from scratch,
/// and checks both agree.
fn same_as_fresh(
    hinted: &mut Renderer,
    reference: &mut Renderer,
    ctx: &ember_renderer::GpuContext,
    camera: CameraDesc,
    draws: &[DrawItem],
    changes: DrawChanges<'_>,
    what: &str,
) -> Image {
    let settings = settings();
    let image = render(
        hinted,
        ctx,
        &frame(camera, &settings, draws, Some(changes)),
        96,
        96,
    );
    let fresh = render(
        reference,
        ctx,
        &frame(camera, &settings, draws, None),
        96,
        96,
    );
    let difference = max_channel_difference(&image, &fresh);
    assert!(
        difference <= 2,
        "{what}: differs from a fresh frame by {difference}"
    );
    image
}

#[test]
fn reused_draws_render_like_fresh_ones() {
    let Some((ctx, mut hinted)) = setup() else {
        return;
    };
    let mut reference = Renderer::new(&ctx, FORMAT).expect("renderer creation");
    let cube = hinted.create_mesh(&ctx, &MeshData::cube(0.8));
    let floor = hinted.create_mesh(&ctx, &MeshData::plane(Vec2::splat(12.0), 0));
    let reference_cube = reference.create_mesh(&ctx, &MeshData::cube(0.8));
    let reference_floor = reference.create_mesh(&ctx, &MeshData::plane(Vec2::splat(12.0), 0));
    // Both renderers hand out the same handles for the same creation order.
    assert_eq!((cube, floor), (reference_cube, reference_floor));
    let mut draws = vec![draw(
        floor,
        gray(0.5, 0.8),
        Mat4::from_translation(Vec3::new(0.0, -0.4, 0.0)),
        true,
    )];
    for i in 0..16 {
        let (x, z) = ((i % 4) as f32 - 1.5, (i / 4) as f32 - 1.5);
        draws.push(draw(
            cube,
            gray(0.8, 0.5),
            Mat4::from_translation(Vec3::new(x * 1.2, 0.0, z * 1.2)),
            true,
        ));
    }
    let still = CameraDesc::look_at(Vec3::new(1.0, 5.0, 7.0), Vec3::ZERO, 0.9, 0.1, 100.0);
    let changes = |revision, base, kept, changed| DrawChanges {
        revision,
        base,
        kept,
        changed,
    };
    let first = same_as_fresh(
        &mut hinted,
        &mut reference,
        &ctx,
        still,
        &draws,
        changes(1, None, 0, &[]),
        "first frame",
    );
    assert!(first.total_luma() > 0.0, "something is drawn");

    // One cube moves, another turns red: only they are prepared again.
    draws[3].transform = Mat4::from_translation(Vec3::new(0.0, 1.5, 0.0));
    draws[7].material = MaterialParams::color(Vec4::new(0.9, 0.1, 0.1, 1.0), 0.0, 0.5);
    let n = draws.len() as u32;
    let edited = same_as_fresh(
        &mut hinted,
        &mut reference,
        &ctx,
        still,
        &draws,
        changes(2, Some(1), n, &[3, 7]),
        "moved and recoloured draws",
    );
    assert!(
        max_channel_difference(&first, &edited) > 50,
        "the edits show"
    );

    // Nothing changed and the camera is still: last frame's lists stand.
    same_as_fresh(
        &mut hinted,
        &mut reference,
        &ctx,
        still,
        &draws,
        changes(3, Some(2), n, &[]),
        "idle frame",
    );
    // The same list prepared again (another target).
    same_as_fresh(
        &mut hinted,
        &mut reference,
        &ctx,
        still,
        &draws,
        changes(3, Some(2), n, &[]),
        "same revision again",
    );
    // Nothing changed, the camera moved: culled again.
    let moved = CameraDesc::look_at(Vec3::new(-4.0, 3.0, 5.0), Vec3::ZERO, 0.9, 0.1, 100.0);
    same_as_fresh(
        &mut hinted,
        &mut reference,
        &ctx,
        moved,
        &draws,
        changes(4, Some(3), n, &[]),
        "moving camera",
    );
    // New draws at the end (the base list's are kept).
    draws.push(draw(
        cube,
        MaterialParams::color(Vec4::new(0.1, 0.2, 0.9, 1.0), 0.0, 0.5),
        Mat4::from_translation(Vec3::new(2.5, 0.5, 2.5)),
        true,
    ));
    same_as_fresh(
        &mut hinted,
        &mut reference,
        &ctx,
        moved,
        &draws,
        changes(5, Some(4), n, &[]),
        "appended draw",
    );
    // The last draw goes again, nothing else changes, the camera stays: the view's lists
    // must not keep it.
    let appended = draws.pop().unwrap();
    same_as_fresh(
        &mut hinted,
        &mut reference,
        &ctx,
        moved,
        &draws,
        changes(6, Some(5), n, &[]),
        "removed draw",
    );
    // A draw removed in place (a hole of `MeshHandle::NONE`, as a host splicing its list
    // leaves), the camera still: it disappears from the view's lists and the shadows.
    let removed = draws[5];
    let before_hole = render(
        &mut reference,
        &ctx,
        &frame(moved, &settings(), &draws, None),
        96,
        96,
    );
    draws[5] = DrawItem {
        mesh: MeshHandle::NONE,
        ..removed
    };
    let holed = same_as_fresh(
        &mut hinted,
        &mut reference,
        &ctx,
        moved,
        &draws,
        changes(7, Some(6), n, &[5]),
        "hole",
    );
    assert!(
        max_channel_difference(&before_hole, &holed) > 50,
        "the removed draw is gone"
    );
    // Another draw takes the hole's place, and one more is appended.
    draws[5] = DrawItem {
        material: MaterialParams::color(Vec4::new(0.1, 0.9, 0.2, 1.0), 0.0, 0.5),
        transform: Mat4::from_translation(Vec3::new(-2.5, 1.5, -2.5)),
        ..removed
    };
    draws.push(appended);
    let filled = same_as_fresh(
        &mut hinted,
        &mut reference,
        &ctx,
        moved,
        &draws,
        changes(8, Some(7), n, &[5]),
        "filled hole",
    );
    assert!(
        max_channel_difference(&holed, &filled) > 50,
        "the draws in the hole and at the end show"
    );
    // A base the renderer did not prepare last: everything is prepared again.
    draws[5].transform = Mat4::from_translation(Vec3::new(-2.5, 1.0, 0.0));
    let n = draws.len() as u32;
    same_as_fresh(
        &mut hinted,
        &mut reference,
        &ctx,
        moved,
        &draws,
        changes(10, Some(9), n, &[]),
        "unknown base",
    );
    // The cube is destroyed and a sphere takes its slot: the draws still holding the
    // cube's handle (reported unchanged) must not draw the sphere.
    assert!(hinted.destroy_mesh(cube));
    assert!(reference.destroy_mesh(cube));
    let sphere = hinted.create_mesh(&ctx, &MeshData::uv_sphere(0.5, 16, 12));
    assert_ne!(sphere, cube);
    reference.create_mesh(&ctx, &MeshData::uv_sphere(0.5, 16, 12));
    let gone = same_as_fresh(
        &mut hinted,
        &mut reference,
        &ctx,
        moved,
        &draws,
        changes(11, Some(10), n, &[]),
        "destroyed mesh",
    );
    let floor_only = render(
        &mut reference,
        &ctx,
        &frame(moved, &settings(), &draws[..1], None),
        96,
        96,
    );
    assert!(
        max_channel_difference(&gone, &floor_only) <= 2,
        "draws of a destroyed mesh are skipped"
    );
}

#[test]
fn still_views_patch_their_lists_like_fresh_frames() {
    let Some((ctx, mut hinted)) = setup() else {
        return;
    };
    let mut reference = Renderer::new(&ctx, FORMAT).expect("renderer creation");
    let cube = hinted.create_mesh(&ctx, &MeshData::cube(0.6));
    let sphere = hinted.create_mesh(&ctx, &MeshData::uv_sphere(0.35, 16, 12));
    let floor = hinted.create_mesh(&ctx, &MeshData::plane(Vec2::splat(14.0), 0));
    reference.create_mesh(&ctx, &MeshData::cube(0.6));
    reference.create_mesh(&ctx, &MeshData::uv_sphere(0.35, 16, 12));
    reference.create_mesh(&ctx, &MeshData::plane(Vec2::splat(14.0), 0));
    let outlined = MaterialParams {
        stylized: StylizedShading {
            outline_width: 2.0,
            outline_color: Vec3::new(0.0, 0.0, 0.0),
            ..StylizedShading::default()
        },
        ..gray(0.7, 0.6)
    };
    let blended = MaterialParams {
        alpha_mode: AlphaMode::Blend,
        ..MaterialParams::color(Vec4::new(0.2, 0.4, 0.9, 0.5), 0.0, 0.4)
    };
    let masked = MaterialParams {
        alpha_mode: AlphaMode::Mask(0.5),
        ..MaterialParams::color(Vec4::new(0.9, 0.7, 0.2, 1.0), 0.0, 0.7)
    };
    let mut draws = vec![draw(
        floor,
        gray(0.5, 0.8),
        Mat4::from_translation(Vec3::new(0.0, -0.4, 0.0)),
        true,
    )];
    // 64 props of four kinds in a grid, some outside the view.
    for i in 0..64 {
        let (x, z) = ((i % 8) as f32 - 3.5, (i / 8) as f32 - 3.5);
        let (mesh, material) = match i % 4 {
            0 => (cube, gray(0.8, 0.5)),
            1 => (sphere, outlined),
            2 => (cube, blended),
            _ => (sphere, masked),
        };
        draws.push(draw(
            mesh,
            material,
            Mat4::from_translation(Vec3::new(x * 1.1, 0.0, z * 1.1)),
            true,
        ));
    }
    let still = CameraDesc::look_at(Vec3::new(1.0, 6.0, 7.0), Vec3::ZERO, 0.9, 0.1, 100.0);
    let mut revision = 1;
    let mut base = None;
    let mut step = |draws: &[DrawItem], kept: u32, changed: &[u32], what: &str| {
        let culled = hinted.draws_culled();
        same_as_fresh(
            &mut hinted,
            &mut reference,
            &ctx,
            still,
            draws,
            DrawChanges {
                revision,
                base,
                kept,
                changed,
            },
            what,
        );
        base = Some(revision);
        revision += 1;
        hinted.draws_culled() - culled
    };
    let n = draws.len() as u32;
    assert_eq!(step(&draws, 0, &[], "first frame"), u64::from(n));
    assert_eq!(
        step(&draws, n, &[], "idle"),
        0,
        "a still, idle view culls nothing"
    );

    // Each kind moves (into and out of the view, across the cascades), changes its
    // material to another kind's (moving between batches and lists) or disappears.
    let edits: [(&str, &[u32]); 6] = [
        ("moved props", &[1, 2, 3, 4]),
        ("props out of view", &[5, 6, 7, 8]),
        ("props changing kind", &[9, 10, 11, 12]),
        ("holes", &[13, 14, 15, 16]),
        ("holes filled", &[13, 14, 15, 16]),
        ("props back in view", &[5, 6, 7, 8]),
    ];
    for (what, changed) in edits {
        for &i in changed {
            let d = &mut draws[i as usize];
            match what {
                "moved props" => d.transform *= Mat4::from_translation(Vec3::new(0.3, 0.6, -0.2)),
                "props out of view" => {
                    d.transform = Mat4::from_translation(Vec3::new(0.0, 0.0, 60.0))
                }
                "props changing kind" => d.mesh = if d.mesh == cube { sphere } else { cube },
                "holes" => d.mesh = MeshHandle::NONE,
                "holes filled" => d.mesh = cube,
                _ => d.transform = Mat4::from_translation(Vec3::new(i as f32 * 0.3, 1.2, 0.5)),
            }
        }
        // Rotate the materials so the changed draws change kind.
        if what == "props changing kind" {
            let kinds: Vec<MaterialParams> = changed
                .iter()
                .map(|&i| draws[i as usize].material)
                .collect();
            for (k, &i) in changed.iter().enumerate() {
                draws[i as usize].material = kinds[(k + 1) % kinds.len()];
            }
        }
        let culled = step(&draws, n, changed, what);
        assert_eq!(
            culled,
            changed.len() as u64,
            "{what}: only the changed draws are culled"
        );
    }
    // Appended draws of every kind join the patched lists.
    for i in 0..4 {
        let mut extra = draws[i + 1];
        extra.transform = Mat4::from_translation(Vec3::new(i as f32 - 1.5, 2.0, 1.0));
        draws.push(extra);
    }
    let culled = step(&draws, n, &[], "appended draws");
    assert_eq!(culled, 4, "only the appended draws are culled");
    // Many changed draws (past a quarter): culled in full, still the same.
    let all: Vec<u32> = (1..draws.len() as u32).collect();
    for d in &mut draws[1..] {
        d.transform *= Mat4::from_translation(Vec3::new(0.0, 0.1, 0.0));
    }
    let n = draws.len() as u32;
    let culled = step(&draws, n, &all, "most draws changed");
    assert_eq!(culled, u64::from(n), "a large change culls every draw");
    // The list loses its last draws: culled in full.
    draws.truncate(draws.len() - 2);
    let n = draws.len() as u32;
    assert_eq!(step(&draws, n, &[], "shortened list"), u64::from(n));
}

#[test]
fn moving_views_patch_their_shadow_casters() {
    let Some((ctx, mut hinted)) = setup() else {
        return;
    };
    let mut reference = Renderer::new(&ctx, FORMAT).expect("renderer creation");
    let cube = hinted.create_mesh(&ctx, &MeshData::cube(0.6));
    let floor = hinted.create_mesh(&ctx, &MeshData::plane(Vec2::splat(14.0), 0));
    let tall = hinted.create_mesh(&ctx, &MeshData::cube(1.4));
    reference.create_mesh(&ctx, &MeshData::cube(0.6));
    reference.create_mesh(&ctx, &MeshData::plane(Vec2::splat(14.0), 0));
    reference.create_mesh(&ctx, &MeshData::cube(1.4));
    let mut settings = settings();
    settings.shadows.local_shadows = true;
    let point = [PointLightDesc {
        position: Vec3::new(-1.5, 2.5, 0.5),
        color: Vec3::new(1.0, 0.8, 0.6),
        intensity: 40.0,
        range: 12.0,
        cast_shadows: true,
        ..Default::default()
    }];
    let spot = [SpotLightDesc {
        position: Vec3::new(2.0, 4.0, 2.0),
        direction: Vec3::new(-0.4, -1.0, -0.4),
        color: Vec3::new(0.6, 0.8, 1.0),
        intensity: 60.0,
        range: 14.0,
        inner_angle: 0.4,
        outer_angle: 0.7,
        cast_shadows: true,
        ..Default::default()
    }];
    fn lit<'a>(
        camera: CameraDesc,
        settings: &'a RenderSettings,
        lights: (&'a [PointLightDesc], &'a [SpotLightDesc]),
        draws: &'a [DrawItem],
        draw_changes: Option<DrawChanges<'a>>,
    ) -> FrameDesc<'a> {
        FrameDesc {
            point_lights: lights.0,
            spot_lights: lights.1,
            sun: Some(DirectionalLightDesc {
                direction: Vec3::new(-0.4, -1.0, -0.3),
                color: Vec3::ONE,
                intensity: 1.0,
                cast_shadows: true,
                ..Default::default()
            }),
            draws,
            draw_changes,
            ..FrameDesc::new(camera, settings)
        }
    }
    let mut draws = vec![draw(
        floor,
        gray(0.6, 0.8),
        Mat4::from_translation(Vec3::new(0.0, -0.4, 0.0)),
        true,
    )];
    for i in 0..24 {
        let (x, z) = ((i % 6) as f32 - 2.5, (i / 6) as f32 - 1.5);
        draws.push(draw(
            cube,
            gray(0.8, 0.5),
            Mat4::from_translation(Vec3::new(x * 1.0, 0.0, z * 1.2)),
            true,
        ));
    }
    let n = draws.len() as u32;
    for step in 0..8u32 {
        // The camera orbits (every frame culls the view again) while casters move, vanish
        // and come back: only the casters are patched.
        let angle = step as f32 * 0.35;
        let camera = CameraDesc::look_at(
            Vec3::new(7.0 * angle.sin(), 5.0, 7.0 * angle.cos()),
            Vec3::ZERO,
            0.9,
            0.1,
            100.0,
        );
        let changed: Vec<u32> = if step == 0 {
            Vec::new()
        } else {
            vec![1 + step % 24, 1 + (step * 7) % 24]
        };
        for &i in &changed {
            let d = &mut draws[i as usize];
            // Holes, and casters changing mesh (a stale list entry would draw the
            // wrong one).
            d.mesh = match step % 3 {
                0 => MeshHandle::NONE,
                1 => tall,
                _ => cube,
            };
            d.transform *= Mat4::from_translation(Vec3::new(0.0, 0.5, 0.0));
        }
        let changes = DrawChanges {
            revision: u64::from(step) + 1,
            base: (step > 0).then_some(u64::from(step)),
            kept: if step == 0 { 0 } else { n },
            changed: &changed,
        };
        let culled = hinted.draws_culled();
        let lights = (&point[..], &spot[..]);
        let hinted_frame = lit(camera, &settings, lights, &draws, Some(changes));
        let image = render(&mut hinted, &ctx, &hinted_frame, 96, 96);
        let fresh_frame = lit(camera, &settings, lights, &draws, None);
        let fresh = render(&mut reference, &ctx, &fresh_frame, 96, 96);
        let difference = max_channel_difference(&image, &fresh);
        assert!(
            difference <= 2,
            "step {step}: differs from a fresh frame by {difference}"
        );
        assert_eq!(
            hinted.draws_culled() - culled,
            u64::from(n),
            "a moving view culls every draw"
        );
    }
}
