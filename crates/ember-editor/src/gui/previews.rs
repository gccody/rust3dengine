//! Rendered previews of materials, models and HDRI skies: asset browser thumbnails and the
//! material inspector's preview sphere.
//!
//! Users could not tell assets apart by name alone ("which of these twelve
//! `.material.ron` files is the rusty one?"), so these assets get a picture drawn by the
//! engine's own renderer: a material on a sphere, a model framed by its bounds (with its
//! extracted materials), an HDRI as a sky around a mirror ball. Rendering happens offscreen
//! in scene renderers of their own (the viewport's caches and level-of-detail memory stay
//! untouched).
//!
//! A big model or HDRI takes a while to read and decode, so that part runs on a worker
//! thread ([`crate::asset_preview::prepare`]); the UI thread only uploads the decoded data
//! and draws, at most one preview per frame, so browsing a folder of models never stalls
//! the editor. Pictures are cached per asset and size with the modification times of the
//! files they depend on (the asset, a material's textures, a `.gltf`'s buffers and images,
//! a model's import settings and extracted materials); a changed file renders again while
//! the old picture stays visible, and a render that fails keeps the old picture too. The
//! cache is bounded and drops the least recently shown pictures first.
//!
//! The panels only *ask* for a preview ([`Previews::request`]); the app hands queued jobs
//! to the worker after the frame's UI ([`Previews::dispatch`]) and draws finished ones
//! ([`Previews::take_prepared`], [`crate::asset_preview::render_prepared`],
//! [`Previews::finish`]), because panels have no access to the GPU.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, SystemTime};

use ember_runtime::core::assets::{AssetSource, FsAssetSource, resolve_relative};

pub use crate::asset_preview::{Prepared, PreviewJob, PreviewKind, render};
use crate::core::{EditorCore, IMPORT_SUFFIX};

/// Edge length of asset browser thumbnails, in pixels.
pub const THUMBNAIL_SIZE: u32 = 128;
/// Edge length of the material inspector's preview, in pixels.
pub const INSPECTOR_SIZE: u32 = 256;
/// How often a cached preview checks whether its files changed.
const RECHECK: Duration = Duration::from_secs(1);
/// Queued previews at most (requests beyond it are asked again on a later frame).
const MAX_QUEUE: usize = 256;
/// Cached previews at most (bounded GPU memory); the least recently shown go first.
const MAX_ENTRIES: usize = 512;
/// Previews handed to the worker at once (it decodes one after the other).
const MAX_IN_FLIGHT: usize = 2;
/// Largest `.gltf` read to find the buffers and images a preview depends on.
const MAX_GLTF_JSON_BYTES: u64 = 64 * 1024 * 1024;
/// Models whose `.gltf` dependencies are remembered at most.
const MAX_GLTF_DEPS: usize = 256;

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

/// What the worker returns: the task and its decoded assets (or why reading failed).
type Decoded = (PreviewTask, Result<Prepared, String>);

struct Entry {
    signature: Signature,
    texture: Option<egui::TextureHandle>,
    error: Option<String>,
    checked: Instant,
    /// When it was last asked for (a counter), for least-recently-used eviction.
    used: u64,
}

/// The decoding thread and its channels.
struct Worker {
    jobs: mpsc::Sender<(PreviewTask, Arc<FsAssetSource>, egui::Context)>,
    results: mpsc::Receiver<Decoded>,
}

impl Worker {
    /// Starts the thread; `None` when the OS refuses (previews then decode in place).
    fn spawn() -> Option<Self> {
        let (jobs, job_rx) = mpsc::channel::<(PreviewTask, Arc<FsAssetSource>, egui::Context)>();
        let (result_tx, results) = mpsc::channel();
        std::thread::Builder::new()
            .name("asset-previews".into())
            .spawn(move || {
                // Ends when the editor drops its `Previews` (the sender goes away).
                while let Ok((task, assets, wake)) = job_rx.recv() {
                    // On the import pool: model processing keeps off the frame's workers.
                    let prepared = ember_runtime::asset_import::on_import_pool(|| {
                        crate::asset_preview::prepare(assets.as_ref(), &task.job)
                    });
                    if result_tx.send((task, prepared)).is_err() {
                        break;
                    }
                    wake.request_repaint();
                }
            })
            .map_err(|e| log::warn!("asset previews decode on the UI thread: {e}"))
            .ok()?;
        Some(Self { jobs, results })
    }
}

/// Cache, render queue and decoding worker of asset previews (see the module docs).
#[derive(Default)]
pub struct Previews {
    entries: HashMap<(String, u32), Entry>,
    queue: VecDeque<(String, u32)>,
    queued: HashSet<(String, u32)>,
    clock: u64,
    /// A `.gltf`'s external files by model path, with the model's modification time.
    gltf_deps: HashMap<String, (Option<SystemTime>, Vec<String>)>,
    worker: Option<Worker>,
    /// Jobs at the worker.
    in_flight: usize,
    /// Results decoded in place (no worker thread).
    ready: VecDeque<Decoded>,
}

impl std::fmt::Debug for Previews {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Previews")
            .field("cached", &self.entries.len())
            .field("queued", &self.queue.len())
            .field("in_flight", &self.in_flight)
            .finish()
    }
}

impl Previews {
    /// The files a preview of `path` depends on and their modification times: the asset, a
    /// material's textures; for a model its import settings, its extracted materials and
    /// their textures, and a `.gltf`'s external buffers and images.
    pub fn signature(&mut self, core: &EditorCore, path: &str) -> Signature {
        let mut files = vec![path.to_string()];
        let material_files = |files: &mut Vec<String>, material: &str| {
            files.push(material.to_string());
            if let Ok(m) = core.cached_material(material) {
                files.extend(m.texture_paths().map(str::to_string));
            }
        };
        match PreviewKind::of(path) {
            Some(PreviewKind::Material) => {
                if let Ok(m) = core.cached_material(path) {
                    files.extend(m.texture_paths().map(str::to_string));
                }
            }
            Some(PreviewKind::Model) => {
                let settings = format!("{path}{IMPORT_SUFFIX}");
                if core.assets.exists(&settings)
                    && let Ok(s) = core.model_import_settings(path)
                {
                    for m in s.materials.iter().flatten() {
                        material_files(&mut files, m);
                    }
                }
                files.push(settings);
                files.extend(self.gltf_dependencies(core.assets.as_ref(), path));
            }
            _ => {}
        }
        let assets = core.assets.as_ref();
        files
            .into_iter()
            .map(|f| {
                let t = assets.modified(&f);
                (f, t)
            })
            .collect()
    }

    /// The external files of a `.gltf` model (none for `.glb`), read again only when the
    /// model file changes.
    fn gltf_dependencies(&mut self, assets: &dyn AssetSource, path: &str) -> Vec<String> {
        if !path.to_ascii_lowercase().ends_with(".gltf") {
            return Vec::new();
        }
        let modified = assets.modified(path);
        if let Some((t, deps)) = self.gltf_deps.get(path)
            && *t == modified
        {
            return deps.clone();
        }
        let deps: Vec<String> = match assets.size(path) {
            Some(n) if n <= MAX_GLTF_JSON_BYTES => assets
                .read(path)
                .map(|bytes| {
                    crate::core::gltf_dependencies(&bytes)
                        .0
                        .iter()
                        .filter_map(|d| resolve_relative(path, d).ok())
                        .collect()
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        if self.gltf_deps.len() >= MAX_GLTF_DEPS {
            self.gltf_deps.clear();
        }
        self.gltf_deps
            .insert(path.to_string(), (modified, deps.clone()));
        deps
    }

    /// The preview of `path` at `size` pixels, asking for it to be rendered when it is
    /// missing or its files changed (the previous picture is returned meanwhile). `None`
    /// for assets without previews and until the first picture is ready.
    pub fn request(&mut self, core: &EditorCore, path: &str, size: u32) -> Option<egui::TextureId> {
        PreviewKind::of(path)?;
        let key = (path.to_string(), size);
        let now = Instant::now();
        self.clock += 1;
        let clock = self.clock;
        let due = match self.entries.get_mut(&key) {
            Some(e) => {
                e.used = clock;
                let due = now.duration_since(e.checked) >= RECHECK;
                if due {
                    e.checked = now;
                }
                Some(due)
            }
            None => None,
        };
        let stale = match due {
            None => true,
            Some(false) => false,
            Some(true) => {
                let signature = self.signature(core, path);
                self.entries
                    .get(&key)
                    .is_some_and(|e| e.signature != signature)
            }
        };
        let texture = self
            .entries
            .get(&key)
            .and_then(|e| e.texture.as_ref().map(|t| t.id()));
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

    /// Whether previews wait to be decoded or rendered.
    pub fn has_work(&self) -> bool {
        !self.queue.is_empty() || self.in_flight > 0 || !self.ready.is_empty()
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
            let signature = self.signature(core, &path);
            return Some(PreviewTask { job, signature });
        }
        None
    }

    /// Hands queued previews to the decoding worker (started on first use; `wake` is
    /// repainted when one is decoded). Without a worker thread they decode right here.
    pub fn dispatch(&mut self, core: &EditorCore, wake: &egui::Context) {
        if self.worker.is_none() && !self.queue.is_empty() {
            self.worker = Worker::spawn();
        }
        while self.in_flight < MAX_IN_FLIGHT {
            let Some(task) = self.next_job(core) else {
                return;
            };
            match &self.worker {
                Some(w) => {
                    let assets = core.assets.clone();
                    if let Err(mpsc::SendError((task, _, _))) =
                        w.jobs.send((task, assets, wake.clone()))
                    {
                        // The thread is gone (it panicked): decode here from now on.
                        self.worker = None;
                        let prepared =
                            crate::asset_preview::prepare(core.assets.as_ref(), &task.job);
                        self.ready.push_back((task, prepared));
                        return;
                    }
                    self.in_flight += 1;
                }
                None => {
                    let prepared = crate::asset_preview::prepare(core.assets.as_ref(), &task.job);
                    self.ready.push_back((task, prepared));
                    return;
                }
            }
        }
    }

    /// A preview whose files are decoded, ready for the GPU.
    pub fn take_prepared(&mut self) -> Option<Decoded> {
        if let Some(done) = self.ready.pop_front() {
            return Some(done);
        }
        let worker = self.worker.as_ref()?;
        match worker.results.try_recv() {
            Ok(done) => {
                self.in_flight = self.in_flight.saturating_sub(1);
                Some(done)
            }
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.worker = None;
                self.in_flight = 0;
                None
            }
        }
    }

    /// Stores a rendered preview (RGBA8, sRGB, top row first) or the reason it failed (a
    /// failure keeps the previous picture on screen).
    pub fn finish(
        &mut self,
        ctx: &egui::Context,
        task: PreviewTask,
        result: Result<Vec<u8>, String>,
    ) {
        let PreviewTask { job, signature } = task;
        let key = (job.path.clone(), job.size);
        let previous = self.entries.remove(&key);
        if self.entries.len() >= MAX_ENTRIES
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.used)
                .map(|(k, _)| k.clone())
        {
            self.entries.remove(&oldest);
        }
        let used = previous.as_ref().map_or(self.clock, |p| p.used);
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
                (previous.and_then(|p| p.texture), Some(e))
            }
        };
        self.entries.insert(
            key,
            Entry {
                signature,
                texture,
                error,
                checked: Instant::now(),
                used,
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

    /// Marks every cached preview as due for its file check.
    fn age(p: &mut Previews) {
        for e in p.entries.values_mut() {
            e.checked -= RECHECK;
        }
    }

    /// Sets a file's modification time a few seconds into the future (a change).
    fn touch(path: &std::path::Path) {
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() + Duration::from_secs(5))
            .unwrap();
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
        touch(&dir.path().join("m.material.ron"));
        age(&mut p);
        assert_eq!(p.request(&core, "m.material.ron", 16), shown, "old picture");
        assert!(p.has_work(), "rendered again");
        let task = p.next_job(&core).unwrap();
        // The new render fails: the old picture stays, with the reason.
        p.finish(&ctx, task, Err("decode failed".into()));
        assert_eq!(p.request(&core, "m.material.ron", 16), shown);
        assert_eq!(p.error("m.material.ron", 16), Some("decode failed"));
        assert!(!p.has_work());
        p.invalidate("other.material.ron");
        assert!(!p.has_work());
        p.invalidate("m.material.ron");
        assert!(p.has_work(), "a write by the editor renders right away");
    }

    /// A model's picture depends on its `.gltf` buffers and images and on the materials
    /// extracted for it (and their textures).
    #[test]
    fn model_signatures_cover_external_files_and_extracted_materials() {
        let (dir, mut core) = editor_with_crate();
        std::fs::write(dir.path().join("models/mesh.bin"), b"bin").unwrap();
        std::fs::write(
            dir.path().join("models/door.gltf"),
            br#"{"asset":{"version":"2.0"},"buffers":[{"uri":"mesh.bin","byteLength":3}],
                "images":[{"uri":"tex/wood.png"}]}"#,
        )
        .unwrap();
        let mut p = Previews::default();
        let files = |s: &Signature| s.iter().map(|(f, _)| f.clone()).collect::<Vec<_>>();
        let sig = p.signature(&core, "models/door.gltf");
        assert!(files(&sig).contains(&"models/mesh.bin".to_string()));
        assert!(files(&sig).contains(&"models/tex/wood.png".to_string()));

        core.create_material(
            "mats/wood.material.ron",
            Some(serde_json::json!({"base_color_texture": "tex/w.png"})),
            false,
        )
        .unwrap();
        core.set_model_import_settings(
            "models/crate.glb",
            crate::core::ModelImportSettings {
                materials: vec![Some("mats/wood.material.ron".into())],
                ..Default::default()
            },
        )
        .unwrap();
        let sig = p.signature(&core, "models/crate.glb");
        let names = files(&sig);
        assert!(names.contains(&"mats/wood.material.ron".to_string()));
        assert!(names.contains(&"tex/w.png".to_string()));
        let job = PreviewJob::for_asset(&core, "models/crate.glb", 32).unwrap();
        assert_eq!(
            job.materials,
            vec![Some("mats/wood.material.ron".to_string())]
        );
    }

    /// A full cache drops the least recently shown picture, not everything.
    #[test]
    fn the_cache_drops_the_least_recently_shown() {
        let (_dir, mut core) = editor_with_crate();
        let ctx = egui::Context::default();
        let mut p = Previews::default();
        for i in 0..MAX_ENTRIES {
            let path = format!("m{i}.material.ron");
            core.create_material(&path, None, false).unwrap();
            p.request(&core, &path, 16);
            let task = p.next_job(&core).unwrap();
            p.finish(&ctx, task, Ok(vec![0; 16 * 16 * 4]));
        }
        // m0 is shown again; m1 is now the oldest.
        p.request(&core, "m0.material.ron", 16);
        core.create_material("new.material.ron", None, false)
            .unwrap();
        p.request(&core, "new.material.ron", 16);
        let task = p.next_job(&core).unwrap();
        p.finish(&ctx, task, Ok(vec![0; 16 * 16 * 4]));
        assert_eq!(p.entries.len(), MAX_ENTRIES);
        assert!(p.entries.contains_key(&("m0.material.ron".to_string(), 16)));
        assert!(!p.entries.contains_key(&("m1.material.ron".to_string(), 16)));
        assert!(
            p.entries
                .contains_key(&("new.material.ron".to_string(), 16))
        );
    }

    /// Decoding happens on the worker thread; the result comes back for the GPU.
    #[test]
    fn the_worker_decodes_off_the_ui_thread() {
        let (_dir, mut core) = editor_with_crate();
        core.create_material("m.material.ron", None, false).unwrap();
        let ctx = egui::Context::default();
        let mut p = Previews::default();
        p.request(&core, "m.material.ron", 32);
        p.request(&core, "models/crate.glb", 32);
        p.dispatch(&core, &ctx);
        assert_eq!(p.in_flight, 2);
        assert!(p.has_work());
        let worker = p.worker.as_ref().unwrap();
        let mut done = Vec::new();
        for _ in 0..2 {
            // Blocking on the channel (no sleeps): the worker answers each job once.
            done.push(
                worker
                    .results
                    .recv_timeout(Duration::from_secs(60))
                    .unwrap(),
            );
        }
        p.in_flight = 0;
        let kinds: Vec<PreviewKind> = done.iter().map(|(t, _)| t.job.kind).collect();
        assert_eq!(kinds, [PreviewKind::Material, PreviewKind::Model]);
        let material = done[0].1.as_ref().unwrap();
        assert!(material.material.is_some());
        let model = done[1].1.as_ref().unwrap();
        assert!(model.layout.is_some());
        assert!(
            model
                .decoded
                .iter()
                .any(|d| matches!(d, ember_runtime::scene_manager::DecodedAsset::Model { .. })),
            "the model is parsed on the worker"
        );
        assert!(p.take_prepared().is_none());
        assert!(!p.has_work());
    }
}
