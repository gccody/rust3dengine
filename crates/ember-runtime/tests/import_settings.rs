//! Import settings (`<asset>.import.ron`) reach every way assets are loaded: the
//! asynchronous scene loader decodes textures at their import size and parses models with
//! their geometry processing, model layouts include generated levels of detail (grouped
//! into a `Lod` when instantiated), clip libraries agree on the node count, and the
//! renderer reloads an asset whose settings change.

use std::path::Path;
use std::sync::{Arc, OnceLock};

use ember_runtime::asset_import::{ModelDetail, parse_model};
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::import_settings::{
    ModelImportSettings, NormalsImport, TextureImportSettings, TextureUse, settings_text,
};
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{Lod, MeshRenderer, World};
use ember_runtime::render::{instantiate_model, load_model_nodes};
use ember_runtime::renderer::GpuContext;
use ember_runtime::scene_manager::{DecodedAsset, prepare_scene};
use ember_runtime::texture_cache::TexturePixels;

/// One GPU device for the whole test binary, for speed (a device takes a few hundred
/// milliseconds to create). Per-test devices would be safe too: `GpuContext` serialises
/// device creation and teardown process-wide (`ember-renderer/tests/device_lifecycle.rs`).
fn gpu() -> Option<GpuContext> {
    static CTX: OnceLock<Option<GpuContext>> = OnceLock::new();
    CTX.get_or_init(|| match GpuContext::new_headless() {
        Ok(c) => Some(c),
        Err(e) => {
            eprintln!("no GPU adapter; skipping: {e}");
            None
        }
    })
    .clone()
}

/// Size of loaded texture pixels (compressed or not).
fn pixels_size(pixels: &TexturePixels) -> (u32, u32) {
    match pixels {
        TexturePixels::Rgba(image) => (image.width, image.height),
        TexturePixels::Compressed(t) => (t.width, t.height),
    }
}

fn write(dir: &Path, path: &str, bytes: &[u8]) {
    let full = dir.join(path);
    std::fs::create_dir_all(full.parent().unwrap()).unwrap();
    std::fs::write(full, bytes).unwrap();
}

fn png(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbaImage::from_fn(w, h, |x, y| {
        image::Rgba([(x % 256) as u8, (y % 256) as u8, 90, 255])
    });
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

const SCENE: &str = r#"(version: 2, entities: [
    (id: 1, mesh_renderer: (mesh: Primitive(Cube), material: (base_color_texture: Some("t/wall.png")))),
    (id: 2, mesh_renderer: (mesh: Gltf(path: "m/crate.glb", node: 0))),
])"#;

fn project() -> (tempfile::TempDir, Arc<dyn AssetSource>) {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "scenes/s.scene.ron", SCENE.as_bytes());
    write(dir.path(), "t/wall.png", &png(512, 256));
    write(
        dir.path(),
        "m/crate.glb",
        &ember_runtime::renderer::samples::crate_glb().unwrap(),
    );
    let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(dir.path()));
    (dir, assets)
}

fn settings_file<T: serde::Serialize>(dir: &Path, asset: &str, settings: &T) {
    let text = settings_text("test", settings).unwrap();
    write(dir, &format!("{asset}.import.ron"), text.as_bytes());
}

#[test]
fn asynchronous_loads_apply_texture_and_model_settings() {
    let (dir, assets) = project();
    settings_file(
        dir.path(),
        "t/wall.png",
        &TextureImportSettings {
            max_size: Some(128),
            mipmaps: false,
            ..TextureImportSettings::default()
        },
    );
    settings_file(
        dir.path(),
        "m/crate.glb",
        &ModelImportSettings {
            normals: NormalsImport::Flat,
            lod_count: 1,
            ..ModelImportSettings::default()
        },
    );
    let prepared = prepare_scene(&assets, "scenes/s.scene.ron", Some(10.0), &|_| {}).unwrap();
    assert!(prepared.warnings.is_empty(), "{:?}", prepared.warnings);
    let mut saw_texture = false;
    let mut saw_model = false;
    for d in &prepared.decoded {
        match d {
            DecodedAsset::Texture {
                path,
                pixels,
                options,
                ..
            } => {
                assert_eq!(path, "t/wall.png");
                assert_eq!(pixels_size(pixels), (128, 64));
                assert!(!options.mipmaps);
                // Without mipmaps (pixel art, UI) a texture stays exact.
                assert!(matches!(pixels, TexturePixels::Rgba(_)));
                saw_texture = true;
            }
            DecodedAsset::Model { path, scene, files } => {
                assert_eq!(path, "m/crate.glb");
                assert!(scene.nodes.iter().any(|n| n.name.ends_with("_LOD1")));
                // Flat normals: every triangle owns its corners.
                let mesh = &scene.meshes[0][0].mesh;
                assert_eq!(mesh.vertices.len(), mesh.indices.len());
                assert!(files.contains(&"m/crate.glb.import.ron".to_string()));
                saw_model = true;
            }
            DecodedAsset::Environment { .. } => {}
        }
    }
    assert!(saw_texture && saw_model);
}

#[test]
fn generated_levels_are_grouped_when_placed() {
    let (dir, assets) = project();
    let plain = load_model_nodes(assets.as_ref(), "m/crate.glb").unwrap();
    settings_file(
        dir.path(),
        "m/crate.glb",
        &ModelImportSettings {
            lod_count: 2,
            lod_reduction: 0.5,
            ..ModelImportSettings::default()
        },
    );
    let layout = load_model_nodes(assets.as_ref(), "m/crate.glb").unwrap();
    let meshes = plain.nodes.iter().filter(|n| n.has_mesh).count();
    assert!(meshes > 0);
    assert_eq!(layout.nodes.len(), plain.nodes.len() + 2 * meshes);
    // The file's nodes keep their indices.
    for (a, b) in plain.nodes.iter().zip(&layout.nodes) {
        assert_eq!(a.name, b.name);
    }
    let mut world = World::new();
    let root = instantiate_model(&mut world, &layout, "m/crate.glb", "crate");
    let mut ids = vec![root];
    ids.extend(world.descendants(root));
    let lod = ids
        .iter()
        .find_map(|id| world.get::<Lod>(*id).as_deref().cloned())
        .expect("the mesh entity got a Lod");
    assert_eq!(lod.levels.len(), 2);
    let drawn = ids
        .iter()
        .filter(|id| world.has::<MeshRenderer>(**id))
        .count();
    assert_eq!(drawn, meshes, "one entity draws each group");
    // Clip libraries count the same nodes.
    let library = ember_runtime::animation::load_library(assets.as_ref(), "m/crate.glb").unwrap();
    let full = parse_model(assets.as_ref(), "m/crate.glb", ModelDetail::Full).unwrap();
    assert_eq!(full.scene.nodes.len(), layout.nodes.len());
    drop(library);
    // Generated levels have fewer triangles than the original.
    let tris = |m: usize| -> usize {
        full.scene.meshes[m]
            .iter()
            .map(|p| p.mesh.triangle_count())
            .sum()
    };
    let lod1 = full.scene.nodes[plain.nodes.len()].mesh.unwrap();
    let original = full.scene.nodes[0..plain.nodes.len()]
        .iter()
        .find_map(|n| n.mesh)
        .unwrap();
    assert!(tris(lod1) <= tris(original));
}

#[test]
fn broken_settings_fall_back_to_the_defaults_with_a_warning() {
    let (dir, assets) = project();
    write(dir.path(), "t/wall.png.import.ron", b"(max_size: \"big\")");
    write(dir.path(), "m/crate.glb.import.ron", b"not ron at all");
    let prepared = prepare_scene(&assets, "scenes/s.scene.ron", Some(10.0), &|_| {}).unwrap();
    let joined = prepared.warnings.join("\n");
    assert!(joined.contains("t/wall.png.import.ron"), "{joined}");
    assert!(joined.contains("m/crate.glb.import.ron"), "{joined}");
    for d in &prepared.decoded {
        if let DecodedAsset::Texture { pixels, .. } = d {
            assert_eq!(pixels_size(pixels), (512, 256), "defaults: full size");
            assert!(
                matches!(pixels, TexturePixels::Compressed(_)),
                "defaults: compressed"
            );
        }
    }
}

#[test]
fn renderers_reload_assets_whose_settings_change() {
    use ember_runtime::render::{SceneRenderer, game_camera};
    use ember_runtime::renderer::wgpu::TextureFormat;
    let Some(ctx) = gpu() else {
        return;
    };
    let (dir, assets) = project();
    let world = SceneFile::from_ron(SCENE).unwrap().to_world().unwrap();
    let settings = SceneSettings::default();
    let mut r = SceneRenderer::new(&ctx, TextureFormat::Rgba8UnormSrgb).unwrap();
    let draw = |r: &mut SceneRenderer| {
        r.render_to_rgba(
            &ctx,
            &world,
            &settings,
            assets.as_ref(),
            game_camera(&world),
            &[],
            &[],
            32,
            32,
        )
        .unwrap();
    };
    draw(&mut r);
    assert!(r.take_errors().is_empty());
    assert!(r.reload_changed_assets(assets.as_ref()).is_empty());
    settings_file(
        dir.path(),
        "t/wall.png",
        &TextureImportSettings {
            max_size: Some(64),
            ..TextureImportSettings::default()
        },
    );
    settings_file(
        dir.path(),
        "m/crate.glb",
        &ModelImportSettings {
            optimize: true,
            ..ModelImportSettings::default()
        },
    );
    assert_eq!(
        r.reload_changed_assets(assets.as_ref()),
        vec!["m/crate.glb", "t/wall.png"]
    );
    draw(&mut r);
    assert!(r.take_errors().is_empty());
    assert!(r.is_cached("m/crate.glb") && r.is_cached("t/wall.png"));
    // A broken settings file is reported and the asset still draws.
    write(dir.path(), "t/wall.png.import.ron", b"(((");
    assert_eq!(r.reload_changed_assets(assets.as_ref()), vec!["t/wall.png"]);
    draw(&mut r);
    let errors = r.take_errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(r.is_cached("t/wall.png"));
}

fn lod_settings(count: u32) -> ModelImportSettings {
    ModelImportSettings {
        lod_count: count,
        optimize: true,
        ..ModelImportSettings::default()
    }
}

/// Processed geometry is stored once per model in the project's cache and read back while
/// the model and its settings are unchanged; a settings change or a damaged entry
/// processes again and replaces the entry.
#[test]
fn processed_geometry_is_cached_per_model_and_settings() {
    use ember_runtime::asset_import::{geometry_cache_file, mesh_processing};
    use ember_runtime::renderer::geometry_cache;
    use ember_runtime::renderer::gltf_import::{ParseOptions, parse_gltf_with_options};

    let (dir, assets) = project();
    let model = "m/crate.glb";
    let file = geometry_cache_file(assets.as_ref(), model).unwrap();
    assert!(file.starts_with(dir.path().join(".ember/cache")));
    // Identity settings never touch the cache.
    parse_model(assets.as_ref(), model, ModelDetail::Full).unwrap();
    assert!(!file.exists());

    settings_file(dir.path(), model, &lod_settings(2));
    let first = parse_model(assets.as_ref(), model, ModelDetail::Full).unwrap();
    let entry = std::fs::read(&file).expect("the processed geometry was stored");
    let second = parse_model(assets.as_ref(), model, ModelDetail::Geometry).unwrap();
    assert_eq!(first.scene.nodes, second.scene.nodes);
    assert_eq!(first.scene.meshes, second.scene.meshes);
    assert_eq!(
        std::fs::read(&file).unwrap(),
        entry,
        "a hit leaves the entry alone"
    );
    // Layouts agree with the cached geometry.
    let layout = load_model_nodes(assets.as_ref(), model).unwrap();
    assert_eq!(layout.nodes.len(), first.scene.nodes.len());

    // The entry really is what later loads use: plant one made for the same input with
    // other settings, and the next load returns its (different) result.
    let bytes = std::fs::read(dir.path().join(model)).unwrap();
    let raw = parse_gltf_with_options(&bytes, &|_| None, ParseOptions::default()).unwrap();
    let p = mesh_processing(&lod_settings(2));
    let key = geometry_cache::key(&raw, &p);
    let planted = geometry_cache::process_and_encode(
        &mut raw.clone(),
        &mesh_processing(&lod_settings(1)),
        key,
    );
    std::fs::write(&file, &planted).unwrap();
    let from_cache = parse_model(assets.as_ref(), model, ModelDetail::Geometry).unwrap();
    assert!(from_cache.scene.nodes.len() < first.scene.nodes.len());

    // A settings change misses and replaces the entry.
    settings_file(dir.path(), model, &lod_settings(3));
    let third = parse_model(assets.as_ref(), model, ModelDetail::Full).unwrap();
    assert!(third.scene.nodes.len() > first.scene.nodes.len());
    assert_ne!(std::fs::read(&file).unwrap(), planted);
    let raw_key = geometry_cache::key(&raw, &mesh_processing(&lod_settings(3)));
    let mut restored = raw.clone();
    geometry_cache::apply(&mut restored, &std::fs::read(&file).unwrap(), raw_key).unwrap();
    assert_eq!(restored.nodes, third.scene.nodes);

    // A damaged entry is processed again.
    std::fs::write(&file, b"garbage").unwrap();
    let again = parse_model(assets.as_ref(), model, ModelDetail::Full).unwrap();
    assert_eq!(again.scene.nodes, third.scene.nodes);
    assert_eq!(again.scene.meshes, third.scene.meshes);
    assert!(again.warnings.is_empty(), "{:?}", again.warnings);
    assert!(std::fs::read(&file).unwrap().len() > 100);
    // The cache is tool state, not an asset.
    assert!(!assets.list().iter().any(|p| p.contains(".ember")));
}

/// Two sibling nodes with the same name (instanced props) and generated levels: each is
/// drawn exactly once, through its own `Lod`.
#[test]
fn same_named_nodes_with_generated_levels_draw_once_each() {
    use ember_runtime::render::scene_layout;
    use ember_runtime::renderer::MeshData;
    use ember_runtime::renderer::glam::{Quat, Vec2, Vec3};
    use ember_runtime::renderer::gltf_import::{GltfNode, GltfPrimitive, GltfScene};
    use ember_runtime::renderer::mesh_process::{MeshProcessing, process_scene};

    let node = |x: f32| GltfNode {
        name: "Crate".into(),
        parent: None,
        translation: Vec3::new(x, 0.0, 0.0),
        rotation: Quat::IDENTITY,
        scale: Vec3::ONE,
        mesh: Some(0),
        skin: None,
        weights: Vec::new(),
        visible: true,
        physics: None,
    };
    let mut scene = GltfScene {
        nodes: vec![node(0.0), node(3.0)],
        meshes: vec![vec![GltfPrimitive {
            mesh: MeshData::plane(Vec2::splat(2.0), 8),
            material: None,
        }]],
        ..GltfScene::default()
    };
    let p = MeshProcessing {
        lod_count: 2,
        ..MeshProcessing::default()
    };
    process_scene(&mut scene, &p.layout_only());
    let layout = scene_layout(&scene);
    let mut world = World::new();
    instantiate_model(&mut world, &layout, "m.glb", "M");
    let mut drawn: Vec<(usize, usize)> = world
        .ecs()
        .query::<(&MeshRenderer, &Lod)>()
        .iter()
        .map(|(m, lod)| {
            let node = match &m.mesh {
                ember_runtime::core::MeshSource::Gltf { node, .. } => *node,
                other => panic!("{other:?}"),
            };
            (node, lod.levels.len())
        })
        .collect();
    drawn.sort_unstable();
    assert_eq!(drawn, vec![(0, 2), (1, 2)], "two crates, each drawn once");
    assert_eq!(world.ecs().query::<&MeshRenderer>().iter().count(), 2);
}

/// A minimal `.gltf` with one triangle whose base colour comes from an external image.
fn external_image_model(dir: &Path) {
    let positions: Vec<u8> = [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    write(dir, "m/tri.bin", &positions);
    write(dir, "m/wall color.png", &png(512, 256));
    let json = r#"{"asset":{"version":"2.0"},"scene":0,"scenes":[{"nodes":[0]}],
        "nodes":[{"name":"Tri","mesh":0}],
        "meshes":[{"primitives":[{"attributes":{"POSITION":0},"material":0}]}],
        "materials":[{"pbrMetallicRoughness":{"baseColorTexture":{"index":0}}}],
        "textures":[{"source":0}],"images":[{"uri":"wall%20color.png"}],
        "buffers":[{"uri":"tri.bin","byteLength":36}],
        "bufferViews":[{"buffer":0,"byteLength":36}],
        "accessors":[{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3",
            "min":[0,0,0],"max":[1,1,0]}]}"#;
    write(dir, "m/tri.gltf", json.as_bytes());
}

/// An image file used by an external `.gltf` keeps its own import settings inside the
/// model (size, colour space and mipmaps), and editing them reloads the model.
#[test]
fn external_gltf_images_honour_their_settings() {
    use ember_runtime::core::import_settings::ColorSpace;
    let (dir, assets) = project();
    external_image_model(dir.path());
    let plain = parse_model(assets.as_ref(), "m/tri.gltf", ModelDetail::Full).unwrap();
    let t = &plain.scene.textures[0];
    assert_eq!((t.image.width, t.image.height), (512, 256));
    assert!(t.srgb, "a base colour slot");
    assert!(t.mipmaps, "mipmaps by default");
    assert_eq!(t.uri.as_deref(), Some("wall color.png"));
    assert!(
        plain
            .files
            .contains(&"m/wall color.png.import.ron".to_string()),
        "{:?}",
        plain.files
    );

    settings_file(
        dir.path(),
        "m/wall color.png",
        &TextureImportSettings {
            color_space: ColorSpace::Linear,
            max_size: Some(64),
            mipmaps: false,
            ..TextureImportSettings::default()
        },
    );
    let fitted = parse_model(assets.as_ref(), "m/tri.gltf", ModelDetail::Full).unwrap();
    let t = &fitted.scene.textures[0];
    assert_eq!((t.image.width, t.image.height), (64, 32));
    assert!(!t.srgb, "forced linear");
    assert!(!t.mipmaps, "the image's mipmap setting");
    assert!(fitted.warnings.is_empty(), "{:?}", fitted.warnings);

    write(dir.path(), "m/wall color.png.import.ron", b"((((");
    let broken = parse_model(assets.as_ref(), "m/tri.gltf", ModelDetail::Full).unwrap();
    assert_eq!(broken.scene.textures[0].image.width, 512, "defaults");
    assert!(
        broken
            .warnings
            .iter()
            .any(|w| w.contains("wall color.png.import.ron")),
        "{:?}",
        broken.warnings
    );
}

/// A `Lod` made for more levels than its model now generates (the level count was lowered
/// after placing it, in a scene the editor did not rewrite) draws the finest remaining
/// level instead of nothing.
#[test]
fn levels_whose_node_is_gone_draw_the_next_finer_level() {
    use ember_runtime::core::{LodLevel, MeshSource, Transform};
    use ember_runtime::render::SceneRenderer;
    use ember_runtime::renderer::CameraDesc;
    use ember_runtime::renderer::glam::Vec3;
    use ember_runtime::renderer::wgpu::TextureFormat;
    let Some(ctx) = gpu() else {
        return;
    };
    let (_dir, assets) = project();
    let mut world = World::new();
    let id = world.spawn_named("Crate");
    world.insert(id, Transform::default()).unwrap();
    world
        .insert(
            id,
            MeshRenderer {
                mesh: MeshSource::Gltf {
                    path: "m/crate.glb".into(),
                    node: 0,
                },
                ..MeshRenderer::default()
            },
        )
        .unwrap();
    world.update_global_transforms();
    let settings = SceneSettings::default();
    let camera = CameraDesc::look_at(Vec3::new(1.5, 1.5, 3.0), Vec3::ZERO, 0.9, 0.1, 100.0);
    let mut r = SceneRenderer::new(&ctx, TextureFormat::Rgba8UnormSrgb).unwrap();
    let shoot = |r: &mut SceneRenderer, world: &World| {
        r.render_to_rgba(
            &ctx,
            world,
            &settings,
            assets.as_ref(),
            camera,
            &[],
            &[],
            48,
            48,
        )
        .unwrap()
    };
    let plain = shoot(&mut r, &world);
    let missing = |node| LodLevel {
        mesh: MeshSource::Gltf {
            path: "m/crate.glb".into(),
            node,
        },
        screen_size: 0.5,
    };
    world
        .insert(
            id,
            Lod {
                levels: vec![missing(999), missing(1000)],
                force_level: Some(2),
                ..Lod::default()
            },
        )
        .unwrap();
    let stale = shoot(&mut r, &world);
    assert!(
        plain.chunks(4).any(|p| p != &plain[..4]),
        "the crate is in view"
    );
    assert_eq!(
        stale, plain,
        "level 0 is drawn when levels 1 and 2 are gone"
    );
    assert!(r.take_errors().is_empty());
}

/// With background loading (the editor's live viewport) a model is parsed and processed on
/// a worker: the frame that first needs it does not wait, the model appears once it is
/// uploaded, a model whose settings change keeps drawing its previous version until the new
/// one is ready, and offscreen renders (screenshots) wait for the load.
#[test]
fn background_loads_never_block_live_frames() {
    use ember_runtime::render::{SceneRenderer, game_camera};
    use ember_runtime::renderer::wgpu::TextureFormat;
    let Some(ctx) = gpu() else {
        return;
    };
    let (dir, assets) = project();
    settings_file(dir.path(), "m/crate.glb", &lod_settings(2));
    let world = SceneFile::from_ron(SCENE).unwrap().to_world().unwrap();
    let crate_id = world
        .entities()
        .into_iter()
        .find(|&id| {
            world
                .get::<MeshRenderer>(id)
                .is_some_and(|m| matches!(m.mesh, ember_runtime::core::MeshSource::Gltf { .. }))
        })
        .unwrap();
    let settings = SceneSettings::default();
    let mut r = SceneRenderer::new(&ctx, TextureFormat::Rgba8UnormSrgb).unwrap();
    r.set_background_loading(Some(assets.clone()));
    assert!(r.background_loading());
    let live = |r: &mut SceneRenderer| {
        let _ = r.prepare(
            &ctx,
            &world,
            &settings,
            assets.as_ref(),
            game_camera(&world),
            &[],
            &[],
            32,
            32,
        );
    };
    live(&mut r);
    // The live frame went on without the model: it is loading.
    assert!(!r.is_cached("m/crate.glb"));
    let loads = r.model_loads();
    let models: Vec<_> = loads.iter().filter(|l| !l.texture).collect();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].path, "m/crate.glb");
    assert!((0.0..=1.0).contains(&models[0].progress));
    // The scene's texture is drawn uncompressed at once and compressed meanwhile (where
    // the device samples BC formats).
    let bc = ctx
        .device
        .features()
        .contains(ember_runtime::renderer::wgpu::Features::TEXTURE_COMPRESSION_BC);
    assert_eq!(
        loads.iter().any(|l| l.texture && l.path == "t/wall.png"),
        bc,
        "{loads:?}"
    );
    let wall = |r: &SceneRenderer| r.texture_format("t/wall.png", TextureUse::Color);
    assert_eq!(wall(&r), Some(TextureFormat::Rgba8UnormSrgb));
    assert!(
        r.local_bounds(&ctx, assets.as_ref(), &world, crate_id)
            .is_none()
    );
    // Finished loads are picked up between frames.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !r.model_loads().is_empty() {
        r.finish_model_loads(&ctx);
        assert!(
            std::time::Instant::now() < deadline,
            "the load never finished"
        );
        std::thread::yield_now();
    }
    assert!(r.is_cached("m/crate.glb"));
    let compressed = if bc {
        TextureFormat::Bc7RgbaUnormSrgb
    } else {
        TextureFormat::Rgba8UnormSrgb
    };
    assert_eq!(wall(&r), Some(compressed));
    live(&mut r);
    assert!(
        r.local_bounds(&ctx, assets.as_ref(), &world, crate_id)
            .is_some()
    );
    assert!(r.take_errors().is_empty());

    // A settings change: the previous version draws while the new one loads.
    settings_file(dir.path(), "m/crate.glb", &lod_settings(3));
    assert_eq!(
        r.reload_changed_assets(assets.as_ref()),
        vec!["m/crate.glb"]
    );
    live(&mut r);
    // The texture's compressed version is cached now: only the model loads.
    assert_eq!(r.model_loads().len(), 1, "{:?}", r.model_loads());
    assert!(
        r.local_bounds(&ctx, assets.as_ref(), &world, crate_id)
            .is_some()
    );
    // A screenshot waits for it and shows the new version.
    r.render_to_rgba(
        &ctx,
        &world,
        &settings,
        assets.as_ref(),
        game_camera(&world),
        &[],
        &[],
        32,
        32,
    )
    .unwrap();
    assert!(r.model_loads().is_empty(), "{:?}", r.model_loads());
    assert!(r.is_cached("m/crate.glb"));
    assert!(r.take_errors().is_empty());

    // Turning it off forgets everything in flight; loads are synchronous again.
    r.clear_asset_cache();
    r.set_background_loading(None);
    live(&mut r);
    assert!(r.is_cached("m/crate.glb"));
    assert!(r.model_loads().is_empty());
}

/// How long the thread that renders is blocked when a big model first appears, loading
/// synchronously (as the editor viewport did) and in the background (release:
/// `cargo test --release -p ember-runtime --test import_settings freeze_times -- --ignored
/// --nocapture`).
#[test]
#[ignore = "timing report"]
fn freeze_times() {
    use ember_runtime::render::{SceneRenderer, game_camera};
    use ember_runtime::renderer::MeshData;
    use ember_runtime::renderer::glb::{GlbBuilder, GlbNode, PrimitiveAttributes};
    use ember_runtime::renderer::wgpu::TextureFormat;
    use std::time::{Duration, Instant};
    let Some(ctx) = gpu() else {
        return;
    };
    for n in [250u32, 700] {
        let mut mesh = MeshData::plane(glam::Vec2::splat(100.0), n);
        for v in &mut mesh.vertices {
            let [x, _, z] = v.position;
            v.position[1] = (x * 0.31).sin() * 3.0 + (z * 0.17).cos() * 5.0;
        }
        let mut b = GlbBuilder::new();
        let m = b.add_mesh("Ground", &[(&mesh, None, PrimitiveAttributes::default())]);
        let root = b.add_node(GlbNode {
            name: "Ground".into(),
            mesh: Some(m),
            ..GlbNode::default()
        });
        b.set_scene_roots(vec![root]);
        let glb = b.to_glb().unwrap();
        for background in [false, true] {
            let (dir, assets) = project();
            write(dir.path(), "m/crate.glb", &glb);
            settings_file(
                dir.path(),
                "m/crate.glb",
                &ModelImportSettings {
                    normals: NormalsImport::Smooth,
                    lod_count: 4,
                    optimize: true,
                    ..ModelImportSettings::default()
                },
            );
            let world = SceneFile::from_ron(SCENE).unwrap().to_world().unwrap();
            let settings = SceneSettings::default();
            let mut r = SceneRenderer::new(&ctx, TextureFormat::Rgba8UnormSrgb).unwrap();
            if background {
                r.set_background_loading(Some(assets.clone()));
            }
            let start = Instant::now();
            let mut longest = Duration::ZERO;
            let mut frames = 0;
            while !r.is_cached("m/crate.glb") {
                let t = Instant::now();
                let _ = r.prepare(
                    &ctx,
                    &world,
                    &settings,
                    assets.as_ref(),
                    game_camera(&world),
                    &[],
                    &[],
                    64,
                    64,
                );
                longest = longest.max(t.elapsed());
                frames += 1;
                if frames % 64 == 0 {
                    std::thread::yield_now();
                }
            }
            eprintln!(
                "{} triangles, {}: longest frame {longest:?}, model drawn after {:?} ({frames} frames)",
                mesh.triangle_count(),
                if background {
                    "background"
                } else {
                    "synchronous"
                },
                start.elapsed()
            );
        }
    }
}

/// Textures are block-compressed by default (BC7 colour, BC5 normal maps), the result is
/// cached per image and reused without decoding, a changed image or setting replaces it,
/// and a renderer that cannot use BC formats uploads RGBA8 even from a compressed entry.
#[test]
fn textures_are_block_compressed_cached_and_fall_back() {
    use ember_runtime::render::{SceneRenderer, game_camera};
    use ember_runtime::renderer::wgpu::{Features, TextureFormat};
    use ember_runtime::scene_manager::AssetUploadQueue;
    use ember_runtime::texture_cache;
    let Some(ctx) = gpu() else {
        return;
    };
    if !ctx
        .device
        .features()
        .contains(Features::TEXTURE_COMPRESSION_BC)
    {
        eprintln!("no BC texture support; skipping");
        return;
    }
    let (dir, assets) = project();
    write(dir.path(), "t/bump.png", &png(64, 64));
    let scene = r#"(version: 2, entities: [
        (id: 1, mesh_renderer: (mesh: Primitive(Cube), material: (
            base_color_texture: Some("t/wall.png"),
            normal_texture: Some("t/bump.png"),
        ))),
    ])"#;
    let world = SceneFile::from_ron(scene).unwrap().to_world().unwrap();
    let settings = SceneSettings::default();
    let draw = |r: &mut SceneRenderer| {
        let _ = r.prepare(
            &ctx,
            &world,
            &settings,
            assets.as_ref(),
            game_camera(&world),
            &[],
            &[],
            32,
            32,
        );
    };
    let mut r = SceneRenderer::new(&ctx, TextureFormat::Rgba8UnormSrgb).unwrap();
    draw(&mut r);
    assert!(r.take_errors().is_empty());
    assert_eq!(
        r.texture_format("t/wall.png", TextureUse::Color),
        Some(TextureFormat::Bc7RgbaUnormSrgb)
    );
    assert_eq!(
        r.texture_format("t/bump.png", TextureUse::Normal),
        Some(TextureFormat::Bc5RgUnorm)
    );
    let cache = dir.path().join(".ember/cache/textures");
    let entries = || std::fs::read_dir(&cache).unwrap().count();
    assert_eq!(entries(), 2);

    // A second load reads the entry: the image is not decoded (a broken image would fail).
    let (options, _) = ember_runtime::asset_import::texture_options(
        assets.as_ref(),
        "t/wall.png",
        TextureUse::Color,
    );
    let loaded = texture_cache::load_texture(assets.as_ref(), "t/wall.png", &options).unwrap();
    assert!(matches!(loaded, TexturePixels::Compressed(_)));

    // A changed image replaces its entry instead of adding one.
    write(dir.path(), "t/wall.png", &png(256, 256));
    let reloaded = texture_cache::load_texture(assets.as_ref(), "t/wall.png", &options).unwrap();
    assert_eq!(pixels_size(&reloaded), (256, 256));
    assert_eq!(entries(), 2);
    // A damaged entry is compressed again.
    for e in std::fs::read_dir(&cache).unwrap() {
        let path = e.unwrap().path();
        let bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, &bytes[..bytes.len() / 2]).unwrap();
    }
    let repaired = texture_cache::load_texture(assets.as_ref(), "t/wall.png", &options).unwrap();
    assert!(matches!(repaired, TexturePixels::Compressed(_)));

    // Compression off: RGBA8, for loads on this thread and for compressed entries a
    // worker read.
    let mut plain = SceneRenderer::new(&ctx, TextureFormat::Rgba8UnormSrgb).unwrap();
    plain.set_block_compression(&ctx, false);
    let prepared = prepare_scene(&assets, "scenes/s.scene.ron", Some(10.0), &|_| {}).unwrap();
    assert!(prepared.decoded.iter().any(|d| matches!(
        d,
        DecodedAsset::Texture {
            pixels: TexturePixels::Compressed(_),
            ..
        }
    )));
    let mut queue = AssetUploadQueue::default();
    for d in prepared.decoded {
        queue.push(d);
    }
    plain.upload_pending(&ctx, assets.as_ref(), &mut queue, u64::MAX);
    assert_eq!(
        plain.texture_format("t/wall.png", TextureUse::Color),
        Some(TextureFormat::Rgba8UnormSrgb)
    );
    draw(&mut plain);
    assert_eq!(
        plain.texture_format("t/bump.png", TextureUse::Normal),
        Some(TextureFormat::Rgba8Unorm)
    );
    assert!(plain.take_errors().is_empty());

    // Settings turn it off per texture.
    settings_file(
        dir.path(),
        "t/bump.png",
        &TextureImportSettings {
            compression: ember_runtime::core::import_settings::TextureCompression::Off,
            ..TextureImportSettings::default()
        },
    );
    r.clear_asset_cache();
    draw(&mut r);
    assert_eq!(
        r.texture_format("t/bump.png", TextureUse::Normal),
        Some(TextureFormat::Rgba8Unorm)
    );
}

/// Images embedded in a model follow the model's texture settings: largest size and
/// compression (BC5 for its normal map), cached like other textures.
#[test]
fn embedded_textures_follow_the_model_settings() {
    use ember_runtime::renderer::texture_options::BlockCompression;
    let (dir, assets) = project();
    let full = parse_model(assets.as_ref(), "m/crate.glb", ModelDetail::Full).unwrap();
    assert_eq!(full.scene.textures.len(), 4);
    for t in &full.scene.textures {
        let c = t.compressed.as_ref().expect("compressed by default");
        let expected = if t.normal {
            BlockCompression::Bc5
        } else {
            BlockCompression::Bc7
        };
        assert_eq!(c.format, expected);
        assert_eq!(c.srgb, t.srgb);
        assert_eq!((c.width, c.height), (256, 256));
        assert_eq!(c.levels.len(), 9);
    }
    assert!(full.scene.textures.iter().any(|t| t.normal));
    let cached = std::fs::read_dir(dir.path().join(".ember/cache/textures"))
        .unwrap()
        .count();
    assert_eq!(cached, 4);

    settings_file(
        dir.path(),
        "m/crate.glb",
        &ModelImportSettings {
            texture_max_size: Some(64),
            ..ModelImportSettings::default()
        },
    );
    let small = parse_model(assets.as_ref(), "m/crate.glb", ModelDetail::Full).unwrap();
    for t in &small.scene.textures {
        assert_eq!((t.image.width, t.image.height), (64, 64));
        assert_eq!(t.compressed.as_ref().map(|c| c.width), Some(64));
    }
    settings_file(
        dir.path(),
        "m/crate.glb",
        &ModelImportSettings {
            texture_compression: ember_runtime::core::import_settings::TextureCompression::Off,
            ..ModelImportSettings::default()
        },
    );
    let off = parse_model(assets.as_ref(), "m/crate.glb", ModelDetail::Full).unwrap();
    assert!(off.scene.textures.iter().all(|t| t.compressed.is_none()));
    assert_eq!(off.scene.textures[0].image.width, 256);
    // Layout and geometry loads never decode or compress textures.
    let layout = parse_model(assets.as_ref(), "m/crate.glb", ModelDetail::Geometry).unwrap();
    assert!(layout.scene.textures.is_empty());
}

/// Compressed textures (BC7 colour, BC5 normal map with its third component rebuilt) shade
/// like the uncompressed ones, for material textures and a model's embedded images.
#[test]
fn compressed_textures_render_like_uncompressed_ones() {
    use ember_runtime::core::{MeshSource, Transform};
    use ember_runtime::render::SceneRenderer;
    use ember_runtime::renderer::CameraDesc;
    use ember_runtime::renderer::glam::Vec3;
    use ember_runtime::renderer::wgpu::{Features, TextureFormat};
    let Some(ctx) = gpu() else {
        return;
    };
    if !ctx
        .device
        .features()
        .contains(Features::TEXTURE_COMPRESSION_BC)
    {
        eprintln!("no BC texture support; skipping");
        return;
    }
    let (dir, assets) = project();
    // A bumpy tangent-space normal map.
    let bumps = image::RgbaImage::from_fn(128, 128, |x, y| {
        let nx = (x as f32 * 0.2).sin() * 0.5;
        let ny = (y as f32 * 0.15).cos() * 0.5;
        let len = (nx * nx + ny * ny + 1.0).sqrt();
        let enc = |v: f32| ((v / len * 0.5 + 0.5) * 255.0).round() as u8;
        image::Rgba([enc(nx), enc(ny), enc(1.0), 255])
    });
    let mut bytes = std::io::Cursor::new(Vec::new());
    bumps.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    write(dir.path(), "t/bumps.png", &bytes.into_inner());
    let scene = r#"(version: 2, entities: [
        (id: 1, transform: (translation: (-0.8, 0.0, 0.0)), mesh_renderer: (mesh: Primitive(Cube), material: (
            base_color_texture: Some("t/wall.png"),
            normal_texture: Some("t/bumps.png"),
        ))),
    ])"#;
    let mut world = SceneFile::from_ron(scene).unwrap().to_world().unwrap();
    let id = world.spawn_named("Crate");
    world
        .insert(
            id,
            Transform {
                translation: Vec3::new(0.8, 0.0, 0.0),
                ..Transform::default()
            },
        )
        .unwrap();
    world
        .insert(
            id,
            MeshRenderer {
                mesh: MeshSource::Gltf {
                    path: "m/crate.glb".into(),
                    node: 0,
                },
                ..MeshRenderer::default()
            },
        )
        .unwrap();
    world.update_global_transforms();
    let settings = SceneSettings::default();
    let camera = CameraDesc::look_at(Vec3::new(1.0, 1.8, 3.5), Vec3::ZERO, 0.9, 0.1, 100.0);
    let shoot = |compress: bool| {
        let mut r = SceneRenderer::new(&ctx, TextureFormat::Rgba8UnormSrgb).unwrap();
        r.set_block_compression(&ctx, compress);
        let image = r
            .render_to_rgba(
                &ctx,
                &world,
                &settings,
                assets.as_ref(),
                camera,
                &[],
                &[],
                96,
                96,
            )
            .unwrap();
        assert!(r.take_errors().is_empty());
        let format = r.texture_format("t/bumps.png", TextureUse::Normal);
        (image, format)
    };
    let (exact, exact_format) = shoot(false);
    let (compressed, format) = shoot(true);
    assert_eq!(exact_format, Some(TextureFormat::Rgba8Unorm));
    assert_eq!(format, Some(TextureFormat::Bc5RgUnorm));
    let diffs: Vec<i32> = exact
        .iter()
        .zip(&compressed)
        .enumerate()
        .filter(|(i, _)| i % 4 != 3)
        .map(|(_, (a, b))| (i32::from(*a) - i32::from(*b)).abs())
        .collect();
    let mean = diffs.iter().sum::<i32>() as f64 / diffs.len() as f64;
    let lit = exact
        .chunks(4)
        .filter(|p| p[..3].iter().any(|&c| c > 20))
        .count();
    assert!(lit > 96 * 96 / 10, "the objects are visible");
    assert!(mean < 2.0, "mean difference {mean:.2}");
}

/// Load times and video memory of a real texture set (the TPS demo's) uncompressed, compressed
/// the first time (cache cold) and read from the cache (release: `cargo test --release -p
/// ember-runtime --test import_settings texture_load_times -- --ignored --nocapture`).
#[test]
#[ignore = "timing report"]
#[allow(clippy::print_stdout)]
fn texture_load_times() {
    use ember_runtime::core::import_settings::TextureCompression;
    use ember_runtime::texture_cache::load_texture;
    use std::time::Instant;
    let source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../projects/tps_demo/assets/textures");
    let Ok(entries) = std::fs::read_dir(&source) else {
        eprintln!("no TPS demo textures; skipping");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let mut paths = Vec::new();
    for e in entries {
        let p = e.unwrap().path();
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        if ember_runtime::core::import_settings::is_texture_path(&name) {
            write(
                dir.path(),
                &format!("t/{name}"),
                &std::fs::read(&p).unwrap(),
            );
            paths.push(format!("t/{name}"));
        }
    }
    paths.sort();
    let assets = FsAssetSource::new(dir.path());
    let run = |compression: TextureCompression| {
        let start = Instant::now();
        let mut bytes = 0u64;
        for path in &paths {
            let settings = TextureImportSettings {
                compression,
                ..TextureImportSettings::default()
            };
            let usage = TextureUse::from_name(path);
            let options = ember_runtime::asset_import::texture_options_for(&settings, path, usage);
            let pixels = load_texture(&assets, path, &options).unwrap();
            bytes += match &pixels {
                // RGBA8 with its mipmaps.
                TexturePixels::Rgba(i) => i.pixels.len() as u64 * 4 / 3,
                TexturePixels::Compressed(t) => t.byte_size() as u64,
            };
        }
        (
            start.elapsed().as_secs_f64(),
            bytes as f64 / (1 << 20) as f64,
        )
    };
    let (plain, plain_mib) = run(TextureCompression::Off);
    let (cold, mib) = run(TextureCompression::Auto);
    let (warm, _) = run(TextureCompression::Auto);
    println!(
        "{} textures: uncompressed {plain:.2} s ({plain_mib:.0} MiB), compressed cold {cold:.2} s, \
         from cache {warm:.2} s ({mib:.0} MiB)",
        paths.len()
    );
}
