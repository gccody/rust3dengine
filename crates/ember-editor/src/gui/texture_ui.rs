//! The inspector for image assets: textures with their import settings, HDRI skies and
//! colour LUTs.
//!
//! Clicking an image in the Assets panel shows it here instead of the entity selection
//! (like a material asset). A texture shows what the game will load: the picture at its
//! loaded size, the file and loaded dimensions with the GPU memory they take, and the
//! import settings (colour space, largest size, mipmaps) with Apply and Revert, so trying a
//! smaller size is a deliberate step rather than a reload per click. An HDRI shows its sky
//! rendered around a mirror ball and as a flat panorama; a LUT (a `.cube` file or a PNG
//! strip) shows a reference picture before and after grading, the quickest way to see what
//! a LUT does before putting it on a scene.
//!
//! Reading and decoding happens on a worker thread (a 4K HDRI takes a moment), so the
//! inspector stays responsive; the pixel work lives in plain functions with unit tests.

use std::sync::mpsc;

use egui::{ColorImage, RichText, TextureHandle, Ui};
use ember_runtime::core::EntityId;
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::glam::Vec3;
use ember_runtime::renderer::ColorLut;
use ember_runtime::renderer::image_data::Rgba8Image;
use ember_runtime::renderer::texture_options::{TextureOptions, fit_image};

use super::assets::{AssetKind, kind_of};
use super::icons;
use super::previews::INSPECTOR_SIZE;
use super::state::UiState;
use super::theme::PALETTE;
use super::widgets;
use crate::core::{
    ColorSpace, EditorCore, TEXTURE_SIZES, TextureCompression, TextureImportSettings, TextureInfo,
};

/// Largest edge of the decoded copy kept for the picture (the loaded size is simulated
/// from it).
const SOURCE_EDGE: u32 = 1024;
/// Largest edge of the picture drawn in the inspector.
const PICTURE_EDGE: u32 = 256;
/// Image files bigger than this are not decoded for the picture.
const MAX_PICTURE_FILE_BYTES: u64 = 128 * 1024 * 1024;
/// HDRI files bigger than this get no panorama (the ball preview still renders).
const MAX_PANORAMA_FILE_BYTES: u64 = 256 * 1024 * 1024;
/// Size of the LUT reference picture.
const REFERENCE_SIZE: (u32, u32) = (192, 128);

/// What the worker thread decodes for the inspector.
#[derive(Debug, Default)]
pub struct Decoded {
    /// The image (textures, LUT strips), downscaled to at most [`SOURCE_EDGE`].
    pub source: Option<Rgba8Image>,
    /// HDRI: tonemapped panorama, width × height.
    pub panorama: Option<Rgba8Image>,
    /// HDRI: pixel size of the file.
    pub hdri_size: Option<(u32, u32)>,
    /// LUT: the reference picture graded by it.
    pub graded: Option<Rgba8Image>,
    /// LUT: edge length.
    pub lut_size: Option<u32>,
    /// Size of the file in bytes.
    pub file_bytes: u64,
    /// Why something could not be decoded.
    pub error: Option<String>,
}

/// Modification times of a texture's settings file and image.
type FileStamps = (Option<std::time::SystemTime>, Option<std::time::SystemTime>);

/// The asset shown in the inspector (see the module docs).
pub struct TextureAssetView {
    /// Project path of the image, HDRI or LUT.
    pub path: String,
    /// The entity selection when the asset was opened: selecting something else returns the
    /// inspector to entities.
    pub selection: Vec<EntityId>,
    /// Import settings on disk (textures).
    pub saved: TextureImportSettings,
    /// Import settings being edited (applied with Apply).
    pub edited: TextureImportSettings,
    /// File and loaded size (textures).
    pub info: Option<TextureInfo>,
    /// Modification times of the settings file and the image when they were last read
    /// (successfully or not): the panel reads them again only when either changes, never
    /// every frame, even while the image cannot be read.
    read_stamps: Option<FileStamps>,
    /// Decoded pixels, once the worker is done.
    pub decoded: Option<Decoded>,
    /// The worker's result channel.
    pending: Option<mpsc::Receiver<Decoded>>,
    /// The picture and the size it was made for.
    picture: Option<(Option<u32>, TextureHandle)>,
    /// HDRI panorama, LUT before and after.
    extra: Vec<TextureHandle>,
    /// The last error of reading or applying settings.
    pub error: Option<String>,
    /// An entity was clicked since it opened (see [`TextureAssetView::dismiss`]).
    dismissed: bool,
}

impl std::fmt::Debug for TextureAssetView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextureAssetView")
            .field("path", &self.path)
            .field("saved", &self.saved)
            .field("edited", &self.edited)
            .field("info", &self.info)
            .field("decoding", &self.pending.is_some())
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl TextureAssetView {
    /// Opens `path` with the current entity selection (decoding starts on the first draw).
    pub fn new(path: &str, selection: &[EntityId]) -> Self {
        Self {
            path: path.to_string(),
            selection: selection.to_vec(),
            saved: TextureImportSettings::default(),
            edited: TextureImportSettings::default(),
            info: None,
            read_stamps: None,
            decoded: None,
            pending: None,
            picture: None,
            extra: Vec::new(),
            error: None,
            dismissed: false,
        }
    }

    /// Whether the view still applies (the entity selection did not change and no entity
    /// was clicked).
    pub fn still_current(&self, selection: &[EntityId]) -> bool {
        !self.dismissed && self.selection == selection
    }

    /// Gives way to the entity inspector: an entity was clicked, even one that was already
    /// selected (the selection does not change then, but the click asks for the entity).
    pub fn dismiss(&mut self) {
        self.dismissed = true;
    }

    /// Whether the edited settings differ from the saved ones.
    pub fn dirty(&self) -> bool {
        self.edited.sanitized() != self.saved
    }

    /// The current modification times of the settings file and the image.
    fn stamps(&self, core: &EditorCore) -> FileStamps {
        (
            core.assets
                .modified(&crate::core::import_settings_path(&self.path)),
            core.assets.modified(&self.path),
        )
    }

    /// Reads the settings and info again when the settings file or the image changed on
    /// disk (edits not applied yet are kept). A failure is kept until one of them changes.
    pub fn sync(&mut self, core: &EditorCore) {
        if kind_of(&self.path) != AssetKind::Image {
            return;
        }
        let stamps = self.stamps(core);
        if self.read_stamps == Some(stamps) {
            return;
        }
        let keep_edits = self.info.is_some() && self.dirty();
        match core.texture_import_settings(&self.path) {
            Ok(s) => {
                self.saved = s;
                if !keep_edits {
                    self.edited = s;
                }
                self.error = None;
            }
            Err(e) => self.error = Some(e.to_string()),
        }
        match core.texture_info(&self.path) {
            Ok(i) => self.info = Some(i),
            Err(e) => {
                self.info = None;
                self.error = Some(e.to_string());
            }
        }
        self.read_stamps = Some(stamps);
    }

    /// Stores the edited settings.
    pub fn apply(&mut self, core: &mut EditorCore) -> Result<(), String> {
        let stored = core
            .set_texture_import_settings(&self.path, self.edited)
            .map_err(|e| e.to_string())?;
        self.saved = stored;
        self.edited = stored;
        self.info = core.texture_info(&self.path).ok();
        self.read_stamps = Some(self.stamps(core));
        Ok(())
    }

    /// Drops the edits.
    pub fn revert(&mut self) {
        self.edited = self.saved;
    }

    /// Starts decoding on a worker thread (once).
    fn start_decode(&mut self, assets: std::sync::Arc<FsAssetSource>) {
        if self.decoded.is_some() || self.pending.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let path = self.path.clone();
        let spawned = std::thread::Builder::new()
            .name("texture-inspector".into())
            .spawn(move || {
                // The receiver may be gone (the view closed); nothing to report then.
                let _ = tx.send(decode(assets.as_ref(), &path));
            });
        match spawned {
            Ok(_) => self.pending = Some(rx),
            Err(e) => {
                self.decoded = Some(Decoded {
                    error: Some(format!("could not start decoding: {e}")),
                    ..Decoded::default()
                });
            }
        }
    }

    /// Takes the worker's result when it is ready.
    fn poll(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.pending else { return };
        match rx.try_recv() {
            Ok(d) => {
                self.extra.clear();
                for (name, img) in [("panorama", &d.panorama), ("graded", &d.graded)] {
                    if let Some(img) = img {
                        self.extra
                            .push(load(ctx, &format!("{name}:{}", self.path), img, false));
                    }
                }
                if d.lut_size.is_some() && d.graded.is_some() {
                    let reference = lut_reference();
                    self.extra.insert(
                        0,
                        load(ctx, &format!("reference:{}", self.path), &reference, false),
                    );
                }
                self.decoded = Some(d);
                self.pending = None;
            }
            Err(mpsc::TryRecvError::Empty) => ctx.request_repaint(),
            Err(mpsc::TryRecvError::Disconnected) => {
                self.pending = None;
                self.decoded = Some(Decoded {
                    error: Some("decoding stopped unexpectedly".into()),
                    ..Decoded::default()
                });
            }
        }
    }
}

fn load(ctx: &egui::Context, name: &str, img: &Rgba8Image, nearest: bool) -> TextureHandle {
    let color =
        ColorImage::from_rgba_unmultiplied([img.width as usize, img.height as usize], &img.pixels);
    ctx.load_texture(
        name,
        color,
        if nearest {
            egui::TextureOptions::NEAREST
        } else {
            egui::TextureOptions::LINEAR
        },
    )
}

/// Whether an image of this size is a LUT strip (`size² × size` pixels).
pub fn is_lut_strip(width: u32, height: u32) -> bool {
    (ember_runtime::renderer::lut::MIN_LUT_SIZE..ember_runtime::renderer::lut::MAX_LUT_SIZE)
        .contains(&height)
        && height.checked_mul(height) == Some(width)
}

/// The LUT reference picture: a hue sweep fading to white and black, a grey ramp and a row
/// of skin, foliage and sky tones (sRGB).
pub fn lut_reference() -> Rgba8Image {
    let (w, h) = REFERENCE_SIZE;
    let mut pixels = Vec::with_capacity((w * h * 4) as usize);
    let swatches: [[u8; 3]; 8] = [
        [233, 189, 160],
        [198, 134, 103],
        [141, 85, 54],
        [86, 130, 60],
        [52, 88, 41],
        [120, 170, 220],
        [60, 100, 170],
        [220, 200, 120],
    ];
    for y in 0..h {
        for x in 0..w {
            let u = x as f32 / (w - 1) as f32;
            let rgb = if y < h * 5 / 8 {
                // Hue across, white at the top, full in the middle, black at the bottom.
                let v = y as f32 / (h * 5 / 8 - 1) as f32;
                let hue = hue_rgb(u);
                let c = if v < 0.5 {
                    Vec3::ONE.lerp(hue, v * 2.0)
                } else {
                    hue.lerp(Vec3::ZERO, (v - 0.5) * 2.0)
                };
                (c * 255.0).round().to_array().map(|v| v as u8)
            } else if y < h * 6 / 8 {
                let g = (u * 255.0).round() as u8;
                [g, g, g]
            } else {
                swatches[((u * swatches.len() as f32) as usize).min(swatches.len() - 1)]
            };
            pixels.extend([rgb[0], rgb[1], rgb[2], 255]);
        }
    }
    Rgba8Image {
        width: w,
        height: h,
        pixels,
    }
}

fn hue_rgb(h: f32) -> Vec3 {
    let k = |n: f32| {
        let k = (n + h * 6.0) % 6.0;
        1.0 - k.min(4.0 - k).clamp(0.0, 1.0)
    };
    Vec3::new(k(5.0), k(3.0), k(1.0))
}

/// `image` graded by `lut` (applied to the sRGB-encoded values, like the renderer applies it
/// after tonemapping).
pub fn grade(lut: &ColorLut, image: &Rgba8Image) -> Rgba8Image {
    let pixels = image
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| {
            let c = Vec3::new(f32::from(p[0]), f32::from(p[1]), f32::from(p[2])) / 255.0;
            let g = (lut.sample(c).clamp(Vec3::ZERO, Vec3::ONE) * 255.0).round();
            [g.x as u8, g.y as u8, g.z as u8, p[3]]
        })
        .collect();
    Rgba8Image {
        width: image.width,
        height: image.height,
        pixels,
    }
}

/// A linear HDR equirectangular image as a small tonemapped sRGB panorama (exposure set so
/// the median luminance lands at mid grey, Reinhard curve).
pub fn panorama(width: u32, height: u32, pixels: &[f32], out_width: u32) -> Option<Rgba8Image> {
    if width == 0 || height == 0 || pixels.len() != (width as usize * height as usize * 4) {
        return None;
    }
    let out_w = out_width.clamp(1, width.max(1));
    let out_h = (u64::from(out_w) * u64::from(height) / u64::from(width)).max(1) as u32;
    let sample = |x: u32, y: u32| -> Vec3 {
        // Box filter over the source texels of this output texel.
        let x0 = x * width / out_w;
        let x1 = ((x + 1) * width / out_w).max(x0 + 1).min(width);
        let y0 = y * height / out_h;
        let y1 = ((y + 1) * height / out_h).max(y0 + 1).min(height);
        let mut sum = Vec3::ZERO;
        let mut n = 0.0;
        // At most 8 × 8 taps per texel keeps big skies fast.
        let sx = ((x1 - x0) / 8).max(1);
        let sy = ((y1 - y0) / 8).max(1);
        for yy in (y0..y1).step_by(sy as usize) {
            for xx in (x0..x1).step_by(sx as usize) {
                let i = (yy as usize * width as usize + xx as usize) * 4;
                let c = Vec3::new(pixels[i], pixels[i + 1], pixels[i + 2]);
                if c.is_finite() {
                    sum += c.max(Vec3::ZERO);
                    n += 1.0;
                }
            }
        }
        if n > 0.0 { sum / n } else { Vec3::ZERO }
    };
    let mut linear = Vec::with_capacity((out_w * out_h) as usize);
    for y in 0..out_h {
        for x in 0..out_w {
            linear.push(sample(x, y));
        }
    }
    let mut lum: Vec<f32> = linear
        .iter()
        .map(|c| c.dot(Vec3::new(0.2126, 0.7152, 0.0722)))
        .collect();
    lum.sort_by(f32::total_cmp);
    let median = lum.get(lum.len() / 2).copied().unwrap_or(0.18).max(1e-4);
    let exposure = 0.18 / median;
    let encode = |v: f32| -> u8 {
        let v = v / (1.0 + v);
        let s = if v <= 0.003_130_8 {
            v * 12.92
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        };
        (s.clamp(0.0, 1.0) * 255.0).round() as u8
    };
    let pixels = linear
        .iter()
        .flat_map(|c| {
            let c = *c * exposure;
            [encode(c.x), encode(c.y), encode(c.z), 255]
        })
        .collect();
    Some(Rgba8Image {
        width: out_w,
        height: out_h,
        pixels,
    })
}

/// The CPU work of the view (runs on the worker thread).
pub fn decode(assets: &dyn AssetSource, path: &str) -> Decoded {
    let mut out = Decoded {
        file_bytes: assets.size(path).unwrap_or(0),
        ..Decoded::default()
    };
    let result: Result<(), String> = (|| {
        match kind_of(path) {
            AssetKind::Hdri => {
                if out.file_bytes > MAX_PANORAMA_FILE_BYTES {
                    return Err("too large for a panorama preview".into());
                }
                let bytes = assets.read(path).map_err(|e| e.to_string())?;
                let hdr = ember_runtime::renderer::image_data::decode_hdr(&bytes)
                    .map_err(|e| e.to_string())?;
                out.hdri_size = Some((hdr.width, hdr.height));
                out.panorama = panorama(hdr.width, hdr.height, &hdr.pixels, 512);
            }
            AssetKind::Lut => {
                let bytes = assets.read(path).map_err(|e| e.to_string())?;
                let lut = ColorLut::from_file_bytes(path, &bytes).map_err(|e| e.to_string())?;
                out.lut_size = Some(lut.size());
                out.graded = Some(grade(&lut, &lut_reference()));
            }
            _ => {
                if out.file_bytes > MAX_PICTURE_FILE_BYTES {
                    return Err("too large to preview".into());
                }
                let bytes = assets.read(path).map_err(|e| e.to_string())?;
                let image = ember_runtime::renderer::image_data::decode_rgba8(&bytes)
                    .map_err(|e| e.to_string())?;
                if is_lut_strip(image.width, image.height)
                    && let Ok(lut) = ColorLut::from_strip_image(&bytes)
                {
                    out.lut_size = Some(lut.size());
                    out.graded = Some(grade(&lut, &lut_reference()));
                }
                let copy = TextureOptions {
                    max_size: Some(SOURCE_EDGE),
                    ..TextureOptions::COLOR
                };
                out.source = Some(fit_image(image, &copy));
            }
        }
        Ok(())
    })();
    out.error = result.err();
    out
}

/// The picture of a texture as loaded with `settings`: `source` (a copy of the file at
/// most [`SOURCE_EDGE`] wide) fitted to the loaded size, then to at most [`PICTURE_EDGE`].
/// Returns it with whether it is smaller than the picture area (drawn with nearest
/// filtering so the lost detail shows).
pub fn loaded_picture(
    source: &Rgba8Image,
    file_size: (u32, u32),
    settings: &TextureImportSettings,
) -> (Rgba8Image, bool) {
    let (lw, lh) = settings.loaded_size(file_size.0, file_size.1);
    // The loaded size, expressed on the (possibly smaller) source copy.
    let scale = source.width.max(source.height) as f32 / file_size.0.max(file_size.1).max(1) as f32;
    let edge = ((lw.max(lh) as f32 * scale).round() as u32).max(1);
    let loaded = fit_image(
        source.clone(),
        &TextureOptions {
            max_size: Some(edge),
            ..TextureOptions::COLOR
        },
    );
    let pixelated = loaded.width.max(loaded.height) < PICTURE_EDGE;
    let picture = fit_image(
        loaded,
        &TextureOptions {
            max_size: Some(PICTURE_EDGE),
            ..TextureOptions::COLOR
        },
    );
    (picture, pixelated)
}

/// The largest-size choices for an image whose longest edge is `edge`: the file's size,
/// then every power of two below it (plus the current choice when it is not among them).
pub fn max_size_choices(edge: u32, current: Option<u32>) -> Vec<Option<u32>> {
    let mut out = vec![None];
    out.extend(
        TEXTURE_SIZES
            .iter()
            .rev()
            .filter(|&&s| s < edge)
            .map(|&s| Some(s)),
    );
    if let Some(c) = current
        && !out.contains(&Some(c))
    {
        out.push(Some(c));
        out[1..].sort_by(|a, b| b.cmp(a));
    }
    out
}

/// Human size in bytes.
pub fn bytes_label(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1024.0 * 1024.0 {
        format!("{:.1} MB", b / (1024.0 * 1024.0))
    } else if b >= 1024.0 {
        format!("{:.0} KB", b / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

/// What the compression setting gives, for the hint under its combo box.
pub fn compression_hint(settings: &TextureImportSettings) -> &'static str {
    match (settings.compression, settings.mipmaps) {
        (TextureCompression::Auto, true) => {
            "BC7 (BC5 as a normal map): a quarter of the memory, compressed once on a worker and cached. GPUs without BC support load it uncompressed."
        }
        (TextureCompression::Auto, false) => {
            "Not compressed: textures without mipmaps (pixel art, UI) stay exact."
        }
        (TextureCompression::Off, _) => "Uncompressed RGBA8: exact texels, four times the memory.",
    }
}

/// What the automatic colour space resolves to, for the hint under the combo box.
pub fn color_space_hint(info: &TextureInfo, settings: &TextureImportSettings) -> String {
    match (settings.color_space, &info.data_map) {
        (ColorSpace::Auto, Some(kind)) => format!(
            "The name says {kind}: sampled as linear data, also in colour slots."
        ),
        (ColorSpace::Auto, None) => {
            "sRGB in colour slots (base colour, emissive), linear in data slots (normal, roughness, occlusion).".into()
        }
        (ColorSpace::Srgb, _) => "Always decoded as sRGB colour, whatever slot uses it.".into(),
        (ColorSpace::Linear, _) => "Always read as linear data, whatever slot uses it.".into(),
    }
}

/// Opens an image, HDRI or LUT in the inspector (until the entity selection changes).
pub fn open(core: &mut EditorCore, ui: &mut UiState, path: &str) {
    super::material_ui::close_asset(core, ui);
    if ui.texture_asset.as_ref().is_some_and(|v| v.path == path) {
        return;
    }
    ui.texture_asset = Some(TextureAssetView::new(path, core.selection.ids()));
    ui.assets.selected = Some(path.to_string());
}

/// Draws the view. Returns `false` when it was closed (the inspector then shows the
/// entity selection).
pub fn show(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) -> bool {
    egui::Frame::NONE
        .inner_margin(super::material_ui::ASSET_INSPECTOR_MARGIN)
        .show(u, |u| show_body(u, core, ui))
        .inner
}

fn show_body(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) -> bool {
    let Some(mut view) = ui.texture_asset.take() else {
        return false;
    };
    view.sync(core);
    view.start_decode(core.assets.clone());
    view.poll(u.ctx());
    let kind = kind_of(&view.path);
    let (icon, _, label) = super::assets::kind_style(kind);
    let mut open = true;
    // Buttons first (right to left), so a long path is cut with "…" instead of pushing
    // them out of the panel.
    u.horizontal(|u| {
        u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
            if widgets::icon_button(u, icons::X, "Close").clicked() {
                open = false;
            }
            if widgets::icon_button(u, icons::FOLDER_OPEN, "Show in Assets").clicked() {
                super::assets::reveal(ui, &view.path);
            }
            u.with_layout(egui::Layout::left_to_right(egui::Align::Center), |u| {
                u.add(
                    egui::Label::new(
                        RichText::new(format!("{icon}  {}", view.path))
                            .strong()
                            .color(PALETTE.text),
                    )
                    .truncate(),
                )
                .on_hover_text(&view.path);
            });
        });
    });
    if !open {
        return false;
    }
    u.label(RichText::new(label).color(PALETTE.text_dim).small());
    u.separator();
    egui::ScrollArea::vertical()
        .id_salt("texture_asset_view")
        .auto_shrink([false, false])
        .show(u, |u| match kind {
            AssetKind::Hdri => hdri_body(u, core, ui, &view),
            AssetKind::Lut => lut_body(u, &view),
            _ => texture_body(u, core, ui, &mut view),
        });
    ui.texture_asset = Some(view);
    true
}

fn picture_area(u: &mut Ui, tex: Option<&TextureHandle>, aspect: f32, text: &str) {
    let width = (u.available_width() - 8.0).clamp(96.0, PICTURE_EDGE as f32 * 1.25);
    let height = (width / aspect.max(0.05)).min(width * 1.5);
    u.vertical_centered(|u| {
        if let Some(t) = tex {
            u.image((t.id(), egui::vec2(width, height)));
        } else {
            let (rect, _) = u.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
            u.painter().rect_filled(rect, 6.0, PALETTE.bg_raised);
            u.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                text,
                egui::FontId::proportional(12.0),
                PALETTE.text_faint,
            );
        }
    });
}

/// A value in a property row, cut with "…" rather than widening the panel.
fn value_label(u: &mut Ui, text: String) -> egui::Response {
    u.add(egui::Label::new(text).truncate())
}

fn decode_state(view: &TextureAssetView) -> &str {
    match &view.decoded {
        None => "Decoding…",
        Some(d) => d.error.as_deref().unwrap_or("No picture"),
    }
}

fn texture_body(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState, view: &mut TextureAssetView) {
    // The picture follows the edited size, so a smaller choice shows its lost detail.
    let size_key = view.edited.sanitized().max_size;
    if let (Some(d), Some(info)) = (&view.decoded, &view.info)
        && let Some(src) = &d.source
        && view.picture.as_ref().is_none_or(|(k, _)| *k != size_key)
    {
        let (img, pixelated) = loaded_picture(src, (info.width, info.height), &view.edited);
        let tex = load(u.ctx(), &format!("texture:{}", view.path), &img, pixelated);
        view.picture = Some((size_key, tex));
    }
    let aspect = view
        .info
        .as_ref()
        .map_or(1.0, |i| i.width as f32 / i.height.max(1) as f32);
    picture_area(
        u,
        view.picture.as_ref().map(|(_, t)| t),
        aspect,
        decode_state(view),
    );
    if let Some(e) = &view.error {
        u.label(RichText::new(format!("{}  {e}", icons::WARNING)).color(PALETTE.error));
    }
    let Some(info) = view.info.clone() else {
        return;
    };
    u.add_space(4.0);
    widgets::row(u, "File", |u| {
        value_label(
            u,
            format!(
                "{} × {} {} · {}",
                info.width,
                info.height,
                info.format,
                bytes_label(view.decoded.as_ref().map_or(0, |d| d.file_bytes))
            ),
        );
    });
    widgets::row(u, "Loaded", |u| {
        value_label(
            u,
            format!(
                "{} × {} · {} GPU",
                info.loaded_width,
                info.loaded_height,
                bytes_label(info.gpu_bytes)
            ),
        );
    });
    u.add_space(6.0);
    u.label(RichText::new("Import settings").strong());
    let mut cs = ColorSpace::ALL
        .iter()
        .position(|c| *c == view.edited.color_space)
        .unwrap_or(0);
    let names: Vec<&str> = ColorSpace::ALL.iter().map(|c| c.label()).collect();
    if widgets::combo_row(u, "Colour space", "tex_color_space", &mut cs, &names) {
        view.edited.color_space = ColorSpace::ALL[cs];
    }
    widgets::hint(u, &color_space_hint(&info, &view.edited));
    let choices = max_size_choices(info.width.max(info.height), view.edited.max_size);
    let labels: Vec<String> = choices
        .iter()
        .map(|c| match c {
            None => format!("Original ({})", info.width.max(info.height)),
            Some(s) => format!("{s} px"),
        })
        .collect();
    let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    let mut idx = choices
        .iter()
        .position(|c| *c == view.edited.max_size)
        .unwrap_or(0);
    if widgets::combo_row(u, "Max size", "tex_max_size", &mut idx, &label_refs) {
        view.edited.max_size = choices[idx];
    }
    widgets::bool_row(u, "Mipmaps", &mut view.edited.mipmaps);
    if !view.edited.mipmaps {
        widgets::hint(
            u,
            "Without mipmaps the texture shimmers when seen small; keep them for anything but pixel art and UI images shown at their size.",
        );
    }
    let mut comp = TextureCompression::ALL
        .iter()
        .position(|c| *c == view.edited.compression)
        .unwrap_or(0);
    let names: Vec<&str> = TextureCompression::ALL.iter().map(|c| c.label()).collect();
    if widgets::combo_row(u, "Compression", "tex_compression", &mut comp, &names) {
        view.edited.compression = TextureCompression::ALL[comp];
    }
    widgets::hint(u, compression_hint(&view.edited));
    if let Some(d) = &view.decoded
        && let (Some(n), Some(_)) = (d.lut_size, &d.graded)
    {
        u.add_space(6.0);
        lut_section(u, view, n);
    }
    u.add_space(8.0);
    let dirty = view.dirty();
    u.horizontal(|u| {
        if u.add_enabled(
            dirty,
            egui::Button::new(format!("{}  Revert", icons::ARROW_COUNTER_CLOCKWISE)),
        )
        .on_hover_text("Back to the stored settings")
        .clicked()
        {
            view.revert();
        }
        if u.add_enabled(dirty, egui::Button::new(format!("{}  Apply", icons::CHECK)))
            .on_hover_text("Store the settings; every use of the texture reloads with them")
            .clicked()
        {
            match view.apply(core) {
                Ok(()) => {
                    ui.previews.invalidate(&view.path);
                    ui.status(format!("Import settings of {} applied", view.path));
                }
                Err(e) => {
                    view.error = Some(e.clone());
                    ui.error(format!("{}: {e}", view.path));
                }
            }
        }
    });
    if dirty {
        widgets::hint(u, "Changes are not applied yet.");
    }
}

fn lut_section(u: &mut Ui, view: &TextureAssetView, size: u32) {
    u.label(RichText::new(format!("LUT preview ({size}³)")).strong());
    // extra: [reference, graded] for LUTs.
    let (before, after) = (view.extra.first(), view.extra.get(1));
    let aspect = REFERENCE_SIZE.0 as f32 / REFERENCE_SIZE.1 as f32;
    let half = ((u.available_width() - 12.0) / 2.0).max(60.0);
    u.horizontal(|u| {
        for (name, tex) in [("Before", before), ("After", after)] {
            u.vertical(|u| {
                u.label(RichText::new(name).small().color(PALETTE.text_dim));
                match tex {
                    Some(t) => {
                        u.image((t.id(), egui::vec2(half, half / aspect)));
                    }
                    None => {
                        u.allocate_exact_size(
                            egui::vec2(half, half / aspect),
                            egui::Sense::hover(),
                        );
                    }
                }
            });
        }
    });
    widgets::hint(
        u,
        "A reference picture graded by the LUT. Use it on a scene in Scene Settings → Color LUT.",
    );
}

fn lut_body(u: &mut Ui, view: &TextureAssetView) {
    match view.decoded.as_ref().and_then(|d| d.lut_size) {
        Some(n) => {
            lut_section(u, view, n);
            if let Some(d) = &view.decoded {
                widgets::row(u, "File", |u| value_label(u, bytes_label(d.file_bytes)));
            }
        }
        None => {
            let aspect = REFERENCE_SIZE.0 as f32 / REFERENCE_SIZE.1 as f32;
            picture_area(u, None, aspect, decode_state(view));
        }
    }
}

fn hdri_body(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState, view: &TextureAssetView) {
    let side = (u.available_width() - 16.0).clamp(96.0, INSPECTOR_SIZE as f32);
    u.vertical_centered(
        |u| match ui.previews.request(core, &view.path, INSPECTOR_SIZE) {
            Some(tex) => {
                u.image((tex, egui::vec2(side, side)));
            }
            None => {
                let (rect, _) = u.allocate_exact_size(egui::vec2(side, side), egui::Sense::hover());
                u.painter().rect_filled(rect, 6.0, PALETTE.bg_raised);
                let text = ui
                    .previews
                    .error(&view.path, INSPECTOR_SIZE)
                    .map_or("Rendering preview…".to_string(), |e| {
                        format!("No preview: {e}")
                    });
                u.painter().text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    text,
                    egui::FontId::proportional(12.0),
                    PALETTE.text_faint,
                );
            }
        },
    );
    u.add_space(4.0);
    u.label(RichText::new("Panorama").small().color(PALETTE.text_dim));
    picture_area(u, view.extra.first(), 2.0, decode_state(view));
    if let Some(d) = &view.decoded {
        if let Some((w, h)) = d.hdri_size {
            widgets::row(u, "Size", |u| {
                value_label(u, format!("{w} × {h} · {}", bytes_label(d.file_bytes)))
            });
        }
        if let Some(e) = &d.error {
            u.label(RichText::new(format!("{}  {e}", icons::WARNING)).color(PALETTE.error));
        }
    }
    u.add_space(6.0);
    u.horizontal(|u| {
        if widgets::icon_text_button(u, icons::SUN_HORIZON, "Use as sky").clicked() {
            super::commands::drop_asset(core, ui, &view.path, None, None);
        }
        let env = crate::core::PreviewEnvironment::Hdri(view.path.clone());
        if core.preview_environment() != &env
            && widgets::icon_text_button(u, icons::SUN, "Light previews")
                .on_hover_text("Light material and model thumbnails with this sky")
                .clicked()
        {
            super::assets::set_preview_environment(core, ui, env);
        }
    });
    widgets::hint(
        u,
        "The panorama is exposed for its median brightness; the scene's exposure decides how the sky really looks.",
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, rgba: [u8; 4]) -> Rgba8Image {
        Rgba8Image {
            width: w,
            height: h,
            pixels: rgba.repeat((w * h) as usize),
        }
    }

    /// An unreadable image is read once, not every frame: the failure stays until the image
    /// (or its settings file) changes on disk.
    #[test]
    fn failures_are_kept_until_the_files_change() {
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        let file = dir.path().join("art/wall.png");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"not a png").unwrap();
        let stamp = std::fs::metadata(&file).unwrap().modified().unwrap();
        let mut view = TextureAssetView::new("art/wall.png", &[]);
        view.sync(&core);
        assert!(view.info.is_none() && view.error.is_some());
        // Replace the bytes but keep the time: a second sync does not read the file again.
        let png = ember_runtime::renderer::glb::encode_png(8, 4, &[9; 8 * 4 * 4]).unwrap();
        std::fs::write(&file, &png).unwrap();
        let f = std::fs::File::options().write(true).open(&file).unwrap();
        f.set_modified(stamp).unwrap();
        drop(f);
        view.sync(&core);
        assert!(view.info.is_none(), "the failure is cached");
        // A new modification time reads it again.
        let f = std::fs::File::options().write(true).open(&file).unwrap();
        f.set_modified(stamp + std::time::Duration::from_secs(5))
            .unwrap();
        drop(f);
        view.sync(&core);
        assert_eq!(
            view.info.as_ref().map(|i| (i.width, i.height)),
            Some((8, 4))
        );
        assert!(view.error.is_none());
    }

    #[test]
    fn clicking_an_entity_leaves_the_view() {
        let selected = [EntityId(4)];
        let mut ui = UiState {
            texture_asset: Some(TextureAssetView::new("art/wall.png", &selected)),
            ..UiState::default()
        };
        assert!(ui.texture_asset.as_ref().unwrap().still_current(&selected));
        // The same entity clicked again: the selection is unchanged, the view still goes.
        ui.entity_clicked();
        assert!(!ui.texture_asset.as_ref().unwrap().still_current(&selected));
    }

    #[test]
    fn lut_strips_are_recognised_by_size() {
        assert!(is_lut_strip(1024, 32));
        assert!(is_lut_strip(256, 16));
        assert!(!is_lut_strip(512, 32));
        assert!(!is_lut_strip(1, 1));
        assert!(!is_lut_strip(u32::MAX, 65_536));
    }

    #[test]
    fn identity_luts_leave_the_reference_alone_and_others_grade_it() {
        let reference = lut_reference();
        assert_eq!(
            reference.pixels.len(),
            (REFERENCE_SIZE.0 * REFERENCE_SIZE.1 * 4) as usize
        );
        let same = grade(&ColorLut::identity(17), &reference);
        let diff = same
            .pixels
            .iter()
            .zip(&reference.pixels)
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap();
        assert!(diff <= 1, "identity changed a value by {diff}");
        // An inverting LUT.
        let n = 2;
        let entries = (0..n * n * n)
            .map(|i| {
                let (r, g, b) = (i % n, (i / n) % n, i / (n * n));
                Vec3::ONE - Vec3::new(r as f32, g as f32, b as f32)
            })
            .collect();
        let inverted = grade(&ColorLut::from_entries(n, entries).unwrap(), &reference);
        assert_eq!(inverted.pixels[0], 255 - reference.pixels[0]);
        assert_eq!(inverted.pixels[3], 255, "alpha kept");
    }

    #[test]
    fn panoramas_are_exposed_for_mid_grey() {
        let (w, h) = (64, 32);
        let mut px = Vec::new();
        for y in 0..h {
            for _ in 0..w {
                let v = if y < h / 2 { 50.0 } else { 0.5 };
                px.extend([v, v, v, 1.0]);
            }
        }
        let p = panorama(w, h, &px, 16).unwrap();
        assert_eq!((p.width, p.height), (16, 8));
        let top = p.pixels[0];
        let bottom = p.pixels[p.pixels.len() - 4];
        assert!(top > bottom, "{top} > {bottom}");
        assert!(top < 255 && bottom > 0);
        assert!(panorama(0, 0, &[], 16).is_none());
        assert!(panorama(4, 4, &[1.0; 3], 16).is_none());
        // Non-finite texels do not poison the picture.
        let mut bad = px.clone();
        bad[0] = f32::NAN;
        bad[5] = f32::INFINITY;
        assert!(panorama(w, h, &bad, 16).is_some());
    }

    #[test]
    fn pictures_follow_the_loaded_size() {
        let src = solid(1024, 512, [10, 20, 30, 255]);
        let big = TextureImportSettings::default();
        let (pic, pixelated) = loaded_picture(&src, (4096, 2048), &big);
        assert_eq!((pic.width, pic.height), (PICTURE_EDGE, PICTURE_EDGE / 2));
        assert!(!pixelated);
        let small = TextureImportSettings {
            max_size: Some(64),
            ..big
        };
        let (pic, pixelated) = loaded_picture(&src, (4096, 2048), &small);
        // 64 px of 4096 on a 1024 copy: 16 px.
        assert_eq!((pic.width, pic.height), (16, 8));
        assert!(pixelated);
    }

    #[test]
    fn size_choices_only_shrink() {
        assert_eq!(
            max_size_choices(300, None),
            vec![None, Some(256), Some(128), Some(64), Some(32)]
        );
        assert_eq!(max_size_choices(32, None), vec![None]);
        // A stored choice at or above the file's size stays selectable.
        assert_eq!(
            max_size_choices(100, Some(512)),
            vec![None, Some(512), Some(64), Some(32)]
        );
        assert_eq!(bytes_label(512), "512 B");
        assert_eq!(bytes_label(4 << 20), "4.0 MB");
    }

    #[test]
    fn decoding_reports_problems_instead_of_failing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("broken.png"), b"not a png").unwrap();
        std::fs::write(
            dir.path().join("warm.cube"),
            "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n",
        )
        .unwrap();
        let assets = FsAssetSource::new(dir.path());
        let d = decode(&assets, "broken.png");
        assert!(d.error.is_some() && d.source.is_none());
        let d = decode(&assets, "warm.cube");
        assert_eq!(d.lut_size, Some(2));
        assert!(d.graded.is_some(), "{:?}", d.error);
        let d = decode(&assets, "missing.hdr");
        assert!(d.error.is_some());
    }
}
