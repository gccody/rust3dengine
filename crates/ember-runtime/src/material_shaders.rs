//! Custom material shaders in scenes: loading the shader a [`Material`] names, compiling it
//! through the renderer's validation, caching it per reference, hot-reloading `.wgsl` files
//! when they change on disk, and turning a material's parameter table into the packed
//! values the renderer reads. A material's shader textures
//! ([`Material::shader_textures`]) are loaded by the scene renderer as the kind each
//! `// @texture` declares ([`texture_use`]).
//!
//! A material graph (`.matgraph`, [`ember_core::material_graph`]) is a shader too: its
//! source is the WGSL the graph compiles to ([`graph_shader`]), so graphs get the same
//! validation, caching and hot reload as `.wgsl` files, and their errors name the node.
//!
//! Shader code is untrusted (a scene from the internet can carry one), so every failure is
//! a reported error, never a panic: a material whose shader cannot be read, compiled or
//! created on the GPU renders with an unmistakable magenta *error material* and the error
//! (with the line in the user's file) is reported once through the scene renderer's
//! errors, which the editor shows in its console. Fixing and saving the file reloads it.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::time::SystemTime;

use ember_core::Material;
use ember_core::assets::AssetSource;
use ember_core::glam::{Vec3, Vec4};
use ember_core::import_settings::TextureUse;
use ember_core::material_graph::{self, GraphShader, is_graph_path};
use ember_core::material_shader::{ShaderRef, parse_shader_ref};
use ember_renderer::custom_shader::{self, CompiledShader, CustomShaderError, MAX_SOURCE_BYTES};
use ember_renderer::{
    AlphaMode, CustomShaderHandle, CustomShaderInfo, CustomShading, GpuContext, MaterialParams,
    Renderer, TextureKind,
};

/// How a shader texture of `kind` is imported (colour space and compression).
#[must_use]
pub fn texture_use(kind: TextureKind) -> TextureUse {
    match kind {
        TextureKind::Color => TextureUse::Color,
        TextureKind::Linear => TextureUse::Data,
        TextureKind::Normal => TextureUse::Normal,
    }
}

/// The textures a material assigns to its shader's `// @texture`s, with the use each
/// declared kind needs (the shader's header is read; nothing when it does not load, and
/// assignments the shader does not declare are skipped).
pub fn shader_texture_uses(
    assets: &dyn AssetSource,
    material: &Material,
) -> Vec<(String, TextureUse)> {
    let Some(reference) = material
        .shader
        .as_deref()
        .filter(|_| !material.shader_textures.is_empty())
    else {
        return Vec::new();
    };
    let Ok(parsed) = parse_shader_ref(reference) else {
        return Vec::new();
    };
    let Ok(info) = shader_source(assets, &parsed)
        .and_then(|source| custom_shader::parse_info(&source).map_err(|e| e.to_string()))
    else {
        return Vec::new();
    };
    info.textures
        .iter()
        .filter_map(|t| {
            let path = material.shader_textures.get(&t.name)?;
            Some((path.clone(), texture_use(t.kind)))
        })
        .collect()
}

/// The colour of the error material (emitted, so it shows in any lighting).
pub const ERROR_COLOR: Vec3 = Vec3::new(1.0, 0.0, 1.0);

/// The source text of a shader reference (a preset's built-in text or the file's).
///
/// # Errors
///
/// A readable message for unknown presets, missing, oversized or non-UTF-8 files.
pub fn shader_source(
    assets: &dyn AssetSource,
    reference: &ShaderRef,
) -> Result<Cow<'static, str>, String> {
    match reference {
        ShaderRef::Builtin(id) => custom_shader::preset(id)
            .map(|p| Cow::Borrowed(p.source))
            .ok_or_else(|| {
                let known: Vec<&str> = custom_shader::PRESETS.iter().map(|p| p.id).collect();
                format!(
                    "unknown built-in shader `{id}` (known: {})",
                    known.join(", ")
                )
            }),
        ShaderRef::Asset(path) if is_node_graph(path) => {
            graph_shader(assets, path).map(|g| Cow::Owned(g.source))
        }
        ShaderRef::Asset(path) => {
            if assets
                .size(path)
                .is_some_and(|n| n > MAX_SOURCE_BYTES as u64)
            {
                return Err(format!(
                    "the shader is larger than {MAX_SOURCE_BYTES} bytes"
                ));
            }
            let bytes = assets.read(path).map_err(|e| e.to_string())?;
            String::from_utf8(bytes)
                .map(Cow::Owned)
                .map_err(|_| "the shader is not UTF-8 text".to_string())
        }
    }
}

/// Reads and compiles (validates) the shader `reference` names, without a GPU.
///
/// # Errors
///
/// A one-line message naming the file and, where known, the line of the problem.
pub fn compile_reference(
    assets: &dyn AssetSource,
    reference: &str,
) -> Result<CompiledShader, String> {
    let parsed = parse_shader_ref(reference).map_err(|e| e.to_string())?;
    if let ShaderRef::Asset(path) = &parsed
        && is_node_graph(path)
    {
        let graph = graph_shader(assets, path)?;
        return custom_shader::compile(&graph.source)
            .map_err(|e| describe_graph(reference, &graph, &e));
    }
    let source = shader_source(assets, &parsed)?;
    custom_shader::compile(&source).map_err(|e| describe(reference, &e))
}

/// Reads the material graph `path` and compiles it to custom-shader WGSL (not validated
/// yet: [`compile_reference`] does that).
///
/// # Errors
/// A readable message for unreadable or malformed files and for the graph's problems
/// (the first one, naming its node, and how many more there are).
pub fn graph_shader(assets: &dyn AssetSource, path: &str) -> Result<GraphShader, String> {
    if assets
        .size(path)
        .is_some_and(|n| n > material_graph::MAX_GRAPH_BYTES as u64)
    {
        return Err(format!(
            "{path}: the material graph is larger than {} bytes",
            material_graph::MAX_GRAPH_BYTES
        ));
    }
    let mut graph = read_graph(assets, path).map_err(|e| format!("{path}: {e}"))?;
    if material_graph::is_function_path(path) {
        // A function used as a shader shows its preview (its first output).
        graph = material_graph::function_preview(&graph);
    }
    material_graph::compile_with_functions(&graph, &mut |f| {
        material_graph::function_path(f).map_err(|e| e.to_string())?;
        read_graph(assets, f)
    })
    .map_err(|errors| {
        let more = match errors.len() {
            0 | 1 => String::new(),
            n => format!(" (and {} more)", n - 1),
        };
        let first = errors.first().map_or_else(
            || "the graph does not compile".to_string(),
            ToString::to_string,
        );
        format!("{path}: {first}{more}")
    })
}

/// Whether `path` is compiled from nodes: a material graph, or a material function (its
/// preview).
fn is_node_graph(path: &str) -> bool {
    is_graph_path(path) || material_graph::is_function_path(path)
}

/// Reads and parses the graph or material function file `path` (size-checked).
///
/// # Errors
/// A readable message for missing, oversized, non-UTF-8 or malformed files.
pub fn read_graph(
    assets: &dyn AssetSource,
    path: &str,
) -> Result<material_graph::MaterialGraph, String> {
    if assets
        .size(path)
        .is_some_and(|n| n > material_graph::MAX_GRAPH_BYTES as u64)
    {
        return Err(format!(
            "larger than {} bytes",
            material_graph::MAX_GRAPH_BYTES
        ));
    }
    let bytes = assets.read(path).map_err(|e| e.to_string())?;
    let text = String::from_utf8(bytes).map_err(|_| "not UTF-8 text".to_string())?;
    material_graph::parse_graph(&text).map_err(|e| e.to_string())
}

/// The files a shader reference is made from, with their modification times: the
/// shader or graph file and every material function the graph calls (directly or
/// through other functions). Empty for built-in presets.
pub fn shader_files(
    assets: &dyn AssetSource,
    reference: &str,
) -> Vec<(String, Option<SystemTime>)> {
    let Ok(ShaderRef::Asset(path)) = parse_shader_ref(reference) else {
        return Vec::new();
    };
    let mut files = vec![path.clone()];
    if is_node_graph(&path) {
        let mut todo = vec![(path, 0usize)];
        while let Some((p, depth)) = todo.pop() {
            if depth > material_graph::MAX_FUNCTION_DEPTH {
                continue;
            }
            let Ok(g) = read_graph(assets, &p) else {
                continue;
            };
            for n in &g.nodes {
                if let material_graph::NodeKind::Function(call) = &n.kind
                    && let Ok(f) = material_graph::function_path(&call.path)
                    && !files.contains(&f)
                {
                    files.push(f.clone());
                    todo.push((f, depth + 1));
                }
            }
        }
    }
    files
        .into_iter()
        .map(|f| {
            let t = assets.modified(&f);
            (f, t)
        })
        .collect()
}

/// A validation error of a graph's generated shader, named after the node whose code the
/// error is in (the generated line means nothing to the artist).
pub fn describe_graph(reference: &str, graph: &GraphShader, error: &CustomShaderError) -> String {
    let message = error
        .diagnostic()
        .map_or_else(|| error.to_string(), |d| d.message.clone());
    match error.line().and_then(|l| graph.node_at_line(l)) {
        Some(node) => format!("{reference}: node {node}: {message}"),
        None => format!("{reference}: {message}"),
    }
}

/// `"<reference>:<line>: <message>"` (or without the line when the error has none).
pub fn describe(reference: &str, error: &CustomShaderError) -> String {
    match error.line() {
        Some(line) => {
            let message = error
                .diagnostic()
                .map_or_else(|| error.to_string(), |d| d.message.clone());
            format!("{reference}:{line}: {message}")
        }
        None => format!("{reference}: {error}"),
    }
}

/// Packs a material's parameter values for `info` (missing or non-finite ones take the
/// shader's defaults).
pub fn pack_params(info: &CustomShaderInfo, params: &BTreeMap<String, Vec4>) -> [Vec4; 4] {
    info.pack(|p| params.get(&p.name).copied())
}

/// Turns `params` into the error material (keeps only double-sidedness).
pub fn error_material(params: &mut MaterialParams) {
    *params = MaterialParams {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        metallic: 0.0,
        roughness: 1.0,
        emissive: ERROR_COLOR,
        emissive_strength: 1.0,
        double_sided: params.double_sided,
        ..MaterialParams::default()
    };
}

/// A shader the cache created on the GPU.
#[derive(Debug, Clone)]
pub struct LoadedShader {
    /// The renderer's handle.
    pub handle: CustomShaderHandle,
    /// What the shader declares.
    pub info: CustomShaderInfo,
}

#[derive(Debug)]
struct CachedShader {
    result: Result<LoadedShader, String>,
    /// Files the shader was made from (the shader or graph, then the material functions
    /// a graph calls) and their times then (empty for presets).
    files: Vec<(String, Option<SystemTime>)>,
    /// A GPU failure of the loaded shader was already reported.
    gpu_reported: bool,
}

/// Compiled shaders by reference, with hot reload. Owned by the scene renderer; the GPU
/// shaders it creates are destroyed when entries are dropped through its methods.
#[derive(Debug, Default)]
pub struct ShaderCache {
    entries: HashMap<String, CachedShader>,
}

impl ShaderCache {
    /// Number of cached references (failed ones included).
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether nothing is cached.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The loaded shader of `reference`, loading it on first use. A failure is pushed to
    /// `errors` once (until the file changes) and gives `Err(())`.
    fn get(
        &mut self,
        ctx: &GpuContext,
        renderer: &mut Renderer,
        assets: &dyn AssetSource,
        reference: &str,
        errors: &mut Vec<String>,
    ) -> Result<&mut CachedShader, ()> {
        if !self.entries.contains_key(reference) {
            let files = shader_files(assets, reference);
            let result = compile_reference(assets, reference).and_then(|compiled| {
                renderer
                    .create_custom_shader(ctx, &compiled)
                    .map(|handle| LoadedShader {
                        handle,
                        info: compiled.info().clone(),
                    })
                    .map_err(|e| describe(reference, &e))
            });
            if let Err(e) = &result {
                errors.push(e.clone());
            }
            self.entries.insert(
                reference.to_string(),
                CachedShader {
                    result,
                    files,
                    gpu_reported: false,
                },
            );
        }
        self.entries.get_mut(reference).ok_or(())
    }

    /// Sets `params.custom` from the material's shader, or turns `params` into the error
    /// material when the shader failed. Materials without a shader are left alone.
    pub fn apply(
        &mut self,
        ctx: &GpuContext,
        renderer: &mut Renderer,
        assets: &dyn AssetSource,
        material: &Material,
        params: &mut MaterialParams,
        errors: &mut Vec<String>,
    ) {
        let Some(reference) = material.shader.as_deref().filter(|s| !s.is_empty()) else {
            return;
        };
        let Ok(entry) = self.get(ctx, renderer, assets, reference, errors) else {
            error_material(params);
            return;
        };
        let loaded = match &entry.result {
            Ok(loaded) => loaded,
            Err(_) => {
                error_material(params);
                return;
            }
        };
        if let Some(gpu) = renderer.custom_shader_error(loaded.handle) {
            if !entry.gpu_reported {
                entry.gpu_reported = true;
                errors.push(format!("{reference}: the GPU rejected the shader: {gpu}"));
            }
            error_material(params);
            return;
        }
        params.custom = Some(CustomShading::new(
            loaded.handle,
            pack_params(&loaded.info, &material.shader_params),
        ));
        if loaded.info.alpha_clip && params.alpha_mode == AlphaMode::Opaque {
            params.alpha_mode = AlphaMode::Mask(0.5);
        }
    }

    /// The cached state of a reference, if it was used: its declarations or its error.
    pub fn status(&self, reference: &str) -> Option<Result<&CustomShaderInfo, &str>> {
        self.entries.get(reference).map(|e| match &e.result {
            Ok(loaded) => Ok(&loaded.info),
            Err(message) => Err(message.as_str()),
        })
    }

    /// Drops shaders whose file changed (or appeared or disappeared) so they are compiled
    /// again on next use; returns their paths.
    pub fn reload_changed(
        &mut self,
        renderer: &mut Renderer,
        assets: &dyn AssetSource,
    ) -> Vec<String> {
        let stale: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, e)| {
                e.files
                    .iter()
                    .any(|(path, time)| assets.modified(path) != *time)
            })
            .map(|(reference, _)| reference.clone())
            .collect();
        let mut paths = Vec::with_capacity(stale.len());
        for reference in stale {
            if let Some(entry) = self.entries.remove(&reference) {
                if let Ok(loaded) = entry.result {
                    renderer.destroy_custom_shader(loaded.handle);
                }
                if let Some((path, _)) = entry.files.into_iter().next() {
                    paths.push(path);
                }
            }
        }
        paths
    }

    /// Drops every shader.
    pub fn clear(&mut self, renderer: &mut Renderer) {
        for (_, entry) in self.entries.drain() {
            if let Ok(loaded) = entry.result {
                renderer.destroy_custom_shader(loaded.handle);
            }
        }
    }
}

/// Most shaders [`InfoCache`] remembers (it starts over beyond that).
const MAX_CACHED_INFOS: usize = 64;

/// The parameter declarations of shaders by reference, re-read when the file changes:
/// what scripts check parameter names against without compiling the shader.
#[derive(Debug, Default)]
pub struct InfoCache {
    entries: HashMap<
        String,
        (
            Vec<(String, Option<SystemTime>)>,
            Result<CustomShaderInfo, String>,
        ),
    >,
    /// The shader reference of material assets by path (`None`: no shader or unreadable).
    /// The shader of each material asset, with the files it was read from (its own and its
    /// parents') and their modification times.
    assets: HashMap<String, (Vec<(String, Option<SystemTime>)>, Option<String>)>,
}

impl InfoCache {
    /// The shader a mesh renderer draws with: the material asset's, else the inline
    /// material's (see [`ember_core::lookdev::layer_material`]).
    pub fn effective_shader(
        &mut self,
        assets: &dyn AssetSource,
        mr: &ember_core::MeshRenderer,
    ) -> Option<String> {
        let from_asset = mr
            .material_asset
            .as_deref()
            .filter(|p| !p.is_empty())
            .and_then(|path| {
                let path = ember_core::lookdev::material_path(path).ok()?;
                let fresh = self
                    .assets
                    .get(&path)
                    .is_some_and(|(files, _)| files.iter().all(|(f, t)| assets.modified(f) == *t));
                if !fresh {
                    if self.assets.len() >= MAX_CACHED_INFOS {
                        self.assets.clear();
                    }
                    // Instances take the shader of their parents unless they override it.
                    let loaded = ember_core::material_instance::load_material(&path, &mut |f| {
                        assets.read(f).map_err(|e| e.to_string())
                    })
                    .ok();
                    let files = loaded
                        .as_ref()
                        .map_or_else(|| vec![path.clone()], |l| l.files.clone())
                        .into_iter()
                        .map(|f| {
                            let t = assets.modified(&f);
                            (f, t)
                        })
                        .collect();
                    let shader = loaded.and_then(|l| l.material.shader);
                    self.assets.insert(path.clone(), (files, shader));
                }
                self.assets.get(&path).and_then(|(_, s)| s.clone())
            });
        from_asset.or_else(|| mr.material.shader.clone().filter(|s| !s.is_empty()))
    }

    /// The declarations of the shader `reference` names.
    ///
    /// # Errors
    ///
    /// Why the shader cannot be read or its header is malformed.
    pub fn info(
        &mut self,
        assets: &dyn AssetSource,
        reference: &str,
    ) -> Result<&CustomShaderInfo, String> {
        let parsed = parse_shader_ref(reference).map_err(|e| e.to_string())?;
        let fresh = self
            .entries
            .get(reference)
            .is_some_and(|(files, _)| files.iter().all(|(f, t)| assets.modified(f) == *t));
        if !fresh {
            if self.entries.len() >= MAX_CACHED_INFOS {
                self.entries.clear();
            }
            let info = shader_source(assets, &parsed).and_then(|source| {
                custom_shader::parse_info(&source).map_err(|e| describe(reference, &e))
            });
            self.entries.insert(
                reference.to_string(),
                (shader_files(assets, reference), info),
            );
        }
        match self.entries.get(reference) {
            Some((_, Ok(info))) => Ok(info),
            Some((_, Err(e))) => Err(e.clone()),
            None => Err(format!("{reference}: not loaded")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_core::assets::FsAssetSource;

    #[test]
    fn presets_and_files_compile_and_errors_name_the_line() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("shaders")).unwrap();
        let write = |name: &str, bytes: &[u8]| {
            std::fs::write(dir.path().join("shaders").join(name), bytes).unwrap();
        };
        write(
            "red.wgsl",
            b"fn surface(input: SurfaceInput, s: Surface) -> Surface {\n    var o = s;\n    o.base_color = vec3<f32>(1.0, 0.0, 0.0);\n    return o;\n}\n",
        );
        write(
            "broken.wgsl",
            b"fn surface(input: SurfaceInput, s: Surface) -> Surface {\n    return 1.0;\n}\n",
        );
        write("binary.wgsl", &[0xff, 0xfe, 0x00]);
        let assets = FsAssetSource::new(dir.path());
        for preset in custom_shader::PRESETS {
            let reference = format!("builtin:{}", preset.id);
            assert!(
                compile_reference(&assets, &reference).is_ok(),
                "{reference}"
            );
        }
        assert!(compile_reference(&assets, "shaders/red.wgsl").is_ok());
        let err = compile_reference(&assets, "shaders/broken.wgsl").unwrap_err();
        assert!(err.starts_with("shaders/broken.wgsl:2:"), "{err}");
        assert!(
            compile_reference(&assets, "shaders/binary.wgsl")
                .unwrap_err()
                .contains("UTF-8")
        );
        assert!(
            compile_reference(&assets, "builtin:nope")
                .unwrap_err()
                .contains("dissolve")
        );
        assert!(compile_reference(&assets, "../escape.wgsl").is_err());
        assert!(compile_reference(&assets, "shaders/missing.wgsl").is_err());
    }

    #[test]
    fn params_pack_with_defaults() {
        let compiled = custom_shader::compile(
            custom_shader::preset("dissolve")
                .map(|p| p.source)
                .unwrap_or_default(),
        )
        .unwrap();
        let info = compiled.info();
        let mut params = BTreeMap::new();
        params.insert("amount".to_string(), Vec4::splat(0.75));
        let packed = pack_params(info, &params);
        let amount = info.param("amount").unwrap();
        let scale = info.param("scale").unwrap();
        let get = |offset: usize| packed[offset / 4][offset % 4];
        assert_eq!(get(amount.offset), 0.75);
        assert_eq!(get(scale.offset), scale.default[0]);
    }

    #[test]
    fn error_material_is_emissive_magenta() {
        let mut params = MaterialParams {
            double_sided: true,
            ..MaterialParams::default()
        };
        error_material(&mut params);
        assert_eq!(params.emissive, ERROR_COLOR);
        assert!(params.double_sided);
        assert!(params.custom.is_none());
    }
}
