//! Rendered previews of materials, models and HDRI skies: asset browser thumbnails and the
//! material inspector's preview sphere.
//!
//! Users could not tell assets apart by name alone ("which of these twelve
//! `.material.ron` files is the rusty one?"), so these assets get a picture drawn by the
//! engine's own renderer: a material on a sphere, a model framed by its bounds, an HDRI as
//! a sky around a mirror ball. Rendering happens offscreen in a scene renderer of its own
//! (the viewport's caches and level-of-detail memory stay untouched), at most one preview
//! per frame so browsing a folder of models never stalls the editor. Pictures are cached
//! per asset and size with the modification times of the files they depend on (the asset,
//! a material's textures, a model's import settings); a changed file renders again while
//! the old picture stays visible.
//!
//! The panels only *ask* for a preview ([`Previews::request`]); the app renders the queue
//! after the frame's UI ([`Previews::next_job`], [`render`], [`Previews::finish`]), because
//! panels have no access to the GPU. Drawing itself lives in [`crate::asset_preview`],
//! shared with the `asset.preview` RPC method.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant, SystemTime};

use ember_runtime::core::Material;
use ember_runtime::core::assets::AssetSource;

pub use crate::asset_preview::{PreviewJob, PreviewKind, render};
use crate::core::{EditorCore, IMPORT_SUFFIX};

/// Edge length of asset browser thumbnails, in pixels.
pub const THUMBNAIL_SIZE: u32 = 128;
/// Edge length of the material inspector's preview, in pixels.
pub const INSPECTOR_SIZE: u32 = 256;
/// How often a cached preview checks whether its files changed.
const RECHECK: Duration = Duration::from_secs(1);
/// Queued previews at most (requests beyond it are asked again on a later frame).
const MAX_QUEUE: usize = 256;
/// Cached previews at most before the cache is emptied (bounded GPU memory).
const MAX_ENTRIES: usize = 512;

/// Files a preview depends on, with their modification times.
pub type Signature = Vec<(String, Option<SystemTime>)>;

/// A preview to render with the state of its files when it was asked for.
#[derive(Clone, Debug, PartialEq)]
pub struct PreviewTask {
    /// What to render.
    pub job: PreviewJob,
    /// The files' state when the task was made (stored with the result).
    pub signature: Signature,
}

struct Entry {
    signature: Signature,
    texture: Option<egui::TextureHandle>,
    error: Option<String>,
    checked: Instant,
}

/// Cache and render queue of asset previews (see the module docs).
#[derive(Default)]
pub struct Previews {
    entries: HashMap<(String, u32), Entry>,
    queue: VecDeque<(String, u32)>,
    queued: HashSet<(String, u32)>,
}

impl std::fmt::Debug for Previews {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Previews")
            .field("cached", &self.entries.len())
            .field("queued", &self.queue.len())
            .finish()
    }
}

/// The files a preview of `path` depends on and their modification times: the asset, a
/// material's textures, a model's import settings.
pub fn signature(core: &EditorCore, path: &str) -> Signature {
    let assets = core.assets.as_ref();
    let mut files = vec![path.to_string()];
    match PreviewKind::of(path) {
        Some(PreviewKind::Material) => {
            if let Ok(m) = core.cached_material(path) {
                files.extend(material_textures(&m).map(str::to_string));
            }
        }
        Some(PreviewKind::Model) => files.push(format!("{path}{IMPORT_SUFFIX}")),
        _ => {}
    }
    files
        .into_iter()
        .map(|f| {
            let t = assets.modified(&f);
            (f, t)
        })
        .collect()
}

fn material_textures(m: &Material) -> impl Iterator<Item = &str> {
    [
        &m.base_color_texture,
        &m.metallic_roughness_texture,
        &m.normal_texture,
        &m.occlusion_texture,
        &m.emissive_texture,
    ]
    .into_iter()
    .filter_map(|t| t.as_deref())
}

impl Previews {
    /// The preview of `path` at `size` pixels, asking for it to be rendered when it is
    /// missing or its files changed (the previous picture is returned meanwhile). `None`
    /// for assets without previews and until the first picture is ready.
    pub fn request(&mut self, core: &EditorCore, path: &str, size: u32) -> Option<egui::TextureId> {
        PreviewKind::of(path)?;
        let key = (path.to_string(), size);
        let now = Instant::now();
        let (texture, stale) = match self.entries.get_mut(&key) {
            Some(e) => {
                let mut stale = false;
                if now.duration_since(e.checked) >= RECHECK {
                    e.checked = now;
                    stale = signature(core, path) != e.signature;
                }
                (e.texture.as_ref().map(|t| t.id()), stale)
            }
            None => (None, true),
        };
        if stale {
            self.enqueue(key);
        }
        texture
    }

    /// Why the preview of `path` could not be rendered, if it failed.
    pub fn error(&self, path: &str, size: u32) -> Option<&str> {
        self.entries
            .get(&(path.to_string(), size))
            .and_then(|e| e.error.as_deref())
    }

    /// Renders every cached size of `path` again (its file was just written by the editor;
    /// waiting for the periodic check would show the old picture for a moment).
    pub fn invalidate(&mut self, path: &str) {
        let keys: Vec<(String, u32)> = self
            .entries
            .keys()
            .filter(|(p, _)| p == path)
            .cloned()
            .collect();
        for key in keys {
            self.enqueue(key);
        }
    }

    /// Whether previews wait to be rendered.
    pub fn has_work(&self) -> bool {
        !self.queue.is_empty()
    }

    fn enqueue(&mut self, key: (String, u32)) {
        if self.queue.len() < MAX_QUEUE && self.queued.insert(key.clone()) {
            self.queue.push_back(key);
        }
    }

    /// The next preview to render (oldest request first).
    pub fn next_job(&mut self, core: &EditorCore) -> Option<PreviewTask> {
        while let Some(key) = self.queue.pop_front() {
            self.queued.remove(&key);
            let (path, size) = key;
            let Ok(job) = PreviewJob::for_asset(core, &path, size) else {
                continue;
            };
            let signature = signature(core, &path);
            return Some(PreviewTask { job, signature });
        }
        None
    }

    /// Stores a rendered preview (RGBA8, sRGB, top row first) or the reason it failed.
    pub fn finish(
        &mut self,
        ctx: &egui::Context,
        task: PreviewTask,
        result: Result<Vec<u8>, String>,
    ) {
        let PreviewTask { job, signature } = task;
        if self.entries.len() >= MAX_ENTRIES {
            self.entries.clear();
        }
        let key = (job.path.clone(), job.size);
        let previous = self.entries.remove(&key);
        let side = job.size as usize;
        let (texture, error) = match result {
            Ok(pixels) if pixels.len() == side * side * 4 => {
                let image = egui::ColorImage::from_rgba_unmultiplied([side, side], &pixels);
                let name = format!("preview:{}:{}", job.path, job.size);
                (
                    Some(ctx.load_texture(name, image, egui::TextureOptions::LINEAR)),
                    None,
                )
            }
            Ok(_) => (
                previous.and_then(|p| p.texture),
                Some("the renderer returned an image of the wrong size".to_string()),
            ),
            Err(e) => {
                log::debug!("preview of {}: {e}", job.path);
                (None, Some(e))
            }
        };
        self.entries.insert(
            key,
            Entry {
                signature,
                texture,
                error,
                checked: Instant::now(),
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor_with_crate() -> (tempfile::TempDir, EditorCore) {
        let dir = tempfile::tempdir().unwrap();
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../projects/sandbox/assets/models/textured_crate.glb");
        std::fs::create_dir_all(dir.path().join("models")).unwrap();
        std::fs::copy(src, dir.path().join("models/crate.glb")).unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        (dir, core)
    }

    #[test]
    fn requests_queue_once_and_jobs_carry_the_files() {
        let (_dir, mut core) = editor_with_crate();
        core.create_material(
            "mats/red.material.ron",
            Some(serde_json::json!({"base_color_texture": "tex/red.png"})),
            false,
        )
        .unwrap();
        let mut p = Previews::default();
        assert!(p.request(&core, "tex/red.png", 128).is_none(), "no preview");
        assert!(!p.has_work());
        assert!(p.request(&core, "mats/red.material.ron", 128).is_none());
        assert!(p.request(&core, "mats/red.material.ron", 128).is_none());
        assert!(p.request(&core, "models/crate.glb", 128).is_none());
        assert_eq!(p.queue.len(), 2, "asked twice, queued once");
        let job = p.next_job(&core).unwrap();
        assert_eq!(job.job.kind, PreviewKind::Material);
        let files: Vec<&str> = job.signature.iter().map(|(f, _)| f.as_str()).collect();
        assert_eq!(files, ["mats/red.material.ron", "tex/red.png"]);
        assert!(job.signature[0].1.is_some() && job.signature[1].1.is_none());
        let model = p.next_job(&core).unwrap();
        assert_eq!(model.job.kind, PreviewKind::Model);
        assert_eq!(
            model.signature[1].0,
            format!("models/crate.glb{IMPORT_SUFFIX}")
        );
        assert!(p.next_job(&core).is_none());

        // A failure is remembered and not retried until a file changes.
        let ctx = egui::Context::default();
        p.finish(&ctx, job, Err("boom".into()));
        assert_eq!(p.error("mats/red.material.ron", 128), Some("boom"));
        assert!(p.request(&core, "mats/red.material.ron", 128).is_none());
        assert!(!p.has_work());
    }

    #[test]
    fn a_changed_file_renders_again_and_keeps_the_old_picture() {
        let (dir, mut core) = editor_with_crate();
        core.create_material("m.material.ron", None, false).unwrap();
        let ctx = egui::Context::default();
        let mut p = Previews::default();
        p.request(&core, "m.material.ron", 16);
        let job = p.next_job(&core).unwrap();
        p.finish(&ctx, job, Ok(vec![255; 16 * 16 * 4]));
        let shown = p.request(&core, "m.material.ron", 16);
        assert!(shown.is_some());
        // The file changes (a later modification time) and the check interval passes.
        let file = std::fs::File::options()
            .write(true)
            .open(dir.path().join("m.material.ron"))
            .unwrap();
        file.set_modified(SystemTime::now() + Duration::from_secs(5))
            .unwrap();
        for e in p.entries.values_mut() {
            e.checked -= RECHECK;
        }
        assert_eq!(p.request(&core, "m.material.ron", 16), shown, "old picture");
        assert!(p.has_work(), "rendered again");
        let task = p.next_job(&core).unwrap();
        p.finish(&ctx, task, Ok(vec![0; 16 * 16 * 4]));
        assert!(!p.has_work());
        p.invalidate("other.material.ron");
        assert!(!p.has_work());
        p.invalidate("m.material.ron");
        assert!(p.has_work(), "a write by the editor renders right away");
    }
}
