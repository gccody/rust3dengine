//! GPU side of custom material shaders ([`crate::custom_shader`]).
//!
//! The CPU checks of [`crate::custom_shader::compile`] reject everything they can, but a
//! driver may still refuse a module or a pipeline (a backend limit, a compiler bug). wgpu
//! reports such errors to the device's uncaptured-error handler, whose default panics, so
//! every GPU object built from user code is created inside error scopes here: an error
//! marks the shader as failed, its pipelines are dropped and its draws fall back to the
//! built-in shading, instead of taking the editor or the game down.
//!
//! **Pipelines are built off the render thread.** A custom shader needs about a dozen
//! pipelines per vertex flavour and sample count, and driver compilation of a large user
//! shader can take long enough to stall frames. So each missing set is built by a worker
//! thread (wgpu error scopes are per thread, so the worker opens its own) while the frames
//! skip the draws that need it (hidden, rather than flashing the built-in shading for a few
//! frames before the custom look appears); the next frame after the worker finishes draws
//! them with the custom pipelines. A shader the GPU refuses falls back to the built-in
//! shading for good, so it stays visible. Creating a shader starts the build of its most likely set
//! (rigid meshes at the sample count of the last frame) right away. Offscreen renders that
//! are read back ([`Renderer::render_to_rgba`]) and reflection probe captures wait for the
//! builds they need, so screenshots, previews and probes always show the custom look.
//! No wgpu pipeline cache is used: it exists only on Vulkan behind an optional feature, and
//! drivers keep their own shader caches, which make rebuilding a known shader cheap.

use std::future::Future;
use std::thread::JoinHandle;

use crate::context::GpuContext;
use crate::custom_shader::{
    CompiledShader, CustomShaderError, CustomShaderHandle, CustomShaderInfo, CustomShading,
    user_line_of,
};
use crate::frame::FrameDesc;
use crate::pipelines::{CustomBuild, CustomBuilt, CustomDebug};
use crate::uniforms::Batch;

use super::Renderer;

/// A custom shader the renderer holds.
#[derive(Debug)]
pub(super) struct CustomShaderEntry {
    info: CustomShaderInfo,
    /// Why the GPU refused one of its pipelines (the shader then renders built-in).
    failed: Option<String>,
    /// Line mapping of the composed module, for driver messages.
    user_line: u32,
    user_lines: u32,
    /// Bound shader textures (the pipelines use the textured material layout): bit `i`
    /// set when slot `i` is a normal map. `None` without `// @texture`s, or on a device
    /// without the slots (the module then reads the fallbacks).
    textures: Option<u8>,
}

/// A pipeline build running on a worker thread.
#[derive(Debug)]
pub(super) struct BuildJob {
    handle: CustomShaderHandle,
    deformed: bool,
    samples: u32,
    thread: JoinHandle<(CustomBuilt, Option<String>)>,
}

/// Runs `create` inside validation, out-of-memory and internal error scopes and returns
/// the first error they captured. Scopes belong to the calling thread.
fn scoped<T>(device: &wgpu::Device, create: impl FnOnce() -> T) -> (T, Option<String>) {
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let value = create();
    // Scopes pop innermost first.
    let errors = [
        wait(internal.pop()),
        wait(memory.pop()),
        wait(validation.pop()),
    ];
    let error = errors.into_iter().flatten().next().map(|e| e.to_string());
    (value, error)
}

/// Resolves an error-scope future. On native backends the result is ready immediately.
fn wait<F: Future>(future: F) -> F::Output {
    pollster::block_on(future)
}

/// The pipeline key of a shader handle (0 is the built-in shading).
fn key(handle: CustomShaderHandle) -> u32 {
    handle.index.saturating_add(1)
}

impl Renderer {
    /// Creates the GPU module of a shader that passed [`crate::custom_shader::compile`]
    /// (from its validated naga module; no WGSL is parsed here) and starts building its
    /// pipelines on a worker thread. Until they exist its draws use the built-in shading
    /// (offscreen renders that are read back wait for them). Pipelines for other vertex
    /// flavours and sample counts are built the same way when a draw first needs them; a
    /// pipeline the driver refuses marks the shader failed (see
    /// [`Self::custom_shader_error`]) and its draws keep the built-in shading.
    ///
    /// # Errors
    ///
    /// [`CustomShaderError::Gpu`] when the driver refuses the module.
    pub fn create_custom_shader(
        &mut self,
        ctx: &GpuContext,
        shader: &CompiledShader,
    ) -> Result<CustomShaderHandle, CustomShaderError> {
        let device = &ctx.device;
        let info = shader.info();
        let bound = info.textures.is_empty() || self.pipelines.shader_textures();
        let (naga_module, user_line) = match &shader.unbound {
            Some((module, line)) if !bound => {
                log::warn!(
                    "this GPU allows {} sampled textures per shader stage, custom shader \
                     textures need {}: the shader runs with its textures unassigned",
                    device.limits().max_sampled_textures_per_shader_stage,
                    crate::custom_shader::SHADER_TEXTURE_LIMIT
                );
                (module, *line)
            }
            _ => (&shader.module, shader.user_line),
        };
        #[cfg(any(test, feature = "shader-check"))]
        crate::shader_portability::check_module("custom material shader", naga_module);
        let (module, error) = scoped(device, || {
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("custom material shader"),
                source: wgpu::ShaderSource::Naga(std::borrow::Cow::Owned((**naga_module).clone())),
            })
        });
        if let Some(error) = error {
            return Err(CustomShaderError::Gpu(map_lines(
                user_line,
                shader.user_lines,
                &error,
            )));
        }
        let textures = (bound && !info.textures.is_empty()).then(|| info.normal_slots());
        let (index, generation) = self.custom_shaders.insert(CustomShaderEntry {
            info: info.clone(),
            failed: None,
            user_line,
            user_lines: shader.user_lines,
            textures,
        });
        let handle = CustomShaderHandle { index, generation };
        self.pipelines
            .add_custom(key(handle), module, textures.is_some());
        // Prewarm the set nearly every material needs.
        self.start_build(device, handle, false, self.custom_samples);
        Ok(handle)
    }

    /// Whether custom shaders' `// @texture`s are bound on this device. Without the
    /// sampled-texture slots ([`crate::custom_shader::SHADER_TEXTURE_LIMIT`] per stage)
    /// such shaders run with every texture reading its kind's fallback.
    #[must_use]
    pub fn shader_textures_supported(&self) -> bool {
        self.pipelines.shader_textures()
    }

    /// Frees a custom shader. Materials still naming it render with the built-in shading.
    /// Returns `false` for stale handles.
    pub fn destroy_custom_shader(&mut self, handle: CustomShaderHandle) -> bool {
        if self
            .custom_shaders
            .remove(handle.index, handle.generation)
            .is_none()
        {
            return false;
        }
        self.pipelines.remove_custom(key(handle));
        true
    }

    /// Why a shader's pipelines could not be created, if they could not (its draws then
    /// use the built-in shading). `None` also for stale handles, and while builds that
    /// have not finished yet may still fail.
    #[must_use]
    pub fn custom_shader_error(&self, handle: CustomShaderHandle) -> Option<&str> {
        self.custom_shaders
            .get(handle.index, handle.generation)
            .and_then(|e| e.failed.as_deref())
    }

    /// What a live shader declares (`None` for stale handles).
    #[must_use]
    pub fn custom_shader_info(&self, handle: CustomShaderHandle) -> Option<&CustomShaderInfo> {
        self.custom_shaders
            .get(handle.index, handle.generation)
            .map(|e| &e.info)
    }

    /// Number of live custom shaders.
    #[must_use]
    pub fn custom_shader_count(&self) -> usize {
        self.custom_shaders.len()
    }

    /// Number of custom shader pipeline builds still running on worker threads.
    #[must_use]
    pub fn custom_shader_builds_pending(&self) -> usize {
        self.custom_jobs.len()
    }

    /// Whether a live shader's pipelines for rigid (`deformed == false`) or skinned and
    /// morphed meshes at a sample count exist, so draws use it rather than the built-in
    /// shading.
    #[must_use]
    pub fn custom_shader_ready(
        &self,
        handle: CustomShaderHandle,
        deformed: bool,
        samples: u32,
    ) -> bool {
        self.custom_shaders
            .get(handle.index, handle.generation)
            .is_some_and(|e| e.failed.is_none())
            && self.pipelines.has_custom(key(handle), deformed, samples)
    }

    /// Waits for every running custom shader pipeline build and stores the results
    /// (what [`Self::render_to_rgba`] does for the builds its frame needs).
    pub fn wait_for_custom_shaders(&mut self) {
        let jobs = std::mem::take(&mut self.custom_jobs);
        for job in jobs {
            self.finish_build(job);
        }
    }

    /// Stores finished builds, starts the builds this frame's custom-shaded draws need
    /// (rigid always, since a deformed draw can fall back to rigid; deformed when the mesh
    /// can deform) and, when `block`, waits for them.
    pub(super) fn prepare_custom_shaders(
        &mut self,
        device: &wgpu::Device,
        frame: &FrameDesc<'_>,
        samples: u32,
        block: bool,
    ) {
        self.custom_samples = samples;
        self.collect_finished_builds();
        if self.custom_shaders.is_empty() {
            return;
        }
        let mut needed = Vec::new();
        // Instance batches draw rigid meshes.
        for batch in frame.instance_batches {
            if let Some(custom) = batch.material.custom
                && !needed.contains(&(custom.shader, false))
            {
                needed.push((custom.shader, false));
                self.start_build(device, custom.shader, false, samples);
            }
        }
        for item in frame.draws {
            let Some(custom) = item.material.custom else {
                continue;
            };
            let deformable = item.deform.is_some()
                && self
                    .meshes
                    .get(item.mesh.index, item.mesh.generation)
                    .is_some_and(|m| m.deform.is_some());
            for deformed in [false, true] {
                if (deformed && !deformable) || needed.contains(&(custom.shader, deformed)) {
                    continue;
                }
                needed.push((custom.shader, deformed));
                self.start_build(device, custom.shader, deformed, samples);
            }
        }
        if block {
            let (wanted, other): (Vec<BuildJob>, Vec<BuildJob>) =
                std::mem::take(&mut self.custom_jobs)
                    .into_iter()
                    .partition(|job| {
                        job.samples == samples && needed.contains(&(job.handle, job.deformed))
                    });
            self.custom_jobs = other;
            for job in wanted {
                self.finish_build(job);
            }
        }
    }

    /// Starts building a shader's missing pipelines for a flavour and sample count on a
    /// worker thread, unless they exist, are being built, or the shader failed.
    fn start_build(
        &mut self,
        device: &wgpu::Device,
        handle: CustomShaderHandle,
        deformed: bool,
        samples: u32,
    ) {
        let Some(entry) = self.custom_shaders.get(handle.index, handle.generation) else {
            return;
        };
        if entry.failed.is_some()
            || self
                .custom_jobs
                .iter()
                .any(|j| j.handle == handle && j.deformed == deformed && j.samples == samples)
        {
            return;
        }
        let Some(build) = self.pipelines.custom_build(key(handle), deformed, samples) else {
            return;
        };
        let worker_device = device.clone();
        let spawned = std::thread::Builder::new()
            .name("ember-shader-pipelines".into())
            .spawn(move || build_scoped(&worker_device, build));
        match spawned {
            Ok(thread) => self.custom_jobs.push(BuildJob {
                handle,
                deformed,
                samples,
                thread,
            }),
            Err(e) => {
                // No thread: build here rather than never.
                log::warn!("custom shader pipelines built on the render thread: {e}");
                if let Some(build) = self.pipelines.custom_build(key(handle), deformed, samples) {
                    let result = build_scoped(device, build);
                    self.install_build(handle, result);
                }
            }
        }
    }

    /// Stores the builds that finished, without waiting for the others.
    fn collect_finished_builds(&mut self) {
        if self.custom_jobs.iter().all(|j| !j.thread.is_finished()) {
            return;
        }
        let (done, running): (Vec<BuildJob>, Vec<BuildJob>) = std::mem::take(&mut self.custom_jobs)
            .into_iter()
            .partition(|j| j.thread.is_finished());
        self.custom_jobs = running;
        for job in done {
            self.finish_build(job);
        }
    }

    /// Waits for one build and stores its pipelines (or its failure).
    fn finish_build(&mut self, job: BuildJob) {
        let result = job.thread.join().unwrap_or_else(|_| {
            (
                CustomBuilt::empty(job.deformed, job.samples),
                Some("the pipeline build thread panicked".to_string()),
            )
        });
        self.install_build(job.handle, result);
    }

    fn install_build(
        &mut self,
        handle: CustomShaderHandle,
        (built, error): (CustomBuilt, Option<String>),
    ) {
        // A shader destroyed meanwhile (perhaps replaced by a new one in the same slot,
        // with the same pipeline key) must not receive the old build.
        let Some(entry) = self.custom_shaders.get(handle.index, handle.generation) else {
            return;
        };
        match error {
            None => self.pipelines.install_custom(key(handle), built),
            Some(error) => {
                let error = map_lines(entry.user_line, entry.user_lines, &error);
                log::warn!("custom material shader disabled, the GPU rejected it: {error}");
                self.pipelines.remove_custom(key(handle));
                if let Some(entry) = self.custom_shaders.get_index_mut(handle.index) {
                    entry.failed = Some(error);
                }
            }
        }
    }

    /// The material-group key part of a draw's shader textures: `None` for the built-in
    /// shading (`shader` 0) and shaders without bound textures, so their draws share the
    /// plain material groups.
    pub(super) fn shader_texture_key(
        &self,
        material: &crate::frame::MaterialParams,
        shader: u32,
    ) -> Option<crate::frame::ShaderTextureKey> {
        let custom = material.custom.as_ref().filter(|_| shader != 0)?;
        let handle = custom.shader;
        let entry = self.custom_shaders.get(handle.index, handle.generation)?;
        let normal = entry.textures?;
        let count = entry.info.textures.len();
        Some(crate::frame::ShaderTextureKey {
            textures: std::array::from_fn(|i| custom.textures[i].filter(|_| i < count)),
            normal,
            sampler: material.sampler.bits(),
        })
    }

    /// The batch shader key of a material's custom shading and the culling margin of its
    /// vertex hook: 0 (built-in) without one, for a stale handle or a failed shader; the
    /// shader's key once its pipelines exist. `None` while they are still being built: the
    /// draw is hidden for those frames rather than shown with the wrong (built-in) look.
    pub(super) fn custom_shader_key(
        &self,
        custom: Option<&CustomShading>,
        deformed: bool,
        samples: u32,
    ) -> Option<(u32, f32)> {
        let Some(custom) = custom else {
            return Some((0, 0.0));
        };
        let handle = custom.shader;
        match self.custom_shaders.get(handle.index, handle.generation) {
            Some(entry) if entry.failed.is_none() => {
                if self.pipelines.has_custom(key(handle), deformed, samples) {
                    Some((key(handle), entry.info.bounds_padding))
                } else if self
                    .custom_jobs
                    .iter()
                    .any(|j| j.handle == handle && j.deformed == deformed && j.samples == samples)
                {
                    None
                } else {
                    Some((0, 0.0))
                }
            }
            _ => Some((0, 0.0)),
        }
    }
}

impl Renderer {
    /// Builds the debug-view pipelines (`debug`) of the custom shaders `batches` draw with,
    /// so the overdraw and wireframe views show their `vertex` displacement. Built on the
    /// frame thread (debug views are diagnostics; a one-time stall when switching to one is
    /// acceptable) inside error scopes: a refused pipeline leaves that shader on the
    /// built-in, undisplaced debug pipeline.
    pub(super) fn prepare_custom_debug<'a>(
        &mut self,
        device: &wgpu::Device,
        debug: CustomDebug,
        batches: impl Iterator<Item = &'a Batch>,
    ) {
        let mut wanted: Vec<(u32, bool)> = batches
            .filter(|b| b.shader != 0)
            .map(|b| (b.shader, b.deformed))
            .collect();
        wanted.sort_unstable();
        wanted.dedup();
        for (shader, deformed) in wanted {
            let Some(build) = self.pipelines.custom_debug_build(shader, debug, deformed) else {
                continue;
            };
            let (built, error) = scoped(device, || build.build(device));
            if let Some(e) = &error {
                log::warn!("a custom shader's debug-view pipeline was refused: {e}");
            }
            self.pipelines.install_custom_debug(
                shader,
                debug,
                deformed,
                error.is_none().then_some(built),
            );
        }
    }
}

/// Builds pipelines inside error scopes of the current thread.
fn build_scoped(device: &wgpu::Device, build: CustomBuild) -> (CustomBuilt, Option<String>) {
    scoped(device, || build.build(device))
}

/// Rewrites `:line:` positions of the composed module in a driver message to the user's
/// lines where they fall inside the user's code (best effort; the message stays intact
/// otherwise).
fn map_lines(user_line: u32, user_lines: u32, message: &str) -> String {
    let mut out = String::with_capacity(message.len());
    let mut rest = message;
    while let Some(start) = rest.find("wgsl:") {
        let (head, tail) = rest.split_at(start + "wgsl:".len());
        out.push_str(head);
        let digits = tail.bytes().take_while(u8::is_ascii_digit).count();
        let (number, after) = tail.split_at(digits);
        match number
            .parse::<u32>()
            .ok()
            .and_then(|n| user_line_of(user_line, user_lines, n))
        {
            Some(line) => {
                out.push_str(&line.to_string());
                out.push_str(" (your shader)");
            }
            None => out.push_str(number),
        }
        rest = after;
    }
    out.push_str(rest);
    out
}
