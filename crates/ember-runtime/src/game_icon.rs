//! The game's icon on every system: the window icon at run time, the
//! Windows executable's icon (see [`crate::pe_resources`]), the macOS app's
//! `.icns` and the Linux `.desktop` entry's PNG.
//!
//! # Why
//!
//! A shipped game is recognised by its icon in the taskbar, the dock,
//! Explorer, Finder and store libraries; without one it shows the system's
//! generic program icon (or Wine's glass). The game names one square PNG in
//! **File → Project Settings** (`player.icon` in `ember.project.ron`) and
//! every format is derived from it here, at the sizes each system wants.
//! Without one, Ember's own flame icon is used, drawn procedurally so no
//! binary asset has to ship with the engine.

use ember_core::assets::AssetSource;
use image::RgbaImage;
use image::imageops::FilterType;

use crate::pe_resources::IconImage;

/// The sizes of the Windows executable's icon images.
pub const WINDOWS_ICON_SIZES: [u32; 7] = [16, 24, 32, 48, 64, 128, 256];
/// The size of the window icon set at run time.
pub const WINDOW_ICON_SIZE: u32 = 64;
/// The size of the PNG shipped next to a Linux game for its `.desktop` entry.
pub const LINUX_ICON_SIZE: u32 = 256;
/// Smallest icon image recommended (smaller ones look blurry when scaled up).
pub const RECOMMENDED_ICON_SIZE: u32 = 256;
/// Largest icon image side accepted (pixels).
pub const MAX_ICON_SIDE: u32 = 8192;
/// Largest icon file accepted (bytes).
pub const MAX_ICON_BYTES: usize = 32 << 20;

/// Errors loading an icon.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum IconError {
    /// The file could not be read.
    #[error("cannot read the icon {path}: {message}")]
    Read {
        /// Project path.
        path: String,
        /// Why.
        message: String,
    },
    /// The file is not an image this engine decodes.
    #[error("the icon {path} is not a PNG or JPEG image ({message})")]
    Decode {
        /// Project path.
        path: String,
        /// Why.
        message: String,
    },
    /// The image is empty or too large.
    #[error(
        "the icon {path} is {width}×{height} pixels; use a square image of 256×256 to {MAX_ICON_SIDE}×{MAX_ICON_SIDE}"
    )]
    Size {
        /// Project path.
        path: String,
        /// Width in pixels.
        width: u32,
        /// Height in pixels.
        height: u32,
    },
}

/// A game icon: an image, or Ember's own icon.
#[derive(Clone, Debug, PartialEq)]
pub enum GameIcon {
    /// Ember's flame (no icon chosen).
    Ember,
    /// The game's image, made square (centred on transparency).
    Image(RgbaImage),
}

impl GameIcon {
    /// Decodes an icon image (PNG or JPEG). `path` names it in errors.
    pub fn decode(path: &str, bytes: &[u8]) -> Result<GameIcon, IconError> {
        if bytes.len() > MAX_ICON_BYTES {
            return Err(IconError::Read {
                path: path.into(),
                message: format!("larger than {} MB", MAX_ICON_BYTES >> 20),
            });
        }
        let reader = image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| IconError::Decode {
                path: path.into(),
                message: e.to_string(),
            })?;
        let (width, height) = reader.into_dimensions().map_err(|e| IconError::Decode {
            path: path.into(),
            message: e.to_string(),
        })?;
        if width == 0 || height == 0 || width > MAX_ICON_SIDE || height > MAX_ICON_SIDE {
            return Err(IconError::Size {
                path: path.into(),
                width,
                height,
            });
        }
        let img = image::load_from_memory(bytes)
            .map_err(|e| IconError::Decode {
                path: path.into(),
                message: e.to_string(),
            })?
            .to_rgba8();
        Ok(GameIcon::Image(square(img)))
    }

    /// Loads the icon a project names (`""`: Ember's icon).
    pub fn load(assets: &dyn AssetSource, path: &str) -> Result<GameIcon, IconError> {
        let path = path.trim();
        if path.is_empty() {
            return Ok(GameIcon::Ember);
        }
        let bytes = assets.read(path).map_err(|e| IconError::Read {
            path: path.into(),
            message: e.to_string(),
        })?;
        Self::decode(path, &bytes)
    }

    /// The side of the source image (`None` for Ember's icon, which is drawn
    /// at any size).
    pub fn source_size(&self) -> Option<u32> {
        match self {
            GameIcon::Ember => None,
            GameIcon::Image(img) => Some(img.width()),
        }
    }

    /// The icon at `size` × `size` pixels (RGBA, straight alpha).
    pub fn image(&self, size: u32) -> IconImage {
        let size = size.clamp(1, 1024);
        let rgba = match self {
            GameIcon::Ember => ember_icon(size),
            GameIcon::Image(img) if img.width() == size => img.as_raw().clone(),
            GameIcon::Image(img) => {
                // Lanczos keeps small icons crisp; scaling up uses a smoother filter.
                let filter = if img.width() > size {
                    FilterType::Lanczos3
                } else {
                    FilterType::CatmullRom
                };
                image::imageops::resize(img, size, size, filter).into_raw()
            }
        };
        IconImage { size, rgba }
    }

    /// The images of the Windows executable's icon.
    pub fn windows_images(&self) -> Vec<IconImage> {
        WINDOWS_ICON_SIZES.iter().map(|&s| self.image(s)).collect()
    }

    /// A PNG of the icon at `size`.
    pub fn png(&self, size: u32) -> Vec<u8> {
        let img = self.image(size);
        encode_png(&img)
    }
}

/// `img` centred on a transparent square.
fn square(img: RgbaImage) -> RgbaImage {
    let (w, h) = img.dimensions();
    if w == h {
        return img;
    }
    let side = w.max(h);
    let mut out = RgbaImage::new(side, side);
    image::imageops::overlay(
        &mut out,
        &img,
        i64::from((side - w) / 2),
        i64::from((side - h) / 2),
    );
    out
}

/// PNG bytes of an icon image (empty if encoding fails, which it does not
/// for valid images).
fn encode_png(img: &IconImage) -> Vec<u8> {
    use image::ImageEncoder;
    let mut png = Vec::new();
    let _ = image::codecs::png::PngEncoder::new(&mut png).write_image(
        &img.rgba,
        img.size,
        img.size,
        image::ExtendedColorType::Rgba8,
    );
    png
}

/// Ember's flame icon at `size` pixels: an orange flame with a yellow core
/// on a dark rounded square, antialiased by supersampling.
pub fn ember_icon(size: u32) -> Vec<u8> {
    const SS: u32 = 3;
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    let n = (size * SS) as f32;
    for py in 0..size {
        for px in 0..size {
            let mut acc = [0.0f32; 4];
            for sy in 0..SS {
                for sx in 0..SS {
                    let u = ((px * SS + sx) as f32 + 0.5) / n;
                    let v = ((py * SS + sy) as f32 + 0.5) / n;
                    let c = ember_sample(u, v);
                    // Premultiplied while averaging.
                    acc[0] += c[0] * c[3];
                    acc[1] += c[1] * c[3];
                    acc[2] += c[2] * c[3];
                    acc[3] += c[3];
                }
            }
            let k = (SS * SS) as f32;
            let a = acc[3] / k;
            let un = |c: f32| {
                if a > 0.0 {
                    ((c / k / a).clamp(0.0, 1.0) * 255.0).round() as u8
                } else {
                    0
                }
            };
            out.extend_from_slice(&[
                un(acc[0]),
                un(acc[1]),
                un(acc[2]),
                (a.clamp(0.0, 1.0) * 255.0).round() as u8,
            ]);
        }
    }
    out
}

/// Inside a flame shaped like a teardrop with a licking tip: a round base
/// at `(0, base)` of radius `r` narrowing up to `tip`.
fn in_flame(x: f32, y: f32, base: f32, r: f32, tip: f32, lean: f32) -> bool {
    let dy = y - base;
    if x * x + dy * dy <= r * r {
        return true;
    }
    if y < base || y > tip {
        return false;
    }
    let t = (y - base) / (tip - base);
    let half = r * (1.0 - t).powf(1.1);
    let centre = lean * (t * std::f32::consts::PI).sin() * t;
    (x - centre).abs() <= half
}

/// The colour (straight RGBA, 0..1) of Ember's icon at `(u, v)` (0..1,
/// top-left origin).
fn ember_sample(u: f32, v: f32) -> [f32; 4] {
    // The rounded square.
    let margin = 0.03;
    let radius = 0.2;
    let qx = ((u - 0.5).abs() - (0.5 - margin - radius)).max(0.0);
    let qy = ((v - 0.5).abs() - (0.5 - margin - radius)).max(0.0);
    if qx * qx + qy * qy > radius * radius {
        return [0.0; 4];
    }
    let x = (u - 0.5) * 2.0;
    let y = (0.5 - v) * 2.0;
    if in_flame(x, y, -0.38, 0.26, 0.28, -0.1) {
        // The yellow core.
        return [1.0, 0.86, 0.42, 1.0];
    }
    if in_flame(x, y, -0.3, 0.44, 0.76, 0.22) {
        // Orange, lighter towards the tip.
        let t = ((y + 0.74) / 1.5).clamp(0.0, 1.0);
        return [1.0, 0.36 + 0.26 * t, 0.12 + 0.06 * t, 1.0];
    }
    let shade = 0.17 - 0.06 * v;
    [shade, shade, shade * 1.12, 1.0]
}

/// The `.icns` file of a macOS app's icon: PNG images from 16 to 1024
/// pixels (normal and Retina sizes).
pub fn icns_bytes(icon: &GameIcon) -> Vec<u8> {
    const ENTRIES: [(&[u8; 4], u32); 10] = [
        (b"icp4", 16),
        (b"icp5", 32),
        (b"ic11", 32),
        (b"icp6", 64),
        (b"ic12", 64),
        (b"ic07", 128),
        (b"ic08", 256),
        (b"ic13", 256),
        (b"ic09", 512),
        (b"ic14", 512),
    ];
    let mut cache: std::collections::BTreeMap<u32, Vec<u8>> = Default::default();
    let mut body = Vec::new();
    for (kind, size) in ENTRIES.iter().chain([(b"ic10", 1024)].iter()) {
        let png = cache.entry(*size).or_insert_with(|| icon.png(*size));
        body.extend_from_slice(*kind);
        body.extend_from_slice(&((png.len() + 8) as u32).to_be_bytes());
        body.extend_from_slice(png);
    }
    let mut out = Vec::with_capacity(body.len() + 8);
    out.extend_from_slice(b"icns");
    out.extend_from_slice(&((body.len() + 8) as u32).to_be_bytes());
    out.extend_from_slice(&body);
    out
}

/// The `.desktop` entry shipped next to a Linux game (`<stem>.desktop`): it
/// starts the executable next to it (`%k` is the entry's own path), and
/// shows the game's name. Its `Icon` names the PNG shipped beside it; desktop
/// menus find it once both are installed (see `docs/shipping.md`).
pub fn desktop_entry(name: &str, stem: &str, comment: &str) -> String {
    let clean = |s: &str| -> String {
        s.chars()
            .filter(|c| !c.is_control())
            .collect::<String>()
            .trim()
            .to_string()
    };
    let name = match clean(name) {
        n if n.is_empty() => stem.to_string(),
        n => n,
    };
    let comment = clean(comment);
    // `sh -c 'exec "$(dirname "$0")/<stem>"' <this file>`, quoted as the
    // desktop entry specification asks: the argument in double quotes with
    // `"` and `$` escaped, then every backslash escaped again.
    let exec = format!(r#"sh -c "exec \\"\\$(dirname \\"\\$0\\")/{stem}\\"" %k"#);
    let mut out = format!(
        "[Desktop Entry]\nType=Application\nName={name}\nExec={exec}\nIcon={stem}\nTerminal=false\nCategories=Game;\nStartupWMClass={stem}\n"
    );
    if !comment.is_empty() {
        out.push_str(&format!("Comment={comment}\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_of(w: u32, h: u32) -> Vec<u8> {
        let img = RgbaImage::from_fn(w, h, |x, _| image::Rgba([x as u8, 0, 0, 255]));
        let mut out = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    #[test]
    fn icons_are_made_square_and_scaled() {
        let icon = GameIcon::decode("icon.png", &png_of(300, 200)).unwrap();
        assert_eq!(icon.source_size(), Some(300));
        let small = icon.image(32);
        assert_eq!(small.size, 32);
        assert_eq!(small.rgba.len(), 32 * 32 * 4);
        // The top rows were padding: transparent.
        assert_eq!(small.rgba[3], 0);
        assert!(small.rgba[16 * 32 * 4 + 16 * 4 + 3] > 200);
        assert_eq!(icon.windows_images().len(), WINDOWS_ICON_SIZES.len());
        assert!(icon.png(16).starts_with(b"\x89PNG"));
    }

    #[test]
    fn bad_icons_are_reported() {
        assert!(matches!(
            GameIcon::decode("a.png", b"not an image"),
            Err(IconError::Decode { .. })
        ));
        let assets = ember_core::assets::FsAssetSource::new(std::env::temp_dir());
        assert!(matches!(
            GameIcon::load(&assets, "surely/not/here.png"),
            Err(IconError::Read { .. })
        ));
        assert_eq!(GameIcon::load(&assets, " "), Ok(GameIcon::Ember));
    }

    #[test]
    fn embers_icon_is_drawn_at_any_size() {
        let icon = GameIcon::Ember;
        let img = icon.image(64);
        assert_eq!(img.rgba.len(), 64 * 64 * 4);
        // The corners are cut round; the middle is the flame.
        assert_eq!(img.rgba[3], 0);
        let mid = (40 * 64 + 32) * 4;
        assert!(
            img.rgba[mid] > 200 && img.rgba[mid + 3] == 255,
            "{:?}",
            &img.rgba[mid..mid + 4]
        );
    }

    #[test]
    fn icns_files_list_every_size() {
        let bytes = icns_bytes(&GameIcon::Image(RgbaImage::from_pixel(
            64,
            64,
            image::Rgba([10, 20, 30, 255]),
        )));
        assert_eq!(&bytes[0..4], b"icns");
        assert_eq!(
            u32::from_be_bytes(bytes[4..8].try_into().unwrap()) as usize,
            bytes.len()
        );
        let mut at = 8;
        let mut kinds = Vec::new();
        while at < bytes.len() {
            let len = u32::from_be_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
            kinds.push(String::from_utf8_lossy(&bytes[at..at + 4]).to_string());
            assert!(bytes[at + 8..].starts_with(b"\x89PNG"));
            at += len;
        }
        assert_eq!(at, bytes.len());
        assert_eq!(kinds.len(), 11);
        assert!(kinds.contains(&"ic10".to_string()));
    }

    #[test]
    fn desktop_entries_start_the_game_next_to_them() {
        let entry = desktop_entry("Slime\nGrove", "slime-grove", "A slime game");
        assert!(entry.contains("Name=SlimeGrove\n"));
        assert!(
            entry.contains(r#"Exec=sh -c "exec \\"\\$(dirname \\"\\$0\\")/slime-grove\\"" %k"#)
        );
        assert!(entry.contains("Icon=slime-grove\n"));
        assert!(entry.contains("Comment=A slime game\n"));
        assert!(!desktop_entry("", "x", "").contains("Comment"));
    }
}
