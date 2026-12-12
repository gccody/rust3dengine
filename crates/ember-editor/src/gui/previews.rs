//! Rendered previews of materials, models, prefabs and HDRI skies: asset browser thumbnails
//! and the material inspector's preview sphere.
//!
//! Users could not tell assets apart by name alone ("which of these twelve
//! `.material.ron` files is the rusty one?"), so these assets get a picture drawn by the
//! engine's own renderer: a material on a sphere, a model framed by its bounds (with its
//! extracted materials), an HDRI as a sky around a mirror ball. Rendering happens offscreen
//! in scene renderers of their own (the viewport's caches and level-of-detail memory stay
//! untouched).
//!
//! A big model or HDRI takes a while to read and decode, so that part runs on a worker
//! thread ([`crate::asset_preview::prepare`]); with the GPU handed over
//! ([`Previews::set_gpu`]) the worker also filters skies for lighting and keeps the last few
//! ([`crate::asset_preview::PreviewSkies`]). The UI thread only uploads the decoded data
//! and draws, at most one preview per frame, so browsing a folder of models or HDRIs never
//! stalls the editor. Pictures are cached per asset and size with the modification times of
//! the files they depend on (the asset, a material's textures, a `.gltf`'s buffers and
//! images, a model's import settings and extracted materials) and the lighting they were
//! drawn with ([`crate::asset_preview::PreviewStage`], see [`Previews::sync_stage`]); a
//! changed file or lighting renders again while the old picture stays visible, and a
//! render that fails keeps the old picture too. The cache is bounded and drops the least
//! recently shown pictures first.
//!
//! Files are checked at most once a [`RECHECK`] interval while the editor repaints; the
//! project watcher ([`super::watcher`]) wakes an idle editor when a file changes and calls
//! [`Previews::recheck_all`], so a file saved by another program gets a new picture without
//! anyone touching the editor.
//!
//! The panels only *ask* for a preview ([`Previews::request`]); the app hands queued jobs
//! to the worker after the frame's UI ([`Previews::dispatch`]) and draws finished ones
//! ([`Previews::take_prepared`], [`crate::asset_preview::render_prepared`],
//! [`Previews::finish`]), because panels have no access to the GPU.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, SystemTime};

use ember_runtime::core::Material;
use ember_runtime::core::assets::{AssetSource, FsAssetSource, resolve_relative};
use ember_runtime::renderer::GpuContext;

pub use crate::asset_preview::{Prepared, PreviewJob, PreviewKind, PreviewStage, render};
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
    /// Fingerprint of the lighting it is drawn with ([`PreviewStage::fingerprint`]).
    pub stage: u64,
}

/// What the worker returns: the task and its decoded assets (or why reading failed).
type Decoded = (PreviewTask, Result<Prepared, String>);

struct Entry {
    signature: Signature,
    /// The lighting the picture was drawn with.
    stage: u64,
    texture: Option<egui::TextureHandle>,
    error: Option<String>,
    checked: Instant,
    /// When it was last asked for (a counter), for least-recently-used eviction.
    used: u64,
}

/// A job for the worker: the task, the project's files and the context to wake (boxed: a
/// task carries a whole stage of lighting settings).
type WorkerJob = Box<(PreviewTask, Arc<FsAssetSource>, egui::Context)>;

/// The decoding thread and its channels.
struct Worker {
    /// `None` once dropping (closing the channel ends the thread).
    jobs: Option<mpsc::Sender<WorkerJob>>,
    results: mpsc::Receiver<Decoded>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Worker {
    /// Starts the thread; `None` when the OS refuses (previews then decode in place). With
    /// `gpu`, the thread also filters skies for lighting.
    fn spawn(gpu: Option<GpuContext>) -> Option<Self> {
        let (jobs, job_rx) = mpsc::channel::<WorkerJob>();
        let (result_tx, results) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("asset-previews".into())
            .spawn(move || {
                let mut skies = gpu.map(crate::asset_preview::PreviewSkies::new);
                // Ends when the editor drops its `Previews` (the sender goes away).
                while let Ok(job) = job_rx.recv() {
                    let (task, assets, wake) = *job;
                    let prepared = match &mut skies {
                        Some(skies) => crate::asset_preview::prepare_with_skies(
                            assets.as_ref(),
                            &task.job,
                            skies,
                        ),
                        // On the import pool: model processing keeps off the frame's workers.
                        None => ember_runtime::asset_import::on_import_pool(|| {
                            crate::asset_preview::prepare(assets.as_ref(), &task.job)
                        }),
                    };
                    if result_tx.send((task, prepared)).is_err() {
                        break;
                    }
                    wake.request_repaint();
                }
            })
            .map_err(|e| log::warn!("asset previews decode on the UI thread: {e}"))
            .ok()?;
        Some(Self {
            jobs: Some(jobs),
            results,
            thread: Some(thread),
        })
    }
}

impl Worker {
    /// Hands a job to the thread; gives it back when the thread is gone.
    fn send(&self, job: WorkerJob) -> Result<(), WorkerJob> {
        match &self.jobs {
            Some(jobs) => jobs.send(job).map_err(|mpsc::SendError(job)| job),
            None => Err(job),
        }
    }
}

impl Drop for Worker {
    /// Waits for the thread to end (after the job it is working on): a thread that used
    /// the GPU must not exit while the device is being destroyed (some drivers deadlock).
    fn drop(&mut self) {
        self.jobs = None;
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            log::warn!("the asset preview worker panicked");
        }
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
    /// A prefab's dependencies by prefab path ([`crate::asset_preview::prefab_dependencies`]),
    /// with the state of the prefab files they were found in.
    prefab_deps: HashMap<String, (Signature, Vec<String>)>,
    worker: Option<Worker>,
    /// Jobs at the worker.
    in_flight: usize,
    /// Results decoded in place (no worker thread).
    ready: VecDeque<Decoded>,
    /// The device the worker filters skies on.
    gpu: Option<GpuContext>,
    /// Fingerprint of the current lighting of material and model previews (`None` until
    /// the first [`Self::sync_stage`]).
    stage: Option<u64>,
    /// Unsaved material values by path (see [`Self::set_draft`]).
    drafts: HashMap<String, Material>,
}

impl std::fmt::Debug for Previews {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Previews")
            .field("cached", &self.entries.len())
            .field("queued", &self.queue.len())
            .field("in_flight", &self.in_flight)
            .field("stage", &self.stage)
            .finish_non_exhaustive()
    }
}

impl Previews {
    /// Lets the worker filter skies on `gpu` (the device the previews are drawn on), so
    /// the UI thread never does. Takes effect when the worker starts (on first use).
    pub fn set_gpu(&mut self, gpu: GpuContext) {
        self.gpu = Some(gpu);
    }

    /// Notes the lighting material and model previews are drawn with now (call once per
    /// frame); cached pictures drawn with other lighting render again (shown meanwhile).
    /// Returns whether it changed.
    pub fn sync_stage(&mut self, core: &EditorCore) -> bool {
        let stage = PreviewStage::of(core, core.preview_environment());
        let fingerprint = Some(stage.fingerprint(core.assets.as_ref()));
        let changed = self.stage.is_some() && self.stage != fingerprint;
        self.stage = fingerprint;
        changed
    }

    /// Makes every cached preview check its files on its next request (a file watcher
    /// saw a change).
    pub fn recheck_all(&mut self) {
        for e in self.entries.values_mut() {
            e.checked = e.checked.checked_sub(RECHECK).unwrap_or(e.checked);
        }
    }

    /// The files a preview of `path` depends on and their modification times: the asset, a
    /// material's parents and textures; for a model its import settings, its extracted materials and
    /// their textures, and a `.gltf`'s external buffers and images.
    pub fn signature(&mut self, core: &EditorCore, path: &str) -> Signature {
        let mut files = vec![path.to_string()];
        let material_files = |files: &mut Vec<String>, material: &str| {
            files.extend(core.material_files(material));
            if let Ok(m) = core.cached_material(material) {
                files.extend(material_dependencies(&m));
            }
        };
        match PreviewKind::of(path) {
            Some(PreviewKind::Material) => {
                // A material instance's parents too.
                files.extend(core.material_files(path).into_iter().skip(1));
                if let Ok(m) = core.cached_material(path) {
                    files.extend(material_dependencies(&m));
                }
            }
            Some(PreviewKind::Model) => self.model_files(core, path, &mut files),
            Some(PreviewKind::Prefab) => {
                for dep in self.prefab_dependencies(core, path) {
                    match PreviewKind::of(&dep) {
                        Some(PreviewKind::Material) => material_files(&mut files, &dep),
                        Some(PreviewKind::Model) => {
                            files.push(dep.clone());
                            self.model_files(core, &dep, &mut files);
                        }
                        _ => files.push(dep),
                    }
                }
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

    /// Adds what a model's picture depends on besides the model file: its import settings,
    /// their extracted materials (with their parents and textures) and a `.gltf`'s
    /// external files.
    fn model_files(&mut self, core: &EditorCore, path: &str, files: &mut Vec<String>) {
        let settings = format!("{path}{IMPORT_SUFFIX}");
        if core.assets.exists(&settings)
            && let Ok(s) = core.model_import_settings(path)
        {
            for m in s.materials.iter().flatten() {
                files.extend(core.material_files(m));
                if let Ok(material) = core.cached_material(m) {
                    files.extend(material.texture_paths().map(str::to_string));
                }
            }
        }
        files.push(settings);
        files.extend(self.gltf_dependencies(core.assets.as_ref(), path));
    }

    /// The files a prefab's picture depends on (nested prefabs, models, material assets),
    /// found again only when the prefab or one of its nested prefabs changes.
    fn prefab_dependencies(&mut self, core: &EditorCore, path: &str) -> Vec<String> {
        let assets = core.assets.as_ref();
        if let Some((prefabs, deps)) = self.prefab_deps.get(path)
            && prefabs.iter().all(|(f, t)| assets.modified(f) == *t)
        {
            return deps.clone();
        }
        let shared: Arc<dyn AssetSource> = core.assets.clone();
        let Ok(expanded) = ember_runtime::core::prefab::PrefabCache::new(shared).expand(path)
        else {
            // Unreadable: the prefab file alone (its fix renders it again).
            return Vec::new();
        };
        let prefabs: Signature = expanded
            .dependencies
            .iter()
            .map(|f| (f.clone(), assets.modified(f)))
            .collect();
        let deps = crate::asset_preview::prefab_dependencies(&expanded);
        if self.prefab_deps.len() >= MAX_GLTF_DEPS {
            self.prefab_deps.clear();
        }
        self.prefab_deps
            .insert(path.to_string(), (prefabs, deps.clone()));
        deps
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
        let kind = PreviewKind::of(path)?;
        let key = (path.to_string(), size);
        let now = Instant::now();
        self.clock += 1;
        let clock = self.clock;
        let stage = self.stage.filter(|_| kind != PreviewKind::Hdri);
        let due = match self.entries.get_mut(&key) {
            Some(e) => {
                e.used = clock;
                let due = now.duration_since(e.checked) >= RECHECK;
                if due {
                    e.checked = now;
                }
                Some((due, stage.is_some_and(|s| s != e.stage)))
            }
            None => None,
        };
        let stale = match due {
            None | Some((_, true)) => true,
            Some((false, false)) => false,
            Some((true, false)) => {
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

    /// Shows the unsaved values `draft` in the previews of the material `path` (the
    /// material editor while a colour or slider is dragged; `None` once they are saved or
    /// dropped). Previews render again when the draft changes.
    pub fn set_draft(&mut self, path: &str, draft: Option<&Material>) {
        if self.drafts.get(path) == draft {
            return;
        }
        match draft {
            Some(m) => self.drafts.insert(path.to_string(), m.clone()),
            None => self.drafts.remove(path),
        };
        self.invalidate(path);
    }

    /// Renders every cached size of `path` again (its file was just written by the editor;
    /// waiting for the periodic check would show the old picture for a moment).
    pub fn invalidate(&mut self, path: &str) {
        let keys: Vec<(String, u32)> = self
            .entries
            .iter()
            .filter(|((p, _), e)| p == path || e.signature.iter().any(|(f, _)| f == path))
            .map(|(k, _)| k.clone())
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
            let Ok(mut job) = PreviewJob::for_asset(core, &path, size) else {
                continue;
            };
            job.draft = self.drafts.get(&path).cloned();
            let signature = self.signature(core, &path);
            let stage = job.stage.fingerprint(core.assets.as_ref());
            return Some(PreviewTask {
                job,
                signature,
                stage,
            });
        }
        None
    }

    /// Hands queued previews to the decoding worker (started on first use; `wake` is
    /// repainted when one is decoded). Without a worker thread they decode right here.
    pub fn dispatch(&mut self, core: &EditorCore, wake: &egui::Context) {
        if self.worker.is_none() && !self.queue.is_empty() {
            self.worker = Worker::spawn(self.gpu.clone());
        }
        while self.in_flight < MAX_IN_FLIGHT {
            let Some(task) = self.next_job(core) else {
                return;
            };
            match &self.worker {
                Some(w) => {
                    let assets = core.assets.clone();
                    if let Err(job) = w.send(Box::new((task, assets, wake.clone()))) {
                        let (task, _, _) = *job;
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
        let PreviewTask {
            job,
            signature,
            stage,
        } = task;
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
                stage,
                texture,
                error,
                checked: Instant::now(),
                used,
            },
        );
    }
}

/// The files a material's look depends on besides its own (and its parents'): its
/// textures, its custom shader or material graph (not `builtin:` presets) and the
/// shader's textures. A material that uses a graph renders again when the graph is saved.
fn material_dependencies(m: &Material) -> Vec<String> {
    let mut out: Vec<String> = m.texture_paths().map(str::to_string).collect();
    if let Some(shader) = m.shader.as_deref().filter(|s| !s.starts_with("builtin:")) {
        out.push(shader.to_string());
    }
    out.extend(m.shader_textures.values().cloned());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::PreviewEnvironment;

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

    /// A material that renders with a material graph shows the graph's latest save: the
    /// graph is one of its files, and saving the graph re-renders the material's previews.
    #[test]
    fn materials_render_again_when_their_graph_changes() {
        let (dir, mut core) = editor_with_crate();
        std::fs::write(dir.path().join("g.matgraph"), "()").unwrap();
        core.create_material(
            "m.material.ron",
            Some(serde_json::json!({"shader": "g.matgraph", "shader_textures": {"mask": "t.png"}})),
            false,
        )
        .unwrap();
        let ctx = egui::Context::default();
        let mut p = Previews::default();
        p.request(&core, "m.material.ron", 16);
        let job = p.next_job(&core).unwrap();
        let files: Vec<&str> = job.signature.iter().map(|(f, _)| f.as_str()).collect();
        assert!(files.contains(&"g.matgraph"), "{files:?}");
        assert!(files.contains(&"t.png"), "{files:?}");
        p.finish(&ctx, job, Ok(vec![255; 16 * 16 * 4]));
        assert!(!p.has_work());
        // The graph editor saved the graph.
        p.invalidate("g.matgraph");
        assert!(p.has_work(), "the material's thumbnail renders again");
        // A change on disk is noticed at the next check too.
        let _ = p.next_job(&core);
        touch(&dir.path().join("g.matgraph"));
        age(&mut p);
        p.request(&core, "m.material.ron", 16);
        assert!(p.has_work());
    }

    /// While the material editor drags a value, the preview renders the unsaved values.
    #[test]
    fn drafts_render_the_unsaved_values() {
        let (_dir, mut core) = editor_with_crate();
        core.create_material("m.material.ron", None, false).unwrap();
        let ctx = egui::Context::default();
        let mut p = Previews::default();
        p.request(&core, "m.material.ron", 16);
        let job = p.next_job(&core).unwrap();
        assert!(job.job.draft.is_none());
        p.finish(&ctx, job, Ok(vec![255; 16 * 16 * 4]));
        let red = Material {
            base_color: glam::Vec4::new(1.0, 0.0, 0.0, 1.0),
            ..Material::default()
        };
        p.set_draft("m.material.ron", Some(&red));
        let job = p.next_job(&core).expect("rendered again");
        assert_eq!(job.job.draft.as_ref(), Some(&red));
        p.finish(&ctx, job, Ok(vec![255; 16 * 16 * 4]));
        p.set_draft("m.material.ron", Some(&red));
        assert!(!p.has_work(), "the same draft renders once");
        p.set_draft("m.material.ron", None);
        assert!(
            p.next_job(&core).unwrap().job.draft.is_none(),
            "the file again"
        );
    }

    /// A material instance looks like its parent, so a change to the parent renders the
    /// instance's picture again.
    #[test]
    fn instance_previews_follow_their_parent() {
        let (dir, mut core) = editor_with_crate();
        core.create_material("m.material.ron", None, false).unwrap();
        let inst = core
            .create_material_instance("m.material.ron", None)
            .unwrap();
        assert_eq!(
            core.material_files(&inst),
            vec![inst.clone(), "m.material.ron".to_string()]
        );
        let ctx = egui::Context::default();
        let mut p = Previews::default();
        p.request(&core, &inst, 16);
        let job = p.next_job(&core).unwrap();
        p.finish(&ctx, job, Ok(vec![255; 16 * 16 * 4]));
        age(&mut p);
        p.request(&core, &inst, 16);
        assert!(!p.has_work(), "nothing changed");
        touch(&dir.path().join("m.material.ron"));
        age(&mut p);
        p.request(&core, &inst, 16);
        assert!(p.has_work(), "the parent changed");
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

        // A prefab's picture depends on the models it places and their materials (and
        // their textures), found again when the prefab changes.
        let id = core.import_model("models/crate.glb", None, None).unwrap();
        core.create_prefab(id, "prefabs/crate.prefab.ron").unwrap();
        let names = files(&p.signature(&core, "prefabs/crate.prefab.ron"));
        assert_eq!(names[0], "prefabs/crate.prefab.ron");
        assert!(names.contains(&"models/crate.glb".to_string()), "{names:?}");
        assert!(
            names.contains(&"mats/wood.material.ron".to_string()),
            "{names:?}"
        );
        assert!(names.contains(&"tex/w.png".to_string()), "{names:?}");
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

    /// Material and model previews follow the lighting; HDRI previews do not. A watcher's
    /// change makes every preview check its files at once.
    #[test]
    fn lighting_changes_and_watcher_wakes_render_again() {
        let (dir, mut core) = editor_with_crate();
        core.create_material("m.material.ron", None, false).unwrap();
        std::fs::write(dir.path().join("sky.hdr"), b"#?RADIANCE").unwrap();
        // The studio is the default: the scene's lighting does not matter.
        assert_eq!(core.preview_environment(), &PreviewEnvironment::Studio);
        core.set_preview_environment(PreviewEnvironment::Scene)
            .unwrap();
        let ctx = egui::Context::default();
        let mut p = Previews::default();
        assert!(!p.sync_stage(&core), "the first stage is no change");
        assert!(!p.sync_stage(&core));
        for path in ["m.material.ron", "sky.hdr"] {
            p.request(&core, path, 16);
            let task = p.next_job(&core).unwrap();
            p.finish(&ctx, task, Ok(vec![0; 16 * 16 * 4]));
        }
        assert!(!p.has_work());
        p.request(&core, "m.material.ron", 16);
        assert!(!p.has_work(), "same lighting: cached");

        // The scene's sky changes: the material renders again (old picture shown).
        core.settings.environment.ibl_intensity = 0.25;
        assert!(p.sync_stage(&core));
        assert!(p.request(&core, "m.material.ron", 16).is_some());
        assert!(p.request(&core, "sky.hdr", 16).is_some());
        let task = p.next_job(&core).unwrap();
        assert_eq!(task.job.path, "m.material.ron");
        assert_eq!(task.job.stage.environment.ibl_intensity, 0.25);
        assert!(p.next_job(&core).is_none(), "an HDRI shows its own sky");
        p.finish(&ctx, task, Ok(vec![0; 16 * 16 * 4]));

        // A chosen studio ignores the scene.
        core.set_preview_environment(PreviewEnvironment::Studio)
            .unwrap();
        assert!(p.sync_stage(&core));
        p.request(&core, "m.material.ron", 16);
        let task = p.next_job(&core).unwrap();
        assert_eq!(task.job.stage, PreviewStage::studio());
        p.finish(&ctx, task, Ok(vec![0; 16 * 16 * 4]));
        core.settings.environment.ibl_intensity = 3.0;
        assert!(!p.sync_stage(&core));

        // A built-in sky lights previews with its own sun and exposure.
        core.set_preview_environment(PreviewEnvironment::Sky(
            crate::core::sky_presets::SkyPreset::Sunset,
        ))
        .unwrap();
        assert!(p.sync_stage(&core));
        p.request(&core, "m.material.ron", 16);
        let task = p.next_job(&core).unwrap();
        assert!(task.job.stage.environment.physical_sky.is_some());
        assert!(!task.job.stage.environment.show_skybox);
        p.finish(&ctx, task, Ok(vec![0; 16 * 16 * 4]));

        // A file changed outside the editor is noticed without waiting for the interval.
        touch(&dir.path().join("m.material.ron"));
        p.request(&core, "m.material.ron", 16);
        assert!(!p.has_work(), "checked less than a second ago");
        p.recheck_all();
        p.request(&core, "m.material.ron", 16);
        assert!(p.has_work());
    }

    /// The scene stage takes the scene's sky and its first active sun.
    #[test]
    fn scene_stages_follow_the_scene() {
        use ember_runtime::core::{DirectionalLight, Transform};
        let (_dir, mut core) = editor_with_crate();
        let studio = PreviewStage::of(&core, &PreviewEnvironment::Studio);
        assert_eq!(studio, PreviewStage::studio());
        core.settings.environment.hdri = Some("sky.hdr".into());
        core.settings.environment.exposure_ev = 1.5;
        core.settings.environment.show_skybox = true;
        core.settings.environment.fog.enabled = true;
        let ids: Vec<_> = core.world.entities();
        for id in ids {
            if core.world.get::<DirectionalLight>(id).is_some() {
                core.world.despawn(id).unwrap();
            }
        }
        let off = core.world.spawn_named("Off sun");
        let _ = core.world.insert(off, DirectionalLight::default());
        core.world.set_active(off, false).unwrap();
        let sun = core.world.spawn_named("Sun");
        let rotation = glam::Quat::from_rotation_x(-1.0);
        let _ = core.world.insert(
            sun,
            Transform {
                rotation,
                ..Transform::default()
            },
        );
        let _ = core.world.insert(
            sun,
            DirectionalLight {
                intensity: 7.0,
                cast_shadows: true,
                ..DirectionalLight::default()
            },
        );
        core.world.update_global_transforms();
        let stage = PreviewStage::of(&core, &PreviewEnvironment::Scene);
        assert_eq!(stage.environment.hdri.as_deref(), Some("sky.hdr"));
        assert_eq!(stage.environment.exposure_ev, 1.5);
        assert!(!stage.environment.show_skybox && !stage.environment.fog.enabled);
        let light = stage.sun.unwrap();
        assert_eq!(light.light.intensity, 7.0);
        assert!(!light.light.cast_shadows);
        assert!(light.rotation.angle_between(rotation) < 1e-4);
        assert_ne!(
            stage.fingerprint(core.assets.as_ref()),
            studio.fingerprint(core.assets.as_ref())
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
