//! Models loaded in the background, so an interactive host never freezes on one.
//!
//! The first load of a model after an import or an import-settings change processes its
//! geometry (normals, optimisation, generated levels of detail): seconds for a big model.
//! [`SceneRenderer::model`] used to do that on the calling thread, which in the editor is
//! the UI thread, so the whole editor stopped until it was done. With background loading on
//! ([`SceneRenderer::set_background_loading`], the editor's live viewport) a missing model
//! is parsed and processed on the import pool ([`crate::asset_import::spawn_import`]) while
//! frames keep coming: the model draws nothing until it is ready, and a model being
//! reloaded (its file or settings changed) keeps drawing its previous version. Finished
//! models are uploaded at the start of the next extraction and invalidate the cached draws,
//! so they appear without anything else changing. [`SceneRenderer::model_loads`] reports
//! the models in flight with their processing progress.
//!
//! Offscreen renders (screenshots, previews, lighting bakes) must show the complete scene,
//! so they wait for a pending load (or load synchronously) instead.
//!
//! Textures are handled the same way where it matters: block-compressing one
//! ([`crate::texture_cache`]) takes a quarter of a second for a 2K image, so a live view
//! that finds no stored compressed entry uploads the texture uncompressed at once and
//! compresses it on the import pool; the compressed version replaces it when done.
//! Offscreen renders draw whichever version is uploaded (both show the whole image).

use std::collections::HashMap;
use std::sync::{Arc, mpsc};
use std::time::Instant;

use ember_core::assets::AssetSource;
use ember_core::import_settings::TextureUse;
use ember_renderer::mesh_process::ProcessProgress;
use ember_renderer::{GpuContext, TextureOptions};

use super::{CachedModel, FileTimes, LodView, SceneRenderer, file_times};
use crate::asset_import::{self, ModelDetail, ParsedModel};
use crate::texture_cache::TexturePixels;

/// A texture cache key: asset path and use.
type TextureKey = (String, TextureUse);

/// A texture being compressed on the import pool.
#[derive(Debug)]
struct PendingTexture {
    ticket: u64,
    started: Instant,
}

/// What a background texture compression sends back.
#[derive(Debug)]
struct CompressedResult {
    key: TextureKey,
    ticket: u64,
    pixels: Result<TexturePixels, String>,
    options: TextureOptions,
}

/// A model being loaded on the import pool.
#[derive(Debug)]
struct Pending {
    /// Distinguishes this load from an older one of the same path whose result may still
    /// arrive (it is ignored).
    ticket: u64,
    progress: Arc<ProcessProgress>,
    started: Instant,
}

/// What a background load sends back.
#[derive(Debug)]
struct Finished {
    path: String,
    ticket: u64,
    parsed: Result<ParsedModel, String>,
    /// Modification times read before the files were (the model and its settings): a change
    /// made while the model was processing still triggers a reload.
    times: FileTimes,
}

/// State of background model loading (see the module docs).
#[derive(Debug)]
pub(super) struct BackgroundModels {
    assets: Arc<dyn AssetSource>,
    sender: mpsc::Sender<Finished>,
    receiver: mpsc::Receiver<Finished>,
    pending: HashMap<String, Pending>,
    /// Models drawn while their reload is pending.
    previous: HashMap<String, CachedModel>,
    next_ticket: u64,
    texture_sender: mpsc::Sender<CompressedResult>,
    texture_receiver: mpsc::Receiver<CompressedResult>,
    /// Textures drawn uncompressed while their compression runs.
    textures: HashMap<TextureKey, PendingTexture>,
}

/// A model load in flight (see [`SceneRenderer::model_loads`]).
#[derive(Clone, Debug, PartialEq)]
pub struct ModelLoad {
    /// Asset path of the model.
    pub path: String,
    /// Finished fraction of its geometry processing (0–1; stays 0 while the file is read
    /// and parsed or when nothing needs processing).
    pub progress: f32,
    /// Seconds since the load started.
    pub seconds: f32,
    /// A texture being block-compressed (drawn uncompressed meanwhile), not a model.
    pub texture: bool,
}

impl BackgroundModels {
    fn new(assets: Arc<dyn AssetSource>) -> Self {
        let (sender, receiver) = mpsc::channel();
        let (texture_sender, texture_receiver) = mpsc::channel();
        Self {
            assets,
            sender,
            receiver,
            pending: HashMap::new(),
            previous: HashMap::new(),
            next_ticket: 0,
            texture_sender,
            texture_receiver,
            textures: HashMap::new(),
        }
    }

    /// Whether `assets` is the source this loader reads (loads for another source are
    /// synchronous).
    fn serves(&self, assets: &dyn AssetSource) -> bool {
        std::ptr::addr_eq(Arc::as_ptr(&self.assets), assets as *const dyn AssetSource)
    }

    /// Starts loading `path` unless it is already loading. Returns `false` when no worker
    /// could be started (the caller loads synchronously).
    fn start(&mut self, path: &str) -> bool {
        if self.pending.contains_key(path) {
            return true;
        }
        let ticket = self.next_ticket;
        self.next_ticket += 1;
        let progress = Arc::new(ProcessProgress::default());
        let job = {
            let assets = Arc::clone(&self.assets);
            let sender = self.sender.clone();
            let progress = Arc::clone(&progress);
            let path = path.to_string();
            move || {
                let settings = ember_core::import_settings::settings_path(&path);
                let times = file_times(assets.as_ref(), [path.clone(), settings]);
                // A panic must still answer (an offscreen render may be waiting for it).
                let parsed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    asset_import::parse_model_with_progress(
                        assets.as_ref(),
                        &path,
                        ModelDetail::Full,
                        Some(&progress),
                    )
                }))
                .unwrap_or_else(|_| Err(format!("{path}: the importer failed")));
                // The renderer may be gone (editor closed): nothing to deliver to.
                let _ = sender.send(Finished {
                    path,
                    ticket,
                    parsed,
                    times,
                });
            }
        };
        if !asset_import::spawn_import(job) {
            return false;
        }
        self.pending.insert(
            path.to_string(),
            Pending {
                ticket,
                progress,
                started: Instant::now(),
            },
        );
        true
    }

    /// Whether `finished` is the current load of its path.
    fn current(&self, finished: &Finished) -> bool {
        self.pending
            .get(&finished.path)
            .is_some_and(|p| p.ticket == finished.ticket)
    }
}

impl SceneRenderer {
    /// Turns background model loading on for `assets` (the source the host renders with)
    /// or off (`None`; pending loads are then forgotten). See the module docs. Setting the
    /// source that is already set changes nothing, so a host can call this every frame.
    pub fn set_background_loading(&mut self, assets: Option<Arc<dyn AssetSource>>) {
        if let (Some(new), Some(bg)) = (&assets, &self.background)
            && bg.serves(new.as_ref())
        {
            return;
        }
        let old = std::mem::replace(&mut self.background, assets.map(BackgroundModels::new));
        if let Some(old) = old {
            for (_, model) in old.previous {
                self.destroy_model(model.model);
            }
        }
    }

    /// Whether models load in the background ([`Self::set_background_loading`]).
    pub fn background_loading(&self) -> bool {
        self.background.is_some()
    }

    /// Models loading in the background, by path.
    pub fn model_loads(&self) -> Vec<ModelLoad> {
        let Some(bg) = &self.background else {
            return Vec::new();
        };
        let mut loads: Vec<ModelLoad> = bg
            .pending
            .iter()
            .map(|(path, p)| ModelLoad {
                path: path.clone(),
                progress: p.progress.fraction(),
                seconds: p.started.elapsed().as_secs_f32(),
                texture: false,
            })
            .collect();
        loads.extend(bg.textures.iter().map(|((path, _), p)| ModelLoad {
            path: path.clone(),
            progress: 0.0,
            seconds: p.started.elapsed().as_secs_f32(),
            texture: true,
        }));
        loads.sort_by(|a, b| (a.texture, &a.path).cmp(&(b.texture, &b.path)));
        loads.dedup_by(|a, b| a.texture == b.texture && a.path == b.path);
        loads
    }

    /// Uploads the models that finished loading and the textures that finished compressing
    /// in the background. Returns how many.
    pub fn finish_model_loads(&mut self, ctx: &GpuContext) -> usize {
        let mut finished = Vec::new();
        let mut textures = Vec::new();
        if let Some(bg) = &self.background {
            while let Ok(f) = bg.receiver.try_recv() {
                finished.push(f);
            }
            while let Ok(t) = bg.texture_receiver.try_recv() {
                textures.push(t);
            }
        }
        let mut count = 0;
        for f in finished {
            if self.accept_finished(ctx, f) {
                count += 1;
            }
        }
        for t in textures {
            if self.accept_compressed(ctx, t) {
                count += 1;
            }
        }
        count
    }

    /// Whether a texture load for `assets` should leave compression to the background (a
    /// live view with background loading for that source).
    pub(super) fn defers_encoding(&self, assets: &dyn AssetSource) -> bool {
        self.lod_view == LodView::Live
            && self.background.as_ref().is_some_and(|bg| bg.serves(assets))
    }

    /// Starts compressing the texture `key` (uploaded uncompressed) on the import pool.
    pub(super) fn compress_in_background(&mut self, key: TextureKey, options: TextureOptions) {
        let Some(bg) = &mut self.background else {
            return;
        };
        let ticket = bg.next_ticket;
        bg.next_ticket += 1;
        let job = {
            let assets = Arc::clone(&bg.assets);
            let sender = bg.texture_sender.clone();
            let key = key.clone();
            move || {
                let pixels = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    crate::texture_cache::load_texture(assets.as_ref(), &key.0, &options)
                }))
                .unwrap_or_else(|_| Err(format!("{}: compression failed", key.0)));
                // The renderer may be gone (editor closed): nothing to deliver to.
                let _ = sender.send(CompressedResult {
                    key,
                    ticket,
                    pixels,
                    options,
                });
            }
        };
        if asset_import::spawn_import(job) {
            bg.textures.insert(
                key,
                PendingTexture {
                    ticket,
                    started: Instant::now(),
                },
            );
        }
    }

    /// Replaces an uncompressed texture by its compressed version if it is still wanted.
    fn accept_compressed(&mut self, ctx: &GpuContext, done: CompressedResult) -> bool {
        let Some(bg) = &mut self.background else {
            return false;
        };
        if bg
            .textures
            .get(&done.key)
            .is_none_or(|p| p.ticket != done.ticket)
        {
            return false;
        }
        bg.textures.remove(&done.key);
        let Some(old) = self.textures.get(&done.key).and_then(|c| c.texture) else {
            return false;
        };
        let pixels = match done.pixels {
            Ok(pixels @ TexturePixels::Compressed(_)) => pixels,
            // Not compressed after all (the encoder failed): the uploaded version stays.
            Ok(TexturePixels::Rgba(_)) => return false,
            Err(e) => {
                log::warn!("{e}");
                return false;
            }
        };
        let assets = Arc::clone(&bg.assets);
        let path = done.key.0.clone();
        match self.upload_texture_pixels(ctx, assets.as_ref(), &path, pixels, &done.options) {
            Ok(new) => {
                if let Some(cached) = self.textures.get_mut(&done.key) {
                    cached.texture = Some(new);
                }
                self.renderer.destroy_texture(old);
                self.particle_textures.clear();
                self.draw_epoch += 1;
                true
            }
            Err(e) => {
                log::warn!("{path}: compressed texture not uploaded ({e})");
                false
            }
        }
    }

    /// Forgets a pending compression of the texture `key` (it is being dropped).
    pub(super) fn forget_compression(&mut self, key: &TextureKey) {
        if let Some(bg) = &mut self.background {
            bg.textures.remove(key);
        }
    }

    /// Uploads one background result if it is still wanted.
    fn accept_finished(&mut self, ctx: &GpuContext, f: Finished) -> bool {
        let Some(bg) = &mut self.background else {
            return false;
        };
        if !bg.current(&f) {
            return false;
        }
        bg.pending.remove(&f.path);
        let assets = Arc::clone(&bg.assets);
        let previous = bg.previous.remove(&f.path);
        if let Some(previous) = previous {
            self.destroy_model(previous.model);
        }
        // Loaded meanwhile some other way (an asynchronous scene load): replaced.
        if let Some(other) = self.models.remove(&f.path) {
            self.destroy_model(other.model);
        }
        let (model, files) = match f.parsed {
            Ok(parsed) => {
                self.errors.extend(parsed.warnings);
                let model = match self.renderer.import_parsed_gltf(ctx, &parsed.scene) {
                    Ok(m) => Some(Arc::new(m)),
                    Err(e) => {
                        self.errors.push(format!("{}: {e}", f.path));
                        None
                    }
                };
                (model, parsed.files)
            }
            Err(e) => {
                self.errors.push(e);
                (
                    None,
                    vec![
                        f.path.clone(),
                        ember_core::import_settings::settings_path(&f.path),
                    ],
                )
            }
        };
        // The files read before parsing keep their earlier time (see `Finished::times`).
        let mut files = file_times(assets.as_ref(), files);
        for (path, time) in &mut files {
            if let Some((_, before)) = f.times.iter().find(|(p, _)| p == path) {
                *time = *before;
            }
        }
        let remap = super::material_remap(assets.as_ref(), &f.path, model.as_deref());
        self.models.insert(
            f.path,
            CachedModel {
                model,
                files,
                remap,
            },
        );
        // Draws cached without the model (or with its previous version) resolve again.
        self.draw_epoch += 1;
        true
    }

    /// The model at `path` if it is loaded, else starts a background load and returns the
    /// version drawn meanwhile (`Some(None)` when there is nothing to draw yet). `None` when
    /// this call should load synchronously (no background loading for `assets`, an
    /// offscreen render, or no worker).
    pub(super) fn background_model(
        &mut self,
        ctx: &GpuContext,
        assets: &dyn AssetSource,
        path: &str,
    ) -> Option<Option<Arc<ember_renderer::ImportedModel>>> {
        let live = self.lod_view == LodView::Live;
        let bg = self.background.as_mut()?;
        if !bg.serves(assets) {
            return None;
        }
        if !live {
            // Offscreen: finish a pending load of this model now (waiting for its worker);
            // otherwise the caller loads it synchronously.
            if bg.pending.contains_key(path) {
                return Some(self.wait_for(ctx, path));
            }
            return None;
        }
        if !bg.start(path) {
            return None;
        }
        Some(bg.previous.get(path).and_then(|c| c.model.clone()))
    }

    /// Waits for the background loads of the models `world` uses (before an offscreen
    /// render, which must show the complete scene: draws resolved meanwhile with nothing
    /// or a previous version are resolved again once the loads are in).
    pub(super) fn wait_for_world_models(&mut self, ctx: &GpuContext, world: &ember_core::World) {
        let pending: Vec<String> = match &self.background {
            Some(bg) if !bg.pending.is_empty() => bg.pending.keys().cloned().collect(),
            _ => return,
        };
        let used = crate::scene_manager::scene_assets(world).models;
        for path in pending {
            if used.contains(&path) {
                let _ = self.wait_for(ctx, &path);
            }
        }
    }

    /// Waits for the pending background load of `path` and returns its model.
    fn wait_for(
        &mut self,
        ctx: &GpuContext,
        path: &str,
    ) -> Option<Arc<ember_renderer::ImportedModel>> {
        loop {
            let finished = {
                let bg = self.background.as_ref()?;
                if !bg.pending.contains_key(path) {
                    break;
                }
                bg.receiver.recv().ok()?
            };
            self.accept_finished(ctx, finished);
        }
        self.models.get(path).and_then(|c| c.model.clone())
    }

    /// Keeps the model at `path` drawing while its reload runs in the background (instead
    /// of dropping it). Returns `false` when there is no background loading (the caller
    /// drops it).
    pub(super) fn keep_while_reloading(&mut self, path: &str) -> bool {
        let Some(bg) = &mut self.background else {
            return false;
        };
        let Some(cached) = self.models.remove(path) else {
            return true;
        };
        // A load still running for the old files is superseded.
        bg.pending.remove(path);
        if let Some(older) = bg.previous.insert(path.to_string(), cached) {
            self.destroy_model(older.model);
        }
        self.draw_epoch += 1;
        true
    }

    /// Forgets background loads and kept versions of `path` (its model is evicted).
    pub(super) fn forget_background(&mut self, path: &str) {
        let Some(bg) = &mut self.background else {
            return;
        };
        bg.pending.remove(path);
        if let Some(previous) = bg.previous.remove(path) {
            self.destroy_model(previous.model);
        }
    }

    /// Paths with a background load pending or a version kept while reloading.
    pub(super) fn background_paths(&self) -> Vec<String> {
        let Some(bg) = &self.background else {
            return Vec::new();
        };
        let mut paths: Vec<String> = bg
            .pending
            .keys()
            .chain(bg.previous.keys())
            .cloned()
            .collect();
        paths.sort();
        paths.dedup();
        paths
    }
}
