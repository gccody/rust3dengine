//! GPU tests of custom material shaders: the hooks change what is drawn (surface colour,
//! vertex displacement with culling margin, light response), non-finite results fall back to
//! the material, the five presets render in every pass (shadows, MSAA, outlines,
//! transparency), the triplanar preset projects every texture with the material's factors,
//! and destroyed shaders fall back to the built-in shading. Every test skips
//! without a GPU adapter.

mod common;

use common::{Image, draw, gray, plain_settings, project, render, setup};
use ember_renderer::custom_shader::{self, PRESETS};
use ember_renderer::glam::{Mat4, Vec2, Vec3, Vec4};
use ember_renderer::{
    AlphaMode, CameraDesc, CustomShading, DirectionalLightDesc, FrameDesc, GpuContext,
    MaterialParams, MeshData, MeshHandle, RenderSettings, Renderer, Tonemapper,
};

const W: u32 = 96;
const H: u32 = 96;

/// Black background and no ambient light: only emission and the given lights show.
fn dark() -> RenderSettings {
    let mut s = plain_settings();
    s.show_skybox = false;
    s.clear_color = Vec3::ZERO;
    s.ibl_intensity = 0.0;
    s.tonemapper = Tonemapper::None;
    s.fxaa = false;
    s
}

fn camera() -> CameraDesc {
    CameraDesc::look_at(Vec3::new(0.0, 0.0, 6.0), Vec3::ZERO, 0.8, 0.1, 50.0)
}

fn sun() -> DirectionalLightDesc {
    DirectionalLightDesc {
        direction: Vec3::new(0.3, -0.5, -1.0),
        color: Vec3::ONE,
        intensity: 3.0,
        cast_shadows: true,
        ..Default::default()
    }
}

fn sphere(renderer: &mut Renderer, ctx: &GpuContext) -> MeshHandle {
    renderer.create_mesh(ctx, &MeshData::uv_sphere(1.0, 32, 16))
}

/// Compiles and uploads a shader, returning it with its default parameters.
fn shading(renderer: &mut Renderer, ctx: &GpuContext, source: &str) -> CustomShading {
    let compiled = custom_shader::compile(source).expect("shader compiles");
    let params = compiled.info().pack(|_| None);
    let shader = renderer
        .create_custom_shader(ctx, &compiled)
        .expect("GPU accepts the shader");
    CustomShading::new(shader, params)
}

fn with_custom(mut material: MaterialParams, custom: CustomShading) -> MaterialParams {
    material.custom = Some(custom);
    material
}

fn frame_of<'a>(
    draws: &'a [ember_renderer::DrawItem],
    settings: &'a RenderSettings,
) -> FrameDesc<'a> {
    FrameDesc {
        draws,
        ..FrameDesc::new(camera(), settings)
    }
}

fn max_difference(a: &Image, b: &Image) -> u8 {
    a.pixels
        .iter()
        .zip(&b.pixels)
        .map(|(x, y)| x.abs_diff(*y))
        .max()
        .unwrap_or(0)
}

const RED_SURFACE: &str = "\
// @param glow: color = 1.0, 0.0, 0.0 Glow
fn surface(input: SurfaceInput, s: Surface) -> Surface {
    var out = s;
    out.emissive = input.params.glow;
    return out;
}
";

#[test]
fn surface_hook_changes_the_pixels_and_params_reach_the_shader() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let mesh = sphere(&mut renderer, &ctx);
    let custom = shading(&mut renderer, &ctx, RED_SURFACE);
    let settings = dark();
    let centre = project(&camera(), W, H, Vec3::ZERO);

    let draws = [draw(
        mesh,
        with_custom(gray(0.5, 0.5), custom),
        Mat4::IDENTITY,
        false,
    )];
    let img = render(&mut renderer, &ctx, &frame_of(&draws, &settings), W, H);
    let [r, g, b, _] = img.pixel(centre.0, centre.1);
    assert!(
        r > 200 && g < 20 && b < 20,
        "red emission expected, got {r} {g} {b}"
    );

    // The material's parameters override the declared default.
    let mut blue = custom;
    blue.params[0] = Vec4::new(0.0, 0.0, 1.0, 0.0);
    let draws = [draw(
        mesh,
        with_custom(gray(0.5, 0.5), blue),
        Mat4::IDENTITY,
        false,
    )];
    let img = render(&mut renderer, &ctx, &frame_of(&draws, &settings), W, H);
    let [r, g, b, _] = img.pixel(centre.0, centre.1);
    assert!(
        b > 200 && r < 20 && g < 20,
        "blue emission expected, got {r} {g} {b}"
    );

    // Non-finite parameters never reach the GPU.
    let mut broken = custom;
    broken.params[0] = Vec4::new(f32::NAN, 1.0e9, f32::INFINITY, 0.0);
    let draws = [draw(
        mesh,
        with_custom(gray(0.5, 0.5), broken),
        Mat4::IDENTITY,
        false,
    )];
    let img = render(&mut renderer, &ctx, &frame_of(&draws, &settings), W, H);
    let [r, g, b, _] = img.pixel(centre.0, centre.1);
    // Non-finite values become 0 and huge ones are clamped: green, not a poisoned image.
    assert!(
        g > 200 && r < 20 && b < 20,
        "sanitised parameters, got {r} {g} {b}"
    );
}

#[test]
fn vertex_hook_moves_geometry_and_culling_honours_the_margin() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let mesh = sphere(&mut renderer, &ctx);
    let source = "\
// @bounds 3
// @param shift: float = 2.5
fn vertex(input: VertexInput) -> vec3<f32> {
    // Material textures are readable in the vertex stage (white without a texture).
    let weight = sample_material_level(SLOT_BASE_COLOR, input.uv, 0.0).a;
    return input.position + vec3<f32>(input.params.shift * weight, 0.0, 0.0);
}
fn surface(input: SurfaceInput, s: Surface) -> Surface {
    var out = s;
    out.emissive = vec3<f32>(1.0);
    return out;
}
";
    let custom = shading(&mut renderer, &ctx, source);
    let settings = dark();
    let cam = camera();
    // The sphere sits left of the view (its own bounds are outside the frustum); the hook
    // moves it into view, so the draw must not be culled.
    let origin = Vec3::new(-4.5, 0.0, 0.0);
    let draws = [draw(
        mesh,
        with_custom(gray(0.5, 0.5), custom),
        Mat4::from_translation(origin),
        false,
    )];
    let img = render(&mut renderer, &ctx, &frame_of(&draws, &settings), W, H);
    assert_eq!(renderer.custom_shader_error(custom.shader), None);
    let moved = project(&cam, W, H, origin + Vec3::new(2.5, 0.0, 0.0));
    assert!(
        img.luma(moved.0, moved.1) > 200.0,
        "the displaced sphere is drawn where the hook moved it"
    );
}

#[test]
fn light_hook_replaces_the_light_response() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let mesh = sphere(&mut renderer, &ctx);
    let source = "\
fn light(input: LightInput, s: Surface) -> vec3<f32> {
    return vec3<f32>(0.0, 1.0, 0.0) * input.color;
}
";
    let custom = shading(&mut renderer, &ctx, source);
    let settings = dark();
    let lights = [DirectionalLightDesc {
        direction: Vec3::new(0.0, 0.0, -1.0),
        color: Vec3::ONE,
        intensity: 1.0,
        cast_shadows: false,
        ..Default::default()
    }];
    let draws = [draw(
        mesh,
        with_custom(gray(0.8, 0.5), custom),
        Mat4::IDENTITY,
        false,
    )];
    let frame = FrameDesc {
        sun: lights.first().copied(),
        ..frame_of(&draws, &settings)
    };
    let img = render(&mut renderer, &ctx, &frame, W, H);
    let c = project(&camera(), W, H, Vec3::ZERO);
    let [r, g, b, _] = img.pixel(c.0, c.1);
    assert!(
        g > 200 && r < 20 && b < 20,
        "flat green light, got {r} {g} {b}"
    );
}

#[test]
fn non_finite_hook_results_fall_back_to_the_material() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let mesh = sphere(&mut renderer, &ctx);
    let settings = dark();
    let lights = [sun()];
    let material = gray(0.6, 0.5);
    let centre = project(&camera(), W, H, Vec3::ZERO);
    let render_with = |renderer: &mut Renderer, custom: Option<CustomShading>| {
        let mut m = material;
        m.custom = custom;
        let draws = [draw(mesh, m, Mat4::IDENTITY, false)];
        render(
            renderer,
            &ctx,
            &FrameDesc {
                sun: lights.first().copied(),
                ..frame_of(&draws, &settings)
            },
            W,
            H,
        )
    };
    let reference = render_with(&mut renderer, None);
    assert!(reference.luma(centre.0, centre.1) > 20.0, "lit reference");
    // A real NaN and infinity made at run time (`x / x` would be folded to 1 by the GPU
    // compiler, and constants are rejected by validation).
    let vertex_and_surface = "\
// @param zero: float = 0.0
// The bits of a NaN or an infinity, as a float (`zero` keeps it a run-time value).
fn bad(bits: u32, zero: f32) -> f32 {
    return bitcast<f32>(bits + u32(zero));
}
fn vertex(input: VertexInput) -> vec3<f32> {
    let z = input.params.zero;
    return vec3<f32>(bad(0x7fc00000u, z), input.position.y, bad(0x7f800000u, z));
}
fn surface(input: SurfaceInput, s: Surface) -> Surface {
    var out = s;
    let z = input.params.zero;
    let nan = bad(0x7fc00000u, z);
    out.base_color = vec3<f32>(nan);
    out.alpha = nan;
    out.metallic = nan;
    out.roughness = bad(0x7f800000u, z);
    out.normal = vec3<f32>(nan, 0.0, 1.0);
    out.emissive = vec3<f32>(bad(0xff800000u, z));
    out.occlusion = nan;
    return out;
}
";
    let custom = shading(&mut renderer, &ctx, vertex_and_surface);
    let img = render_with(&mut renderer, Some(custom));
    assert!(
        max_difference(&img, &reference) <= 2,
        "non-finite vertex and surface results fall back to the material's own values"
    );
    let light = "\
// @param zero: float = 0.0
fn light(input: LightInput, s: Surface) -> vec3<f32> {
    let nan = bitcast<f32>(0x7fc00000u + u32(input.params.zero));
    return vec3<f32>(nan, 1.0 / input.params.zero, 1.0);
}
";
    let custom = shading(&mut renderer, &ctx, light);
    let img = render_with(&mut renderer, Some(custom));
    let [r, g, b, _] = img.pixel(centre.0, centre.1);
    assert!(
        r < 5 && g < 5 && b < 5,
        "a light result with NaN or infinity is dropped, got {r} {g} {b}"
    );
}

#[test]
fn presets_render_in_every_pass() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let mesh = sphere(&mut renderer, &ctx);
    let floor = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::splat(12.0), 0));
    let mut settings = dark();
    settings.shadows.enabled = true;
    settings.ibl_intensity = 0.3;
    let lights = [sun()];
    let floor_transform = Mat4::from_translation(Vec3::new(0.0, -1.0, 0.0));
    let builtin = {
        let draws = [
            draw(mesh, gray(0.7, 0.5), Mat4::IDENTITY, true),
            draw(floor, gray(0.5, 0.8), floor_transform, false),
        ];
        render(
            &mut renderer,
            &ctx,
            &FrameDesc {
                sun: lights.first().copied(),
                time: 1.3,
                ..frame_of(&draws, &settings)
            },
            W,
            H,
        )
    };
    for samples in [1, 4] {
        settings.msaa_samples = samples;
        for preset in PRESETS {
            let mut custom = shading(&mut renderer, &ctx, preset.source);
            let info = custom_shader::compile(preset.source)
                .expect("preset compiles")
                .info()
                .clone();
            if let Some(p) = info.param("amount") {
                custom.params = info.pack(|q| (q.name == p.name).then_some(Vec4::splat(0.5)));
            }
            let mut opaque = with_custom(gray(0.7, 0.5), custom);
            if info.alpha_clip {
                opaque.alpha_mode = AlphaMode::Mask(0.5);
            }
            opaque.stylized.outline_width = 0.03;
            let mut blended = with_custom(gray(0.7, 0.5), custom);
            blended.alpha_mode = AlphaMode::Blend;
            blended.base_color.w = 0.5;
            let draws = [
                draw(mesh, opaque, Mat4::IDENTITY, true),
                draw(
                    mesh,
                    blended,
                    Mat4::from_translation(Vec3::new(1.8, 0.0, 0.5)),
                    false,
                ),
                draw(floor, gray(0.5, 0.8), floor_transform, false),
            ];
            let img = render(
                &mut renderer,
                &ctx,
                &FrameDesc {
                    sun: lights.first().copied(),
                    time: 1.3,
                    ..frame_of(&draws, &settings)
                },
                W,
                H,
            );
            img.save(&format!("custom_preset_{}_{samples}x", preset.id));
            assert!(
                img.total_luma() > 0.0,
                "preset {} renders something",
                preset.id
            );
            if samples == 1 {
                assert!(
                    max_difference(&img, &builtin) > 10,
                    "preset {} changes the image",
                    preset.id
                );
            }
            assert!(renderer.custom_shader_error(custom.shader).is_none());
            assert!(renderer.destroy_custom_shader(custom.shader));
        }
    }
    assert_eq!(renderer.custom_shader_count(), 0);
}

#[test]
fn dissolve_amount_removes_the_surface() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let mesh = sphere(&mut renderer, &ctx);
    let preset = custom_shader::preset("dissolve").expect("dissolve preset");
    let custom = shading(&mut renderer, &ctx, preset.source);
    let info = custom_shader::parse_info(preset.source).expect("dissolve header");
    let settings = dark();
    let lights = [sun()];
    let c = project(&camera(), W, H, Vec3::ZERO);
    let mut luma_at = |amount: f32| {
        let mut material = with_custom(gray(0.9, 0.5), custom);
        material.alpha_mode = AlphaMode::Mask(0.5);
        if let Some(shading) = material.custom.as_mut() {
            shading.params = info.pack(|p| (p.name == "amount").then_some(Vec4::splat(amount)));
        }
        let draws = [draw(mesh, material, Mat4::IDENTITY, false)];
        let img = render(
            &mut renderer,
            &ctx,
            &FrameDesc {
                sun: lights.first().copied(),
                ..frame_of(&draws, &settings)
            },
            W,
            H,
        );
        img.mean_luma(c.0, c.1, 2)
    };
    assert!(luma_at(0.0) > 20.0, "whole at amount 0");
    assert!(luma_at(1.0) < 1.0, "gone at amount 1");
}

#[test]
fn destroyed_and_stale_shaders_render_builtin() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let mesh = sphere(&mut renderer, &ctx);
    let custom = shading(&mut renderer, &ctx, RED_SURFACE);
    let settings = dark();
    let lights = [sun()];
    let plain = [draw(mesh, gray(0.6, 0.5), Mat4::IDENTITY, false)];
    let reference = render(
        &mut renderer,
        &ctx,
        &FrameDesc {
            sun: lights.first().copied(),
            ..frame_of(&plain, &settings)
        },
        W,
        H,
    );
    assert!(renderer.destroy_custom_shader(custom.shader));
    assert!(
        !renderer.destroy_custom_shader(custom.shader),
        "double destroy"
    );
    assert!(renderer.custom_shader_info(custom.shader).is_none());
    // A new shader reuses the slot; the stale handle must not pick it up.
    let other = shading(&mut renderer, &ctx, RED_SURFACE);
    assert_ne!(other.shader, custom.shader);
    let stale = [draw(
        mesh,
        with_custom(gray(0.6, 0.5), custom),
        Mat4::IDENTITY,
        false,
    )];
    let img = render(
        &mut renderer,
        &ctx,
        &FrameDesc {
            sun: lights.first().copied(),
            ..frame_of(&stale, &settings)
        },
        W,
        H,
    );
    assert_eq!(max_difference(&img, &reference), 0);
}

#[test]
fn masked_prepass_sees_the_real_facing() {
    // Regression: the masked prepass and shadow passes called the surface hook with
    // `front_facing` always true. A double-sided wall showing its back, whose hook cuts
    // back faces away, then wrote depth in the prepass although the colour pass discarded
    // it, hiding everything behind it.
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let wall = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::splat(3.0), 0));
    let ball = sphere(&mut renderer, &ctx);
    let custom = shading(
        &mut renderer,
        &ctx,
        "fn surface(input: SurfaceInput, s: Surface) -> Surface {\n    var o = s;\n    o.alpha = select(0.0, 1.0, input.front_facing);\n    return o;\n}\n",
    );
    let mut material = with_custom(gray(0.9, 0.5), custom);
    material.alpha_mode = AlphaMode::Mask(0.5);
    material.double_sided = true;
    // The plane's normal (+Y) turned to -Z: its back faces the camera.
    let wall_at = Mat4::from_translation(Vec3::new(0.0, 0.0, 1.5))
        * Mat4::from_rotation_x(-std::f32::consts::FRAC_PI_2);
    let red = MaterialParams::color(Vec4::new(1.0, 0.0, 0.0, 1.0), 0.0, 0.5);
    let draws = [
        draw(wall, material, wall_at, false),
        draw(
            ball,
            red,
            Mat4::from_translation(Vec3::new(0.0, 0.0, -1.0)),
            false,
        ),
    ];
    let settings = dark();
    let img = render(
        &mut renderer,
        &ctx,
        &FrameDesc {
            sun: Some(sun()),
            ..frame_of(&draws, &settings)
        },
        W,
        H,
    );
    img.save("custom_masked_backface");
    let (x, y) = project(&camera(), W, H, Vec3::new(0.0, 0.0, 0.0));
    let p = img.pixel(x, y);
    assert!(
        p[0] > 40 && p[1] < p[0] / 2,
        "the ball behind the cut-away wall: {p:?}"
    );
}

#[test]
fn pipelines_build_on_workers_and_readbacks_wait_for_them() {
    use ember_renderer::wgpu;
    // Custom pipelines are built by worker threads (a large shader's driver compile must
    // not stall frames): creating a shader prewarms its rigid set, live frames start the
    // sets they miss and hide those draws meanwhile, and read-back frames wait, so the very
    // first screenshot already shows the custom look.
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let mesh = sphere(&mut renderer, &ctx);
    let custom = shading(&mut renderer, &ctx, RED_SURFACE);
    assert!(
        renderer.custom_shader_builds_pending() > 0
            || renderer.custom_shader_ready(custom.shader, false, 1),
        "creating a shader prewarms its rigid single-sample pipelines"
    );
    renderer.wait_for_custom_shaders();
    assert_eq!(renderer.custom_shader_builds_pending(), 0);
    assert!(renderer.custom_shader_ready(custom.shader, false, 1));
    assert!(!renderer.custom_shader_ready(custom.shader, false, 4));

    // A live frame at 4x MSAA starts the missing set without waiting for it.
    let mut settings = dark();
    settings.msaa_samples = 4;
    let draws = [draw(
        mesh,
        with_custom(gray(0.5, 0.5), custom),
        Mat4::IDENTITY,
        false,
    )];
    let target = ctx.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("live target"),
        size: wgpu::Extent3d {
            width: W,
            height: H,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: renderer.output_format(),
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    renderer.render(&ctx, &frame_of(&draws, &settings), &view, W, H);
    assert!(
        renderer.custom_shader_builds_pending() > 0
            || renderer.custom_shader_ready(custom.shader, false, 4),
        "the live frame started the 4x set"
    );

    // A fresh shader read back at once (no wait in between) is drawn custom.
    let fresh = shading(&mut renderer, &ctx, RED_SURFACE);
    let draws = [draw(
        mesh,
        with_custom(gray(0.5, 0.5), fresh),
        Mat4::IDENTITY,
        false,
    )];
    let img = render(&mut renderer, &ctx, &frame_of(&draws, &settings), W, H);
    let centre = project(&camera(), W, H, Vec3::ZERO);
    let [r, g, b, _] = img.pixel(centre.0, centre.1);
    assert!(
        r > 200 && g < 20 && b < 20,
        "the first readback waits for the custom pipelines, got {r} {g} {b}"
    );
    assert!(renderer.custom_shader_ready(fresh.shader, false, 4));
    // Destroying a shader while its build runs discards the build.
    let doomed = shading(&mut renderer, &ctx, RED_SURFACE);
    assert!(renderer.destroy_custom_shader(doomed.shader));
    renderer.wait_for_custom_shaders();
    assert!(!renderer.custom_shader_ready(doomed.shader, false, 4));
    assert_eq!(renderer.custom_shader_error(doomed.shader), None);
}

#[test]
fn debug_views_show_the_vertex_displacement() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let mesh = sphere(&mut renderer, &ctx);
    let source = "\
// @bounds 3
fn vertex(input: VertexInput) -> vec3<f32> {
    // Reads the material in the vertex stage: the debug pipelines bind it too.
    let weight = sample_material_level(SLOT_BASE_COLOR, input.uv, 0.0).a;
    return input.position + vec3<f32>(2.5 * weight, 0.0, 0.0);
}
";
    let custom = shading(&mut renderer, &ctx, source);
    let settings = dark();
    let origin = Vec3::new(-1.25, 0.0, 0.0);
    let draws = [draw(
        mesh,
        with_custom(gray(0.5, 0.5), custom),
        Mat4::from_translation(origin),
        false,
    )];
    let undisplaced = project(&camera(), W, H, origin - Vec3::new(0.8, 0.0, 0.0));
    let displaced = project(&camera(), W, H, origin + Vec3::new(2.5, 0.0, 0.0));
    for view in [
        ember_renderer::DebugView::Overdraw,
        ember_renderer::DebugView::Wireframe,
    ] {
        let frame = FrameDesc {
            debug_view: view,
            ..frame_of(&draws, &settings)
        };
        let img = render(&mut renderer, &ctx, &frame, W, H);
        img.save(&format!("custom_debug_{view:?}"));
        let window = |(x, y): (u32, u32)| img.mean_luma(x, y, 4);
        assert!(
            window(displaced) > 5.0,
            "{view:?}: drawn where the hook moved it ({})",
            window(displaced)
        );
        assert!(
            window(undisplaced) < 1.0,
            "{view:?}: not where the mesh sits undisplaced ({})",
            window(undisplaced)
        );
    }
    assert_eq!(renderer.custom_shader_error(custom.shader), None);
}

#[test]
fn endless_loops_end_after_the_iteration_bound() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let mesh = sphere(&mut renderer, &ctx);
    // A loop that never breaks by itself: the bound stops it after MAX_LOOP_ITERATIONS
    // iterations, which add up to an emission of 1.024.
    let source = "\
fn surface(input: SurfaceInput, s: Surface) -> Surface {
    var out = s;
    out.emissive = vec3<f32>(0.0);
    loop {
        out.emissive += vec3<f32>(0.001, 0.0, 0.0);
    }
    return out;
}
";
    assert_eq!(custom_shader::MAX_LOOP_ITERATIONS, 1024);
    let custom = shading(&mut renderer, &ctx, source);
    let settings = dark();
    let draws = [draw(
        mesh,
        with_custom(gray(0.0, 0.5), custom),
        Mat4::IDENTITY,
        false,
    )];
    let img = render(&mut renderer, &ctx, &frame_of(&draws, &settings), W, H);
    assert_eq!(renderer.custom_shader_error(custom.shader), None);
    let c = project(&camera(), W, H, Vec3::ZERO);
    let [r, g, b, _] = img.pixel(c.0, c.1);
    assert!(r > 240 && g < 10 && b < 10, "{r} {g} {b}");
}

/// A shader with a colour and a normal-map texture of its own: emits the colour texture,
/// darkened by the normal map's tilt (flat: full colour), and grows the mesh by half a
/// unit where the colour has no red (sampled in the vertex stage).
const TEXTURED: &str = "\
// @texture tint: color Tint
// @texture bump: normal Bump
// @bounds 0.5
fn vertex(input: VertexInput) -> vec3<f32> {
    let red = sample_texture_level(TEXTURE_TINT, input.uv, 0.0).r;
    return input.position + input.normal * (1.0 - red) * 0.5;
}
fn surface(input: SurfaceInput, s: Surface) -> Surface {
    var out = s;
    let n = unpack_normal_map(sample_texture(TEXTURE_BUMP, input.uv));
    out.emissive = sample_texture(TEXTURE_TINT, input.uv).rgb * (1.0 - abs(n.x));
    return out;
}
";

/// A 2×2 image of one colour.
fn solid(rgba: [u8; 4]) -> ember_renderer::image_data::Rgba8Image {
    ember_renderer::image_data::Rgba8Image {
        width: 2,
        height: 2,
        pixels: rgba.repeat(4),
    }
}

/// Renders a sphere with [`TEXTURED`] given its texture slots (with a shadow-casting sun
/// when `shadows`); returns the centre pixel and one at 1.25 units from it.
fn textured_pixels(
    renderer: &mut Renderer,
    ctx: &GpuContext,
    textures: [Option<ember_renderer::TextureHandle>; 2],
    shadows: bool,
) -> ([u8; 4], [u8; 4]) {
    let mesh = sphere(renderer, ctx);
    let mut custom = shading(renderer, ctx, TEXTURED);
    custom.textures[..2].copy_from_slice(&textures);
    let mut settings = dark();
    settings.shadows.enabled = shadows;
    let draws = [draw(
        mesh,
        with_custom(gray(0.5, 0.5), custom),
        Mat4::IDENTITY,
        shadows,
    )];
    let frame = FrameDesc {
        sun: shadows.then(sun),
        ..frame_of(&draws, &settings)
    };
    let img = render(renderer, ctx, &frame, W, H);
    let centre = project(&camera(), W, H, Vec3::ZERO);
    let rim = project(&camera(), W, H, Vec3::new(1.25, 0.0, 0.0));
    (img.pixel(centre.0, centre.1), img.pixel(rim.0, rim.1))
}

fn textured_centre(
    renderer: &mut Renderer,
    ctx: &GpuContext,
    textures: [Option<ember_renderer::TextureHandle>; 2],
) -> [u8; 4] {
    textured_pixels(renderer, ctx, textures, false).0
}

#[test]
fn shader_textures_are_sampled_and_unassigned_ones_read_their_fallback() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    // The context asks for the slots wherever the adapter offers them.
    let offered = ctx.adapter.limits().max_sampled_textures_per_shader_stage;
    assert_eq!(
        renderer.shader_textures_supported(),
        offered >= custom_shader::SHADER_TEXTURE_LIMIT
    );
    if !renderer.shader_textures_supported() {
        eprintln!("skipping: this adapter has no sampled-texture slots for shader textures");
        return;
    }
    let options = ember_renderer::TextureOptions::new(true);
    let green = renderer
        .create_texture_image_with(&ctx, solid([0, 255, 0, 255]), &options)
        .unwrap();
    let tilted = renderer
        .create_texture_image_with(
            &ctx,
            solid([255, 128, 255, 255]),
            &ember_renderer::TextureOptions::new(false),
        )
        .unwrap();

    // Unassigned: white colour, flat normal.
    let [r, g, b, _] = textured_centre(&mut renderer, &ctx, [None, None]);
    assert!(
        r > 240 && g > 240 && b > 240,
        "white expected, got {r} {g} {b}"
    );
    // The colour texture reaches the shader.
    let [r, g, b, _] = textured_centre(&mut renderer, &ctx, [Some(green), None]);
    assert!(
        g > 240 && r < 10 && b < 10,
        "green expected, got {r} {g} {b}"
    );
    // So does the normal map (tilted fully along x: no emission).
    let [r, g, b, _] = textured_centre(&mut renderer, &ctx, [Some(green), Some(tilted)]);
    assert!(
        r < 10 && g < 10 && b < 10,
        "black expected, got {r} {g} {b}"
    );
    // The vertex stage samples them too (no red: the sphere grows past 1.25 units), and
    // the shadow pass binds them (its pipelines use the textured layout as well).
    let (_, [r, g, b, _]) = textured_pixels(&mut renderer, &ctx, [None, None], true);
    assert!(
        r < 10 && g < 10 && b < 10,
        "white tint: no growth, got {r} {g} {b}"
    );
    let (centre, [r, g, b, _]) = textured_pixels(&mut renderer, &ctx, [Some(green), None], true);
    // (The sun adds its grey reflection to the green emission.)
    assert!(
        g > 240 && r < 200 && b < 200,
        "grown green rim, got {r} {g} {b}"
    );
    assert!(centre[1] > 240, "lit centre, got {centre:?}");
    // A destroyed texture reads the fallback again.
    renderer.destroy_texture(green);
    let [r, g, b, _] = textured_centre(&mut renderer, &ctx, [Some(green), None]);
    assert!(
        r > 240 && g > 240 && b > 240,
        "white expected, got {r} {g} {b}"
    );
}

#[test]
fn shader_textures_fall_back_on_devices_without_the_slots() {
    let Some((ctx, _)) = setup() else {
        return;
    };
    // A device on the same adapter with WebGPU's 16 sampled textures per stage.
    let mut limits = GpuContext::required_limits(&ctx.adapter);
    limits.max_sampled_textures_per_shader_stage = 16;
    let Ok((device, queue)) =
        pollster::block_on(ctx.adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("16-texture device"),
            required_limits: limits,
            ..Default::default()
        }))
    else {
        eprintln!("skipping: no second device");
        return;
    };
    let small = GpuContext::from_parts(ctx.instance.clone(), ctx.adapter.clone(), device, queue);
    let mut renderer = Renderer::new(&small, common::FORMAT).unwrap();
    assert!(!renderer.shader_textures_supported());
    let green = renderer
        .create_texture_image_with(
            &small,
            solid([0, 255, 0, 255]),
            &ember_renderer::TextureOptions::new(true),
        )
        .unwrap();
    // The shader runs; its texture reads the fallback (white), not the assigned green.
    let [r, g, b, _] = textured_centre(&mut renderer, &small, [Some(green), None]);
    assert!(
        r > 240 && g > 240 && b > 240,
        "white expected, got {r} {g} {b}"
    );
    // Shaders without textures are unaffected.
    let mesh = sphere(&mut renderer, &small);
    let custom = shading(&mut renderer, &small, RED_SURFACE);
    let settings = dark();
    let draws = [draw(
        mesh,
        with_custom(gray(0.5, 0.5), custom),
        Mat4::IDENTITY,
        false,
    )];
    let centre = project(&camera(), W, H, Vec3::ZERO);
    let [r, g, b, _] =
        render(&mut renderer, &small, &frame_of(&draws, &settings), W, H).pixel(centre.0, centre.1);
    assert!(r > 200 && g < 20 && b < 20, "red expected, got {r} {g} {b}");
}

#[test]
fn triplanar_projects_the_emissive_texture_with_the_material_factors() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    // Every UV is (0, 0): sampled by UV the texture is one flat colour, so only a
    // projection by world position can draw the checker.
    let mut data = MeshData::uv_sphere(1.0, 32, 16);
    for v in &mut data.vertices {
        v.uv = [0.0, 0.0];
    }
    let mesh = renderer.create_mesh(&ctx, &data);
    // An 8x8 texture of 4x4 black and white squares.
    let checker: Vec<u8> = (0..64)
        .flat_map(|i| {
            let v = if (i % 8 / 4 + i / 32) % 2 == 0 {
                0
            } else {
                255
            };
            [v, v, v, 255]
        })
        .collect();
    let texture = renderer
        .create_texture_rgba8(&ctx, 8, 8, &checker, true)
        .unwrap();
    let preset = custom_shader::preset("triplanar").expect("triplanar preset");
    let mut custom = shading(&mut renderer, &ctx, preset.source);
    // Four repeats per metre: several squares across the middle of the sphere.
    let info = custom_shader::parse_info(preset.source).expect("triplanar header");
    custom.params = info.pack(|p| (p.name == "scale").then_some(Vec4::splat(4.0)));
    let settings = dark();
    let c = project(&camera(), W, H, Vec3::ZERO);
    let mut spread = |emissive: Vec3, triplanar: bool| {
        let mut material = gray(0.0, 1.0);
        material.emissive = emissive;
        material.emissive_strength = 1.0;
        material.emissive_texture = Some(texture);
        if triplanar {
            material.custom = Some(custom);
        }
        let draws = [draw(mesh, material, Mat4::IDENTITY, false)];
        let img = render(&mut renderer, &ctx, &frame_of(&draws, &settings), W, H);
        let lumas: Vec<f32> = (0..9)
            .flat_map(|j| (0..9).map(move |i| (i, j)))
            .map(|(i, j)| img.luma(c.0 - 8 + i * 2, c.1 - 8 + j * 2))
            .collect();
        let max = lumas.iter().copied().fold(0.0, f32::max);
        let min = lumas.iter().copied().fold(255.0, f32::min);
        (min, max)
    };
    let (min, max) = spread(Vec3::ONE, false);
    assert!(max - min < 2.0, "by UV the emission is flat: {min}..{max}");
    let (min, max) = spread(Vec3::ONE, true);
    assert!(
        max > 150.0 && min < 40.0,
        "triplanar draws the checker: {min}..{max}"
    );
    // The emissive factor still scales what the projection samples.
    let (_, max) = spread(Vec3::ZERO, true);
    assert!(max < 2.0, "no emissive factor, no glow: {max}");
}
