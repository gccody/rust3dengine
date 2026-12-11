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
//!
//! Geometry processing (above all generating levels of detail) takes seconds for big
//! models, so its result is kept in the project's cache directory
//! ([`AssetSource::cache_dir`], `<project>/.ember/cache/geometry`) and reused while the
//! model's geometry, node structure and settings are unchanged
//! ([`ember_renderer::geometry_cache`]): only the first load after an import or a settings
//! change pays for it. Packed bundles have no cache directory; the export bakes the
//! processed geometry into them instead ([`bake_geometry`], [`baked_geometry_path`]), and
//! a load reads that entry when it matches. Background work runs on its own thread pool
//! ([`import_pool`]) so it never holds up a frame's parallel work.
//!
//! The model's import scale and up-axis fix ([`ModelImportSettings::baked_transform`]) are
//! baked into its root nodes here too ([`GltfScene::bake_root_transform`]), so they are part
//! of the asset: every instance and every consumer sees the model at its import size.
//!
//! Images referenced by an external `.gltf` file are separate assets: when one has its own
//! `.import.ron`, its colour space, size, mipmap and compression settings apply to the
//! model's textures too. Images embedded in the model (and external ones without settings)
//! follow the model: their colour space comes from the material slot, their largest size
//! and compression from [`ModelImportSettings::texture_max_size`] and
//! [`ModelImportSettings::texture_compression`]. Textures are block-compressed and cached
//! by [`crate::texture_cache`].

use ember_core::assets::{AssetSource, resolve_relative};
use ember_core::import_settings::{
    self, ModelImportSettings, NormalsImport, TangentsImport, TextureImportSettings, TextureUse,
};
use ember_renderer::TextureOptions;
use ember_renderer::geometry_cache;
use ember_renderer::gltf_import::{GltfScene, ParseOptions, parse_gltf_with_options};
use ember_renderer::image_data::Rgba8Image;
use ember_renderer::mesh_process::{
    MeshProcessing, NormalGeneration, ProcessProgress, process_scene, process_scene_with_progress,
};
use ember_renderer::texture_options::fit_image;

/// The thread pool that background asset work (model parsing and geometry processing,
/// texture decoding) runs on, one thread fewer than the machine has (at least one); `None`
/// when the operating system refused the threads.
///
/// Import processing spreads over rayon's workers for seconds at a time; on rayon's global
/// pool it would hold the workers that the frame's own parallel work (draw lists, physics)
/// waits for, so a loading model would make the editor or the game stutter. Work run here
/// ([`on_import_pool`], [`spawn_import`]) keeps its inner parallelism on this pool.
#[must_use]
pub fn import_pool() -> Option<&'static rayon::ThreadPool> {
    static POOL: std::sync::OnceLock<Option<rayon::ThreadPool>> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        let threads = std::thread::available_parallelism()
            .map_or(2, std::num::NonZeroUsize::get)
            .saturating_sub(1)
            .max(1);
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|i| format!("ember-import-{i}"))
            .build()
            .map_err(|e| log::warn!("import thread pool: {e}; importing on the caller's threads"))
            .ok()
    })
    .as_ref()
}

/// Runs `f` on the [`import_pool`] and waits for it (on the calling thread when there is no
/// pool).
pub fn on_import_pool<R: Send>(f: impl FnOnce() -> R + Send) -> R {
    match import_pool() {
        Some(pool) => pool.install(f),
        None => f(),
    }
}

/// Starts `f` on the [`import_pool`] without waiting (on a new thread when there is no
/// pool). Returns `false`, without running `f`, when no thread could be started.
pub fn spawn_import(f: impl FnOnce() + Send + 'static) -> bool {
    match import_pool() {
        Some(pool) => {
            pool.spawn(f);
            true
        }
        None => match std::thread::Builder::new()
            .name("ember-import".into())
            .spawn(f)
        {
            Ok(_) => true,
            Err(e) => {
                log::error!("could not start an import thread: {e}");
                false
            }
        },
    }
}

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

pub use crate::texture_cache::{decode_texture, load_texture, texture_options_for};

/// The upload options of the texture at `path` used as `usage`, and the problem with its
/// settings file when it has an unreadable one (defaults are used then).
pub fn texture_options(
    assets: &dyn AssetSource,
    path: &str,
    usage: TextureUse,
) -> (TextureOptions, Option<String>) {
    match import_settings::texture_settings(assets, path) {
        Ok(s) => (texture_options_for(&s, path, usage), None),
        Err(e) => (
            texture_options_for(&TextureImportSettings::default(), path, usage),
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
    parse_model_with_progress(assets, path, detail, None)
}

/// [`parse_model`] reporting the geometry processing to `progress` (it stays at zero when
/// the geometry cache already holds the result).
///
/// # Errors
/// The model cannot be read or parsed.
pub fn parse_model_with_progress(
    assets: &dyn AssetSource,
    path: &str,
    detail: ModelDetail,
    progress: Option<&ProcessProgress>,
) -> Result<ParsedModel, String> {
    let (settings, problem) = model_settings(assets, path);
    let mut processing = mesh_processing(&settings);
    if detail == ModelDetail::Layout {
        processing = processing.layout_only();
    }
    // Geometry is processed here (through the cache), the cheap layout pass by the parser.
    let cached = processing.build_geometry && !processing.is_identity();
    let options = ParseOptions {
        decode_textures: detail == ModelDetail::Full,
        processing: if cached {
            MeshProcessing::default()
        } else {
            processing
        },
    };
    let (mut scene, files) = parse_raw(assets, path, options)?;
    if cached {
        process_geometry(assets, path, &mut scene, &processing, progress);
    }
    // After processing, so the geometry cache key does not depend on the import transform.
    if let Some((rotation, scale)) = settings.baked_transform() {
        scene.bake_root_transform(rotation, scale);
    }
    let mut warnings: Vec<String> = problem.into_iter().collect();
    warnings.extend(scene.warnings.iter().map(|w| format!("{path}: {w}")));
    let mut files = files;
    let own = apply_image_settings(assets, path, &mut scene, &mut files, &mut warnings);
    if detail == ModelDetail::Full {
        crate::texture_cache::compress_model_textures(
            assets,
            path,
            &settings.embedded_texture_settings(),
            &own,
            &mut scene,
            false,
        );
    }
    Ok(ParsedModel {
        scene,
        files,
        warnings,
    })
}

/// The model at `path` parsed for its textures only (no geometry processing), with every
/// texture its settings compress compressed even without a cache directory, and the entry
/// name and key of each (for the export's bake, `crate::texture_cache::bake_model_textures`).
///
/// # Errors
/// The model cannot be read or parsed, or its settings file is unreadable.
pub(crate) fn parse_model_textures(
    assets: &dyn AssetSource,
    path: &str,
) -> Result<(GltfScene, Vec<Option<(String, geometry_cache::CacheKey)>>), String> {
    let (settings, problem) = model_settings(assets, path);
    if let Some(problem) = problem {
        return Err(problem);
    }
    let options = ParseOptions {
        decode_textures: true,
        processing: MeshProcessing::default(),
    };
    let (mut scene, mut files) = parse_raw(assets, path, options)?;
    let mut warnings = Vec::new();
    let own = apply_image_settings(assets, path, &mut scene, &mut files, &mut warnings);
    let entries = crate::texture_cache::compress_model_textures(
        assets,
        path,
        &settings.embedded_texture_settings(),
        &own,
        &mut scene,
        true,
    );
    Ok((scene, entries))
}

/// Reads and parses the model at `path` with `options`, recording every file read (the
/// model, its settings, external buffers and images) for hot reload.
fn parse_raw(
    assets: &dyn AssetSource,
    path: &str,
    options: ParseOptions,
) -> Result<(GltfScene, Vec<String>), String> {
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
    Ok((scene, files.into_inner()))
}

/// Folder of an exported bundle that holds the processed geometry of its models (a dot
/// folder: no project file can be packed there, see `crate::export::is_packable`).
pub const BAKED_GEOMETRY_DIR: &str = ".ember/geometry";

/// Largest baked geometry entry read or written (bigger models process on load).
pub const MAX_BAKED_GEOMETRY_BYTES: u64 = 1 << 30;

/// Where an exported bundle keeps the processed geometry of the model at `path`.
#[must_use]
pub fn baked_geometry_path(path: &str) -> String {
    format!("{BAKED_GEOMETRY_DIR}/{path}.geom")
}

/// The processed geometry of the model at `path` as a bundle entry
/// ([`baked_geometry_path`]), so an exported game loads it instead of processing the model
/// on every start; `None` when its settings process nothing. Reuses the project's geometry
/// cache entry when it is current, else processes the model (on the calling thread).
///
/// # Errors
/// The model cannot be read or parsed, or the entry is larger than
/// [`MAX_BAKED_GEOMETRY_BYTES`].
pub fn bake_geometry(assets: &dyn AssetSource, path: &str) -> Result<Option<Vec<u8>>, String> {
    let (settings, problem) = model_settings(assets, path);
    if let Some(problem) = problem {
        return Err(problem);
    }
    let processing = mesh_processing(&settings);
    if processing.is_identity() {
        return Ok(None);
    }
    let options = ParseOptions {
        decode_textures: false,
        processing: MeshProcessing::default(),
    };
    let (mut scene, _) = parse_raw(assets, path, options)?;
    let key = geometry_cache::key(&scene, &processing);
    let cached = geometry_cache_file(assets, path)
        .and_then(|file| std::fs::read(file).ok())
        .filter(|entry| geometry_cache::apply(&mut scene.clone(), entry, key).is_ok());
    let entry = match cached {
        Some(entry) => entry,
        None => geometry_cache::process_and_encode(&mut scene, &processing, key),
    };
    if entry.len() as u64 > MAX_BAKED_GEOMETRY_BYTES {
        return Err(format!(
            "{path}: processed geometry is {} MiB, more than a bundle holds per model ({} MiB); it is processed on load",
            entry.len() >> 20,
            MAX_BAKED_GEOMETRY_BYTES >> 20
        ));
    }
    Ok(Some(entry))
}

/// Restores processed geometry baked into the asset source (an exported bundle) when it is
/// there and matches this model and its settings.
fn apply_baked(
    assets: &dyn AssetSource,
    path: &str,
    scene: &mut GltfScene,
    key: geometry_cache::CacheKey,
) -> bool {
    let baked = baked_geometry_path(path);
    if !assets.exists(&baked) {
        return false;
    }
    if assets
        .size(&baked)
        .is_some_and(|size| size > MAX_BAKED_GEOMETRY_BYTES)
    {
        log::warn!("{path}: baked geometry is too large; processing it");
        return false;
    }
    let entry = match assets.read(&baked) {
        Ok(entry) if entry.len() as u64 <= MAX_BAKED_GEOMETRY_BYTES => entry,
        Ok(_) => {
            log::warn!("{path}: baked geometry is too large; processing it");
            return false;
        }
        Err(e) => {
            log::warn!("{path}: baked geometry unreadable ({e}); processing it");
            return false;
        }
    };
    match geometry_cache::apply(scene, &entry, key) {
        Ok(()) => {
            log::debug!("{path}: processed geometry read from the bundle");
            true
        }
        Err(e) => {
            log::warn!("{path}: baked geometry not used ({e}); processing it");
            false
        }
    }
}

/// The cache entry of the model at `path`, one per model (a changed model or settings
/// replace it, so the cache does not grow with every edit).
#[must_use]
pub fn geometry_cache_file(assets: &dyn AssetSource, path: &str) -> Option<std::path::PathBuf> {
    // FNV-1a: a stable file name for the asset path.
    let hash = path.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    Some(
        assets
            .cache_dir()?
            .join("geometry")
            .join(format!("{hash:016x}.geom")),
    )
}

/// Applies `p` to a parsed (unprocessed) model, restoring the result from the geometry
/// cache when it holds this exact input and storing it otherwise. Cache problems only cost
/// time: an unusable entry is processed again and a failed write is logged.
fn process_geometry(
    assets: &dyn AssetSource,
    path: &str,
    scene: &mut GltfScene,
    p: &MeshProcessing,
    progress: Option<&ProcessProgress>,
) {
    let key = geometry_cache::key(scene, p);
    if apply_baked(assets, path, scene, key) {
        return;
    }
    let Some(file) = geometry_cache_file(assets, path) else {
        match progress {
            Some(progress) => process_scene_with_progress(scene, p, progress),
            None => process_scene(scene, p),
        }
        return;
    };
    if let Ok(entry) = std::fs::read(&file) {
        match geometry_cache::apply(scene, &entry, key) {
            Ok(()) => {
                log::debug!("{path}: processed geometry read from {}", file.display());
                return;
            }
            Err(e) => log::debug!("{path}: geometry cache entry not used: {e}"),
        }
    }
    let entry = geometry_cache::process_and_encode_with_progress(scene, p, key, progress);
    let stored = file
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| ember_core::fsutil::atomic_write(&file, &entry));
    if let Err(e) = stored {
        log::warn!(
            "{path}: could not cache processed geometry in {}: {e}",
            file.display()
        );
    }
}

/// Applies the import settings of the external image files a `.gltf` model uses (colour
/// space, largest size and mipmaps; see the module docs) to its decoded textures, and
/// records the settings files for hot reload. Returns the settings applied per texture
/// (`None` for images without settings of their own, which follow the model's).
fn apply_image_settings(
    assets: &dyn AssetSource,
    path: &str,
    scene: &mut GltfScene,
    files: &mut Vec<String>,
    warnings: &mut Vec<String>,
) -> Vec<Option<TextureImportSettings>> {
    let mut seen = std::collections::BTreeSet::new();
    let mut own = vec![None; scene.textures.len()];
    for (texture, own) in scene.textures.iter_mut().zip(&mut own) {
        let Some(image) = texture
            .uri
            .as_deref()
            .and_then(|uri| resolve_relative(path, uri).ok())
        else {
            continue;
        };
        let settings_path = import_settings::settings_path(&image);
        let first = seen.insert(image.clone());
        if first {
            files.push(settings_path.clone());
        }
        // Without a settings file the model's slots decide, as for embedded images.
        if !assets.exists(&settings_path) {
            continue;
        }
        let settings = match import_settings::texture_settings(assets, &image) {
            Ok(s) => s,
            Err(e) => {
                if first {
                    warnings.push(e.to_string());
                }
                continue;
            }
        };
        let usage = if texture.normal {
            TextureUse::Normal
        } else if texture.srgb {
            TextureUse::Color
        } else {
            TextureUse::Data
        };
        let options = texture_options_for(&settings, &image, usage);
        *own = Some(settings);
        texture.srgb = options.srgb;
        texture.mipmaps = options.mipmaps;
        let empty = Rgba8Image {
            width: 0,
            height: 0,
            pixels: Vec::new(),
        };
        let decoded = std::mem::replace(&mut texture.image, empty);
        texture.image = fit_image(decoded, &options);
    }
    own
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
        use ember_renderer::texture_options::BlockCompression;
        let settings = TextureImportSettings {
            color_space: ColorSpace::Auto,
            max_size: Some(300),
            mipmaps: false,
            ..TextureImportSettings::default()
        };
        let o = texture_options_for(&settings, "textures/rock_normal.png", TextureUse::Color);
        // Auto: a normal map is data even in a colour slot; max size snaps to a power of two.
        assert!(!o.srgb);
        assert_eq!(o.max_size, Some(256));
        assert!(!o.mipmaps);
        // Without mipmaps nothing is compressed (pixel art, UI images stay exact).
        assert_eq!(o.compression, BlockCompression::None);
        assert!(texture_options_for(&settings, "textures/rock.png", TextureUse::Color).srgb);
        let forced = TextureImportSettings {
            color_space: ColorSpace::Srgb,
            ..settings
        };
        assert!(texture_options_for(&forced, "textures/rock_normal.png", TextureUse::Data).srgb);
        // Compression by default: BC7 for colour and data, BC5 for normal maps; an sRGB
        // normal map (forced colour space) cannot be BC5.
        let auto = TextureImportSettings::default();
        let format = |s: &TextureImportSettings, usage| {
            texture_options_for(s, "textures/rock.png", usage).compression
        };
        assert_eq!(format(&auto, TextureUse::Color), BlockCompression::Bc7);
        assert_eq!(format(&auto, TextureUse::Data), BlockCompression::Bc7);
        assert_eq!(format(&auto, TextureUse::Normal), BlockCompression::Bc5);
        let srgb = TextureImportSettings {
            color_space: ColorSpace::Srgb,
            ..auto
        };
        assert_eq!(format(&srgb, TextureUse::Normal), BlockCompression::Bc7);
        let off = TextureImportSettings {
            compression: import_settings::TextureCompression::Off,
            ..auto
        };
        assert_eq!(format(&off, TextureUse::Normal), BlockCompression::None);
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
        let (options, problem) = texture_options(&assets, "t/big.png", TextureUse::Color);
        assert!(problem.is_none());
        let image = decode_texture(&assets, "t/big.png", &options).unwrap();
        assert_eq!((image.width, image.height), (64, 32));
        // A broken settings file falls back to the defaults and says why.
        let (options, problem) = texture_options(&assets, "t/bad.png", TextureUse::Color);
        assert_eq!(
            options,
            TextureOptions {
                compression: ember_renderer::texture_options::BlockCompression::Bc7,
                ..TextureOptions::COLOR
            }
        );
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
