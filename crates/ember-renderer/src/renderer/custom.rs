//! GPU side of custom material shaders ([`crate::custom_shader`]).
//!
//! The CPU checks of [`crate::custom_shader::compile`] reject everything they can, but a
//! driver may still refuse a module or a pipeline (a backend limit, a compiler bug). wgpu
//! reports such errors to the device's uncaptured-error handler, whose default panics, so
//! every GPU object built from user code is created inside error scopes here: an error
//! marks the shader as failed, its pipelines are dropped and its draws fall back to the
//! built-in shading, instead of taking the editor or the game down.

use std::future::Future;

use crate::context::GpuContext;
use crate::custom_shader::{
    CompiledShader, CustomShaderError, CustomShaderHandle, CustomShaderInfo, CustomShading,
};
use crate::frame::FrameDesc;

use super::Renderer;

/// A custom shader the renderer holds.
#[derive(Debug)]
pub(super) struct CustomShaderEntry {
    info: CustomShaderInfo,
    /// Why the GPU refused one of its pipelines (the shader then renders built-in).
    failed: Option<String>,
}

/// Runs `create` inside validation, out-of-memory and internal error scopes and returns
/// the first error they captured.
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
    /// Creates the GPU module of a shader that passed [`crate::custom_shader::compile`].
    /// Its pipelines are built when a draw first uses it (per vertex flavour and MSAA
    /// sample count); a pipeline the driver refuses marks the shader failed (see
    /// [`Self::custom_shader_error`]) and its draws use the built-in shading.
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
        let (module, error) = scoped(device, || {
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("custom material shader"),
                source: wgpu::ShaderSource::Wgsl(shader.source.as_str().into()),
            })
        });
        if let Some(error) = error {
            return Err(CustomShaderError::Gpu(map_lines(shader, &error)));
        }
        let (index, generation) = self.custom_shaders.insert(CustomShaderEntry {
            info: shader.info().clone(),
            failed: None,
        });
        let handle = CustomShaderHandle { index, generation };
        self.pipelines.add_custom(key(handle), module);
        Ok(handle)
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
    /// use the built-in shading). `None` also for stale handles.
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

    /// Builds the pipelines this frame's custom-shaded draws need, before the draws are
    /// collected (rigid always, since a deformed draw can fall back to rigid; deformed when
    /// the mesh can deform).
    pub(super) fn prepare_custom_shaders(
        &mut self,
        device: &wgpu::Device,
        frame: &FrameDesc<'_>,
        samples: u32,
    ) {
        if self.custom_shaders.is_empty() {
            return;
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
            self.ensure_custom_pipelines(device, custom.shader, false, samples);
            if deformable {
                self.ensure_custom_pipelines(device, custom.shader, true, samples);
            }
        }
    }

    fn ensure_custom_pipelines(
        &mut self,
        device: &wgpu::Device,
        handle: CustomShaderHandle,
        deformed: bool,
        samples: u32,
    ) {
        let Some(entry) = self.custom_shaders.get(handle.index, handle.generation) else {
            return;
        };
        if entry.failed.is_some() || self.pipelines.has_custom(key(handle), deformed, samples) {
            return;
        }
        let pipelines = &mut self.pipelines;
        let (_, error) = scoped(device, || {
            pipelines.ensure_custom(device, key(handle), deformed, samples)
        });
        if let Some(error) = error {
            log::warn!("custom material shader disabled, the GPU rejected it: {error}");
            self.pipelines.remove_custom(key(handle));
            if let Some(entry) = self.custom_shaders.get_index_mut(handle.index) {
                entry.failed = Some(error);
            }
        }
    }

    /// The batch shader key of a material's custom shading: 0 (built-in) unless the
    /// shader is live and its pipelines exist, and the culling margin of its vertex hook.
    pub(super) fn custom_shader_key(
        &self,
        custom: Option<&CustomShading>,
        deformed: bool,
        samples: u32,
    ) -> (u32, f32) {
        let Some(custom) = custom else {
            return (0, 0.0);
        };
        let handle = custom.shader;
        match self.custom_shaders.get(handle.index, handle.generation) {
            Some(entry)
                if entry.failed.is_none()
                    && self.pipelines.has_custom(key(handle), deformed, samples) =>
            {
                (key(handle), entry.info.bounds_padding)
            }
            _ => (0, 0.0),
        }
    }
}

/// Rewrites `:line:` positions of the composed module in a driver message to the user's
/// lines where they fall inside the user's code (best effort; the message stays intact
/// otherwise).
fn map_lines(shader: &CompiledShader, message: &str) -> String {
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
            .and_then(|n| shader.user_line_of(n))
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
