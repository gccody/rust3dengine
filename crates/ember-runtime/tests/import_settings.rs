//! Import settings (`<asset>.import.ron`) reach every way assets are loaded: the
//! asynchronous scene loader decodes textures at their import size and parses models with
//! their geometry processing, model layouts include generated levels of detail (grouped
//! into a `Lod` when instantiated), clip libraries agree on the node count, and the
//! renderer reloads an asset whose settings change.

use std::path::Path;
use std::sync::Arc;

use ember_runtime::asset_import::{ModelDetail, parse_model};
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::import_settings::{
    ModelImportSettings, NormalsImport, TextureImportSettings, settings_text,
};
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{Lod, MeshRenderer, World};
use ember_runtime::render::{instantiate_model, load_model_nodes};
use ember_runtime::scene_manager::{DecodedAsset, prepare_scene};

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
                image,
                options,
                ..
            } => {
                assert_eq!(path, "t/wall.png");
                assert_eq!((image.width, image.height), (128, 64));
                assert!(!options.mipmaps);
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
        if let DecodedAsset::Texture { image, .. } = d {
            assert_eq!(
                (image.width, image.height),
                (512, 256),
                "defaults: full size"
            );
        }
    }
}

#[test]
fn renderers_reload_assets_whose_settings_change() {
    use ember_runtime::render::{SceneRenderer, game_camera};
    use ember_runtime::renderer::GpuContext;
    use ember_runtime::renderer::wgpu::TextureFormat;
    let Ok(ctx) = GpuContext::new_headless() else {
        eprintln!("no GPU adapter; skipping");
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
