//! Custom material shaders from scene data to pixels and scripts: built-in presets, project
//! `.wgsl` files with hot reload, broken and hostile shaders (error material, reported
//! error with the line, recovery once fixed), shaders named by material assets, shader
//! textures loaded as their declared kind, and the Spark bindings with their error paths.
//! GPU parts skip without an adapter.

use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::glam::{Vec3, Vec4};
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{EntityId, Material, MeshRenderer, Primitive, Script, World};
use ember_runtime::render::SceneRenderer;
use ember_runtime::renderer::{CameraDesc, GpuContext, wgpu};
use ember_runtime::{LogLevel, Simulation};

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

fn write(dir: &Path, path: &str, text: &str) {
    let full = dir.join(path);
    std::fs::create_dir_all(full.parent().unwrap()).unwrap();
    std::fs::write(&full, text).unwrap();
}

/// Moves a file's modification time forward so change detection never depends on the
/// file system's timestamp resolution.
fn touch_later(dir: &Path, path: &str, seconds: u64) {
    let file = std::fs::File::options()
        .write(true)
        .open(dir.join(path))
        .unwrap();
    file.set_modified(SystemTime::now() + Duration::from_secs(seconds))
        .unwrap();
}

fn dark_settings() -> SceneSettings {
    let mut s = SceneSettings::default();
    let env = &mut s.environment;
    env.show_skybox = false;
    env.clear_color = Vec3::ZERO;
    env.ibl_intensity = 0.0;
    env.bloom.enabled = false;
    env.ssao.enabled = false;
    env.fxaa = false;
    env.tonemapping = ember_runtime::core::scene::Tonemapping::None;
    s
}

fn shoot(
    renderer: &mut SceneRenderer,
    ctx: &GpuContext,
    world: &World,
    assets: &dyn AssetSource,
) -> [u8; 4] {
    let camera = CameraDesc::look_at(Vec3::new(0.0, 0.0, 4.0), Vec3::ZERO, 0.6, 0.1, 50.0);
    let px = renderer
        .render_to_rgba(
            ctx,
            world,
            &dark_settings(),
            assets,
            camera,
            &[],
            &[],
            32,
            32,
        )
        .unwrap();
    let i = (16 * 32 + 16) * 4;
    [px[i], px[i + 1], px[i + 2], px[i + 3]]
}

fn cube_world(material: Material, asset: Option<&str>) -> World {
    let mut world = World::new();
    let id = world.spawn_named("Cube");
    world
        .insert(
            id,
            MeshRenderer {
                material_asset: asset.map(str::to_string),
                ..MeshRenderer::primitive(Primitive::Cube, material)
            },
        )
        .unwrap();
    world.update_global_transforms();
    world
}

fn shaded(shader: &str) -> Material {
    Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        shader: Some(shader.into()),
        ..Material::default()
    }
}

const GLOW: &str = "\
// @param glow: color = 1.0, 0.0, 0.0 Glow
fn surface(input: SurfaceInput, s: Surface) -> Surface {
    var out = s;
    out.emissive = input.params.glow;
    return out;
}
";

fn is_magenta(p: [u8; 4]) -> bool {
    p[0] > 200 && p[1] < 30 && p[2] > 200
}

#[test]
fn file_shaders_render_hot_reload_and_recover_from_errors() {
    let Some(ctx) = gpu() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let path = "shaders/glow.wgsl";
    write(dir.path(), path, GLOW);
    let assets = FsAssetSource::new(dir.path());
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();

    let world = cube_world(shaded(path), None);
    let red = shoot(&mut renderer, &ctx, &world, &assets);
    assert!(red[0] > 200 && red[1] < 20 && red[2] < 20, "{red:?}");
    assert!(renderer.take_errors().is_empty());
    assert!(matches!(renderer.shader_status(path), Some(Ok(_))));

    // Per-entity parameter values reach the shader.
    {
        let id = world.find_by_name("Cube").unwrap();
        let mut mr = world.get_mut::<MeshRenderer>(id).unwrap();
        mr.material
            .shader_params
            .insert("glow".into(), Vec4::new(0.0, 1.0, 0.0, 0.0));
    }
    let green = shoot(&mut renderer, &ctx, &world, &assets);
    assert!(green[1] > 200 && green[0] < 20, "{green:?}");

    // A broken edit: the error material, and the error names the file and line.
    write(
        dir.path(),
        path,
        "// a comment\nfn surface(input: SurfaceInput, s: Surface) -> Surface {\n    return s.nope;\n}\n",
    );
    touch_later(dir.path(), path, 5);
    let changed = renderer.reload_changed_assets(&assets);
    assert_eq!(changed, vec![path.to_string()]);
    let broken = shoot(&mut renderer, &ctx, &world, &assets);
    assert!(is_magenta(broken), "error material: {broken:?}");
    let errors = renderer.take_errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].starts_with("shaders/glow.wgsl:3:"), "{errors:?}");
    // Reported once, not every frame.
    shoot(&mut renderer, &ctx, &world, &assets);
    assert!(renderer.take_errors().is_empty());
    assert!(matches!(renderer.shader_status(path), Some(Err(_))));

    // Fixing the file brings the shader back.
    write(dir.path(), path, GLOW);
    touch_later(dir.path(), path, 10);
    renderer.reload_changed_assets(&assets);
    let fixed = shoot(&mut renderer, &ctx, &world, &assets);
    assert!(fixed[1] > 200 && fixed[0] < 20, "{fixed:?}");
}

#[test]
fn hostile_and_missing_shaders_show_the_error_material() {
    let Some(ctx) = gpu() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let hostile = [
        (
            // Loops are bounded; resetting the bound's counter is refused.
            "shaders/loop.wgsl",
            "fn surface(input: SurfaceInput, s: Surface) -> Surface {\n    var o = s;\n    loop { ember_loop_count = 0u; o.alpha = o.alpha + 1.0; }\n    return o;\n}\n",
        ),
        (
            "shaders/binding.wgsl",
            "@group(0) @binding(0) var<uniform> stolen: vec4<f32>;\nfn surface(input: SurfaceInput, s: Surface) -> Surface {\n    return s;\n}\n",
        ),
        (
            "shaders/internals.wgsl",
            "fn surface(input: SurfaceInput, s: Surface) -> Surface {\n    var o = s;\n    o.base_color = view.camera_pos.xyz;\n    return o;\n}\n",
        ),
        (
            "shaders/huge_array.wgsl",
            "fn surface(input: SurfaceInput, s: Surface) -> Surface {\n    var big: array<vec4<f32>, 100000>;\n    return s;\n}\n",
        ),
    ];
    for (path, text) in hostile {
        write(dir.path(), path, text);
    }
    let assets = FsAssetSource::new(dir.path());
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let references = hostile.iter().map(|(p, _)| *p).chain([
        "shaders/missing.wgsl",
        "builtin:nope",
        "../escape.wgsl",
    ]);
    for reference in references {
        let world = cube_world(shaded(reference), None);
        let pixel = shoot(&mut renderer, &ctx, &world, &assets);
        assert!(is_magenta(pixel), "{reference}: {pixel:?}");
        let errors = renderer.take_errors();
        assert_eq!(errors.len(), 1, "{reference}: {errors:?}");
    }
}

#[test]
fn presets_and_material_asset_shaders_render() {
    let Some(ctx) = gpu() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "materials/dissolved.material.ron",
        "(base_color: (1.0, 1.0, 1.0, 1.0), emissive: (1.0, 1.0, 1.0), shader: \"builtin:dissolve\", shader_params: {\"amount\": (1.0, 0.0, 0.0, 0.0)})",
    );
    let assets = FsAssetSource::new(dir.path());
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    for preset in ember_runtime::renderer::custom_shader::PRESETS {
        let mut material = shaded(&format!("builtin:{}", preset.id));
        material.emissive = Vec3::ONE;
        let world = cube_world(material, None);
        let pixel = shoot(&mut renderer, &ctx, &world, &assets);
        assert!(!is_magenta(pixel), "{}: {pixel:?}", preset.id);
        assert!(renderer.take_errors().is_empty(), "{}", preset.id);
    }
    // The asset's dissolve at amount 1 removes the cube (alpha clip turned on by the
    // shader); the entity's own value wins over the asset's.
    let world = cube_world(
        Material::default(),
        Some("materials/dissolved.material.ron"),
    );
    let gone = shoot(&mut renderer, &ctx, &world, &assets);
    assert!(gone[0] < 10 && gone[1] < 10 && gone[2] < 10, "{gone:?}");
    {
        let id = world.find_by_name("Cube").unwrap();
        let mut mr = world.get_mut::<MeshRenderer>(id).unwrap();
        mr.material
            .shader_params
            .insert("amount".into(), Vec4::ZERO);
    }
    let whole = shoot(&mut renderer, &ctx, &world, &assets);
    assert!(whole[0] > 200, "{whole:?}");
    assert!(renderer.take_errors().is_empty());
}

/// Emits its `glow` texture (unassigned: white).
const TEXTURED_GLOW: &str = "\
// @texture glow: color Glow
fn surface(input: SurfaceInput, s: Surface) -> Surface {
    var out = s;
    out.emissive = sample_texture(TEXTURE_GLOW, input.uv).rgb;
    return out;
}
";

/// A PNG of one colour.
fn png(rgba: [u8; 4]) -> Vec<u8> {
    ember_runtime::renderer::glb::encode_png(4, 4, &rgba.repeat(16)).unwrap()
}

#[test]
fn shader_textures_load_from_inline_materials_and_material_assets() {
    let Some(ctx) = gpu() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "shaders/glow.wgsl", TEXTURED_GLOW);
    std::fs::create_dir_all(dir.path().join("textures")).unwrap();
    std::fs::write(dir.path().join("textures/blue.png"), png([0, 0, 255, 255])).unwrap();
    write(
        dir.path(),
        "materials/blue.material.ron",
        "(shader: \"shaders/glow.wgsl\", shader_textures: {\"glow\": \"textures/blue.png\"})",
    );
    let assets = FsAssetSource::new(dir.path());
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    if !renderer.shader_textures_supported() {
        eprintln!("skipping: no sampled-texture slots for shader textures");
        return;
    }

    // Unassigned: white.
    let world = cube_world(shaded("shaders/glow.wgsl"), None);
    let white = shoot(&mut renderer, &ctx, &world, &assets);
    assert!(
        white[0] > 240 && white[1] > 240 && white[2] > 240,
        "{white:?}"
    );
    // Assigned on the entity.
    {
        let id = world.find_by_name("Cube").unwrap();
        let mut mr = world.get_mut::<MeshRenderer>(id).unwrap();
        mr.material
            .shader_textures
            .insert("glow".into(), "textures/blue.png".into());
    }
    let blue = shoot(&mut renderer, &ctx, &world, &assets);
    assert!(blue[2] > 240 && blue[0] < 10 && blue[1] < 10, "{blue:?}");
    assert!(renderer.take_errors().is_empty());
    // Assigned by a material asset.
    let world = cube_world(Material::default(), Some("materials/blue.material.ron"));
    let blue = shoot(&mut renderer, &ctx, &world, &assets);
    assert!(blue[2] > 240 && blue[0] < 10 && blue[1] < 10, "{blue:?}");
    assert!(renderer.take_errors().is_empty());
    // Scene loading, export baking and eviction know the texture and its use.
    let uses = ember_runtime::scene_manager::material_asset_textures(
        &assets,
        &["materials/blue.material.ron".to_string()].into(),
    );
    assert!(uses.contains(&(
        "textures/blue.png".to_string(),
        ember_runtime::core::import_settings::TextureUse::Color
    )));
}

fn run(source: &str, shader_file: Option<&str>) -> (Simulation, EntityId) {
    let mut w = World::new();
    let id = w.spawn_named("Ball");
    w.insert(
        id,
        MeshRenderer::primitive(Primitive::Sphere, Material::default()),
    )
    .unwrap();
    w.insert(id, Script::new("scripts/t.spk")).unwrap();
    let scene = SceneFile::from_world(&w, "Test", SceneSettings::default());
    let mut pak = PakWriter::new();
    pak.add("scripts/t.spk", source.as_bytes().to_vec())
        .unwrap();
    if let Some(text) = shader_file {
        pak.add("shaders/mine.wgsl", text.as_bytes().to_vec())
            .unwrap();
        pak.add("textures/a.png", png([255, 0, 0, 255])).unwrap();
    }
    let assets: Arc<dyn AssetSource> =
        Arc::new(PakAssetSource::from_bytes(pak.to_bytes()).unwrap());
    let mut sim = Simulation::new(
        &scene,
        assets,
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    sim.step_frames(2, 1.0 / 60.0);
    (sim, id)
}

fn errors(sim: &Simulation) -> Vec<String> {
    sim.state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Error)
        .map(|e| e.message.clone())
        .collect()
}

#[test]
fn scripts_set_shader_textures() {
    let src = r#"
fn on_start() {
    self.shader = "shaders/mine.wgsl"
    self.set_shader_texture("detail", "textures/a.png")
}
"#;
    let shader = "// @texture detail: color\nfn surface(input: SurfaceInput, s: Surface) -> Surface {\n    return s;\n}\n";
    let (sim, id) = run(src, Some(shader));
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
    let mr = sim.state.world.get::<MeshRenderer>(id).unwrap();
    assert_eq!(mr.material.shader_textures["detail"], "textures/a.png");
    drop(mr);
    for (body, expected) in [
        (
            "self.set_shader_texture(\"detial\", \"textures/a.png\")",
            "has no texture `detial` (it has: detail)",
        ),
        (
            "self.set_shader_texture(\"detail\", \"textures/missing.png\")",
            "texture `textures/missing.png` not found",
        ),
        (
            "self.set_shader_texture(\"detail\", \"../escape.png\")",
            "not a valid texture path",
        ),
    ] {
        let src =
            format!("fn on_start() {{\n    self.shader = \"shaders/mine.wgsl\"\n    {body}\n}}\n");
        let (sim, _) = run(&src, Some(shader));
        let errors = errors(&sim);
        assert!(
            errors.iter().any(|e| e.contains(expected)),
            "{body}: expected `{expected}` in {errors:?}"
        );
    }
}

#[test]
fn scripts_set_shaders_and_parameters() {
    let src = r#"
fn on_start() {
    self.shader = "shaders/mine.wgsl"
    self.set_shader_param("speed", 2.5)
    self.set_shader_vector("tint", vec3(0.1, 0.2, 0.3))
}
"#;
    let shader = "// @param speed: float = 1.0\n// @param tint: color = 1, 1, 1\nfn surface(input: SurfaceInput, s: Surface) -> Surface {\n    return s;\n}\n";
    let (sim, id) = run(src, Some(shader));
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
    let mr = sim.state.world.get::<MeshRenderer>(id).unwrap();
    assert_eq!(mr.material.shader.as_deref(), Some("shaders/mine.wgsl"));
    assert_eq!(mr.material.shader_params["speed"], Vec4::splat(2.5));
    assert_eq!(
        mr.material.shader_params["tint"],
        Vec4::new(0.1, 0.2, 0.3, 1.0)
    );
}

#[test]
fn shader_binding_errors_are_reported() {
    let cases = [
        (
            "self.set_shader_param(\"amount\", 1.0)",
            "has no custom shader",
        ),
        ("self.shader = \"builtin:nope\"", "unknown built-in shader"),
        (
            "self.shader = \"../outside.wgsl\"",
            "not a shader reference",
        ),
        ("self.shader = \"shaders/absent.wgsl\"", "not found"),
        (
            "self.shader = \"builtin:dissolve\"\n    self.set_shader_param(\"amout\", 1.0)",
            "has no parameter `amout`",
        ),
    ];
    for (body, expected) in cases {
        let src = format!("fn on_start() {{\n    {body}\n}}\n");
        let (sim, _) = run(&src, None);
        let errors = errors(&sim);
        assert!(
            errors.iter().any(|e| e.contains(expected)),
            "{body}: expected `{expected}` in {errors:?}"
        );
    }
    // Non-finite values never reach the material.
    let src = "fn on_start() {\n    self.shader = \"builtin:dissolve\"\n    self.set_shader_param(\"amount\", 1.0 / 0.0)\n}\n";
    let (sim, id) = run(src, None);
    assert!(!errors(&sim).is_empty());
    let mr = sim.state.world.get::<MeshRenderer>(id).unwrap();
    assert!(!mr.material.shader_params.contains_key("amount"));
}
