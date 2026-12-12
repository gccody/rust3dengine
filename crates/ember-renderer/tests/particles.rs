//! GPU tests for particle billboards and trails: blending, sorting, depth testing, textures
//! and flipbooks, debug views and garbage input. Skip without an adapter.

mod common;

use common::*;
use ember_renderer::glam::{Mat4, Quat, Vec2, Vec3, Vec4};
use ember_renderer::{
    CameraDesc, DebugView, FrameDesc, MaterialParams, MeshData, ParticleBatch, ParticleBlendMode,
    ParticleInstance, RenderSettings, Tonemapper, TrailBatch, TrailPoint, TrailStrip,
};

/// No IBL, no sky, no post effects, linear clamp tonemapping: output = linear color.
fn flat_settings(background: Vec3) -> RenderSettings {
    let mut s = plain_settings();
    s.show_skybox = false;
    s.clear_color = background;
    s.ibl_intensity = 0.0;
    s.tonemapper = Tonemapper::None;
    s.fxaa = false;
    s
}

fn camera() -> CameraDesc {
    CameraDesc::look_at(Vec3::new(0.0, 0.0, 4.0), Vec3::ZERO, 0.8, 0.1, 50.0)
}

fn particle(position: Vec3, size: f32, color: Vec4) -> ParticleInstance {
    ParticleInstance {
        position,
        size,
        color,
        rotation: 0.0,
        frame: 0,
    }
}

fn batch(blend: ParticleBlendMode, first: u32, count: u32) -> ParticleBatch {
    ParticleBatch {
        blend,
        first,
        count,
        ..ParticleBatch::default()
    }
}

#[test]
fn additive_soft_dot_glows_and_fades_at_the_edge() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let settings = flat_settings(Vec3::ZERO);
    let particles = [particle(Vec3::ZERO, 2.0, Vec4::new(1.0, 0.5, 0.25, 1.0))];
    let batches = [batch(ParticleBlendMode::Additive, 0, 1)];
    let frame = FrameDesc {
        particle_batches: &batches,
        particles: &particles,
        ..FrameDesc::new(camera(), &settings)
    };
    let img = render(&mut renderer, &ctx, &frame, 64, 64);
    img.save("particle_additive");
    let (cx, cy) = project(&camera(), 64, 64, Vec3::ZERO);
    let centre = img.pixel(cx, cy);
    assert!(
        centre[0] >= 250 && centre[1].abs_diff(188) <= 4,
        "{centre:?}"
    );
    // Halfway to the edge the soft dot is dimmer, at the quad's corner it is gone.
    let (hx, hy) = project(&camera(), 64, 64, Vec3::new(0.5, 0.0, 0.0));
    assert!(img.luma(hx, hy) < img.luma(cx, cy) - 20.0);
    let (ex, ey) = project(&camera(), 64, 64, Vec3::new(0.95, 0.95, 0.0));
    assert!(img.pixel(ex, ey)[0] < 3, "{:?}", img.pixel(ex, ey));
    assert_eq!(renderer.drawn_particle_count(), 1);

    // Additive particles add up: two overlapping ones are brighter than one.
    let dim = [particle(Vec3::ZERO, 2.0, Vec4::new(0.2, 0.2, 0.2, 1.0)); 2];
    let one = FrameDesc {
        particle_batches: &[batch(ParticleBlendMode::Additive, 0, 1)],
        particles: &dim,
        ..FrameDesc::new(camera(), &settings)
    };
    let a = render(&mut renderer, &ctx, &one, 64, 64).luma(cx, cy);
    let two = FrameDesc {
        particle_batches: &[batch(ParticleBlendMode::Additive, 0, 2)],
        particles: &dim,
        ..FrameDesc::new(camera(), &settings)
    };
    let b = render(&mut renderer, &ctx, &two, 64, 64).luma(cx, cy);
    assert!(b > a + 20.0, "{a} vs {b}");
}

#[test]
fn alpha_particles_blend_and_sort_back_to_front() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let settings = flat_settings(Vec3::new(0.0, 0.0, 1.0));
    let (cx, cy) = project(&camera(), 64, 64, Vec3::ZERO);
    // Half-transparent red over the blue background: linear 0.5/0.5 → sRGB ~188.
    let red = [particle(Vec3::ZERO, 2.0, Vec4::new(1.0, 0.0, 0.0, 0.5))];
    let frame = FrameDesc {
        particle_batches: &[batch(ParticleBlendMode::Alpha, 0, 1)],
        particles: &red,
        ..FrameDesc::new(camera(), &settings)
    };
    let p = render(&mut renderer, &ctx, &frame, 64, 64).pixel(cx, cy);
    assert!(
        p[0].abs_diff(188) <= 4 && p[2].abs_diff(188) <= 4 && p[1] < 3,
        "{p:?}"
    );

    // An opaque near particle hides a far one whatever the submission order.
    let near = particle(Vec3::new(0.0, 0.0, 1.0), 1.5, Vec4::new(1.0, 0.0, 0.0, 1.0));
    let far = particle(
        Vec3::new(0.0, 0.0, -1.0),
        1.5,
        Vec4::new(0.0, 1.0, 0.0, 1.0),
    );
    for order in [[near, far], [far, near]] {
        let frame = FrameDesc {
            particle_batches: &[batch(ParticleBlendMode::Alpha, 0, 2)],
            particles: &order,
            ..FrameDesc::new(camera(), &settings)
        };
        let img = render(&mut renderer, &ctx, &frame, 64, 64);
        let p = img.pixel(cx, cy);
        // (the soft dot is not quite opaque half a pixel off its centre)
        assert!(p[0] > 240 && p[1] < 30, "near red must win: {p:?}");
    }
    // The same holds across batches: they are drawn back to front by their centre.
    let pair = [near, far];
    let batches = [
        batch(ParticleBlendMode::Alpha, 0, 1),
        batch(ParticleBlendMode::Alpha, 1, 1),
    ];
    let frame = FrameDesc {
        particle_batches: &batches,
        particles: &pair,
        ..FrameDesc::new(camera(), &settings)
    };
    let img = render(&mut renderer, &ctx, &frame, 64, 64);
    img.save("particle_alpha_sorted");
    assert!(img.pixel(cx, cy)[0] > 240 && img.pixel(cx, cy)[1] < 30);
}

#[test]
fn particles_are_depth_tested_against_the_scene() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let settings = flat_settings(Vec3::ZERO);
    let quad = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::ONE, 0));
    let wall = Mat4::from_scale_rotation_translation(
        Vec3::new(4.0, 1.0, 4.0),
        Quat::from_rotation_x(std::f32::consts::FRAC_PI_2),
        Vec3::new(0.0, 0.0, 0.5),
    );
    // A black, unlit-looking wall covering the left half of the view.
    let draws = [draw(
        quad,
        MaterialParams::color(Vec4::new(0.0, 0.0, 0.0, 1.0), 0.0, 1.0),
        Mat4::from_translation(Vec3::new(-2.0, 0.0, 0.0)) * wall,
        false,
    )];
    let particles = [
        particle(Vec3::new(-0.8, 0.0, 0.0), 0.8, Vec4::ONE),
        particle(Vec3::new(0.8, 0.0, 0.0), 0.8, Vec4::ONE),
    ];
    let frame = FrameDesc {
        draws: &draws,
        particle_batches: &[batch(ParticleBlendMode::Additive, 0, 2)],
        particles: &particles,
        ..FrameDesc::new(camera(), &settings)
    };
    let img = render(&mut renderer, &ctx, &frame, 64, 64);
    img.save("particle_depth");
    let (lx, ly) = project(&camera(), 64, 64, Vec3::new(-0.8, 0.0, 0.0));
    let (rx, ry) = project(&camera(), 64, 64, Vec3::new(0.8, 0.0, 0.0));
    assert!(img.luma(lx, ly) < 5.0, "hidden behind the wall");
    assert!(img.luma(rx, ry) > 200.0, "visible beside it");
}

#[test]
fn textures_and_flipbook_frames() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let settings = flat_settings(Vec3::ZERO);
    // A 2×1 flipbook: red frame, then green frame (8×4 pixels).
    let mut pixels = Vec::new();
    for _y in 0..4 {
        for x in 0..8 {
            pixels.extend_from_slice(if x < 4 {
                &[255, 0, 0, 255]
            } else {
                &[0, 255, 0, 255]
            });
        }
    }
    let texture = renderer
        .create_texture_rgba8(&ctx, 8, 4, &pixels, true)
        .unwrap();
    let (cx, cy) = project(&camera(), 64, 64, Vec3::ZERO);
    for (frame_index, expect_red) in [(0, true), (1, false), (2, true)] {
        let particles = [ParticleInstance {
            frame: frame_index,
            ..particle(Vec3::ZERO, 2.0, Vec4::ONE)
        }];
        let batches = [ParticleBatch {
            texture: Some(texture),
            flipbook: (2, 1),
            ..batch(ParticleBlendMode::Alpha, 0, 1)
        }];
        let frame = FrameDesc {
            particle_batches: &batches,
            particles: &particles,
            ..FrameDesc::new(camera(), &settings)
        };
        let img = render(&mut renderer, &ctx, &frame, 64, 64);
        let p = img.pixel(cx, cy);
        if expect_red {
            assert!(p[0] > 250 && p[1] < 5, "frame {frame_index}: {p:?}");
        } else {
            assert!(p[1] > 250 && p[0] < 5, "frame {frame_index}: {p:?}");
        }
        // Textured particles fill their whole quad (no soft dot).
        let (ex, ey) = project(&camera(), 64, 64, Vec3::new(0.9, 0.9, 0.0));
        assert!(img.luma(ex, ey) > 50.0, "corner of a textured quad");
        // The neighbouring frame does not bleed in at either edge (magnified 4-texel frames
        // sample right next to the frame boundary there).
        for x in [-0.95, 0.95] {
            let (px, py) = project(&camera(), 64, 64, Vec3::new(x, 0.0, 0.0));
            let p = img.pixel(px, py);
            let other = if expect_red { p[1] } else { p[0] };
            assert!(other < 5, "frame {frame_index} edge at x {x}: {p:?}");
        }
    }
    // A destroyed texture falls back to the soft dot instead of a white square.
    renderer.destroy_texture(texture);
    let particles = [particle(Vec3::ZERO, 2.0, Vec4::ONE)];
    let batches = [ParticleBatch {
        texture: Some(texture),
        ..batch(ParticleBlendMode::Alpha, 0, 1)
    }];
    let frame = FrameDesc {
        particle_batches: &batches,
        particles: &particles,
        ..FrameDesc::new(camera(), &settings)
    };
    let img = render(&mut renderer, &ctx, &frame, 64, 64);
    let (ex, ey) = project(&camera(), 64, 64, Vec3::new(0.95, 0.95, 0.0));
    assert!(img.luma(ex, ey) < 3.0);
    assert!(img.luma(cx, cy) > 250.0);
}

#[test]
fn data_views_skip_particles_and_lit_views_with_msaa_draw_them() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let mut settings = flat_settings(Vec3::ZERO);
    let particles = [particle(Vec3::ZERO, 2.0, Vec4::ONE)];
    let batches = [batch(ParticleBlendMode::Additive, 0, 1)];
    let (cx, cy) = project(&camera(), 64, 64, Vec3::ZERO);
    for view in DebugView::ALL {
        // "Drawn" means the particle changes the pixel compared with the same view without
        // it: views such as False Color remap a bright particle to a dim colour.
        let empty = render(
            &mut renderer,
            &ctx,
            &FrameDesc {
                debug_view: view,
                ..FrameDesc::new(camera(), &settings)
            },
            64,
            64,
        );
        let frame = FrameDesc {
            particle_batches: &batches,
            particles: &particles,
            debug_view: view,
            ..FrameDesc::new(camera(), &settings)
        };
        let img = render(&mut renderer, &ctx, &frame, 64, 64);
        let (a, b) = (img.pixel(cx, cy), empty.pixel(cx, cy));
        let change: i32 = (0..3).map(|i| (a[i] as i32 - b[i] as i32).abs()).sum();
        let drawn = change > 60;
        let expected = !view.is_data_view() && view != DebugView::Overdraw;
        assert_eq!(drawn, expected, "{view:?}");
    }
    for samples in [4, 1] {
        settings.msaa_samples = samples;
        let frame = FrameDesc {
            particle_batches: &batches,
            particles: &particles,
            ..FrameDesc::new(camera(), &settings)
        };
        let img = render(&mut renderer, &ctx, &frame, 64, 64);
        assert!(img.luma(cx, cy) > 250.0, "msaa {samples}");
    }
}

#[test]
fn garbage_particles_and_batches_are_ignored() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let settings = flat_settings(Vec3::ZERO);
    let particles = [
        particle(Vec3::NAN, 1.0, Vec4::ONE),
        particle(Vec3::ZERO, f32::INFINITY, Vec4::ONE),
        particle(Vec3::ZERO, -1.0, Vec4::ONE),
        particle(Vec3::ZERO, 1.0, Vec4::splat(f32::NAN)),
        ParticleInstance {
            rotation: f32::NAN,
            frame: u32::MAX,
            ..particle(Vec3::ZERO, 1e30, Vec4::splat(1e30))
        },
    ];
    let batches = [
        ParticleBatch {
            flipbook: (0, u32::MAX),
            ..batch(ParticleBlendMode::Alpha, 0, 5)
        },
        batch(ParticleBlendMode::Additive, 3, u32::MAX),
        batch(ParticleBlendMode::Alpha, u32::MAX, u32::MAX),
    ];
    let frame = FrameDesc {
        particle_batches: &batches,
        particles: &particles,
        ..FrameDesc::new(camera(), &settings)
    };
    let img = render(&mut renderer, &ctx, &frame, 32, 32);
    // Only the last (huge, clamped) particle survives, once per batch that contains it.
    assert_eq!(renderer.drawn_particle_count(), 2);
    assert!(img.total_luma().is_finite());
}

fn trail_point(x: f32, width: f32, color: Vec4) -> TrailPoint {
    TrailPoint {
        position: Vec3::new(x, 0.0, 0.0),
        width,
        color,
        u: 0.0,
    }
}

#[test]
fn trails_draw_camera_facing_strips_and_skip_garbage() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let settings = flat_settings(Vec3::ZERO);
    // A horizontal strip from x = -1 to 1, 0.4 wide, fading out towards x = 1.
    let points = [
        trail_point(-1.0, 0.4, Vec4::new(1.0, 0.5, 0.0, 1.0)),
        trail_point(0.0, 0.4, Vec4::new(1.0, 0.5, 0.0, 1.0)),
        trail_point(1.0, 0.4, Vec4::new(1.0, 0.5, 0.0, 0.0)),
    ];
    let strips = [TrailStrip { first: 0, count: 3 }];
    let batches = [TrailBatch {
        first: 0,
        count: 1,
        ..TrailBatch::default()
    }];
    let frame = FrameDesc {
        trail_batches: &batches,
        trail_strips: &strips,
        trail_points: &points,
        instance_batches: &[],
        mesh_instances: &[],
        ..FrameDesc::new(camera(), &settings)
    };
    let img = render(&mut renderer, &ctx, &frame, 64, 64);
    img.save("trail_additive");
    let (lx, ly) = project(&camera(), 64, 64, Vec3::new(-0.6, 0.0, 0.0));
    let (rx, ry) = project(&camera(), 64, 64, Vec3::new(0.8, 0.0, 0.0));
    let (ax, ay) = project(&camera(), 64, 64, Vec3::new(-0.6, 0.5, 0.0));
    assert!(
        img.pixel(lx, ly)[0] > 150,
        "on the strip: {:?}",
        img.pixel(lx, ly)
    );
    assert!(img.pixel(lx, ly)[2] < 10, "orange, not white");
    assert!(
        img.luma(rx, ry) < img.luma(lx, ly) - 40.0,
        "fades along the trail"
    );
    assert!(img.pixel(ax, ay)[0] < 3, "nothing above the strip");
    assert!(renderer.drawn_trail_vertex_count() >= 6);

    // Garbage points and ranges draw nothing and do not break the frame.
    let bad = [
        trail_point(f32::NAN, 0.4, Vec4::ONE),
        trail_point(0.0, f32::INFINITY, Vec4::ONE),
        trail_point(0.5, -1.0, Vec4::ONE),
        trail_point(1.0, 0.4, Vec4::splat(f32::NAN)),
    ];
    let strips = [
        TrailStrip { first: 0, count: 4 },
        TrailStrip {
            first: u32::MAX,
            count: u32::MAX,
        },
    ];
    let batches = [TrailBatch {
        first: 0,
        count: u32::MAX,
        ..TrailBatch::default()
    }];
    let frame = FrameDesc {
        trail_batches: &batches,
        trail_strips: &strips,
        trail_points: &bad,
        instance_batches: &[],
        mesh_instances: &[],
        ..FrameDesc::new(camera(), &settings)
    };
    let img = render(&mut renderer, &ctx, &frame, 32, 32);
    assert_eq!(renderer.drawn_trail_vertex_count(), 0);
    assert!(img.total_luma() < 1.0);
}
