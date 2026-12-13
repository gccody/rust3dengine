//! Baked lightmaps in the scene renderer (see `docs/renderer.md`, "Baked lightmaps").
//!
//! * **Baking.** [`SceneRenderer::lightmap_bake_input`] gathers what a bake reads from a
//!   world: every active, visible, rigid mesh whose [`MeshLightmap`] is on (one bake mesh
//!   per draw it makes, in draw order, with its material's diffuse colour, glow and
//!   alpha-tested cut-out; every level of detail of an entity with a [`Lod`]), the
//!   scene's directional, point, spot and area lights with their IES profiles and
//!   cookies, and the sky as the renderer lights with it. Skinned meshes are left out:
//!   they move, so they keep the volumes' and the sky's light. [`SceneRenderer::start_lightmap_bake`] runs the bake
//!   ([`ember_renderer::lightmap::bake_lightmaps`]) on a worker thread; the returned
//!   [`LightmapBake`] reports progress, cancels, and hands back the result.
//! * **Drawing.** The scene's lightmap file (`EnvironmentSettings::lightmaps.data`) is
//!   loaded and uploaded when it changes (path or file). A draw of a lightmapped entity
//!   then uses the baked copy of its mesh and its lightmap, if the entity is where and what
//!   it was when baked ([`lightmap_key`]) and the mesh still has the same index count;
//!   otherwise (moved, mesh replaced, model re-exported) it is *stale* and draws with the
//!   volumes' and sky's light until the next bake.
//!
//! A bake mesh's id is the entity id shifted left 16 bits plus the index of the draw
//! ([`object_id`]), so a glTF node with several primitives maps each to its own lightmap.
//! An entity with levels of detail splits those 16 bits into 4 of level and 12 of draw
//! ([`lightmap_slot`]); level 0 keeps the ids of an entity without levels.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Instant;

use ember_core::assets::AssetSource;
use ember_core::components::MeshLightmap;
use ember_core::glam::{Mat4, Vec3, Vec4};
use ember_core::lookdev::{LightCookie, LightProfile};
use ember_core::scene::SceneSettings;
use ember_core::{EntityId, Lod, Material, MeshRenderer, MeshSource, Skin, World};
use ember_renderer::lightmap::{
    AlphaMask, BakeControl, BakeLight, BakeLod, BakeMesh, LightmapBakeInput, LightmapBakeSettings,
    LightmapData, LightmapError, bake_lightmaps,
};
use ember_renderer::{
    AreaLightDesc, CameraDesc, FrameDesc, GpuContext, LightTexture, LightTextureId, LightmapDraw,
    MeshData, PointLightDesc, SpotLightDesc,
};

use crate::light_textures::{LightTextureKey, LightTextureKind};

use super::{
    ASSET_POLL_INTERVAL, FileTimes, SceneContents, SceneRenderer, file_times, files_changed,
    light_color, primary_sun, primitive_mesh, render_settings, slot_asset,
};

/// Most draws of one entity that can have lightmaps (the low 16 bits of [`object_id`]).
pub const MAX_LIGHTMAPPED_DRAWS: usize = 1 << 16;
/// Most draws of one level of detail that can have lightmaps (an entity with a [`Lod`]
/// splits the 16 bits of [`object_id`] into 4 bits of level and 12 of draw).
pub const MAX_LIGHTMAPPED_LOD_DRAWS: usize = 1 << 12;
/// Levels of detail that can have lightmaps (0 to 15; coarser ones draw unbaked).
pub const MAX_LIGHTMAPPED_LEVELS: usize = 16;

/// The bake mesh id of draw `draw` of entity `entity`.
#[must_use]
pub fn object_id(entity: EntityId, draw: usize) -> u64 {
    (entity.0 << 16) | (draw as u64 & 0xffff)
}

/// The draw slot of [`object_id`] for draw `draw` of level `level` of an entity with
/// levels of detail (`level` `None`: the entity has none), when it can have a lightmap.
#[must_use]
pub fn lightmap_slot(level: Option<usize>, draw: usize) -> Option<usize> {
    match level {
        None => (draw < MAX_LIGHTMAPPED_DRAWS).then_some(draw),
        Some(level) => (level < MAX_LIGHTMAPPED_LEVELS && draw < MAX_LIGHTMAPPED_LOD_DRAWS)
            .then_some((level << 12) | draw),
    }
}

/// The level of `lod` that draws `mesh`: the finest level whose mesh it is (levels that
/// repeat a mesh share its lightmap). `None` when no level draws it.
#[must_use]
pub fn lod_level_of(lod: &Lod, lod0: &MeshSource, mesh: &MeshSource) -> Option<usize> {
    (0..=lod.level_count()).find(|&l| lod.mesh(l, lod0) == Some(mesh))
}

/// FNV-1a, stable across runs and Rust versions (keys are stored in files).
struct Fnv(u64);

impl Hasher for Fnv {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
}

/// What a lightmap was baked for: the mesh (a primitive, a model node, or an editable
/// mesh's contents) and where it stood (to a millimetre / a thousandth). A draw whose key
/// differs from its lightmap's is stale.
#[must_use]
pub fn lightmap_key(mesh: &MeshSource, transform: &Mat4) -> u64 {
    let mut h = Fnv(0xcbf2_9ce4_8422_2325);
    match mesh {
        MeshSource::Primitive(p) => {
            0u8.hash(&mut h);
            format!("{p:?}").hash(&mut h);
        }
        MeshSource::Gltf { path, node } => {
            1u8.hash(&mut h);
            path.hash(&mut h);
            (*node as u64).hash(&mut h);
        }
        MeshSource::Editable(m) => {
            2u8.hash(&mut h);
            m.hash(&mut h);
        }
        MeshSource::Generated(m) => {
            3u8.hash(&mut h);
            m.hash(&mut h);
        }
    }
    place_hash(transform, &mut h);
    h.finish()
}

fn place_hash(transform: &Mat4, h: &mut Fnv) {
    for v in transform.to_cols_array() {
        let q = if v.is_finite() {
            (f64::from(v) * 1000.0).round() as i64
        } else {
            i64::MIN
        };
        q.hash(h);
    }
}

/// Whether two transforms put a lightmapped mesh at the same place ([`lightmap_key`]'s
/// precision).
#[must_use]
pub fn same_place(a: &Mat4, b: &Mat4) -> bool {
    let (mut x, mut y) = (Fnv(0), Fnv(0));
    place_hash(a, &mut x);
    place_hash(b, &mut y);
    x.finish() == y.finish()
}

/// One uploaded lightmapped mesh.
#[derive(Clone, Copy, Debug)]
pub(super) struct LoadedObject {
    draw: LightmapDraw,
    key: u64,
    source_index_count: u32,
}

/// What the scene renderer knows about the loaded lightmaps.
#[derive(Debug, Default)]
pub(super) struct LightmapState {
    /// The file loaded and its modification time.
    loaded: Option<(String, FileTimes)>,
    /// Uploaded meshes by [`object_id`].
    objects: HashMap<u64, LoadedObject>,
    /// Summary of the loaded file.
    info: Option<LightmapInfo>,
    /// Editable-mesh keys by version address and transform (see [`lightmap_key`]).
    keys: HashMap<(usize, [u32; 16]), u64>,
    /// When the file was last checked for changes.
    last_check: Option<Instant>,
}

/// Summary of the lightmaps a scene renderer loaded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LightmapInfo {
    /// The `.lightmap` file.
    pub path: String,
    /// Pages.
    pub pages: u32,
    /// Width and height of a page in texels.
    pub page_size: u32,
    /// Lightmapped meshes (draws) in the file.
    pub meshes: usize,
    /// Texels covered by charts.
    pub texels: u64,
    /// GPU memory of the uploaded texels and UVs.
    pub bytes: u64,
}

/// A lightmap bake running on a worker thread ([`SceneRenderer::start_lightmap_bake`]).
/// Dropping it cancels the bake.
#[derive(Debug)]
pub struct LightmapBake {
    control: Arc<BakeControl>,
    handle: Option<JoinHandle<Result<LightmapData, LightmapError>>>,
    meshes: usize,
}

impl LightmapBake {
    /// Texel rows traced and in all (the total is known once the atlas is packed; 0
    /// before).
    #[must_use]
    pub fn progress(&self) -> (u64, u64) {
        self.control.progress()
    }

    /// Lightmapped meshes (draws) being baked.
    #[must_use]
    pub fn mesh_count(&self) -> usize {
        self.meshes
    }

    /// Asks the bake to stop; [`Self::poll`] then reports it cancelled.
    pub fn cancel(&self) {
        self.control.cancel();
    }

    /// The result once the bake ended (`None` while it runs). Returns it once.
    pub fn poll(&mut self) -> Option<Result<LightmapData, String>> {
        if !self.handle.as_ref()?.is_finished() {
            return None;
        }
        let handle = self.handle.take()?;
        Some(match handle.join() {
            Ok(result) => result.map_err(|e| e.to_string()),
            Err(_) => Err("the lightmap bake stopped unexpectedly".into()),
        })
    }

    /// Waits for the result (tests and tools; hosts poll instead).
    pub fn wait(mut self) -> Result<LightmapData, String> {
        let Some(handle) = self.handle.take() else {
            return Err("the lightmap bake already returned its result".into());
        };
        match handle.join() {
            Ok(result) => result.map_err(|e| e.to_string()),
            Err(_) => Err("the lightmap bake stopped unexpectedly".into()),
        }
    }
}

impl Drop for LightmapBake {
    fn drop(&mut self) {
        self.control.cancel();
    }
}

/// The bake settings of a scene's lightmap settings.
#[must_use]
pub fn bake_settings(settings: &ember_core::lighting::LightmapSettings) -> LightmapBakeSettings {
    let s = settings.sanitized();
    LightmapBakeSettings {
        texels_per_meter: s.texels_per_meter,
        page_size: s.page_size,
        samples: s.samples,
        bounces: s.bounces,
        denoise: s.denoise,
    }
}

/// Whether `id`'s mesh renderer can be lightmapped: on, visible, active and rigid
/// (skinned meshes move, so they stay lit by volumes and the sky).
fn lightmappable(world: &World, id: EntityId, mr: &MeshRenderer) -> bool {
    mr.lightmap.enabled && mr.visible && world.is_active(id) && !world.has::<Skin>(id)
}

/// Linear mean colour of an RGBA8 image (`srgb`: decode first), sampled on a grid of at
/// most 64 × 64 pixels.
fn mean_color(image: &ember_renderer::image_data::Rgba8Image, srgb: bool) -> Vec3 {
    let (w, h) = (image.width as usize, image.height as usize);
    if w == 0 || h == 0 || image.pixels.len() < w * h * 4 {
        return Vec3::ONE;
    }
    let (sx, sy) = (w.div_ceil(64), h.div_ceil(64));
    let mut sum = Vec3::ZERO;
    let mut n = 0.0;
    for y in (0..h).step_by(sy) {
        for x in (0..w).step_by(sx) {
            let i = (y * w + x) * 4;
            let p = [
                image.pixels[i],
                image.pixels[i + 1],
                image.pixels[i + 2],
                image.pixels[i + 3],
            ];
            let c = if srgb {
                ember_renderer::srgb_to_linear(p).truncate()
            } else {
                Vec3::new(f32::from(p[0]), f32::from(p[1]), f32::from(p[2])) / 255.0
            };
            sum += c;
            n += 1.0;
        }
    }
    sum / n
}

/// Diffuse colour, glow, sidedness and cut-outs a bake gives a surface.
#[derive(Clone, Debug)]
struct Surface {
    albedo: Vec3,
    emissive: Vec3,
    double_sided: bool,
    mask: Option<Arc<AlphaMask>>,
}

impl Surface {
    fn new(
        base: Vec4,
        texture: Vec3,
        metallic: f32,
        emissive: Vec3,
        glow: Vec3,
        double_sided: bool,
    ) -> Self {
        let metallic = if metallic.is_finite() {
            metallic.clamp(0.0, 1.0)
        } else {
            0.0
        };
        Self {
            albedo: base.truncate() * texture * (1.0 - metallic),
            emissive: emissive * glow,
            double_sided,
            mask: None,
        }
    }
}

/// The bake's cut-out of a surface drawn with `mode`: alpha-tested ones keep the texels
/// the shader keeps (base colour texture `image` alpha × `factor`, read through
/// `transforms`), blended ones let light through like they cast no shadow.
fn alpha_mask(
    mode: ember_renderer::AlphaMode,
    image: Option<&ember_renderer::image_data::Rgba8Image>,
    factor: f32,
    transforms: &[ember_renderer::UvTransform],
) -> Option<Arc<AlphaMask>> {
    match mode {
        ember_renderer::AlphaMode::Opaque => None,
        ember_renderer::AlphaMode::Blend => Some(Arc::new(AlphaMask::clear())),
        ember_renderer::AlphaMode::Mask(cutoff) => {
            Some(Arc::new(AlphaMask::new(image, factor, cutoff, transforms)))
        }
    }
}

/// Textures a bake gather reads: mean colours, and the decoded images of alpha-tested
/// materials (each file read once per gather).
#[derive(Default)]
struct BakeTextures {
    means: HashMap<String, Vec3>,
    images: HashMap<String, Option<Arc<ember_renderer::image_data::Rgba8Image>>>,
}

impl BakeTextures {
    fn image(
        &mut self,
        assets: &dyn AssetSource,
        path: &str,
    ) -> Option<Arc<ember_renderer::image_data::Rgba8Image>> {
        self.images
            .entry(path.to_string())
            .or_insert_with(|| {
                assets
                    .read(path)
                    .ok()
                    .and_then(|bytes| ember_renderer::image_data::decode_rgba8(&bytes).ok())
                    .map(Arc::new)
            })
            .clone()
    }
}

/// The light textures (IES profiles, cookies) a bake gather loaded, by
/// [`LightTextureId`] (indices into `textures`, as the renderer's list).
#[derive(Default)]
struct BakeLightTextures {
    textures: Vec<LightTexture>,
    ids: HashMap<LightTextureKey, Option<LightTextureId>>,
}

impl BakeLightTextures {
    /// The id of `file` loaded as `kind` (`None` when it does not load; logged once).
    fn get(
        &mut self,
        assets: &dyn AssetSource,
        kind: LightTextureKind,
        file: Option<String>,
    ) -> Option<LightTextureId> {
        let key = (kind, file?);
        if let Some(id) = self.ids.get(&key) {
            return *id;
        }
        let id = match crate::light_textures::load(assets, &key) {
            Ok(t) => {
                self.textures.push(t);
                Some(LightTextureId(self.textures.len() as u32 - 1))
            }
            Err(e) => {
                log::warn!("lightmap bake: {e}");
                None
            }
        };
        self.ids.insert(key, id);
        id
    }
}

impl SceneRenderer {
    /// Mean linear colour of a project texture (white when it does not load), cached for
    /// one gather in `cache`.
    fn texture_mean(
        assets: &dyn AssetSource,
        cache: &mut BakeTextures,
        path: Option<&str>,
    ) -> Vec3 {
        let Some(path) = path.filter(|p| !p.is_empty()) else {
            return Vec3::ONE;
        };
        if let Some(c) = cache.means.get(path) {
            return *c;
        }
        let image = if cache.images.contains_key(path) {
            cache.image(assets, path)
        } else {
            assets
                .read(path)
                .ok()
                .and_then(|bytes| ember_renderer::image_data::decode_rgba8(&bytes).ok())
                .map(Arc::new)
        };
        let c = image.map_or(Vec3::ONE, |image| mean_color(&image, true));
        cache.means.insert(path.to_string(), c);
        c
    }

    fn material_surface(
        assets: &dyn AssetSource,
        cache: &mut BakeTextures,
        m: &Material,
    ) -> Surface {
        let base = Self::texture_mean(assets, cache, m.base_color_texture.as_deref());
        let glow = if m.emissive_texture.is_some() {
            Self::texture_mean(assets, cache, m.emissive_texture.as_deref())
        } else {
            Vec3::ONE
        };
        let strength = if m.emissive_strength.is_finite() {
            m.emissive_strength.max(0.0)
        } else {
            0.0
        };
        let mode = super::alpha_mode(m.alpha_mode);
        let image = match mode {
            ember_renderer::AlphaMode::Mask(_) => m
                .base_color_texture
                .as_deref()
                .filter(|p| !p.is_empty())
                .and_then(|p| cache.image(assets, p)),
            _ => None,
        };
        let transforms = [
            super::uv_transform(&m.texture_transforms.base_color),
            super::uv_transform(&m.uv_transform),
        ];
        Surface {
            mask: alpha_mask(mode, image.as_deref(), m.base_color.w, &transforms),
            ..Surface::new(
                m.base_color,
                base,
                m.metallic,
                m.emissive * strength,
                glow,
                m.double_sided,
            )
        }
    }

    /// The bake meshes of a lightmapped entity drawing `mesh` (its own, or level `lod`'s),
    /// in the order its draws are made (see `push_mesh`).
    #[allow(clippy::too_many_arguments)]
    fn bake_meshes_of(
        &mut self,
        ctx: &GpuContext,
        assets: &dyn AssetSource,
        id: EntityId,
        mr: &MeshRenderer,
        mesh: &MeshSource,
        lod: Option<BakeLod>,
        transform: Mat4,
        textures: &mut BakeTextures,
        models: &mut HashMap<String, Option<ember_renderer::gltf_import::GltfScene>>,
        out: &mut Vec<BakeMesh>,
    ) {
        let key = lightmap_key(mesh, &transform);
        let scale = mr.lightmap.sanitized_scale();
        let own = |s: &mut Self, textures: &mut BakeTextures| {
            let m = s.asset_material(assets, mr).unwrap_or_else(|| {
                let mut m = mr.material.clone();
                mr.material_overrides.apply(&mut m);
                m
            });
            Self::material_surface(assets, textures, &m)
        };
        let level = lod.map(|l| l.level as usize);
        let mut push = |draw: usize, mesh: MeshData, surface: Surface| {
            if let Some(slot) = lightmap_slot(level, draw) {
                out.push(BakeMesh {
                    id: object_id(id, slot),
                    key,
                    mesh,
                    transform,
                    albedo: surface.albedo,
                    emissive: surface.emissive,
                    double_sided: surface.double_sided,
                    lightmapped: true,
                    scale,
                    lod,
                    alpha_mask: surface.mask,
                });
            }
        };
        match mesh {
            MeshSource::Primitive(p) => {
                let surface = own(self, textures);
                push(0, primitive_mesh(*p), surface);
            }
            MeshSource::Generated(m) => {
                let surface = own(self, textures);
                push(0, super::generated_mesh_data(m), surface);
            }
            MeshSource::Editable(m) => {
                let main = own(self, textures);
                for (draw, (slot, data)) in super::editable_mesh_parts(m).into_iter().enumerate() {
                    let surface = mr
                        .material_slots
                        .get(slot as usize)
                        .and_then(|p| p.as_deref())
                        .filter(|p| !p.is_empty())
                        .map(str::to_string)
                        .and_then(|p| self.slot_material(assets, mr, &p))
                        .map_or_else(
                            || main.clone(),
                            |m| Self::material_surface(assets, textures, &m),
                        );
                    push(draw, data, surface);
                }
            }
            MeshSource::Gltf { path, node } => {
                let Some(model) = self.model(ctx, assets, path) else {
                    return;
                };
                let scene = models.entry(path.clone()).or_insert_with(|| {
                    crate::asset_import::parse_model(
                        assets,
                        path,
                        crate::asset_import::ModelDetail::Full,
                    )
                    .ok()
                    .map(|p| p.scene)
                });
                let Some(scene) = scene.as_ref() else {
                    return;
                };
                let Some(primitives) = scene
                    .nodes
                    .get(*node)
                    .and_then(|n| n.mesh)
                    .and_then(|m| scene.meshes.get(m))
                else {
                    return;
                };
                let override_material = self.asset_material(assets, mr).or_else(|| {
                    mr.material.override_asset.then(|| {
                        let mut m = mr.material.clone();
                        mr.material_overrides.apply(&mut m);
                        m
                    })
                });
                for (draw, primitive) in primitives.iter().enumerate() {
                    if primitive.mesh.is_deformable() {
                        continue;
                    }
                    let slot = slot_asset(&model, mr, path, *node, draw)
                        .and_then(|p| self.slot_material(assets, mr, p));
                    let surface = match slot.or_else(|| override_material.clone()) {
                        Some(m) => Self::material_surface(assets, textures, &m),
                        None => {
                            let g = primitive
                                .material
                                .and_then(|i| scene.materials.get(i))
                                .cloned()
                                .unwrap_or_default();
                            let mean = |i: Option<usize>| {
                                i.and_then(|i| scene.textures.get(i))
                                    .map_or(Vec3::ONE, |t| mean_color(&t.image, t.srgb))
                            };
                            let tint = mr.material.base_color;
                            // A non-opaque entity mode overrides the asset's (as drawn).
                            let mode = if mr.material.alpha_mode == ember_core::AlphaMode::Opaque {
                                g.alpha_mode
                            } else {
                                super::alpha_mode(mr.material.alpha_mode)
                            };
                            let image = g
                                .base_color_texture
                                .and_then(|i| scene.textures.get(i))
                                .map(|t| &t.image);
                            Surface {
                                mask: alpha_mask(
                                    mode,
                                    image,
                                    g.base_color.w * tint.w,
                                    &g.uv_transforms[..1],
                                ),
                                ..Surface::new(
                                    g.base_color * tint,
                                    mean(g.base_color_texture),
                                    g.metallic,
                                    g.emissive * g.emissive_strength.max(0.0),
                                    if g.emissive_texture.is_some() {
                                        mean(g.emissive_texture)
                                    } else {
                                        Vec3::ONE
                                    },
                                    g.double_sided,
                                )
                            }
                        }
                    };
                    let mut mesh = primitive.mesh.clone();
                    mesh.skin = None;
                    mesh.morph_targets.clear();
                    push(draw, mesh, surface);
                }
            }
        }
    }

    /// Everything a lightmap bake of `world` reads (see the module docs). Reads the sky
    /// back from the GPU (the environment of `settings` is applied first).
    ///
    /// # Errors
    /// No mesh is lightmapped, or the sky cannot be read back.
    pub fn lightmap_bake_input(
        &mut self,
        ctx: &GpuContext,
        world: &World,
        settings: &SceneSettings,
        assets: &dyn AssetSource,
    ) -> Result<LightmapBakeInput, String> {
        let contents = SceneContents::gather(world);
        let mut meshes = Vec::new();
        let mut textures = BakeTextures::default();
        let mut models = HashMap::new();
        for (id, mr, transform) in &contents.meshes {
            if !lightmappable(world, *id, mr) || !transform.is_finite() {
                continue;
            }
            // Each level of detail is baked (see `ember_renderer::lightmap::sources`);
            // levels that repeat a mesh share the finest one's lightmap.
            let levels: Vec<(MeshSource, Option<BakeLod>)> = match world.get::<Lod>(*id) {
                Some(lod) => (0..=lod.level_count().min(MAX_LIGHTMAPPED_LEVELS - 1))
                    .filter_map(|level| {
                        let mesh = lod.mesh(level, &mr.mesh)?;
                        (lod_level_of(&lod, &mr.mesh, mesh) == Some(level)).then(|| {
                            (
                                mesh.clone(),
                                Some(BakeLod {
                                    group: id.0,
                                    level: level as u32,
                                }),
                            )
                        })
                    })
                    .collect(),
                None => vec![(mr.mesh.clone(), None)],
            };
            for (mesh, lod) in &levels {
                self.bake_meshes_of(
                    ctx,
                    assets,
                    *id,
                    mr,
                    mesh,
                    *lod,
                    *transform,
                    &mut textures,
                    &mut models,
                    &mut meshes,
                );
            }
        }
        if meshes.is_empty() {
            return Err(
                "no mesh is lightmapped: turn on Lightmapped in the Mesh Renderer of the static meshes"
                    .into(),
            );
        }
        // Lights as the forward shader receives them, with their profiles and cookies.
        let mut light_textures = BakeLightTextures::default();
        let profile_file = |id: EntityId| world.get::<LightProfile>(id).and_then(|p| p.file());
        let cookie_of = |id: EntityId| {
            world
                .get::<LightCookie>(id)
                .and_then(|c| Some((c.file()?, c.size_clamped())))
        };
        let primary = primary_sun(contents.suns.iter().map(|(_, l)| l));
        let mut sun = None;
        let mut directional = Vec::new();
        for (i, (id, l)) in contents.suns.iter().enumerate() {
            let g = world.global_transform(*id).to_transform();
            let cookie = if i == primary {
                cookie_of(*id).and_then(|(file, size)| {
                    let texture =
                        light_textures.get(assets, LightTextureKind::Cookie, Some(file))?;
                    Some(ember_renderer::SunCookie {
                        texture,
                        size,
                        origin: g.translation,
                        rotation: g.rotation,
                    })
                })
            } else {
                None
            };
            let mut desc = ember_renderer::DirectionalLightDesc {
                direction: g.rotation * Vec3::NEG_Z,
                color: light_color(l.color, l.use_temperature, l.temperature),
                intensity: l.intensity,
                cast_shadows: false,
                cookie,
            };
            if i == primary {
                if let Some(sky) = settings
                    .environment
                    .physical_sky
                    .filter(|_| settings.environment.hdri.is_none())
                {
                    let (direction, color, intensity) =
                        sky.sun_light(desc.direction, desc.color, desc.intensity);
                    desc.direction = direction;
                    desc.color = color;
                    desc.intensity = intensity;
                }
                sun = Some(desc);
            } else {
                directional.push(desc);
            }
        }
        let mut points: Vec<PointLightDesc> = Vec::new();
        for (id, l) in &contents.point_lights {
            let g = world.global_transform(*id).to_transform();
            points.push(PointLightDesc {
                position: g.translation,
                color: light_color(l.color, l.use_temperature, l.temperature),
                intensity: l.intensity,
                range: l.range,
                cast_shadows: false,
                rotation: g.rotation,
                profile: light_textures.get(assets, LightTextureKind::Profile, profile_file(*id)),
            });
        }
        let mut spots: Vec<SpotLightDesc> = Vec::new();
        for (id, l) in &contents.spot_lights {
            let g = world.global_transform(*id).to_transform();
            spots.push(SpotLightDesc {
                position: g.translation,
                direction: g.rotation * Vec3::NEG_Z,
                color: light_color(l.color, l.use_temperature, l.temperature),
                intensity: l.intensity,
                range: l.range,
                inner_angle: l.inner_angle.to_radians(),
                outer_angle: l.outer_angle.to_radians(),
                cast_shadows: false,
                rotation: g.rotation,
                profile: light_textures.get(assets, LightTextureKind::Profile, profile_file(*id)),
                cookie: light_textures.get(
                    assets,
                    LightTextureKind::Cookie,
                    cookie_of(*id).map(|(f, _)| f),
                ),
            });
        }
        let areas: Vec<AreaLightDesc> = crate::render_lighting::gather_area_lights(world)
            .into_iter()
            .filter_map(|(id, l)| {
                crate::render_lighting::area_light_desc(&l, world.global_transform(id).matrix())
            })
            .collect();
        let render_settings = render_settings(&settings.environment);
        let camera = CameraDesc::look_at(Vec3::Z, Vec3::ZERO, 1.0, 0.1, 10.0);
        let frame = FrameDesc {
            sun,
            directional_lights: &directional,
            point_lights: &points,
            spot_lights: &spots,
            area_lights: &areas,
            ..FrameDesc::new(camera, &render_settings)
        };
        let lights = BakeLight::from_frame_with_textures(&frame, &light_textures.textures);
        // The sky the forward shader would light with.
        let sky_sun = super::sky_sun(world, &contents.suns);
        self.sync_environment(ctx, assets, &settings.environment, sky_sun);
        let sky = self
            .renderer
            .lightmap_sky(ctx, &render_settings)
            .map_err(|e| format!("reading the sky back failed: {e}"))?;
        Ok(LightmapBakeInput {
            meshes,
            lights,
            sky,
            settings: bake_settings(&settings.environment.lightmaps),
        })
    }

    /// Starts baking `world`'s lightmaps on a worker thread (see the module docs).
    ///
    /// # Errors
    /// See [`Self::lightmap_bake_input`]; also when the thread cannot start.
    pub fn start_lightmap_bake(
        &mut self,
        ctx: &GpuContext,
        world: &World,
        settings: &SceneSettings,
        assets: &dyn AssetSource,
    ) -> Result<LightmapBake, String> {
        let input = self.lightmap_bake_input(ctx, world, settings, assets)?;
        let meshes = input.meshes.len();
        let control = Arc::new(BakeControl::default());
        let worker = Arc::clone(&control);
        let handle = std::thread::Builder::new()
            .name("lightmap bake".into())
            .spawn(move || bake_lightmaps(&input, &worker))
            .map_err(|e| format!("could not start the lightmap bake: {e}"))?;
        Ok(LightmapBake {
            control,
            handle: Some(handle),
            meshes,
        })
    }

    /// The lightmaps loaded for the scene drawn last (`None`: none).
    #[must_use]
    pub fn lightmap_info(&self) -> Option<&LightmapInfo> {
        self.lightmap.info.as_ref()
    }

    /// Loads (or drops) the scene's lightmaps when its setting or the file changed. Problems
    /// go to the renderer's errors.
    pub(super) fn sync_lightmaps(
        &mut self,
        ctx: &GpuContext,
        assets: &dyn AssetSource,
        settings: &ember_core::scene::EnvironmentSettings,
    ) {
        let wanted = settings
            .lightmaps
            .data
            .as_deref()
            .filter(|p| !p.is_empty())
            .and_then(|p| ember_core::assets::normalize_path(p).ok());
        let now = Instant::now();
        let poll = self
            .lightmap
            .last_check
            .is_none_or(|t| now.duration_since(t) >= ASSET_POLL_INTERVAL);
        let same_path = self.lightmap.loaded.as_ref().map(|(p, _)| p) == wanted.as_ref();
        let changed = !same_path
            || (poll
                && self
                    .lightmap
                    .loaded
                    .as_ref()
                    .is_some_and(|(_, times)| files_changed(assets, times)));
        if poll {
            self.lightmap.last_check = Some(now);
        }
        if !changed {
            return;
        }
        let had = !self.lightmap.objects.is_empty();
        self.lightmap.objects.clear();
        self.lightmap.info = None;
        self.lightmap.loaded = None;
        let Some(path) = wanted else {
            if had {
                let _ = self.renderer.set_lightmaps(ctx, None);
                self.draw_epoch += 1;
            }
            return;
        };
        let times = file_times(assets, [path.clone()]);
        self.lightmap.loaded = Some((path.clone(), times));
        let data = assets
            .read(&path)
            .map_err(|e| e.to_string())
            .and_then(|bytes| LightmapData::from_bytes(&bytes).map_err(|e| e.to_string()));
        let uploaded = data.and_then(|data| {
            let draws = self
                .renderer
                .set_lightmaps(ctx, Some(&data))
                .map_err(|e| e.to_string())?;
            Ok((data, draws))
        });
        self.draw_epoch += 1;
        match uploaded {
            Ok((data, draws)) => {
                for (m, draw) in data.meshes.iter().zip(draws) {
                    self.lightmap.objects.insert(
                        m.id,
                        LoadedObject {
                            draw,
                            key: m.key,
                            source_index_count: m.source_index_count,
                        },
                    );
                }
                self.lightmap.info = Some(LightmapInfo {
                    path,
                    pages: data.pages.len() as u32,
                    page_size: data.page_size,
                    meshes: data.meshes.len(),
                    texels: data.meshes.iter().map(|m| u64::from(m.texels)).sum(),
                    bytes: self.renderer.lightmap_bytes(),
                });
            }
            Err(e) => {
                let _ = self.renderer.set_lightmaps(ctx, None);
                self.errors.push(format!("{path}: {e}"));
            }
        }
    }

    /// The key of a lightmapped mesh renderer's mesh at `transform` (editable meshes'
    /// keys are cached by version and place: hashing one walks the whole mesh).
    fn cached_lightmap_key(&mut self, mesh: &MeshSource, transform: &Mat4) -> u64 {
        let MeshSource::Editable(m) = mesh else {
            return lightmap_key(mesh, transform);
        };
        let place = transform.to_cols_array().map(f32::to_bits);
        let k = (Arc::as_ptr(m) as usize, place);
        if let Some(key) = self.lightmap.keys.get(&k) {
            return *key;
        }
        if self.lightmap.keys.len() > 4096 {
            self.lightmap.keys.clear();
        }
        let key = lightmap_key(mesh, transform);
        self.lightmap.keys.insert(k, key);
        key
    }

    /// Points the draws `first..` just made for `mr`'s mesh `mesh` at their lightmaps,
    /// where they have one that is not stale (see the module docs).
    pub(super) fn apply_lightmaps(
        &mut self,
        id: EntityId,
        lightmap: MeshLightmap,
        mesh: &MeshSource,
        transform: &Mat4,
        first: usize,
        level: Option<usize>,
    ) {
        if !lightmap.enabled || !self.baked_gi || self.lightmap.objects.is_empty() {
            return;
        }
        let key = self.cached_lightmap_key(mesh, transform);
        for draw in first..self.draws.len() {
            let Some(object) = lightmap_slot(level, draw - first)
                .and_then(|slot| self.lightmap.objects.get(&object_id(id, slot)))
            else {
                continue;
            };
            let item = &mut self.draws[draw];
            if object.key != key
                || item.deform.is_some()
                || self.renderer.mesh_index_count(item.mesh) != Some(object.source_index_count)
            {
                continue;
            }
            item.mesh = object.draw.mesh;
            item.lightmap = Some(object.draw.lightmap);
        }
    }

    /// Lightmapped entities of `world` whose lightmap is missing or stale (moved, mesh
    /// changed) in the loaded lightmaps, ascending.
    #[must_use]
    pub fn stale_lightmapped(&mut self, world: &World) -> Vec<EntityId> {
        let mut stale = Vec::new();
        for (id, mesh, transform) in lightmapped_meshes(world) {
            let key = self.cached_lightmap_key(&mesh, &transform);
            match self.lightmap.objects.get(&object_id(id, 0)) {
                Some(o) if o.key == key => {}
                _ => stale.push(id),
            }
        }
        stale
    }
}

/// `(entity, mesh, world matrix)` of every mesh of `world` a bake lightmaps, ascending.
fn lightmapped_meshes(world: &World) -> Vec<(EntityId, MeshSource, Mat4)> {
    let mut out: Vec<_> = SceneContents::gather(world)
        .meshes
        .into_iter()
        .filter(|(id, mr, _)| lightmappable(world, *id, mr))
        .map(|(id, mr, m)| (id, mr.mesh, m))
        .collect();
    out.sort_by_key(|(id, ..)| *id);
    out
}

/// Entities of `world` a lightmap bake covers (on, visible, active, rigid), ascending.
#[must_use]
pub fn lightmapped_entities(world: &World) -> Vec<EntityId> {
    lightmapped_meshes(world)
        .into_iter()
        .map(|(id, ..)| id)
        .collect()
}

/// Lightmapped entities of `world` whose lightmap in `data` is missing or stale, ascending:
/// what [`SceneRenderer::stale_lightmapped`] reports, without a renderer (the editor's
/// status of a lightmap file).
#[must_use]
pub fn stale_lightmapped_in(world: &World, data: &LightmapData) -> Vec<EntityId> {
    let baked: HashMap<u64, u64> = data.meshes.iter().map(|m| (m.id, m.key)).collect();
    lightmapped_meshes(world)
        .into_iter()
        .filter(|(id, mesh, transform)| {
            baked.get(&object_id(*id, 0)) != Some(&lightmap_key(mesh, transform))
        })
        .map(|(id, ..)| id)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_core::glam::Vec2;
    use ember_core::{LodLevel, Primitive};

    #[test]
    fn levels_of_detail_get_their_own_lightmap_slots() {
        // Without levels: 16 bits of draw.
        assert_eq!(lightmap_slot(None, 0), Some(0));
        assert_eq!(lightmap_slot(None, 5000), Some(5000));
        assert_eq!(lightmap_slot(None, MAX_LIGHTMAPPED_DRAWS), None);
        // With levels: level 0 keeps the plain ids, others go above 4096 per level.
        assert_eq!(lightmap_slot(Some(0), 3), Some(3));
        assert_eq!(lightmap_slot(Some(1), 3), Some(4096 + 3));
        assert_eq!(lightmap_slot(Some(15), 0), Some(15 << 12));
        assert_eq!(lightmap_slot(Some(16), 0), None);
        assert_eq!(lightmap_slot(Some(0), MAX_LIGHTMAPPED_LOD_DRAWS), None);
        assert_eq!(lightmap_slot(Some(usize::MAX), 0), None);
        let ids: std::collections::BTreeSet<u64> = (0..16)
            .flat_map(|l| {
                [0, 1, 4095].map(|d| object_id(EntityId(7), lightmap_slot(Some(l), d).unwrap()))
            })
            .collect();
        assert_eq!(ids.len(), 48, "no two levels share an id");
    }

    #[test]
    fn a_mesh_maps_to_the_finest_level_drawing_it() {
        let cube = MeshSource::Primitive(Primitive::Cube);
        let sphere = MeshSource::Primitive(Primitive::Sphere);
        let lod = Lod {
            levels: vec![
                LodLevel {
                    mesh: sphere.clone(),
                    ..LodLevel::default()
                },
                LodLevel {
                    mesh: sphere.clone(),
                    ..LodLevel::default()
                },
            ],
            ..Lod::default()
        };
        assert_eq!(lod_level_of(&lod, &cube, &cube), Some(0));
        assert_eq!(lod_level_of(&lod, &cube, &sphere), Some(1));
        assert_eq!(
            lod_level_of(&lod, &cube, &MeshSource::Primitive(Primitive::Capsule)),
            None
        );
    }

    #[test]
    fn skinned_meshes_stay_dynamic_and_lod_meshes_are_lightmapped() {
        let mut world = World::new();
        let mr = MeshRenderer {
            lightmap: MeshLightmap {
                enabled: true,
                scale: 1.0,
            },
            ..MeshRenderer::primitive(Primitive::Cube, Material::default())
        };
        let lod = world.spawn_named("Lod");
        world.insert(lod, mr.clone()).unwrap();
        world.insert(lod, Lod::default()).unwrap();
        let skinned = world.spawn_named("Skinned");
        world.insert(skinned, mr.clone()).unwrap();
        world.insert(skinned, Skin::default()).unwrap();
        assert!(lightmappable(&world, lod, &mr));
        assert!(!lightmappable(&world, skinned, &mr));
    }

    #[test]
    fn alpha_modes_become_bake_cut_outs() {
        use ember_renderer::AlphaMode;
        assert!(alpha_mask(AlphaMode::Opaque, None, 1.0, &[]).is_none());
        let blend = alpha_mask(AlphaMode::Blend, None, 1.0, &[]).unwrap();
        assert!(!blend.covered(Vec2::ZERO));
        let image = ember_renderer::image_data::Rgba8Image {
            width: 2,
            height: 1,
            pixels: vec![255, 255, 255, 0, 255, 255, 255, 255],
        };
        let mask = alpha_mask(AlphaMode::Mask(0.5), Some(&image), 1.0, &[]).unwrap();
        assert!(!mask.covered(Vec2::new(0.25, 0.5)));
        assert!(mask.covered(Vec2::new(0.75, 0.5)));
    }
}
