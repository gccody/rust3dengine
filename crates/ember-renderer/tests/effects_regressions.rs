//! GPU regression tests for problems found in the review of the round-5 rendering
//! features: nested reflection probes, depth-of-field sampling, outlines on open meshes,
//! masked materials and data views, particles and outlines under MSAA, probe memory and
//! capture cost, and lazily allocated depth-of-field targets. Each test reproduces the
//! reported failure and asserts it is gone. Skip without an adapter.

mod common;

use common::*;
use ember_renderer::glam::{Mat4, Quat, Vec2, Vec3, Vec4};
use ember_renderer::{
    AlphaMode, CameraDesc, DebugView, DepthOfFieldSettings, DofQuality, FrameDesc, GpuContext,
    MaterialParams, MeshData, ParticleBatch, ParticleBlendMode, ParticleInstance,
    ReflectionProbeDesc, RenderSettings, Renderer, StylizedShading, Tonemapper,
};

/// No IBL, no sky, no post effects, linear clamp tonemapping: output = linear color.
fn flat_settings() -> RenderSettings {
    let mut s = plain_settings();
    s.show_skybox = false;
    s.clear_color = Vec3::ZERO;
    s.ibl_intensity = 0.0;
    s.tonemapper = Tonemapper::None;
    s.fxaa = false;
    s
}

fn emissive(color: Vec3) -> MaterialParams {
    MaterialParams {
        emissive: color,
        emissive_strength: 1.0,
        ..MaterialParams::color(Vec4::new(0.0, 0.0, 0.0, 1.0), 0.0, 1.0)
    }
}

fn chrome() -> MaterialParams {
    MaterialParams {
        metallic: 1.0,
        ..MaterialParams::color(Vec4::ONE, 1.0, 0.05)
    }
}

fn probe_volume(probe: ember_renderer::ProbeHandle, half: f32) -> ReflectionProbeDesc {
    ReflectionProbeDesc {
        probe,
        transform: Mat4::from_scale(Vec3::splat(half)),
        capture_position: Vec3::ZERO,
        box_projection: false,
        blend_distance: 0.0,
        intensity: 1.0,
        priority: 0,
    }
}

fn reflective_settings() -> RenderSettings {
    let mut s = plain_settings();
    s.show_skybox = false;
    s.tonemapper = Tonemapper::None;
    s.fxaa = false;
    s
}

/// A big red room probe contains a small green probe around a chrome sphere. Before the
/// fix the probe nearest the camera was layered first, so the room probe (which contains
/// the camera) overrode the small one until the camera walked into it: the sphere
/// reflected red from outside and green from inside.
#[test]
fn a_nested_probe_wins_inside_its_box_wherever_the_camera_is() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    const S: u32 = 128;
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(20.0));
    let sphere = renderer.create_mesh(&ctx, &MeshData::uv_sphere(1.0, 64, 32));
    let settings = reflective_settings();
    let walls = |c: Vec3| MaterialParams {
        double_sided: true,
        ..emissive(c)
    };
    let cam0 = CameraDesc::look_at(Vec3::new(0.0, 0.0, 4.0), Vec3::ZERO, 0.8, 0.1, 100.0);
    let mut capture = |color: Vec3| {
        let draws = [draw(cube, walls(color), Mat4::IDENTITY, false)];
        let frame = FrameDesc {
            draws: &draws,
            ..FrameDesc::new(cam0, &settings)
        };
        renderer
            .capture_reflection_probe(&ctx, &frame, Vec3::ZERO, 64)
            .expect("capture")
    };
    let red = capture(Vec3::new(0.8, 0.0, 0.0));
    let green = capture(Vec3::new(0.0, 0.8, 0.0));
    let scene = [draw(sphere, chrome(), Mat4::IDENTITY, false)];
    // Listed big first, so submission order cannot hide a wrong blend order.
    let probes = [probe_volume(red, 10.0), probe_volume(green, 1.5)];
    for eye_z in [4.0f32, 1.4] {
        let cam = CameraDesc::look_at(Vec3::new(0.3, 0.0, eye_z), Vec3::ZERO, 1.6, 0.05, 100.0);
        let frame = FrameDesc {
            draws: &scene,
            reflection_probes: &probes,
            ..FrameDesc::new(cam, &settings)
        };
        let img = render(&mut renderer, &ctx, &frame, S, S);
        let (cx, cy) = project(&cam, S, S, Vec3::new(0.0, 0.0, 1.0));
        let c = img.mean_rgb(cx, cy, 2);
        assert!(
            c.y > 150.0 && c.x < 60.0,
            "eye z={eye_z}: the sphere inside the small probe reflects green, got {c}"
        );
    }
}

/// A thin bright bar far behind the focus plane, blurred by 3, 6 and 12 pixels. Before the
/// fix every pixel gathered over the frame's largest radius, so a moderate blur produced
/// separate copies with black gaps (`[110×4, 0, 131, 196, …]`) instead of a blur.
#[test]
fn moderate_depth_of_field_blurs_instead_of_repeating() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    const S: u32 = 512;
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let cam = CameraDesc::look_at(Vec3::new(0.0, 0.0, 4.0), Vec3::ZERO, 0.2, 0.1, 100.0);
    let bar = Mat4::from_scale_rotation_translation(
        Vec3::new(0.03, 3.0, 0.03),
        Quat::IDENTITY,
        Vec3::new(0.0, 0.0, -20.0),
    );
    let draws = [draw(cube, emissive(Vec3::ONE), bar, false)];
    let mut settings = flat_settings();
    settings.msaa_samples = 1;
    assert!(!renderer.depth_of_field_allocated());
    let mut widths = Vec::new();
    for (quality, target_coc) in [
        (DofQuality::Medium, 3.0f32),
        (DofQuality::Medium, 6.0),
        (DofQuality::Medium, 12.0),
        (DofQuality::High, 6.0),
    ] {
        let base = DepthOfFieldSettings {
            enabled: true,
            focus_distance: 4.0,
            f_stop: 1.0,
            max_blur: 48.0,
            quality,
        };
        // The f-stop that blurs the bar (24 m away) by `target_coc` pixels.
        let (scale, focus, _) = base.coc_params(0.2, S);
        let coc_at_f1 = scale * (24.0 - focus) / 24.0;
        let dof = DepthOfFieldSettings {
            f_stop: coc_at_f1 / target_coc,
            ..base
        };
        let frame = FrameDesc {
            draws: &draws,
            ..FrameDesc::new(
                CameraDesc {
                    depth_of_field: Some(dof),
                    ..cam
                },
                &settings,
            )
        };
        let img = render(&mut renderer, &ctx, &frame, S, S);
        img.save(&format!("regress_dof_{target_coc}_{quality:?}"));
        let c = S as i32 / 2;
        let row: Vec<f32> = (c - 24..c + 24)
            .map(|x| img.mean_luma(x as u32, S / 2, 1))
            .collect();
        let at = |dx: i32| row[(dx + 24) as usize];
        // No black gap anywhere inside the blurred bar.
        let inner = (target_coc * 0.6) as i32;
        for dx in -inner..=inner {
            assert!(
                at(dx) > 40.0,
                "{quality:?} coc {target_coc}: gap at {dx}: {row:?}"
            );
        }
        // One hump: from the brightest pixel outwards, no rise beyond noise (copies would
        // show as separate peaks).
        let peak = (0..row.len())
            .max_by(|a, b| row[*a].total_cmp(&row[*b]))
            .unwrap_or(24);
        for i in peak..row.len() - 1 {
            assert!(
                row[i + 1] <= row[i] + 25.0,
                "{quality:?} coc {target_coc}: second peak right of {i}: {row:?}"
            );
        }
        for i in (1..=peak).rev() {
            assert!(
                row[i - 1] <= row[i] + 25.0,
                "{quality:?} coc {target_coc}: second peak left of {i}: {row:?}"
            );
        }
        let width = row.iter().filter(|v| **v > 20.0).count();
        if quality == DofQuality::Medium {
            widths.push(width);
        }
    }
    assert!(
        widths[0] < widths[1] && widths[1] < widths[2],
        "a larger circle of confusion spreads wider: {widths:?}"
    );
    assert!(renderer.depth_of_field_allocated());
}

/// Before the fix the depth-of-field targets (a full-resolution HDR image) existed for
/// every view whether the effect was used or not.
#[test]
fn depth_of_field_targets_are_allocated_on_first_use() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let draws = [draw(cube, emissive(Vec3::ONE), Mat4::IDENTITY, false)];
    let settings = flat_settings();
    let cam = CameraDesc::look_at(Vec3::new(0.0, 0.0, 4.0), Vec3::ZERO, 0.8, 0.1, 100.0);
    let plain = FrameDesc {
        draws: &draws,
        ..FrameDesc::new(cam, &settings)
    };
    let without = render(&mut renderer, &ctx, &plain, 64, 64);
    assert!(
        !renderer.depth_of_field_allocated(),
        "not used, not allocated"
    );
    let disabled = CameraDesc {
        depth_of_field: Some(DepthOfFieldSettings::default()),
        ..cam
    };
    render(
        &mut renderer,
        &ctx,
        &FrameDesc {
            camera: disabled,
            ..plain
        },
        64,
        64,
    );
    assert!(!renderer.depth_of_field_allocated(), "disabled settings");
    let blurred = CameraDesc {
        depth_of_field: Some(DepthOfFieldSettings {
            enabled: true,
            focus_distance: 1.0,
            f_stop: 0.7,
            ..DepthOfFieldSettings::default()
        }),
        ..cam
    };
    let with = render(
        &mut renderer,
        &ctx,
        &FrameDesc {
            camera: blurred,
            ..plain
        },
        64,
        64,
    );
    assert!(renderer.depth_of_field_allocated());
    assert_ne!(with.pixels, without.pixels, "the effect ran");
    // Turning it off again keeps the targets but no longer uses them.
    let again = render(&mut renderer, &ctx, &plain, 64, 64);
    assert_eq!(again.pixels, without.pixels);
}

/// Before the fix an outlined single-sided open mesh seen from behind turned into a solid
/// silhouette of the outline color: the hull draws exactly the faces the object culls.
/// Open meshes now get no hull, and neither do masked materials (the hull has no alpha
/// test) or the data debug views. Open and masked surfaces get screen-space outlines
/// instead (`screen_space_outlines_ring_open_masked_and_blended_surfaces`), which never
/// fill the inside of a silhouette.
#[test]
fn outlines_skip_open_meshes_masked_materials_and_data_views() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    const S: u32 = 128;
    let plane = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::splat(2.0), 4));
    let sphere = renderer.create_mesh(&ctx, &MeshData::uv_sphere(1.0, 64, 32));
    let settings = flat_settings();
    let outline = StylizedShading {
        outline_width: 4.0,
        outline_color: Vec3::new(0.0, 1.0, 0.0),
        ..StylizedShading::default()
    };
    // The plane faces +Z; the camera looks at its back from -Z.
    let back = CameraDesc::look_at(Vec3::new(0.0, 0.0, -4.0), Vec3::ZERO, 0.8, 0.1, 100.0);
    for (double_sided, tilt) in [(false, 0.0f32), (false, 0.4), (true, 0.0), (true, 0.4)] {
        let material = MaterialParams {
            double_sided,
            stylized: outline,
            ..emissive(Vec3::new(0.8, 0.0, 0.0))
        };
        let t = Mat4::from_rotation_y(tilt) * Mat4::from_rotation_x(std::f32::consts::FRAC_PI_2);
        let draws = [draw(plane, material, t, false)];
        let frame = FrameDesc {
            draws: &draws,
            ..FrameDesc::new(back, &settings)
        };
        let img = render(&mut renderer, &ctx, &frame, S, S);
        for (x, y) in [(S / 2, S / 2), (S / 2 + 20, S / 2 + 10)] {
            let p = img.pixel(x, y);
            assert!(
                p[1] < 20,
                "double-sided {double_sided}, tilt {tilt}: outline color at ({x}, {y}): {p:?}"
            );
            assert_eq!(p[0] > 100, double_sided, "the plane itself: {p:?}");
        }
    }

    // A closed sphere: the ring is there in the lit view, and not for a masked material
    // or in the normals view.
    let front = CameraDesc::look_at(Vec3::new(0.0, 0.0, 4.0), Vec3::ZERO, 0.8, 0.1, 100.0);
    let radius = ((1.0f32 / 15.0).sqrt() / 0.4f32.tan() * S as f32 * 0.5) as u32;
    let mut ring = |alpha_mode: AlphaMode, debug_view: DebugView| {
        let material = MaterialParams {
            alpha_mode,
            stylized: outline,
            ..emissive(Vec3::new(0.8, 0.0, 0.0))
        };
        let draws = [draw(sphere, material, Mat4::IDENTITY, false)];
        let frame = FrameDesc {
            draws: &draws,
            debug_view,
            ..FrameDesc::new(front, &settings)
        };
        let img = render(&mut renderer, &ctx, &frame, S, S);
        img.pixel(S / 2 + radius + 2, S / 2)[1]
    };
    assert!(ring(AlphaMode::Opaque, DebugView::Lit) > 200, "lit outline");
    assert!(
        ring(AlphaMode::Mask(0.5), DebugView::Lit) > 200,
        "masked: a screen-space outline instead of the hull"
    );
    assert!(
        ring(AlphaMode::Opaque, DebugView::Normals) < 20,
        "data view: no hull"
    );
}

/// A cube in front of a large additive particle with MSAA. Before the fix particles were
/// drawn after the MSAA resolve against the nearest-sample depth, so every anti-aliased
/// silhouette pixel lost the particle entirely (red 0 against a red field of 224).
#[test]
fn msaa_silhouettes_in_front_of_particles_keep_their_fringe() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    const S: u32 = 128;
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let cam = CameraDesc::look_at(Vec3::new(0.0, 0.0, 4.0), Vec3::ZERO, 0.8, 0.1, 100.0);
    let draws = [draw(
        cube,
        emissive(Vec3::new(0.0, 0.0, 0.8)),
        Mat4::from_rotation_z(0.3),
        false,
    )];
    let particles = [ParticleInstance {
        position: Vec3::new(0.0, 0.0, -2.0),
        size: 30.0,
        color: Vec4::new(0.8, 0.0, 0.0, 1.0),
        rotation: 0.0,
        frame: 0,
    }];
    for soft_distance in [0.0, 0.5] {
        let batches = [ParticleBatch {
            count: 1,
            blend: ParticleBlendMode::Additive,
            texture: None,
            soft_distance,
            ..ParticleBatch::default()
        }];
        let mut settings = flat_settings();
        settings.msaa_samples = 4;
        let frame = FrameDesc {
            draws: &draws,
            particle_batches: &batches,
            particles: &particles,
            ..FrameDesc::new(cam, &settings)
        };
        let img = render(&mut renderer, &ctx, &frame, S, S);
        let (mut edges, mut dark) = (0, 0);
        for y in 0..S {
            for x in 0..S {
                let p = img.pixel(x, y);
                if p[2] > 20 && p[2] < 200 {
                    edges += 1;
                    if p[0] < 40 {
                        dark += 1;
                    }
                }
            }
        }
        assert!(
            edges > 20,
            "MSAA produced partially covered pixels ({edges})"
        );
        assert_eq!(
            dark, 0,
            "soft {soft_distance}: {dark} of {edges} silhouette pixels lost the particle"
        );
    }
}

/// An outlined sphere in focus in front of a blurred wall, with and without MSAA. Before
/// the fix the hull was missing from the resolved depth under MSAA, so depth of field
/// treated the outline as far background and smeared it.
#[test]
fn msaa_outlines_reach_the_resolved_depth() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    const S: u32 = 512;
    let sphere = renderer.create_mesh(&ctx, &MeshData::uv_sphere(1.0, 64, 32));
    let wall = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let cam = CameraDesc::look_at(Vec3::new(0.0, 0.0, 4.0), Vec3::ZERO, 0.8, 0.1, 100.0);
    let draws = [
        draw(
            sphere,
            MaterialParams {
                stylized: StylizedShading {
                    outline_width: 6.0,
                    outline_color: Vec3::new(0.0, 1.0, 0.0),
                    ..StylizedShading::default()
                },
                ..emissive(Vec3::new(0.5, 0.0, 0.0))
            },
            Mat4::IDENTITY,
            false,
        ),
        draw(
            wall,
            emissive(Vec3::new(0.0, 0.0, 0.3)),
            Mat4::from_scale_rotation_translation(
                Vec3::new(80.0, 80.0, 0.1),
                Quat::IDENTITY,
                Vec3::new(0.0, 0.0, -30.0),
            ),
            false,
        ),
    ];
    let dof = DepthOfFieldSettings {
        enabled: true,
        focus_distance: 3.0,
        f_stop: 0.7,
        max_blur: 40.0,
        quality: DofQuality::High,
    };
    let radius = ((1.0f32 / 15.0).sqrt() / 0.4f32.tan() * S as f32 * 0.5) as u32;
    let profile = |renderer: &mut Renderer, ctx: &GpuContext, samples: u32| {
        let mut settings = flat_settings();
        settings.msaa_samples = samples;
        let frame = FrameDesc {
            draws: &draws,
            ..FrameDesc::new(
                CameraDesc {
                    depth_of_field: Some(dof),
                    ..cam
                },
                &settings,
            )
        };
        let img = render(renderer, ctx, &frame, S, S);
        (S / 2 + radius - 4..S / 2 + radius + 14)
            .map(|x| img.pixel(x, S / 2)[1])
            .collect::<Vec<u8>>()
    };
    let single = profile(&mut renderer, &ctx, 1);
    let msaa = profile(&mut renderer, &ctx, 4);
    let solid = |p: &[u8]| p.iter().filter(|g| **g > 240).count();
    assert!(
        solid(&single) >= 3,
        "sharp outline without MSAA: {single:?}"
    );
    assert!(
        solid(&msaa) >= 3,
        "sharp outline with MSAA as well: {msaa:?} vs {single:?}"
    );
    // Beyond the outline the far wall is blurred alike (no green smeared outwards).
    assert!(msaa[14..].iter().all(|g| *g < 40), "{msaa:?}");
}

/// Six differently colored walls around a probe: a chrome sphere reflects each one in the
/// right direction (the capture is remapped into the cube on the GPU).
#[test]
fn probe_captures_keep_every_direction_in_place() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    const S: u32 = 128;
    let plane = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::splat(20.0), 1));
    let sphere = renderer.create_mesh(&ctx, &MeshData::uv_sphere(1.0, 64, 32));
    let settings = reflective_settings();
    let walls = [
        (Vec3::X, Vec3::new(1.0, 0.0, 0.0)),
        (Vec3::NEG_X, Vec3::new(0.0, 1.0, 0.0)),
        (Vec3::Y, Vec3::new(0.0, 0.0, 1.0)),
        (Vec3::NEG_Y, Vec3::new(1.0, 1.0, 0.0)),
        (Vec3::Z, Vec3::new(1.0, 0.0, 1.0)),
        (Vec3::NEG_Z, Vec3::new(0.0, 1.0, 1.0)),
    ];
    let wall_draws: Vec<_> = walls
        .iter()
        .map(|(dir, color)| {
            draw(
                plane,
                MaterialParams {
                    double_sided: true,
                    ..emissive(*color * 0.8)
                },
                Mat4::from_rotation_translation(
                    Quat::from_rotation_arc(Vec3::Y, *dir),
                    *dir * 10.0,
                ),
                false,
            )
        })
        .collect();
    let cam = CameraDesc::look_at(Vec3::new(0.0, 0.0, 4.0), Vec3::ZERO, 0.8, 0.1, 100.0);
    let probe = renderer
        .capture_reflection_probe(
            &ctx,
            &FrameDesc {
                draws: &wall_draws,
                ..FrameDesc::new(cam, &settings)
            },
            Vec3::ZERO,
            64,
        )
        .expect("capture");
    let probes = [probe_volume(probe, 9.0)];
    let scene = [draw(sphere, chrome(), Mat4::IDENTITY, false)];
    let frame = FrameDesc {
        draws: &scene,
        reflection_probes: &probes,
        ..FrameDesc::new(cam, &settings)
    };
    let img = render(&mut renderer, &ctx, &frame, S, S);
    img.save("regress_probe_directions");
    // Sphere points seen from +Z and the wall each reflects.
    for (point, expected) in [
        (Vec3::new(0.0, 0.0, 1.0), Vec3::new(1.0, 0.0, 1.0)),
        (Vec3::new(0.0, 0.8, 0.6), Vec3::new(0.0, 0.0, 1.0)),
        (Vec3::new(0.0, -0.8, 0.6), Vec3::new(1.0, 1.0, 0.0)),
        (Vec3::new(0.8, 0.0, 0.6), Vec3::new(1.0, 0.0, 0.0)),
        (Vec3::new(-0.8, 0.0, 0.6), Vec3::new(0.0, 1.0, 0.0)),
    ] {
        let (x, y) = project(&cam, S, S, point);
        let c = img.mean_rgb(x, y, 1);
        for channel in 0..3 {
            let on = expected[channel] > 0.5;
            assert_eq!(
                c[channel] > 100.0,
                on,
                "point {point} should reflect {expected}, got {c}"
            );
        }
    }
}

/// Before the fix each probe kept its full-resolution source cubemap (about 16.8 MB at
/// 512²) next to the filtered maps, and the probe atlas stayed allocated after the last
/// probe was destroyed. Captures also read every face back and converted it on the CPU,
/// stalling about 2 s per 512² probe (debug build).
#[test]
fn probes_keep_only_their_filtered_maps_and_release_the_atlas() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let sphere = renderer.create_mesh(&ctx, &MeshData::uv_sphere(1.0, 32, 16));
    let settings = reflective_settings();
    let draws = [draw(
        cube,
        emissive(Vec3::ONE),
        Mat4::from_translation(Vec3::X * 3.0),
        false,
    )];
    let cam = CameraDesc::look_at(Vec3::new(0.0, 0.0, 4.0), Vec3::ZERO, 0.8, 0.1, 100.0);
    let frame = FrameDesc {
        draws: &draws,
        ..FrameDesc::new(cam, &settings)
    };
    assert_eq!(renderer.reflection_probe_memory(), 0);
    let small = renderer
        .capture_reflection_probe(&ctx, &frame, Vec3::ZERO, 32)
        .expect("capture");
    let per_probe = renderer.reflection_probe_memory();
    let start = std::time::Instant::now();
    let large = renderer
        .capture_reflection_probe(&ctx, &frame, Vec3::ZERO, 512)
        .expect("capture");
    let elapsed = start.elapsed();
    // Generous: the GPU path takes milliseconds; the read-back path took seconds.
    assert!(
        elapsed < std::time::Duration::from_millis(750),
        "a 512² capture blocked for {elapsed:?}"
    );
    assert_eq!(
        renderer.reflection_probe_memory(),
        2 * per_probe,
        "a 512² probe holds no more than a 32² one"
    );
    assert!(per_probe < 3 << 20, "filtered maps only: {per_probe} bytes");

    // Drawing a probe allocates the atlas; destroying every probe releases it.
    let probes = [probe_volume(large, 5.0)];
    let scene = [draw(sphere, chrome(), Mat4::IDENTITY, false)];
    let with_probe = FrameDesc {
        draws: &scene,
        reflection_probes: &probes,
        ..FrameDesc::new(cam, &settings)
    };
    render(&mut renderer, &ctx, &with_probe, 64, 64);
    let with_atlas = renderer.reflection_probe_memory();
    assert!(with_atlas > 2 * per_probe, "atlas allocated");
    renderer.destroy_reflection_probe(small);
    renderer.destroy_reflection_probe(large);
    let without = FrameDesc {
        draws: &scene,
        ..FrameDesc::new(cam, &settings)
    };
    render(&mut renderer, &ctx, &without, 64, 64);
    assert_eq!(renderer.reflection_probe_memory(), 0, "atlas released");
    // A destroyed probe still listed by a frame is ignored and does not reallocate.
    render(&mut renderer, &ctx, &with_probe, 64, 64);
    assert_eq!(renderer.reflection_probe_memory(), 0);
}

/// Outlines of the surfaces hulls cannot outline (open meshes, masked and blended
/// materials) are drawn in screen space: a ring of the outline's width around the visible
/// silhouette, never inside it, hidden by nearer geometry, with and without MSAA, and not
/// for cut-away or invisible texels.
#[test]
fn screen_space_outlines_ring_open_masked_and_blended_surfaces() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    const S: u32 = 128;
    let plane = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::splat(2.0), 1));
    let sphere = renderer.create_mesh(&ctx, &MeshData::uv_sphere(1.0, 64, 32));
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let outline = StylizedShading {
        outline_width: 4.0,
        outline_color: Vec3::new(0.0, 1.0, 0.0),
        ..StylizedShading::default()
    };
    let cam = CameraDesc::look_at(Vec3::new(0.0, 0.0, 4.0), Vec3::ZERO, 0.8, 0.1, 100.0);
    // Half the view's height at the origin is 4 tan(0.4): the plane's right edge column.
    let px_per_unit = S as f32 * 0.5 / (4.0 * 0.4f32.tan());
    let edge = (S as f32 * 0.5 + px_per_unit) as u32;
    let facing = Mat4::from_rotation_x(std::f32::consts::FRAC_PI_2);
    for samples in [1, 4] {
        let mut settings = flat_settings();
        settings.msaa_samples = samples;
        let mut shot = |draws: &[ember_renderer::DrawItem]| {
            let frame = FrameDesc {
                draws,
                ..FrameDesc::new(cam, &settings)
            };
            render(&mut renderer, &ctx, &frame, S, S)
        };
        // An open plane facing the camera: green just outside its edge, red inside, and
        // nothing beyond the width.
        let material = MaterialParams {
            stylized: outline,
            ..emissive(Vec3::new(0.8, 0.0, 0.0))
        };
        let img = shot(&[draw(plane, material, facing, false)]);
        let y = S / 2;
        assert!(
            img.pixel(edge + 2, y)[1] > 200,
            "{samples}x: ring {:?}",
            img.pixel(edge + 2, y)
        );
        assert!(img.pixel(edge + 8, y)[1] < 20, "{samples}x: past the width");
        let inside = img.pixel(S / 2 + 10, y);
        assert!(
            inside[0] > 150 && inside[1] < 20,
            "{samples}x: inside {inside:?}"
        );

        // A cube in front of the plane's right edge hides the ring there.
        let blocker = Mat4::from_scale_rotation_translation(
            Vec3::splat(0.6),
            Quat::IDENTITY,
            Vec3::new(1.0, 0.0, 1.0),
        );
        let img = shot(&[
            draw(plane, material, facing, false),
            draw(cube, emissive(Vec3::new(0.0, 0.0, 0.8)), blocker, false),
        ]);
        let p = img.pixel(edge + 2, y);
        assert!(
            p[1] < 20 && p[2] > 150,
            "{samples}x: hidden by the cube: {p:?}"
        );
        // Elsewhere along the edge it is still there.
        assert!(img.pixel(S / 2, (S as f32 * 0.5 + px_per_unit) as u32 + 2)[1] > 200);

        // A masked sphere: the cut-out decides. Fully cut away: no outline.
        let radius = ((1.0f32 / 15.0).sqrt() / 0.4f32.tan() * S as f32 * 0.5) as u32;
        let ring_at = |img: &Image| img.pixel(S / 2 + radius + 2, S / 2)[1];
        let masked = |alpha: f32| MaterialParams {
            alpha_mode: AlphaMode::Mask(0.5),
            base_color: Vec4::new(0.0, 0.0, 0.0, alpha),
            stylized: outline,
            ..emissive(Vec3::new(0.8, 0.0, 0.0))
        };
        assert!(ring_at(&shot(&[draw(sphere, masked(1.0), Mat4::IDENTITY, false)])) > 200);
        assert!(ring_at(&shot(&[draw(sphere, masked(0.2), Mat4::IDENTITY, false)])) < 20);
        // Blended: outlined where it is visible at all, not where it is fully transparent.
        let blended = |alpha: f32| MaterialParams {
            alpha_mode: AlphaMode::Blend,
            base_color: Vec4::new(0.0, 0.0, 0.0, alpha),
            stylized: outline,
            ..emissive(Vec3::new(0.8, 0.0, 0.0))
        };
        let img = shot(&[draw(sphere, blended(0.5), Mat4::IDENTITY, false)]);
        assert!(ring_at(&img) > 200, "{samples}x: blended ring");
        assert!(
            img.pixel(S / 2, S / 2)[1] < 20,
            "{samples}x: not inside the glass"
        );
        assert!(ring_at(&shot(&[draw(sphere, blended(0.0), Mat4::IDENTITY, false)])) < 20);
    }
}
