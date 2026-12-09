//! Block-compressed textures: where they are stored and how a load finds them.
//!
//! Compressing a texture (BC7/BC5, [`ember_renderer::texture_compress`]) takes a quarter of
//! a second for a 2K image, far too slow for every load. So the result is stored and
//! reused while the image and its settings are unchanged:
//!
//! * the editor and development builds keep it in the project's cache directory
//!   (`<project>/.ember/cache/textures`, [`AssetSource::cache_dir`]), one entry per image
//!   and format, replaced when the image or its settings change;
//! * exported games carry it in the bundle (`.ember/textures`, written by the export with
//!   [`bake_texture`] and [`bake_model_textures`]). A bundle has no cache directory, so an
//!   image without a baked entry (a texture only a script refers to) is loaded as RGBA8
//!   instead of being compressed at every start.
//!
//! Every entry starts with the key of its input, so a changed image or setting misses, and
//! is validated before use; a damaged entry only costs the time to compress again. When
//! the GPU cannot sample BC formats the renderer uploads RGBA8 instead (the host decodes
//! the image again for that; see `SceneRenderer`).

use std::path::PathBuf;

use ember_core::assets::AssetSource;
use ember_core::import_settings::{self, TextureImportSettings, TextureUse};
use ember_renderer::TextureOptions;
use ember_renderer::geometry_cache::CacheKey;
use ember_renderer::gltf_import::GltfScene;
use ember_renderer::image_data::{Rgba8Image, decode_rgba8};
use ember_renderer::texture_compress::{self, CompressedTexture};
use ember_renderer::texture_options::{BlockCompression, fit_image};
use rayon::prelude::*;

/// Folder of an exported bundle that holds compressed textures (a dot folder: no project
/// file can be packed there, see `crate::export::is_packable`).
pub const BAKED_TEXTURE_DIR: &str = ".ember/textures";

/// Largest compressed texture entry read or written (a 16K BC7 texture with its mips is
/// 341 MiB).
pub const MAX_TEXTURE_ENTRY_BYTES: u64 = 512 << 20;

/// Texture pixels ready to upload.
#[derive(Debug)]
pub enum TexturePixels {
    /// Uncompressed RGBA8, already fitted to the import settings' size.
    Rgba(Rgba8Image),
    /// Block-compressed with its mip chain.
    Compressed(CompressedTexture),
}

impl TexturePixels {
    /// Bytes uploaded to the GPU (for upload budgets).
    #[must_use]
    pub fn byte_size(&self) -> u64 {
        match self {
            Self::Rgba(image) => image.pixels.len() as u64,
            Self::Compressed(t) => t.byte_size() as u64,
        }
    }
}

/// The renderer upload options for texture settings used as `usage` (colour space by use,
/// largest size, mipmaps, and the compressed format: BC5 for normal maps, BC7 otherwise).
#[must_use]
pub fn texture_options_for(
    settings: &TextureImportSettings,
    path: &str,
    usage: TextureUse,
) -> TextureOptions {
    let s = settings.sanitized();
    let srgb = s.srgb(path, usage.srgb());
    let compression = if !s.compresses() {
        BlockCompression::None
    } else if usage == TextureUse::Normal && !srgb {
        BlockCompression::Bc5
    } else {
        BlockCompression::Bc7
    };
    TextureOptions {
        srgb,
        max_size: s.max_size,
        mipmaps: s.mipmaps,
        compression,
    }
}

/// The name of the stored entry for `source` (an asset path, or `model#index` for an image
/// embedded in a model) compressed with `options`: one per source and format, so a new
/// version replaces the old one and the cache does not grow with every edit.
#[must_use]
pub fn entry_name(source: &str, options: &TextureOptions) -> String {
    // FNV-1a: a stable file name for the source.
    let hash = source.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    let format = match options.compression {
        BlockCompression::Bc5 => "bc5",
        _ if options.srgb => "bc7s",
        _ => "bc7",
    };
    format!("{hash:016x}-{format}")
}

/// Where an exported bundle keeps the entry `name` ([`entry_name`]).
#[must_use]
pub fn baked_texture_path(name: &str) -> String {
    format!("{BAKED_TEXTURE_DIR}/{name}.bct")
}

/// The cache file of the entry `name` (`None` without a cache directory).
#[must_use]
pub fn texture_cache_file(assets: &dyn AssetSource, name: &str) -> Option<PathBuf> {
    Some(
        assets
            .cache_dir()?
            .join("textures")
            .join(format!("{name}.bct")),
    )
}

/// The stored entry `name` for the input `key`: baked into the bundle, else in the cache.
fn stored(assets: &dyn AssetSource, name: &str, key: CacheKey) -> Option<CompressedTexture> {
    let baked = baked_texture_path(name);
    if assets.exists(&baked) {
        let fits = assets
            .size(&baked)
            .is_none_or(|size| size <= MAX_TEXTURE_ENTRY_BYTES);
        match assets.read(&baked) {
            Ok(entry) if fits && entry.len() as u64 <= MAX_TEXTURE_ENTRY_BYTES => {
                match texture_compress::decode_entry(&entry, key) {
                    Ok(t) => return Some(t),
                    Err(e) => log::warn!("{baked}: not used ({e})"),
                }
            }
            Ok(_) => log::warn!("{baked}: too large; not used"),
            Err(e) => log::warn!("{baked}: unreadable ({e})"),
        }
    }
    let file = texture_cache_file(assets, name)?;
    let size = std::fs::metadata(&file).ok()?.len();
    if size > MAX_TEXTURE_ENTRY_BYTES {
        return None;
    }
    let entry = std::fs::read(&file).ok()?;
    match texture_compress::decode_entry(&entry, key) {
        Ok(t) => Some(t),
        Err(e) => {
            log::debug!("{}: texture cache entry not used: {e}", file.display());
            None
        }
    }
}

/// Compresses `image` and stores the entry in the cache. `None` (the caller uploads RGBA8)
/// without a cache directory or when compression fails.
fn compress_and_store(
    assets: &dyn AssetSource,
    label: &str,
    name: &str,
    key: CacheKey,
    image: Rgba8Image,
    options: &TextureOptions,
) -> Option<CompressedTexture> {
    let file = texture_cache_file(assets, name)?;
    let texture = match texture_compress::compress(image, options) {
        Ok(t) => t,
        Err(e) => {
            log::warn!("{label}: not compressed ({e})");
            return None;
        }
    };
    let entry = texture_compress::encode_entry(&texture, key);
    let written = file
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| ember_core::fsutil::atomic_write(&file, &entry));
    if let Err(e) = written {
        log::warn!(
            "{label}: could not cache the compressed texture in {}: {e}",
            file.display()
        );
    }
    Some(texture)
}

/// Decodes the image at `path` and fits it to `options` (no compression).
///
/// # Errors
/// The image cannot be read or decoded.
pub fn decode_texture(
    assets: &dyn AssetSource,
    path: &str,
    options: &TextureOptions,
) -> Result<Rgba8Image, String> {
    let bytes = assets.read(path).map_err(|e| e.to_string())?;
    let image = decode_rgba8(&bytes).map_err(|e| e.to_string())?;
    Ok(fit_image(image, options))
}

/// The texture at `path` ready to upload with `options`: a stored compressed entry when
/// there is a current one (the image is then not even decoded), else the image decoded,
/// fitted and, where `options` ask for it and a cache can keep the result, compressed.
///
/// # Errors
/// The image cannot be read or decoded.
pub fn load_texture(
    assets: &dyn AssetSource,
    path: &str,
    options: &TextureOptions,
) -> Result<TexturePixels, String> {
    load_texture_with(assets, path, options, true)
}

/// [`load_texture`] that, with `encode` false, never compresses on this thread: without a
/// current stored entry it returns the RGBA8 image (an interactive host uploads that and
/// compresses in the background; see [`needs_encoding`]).
///
/// # Errors
/// The image cannot be read or decoded.
pub fn load_texture_with(
    assets: &dyn AssetSource,
    path: &str,
    options: &TextureOptions,
    encode: bool,
) -> Result<TexturePixels, String> {
    let bytes = assets.read(path).map_err(|e| e.to_string())?;
    if options.compression == BlockCompression::None {
        let image = decode_rgba8(&bytes).map_err(|e| e.to_string())?;
        return Ok(TexturePixels::Rgba(fit_image(image, options)));
    }
    let name = entry_name(path, options);
    let key = texture_compress::key(&bytes, options);
    if let Some(t) = stored(assets, &name, key) {
        return Ok(TexturePixels::Compressed(t));
    }
    let image = fit_image(decode_rgba8(&bytes).map_err(|e| e.to_string())?, options);
    if !encode || texture_cache_file(assets, &name).is_none() {
        return Ok(TexturePixels::Rgba(image));
    }
    // The fallback when compression fails needs the image after `compress` consumed it.
    match compress_and_store(assets, path, &name, key, image.clone(), options) {
        Some(t) => Ok(TexturePixels::Compressed(t)),
        None => Ok(TexturePixels::Rgba(image)),
    }
}

/// Whether loading the texture at `path` with `options` would compress it (it asks for
/// compression and a cache can keep the result): what [`load_texture_with`] skips when
/// `encode` is false.
#[must_use]
pub fn needs_encoding(assets: &dyn AssetSource, path: &str, options: &TextureOptions) -> bool {
    options.compression != BlockCompression::None
        && texture_cache_file(assets, &entry_name(path, options)).is_some()
}

/// The compressed entry of the texture at `path` used as `usage`, as a bundle entry
/// (`(path in the bundle, bytes)`); `None` when its settings do not compress it. Reuses the
/// cache entry when it is current, else compresses (and caches) it.
///
/// # Errors
/// The image or its settings cannot be read, it cannot be compressed, or the entry is
/// larger than [`MAX_TEXTURE_ENTRY_BYTES`].
pub fn bake_texture(
    assets: &dyn AssetSource,
    path: &str,
    usage: TextureUse,
) -> Result<Option<(String, Vec<u8>)>, String> {
    let settings = import_settings::texture_settings(assets, path).map_err(|e| e.to_string())?;
    let options = texture_options_for(&settings, path, usage);
    if options.compression == BlockCompression::None {
        return Ok(None);
    }
    let bytes = assets.read(path).map_err(|e| format!("{path}: {e}"))?;
    let name = entry_name(path, &options);
    let key = texture_compress::key(&bytes, &options);
    let texture = match stored(assets, &name, key) {
        Some(t) => t,
        None => {
            let image = decode_rgba8(&bytes).map_err(|e| format!("{path}: {e}"))?;
            let image = fit_image(image, &options);
            texture_compress::compress(image, &options).map_err(|e| format!("{path}: {e}"))?
        }
    };
    let entry = texture_compress::encode_entry(&texture, key);
    if entry.len() as u64 > MAX_TEXTURE_ENTRY_BYTES {
        return Err(format!("{path}: compressed texture too large for a bundle"));
    }
    Ok(Some((baked_texture_path(&name), entry)))
}

/// Fits and compresses the textures of a parsed model (see the module docs) and returns
/// the entry name and key of each compressed one. `own` holds, per texture, the import
/// settings of its external image file when it has some (they were applied already);
/// the others follow the model's [`import_settings::ModelImportSettings::texture_max_size`]
/// and `texture_compression`. With `encode` false only stored entries are used (the bake
/// compresses with `encode` true even without a cache).
pub(crate) fn compress_model_textures(
    assets: &dyn AssetSource,
    path: &str,
    model: &TextureImportSettings,
    own: &[Option<TextureImportSettings>],
    scene: &mut GltfScene,
    encode: bool,
) -> Vec<Option<(String, CacheKey)>> {
    let can_cache = assets.cache_dir().is_some();
    scene
        .textures
        .par_iter_mut()
        .enumerate()
        .map(|(i, texture)| {
            let usage = if texture.normal {
                TextureUse::Normal
            } else if texture.srgb {
                TextureUse::Color
            } else {
                TextureUse::Data
            };
            let mut options = match own.get(i).copied().flatten() {
                // Colour space and size were applied with the image's own settings.
                Some(settings) => texture_options_for(&settings, "", usage),
                None => {
                    // An embedded image has no name, so the slot alone decides its colour space.
                    let options = texture_options_for(model, "", usage);
                    let empty = Rgba8Image {
                        width: 0,
                        height: 0,
                        pixels: Vec::new(),
                    };
                    let decoded = std::mem::replace(&mut texture.image, empty);
                    texture.image = fit_image(decoded, &options);
                    options
                }
            };
            options.srgb = texture.srgb;
            if options.srgb && options.compression == BlockCompression::Bc5 {
                options.compression = BlockCompression::Bc7;
            }
            if options.compression == BlockCompression::None || texture.image.pixels.is_empty() {
                return None;
            }
            let name = entry_name(&format!("{path}#{i}"), &options);
            let key = texture_compress::image_key(&texture.image, &options);
            let label = format!("{path} (image {i})");
            let compressed = stored(assets, &name, key).or_else(|| {
                if can_cache {
                    compress_and_store(assets, &label, &name, key, texture.image.clone(), &options)
                } else if encode {
                    texture_compress::compress(texture.image.clone(), &options)
                        .map_err(|e| log::warn!("{label}: not compressed ({e})"))
                        .ok()
                } else {
                    None
                }
            })?;
            texture.compressed = Some(compressed);
            Some((name, key))
        })
        .collect()
}

/// The compressed images of the model at `path` as bundle entries (see
/// [`bake_texture`]).
///
/// # Errors
/// The model cannot be read or parsed, or an entry is larger than
/// [`MAX_TEXTURE_ENTRY_BYTES`].
pub fn bake_model_textures(
    assets: &dyn AssetSource,
    path: &str,
) -> Result<Vec<(String, Vec<u8>)>, String> {
    let (scene, entries) = crate::asset_import::parse_model_textures(assets, path)?;
    let mut out = Vec::new();
    for (texture, entry) in scene.textures.iter().zip(entries) {
        let (Some(compressed), Some((name, key))) = (&texture.compressed, entry) else {
            continue;
        };
        let entry = texture_compress::encode_entry(compressed, key);
        if entry.len() as u64 > MAX_TEXTURE_ENTRY_BYTES {
            return Err(format!("{path}: compressed texture too large for a bundle"));
        }
        out.push((baked_texture_path(&name), entry));
    }
    Ok(out)
}
