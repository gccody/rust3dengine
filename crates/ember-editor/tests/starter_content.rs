//! The Starter Content library works in a project: every model imports and places,
//! every material parses with its textures (which decode), every sound decodes.
//!
//! `render_starter_thumbnails` (ignored: it needs a GPU and writes into the repository)
//! regenerates the pictures the library panel shows, with the editor's own preview
//! renderer:
//! `cargo test -p ember-editor --test starter_content -- --ignored render_starter_thumbnails`.

use ember_editor::core::EditorCore;
use ember_editor::starter_content::{Category, ITEMS};
use ember_runtime::core::assets::AssetSource;

#[test]
fn every_item_loads_in_a_project() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    for item in ITEMS {
        let added = core.add_starter_content(item.id).unwrap();
        assert_eq!(added.path, item.project_path());
        let bytes = core.assets.read(&added.path).unwrap();
        match item.category {
            Category::Models => {
                let scene = ember_runtime::renderer::gltf_import::parse_gltf(&bytes, &|_| None)
                    .unwrap_or_else(|e| panic!("{}: {e}", item.id));
                assert!(!scene.meshes.is_empty(), "{}", item.id);
                assert!(
                    scene.warnings.is_empty(),
                    "{}: {:?}",
                    item.id,
                    scene.warnings
                );
            }
            Category::Materials => {
                let text = String::from_utf8(bytes).unwrap();
                let m = ember_runtime::core::lookdev::parse_material(&text)
                    .unwrap_or_else(|e| panic!("{}: {e}", item.id));
                for tex in [
                    &m.base_color_texture,
                    &m.metallic_roughness_texture,
                    &m.normal_texture,
                    &m.occlusion_texture,
                    &m.emissive_texture,
                ]
                .into_iter()
                .flatten()
                {
                    assert!(core.assets.exists(tex), "{} needs {tex}", item.id);
                    let png = core.assets.read(tex).unwrap();
                    let image = ember_runtime::renderer::image_data::decode_rgba8(&png)
                        .unwrap_or_else(|e| panic!("{tex}: {e}"));
                    assert_eq!((image.width, image.height), (512, 512), "{tex}");
                }
            }
            Category::Sounds | Category::Music => {
                ember_runtime::audio::decode_clip(&added.path, bytes, 1e9)
                    .unwrap_or_else(|e| panic!("{}: {e}", item.id));
            }
        }
    }
    // Every model places like any project model.
    for item in ITEMS.iter().filter(|i| i.category == Category::Models) {
        let root = core
            .import_model(&item.project_path(), None, None)
            .unwrap_or_else(|e| panic!("placing {}: {e}", item.id));
        assert!(core.world.contains(root));
    }
}

#[test]
#[ignore = "needs a GPU; writes content/starter/thumbs"]
fn render_starter_thumbnails() {
    use ember_editor::asset_preview::{self, PreviewJob};
    use ember_runtime::render::SceneRenderer;
    use ember_runtime::renderer::{GpuContext, wgpu};
    let Ok(gpu) = GpuContext::new_headless() else {
        eprintln!("no GPU adapter: cannot render the thumbnails");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../content/starter/thumbs");
    std::fs::create_dir_all(&out).unwrap();
    let mut renderer = SceneRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    const SIZE: u32 = 192;
    for item in ITEMS {
        if !matches!(item.category, Category::Models | Category::Materials) {
            continue;
        }
        let path = core.add_starter_content(item.id).unwrap().path;
        let job = PreviewJob::for_asset(&core, &path, SIZE).unwrap();
        let pixels = asset_preview::render(&gpu, &mut renderer, core.assets.as_ref(), &job)
            .unwrap_or_else(|e| panic!("{}: {e}", item.id));
        let stem = item
            .id
            .rsplit('/')
            .next()
            .unwrap()
            .split('.')
            .next()
            .unwrap();
        image::RgbaImage::from_raw(SIZE, SIZE, pixels)
            .unwrap()
            .save(out.join(format!("{stem}.png")))
            .unwrap();
    }
}
