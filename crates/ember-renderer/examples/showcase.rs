//! Renders the renderer showcase scene to a PNG.
//!
//! ```text
//! cargo run -p ember-renderer --example showcase --release -- [output.png] [width] [height]
//! ```
//!
//! The scene exercises every major feature: the Poly Haven HDRI environment (IBL + skybox), a
//! grid of spheres with varying metalness/roughness, cascaded shadows from the sun, point
//! lights, SSAO, an emissive object with bloom, ACES tonemapping, the imported textured crate
//! GLB and debug lines.

use std::path::PathBuf;

use ember_renderer::glam::{Mat4, Quat, Vec2, Vec3, Vec4};
use ember_renderer::{
    AlphaMode, CameraDesc, DebugLine, DirectionalLightDesc, DrawItem, EnvironmentOptions,
    FrameDesc, GpuContext, MaterialParams, MeshData, PointLightDesc, RenderSettings, Renderer,
    wgpu,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let out = args
        .get(1)
        .map_or_else(|| PathBuf::from("showcase.png"), PathBuf::from);
    let width: u32 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1280);
    let height: u32 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(720);

    let ctx = GpuContext::new_headless()?;
    let mut renderer = Renderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb)?;
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/sandbox/assets");
    let hdr = std::fs::read(root.join("hdri/kloofendal_48d_partly_cloudy_puresky_1k.hdr"))?;
    // The directional light below represents the HDRI's sun, so clamp the sun out of the image
    // based lighting to avoid counting it twice (and to keep shadows dark).
    renderer.set_environment_hdr_with_options(
        &ctx,
        Some(&hdr),
        &EnvironmentOptions { max_radiance: 20.0 },
    )?;

    let sphere = renderer.create_mesh(&ctx, &MeshData::uv_sphere(0.5, 48, 24));
    let ground = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::splat(40.0), 4));
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let capsule = renderer.create_mesh(&ctx, &MeshData::capsule(0.35, 1.6, 32, 12));
    let cylinder = renderer.create_mesh(&ctx, &MeshData::cylinder(0.4, 1.2, 32));
    let cone = renderer.create_mesh(&ctx, &MeshData::cone(0.45, 1.0, 32));

    let crate_bytes = std::fs::read(root.join("models/textured_crate.glb"))?;
    let model = renderer.import_gltf(&ctx, &crate_bytes, &|_| None)?;
    let model_world = model.world_transforms();

    let mut draws = Vec::new();
    let mut add = |mesh, material, transform, cast_shadows| {
        draws.push(DrawItem {
            mesh,
            material,
            transform,
            cast_shadows,
            deform: None,
        });
    };
    add(
        ground,
        MaterialParams::color(Vec4::new(0.35, 0.35, 0.33, 1.0), 0.0, 0.85),
        Mat4::IDENTITY,
        false,
    );
    // Sphere grid: front row red dielectric, back row gold metal; roughness left to right.
    for i in 0..6 {
        let roughness = i as f32 / 5.0;
        let x = -3.75 + i as f32 * 1.5;
        add(
            sphere,
            MaterialParams::color(Vec4::new(0.8, 0.08, 0.06, 1.0), 0.0, roughness),
            Mat4::from_translation(Vec3::new(x, 0.5, 1.2)),
            true,
        );
        add(
            sphere,
            MaterialParams::color(Vec4::new(1.0, 0.77, 0.34, 1.0), 1.0, roughness),
            Mat4::from_translation(Vec3::new(x, 0.5, -0.3)),
            true,
        );
    }
    // Primitive shapes.
    add(
        capsule,
        MaterialParams::color(Vec4::new(0.15, 0.35, 0.8, 1.0), 0.0, 0.35),
        Mat4::from_translation(Vec3::new(-5.8, 0.8, 0.4)),
        true,
    );
    add(
        cylinder,
        MaterialParams::color(Vec4::new(0.9, 0.9, 0.9, 1.0), 1.0, 0.15),
        Mat4::from_translation(Vec3::new(-5.6, 0.6, -2.2)),
        true,
    );
    add(
        cone,
        MaterialParams::color(Vec4::new(0.2, 0.7, 0.3, 1.0), 0.0, 0.5),
        Mat4::from_translation(Vec3::new(6.0, 0.5, 0.2)),
        true,
    );
    add(
        cube,
        MaterialParams::color(Vec4::new(0.85, 0.85, 0.85, 1.0), 0.0, 0.6),
        Mat4::from_scale_rotation_translation(
            Vec3::new(1.2, 2.5, 1.2),
            Quat::from_rotation_y(0.4),
            Vec3::new(-2.5, 1.25, -3.6),
        ),
        true,
    );
    // Emissive orb (bloom).
    add(
        sphere,
        MaterialParams {
            base_color: Vec4::new(1.0, 0.5, 0.1, 1.0),
            emissive: Vec3::new(1.0, 0.45, 0.1),
            emissive_strength: 12.0,
            ..MaterialParams::color(Vec4::ONE, 0.0, 0.4)
        },
        Mat4::from_scale_rotation_translation(
            Vec3::splat(0.7),
            Quat::IDENTITY,
            Vec3::new(1.5, 1.9, -3.2),
        ),
        false,
    );
    // Transparency: a smoke plume of stacked, fading, alpha-blended spheres rising from
    // behind the spheres, a tinted glass pane and a glowing ghost.
    for i in 0..16 {
        let t = i as f32 / 15.0;
        let wobble = (t * 9.0).sin() * 0.35;
        let center = Vec3::new(-1.0 + wobble + t * 1.6, 0.4 + t * 4.2, -2.0 - t * 0.8);
        let shade = 0.55 + 0.25 * t;
        add(
            sphere,
            MaterialParams {
                base_color: Vec4::new(shade, shade, shade * 1.02, 0.42 * (1.0 - t * 0.85)),
                roughness: 1.0,
                alpha_mode: AlphaMode::Blend,
                ..MaterialParams::default()
            },
            Mat4::from_scale_rotation_translation(
                Vec3::splat(0.9 + t * 1.6),
                Quat::IDENTITY,
                center,
            ),
            true,
        );
    }
    add(
        cube,
        MaterialParams {
            base_color: Vec4::new(0.3, 0.6, 0.9, 0.3),
            metallic: 0.0,
            roughness: 0.05,
            alpha_mode: AlphaMode::Blend,
            ..MaterialParams::default()
        },
        Mat4::from_scale_rotation_translation(
            Vec3::new(1.6, 1.4, 0.05),
            Quat::from_rotation_y(0.3),
            Vec3::new(-4.3, 0.7, 2.3),
        ),
        true,
    );
    add(
        capsule,
        MaterialParams {
            base_color: Vec4::new(0.6, 0.9, 1.0, 0.25),
            emissive: Vec3::new(0.3, 0.8, 1.0),
            emissive_strength: 3.0,
            alpha_mode: AlphaMode::Blend,
            ..MaterialParams::default()
        },
        Mat4::from_translation(Vec3::new(2.4, 1.0, 2.2)),
        true,
    );
    // Imported crate stack.
    let placement =
        Mat4::from_rotation_translation(Quat::from_rotation_y(-0.5), Vec3::new(3.9, 0.0, 2.9));
    for (node, world) in model.nodes.iter().zip(&model_world) {
        for (mesh, material) in &node.primitives {
            add(*mesh, *material, placement * *world, true);
        }
    }

    let point_lights = [
        PointLightDesc {
            position: Vec3::new(1.5, 1.9, -3.2),
            color: Vec3::new(1.0, 0.5, 0.15),
            intensity: 8.0,
            range: 6.0,
        },
        PointLightDesc {
            position: Vec3::new(-4.5, 0.6, 2.5),
            color: Vec3::new(0.2, 0.5, 1.0),
            intensity: 3.0,
            range: 4.0,
        },
    ];

    // Debug lines: world axes at the origin (always visible) and a ground grid (depth tested).
    let mut lines = vec![
        DebugLine {
            a: Vec3::new(0.0, 0.01, 3.0),
            b: Vec3::new(1.0, 0.01, 3.0),
            color: Vec4::new(1.0, 0.1, 0.1, 1.0),
            depth_test: false,
        },
        DebugLine {
            a: Vec3::new(0.0, 0.01, 3.0),
            b: Vec3::new(0.0, 1.01, 3.0),
            color: Vec4::new(0.1, 1.0, 0.1, 1.0),
            depth_test: false,
        },
        DebugLine {
            a: Vec3::new(0.0, 0.01, 3.0),
            b: Vec3::new(0.0, 0.01, 4.0),
            color: Vec4::new(0.2, 0.4, 1.0, 1.0),
            depth_test: false,
        },
    ];
    for i in -4..=4 {
        let f = i as f32;
        let color = Vec4::new(1.0, 1.0, 1.0, 0.25);
        lines.push(DebugLine {
            a: Vec3::new(f, 0.005, 3.0),
            b: Vec3::new(f, 0.005, 5.0),
            color,
            depth_test: true,
        });
    }

    let mut settings = RenderSettings {
        exposure: 0.8,
        ..RenderSettings::default()
    };
    settings.bloom.intensity = 0.5;
    let camera = CameraDesc::look_at(
        Vec3::new(0.0, 3.4, 8.2),
        Vec3::new(0.0, 0.6, -0.6),
        50f32.to_radians(),
        0.1,
        200.0,
    );
    let frame = FrameDesc {
        camera,
        sun: Some(DirectionalLightDesc {
            direction: Vec3::new(-0.553, -0.743, -0.377),
            color: Vec3::new(1.0, 0.95, 0.88),
            intensity: 3.5,
            cast_shadows: true,
        }),
        point_lights: &point_lights,
        draws: &draws,
        debug_lines: &lines,
        settings: &settings,
        joint_matrices: &[],
        morph_weights: &[],
    };
    let start = std::time::Instant::now();
    let pixels = renderer.render_to_rgba(&ctx, &frame, width, height)?;
    eprintln!("rendered {width}x{height} in {:?}", start.elapsed());
    image::save_buffer(
        &out,
        &pixels,
        width,
        height,
        image::ExtendedColorType::Rgba8,
    )?;
    eprintln!("wrote {}", out.display());
    Ok(())
}
