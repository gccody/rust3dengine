//! GPU block compression of textures: BC7 for colour and packed data maps, BC5 for normal
//! maps.
//!
//! An RGBA8 texture costs 4 bytes per texel (5.3 with mipmaps): a 2K material with four
//! maps is 85 MiB of video memory. Block compression stores every 4×4 block of texels in
//! 16 bytes, a quarter of that, and the GPU samples it directly (and faster, since four
//! times as many texels fit its caches). BC7 keeps RGBA at close to source quality; BC5
//! stores two channels with the precision of two BC4 blocks, which suits tangent-space
//! normal maps: the shaders reconstruct the third component (`z = sqrt(1 - x² - y²)`), so
//! normal maps are read that way whether compressed or not.
//!
//! Encoding is expensive (BC7 tries many block partitions and endpoint fits: about 40 ms
//! for a 1K texture on 20 threads, 0.2 s for 2K), so [`compress`] runs at import time on
//! worker threads and its result is stored ([`encode_entry`]): in the project's cache
//! directory for the editor and development builds, and baked into exported bundles. An
//! entry starts with a 128-bit [`key`] of its input (the source file's bytes or decoded
//! pixels, the upload options and [`FORMAT_VERSION`]), so a changed image or setting
//! misses instead of drawing stale data, and [`decode_entry`] validates every length
//! against the declared size before anything reaches the GPU.
//!
//! Mipmaps of compressed textures cannot be rendered on the GPU (a compressed format is
//! not a render target), so the chain is built on the CPU ([`mip_chain`]): colour in
//! linear light with premultiplied alpha like [`crate::texture_options::fit_image`], data
//! on its stored values. Block-compressed textures must be a whole number of blocks wide
//! and high, so other sizes are first resampled to the nearest multiple of four (texture
//! coordinates are normalised, so the mapping does not change).
//!
//! Devices without BC support (`wgpu::Features::TEXTURE_COMPRESSION_BC`: some mobile and
//! web GPUs) get RGBA8: [`crate::Renderer::block_compression`] tells hosts whether
//! compressed textures can be uploaded.

use rayon::prelude::*;
use texture_compressor::{Effort, Format, ImageView, Settings};

use crate::error::RenderError;
use crate::geometry_cache::{CacheKey, KeyHasher};
use crate::image_data::Rgba8Image;
use crate::renderer::srgb_to_linear;
use crate::texture_options::{BlockCompression, TextureOptions, resize_image};

/// Version of the entry layout, the mip filter and the encoder settings; bump it whenever
/// any of them changes so old entries miss.
pub const FORMAT_VERSION: u32 = 1;
const MAGIC: &[u8; 8] = b"EMBRTEX\0";
/// Largest edge of a compressed texture (also the largest an entry may declare).
pub const MAX_EDGE: u32 = 16384;
/// Bytes of one compressed 4×4 block (BC5 and BC7 alike).
const BLOCK_BYTES: usize = 16;
/// Bytes of an entry's header.
const HEADER_BYTES: usize = 8 + 4 + 16 + 4 + 4 + 4 + 4;

/// Why a stored entry was not used.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum TextureCacheError {
    /// Not a compressed texture entry.
    #[error("not a compressed texture entry")]
    Magic,
    /// Written by another version of the engine.
    #[error("compressed texture format {0} (this engine reads {FORMAT_VERSION})")]
    Version(u32),
    /// Written for another input (the image or its settings changed).
    #[error("the entry is for another version of the image or its settings")]
    Stale,
    /// The entry's length does not match the size it declares.
    #[error("the entry is truncated or has trailing data")]
    Length,
    /// The header holds impossible values.
    #[error("invalid entry: {0}")]
    Invalid(&'static str),
}

/// A block-compressed texture with its mip chain, ready to upload.
#[derive(Clone, PartialEq, Eq)]
pub struct CompressedTexture {
    /// [`BlockCompression::Bc7`] or [`BlockCompression::Bc5`].
    pub format: BlockCompression,
    /// Sampled as sRGB colour (BC7 only).
    pub srgb: bool,
    /// Width of level 0 in texels (a multiple of 4).
    pub width: u32,
    /// Height of level 0 in texels (a multiple of 4).
    pub height: u32,
    /// The blocks of every mip level, level 0 first, rows of blocks top to bottom.
    pub levels: Vec<Vec<u8>>,
}

impl std::fmt::Debug for CompressedTexture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompressedTexture")
            .field("format", &self.format)
            .field("srgb", &self.srgb)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("levels", &self.levels.len())
            .field("bytes", &self.byte_size())
            .finish()
    }
}

impl CompressedTexture {
    /// The wgpu format the blocks are uploaded as.
    #[must_use]
    pub fn wgpu_format(&self) -> wgpu::TextureFormat {
        match (self.format, self.srgb) {
            (BlockCompression::Bc5, _) => wgpu::TextureFormat::Bc5RgUnorm,
            (_, true) => wgpu::TextureFormat::Bc7RgbaUnormSrgb,
            (_, false) => wgpu::TextureFormat::Bc7RgbaUnorm,
        }
    }

    /// Bytes of all levels (what the texture occupies on the GPU).
    #[must_use]
    pub fn byte_size(&self) -> usize {
        self.levels.iter().map(Vec::len).sum()
    }

    /// Whether the levels have the sizes the format and dimensions call for.
    #[must_use]
    pub fn is_consistent(&self) -> bool {
        self.format != BlockCompression::None
            && self.width.is_multiple_of(4)
            && self.height.is_multiple_of(4)
            && (4..=MAX_EDGE).contains(&self.width)
            && (4..=MAX_EDGE).contains(&self.height)
            && !self.levels.is_empty()
            && self.levels.len() as u32 <= crate::gpu_util::mip_count(self.width, self.height)
            && self
                .levels
                .iter()
                .enumerate()
                .all(|(l, bytes)| bytes.len() == level_bytes(self.width, self.height, l as u32))
    }
}

/// The size a `width × height` image is compressed at: the nearest multiple of four on
/// each axis (at least 4, at most [`MAX_EDGE`]).
#[must_use]
pub fn block_aligned_size(width: u32, height: u32) -> (u32, u32) {
    let align = |v: u32| (v.saturating_add(2) / 4 * 4).clamp(4, MAX_EDGE);
    (align(width), align(height))
}

/// Bytes of mip `level` of a compressed `width × height` texture.
#[must_use]
pub fn level_bytes(width: u32, height: u32, level: u32) -> usize {
    let w = (width >> level).max(1);
    let h = (height >> level).max(1);
    w.div_ceil(4) as usize * h.div_ceil(4) as usize * BLOCK_BYTES
}

/// The key of compressing `source` (an image file's bytes) with `options`.
#[must_use]
pub fn key(source: &[u8], options: &TextureOptions) -> CacheKey {
    let mut h = options_hasher(options);
    h.word(0);
    h.bytes(source);
    h.finish()
}

/// The key of compressing a decoded image (an image embedded in a model) with `options`.
#[must_use]
pub fn image_key(image: &Rgba8Image, options: &TextureOptions) -> CacheKey {
    let mut h = options_hasher(options);
    h.word(1);
    h.word(u64::from(image.width));
    h.word(u64::from(image.height));
    h.bytes(&image.pixels);
    h.finish()
}

fn options_hasher(options: &TextureOptions) -> KeyHasher {
    let mut h = KeyHasher::new();
    h.bytes(MAGIC);
    h.word(u64::from(FORMAT_VERSION));
    h.word(u64::from(options.srgb));
    h.word(options.max_size.map_or(u64::MAX, u64::from));
    h.word(u64::from(options.mipmaps));
    h.word(match options.compression {
        BlockCompression::None => 0,
        BlockCompression::Bc7 => 1,
        BlockCompression::Bc5 => 2,
    });
    h
}

/// Compresses an image already fitted to `options` (see
/// [`crate::texture_options::fit_image`]) into `options.compression`, with a CPU-built mip
/// chain when `options.mipmaps` (see the module docs). Uses the current rayon pool.
///
/// # Errors
/// `options.compression` is [`BlockCompression::None`], the pixel data does not match the
/// size, or the encoder rejects the image.
pub fn compress(
    image: Rgba8Image,
    options: &TextureOptions,
) -> Result<CompressedTexture, RenderError> {
    if options.compression == BlockCompression::None {
        return Err(RenderError::InvalidInput(
            "no block compression format chosen".into(),
        ));
    }
    let expected = image.width as usize * image.height as usize * 4;
    if image.width == 0 || image.height == 0 || image.pixels.len() != expected {
        return Err(RenderError::InvalidInput(format!(
            "expected {expected} bytes of RGBA8 data for a {}x{} image, got {}",
            image.width,
            image.height,
            image.pixels.len()
        )));
    }
    let (w, h) = block_aligned_size(image.width, image.height);
    let image = resize_image(image, w, h, options.srgb);
    let chain = if options.mipmaps {
        mip_chain(image, options.srgb)
    } else {
        vec![image]
    };
    let format = match options.compression {
        BlockCompression::Bc5 => Format::Bc5,
        _ => Format::Bc7,
    };
    let settings = Settings::new(format, Effort::Balanced);
    let encode = |level: &Rgba8Image| -> Result<Vec<u8>, RenderError> {
        let err = |e: texture_compressor::Error| RenderError::InvalidInput(e.to_string());
        let (lw, lh) = (level.width, level.height);
        let blocks = if format == Format::Bc5 {
            let rg: Vec<u8> = level
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|p| [p[0], p[1]])
                .collect();
            let view = ImageView::rg8(&rg, lw, lh, lw as usize * 2).map_err(err)?;
            texture_compressor::encode_parallel(view, &settings)
        } else {
            let view = ImageView::rgba8(&level.pixels, lw, lh, lw as usize * 4).map_err(err)?;
            texture_compressor::encode_parallel(view, &settings)
        };
        blocks.map_err(err)
    };
    let levels = chain.iter().map(encode).collect::<Result<Vec<_>, _>>()?;
    let texture = CompressedTexture {
        format: options.compression,
        srgb: options.srgb && options.compression == BlockCompression::Bc7,
        width: w,
        height: h,
        levels,
    };
    if !texture.is_consistent() {
        return Err(RenderError::InvalidInput(
            "the encoder returned an unexpected amount of data".into(),
        ));
    }
    Ok(texture)
}

/// The full mip chain of `image` (level 0 first, down to 1×1): every level halves the one
/// before with a 2×2 box filter, colour (`srgb`) in linear light with premultiplied
/// alpha, data on its stored values.
#[must_use]
pub fn mip_chain(image: Rgba8Image, srgb: bool) -> Vec<Rgba8Image> {
    let count = crate::gpu_util::mip_count(image.width, image.height) as usize;
    let mut chain = Vec::with_capacity(count);
    chain.push(image);
    if srgb {
        let to_linear: Vec<f32> = (0..=255u8)
            .map(|v| srgb_to_linear([v, 0, 0, 0]).x)
            .collect();
        // Linear [0, 1] at 12 bits to sRGB bytes: finer than any byte step of the output.
        let to_srgb: Vec<u8> = (0..4096)
            .map(|i| {
                let c = i as f32 / 4095.0;
                let s = if c <= 0.003_130_8 {
                    c * 12.92
                } else {
                    1.055 * c.powf(1.0 / 2.4) - 0.055
                };
                (s * 255.0).round().clamp(0.0, 255.0) as u8
            })
            .collect();
        while let Some(next) = chain.last().and_then(|l| {
            half(l, |px| {
                let mut sum = [0f32; 4];
                for p in px {
                    let a = f32::from(p[3]) / 255.0;
                    for c in 0..3 {
                        sum[c] += to_linear[usize::from(p[c])] * a;
                    }
                    sum[3] += a;
                }
                let a = sum[3] / 4.0;
                let enc = |c: f32| {
                    let v = if a > 1e-6 { (c / 4.0) / a } else { 0.0 };
                    to_srgb[(v.clamp(0.0, 1.0) * 4095.0).round() as usize]
                };
                [
                    enc(sum[0]),
                    enc(sum[1]),
                    enc(sum[2]),
                    (a * 255.0).round() as u8,
                ]
            })
        }) {
            chain.push(next);
        }
    } else {
        while let Some(next) = chain.last().and_then(|l| {
            half(l, |px| {
                let mut out = [0u8; 4];
                for (c, o) in out.iter_mut().enumerate() {
                    let sum: u32 = px.iter().map(|p| u32::from(p[c])).sum();
                    *o = ((sum + 2) / 4) as u8;
                }
                out
            })
        }) {
            chain.push(next);
        }
    }
    chain
}

/// The next mip level of `level` (`None` at 1×1): each texel combines the 2×2 texels it
/// covers (edges repeat on an axis of one texel or an odd last column/row).
fn half(
    level: &Rgba8Image,
    combine: impl Fn(&[[u8; 4]; 4]) -> [u8; 4] + Sync,
) -> Option<Rgba8Image> {
    if level.width <= 1 && level.height <= 1 {
        return None;
    }
    let (w, h) = (level.width as usize, level.height as usize);
    let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
    let texels = level.pixels.as_chunks::<4>().0;
    let mut pixels = vec![0u8; nw * nh * 4];
    pixels
        .par_chunks_mut(nw * 4)
        .enumerate()
        .for_each(|(y, row)| {
            let (y0, y1) = ((2 * y).min(h - 1), (2 * y + 1).min(h - 1));
            for (x, out) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let (x0, x1) = ((2 * x).min(w - 1), (2 * x + 1).min(w - 1));
                *out = combine(&[
                    texels[y0 * w + x0],
                    texels[y0 * w + x1],
                    texels[y1 * w + x0],
                    texels[y1 * w + x1],
                ]);
            }
        });
    Some(Rgba8Image {
        width: nw as u32,
        height: nh as u32,
        pixels,
    })
}

/// A stored entry: header (magic, [`FORMAT_VERSION`], `key`, format, sRGB flag, size,
/// level count; little-endian) followed by the blocks of every level.
#[must_use]
pub fn encode_entry(texture: &CompressedTexture, key: CacheKey) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_BYTES + texture.byte_size());
    out.extend_from_slice(MAGIC);
    out.extend(FORMAT_VERSION.to_le_bytes());
    out.extend(key[0].to_le_bytes());
    out.extend(key[1].to_le_bytes());
    let format: u32 = match texture.format {
        BlockCompression::Bc5 => 2,
        _ => 1,
    };
    out.extend((format | (u32::from(texture.srgb) << 8)).to_le_bytes());
    out.extend(texture.width.to_le_bytes());
    out.extend(texture.height.to_le_bytes());
    out.extend((texture.levels.len() as u32).to_le_bytes());
    for level in &texture.levels {
        out.extend_from_slice(level);
    }
    out
}

/// Reads an entry written by [`encode_entry`] for the input `key`. The declared size and
/// level count are checked against the entry's length before anything is copied.
///
/// # Errors
/// See [`TextureCacheError`].
pub fn decode_entry(entry: &[u8], key: CacheKey) -> Result<CompressedTexture, TextureCacheError> {
    if entry.len() < HEADER_BYTES || &entry[..8] != MAGIC {
        return Err(TextureCacheError::Magic);
    }
    let u32_at = |o: usize| {
        let mut b = [0u8; 4];
        b.copy_from_slice(&entry[o..o + 4]);
        u32::from_le_bytes(b)
    };
    let u64_at = |o: usize| {
        let mut b = [0u8; 8];
        b.copy_from_slice(&entry[o..o + 8]);
        u64::from_le_bytes(b)
    };
    let version = u32_at(8);
    if version != FORMAT_VERSION {
        return Err(TextureCacheError::Version(version));
    }
    if [u64_at(12), u64_at(20)] != key {
        return Err(TextureCacheError::Stale);
    }
    let flags = u32_at(28);
    let format = match flags & 0xff {
        1 => BlockCompression::Bc7,
        2 => BlockCompression::Bc5,
        _ => return Err(TextureCacheError::Invalid("unknown format")),
    };
    let srgb = match flags >> 8 {
        0 => false,
        1 if format == BlockCompression::Bc7 => true,
        _ => return Err(TextureCacheError::Invalid("unknown flags")),
    };
    let (width, height, count) = (u32_at(32), u32_at(36), u32_at(40));
    let valid_edge = |v: u32| (4..=MAX_EDGE).contains(&v) && v.is_multiple_of(4);
    if !valid_edge(width) || !valid_edge(height) {
        return Err(TextureCacheError::Invalid("size"));
    }
    if count == 0 || count > crate::gpu_util::mip_count(width, height) {
        return Err(TextureCacheError::Invalid("level count"));
    }
    let sizes: Vec<usize> = (0..count).map(|l| level_bytes(width, height, l)).collect();
    if entry.len() - HEADER_BYTES != sizes.iter().sum::<usize>() {
        return Err(TextureCacheError::Length);
    }
    let mut offset = HEADER_BYTES;
    let levels = sizes
        .iter()
        .map(|&n| {
            let level = entry[offset..offset + n].to_vec();
            offset += n;
            level
        })
        .collect();
    Ok(CompressedTexture {
        format,
        srgb,
        width,
        height,
        levels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 4]) -> Rgba8Image {
        let mut pixels = Vec::new();
        for y in 0..h {
            for x in 0..w {
                pixels.extend(f(x, y));
            }
        }
        Rgba8Image {
            width: w,
            height: h,
            pixels,
        }
    }

    fn options(compression: BlockCompression, srgb: bool) -> TextureOptions {
        TextureOptions {
            srgb,
            compression,
            ..TextureOptions::COLOR
        }
    }

    /// One BC4 block (BC5 is two): enough to check the encoder's output without a BC7
    /// decoder in the tree.
    fn decode_bc4(block: &[u8], out: &mut [u8; 16]) {
        let (r0, r1) = (u32::from(block[0]), u32::from(block[1]));
        let mut palette = [0u32; 8];
        palette[0] = r0;
        palette[1] = r1;
        if r0 > r1 {
            for i in 1..7 {
                palette[i + 1] = ((7 - i as u32) * r0 + i as u32 * r1 + 3) / 7;
            }
        } else {
            for i in 1..5 {
                palette[i + 1] = ((5 - i as u32) * r0 + i as u32 * r1 + 2) / 5;
            }
            palette[6] = 0;
            palette[7] = 255;
        }
        let mut bits = 0u64;
        for (i, b) in block[2..8].iter().enumerate() {
            bits |= u64::from(*b) << (8 * i);
        }
        for (t, o) in out.iter_mut().enumerate() {
            *o = palette[((bits >> (3 * t)) & 7) as usize] as u8;
        }
    }

    #[test]
    fn sizes_align_to_whole_blocks() {
        assert_eq!(block_aligned_size(1024, 512), (1024, 512));
        assert_eq!(block_aligned_size(1023, 601), (1024, 600));
        assert_eq!(block_aligned_size(1, 2), (4, 4));
        assert_eq!(block_aligned_size(u32::MAX, 30_000), (MAX_EDGE, MAX_EDGE));
        assert_eq!(level_bytes(256, 128, 0), 64 * 32 * 16);
        // Levels below one block still take a whole block.
        assert_eq!(level_bytes(256, 128, 8), 16);
        assert_eq!(level_bytes(256, 128, 7), 16);
    }

    #[test]
    fn mips_average_colour_in_linear_light_and_data_as_stored() {
        let checker = image(4, 4, |x, y| {
            if (x + y) % 2 == 0 {
                [255, 255, 255, 255]
            } else {
                [0, 0, 0, 255]
            }
        });
        let colour = mip_chain(checker.clone(), true);
        assert_eq!(colour.len(), 3);
        assert_eq!((colour[1].width, colour[1].height), (2, 2));
        // Half the light: sRGB 188, not 128.
        assert!(
            (186..=189).contains(&colour[1].pixels[0]),
            "{:?}",
            colour[1].pixels
        );
        let data = mip_chain(checker, false);
        assert_eq!(data[1].pixels[0], 128);
        assert_eq!((data[2].width, data[2].height), (1, 1));
        // Transparent texels do not darken the colour of the opaque ones.
        let cutout = image(2, 2, |x, _| {
            if x == 0 {
                [255, 0, 0, 255]
            } else {
                [0, 0, 0, 0]
            }
        });
        let m = mip_chain(cutout, true);
        assert_eq!(&m[1].pixels[..3], &[255, 0, 0]);
        // A strip keeps halving its long axis down to one texel.
        let strip = mip_chain(image(8, 1, |x, _| [x as u8 * 30, 0, 0, 255]), false);
        let sizes: Vec<_> = strip.iter().map(|l| (l.width, l.height)).collect();
        assert_eq!(sizes, [(8, 1), (4, 1), (2, 1), (1, 1)]);
    }

    #[test]
    fn normal_maps_compress_to_two_accurate_channels() {
        let normals = image(64, 32, |x, y| {
            [(x * 4) as u8, (128 + y * 2) as u8, 255, 255]
        });
        let t = compress(normals.clone(), &options(BlockCompression::Bc5, false)).unwrap();
        assert_eq!((t.width, t.height), (64, 32));
        assert_eq!(t.levels.len(), 7);
        assert!(t.is_consistent());
        assert_eq!(t.wgpu_format(), wgpu::TextureFormat::Bc5RgUnorm);
        // Level 0 decodes back within a few steps of the source (gradients are BC4's best
        // case).
        let blocks_w = 16;
        let mut worst = 0i32;
        for (b, block) in t.levels[0].chunks(16).enumerate() {
            let (bx, by) = (b % blocks_w, b / blocks_w);
            let (mut r, mut g) = ([0u8; 16], [0u8; 16]);
            decode_bc4(&block[..8], &mut r);
            decode_bc4(&block[8..], &mut g);
            for i in 0..16 {
                let (x, y) = (bx * 4 + i % 4, by * 4 + i / 4);
                let src = &normals.pixels[(y * 64 + x) * 4..];
                worst = worst
                    .max((i32::from(r[i]) - i32::from(src[0])).abs())
                    .max((i32::from(g[i]) - i32::from(src[1])).abs());
            }
        }
        assert!(worst <= 3, "worst channel error {worst}");
    }

    #[test]
    fn colour_compresses_with_a_mip_chain_and_odd_sizes_align() {
        let img = image(30, 18, |x, y| [x as u8 * 8, y as u8 * 12, 90, 255]);
        let t = compress(img.clone(), &options(BlockCompression::Bc7, true)).unwrap();
        assert_eq!((t.width, t.height), (32, 20));
        assert!(t.srgb);
        assert_eq!(t.wgpu_format(), wgpu::TextureFormat::Bc7RgbaUnormSrgb);
        assert_eq!(t.levels.len(), 6);
        assert!(t.is_consistent());
        let single = TextureOptions {
            mipmaps: false,
            ..options(BlockCompression::Bc7, false)
        };
        let t = compress(img.clone(), &single).unwrap();
        assert_eq!(t.levels.len(), 1);
        assert_eq!(t.wgpu_format(), wgpu::TextureFormat::Bc7RgbaUnorm);
        // Deterministic: the same input gives the same blocks.
        assert_eq!(compress(img.clone(), &single).unwrap(), t);
        assert!(compress(img, &TextureOptions::COLOR).is_err());
        let bad = Rgba8Image {
            width: 4,
            height: 4,
            pixels: vec![0; 3],
        };
        assert!(compress(bad, &options(BlockCompression::Bc7, true)).is_err());
    }

    #[test]
    fn entries_round_trip_and_reject_bad_data() {
        let img = image(16, 8, |x, y| [x as u8 * 16, y as u8 * 32, 0, 255]);
        let o = options(BlockCompression::Bc7, true);
        let t = compress(img.clone(), &o).unwrap();
        let k = image_key(&img, &o);
        let entry = encode_entry(&t, k);
        assert_eq!(decode_entry(&entry, k).unwrap(), t);
        // Another input or setting is another key.
        assert_ne!(image_key(&img, &options(BlockCompression::Bc7, false)), k);
        assert_ne!(key(&img.pixels, &o), k);
        assert_eq!(decode_entry(&entry, [1, 2]), Err(TextureCacheError::Stale));
        assert_eq!(
            decode_entry(&entry[..entry.len() - 1], k),
            Err(TextureCacheError::Length)
        );
        let mut longer = entry.clone();
        longer.push(0);
        assert_eq!(decode_entry(&longer, k), Err(TextureCacheError::Length));
        assert_eq!(decode_entry(b"nonsense", k), Err(TextureCacheError::Magic));
        let mut version = entry.clone();
        version[8] = 99;
        assert_eq!(
            decode_entry(&version, k),
            Err(TextureCacheError::Version(99))
        );
        // Absurd sizes are refused before any allocation.
        let mut huge = entry.clone();
        huge[32..36].copy_from_slice(&(1u32 << 30).to_le_bytes());
        assert_eq!(
            decode_entry(&huge, k),
            Err(TextureCacheError::Invalid("size"))
        );
        let mut levels = entry.clone();
        levels[40..44].copy_from_slice(&40u32.to_le_bytes());
        assert_eq!(
            decode_entry(&levels, k),
            Err(TextureCacheError::Invalid("level count"))
        );
        let mut flags = entry;
        flags[28] = 7;
        assert_eq!(
            decode_entry(&flags, k),
            Err(TextureCacheError::Invalid("unknown format"))
        );
    }

    /// Encoder throughput on a 2K colour texture and a 2K normal map (run with
    /// `cargo test --release -p ember-renderer --lib compression_timings -- --ignored
    /// --nocapture`).
    #[test]
    #[ignore = "timing report, not a check"]
    #[allow(clippy::print_stdout)]
    fn compression_timings() {
        let n = 2048;
        let img = image(n, n, |x, y| {
            let v = ((x as f32 * 0.05).sin() * 60.0 + (y as f32 * 0.031).cos() * 60.0) as i32;
            [(128 + v) as u8, (x / 8) as u8, (y / 8) as u8, 255]
        });
        for (name, o) in [
            ("bc7", options(BlockCompression::Bc7, true)),
            ("bc5", options(BlockCompression::Bc5, false)),
        ] {
            let start = std::time::Instant::now();
            let t = compress(img.clone(), &o).unwrap();
            println!(
                "{name} {n}x{n} + mips: {:.0} ms, {} KiB",
                start.elapsed().as_secs_f64() * 1e3,
                t.byte_size() >> 10
            );
        }
    }
}
