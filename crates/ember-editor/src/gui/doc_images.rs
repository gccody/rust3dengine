//! Pictures in the documentation window (`![alt](images/gizmo.png)`).
//!
//! A page names its images relative to itself, like links. The path is
//! resolved inside the documentation folder the page came from (climbing
//! out of it with `..`, an absolute path, a link leaving the folder or a web
//! address is refused: the viewer never reads arbitrary files or goes on the
//! network), and the file is read and decoded on a worker thread so a big
//! screenshot never stalls the editor: the page shows a placeholder until
//! the picture is ready. Files and pictures are bounded ([`MAX_FILE_BYTES`],
//! [`MAX_SOURCE_SIDE`]); a picture wider than [`MAX_SHOWN_SIDE`] pixels is
//! scaled down before it is uploaded, and the cache keeps the most recently
//! shown pictures up to [`MAX_CACHED_BYTES`] of texture memory.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

/// Largest image file read.
pub const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// Largest width or height of an image file decoded.
pub const MAX_SOURCE_SIDE: u32 = 8192;
/// Pictures are scaled down to at most this width and height (pixels).
pub const MAX_SHOWN_SIDE: u32 = 1600;
/// Texture memory the cache keeps at most (RGBA bytes).
pub const MAX_CACHED_BYTES: usize = 96 * 1024 * 1024;
/// Image file types the viewer draws.
const EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "bmp"];

/// Where an image of a page is, or why it is not shown.
pub fn image_file(docs_root: Option<&Path>, page: &str, src: &str) -> Result<PathBuf, String> {
    let src = src.trim();
    let src = src.split(['#', '?']).next().unwrap_or(src);
    if src.contains("://") || src.starts_with("data:") || src.starts_with("mailto:") {
        return Err("web images are not loaded".into());
    }
    let rel = ember_runtime::core::assets::resolve_relative(page, src)
        .map_err(|_| format!("{src} is outside the documentation folder"))?;
    let ext = ember_runtime::core::assets::extension(&rel).unwrap_or_default();
    if !EXTENSIONS.contains(&ext.as_str()) {
        return Err(format!(
            "{src}: not a picture the viewer can draw (png, jpg, gif, webp, bmp)"
        ));
    }
    let Some(root) = docs_root else {
        return Err("pictures are not built into the editor; open the documentation folder".into());
    };
    let file = root.join(&rel);
    // A link inside the folder may still point outside it.
    let (Ok(real_root), Ok(real)) = (root.canonicalize(), file.canonicalize()) else {
        return Err(format!("{rel} was not found"));
    };
    if !real.starts_with(&real_root) {
        return Err(format!("{rel} is outside the documentation folder"));
    }
    Ok(real)
}

/// Reads and decodes an image file within the limits, scaled down to at
/// most [`MAX_SHOWN_SIDE`] pixels across.
pub fn decode(file: &Path) -> Result<egui::ColorImage, String> {
    let meta = std::fs::metadata(file).map_err(|e| e.to_string())?;
    if meta.len() > MAX_FILE_BYTES {
        return Err(format!(
            "the file is larger than {} MB",
            MAX_FILE_BYTES / (1024 * 1024)
        ));
    }
    let bytes = std::fs::read(file).map_err(|e| e.to_string())?;
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SOURCE_SIDE);
    limits.max_image_height = Some(MAX_SOURCE_SIDE);
    limits.max_alloc = Some(512 * 1024 * 1024);
    reader.limits(limits);
    let mut img = reader.decode().map_err(|e| e.to_string())?;
    if img.width() > MAX_SHOWN_SIDE || img.height() > MAX_SHOWN_SIDE {
        img = img.resize(
            MAX_SHOWN_SIDE,
            MAX_SHOWN_SIDE,
            image::imageops::FilterType::Triangle,
        );
    }
    let rgba = img.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Ok(egui::ColorImage::from_rgba_unmultiplied(
        size,
        rgba.as_raw(),
    ))
}

/// What the page shows for an image.
#[derive(Clone)]
pub enum Shown {
    /// Still being read.
    Loading,
    /// Ready: the texture and its size in pixels.
    Ready(egui::TextureHandle, egui::Vec2),
    /// Not shown, and why.
    Failed(String),
}

impl std::fmt::Debug for Shown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Shown::Loading => f.write_str("Loading"),
            Shown::Ready(t, size) => write!(f, "Ready({:?}, {size:?})", t.id()),
            Shown::Failed(e) => write!(f, "Failed({e:?})"),
        }
    }
}

struct Entry {
    shown: Shown,
    bytes: usize,
    used: u64,
}

type Decoded = (PathBuf, Result<egui::ColorImage, String>);

struct Worker {
    jobs: mpsc::Sender<(PathBuf, egui::Context)>,
    results: mpsc::Receiver<Decoded>,
}

/// The documentation window's pictures: decoded off the UI thread, cached
/// by file (see the module docs).
#[derive(Default)]
pub struct DocImages {
    entries: HashMap<PathBuf, Entry>,
    worker: Option<Worker>,
    clock: u64,
}

impl std::fmt::Debug for DocImages {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DocImages")
            .field("entries", &self.entries.len())
            .finish_non_exhaustive()
    }
}

impl DocImages {
    /// The picture of `file` (an [`image_file`] result), asking the worker
    /// to read it the first time.
    pub fn get(&mut self, ctx: &egui::Context, file: &Path) -> Shown {
        self.receive(ctx);
        self.clock += 1;
        if let Some(e) = self.entries.get_mut(file) {
            e.used = self.clock;
            return e.shown.clone();
        }
        let shown = match self.worker() {
            Some(w) if w.jobs.send((file.to_path_buf(), ctx.clone())).is_ok() => Shown::Loading,
            _ => Shown::Failed("cannot start the image reader".into()),
        };
        self.entries.insert(
            file.to_path_buf(),
            Entry {
                shown: shown.clone(),
                bytes: 0,
                used: self.clock,
            },
        );
        shown
    }

    /// Pictures being read.
    pub fn loading(&self) -> usize {
        self.entries
            .values()
            .filter(|e| matches!(e.shown, Shown::Loading))
            .count()
    }

    fn worker(&mut self) -> Option<&Worker> {
        if self.worker.is_none() {
            let (jobs, job_rx) = mpsc::channel::<(PathBuf, egui::Context)>();
            let (done, results) = mpsc::channel::<Decoded>();
            let spawned = std::thread::Builder::new()
                .name("doc-images".into())
                .spawn(move || {
                    for (file, ctx) in job_rx {
                        let r = decode(&file);
                        if done.send((file, r)).is_err() {
                            break;
                        }
                        ctx.request_repaint();
                    }
                });
            if let Err(e) = spawned {
                log::warn!("cannot start the documentation image reader: {e}");
                return None;
            }
            self.worker = Some(Worker { jobs, results });
        }
        self.worker.as_ref()
    }

    /// Takes finished pictures from the worker and uploads them.
    fn receive(&mut self, ctx: &egui::Context) {
        let Some(w) = &self.worker else {
            return;
        };
        let done: Vec<Decoded> = w.results.try_iter().collect();
        for d in done {
            self.accept(ctx, d);
        }
        self.evict();
    }

    /// Stores one decoded picture (uploading it).
    fn accept(&mut self, ctx: &egui::Context, (file, result): Decoded) {
        let Some(entry) = self.entries.get_mut(&file) else {
            return;
        };
        match result {
            Ok(img) => {
                let size = egui::vec2(img.size[0] as f32, img.size[1] as f32);
                entry.bytes = img.size[0] * img.size[1] * 4;
                let name = format!("doc-image:{}", file.display());
                let tex = ctx.load_texture(name, img, egui::TextureOptions::LINEAR);
                entry.shown = Shown::Ready(tex, size);
            }
            Err(e) => entry.shown = Shown::Failed(e),
        }
    }

    /// Waits for the worker's next picture (tests).
    #[cfg(test)]
    pub(crate) fn wait_one(&mut self, ctx: &egui::Context) {
        let w = self.worker.as_ref().expect("a worker");
        let d = w
            .results
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("the worker answers");
        self.accept(ctx, d);
    }

    /// Drops the least recently shown pictures beyond the memory budget.
    fn evict(&mut self) {
        let mut total: usize = self.entries.values().map(|e| e.bytes).sum();
        while total > MAX_CACHED_BYTES {
            let Some(oldest) = self
                .entries
                .iter()
                .filter(|(_, e)| e.bytes > 0)
                .min_by_key(|(_, e)| e.used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(e) = self.entries.remove(&oldest) {
                total -= e.bytes;
            }
        }
    }
}

/// Draws an image of a page: the picture scaled to fit the width (never
/// enlarged), a placeholder while it loads, or its alt text and the reason
/// when it cannot be shown.
pub fn image_ui(
    u: &mut egui::Ui,
    images: &mut DocImages,
    file: Result<PathBuf, String>,
    alt: &str,
) {
    let shown = match file {
        Ok(f) => images.get(u.ctx(), &f),
        Err(e) => Shown::Failed(e),
    };
    match shown {
        Shown::Ready(tex, size) => {
            let scale = (u.available_width() / size.x).min(1.0);
            let r = u.add(egui::Image::new(egui::load::SizedTexture::new(
                tex.id(),
                size * scale,
            )));
            if !alt.is_empty() {
                r.on_hover_text(alt);
            }
        }
        Shown::Loading => {
            u.horizontal(|u| {
                u.spinner();
                u.label(egui::RichText::new(alt).weak());
            });
        }
        Shown::Failed(why) => {
            let text = if alt.is_empty() {
                format!("[image: {why}]")
            } else {
                format!("[image: {alt}: {why}]")
            };
            u.label(egui::RichText::new(text).weak().italics());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(path: &Path, w: u32, h: u32) {
        image::RgbaImage::from_pixel(w, h, image::Rgba([200, 30, 30, 255]))
            .save(path)
            .unwrap();
    }

    #[test]
    fn image_paths_stay_inside_the_docs_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("docs");
        std::fs::create_dir_all(root.join("spark/img")).unwrap();
        std::fs::create_dir_all(root.join("img")).unwrap();
        png(&root.join("img/a.png"), 4, 4);
        png(&root.join("spark/img/b.png"), 4, 4);
        png(&dir.path().join("secret.png"), 4, 4);
        let real = |p: &str| root.join(p).canonicalize().unwrap();
        // Relative to the page, `..` allowed within the folder.
        assert_eq!(
            image_file(Some(&root), "spark/spec.md", "img/b.png").unwrap(),
            real("spark/img/b.png")
        );
        assert_eq!(
            image_file(Some(&root), "spark/spec.md", "../img/a.png#x").unwrap(),
            real("img/a.png")
        );
        assert_eq!(
            image_file(Some(&root), "ui.md", "./img/a.png?raw=1").unwrap(),
            real("img/a.png")
        );
        for bad in [
            "../secret.png",
            "/etc/passwd.png",
            "https://x.org/a.png",
            "img/a.txt",
            "img/missing.png",
            "C:/a.png",
        ] {
            assert!(
                image_file(Some(&root), "ui.md", bad).is_err(),
                "{bad} was accepted"
            );
        }
        // Built-in pages have no folder.
        assert!(
            image_file(None, "ui.md", "img/a.png")
                .unwrap_err()
                .contains("built into")
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path().join("secret.png"), root.join("img/link.png"))
                .unwrap();
            assert!(
                image_file(Some(&root), "ui.md", "img/link.png")
                    .unwrap_err()
                    .contains("outside")
            );
        }
    }

    #[test]
    fn big_pictures_are_scaled_down_and_bad_files_refused() {
        let dir = tempfile::tempdir().unwrap();
        let big = dir.path().join("big.png");
        png(&big, 3200, 800);
        let img = decode(&big).unwrap();
        assert_eq!(img.size, [MAX_SHOWN_SIDE as usize, 400]);
        let small = dir.path().join("small.png");
        png(&small, 10, 20);
        assert_eq!(decode(&small).unwrap().size, [10, 20]);
        let junk = dir.path().join("junk.png");
        std::fs::write(&junk, b"not a png").unwrap();
        assert!(decode(&junk).is_err());
        assert!(decode(&dir.path().join("missing.png")).is_err());
    }

    #[test]
    fn pictures_load_off_the_ui_thread_and_are_cached() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.png");
        png(&file, 8, 6);
        let ctx = egui::Context::default();
        let mut images = DocImages::default();
        assert!(matches!(images.get(&ctx, &file), Shown::Loading));
        assert_eq!(images.loading(), 1);
        images.wait_one(&ctx);
        match images.get(&ctx, &file) {
            Shown::Ready(_, size) => assert_eq!(size, egui::vec2(8.0, 6.0)),
            other => panic!("not loaded: {other:?}"),
        }
        assert_eq!(images.loading(), 0);
        // A broken file reports why.
        let junk = dir.path().join("junk.png");
        std::fs::write(&junk, b"nope").unwrap();
        images.get(&ctx, &junk);
        images.wait_one(&ctx);
        assert!(matches!(images.get(&ctx, &junk), Shown::Failed(_)));
    }

    #[test]
    fn the_cache_keeps_the_most_recently_shown() {
        let ctx = egui::Context::default();
        let mut images = DocImages::default();
        let img = || egui::ColorImage::filled([4, 4], egui::Color32::RED);
        for i in 0..3u64 {
            images.entries.insert(
                PathBuf::from(format!("{i}.png")),
                Entry {
                    shown: Shown::Ready(
                        ctx.load_texture("t", img(), Default::default()),
                        egui::vec2(4.0, 4.0),
                    ),
                    bytes: MAX_CACHED_BYTES / 2,
                    used: i,
                },
            );
        }
        images.evict();
        let mut kept: Vec<_> = images.entries.keys().cloned().collect();
        kept.sort();
        assert_eq!(kept, vec![PathBuf::from("1.png"), PathBuf::from("2.png")]);
    }
}
