//! Import settings applied at load time: the bridge between the project's `.import.ron`
//! files ([`ember_core::import_settings`]) and the renderer's plain options
//! ([`TextureOptions`], [`MeshProcessing`]).
//!
//! Every consumer of a texture or model goes through here (the renderer cache, the
//! asynchronous scene loader, model layouts used to instantiate entities, animation clip
//! libraries, physics meshes, editor previews), so the game, the editor viewport and the
//! asset previews show the same downscaled texture and the same processed mesh, and node
//! indices agree everywhere (generated levels of detail are appended after the file's
//! nodes in every one of them).
//!
//! A settings file that cannot be read or parsed never stops the asset from loading: the
//! defaults are used and the problem is reported, like other asset warnings.

use ember_core::assets::{AssetSource, resolve_relative};
use ember_core::import_settings::{
    self, ModelImportSettings, NormalsImport, TangentsImport, TextureImportSettings,
};
use ember_renderer::TextureOptions;
use ember_renderer::gltf_import::{GltfScene, ParseOptions, parse_gltf_with_options};
use ember_renderer::image_data::Rgba8Image;
use ember_renderer::mesh_process::{MeshProcessing, NormalGeneration};
use ember_renderer::texture_options::fit_image;

/// The renderer processing for model settings.
#[must_use]
pub fn mesh_processing(settings: &ModelImportSettings) -> MeshProcessing {
    let s = settings.clone().sanitized();
    MeshProcessing {
        normals: match s.normals {
            NormalsImport::Import => NormalGeneration::Keep,
            NormalsImport::Smooth => NormalGeneration::Smooth {
                angle: s.smoothing_angle,
            },
            NormalsImport::Flat => NormalGeneration::Flat,
        },
        generate_tangents: s.tangents == TangentsImport::Generate,
        optimize: s.optimize,
        lod_count: s.lod_count,
        lod_reduction: s.lod_reduction,
        build_geometry: true,
    }
}

/// The renderer upload options for texture settings, for a use that expects sRGB colour
/// (`use_srgb`) or linear data.
#[must_use]
pub fn texture_options_for(
    settings: &TextureImportSettings,
    path: &str,
    use_srgb: bool,
) -> TextureOptions {
    let s = settings.sanitized();
    TextureOptions {
        srgb: s.srgb(path, use_srgb),
        max_size: s.max_size,
        mipmaps: s.mipmaps,
    }
}

/// The upload options of the texture at `path` used as colour (`use_srgb`) or data, and the
/// problem with its settings file when it has an unreadable one (defaults are used then).
pub fn texture_options(
    assets: &dyn AssetSource,
    path: &str,
    use_srgb: bool,
) -> (TextureOptions, Option<String>) {
    match import_settings::texture_settings(assets, path) {
        Ok(s) => (texture_options_for(&s, path, use_srgb), None),
        Err(e) => (
            texture_options_for(&TextureImportSettings::default(), path, use_srgb),
            Some(e.to_string()),
        ),
    }
}

/// The import settings of the model at `path`, and the problem with its settings file when
/// it has an unreadable one (defaults are used then).
pub fn model_settings(
    assets: &dyn AssetSource,
    path: &str,
) -> (ModelImportSettings, Option<String>) {
    match import_settings::model_settings(assets, path) {
        Ok(s) => (s, None),
        Err(e) => (ModelImportSettings::default(), Some(e.to_string())),
    }
}

/// A texture image decoded and fitted to its import settings on the CPU (what the
/// asynchronous loader does on its worker thread).
///
/// # Errors
/// The image cannot be read or decoded.
pub fn decode_texture(
    assets: &dyn AssetSource,
    path: &str,
    options: &TextureOptions,
) -> Result<Rgba8Image, String> {
    let bytes = assets.read(path).map_err(|e| e.to_string())?;
    let image = ember_renderer::image_data::decode_rgba8(&bytes).map_err(|e| e.to_string())?;
    Ok(fit_image(image, options))
}

/// What a model parse produces besides the scene.
#[derive(Debug, Default)]
pub struct ParsedModel {
    /// The parsed (and processed) document.
    pub scene: GltfScene,
    /// Files the model was built from (the model, its external buffers and images, its
    /// settings file), for hot reload.
    pub files: Vec<String>,
    /// Problems that did not stop the import (unreadable settings, importer warnings).
    pub warnings: Vec<String>,
}

/// How much of a model [`parse_model`] builds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelDetail {
    /// Everything the renderer needs: processed meshes and decoded textures.
    Full,
    /// Processed meshes, no textures (physics geometry, bounds).
    Geometry,
    /// Node structure, animations and the file's own meshes, no processing work and no
    /// textures (layouts and clip libraries; generated LOD nodes reference the original
    /// meshes).
    Layout,
}

/// Parses the glTF/GLB model at `path` with its import settings applied.
///
/// # Errors
/// The model cannot be read or parsed.
pub fn parse_model(
    assets: &dyn AssetSource,
    path: &str,
    detail: ModelDetail,
) -> Result<ParsedModel, String> {
    let (settings, problem) = model_settings(assets, path);
    let mut processing = mesh_processing(&settings);
    if detail == ModelDetail::Layout {
        processing = processing.layout_only();
    }
    let options = ParseOptions {
        decode_textures: detail == ModelDetail::Full,
        processing,
    };
    let files =
        std::cell::RefCell::new(vec![path.to_string(), import_settings::settings_path(path)]);
    let bytes = assets.read(path).map_err(|e| format!("{path}: {e}"))?;
    let loader = |uri: &str| -> Option<Vec<u8>> {
        let p = resolve_relative(path, uri).ok()?;
        files.borrow_mut().push(p.clone());
        assets.read(&p).ok()
    };
    let scene =
        parse_gltf_with_options(&bytes, &loader, options).map_err(|e| format!("{path}: {e}"))?;
    let mut warnings: Vec<String> = problem.into_iter().collect();
    warnings.extend(scene.warnings.iter().map(|w| format!("{path}: {w}")));
    Ok(ParsedModel {
        scene,
        files: files.into_inner(),
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use ember_core::assets::FsAssetSource;
    use ember_core::import_settings::{ColorSpace, settings_text};

    use super::*;

    fn project(files: &[(&str, &[u8])]) -> (tempfile::TempDir, FsAssetSource) {
        let dir = tempfile::tempdir().unwrap();
        for (path, bytes) in files {
            let full = dir.path().join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, bytes).unwrap();
        }
        let source = FsAssetSource::new(dir.path());
        (dir, source)
    }

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba([200, 100, 50, 255]));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn texture_settings_become_upload_options() {
        let settings = TextureImportSettings {
            color_space: ColorSpace::Auto,
            max_size: Some(300),
            mipmaps: false,
        };
        let o = texture_options_for(&settings, "textures/rock_normal.png", true);
        // Auto: a normal map is data even in a colour slot; max size snaps to a power of two.
        assert!(!o.srgb);
        assert_eq!(o.max_size, Some(256));
        assert!(!o.mipmaps);
        assert!(texture_options_for(&settings, "textures/rock.png", true).srgb);
        let forced = TextureImportSettings {
            color_space: ColorSpace::Srgb,
            ..settings
        };
        assert!(texture_options_for(&forced, "textures/rock_normal.png", false).srgb);
    }

    #[test]
    fn textures_are_decoded_at_their_import_size() {
        let settings = TextureImportSettings {
            max_size: Some(64),
            ..TextureImportSettings::default()
        };
        let text = settings_text("texture import settings", &settings).unwrap();
        let (_dir, assets) = project(&[
            ("t/big.png", &png(256, 128)),
            ("t/big.png.import.ron", text.as_bytes()),
            ("t/bad.png", &png(8, 8)),
            ("t/bad.png.import.ron", b"(max_size: \"nope\""),
        ]);
        let (options, problem) = texture_options(&assets, "t/big.png", true);
        assert!(problem.is_none());
        let image = decode_texture(&assets, "t/big.png", &options).unwrap();
        assert_eq!((image.width, image.height), (64, 32));
        // A broken settings file falls back to the defaults and says why.
        let (options, problem) = texture_options(&assets, "t/bad.png", true);
        assert_eq!(options, TextureOptions::COLOR);
        assert!(problem.unwrap().contains("bad.png.import.ron"));
        assert!(decode_texture(&assets, "t/missing.png", &options).is_err());
    }

    #[test]
    fn model_settings_shape_every_parse() {
        let glb = ember_renderer::samples::rigged_arm_glb().unwrap();
        let settings = ModelImportSettings {
            lod_count: 2,
            optimize: true,
            ..ModelImportSettings::default()
        };
        let text = settings_text("model import settings", &settings).unwrap();
        let (_dir, assets) = project(&[
            ("m/arm.glb", &glb),
            ("m/arm.glb.import.ron", text.as_bytes()),
        ]);
        let plain = ember_renderer::gltf_import::parse_gltf(&glb, &|_| None).unwrap();
        let full = parse_model(&assets, "m/arm.glb", ModelDetail::Full).unwrap();
        let layout = parse_model(&assets, "m/arm.glb", ModelDetail::Layout).unwrap();
        // The file's nodes come first and keep their indices; generated levels follow.
        assert!(full.scene.nodes.len() > plain.nodes.len());
        assert_eq!(full.scene.nodes[..plain.nodes.len()], plain.nodes[..]);
        let names = |s: &GltfScene| s.nodes.iter().map(|n| n.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&full.scene), names(&layout.scene));
        assert!(names(&full.scene).iter().any(|n| n.ends_with("_LOD2")));
        // Layouts skip the geometry work.
        assert_eq!(layout.scene.meshes.len(), plain.meshes.len());
        assert!(full.files.contains(&"m/arm.glb.import.ron".to_string()));
        assert!(full.warnings.is_empty(), "{:?}", full.warnings);
        assert!(parse_model(&assets, "m/none.glb", ModelDetail::Full).is_err());
    }
}
