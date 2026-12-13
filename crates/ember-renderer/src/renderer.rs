//! The [`Renderer`]: resource management and the per-frame render graph.
//!
//! Deformed (skinned or morphed) draws copy their joint palette and morph weights into two
//! per-frame storage buffers; their culling bounds are derived from per-joint bounds of the
//! mesh transformed by the palette and grown by the weighted morph displacements, so animated
//! meshes are never culled while visible.
//!
//! This file owns the GPU resources (meshes, textures, environment, color LUT, targets and
//! bind groups); the per-frame CPU preparation and pass encoding live in [`passes`].

mod custom;
mod decals;
pub(crate) use decals::DECAL_BINDING;
pub use decals::MAX_DECALS;
pub(crate) use outline_flood::SEED_FORMAT as OUTLINE_SEED_FORMAT;
mod gi;
mod gi_relight;
mod gi_surface;
pub(crate) use gi_surface::SURFACE_ATLAS_FORMAT;
mod instances;
mod lightmaps;
pub use lightmaps::LightmapDraw;
mod meter;
pub(crate) use lightmaps::{LIGHTMAP_BINDING, LightmapResources};
pub use meter::{ExposureMeter, METER_BINS, METER_MAX_EV, METER_MIN_EV};
mod outline_flood;
pub use instances::MAX_FRAME_MESH_INSTANCES;
mod gpu_particles;
mod particles;
mod passes;
mod probes;
pub use probes::{ProbeRefreshRequest, ProbeRefreshStep};
mod scale;
pub use scale::{MAX_RENDER_SCALE, MIN_RENDER_SCALE, clamp_render_scale, scaled_size};
mod screen_fx;
mod settle;
mod ssgi;
pub(crate) use ssgi::SsgiTargets;
mod stats;
mod trails;
mod wire;

pub use stats::{
    CpuTiming, DrawTiming, FrameStats, GPU_DETAILS, GPU_PASS_GROUPS, GpuTiming, MAX_TIMED_DRAWS,
    PassTiming, ShadowRenderCounts, ShadowTileStats,
};

/// Device features the renderer uses for GPU pass timing when the adapter has them.
pub(crate) const TIMING_FEATURES: wgpu::Features = stats::GpuTimer::FEATURES;

use std::collections::HashMap;
use std::hash::BuildHasherDefault;
use std::sync::mpsc;

use glam::{Mat3, Mat4, Quat, Vec3, Vec4};
use wgpu::util::DeviceExt;

use crate::context::GpuContext;
use crate::error::RenderError;
use crate::frame::{
    FrameDesc, JointMatrix, MaterialKey, MaterialParams, MeshHandle, TextureHandle,
};
use crate::gltf_import::{GltfAnimation, GltfMaterial, GltfSkin, parse_gltf};
use crate::gpu_util::{self, GpuTexture, MipGenerator};
use crate::ibl::{Environment, EnvironmentOptions, FilteredEnvironment, IblGenerator};
use crate::image_data::{ProceduralSky, Rgba8Image, RgbaF32Image, decode_hdr, decode_rgba8};
use crate::lut::ColorLut;
use crate::mesh::{Aabb, MeshData, SkinVertex, SlimVertex, Vertex};
use crate::mesh_pool::{MeshPool, PoolSlot};
use crate::pipelines::{Pipelines, Samplers};
use crate::pool::Pool;
use crate::shadow::MAX_CASCADES;
use crate::shadow_cache::FastHasher;
use crate::targets::{
    Readback, ShadowAtlas, ShadowMap, TargetBuffers, Targets, bind_group, bind_group_with,
};
use crate::texture_options::TextureOptions;

use crate::uniforms::{
    Batch, BloomUniform, DofUniform, ExposureUniform, FogUniform, GpuDraw, LightsUniform,
    LineVertex, MAX_SHADOW_TILES, ProbesUniform, SkyUniform, SortItem, SsaoUniform, TonemapUniform,
    UvTransformUniform, ViewUniform, sort_items, sort_key,
};

/// Number of view uniform slots: main camera, one per shadow cascade and one per local
/// shadow atlas tile.
const VIEW_SLOTS: u64 = 1 + MAX_CASCADES as u64 + MAX_SHADOW_TILES as u64;
/// First view slot of the local shadow atlas tiles.
const TILE_VIEW_SLOT: u64 = 1 + MAX_CASCADES as u64;
/// Resolution of the procedural sky panorama.
pub const PROCEDURAL_SKY_SIZE: (u32, u32) = (256, 128);
/// Largest joint palette accepted for one draw.
const MAX_DRAW_JOINTS: u32 = 1 << 16;
/// Morph weights are clamped to `[-MAX_MORPH_WEIGHT, MAX_MORPH_WEIGHT]`.
const MAX_MORPH_WEIGHT: f32 = 16.0;
/// Cached material bind groups before the cache is cleared.
const MAX_MATERIAL_GROUPS: usize = 4096;

/// A node of an imported glTF model.
#[derive(Clone, Debug, PartialEq)]
pub struct ImportedNode {
    /// Node name (`node{index}` when unnamed).
    pub name: String,
    /// Parent node index into [`ImportedModel::nodes`].
    pub parent: Option<usize>,
    /// Local translation relative to the parent.
    pub translation: Vec3,
    /// Local rotation relative to the parent.
    pub rotation: Quat,
    /// Local scale relative to the parent.
    pub scale: Vec3,
    /// Meshes drawn at this node with their materials (one entry per glTF primitive).
    pub primitives: Vec<(MeshHandle, MaterialParams)>,
    /// The glTF material index of each entry of [`Self::primitives`] (`None`: the glTF
    /// default material), so callers can tell which primitives of different nodes share a
    /// material (e.g. the levels of a LOD group).
    pub primitive_materials: Vec<Option<usize>>,
    /// Index into [`ImportedModel::skins`] when the node's mesh is skinned (with a valid
    /// skin).
    pub skin: Option<usize>,
    /// Default morph-target weights of the node's mesh (empty without morph targets).
    pub weights: Vec<f32>,
    /// Whether the node is shown ([`crate::gltf_import::GltfNode::visible`]: false when it or an
    /// ancestor is hidden with `KHR_node_visibility`).
    pub visible: bool,
}

impl ImportedNode {
    /// Local transform matrix.
    #[must_use]
    pub fn local_transform(&self) -> Mat4 {
        Mat4::from_scale_rotation_translation(self.scale, self.rotation, self.translation)
    }
}

/// Result of [`Renderer::import_gltf`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImportedModel {
    /// All nodes in document order; parents are referenced by index.
    pub nodes: Vec<ImportedNode>,
    /// Every mesh created by the import (for [`Renderer::destroy_mesh`]).
    pub meshes: Vec<MeshHandle>,
    /// Every texture created by the import (for [`Renderer::destroy_texture`]).
    pub textures: Vec<TextureHandle>,
    /// Skins (joint node indices and inverse bind matrices).
    pub skins: Vec<GltfSkin>,
    /// Animations, as raw keyframes (the renderer does not play them).
    pub animations: Vec<GltfAnimation>,
    /// Problems that did not fail the import (e.g. ignored skins), for user-facing logs.
    pub warnings: Vec<String>,
    /// The glTF materials' names in document order (indexed by
    /// [`ImportedNode::primitive_materials`]; empty when unnamed), so callers can address
    /// materials by name.
    pub material_names: Vec<String>,
}

impl ImportedModel {
    /// Model-space transform of every node (parent transforms applied).
    ///
    /// Iterative, so arbitrarily deep hierarchies are fine. Nodes whose parent index is out of
    /// range are treated as roots; nodes on a parent cycle (only constructible by editing the
    /// public fields) use their local transform.
    #[must_use]
    pub fn world_transforms(&self) -> Vec<Mat4> {
        const UNVISITED: u8 = 0;
        const IN_PROGRESS: u8 = 1;
        const DONE: u8 = 2;
        let n = self.nodes.len();
        let mut out = vec![Mat4::IDENTITY; n];
        let mut state = vec![UNVISITED; n];
        let mut path: Vec<usize> = Vec::new();
        let parent_of = |i: usize| self.nodes[i].parent.filter(|&p| p < n && p != i);
        for start in 0..n {
            if state[start] == DONE {
                continue;
            }
            // Walk up until a resolved node, a root or a cycle.
            let mut base = Mat4::IDENTITY;
            let mut current = Some(start);
            while let Some(node) = current {
                match state[node] {
                    DONE => {
                        base = out[node];
                        break;
                    }
                    IN_PROGRESS => {
                        // Cycle: its members fall back to their local transforms.
                        let cycle_start = path
                            .iter()
                            .position(|&p| p == node)
                            .expect("in-progress nodes are on the path");
                        for &member in &path[cycle_start..] {
                            out[member] = self.nodes[member].local_transform();
                            state[member] = DONE;
                        }
                        path.truncate(cycle_start);
                        base = out[node];
                        break;
                    }
                    _ => {
                        state[node] = IN_PROGRESS;
                        path.push(node);
                        current = parent_of(node);
                    }
                }
            }
            // Resolve top-down.
            while let Some(node) = path.pop() {
                base *= self.nodes[node].local_transform();
                out[node] = base;
                state[node] = DONE;
            }
        }
        out
    }

    /// Indices of nodes without a parent.
    #[must_use]
    pub fn roots(&self) -> Vec<usize> {
        (0..self.nodes.len())
            .filter(|&i| self.nodes[i].parent.is_none())
            .collect()
    }
}

#[derive(Debug)]
struct GpuMesh {
    /// Vertices and indices (`None` for empty meshes).
    geometry: Option<Geometry>,
    index_count: u32,
    aabb: Option<Aabb>,
    /// The mesh encloses a volume ([`MeshData::is_closed`]): only closed meshes get
    /// outline hulls.
    closed: bool,
    /// Deformation resources (`None` for rigid meshes).
    deform: Option<GpuDeform>,
    /// Unique triangle edges as a line list, built the first time the wireframe debug view
    /// draws the mesh (`Some((buffer, index count))`).
    wire: Option<(wgpu::Buffer, u32)>,
    /// Building the edge list was attempted (it is never retried, even if it failed).
    wire_tried: bool,
    /// The index buffer sorted by the direction its faces face (rigid meshes mostly made
    /// of axis-aligned faces; see [`crate::facing`]).
    facing: Option<crate::facing::FacingGroups>,
}

/// Where a mesh's vertices and indices are.
#[derive(Debug)]
enum Geometry {
    /// Buffers of its own: deformed meshes (their skin stream and morph deltas are indexed
    /// from vertex 0) and meshes the pool could not place.
    Own {
        vertex: wgpu::Buffer,
        index: wgpu::Buffer,
        /// The [`crate::mesh::SlimVertex`] stream of a rigid mesh (none for deformed ones).
        slim: Option<wgpu::Buffer>,
    },
    /// Ranges of a shared page ([`crate::mesh_pool`]).
    Pooled(PoolSlot),
}

/// GPU resources and culling data of a skinned and/or morphed mesh.
#[derive(Debug)]
struct GpuDeform {
    /// Joint indices and weights (all zero for meshes that are only morphed).
    skin_stream: wgpu::Buffer,
    /// Group 3: the morph-target deltas (a dummy buffer without morph targets).
    group: wgpu::BindGroup,
    /// Whether the mesh has real skin attributes.
    skinned: bool,
    morph_targets: u32,
    /// Bind-pose bounds of the vertices influenced by each joint.
    joint_bounds: Vec<(u16, Aabb)>,
    /// Bounds of vertices without joint weights.
    unbound: Option<Aabb>,
    /// Largest absolute displacement of each morph target.
    morph_extents: Vec<Vec3>,
}

impl GpuDeform {
    /// Culling data of one deformed draw (see [`DeformCull`]): `palette` is the draw's
    /// joint matrices (empty for a mesh that is only morphed), `weights` its morph weights.
    fn cull(
        &self,
        base: Aabb,
        palette: &[JointMatrix],
        weights: impl Iterator<Item = f32>,
    ) -> DeformCull {
        let data = DeformBounds {
            joint_bounds: &self.joint_bounds,
            unbound: self.unbound,
        };
        let bounds = deformed_bounds(
            &data,
            base,
            palette,
            morph_growth(&self.morph_extents, weights),
        );
        // Determinant signs of the joints the mesh uses: (any positive, any negative).
        let mut signs = (palette.is_empty(), false);
        if let Some(last) = palette.len().checked_sub(1) {
            for (joint, _) in &self.joint_bounds {
                if joint_determinant(&palette[usize::from(*joint).min(last)]) < 0.0 {
                    signs.1 = true;
                } else {
                    signs.0 = true;
                }
            }
            if self.unbound.is_some() {
                signs.0 = true;
            }
        }
        DeformCull {
            bounds,
            signs,
            joints: (0, 0),
        }
    }
}

/// What culling and batching need to know of a deformed draw, computed from the frame's
/// palettes before any buffer is filled (on the thread pool for crowds).
#[derive(Clone, Copy, Debug)]
struct DeformCull {
    /// Mesh-space bounds of the deformed mesh.
    bounds: Aabb,
    /// Determinant signs of the joints the mesh uses: (any positive, any negative).
    signs: (bool, bool),
    /// The draw's palette as (offset, count) in [`FrameDesc::joint_matrices`], validated.
    joints: (u32, u32),
}

/// Culling data of a deformable mesh.
struct DeformBounds<'a> {
    joint_bounds: &'a [(u16, Aabb)],
    unbound: Option<Aabb>,
}

/// How far morph weights can move a vertex along each axis: the weighted sum of each
/// target's largest displacement (negative weights count as positive).
fn morph_growth(extents: &[Vec3], weights: impl Iterator<Item = f32>) -> Vec3 {
    extents.iter().zip(weights).map(|(e, w)| *e * w.abs()).sum()
}

/// Conservative mesh-space bounds of a deformed mesh: every vertex is a convex combination of
/// its joints' transforms applied to it, so the union of each joint's (morph-grown) bind-pose
/// box transformed by that joint's palette matrix contains it. `grow` is the morph targets'
/// reach ([`morph_growth`]).
fn deformed_bounds(
    data: &DeformBounds<'_>,
    base: Aabb,
    palette: &[JointMatrix],
    grow: Vec3,
) -> Aabb {
    let expand = |b: Aabb| Aabb {
        min: b.min - grow,
        max: b.max + grow,
    };
    if palette.is_empty() || data.joint_bounds.is_empty() {
        return expand(base);
    }
    let last = palette.len() - 1;
    let mut out = data.unbound.map(expand);
    for (joint, b) in data.joint_bounds {
        let t = transform_aabb(&expand(*b), &palette[usize::from(*joint).min(last)]);
        out = Some(out.map_or(t, |o| o.union(&t)));
    }
    out.unwrap_or_else(|| expand(base))
}

/// The bounds of `b` transformed by the palette matrix `m` (like [`Aabb::transformed`],
/// reading the matrix by rows as it is stored).
fn transform_aabb(b: &Aabb, m: &JointMatrix) -> Aabb {
    let (center, half) = (b.center().extend(1.0), b.half_extents());
    let [r0, r1, r2] = m.rows.map(Vec4::from_array);
    let center = Vec3::new(r0.dot(center), r1.dot(center), r2.dot(center));
    let extent = Vec3::new(
        r0.truncate().abs().dot(half),
        r1.truncate().abs().dot(half),
        r2.truncate().abs().dot(half),
    );
    Aabb {
        min: center - extent,
        max: center + extent,
    }
}

/// The determinant of a palette matrix's linear part (negative: it mirrors).
fn joint_determinant(m: &JointMatrix) -> f32 {
    // The rows as columns: the transpose has the same determinant.
    Mat3::from_cols_array_2d(&m.rows.map(|r| [r[0], r[1], r[2]])).determinant()
}

/// Buffer that grows (power of two) when more space is needed.
#[derive(Debug)]
struct GrowBuffer {
    buffer: wgpu::Buffer,
    label: &'static str,
    usage: wgpu::BufferUsages,
}

impl GrowBuffer {
    fn new(
        device: &wgpu::Device,
        label: &'static str,
        usage: wgpu::BufferUsages,
        size: u64,
    ) -> Self {
        let usage = usage | wgpu::BufferUsages::COPY_DST;
        Self {
            buffer: Self::create(device, label, usage, size),
            label,
            usage,
        }
    }

    fn create(
        device: &wgpu::Device,
        label: &str,
        usage: wgpu::BufferUsages,
        size: u64,
    ) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: size.max(256).next_power_of_two(),
            usage,
            mapped_at_creation: false,
        })
    }

    /// Ensures capacity for `size` bytes; returns `true` when the buffer was recreated.
    fn ensure(&mut self, device: &wgpu::Device, size: u64) -> bool {
        if size <= self.buffer.size() {
            return false;
        }
        self.buffer = Self::create(device, self.label, self.usage, size);
        true
    }
}

/// What a draw resolved to apart from the view: world bounds, sort keys and shadow-cache
/// hash. Kept between frames (in `Scratch::prepared`) for draws the host reports unchanged
/// (see [`crate::DrawChanges`]).
#[derive(Clone, Copy, Debug)]
struct PreparedDraw {
    /// World-space bounds (deformed, and padded for a custom vertex hook).
    world: Aabb,
    /// The draw's key in the main passes.
    sort: SortItem,
    /// Alpha blended: drawn back to front, casts no shadow.
    blend: bool,
    /// Closed, opaque and with an outline: gets an outline hull in the lit views.
    outline: bool,
    /// The draw's key in the shadow passes and what its depth depends on (see
    /// `shadow_cache`); `None` when it casts no shadow.
    caster: Option<(SortItem, Option<u64>)>,
    /// The capture distances it is drawn at ([`crate::DrawLod`]; `main` is applied when
    /// it is prepared).
    lod: crate::frame::DrawLod,
}

/// What culling reads of a [`PreparedDraw`], packed densely next to it
/// (`Scratch::cull`): a view tests every draw, and most fail (a capture face sees a
/// quarter of a level, and skips the levels of detail chosen for other distances), so the
/// test runs over 48-byte entries and touches a prepared draw only when it is drawn.
#[derive(Clone, Copy, Debug)]
struct CullEntry {
    /// [`PreparedDraw::world`].
    world: Aabb,
    /// [`crate::DrawLod::center`] of [`PreparedDraw::lod`].
    center: Vec3,
    /// [`crate::DrawLod::near`] and [`crate::DrawLod::far`].
    near: f32,
    far: f32,
    /// [`CullEntry::PRESENT`], [`CullEntry::DEFORMED`].
    flags: u32,
}

impl CullEntry {
    /// The draw was prepared (`Scratch::prepared` holds it).
    const PRESENT: u32 = 1;
    /// [`SortItem::deformed`].
    const DEFORMED: u32 = 2;
    /// A draw that was skipped (`None` in `Scratch::prepared`).
    const ABSENT: Self = Self {
        world: Aabb {
            min: Vec3::ZERO,
            max: Vec3::ZERO,
        },
        center: Vec3::ZERO,
        near: 0.0,
        far: f32::INFINITY,
        flags: 0,
    };

    /// The entry of `prepared`.
    fn of(prepared: Option<&PreparedDraw>) -> Self {
        let Some(p) = prepared else {
            return Self::ABSENT;
        };
        Self {
            world: p.world,
            center: p.lod.center,
            near: p.lod.near,
            far: p.lod.far,
            flags: Self::PRESENT | if p.sort.deformed { Self::DEFORMED } else { 0 },
        }
    }

    /// [`crate::DrawLod::captured_within`] of the prepared draw.
    #[inline]
    fn captured_within(&self, lo: Vec3, hi: Vec3) -> bool {
        crate::frame::DrawLod {
            main: true,
            center: self.center,
            near: self.near,
            far: self.far,
        }
        .captured_within(lo, hi)
    }
}

/// Which [`ViewStorage`] a capture renders with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaptureKind {
    /// Reflection probe captures and refreshes.
    Probes,
    /// Irradiance bakes and dynamic volumes.
    Irradiance,
}

/// What a view keeps between its frames and a probe capture or irradiance bake must not
/// disturb: the prepared draws and their GPU buffers, and the shadow maps with what they
/// were rendered from. Captures render with their own set ([`Renderer::capture_storage`],
/// swapped in by `begin_capture`), so the main view keeps reusing its prepared draws and
/// shadows across frames with captures, and the faces of a probe refreshed over several
/// frames reuse the capture's draws (through [`crate::DrawChanges`] like the main view)
/// and shadow depth (when the capture point and the casters did not change). Irradiance
/// captures (bakes, dynamic volumes) prepare their draws differently (both faces, back
/// faces flagged), so they keep a set of their own ([`Renderer::gi_storage`], created by
/// the first one): reflection probe refreshes and dynamic volumes in the same frames do
/// not prepare every draw again for each other.
#[derive(Debug)]
struct ViewStorage {
    scratch: Scratch,
    draw_buffer: GrowBuffer,
    instance_buffer: GrowBuffer,
    joint_buffer: GrowBuffer,
    morph_weight_buffer: GrowBuffer,
    view_group: wgpu::BindGroup,
    /// [`LightmapResources::generation`] `view_group` was made with.
    view_lightmaps: u64,
    shadow_map: ShadowMap,
    shadow_atlas: ShadowAtlas,
    shadow_cache: crate::shadow_cache::ShadowTileCache,
    cascade_cache: [Option<(Mat4, u64)>; MAX_CASCADES],
    shadow_session: Option<u64>,
}

impl ViewStorage {
    /// Empty storage: small buffers that grow on use, a placeholder shadow map and atlas.
    fn new(
        device: &wgpu::Device,
        pipelines: &Pipelines,
        view_buffer: &wgpu::Buffer,
        lightmaps: &LightmapResources,
    ) -> Self {
        let storage = wgpu::BufferUsages::STORAGE;
        let draw_buffer = GrowBuffer::new(
            device,
            "draw data",
            storage,
            64 * size_of::<GpuDraw>() as u64,
        );
        let instance_buffer = GrowBuffer::new(device, "instance indices", storage, 1024);
        let joint_buffer = GrowBuffer::new(device, "joint matrices", storage, 64 * 64);
        let morph_weight_buffer = GrowBuffer::new(device, "morph weights", storage, 1024);
        let view_group = Renderer::create_view_group(
            device,
            pipelines,
            &ViewBuffers {
                view: view_buffer,
                draws: &draw_buffer.buffer,
                instances: &instance_buffer.buffer,
                joints: &joint_buffer.buffer,
                morph_weights: &morph_weight_buffer.buffer,
                lightmap_uvs: &lightmaps.uvs,
            },
        );
        Self {
            scratch: Scratch::default(),
            draw_buffer,
            instance_buffer,
            joint_buffer,
            morph_weight_buffer,
            view_group,
            view_lightmaps: lightmaps.generation,
            shadow_map: ShadowMap::new(device, 1024, 1),
            shadow_atlas: ShadowAtlas::new(device, 1),
            shadow_cache: crate::shadow_cache::ShadowTileCache::default(),
            cascade_cache: [None; MAX_CASCADES],
            shadow_session: None,
        }
    }
}

/// Per-frame scratch storage reused between frames to avoid allocations.
#[derive(Debug, Default)]
struct Scratch {
    /// The packed draw data of each draw of the frame, by draw index (zeroed for draws
    /// that are skipped). Kept between frames with `prepared`.
    draws: Vec<GpuDraw>,
    /// What each draw resolved to, by draw index (`None`: skipped, e.g. a missing mesh).
    prepared: Vec<Option<PreparedDraw>>,
    /// What culling reads of each of `prepared`, by draw index (see [`CullEntry`]).
    cull: Vec<CullEntry>,
    /// The prepared draws a capture at the points `capture_draws_for` (a probe's
    /// position, or the box around a surface capture batch's probes) draws by their
    /// level-of-detail range, ascending: its faces cull only these (see `collect_draws`).
    /// Listed again whenever a draw is prepared.
    capture_draws: Vec<u32>,
    capture_draws_for: Option<(Vec3, Vec3)>,
    /// Whether any prepared draw is deformed, when `capture_draws` were listed.
    capture_any_deformed: bool,
    /// The draw list `draws`, `prepared`, the material tables and the GPU draw buffer
    /// hold (see [`crate::DrawChanges::revision`]; `None`: an unnamed one).
    prepared_revision: Option<u64>,
    /// [`Renderer::resource_epoch`] and whether an irradiance bake was capturing when
    /// `prepared` was filled: prepared draws depend on both.
    prepared_context: (u64, bool),
    /// The capture session (`Renderer::capture_session`) the draws were prepared in, if
    /// they were prepared during a capture.
    prepared_capture: Option<u64>,
    /// Number of material keys when the tables were last rebuilt (reused frames only
    /// append; past twice as many they are rebuilt).
    rebuilt_materials: usize,
    /// Draws prepared again every frame whatever the host reports (deformed or with a
    /// custom shader), ascending.
    volatile: Vec<u32>,
    /// The draws prepared this frame, ascending (the rest were reused).
    redo: Vec<u32>,
    /// Some draws were reused, so only `redo` needs uploading (unless the draw buffer
    /// was reallocated).
    reused: bool,
    instances: Vec<u32>,
    visible: Vec<SortItem>,
    /// Visible alpha-blended draws with their squared camera distance.
    transparent: Vec<(f32, SortItem)>,
    sorted_transparent: Vec<SortItem>,
    /// Shadow casters with their world bounds and content hash (`None`: their depth
    /// can change while the draw does not, see `shadow_cache`).
    casters: Vec<(SortItem, Aabb, Option<u64>)>,
    /// The casters of each sun cascade, in batch order.
    cascade_lists: Vec<Vec<SortItem>>,
    /// The view-projections of the cascades `cascade_lists` were culled for.
    cascade_keys: Vec<Mat4>,
    /// The casters of each cascade as a set: patched with the casters a frame removes
    /// and adds (see [`CasterSet`]).
    cascade_hashes: Vec<CasterSet>,
    /// The view the lists of the view half of `collect_draws` (`visible`, `transparent`,
    /// `outlines`, `casters`, `drawn_meshes`) were culled for; `None` after a capture.
    view_key: Option<passes::ViewKey>,
    /// The batches built from those lists and the length of their prefix of `instances`.
    view_batches: (Vec<Batch>, Vec<Batch>, Vec<Batch>),
    view_instances: usize,
    /// This frame reuses the view half of the last one (no draw changed, same view).
    view_reused: bool,
    /// The generation of `casters`: it changes whenever they do. Lists derived from them
    /// (each cascade's and shadow tile's) remember the generation they were culled from
    /// and stand while it is current.
    caster_gen: u64,
    /// The generation this frame's casters were patched from (`removed_casters` and
    /// `added_casters` turn that one into `caster_gen`), or `None` when they were collected
    /// from scratch or did not change.
    caster_base: Option<u64>,
    /// Number of draws when `casters` were last collected (all of them, no instances), or
    /// `None` when they were not: patching needs the last frame's complete list.
    caster_draws: Option<usize>,
    /// The casters a patched frame removed (their entries of the last frame) and added,
    /// ascending by draw: the cascades and shadow tiles patch their lists with them.
    removed_casters: Vec<(SortItem, Aabb, Option<u64>)>,
    added_casters: Vec<(SortItem, Aabb, Option<u64>)>,
    /// Each sun cascade's caster generation (`None`: never culled).
    cascade_gens: Vec<Option<u64>>,
    /// The casters of the local-light shadow tiles of recent frames, by light view.
    tile_casters: Vec<TileCasters>,
    /// Frames this scratch prepared (ages `tile_casters`).
    frames: u64,
    /// One bit per draw: prepared again this frame (patched frames with transparent
    /// draws among the redone ones).
    redo_mask: Vec<u64>,
    /// Merge buffer of the patched lists.
    merge_tmp: Vec<SortItem>,
    /// Positions removed from `visible`, `outlines` and `casters` by a patched frame.
    positions: (Vec<usize>, Vec<usize>, Vec<usize>),
    /// Visible opaque/masked draws with an outline.
    outlines: Vec<SortItem>,
    /// Meshes drawn this frame (wireframe edge lists are built for them on demand).
    drawn_meshes: Vec<usize>,
    lines: Vec<LineVertex>,
    /// The materials of the prepared draws (their `SortItem::material` indexes it).
    material_keys: Vec<MaterialKey>,
    /// The UV transforms of each material of `material_keys`.
    material_uvs: Vec<UvTransformUniform>,
    /// Index of each material key in `material_keys`, looked up for most draws of a
    /// level whose consecutive draws change material (a fast hasher: the key is ~180
    /// bytes of handles and bit patterns, nothing an attacker controls).
    material_lookup: HashMap<MaterialKey, usize, BuildHasherDefault<FastHasher>>,
    /// The `Renderer::material_epoch` at which the first `n` of `material_keys` were
    /// known to have bind groups, as `(epoch, n)` (`None`: none known; reset with the
    /// keys).
    materials_checked: Option<(u64, usize)>,
    /// Culling data of each draw of the frame, in draw order (`None` for rigid draws and
    /// for deformed ones whose palette is invalid).
    deform_cull: Vec<Option<DeformCull>>,
    /// The frame's joint palettes are uploaded as given ([`FrameDesc::joint_matrices`]
    /// fits the joint buffer), so draws use their own offsets and `joints` stays empty.
    frame_palettes: bool,
    /// Joint palettes of this frame's deformed draws (when not `frame_palettes`).
    joints: Vec<JointMatrix>,
    /// Morph weights of this frame's deformed draws.
    morph_weights: Vec<f32>,
    /// Whether any visible or shadow-casting draw is deformed.
    any_deformed: bool,
    /// The draws of this frame's instance batches: `draws[start..end]`, behind the
    /// ordinary draws (empty without instances).
    instanced: (u32, u32),
}

impl Scratch {
    /// Lists the prepared draws a capture at the points `eyes` draws by their
    /// level-of-detail range into `capture_draws` (see there).
    fn list_capture_draws(&mut self, eyes: (Vec3, Vec3)) {
        self.capture_draws.clear();
        let mut deformed = false;
        for (slot, cull) in self.cull.iter().enumerate() {
            if cull.flags & CullEntry::PRESENT == 0 {
                continue;
            }
            deformed |= cull.flags & CullEntry::DEFORMED != 0;
            if cull.captured_within(eyes.0, eyes.1) {
                self.capture_draws.push(slot as u32);
            }
        }
        self.capture_any_deformed = deformed;
        self.capture_draws_for = Some(eyes);
    }

    /// Adds prepared draw `slot`, which is in view, to this frame's lists: the visible
    /// or (blended) transparent draws, their outlines and the wireframe's meshes.
    fn push_drawn(&mut self, slot: usize, eye: Vec3, wireframe: bool, data_view: bool) {
        let Some(prepared) = &self.prepared[slot] else {
            return;
        };
        let sort = prepared.sort;
        if wireframe {
            self.drawn_meshes.push(sort.mesh);
        }
        if prepared.blend {
            let distance = (prepared.world.center() - eye).length_squared();
            self.transparent.push((distance, sort));
        } else {
            self.visible.push(sort);
            // Outlines are not drawn in the data debug views.
            if prepared.outline && !data_view {
                self.outlines.push(outline_item(sort));
            }
        }
    }

    /// Removes the draws of `redo` (ascending, all below the kept `prepared` length) from
    /// the culled lists of the last frame, before they are culled again: each is found
    /// from what it was prepared as (`prepared`, not yet overwritten) by binary search,
    /// so the cost is the redone draws, not the lists. The removed casters go to
    /// `removed_casters`.
    fn remove_redone(&mut self, redo: &[u32]) {
        let mut visible = std::mem::take(&mut self.positions.0);
        let mut outlines = std::mem::take(&mut self.positions.1);
        let mut casters = std::mem::take(&mut self.positions.2);
        visible.clear();
        outlines.clear();
        casters.clear();
        let mut any_transparent = false;
        for &d in redo {
            let Some(old) = self.prepared[d as usize] else {
                continue;
            };
            if old.blend {
                any_transparent = true;
            } else if let Ok(at) = self
                .visible
                .binary_search_by_key(&sort_key(&old.sort), sort_key)
            {
                visible.push(at);
                if old.outline {
                    let hull = outline_item(old.sort);
                    if let Ok(at) = self
                        .outlines
                        .binary_search_by_key(&sort_key(&hull), sort_key)
                    {
                        outlines.push(at);
                    }
                }
            }
        }
        if any_transparent {
            let mask = &mut self.redo_mask;
            mask.clear();
            mask.resize(self.prepared.len().div_ceil(64), 0);
            for &d in redo {
                mask[d as usize / 64] |= 1 << (d % 64);
            }
            self.transparent
                .retain(|(_, i)| mask[i.draw as usize / 64] & (1 << (i.draw % 64)) == 0);
        }
        visible.sort_unstable();
        outlines.sort_unstable();
        remove_positions(&mut self.visible, &visible);
        remove_positions(&mut self.outlines, &outlines);
        self.positions = (visible, outlines, casters);
        self.remove_redone_casters(redo);
    }

    /// Removes the casters of the draws of `redo` (ascending) from `casters` (ascending by
    /// draw) into `removed_casters`.
    fn remove_redone_casters(&mut self, redo: &[u32]) {
        let mut positions = std::mem::take(&mut self.positions.2);
        positions.clear();
        let mut from = 0;
        for &d in redo {
            // Both ascend: each search starts where the last one ended.
            match self.casters[from..].binary_search_by_key(&d, |c| c.0.draw) {
                Ok(at) => {
                    positions.push(from + at);
                    self.removed_casters.push(self.casters[from + at]);
                    from += at + 1;
                }
                Err(at) => from += at,
            }
        }
        remove_positions(&mut self.casters, &positions);
        self.positions.2 = positions;
    }

    /// Merges the casters a patched frame appended (past `kept`, ascending by draw) into
    /// the kept ones and keeps a copy in `added_casters`.
    fn merge_casters(&mut self, kept: usize) {
        self.added_casters.clear();
        self.added_casters.extend_from_slice(&self.casters[kept..]);
        merge_tail_in_place(&mut self.casters, kept, &self.added_casters, |c| c.0.draw);
    }

    /// Sorts the entries a patched frame appended (past the `kept` lengths of `visible`,
    /// `outlines` and `casters`) into the kept, sorted prefixes: batch order for the
    /// view's lists, draw order for the casters (the added casters are also kept in
    /// `added_casters` for the cascades).
    fn merge_patch(&mut self, kept: (usize, usize, usize)) {
        merge_sorted_tail(&mut self.visible, kept.0, &mut self.merge_tmp);
        merge_sorted_tail(&mut self.outlines, kept.1, &mut self.merge_tmp);
        self.merge_casters(kept.2);
    }

    /// Brings `list` and `set` (culled from the casters of generation `from`) up to the
    /// current generation: patched with the removed and added casters when `from` is the
    /// generation they were patched from, culled again otherwise. `inside` says whether
    /// a caster's bounds belong to the list. Returns whether the list changed.
    pub(super) fn update_caster_list(
        &mut self,
        from: Option<u64>,
        list: &mut Vec<SortItem>,
        set: &mut CasterSet,
        inside: impl Fn(&Aabb) -> bool,
    ) -> bool {
        if from == Some(self.caster_gen) {
            return false;
        }
        if from.is_some() && from == self.caster_base {
            // The removed casters were in the list exactly when their old bounds are
            // inside (the same test as when they were added).
            let positions = &mut self.positions.0;
            positions.clear();
            for (item, aabb, h) in &self.removed_casters {
                if inside(aabb)
                    && let Ok(at) = list.binary_search_by_key(&sort_key(item), sort_key)
                {
                    set.apply(*h, false);
                    positions.push(at);
                }
            }
            positions.sort_unstable();
            remove_positions(list, positions);
            let sorted = list.len();
            for (item, aabb, h) in &self.added_casters {
                if inside(aabb) {
                    list.push(*item);
                    set.apply(*h, true);
                }
            }
            merge_sorted_tail(list, sorted, &mut self.merge_tmp);
        } else {
            list.clear();
            *set = CasterSet::default();
            for (item, aabb, h) in &self.casters {
                if inside(aabb) {
                    list.push(*item);
                    set.apply(*h, true);
                }
            }
            sort_items(list);
        }
        true
    }
}

/// The outline hull's key of an opaque draw: only the outline pipelines' culling and
/// winding matter.
pub(super) fn outline_item(sort: SortItem) -> SortItem {
    SortItem {
        double_sided: false,
        masked: false,
        ..sort
    }
}

/// Removes the entries at `positions` (ascending, distinct) from `items`, moving each
/// run between them once.
pub(super) fn remove_positions<T: Copy>(items: &mut Vec<T>, positions: &[usize]) {
    let Some(&first) = positions.first() else {
        return;
    };
    let mut write = first;
    for (i, &at) in positions.iter().enumerate() {
        let end = positions.get(i + 1).copied().unwrap_or(items.len());
        items.copy_within(at + 1..end, write);
        write += end - at - 1;
    }
    items.truncate(write);
}

/// Sorts `items[sorted..]` into batch order and merges it into the sorted prefix.
pub(super) fn merge_sorted_tail(items: &mut [SortItem], sorted: usize, tmp: &mut Vec<SortItem>) {
    if items.len() == sorted {
        return;
    }
    sort_items(&mut items[sorted..]);
    tmp.clear();
    tmp.extend_from_slice(&items[sorted..]);
    merge_tail_in_place(items, sorted, tmp, sort_key);
}

/// Merges `tail` (sorted by `key`, and equal to `items[sorted..]`) into the sorted
/// `items[..sorted]`, in place from the back: each tail entry finds its place by binary
/// search and the head entries after it move once per tail entry, as one block.
fn merge_tail_in_place<T: Copy, K: Ord>(
    items: &mut [T],
    sorted: usize,
    tail: &[T],
    key: impl Fn(&T) -> K,
) {
    debug_assert_eq!(items.len(), sorted + tail.len());
    let mut head = sorted;
    let mut write = items.len();
    for t in tail.iter().rev() {
        let k = key(t);
        let at = items[..head].partition_point(|x| key(x) <= k);
        let moved = head - at;
        items.copy_within(at..head, write - moved);
        write -= moved + 1;
        head = at;
        items[write] = *t;
    }
}

/// The casters of one local-light shadow tile, kept between frames while its light view
/// is in use (see [`Scratch::update_caster_list`]).
#[derive(Debug)]
struct TileCasters {
    /// The light view: view-projection, light position and range (as bits).
    key: [u32; 20],
    list: Vec<SortItem>,
    set: CasterSet,
    /// The caster generation `list` was culled from.
    generation: Option<u64>,
    /// The scratch frame that last used it.
    used: u64,
}

/// How many frames a light view's caster list outlives its last use.
const TILE_CASTERS_FRAMES: u64 = 30;

/// The casters of a shadow view as a multiset: the wrapping sum of their content hashes
/// and how many are volatile (no hash). Order-independent, so a patched frame updates it
/// with the casters it removed and added instead of hashing the whole list again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CasterSet {
    sum: u64,
    count: u32,
    volatile: u32,
}

impl CasterSet {
    /// Adds (`add`) or removes one caster with these contents.
    pub(crate) fn apply(&mut self, contents: Option<u64>, add: bool) {
        match (contents, add) {
            (Some(h), true) => {
                self.sum = self.sum.wrapping_add(h);
                self.count = self.count.wrapping_add(1);
            }
            (Some(h), false) => {
                self.sum = self.sum.wrapping_sub(h);
                self.count = self.count.wrapping_sub(1);
            }
            (None, true) => self.volatile += 1,
            (None, false) => self.volatile = self.volatile.saturating_sub(1),
        }
    }

    /// What the casters' depth depends on, or `None` while one of them is volatile.
    pub(crate) fn hash(&self) -> Option<u64> {
        use std::hash::Hasher;
        (self.volatile == 0).then(|| {
            let mut h = FastHasher::default();
            h.write_u64(self.sum);
            h.write_u32(self.count);
            h.finish()
        })
    }
}

/// The wgpu renderer. See the crate documentation for an overview.
#[derive(Debug)]
pub struct Renderer {
    output_format: wgpu::TextureFormat,
    /// Live frames render at this fraction of the output size ([`Self::set_render_scale`]).
    render_scale: f32,
    /// The intermediate target of a scaled live frame.
    scaled_output: Option<scale::ScaledOutput>,
    pipelines: Pipelines,
    samplers: Samplers,
    mipgen: MipGenerator,
    /// Block-compressed textures can be uploaded (see [`Self::block_compression`]).
    block_compression: bool,
    ibl: IblGenerator,
    environment: Environment,

    meshes: Pool<GpuMesh>,
    /// Shared vertex and index pages of the rigid meshes.
    mesh_pool: MeshPool,
    textures: Pool<GpuTexture>,
    /// Custom material shaders (their modules and pipelines live in `pipelines`).
    custom_shaders: Pool<custom::CustomShaderEntry>,
    /// Custom shader pipeline builds running on worker threads.
    custom_jobs: Vec<custom::BuildJob>,
    /// Sample count of the last frame (what a new custom shader's pipelines are prewarmed
    /// for).
    custom_samples: u32,
    /// Set while a frame that is read back is encoded: it waits for the custom shader
    /// pipelines it needs instead of drawing those materials built-in.
    wait_for_shaders: bool,
    white: GpuTexture,
    flat_normal: GpuTexture,
    black_view: wgpu::TextureView,
    material_groups: HashMap<MaterialKey, wgpu::BindGroup>,
    /// Bumped whenever groups leave `material_groups` (see `ensure_material_groups`).
    material_epoch: u64,
    /// Group 3 for meshes that are skinned but not morphed.
    empty_deform_group: wgpu::BindGroup,
    warned_bad_deform: bool,
    /// Whether the dropped mesh instances were reported.
    warned_instances: bool,
    /// The device's `max_storage_buffer_binding_size` (the draw buffer is bound whole).
    max_storage_binding: usize,
    /// Copy every palette into the frame's own joint buffer even when the frame's palettes
    /// fit as given (tests compare both paths).
    copy_palettes: bool,

    view_buffer: wgpu::Buffer,
    view_stride: u64,
    draw_buffer: GrowBuffer,
    instance_buffer: GrowBuffer,
    joint_buffer: GrowBuffer,
    morph_weight_buffer: GrowBuffer,
    line_buffer: GrowBuffer,
    lights_buffer: wgpu::Buffer,
    fog_buffer: wgpu::Buffer,
    ssao_buffer: wgpu::Buffer,
    bloom_buffer: wgpu::Buffer,
    tonemap_buffer: wgpu::Buffer,
    sky_buffer: wgpu::Buffer,
    exposure_params_buffer: wgpu::Buffer,
    /// Adapted EV of eye adaptation (persists across frames), the metered average and the
    /// histogram (see [`meter`]).
    exposure_state_buffer: wgpu::Buffer,
    /// Run the exposure meter every frame and read it back ([`Self::set_exposure_metering`]).
    exposure_metering: bool,
    /// The meter's readback.
    meter: meter::MeterReadback,
    view_group: wgpu::BindGroup,
    /// [`LightmapResources::generation`] `view_group` was made with.
    view_lightmaps: u64,
    /// The uploaded lightmaps ([`Self::set_lightmaps`]).
    lightmaps: LightmapResources,

    /// The 3D color LUT (`None`: no LUT, an identity placeholder is bound).
    lut: Option<LutInfo>,
    lut_view: wgpu::TextureView,
    /// Tony McMapface's LUT, uploaded when a frame first uses that tone mapper.
    tony_lut_view: Option<wgpu::TextureView>,
    /// Frame counter (animates film grain).
    frame_index: u32,
    /// Sample count requested but unsupported, already reported.
    warned_msaa: Option<u32>,

    targets: Option<Targets>,
    /// The MSAA resolve pipeline and the sample count it was built for.
    msaa_resolve: Option<(u32, wgpu::RenderPipeline)>,
    shadow_map: ShadowMap,
    shadow_atlas: ShadowAtlas,
    /// What each local shadow atlas tile was last rendered from.
    shadow_cache: crate::shadow_cache::ShadowTileCache,
    /// What each layer of the cascaded shadow map was last rendered from: its
    /// view-projection and the hash of its casters (`None`: unknown or volatile). A cascade
    /// whose projection and casters are unchanged keeps its depth (`shadow_cache` explains
    /// the hashes): a still camera over a still scene, and the six faces of a capture,
    /// which share omnidirectional cascades (`shadow.rs`).
    cascade_cache: [Option<(Mat4, u64)>; MAX_CASCADES],
    /// Shadow passes rendered since creation, captures included (see
    /// [`Renderer::shadow_render_counts`]).
    shadow_renders: ShadowRenderCounts,
    /// Sun cascades rendered by the last regular frame.
    last_cascades_rendered: u32,
    /// Counts [`Renderer::begin_capture`] calls. The faces of one capture session render
    /// the same frame's draws, so they prepare them once (`plan_draw_preparation`).
    capture_session: u64,
    /// The capture session whose shadow casters were last checked against the shadow
    /// caches (`None`: a regular frame did). Later faces of that session trust the cached
    /// cascades and tiles without hashing their casters again.
    shadow_session: Option<u64>,
    lighting_group: Option<wgpu::BindGroup>,
    sky_group: Option<wgpu::BindGroup>,
    tonemap_group: Option<wgpu::BindGroup>,
    /// The lens dirt texture of the bloom ([`Renderer::set_lens_dirt`]).
    lens_dirt: Option<TextureHandle>,
    /// IES profiles and cookies ([`Renderer::set_light_textures`]).
    light_textures: LightTextures,
    readback: Option<Readback>,
    scratch: Scratch,
    /// The draws and shadows of reflection probe captures, swapped with the main view's
    /// while capturing (see [`ViewStorage`]; `None` only while swapped in).
    capture_storage: Option<Box<ViewStorage>>,
    /// The same for irradiance captures, created by the first one.
    gi_storage: Option<Box<ViewStorage>>,
    /// The storage the capture in progress swapped in.
    capture_kind: Option<CaptureKind>,
    /// Particle pipelines, instance buffer and per-frame draws.
    particles: particles::ParticleRenderer,
    dof_buffer: wgpu::Buffer,
    /// The tonemap bind group reading the depth-of-field output instead of the HDR target.
    tonemap_dof_group: Option<wgpu::BindGroup>,
    probes_buffer: wgpu::Buffer,
    /// Captured reflection probes (their filtered cubemaps).
    probe_envs: Pool<crate::ibl::ProbeMaps>,
    /// The cube arrays the shader samples probes from (filled from `probe_envs`).
    probe_atlas: probes::ProbeAtlas,
    /// Time-sliced recaptures in progress, by probe
    /// ([`Renderer::refresh_reflection_probe`]).
    probe_refresh: std::collections::BTreeMap<crate::effects::ProbeHandle, probes::ProbeRefresh>,
    /// Faces rendered by probe refreshes (see [`Renderer::probe_faces_rendered`]).
    probe_faces_rendered: u64,
    /// Draws prepared since creation (see [`Renderer::draws_prepared`]).
    draws_prepared: u64,
    /// Draws culled for a view since creation (see [`Renderer::draws_culled`]).
    draws_culled: u64,
    /// Set while a reflection probe is captured: the tonemap pass writes raw radiance.
    capturing: bool,
    /// Projected decals: pipeline, screen buffer and this frame's draws.
    decals: decals::DecalPass,
    /// Irradiance volumes and the irradiance bake.
    gi: gi::GiState,
    /// Screen-space reflections, volumetric fog and area lights.
    fx: screen_fx::ScreenFxState,
    /// How far the main view's frame-averaged effects and eye adaptation have come
    /// ([`Self::settling`]).
    settle: settle::Settle,
    /// Draw calls and triangles of the frame being encoded.
    draw_counter: stats::DrawCounter,
    /// Draw calls and triangles of the last finished frame.
    last_counts: (u32, u64, u32, u64),
    /// Opaque rigid draws of the prepass and shadow passes read the slim vertex stream
    /// ([`Self::set_slim_vertex_streams`]).
    slim_streams: bool,
    /// Single-sided draws of meshes with facing groups leave out the directions facing away
    /// from the camera ([`Self::set_facing_culling`]).
    facing_culling: bool,
    /// The local shadow tiles of the last planned frame.
    last_shadow_tiles: Vec<ShadowTileStats>,
    /// CPU phases of the last frame (see [`FrameStats::cpu`]).
    cpu_timings: Vec<CpuTiming>,
    /// GPU pass timing (`None` while timing is off or unsupported).
    gpu_timer: Option<stats::GpuTimer>,
    /// Screen-space outlines of open, masked and blended surfaces (created on first use).
    outline_flood: Option<outline_flood::FloodOutlines>,
    /// The timing the owner asked for ([`Renderer::set_gpu_timing`]).
    gpu_timing: GpuTiming,
    /// Frames left of a one-off timing request
    /// ([`Renderer::request_gpu_timing`]).
    timing_lease: u32,
    /// Whether forward draws are timed too ([`Self::set_draw_timing`]).
    draw_timing: bool,
    /// Frames left of draw timing asked for by [`Self::request_draw_timing`].
    draw_lease: u32,
    /// Called before the renderer writes to the queue ([`Renderer::set_queue_gate`]).
    queue_gate: GateSlot,
    /// A frame was planned but not recorded yet (its shadow tiles are not drawn).
    unrecorded_plan: bool,
    /// Counts planned frames, so [`Renderer::record`] only records the latest.
    plan_generation: u64,
    /// Bumped whenever a mesh or texture is destroyed: draws prepared before may refer
    /// to it (or to a new resource in its slot) and are prepared again.
    resource_epoch: u64,
}

/// A hook the renderer calls before writing to the GPU queue; see
/// [`Renderer::set_queue_gate`].
pub type QueueGate = std::sync::Arc<dyn Fn() + Send + Sync>;

/// [`QueueGate`] storage that can be printed.
#[derive(Default)]
struct GateSlot(Option<QueueGate>);

impl std::fmt::Debug for GateSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() {
            "Some(gate)"
        } else {
            "None"
        })
    }
}

/// A frame whose CPU work and uploads are done ([`Renderer::prepare`]), waiting to be
/// recorded into a target ([`Renderer::record`]).
pub struct PreparedFrame {
    plan: Box<passes::FramePlan>,
    generation: u64,
    /// With a render scale: the scaled size the frame was planned at and the output size it
    /// is resampled to.
    scaled: Option<((u32, u32), (u32, u32))>,
}

impl std::fmt::Debug for PreparedFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedFrame")
            .field("generation", &self.generation)
            .field("scaled", &self.scaled)
            .finish_non_exhaustive()
    }
}

/// Frames [`Renderer::request_gpu_timing`] keeps timing on for (about two
/// seconds at 60 frames per second).
pub const GPU_TIMING_LEASE_FRAMES: u32 = 120;

/// The loaded color LUT.
#[derive(Debug, Clone, Copy, PartialEq)]
struct LutInfo {
    size: u32,
    domain_min: Vec3,
    domain_max: Vec3,
    input: crate::lut::LutInput,
}

fn uniform_buffer(device: &wgpu::Device, label: &str, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn solid_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    rgba: [u8; 4],
) -> GpuTexture {
    let texture = device.create_texture_with_data(
        queue,
        &wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        },
        wgpu::util::TextureDataOrder::LayerMajor,
        &rgba,
    );
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    GpuTexture { texture, view }
}

impl Renderer {
    /// Creates the renderer for output targets of `output_format` (any color format usable
    /// as a render attachment; for non-sRGB formats the sRGB transfer function is applied in
    /// the shader). Builds all pipelines, the BRDF LUT and the procedural sky environment.
    pub fn new(ctx: &GpuContext, output_format: wgpu::TextureFormat) -> Result<Self, RenderError> {
        if output_format.is_depth_stencil_format() || output_format.is_compressed() {
            return Err(RenderError::InvalidInput(format!(
                "{output_format:?} is not a color render target format"
            )));
        }
        let device = &ctx.device;
        let queue = &ctx.queue;
        let mut pipelines = Pipelines::new(device);
        let samplers = Samplers::new(device);
        let mipgen = MipGenerator::new(device);
        let ibl = IblGenerator::new(device, queue);
        let sky =
            ProceduralSky::default().to_equirect(PROCEDURAL_SKY_SIZE.0, PROCEDURAL_SKY_SIZE.1);
        let environment = ibl.generate(device, queue, &sky, &EnvironmentOptions::default())?;

        let white = solid_texture(device, queue, "white texture", [255, 255, 255, 255]);
        let flat_normal = solid_texture(device, queue, "flat normal texture", [128, 128, 255, 255]);
        let black = solid_texture(device, queue, "black texture", [0, 0, 0, 255]);
        let black_view = black.view.clone();

        let alignment = u64::from(device.limits().min_uniform_buffer_offset_alignment);
        let view_stride = (size_of::<ViewUniform>() as u64).div_ceil(alignment) * alignment;
        let view_buffer = uniform_buffer(device, "view uniforms", view_stride * VIEW_SLOTS);
        let lightmaps = LightmapResources::new(device);
        let storage = wgpu::BufferUsages::STORAGE;
        let draw_buffer = GrowBuffer::new(
            device,
            "draw data",
            storage,
            64 * size_of::<GpuDraw>() as u64,
        );
        let instance_buffer = GrowBuffer::new(device, "instance indices", storage, 1024);
        let joint_buffer = GrowBuffer::new(device, "joint matrices", storage, 64 * 64);
        let morph_weight_buffer = GrowBuffer::new(device, "morph weights", storage, 1024);
        let line_buffer = GrowBuffer::new(device, "debug lines", wgpu::BufferUsages::VERTEX, 4096);
        let view_group = Self::create_view_group(
            device,
            &pipelines,
            &ViewBuffers {
                view: &view_buffer,
                draws: &draw_buffer.buffer,
                instances: &instance_buffer.buffer,
                joints: &joint_buffer.buffer,
                morph_weights: &morph_weight_buffer.buffer,
                lightmap_uvs: &lightmaps.uvs,
            },
        );
        let capture_storage = Some(Box::new(ViewStorage::new(
            device,
            &pipelines,
            &view_buffer,
            &lightmaps,
        )));
        let empty_deform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("empty morph deltas"),
            size: 32,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let empty_deform_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("empty deform group"),
            layout: &pipelines.deform_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: empty_deform.as_entire_binding(),
            }],
        });

        let ssao_buffer = uniform_buffer(device, "ssao params", size_of::<SsaoUniform>() as u64);
        let exposure_state_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("eye adaptation state"),
            contents: bytemuck::cast_slice(&[0.0f32; meter::STATE_FLOATS]),
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_DST
                | wgpu::BufferUsages::COPY_SRC,
        });
        let lut_view = Self::upload_lut(ctx, &ColorLut::identity(2));
        let renderer = Self {
            output_format,
            render_scale: 1.0,
            scaled_output: None,
            samplers,
            mipgen,
            block_compression: device
                .features()
                .contains(wgpu::Features::TEXTURE_COMPRESSION_BC),
            ibl,
            environment,
            meshes: Pool::default(),
            mesh_pool: MeshPool::default(),
            custom_shaders: Pool::default(),
            custom_jobs: Vec::new(),
            custom_samples: 1,
            wait_for_shaders: false,
            textures: Pool::default(),
            white,
            flat_normal,
            black_view,
            material_groups: HashMap::new(),
            material_epoch: 0,
            empty_deform_group,
            warned_bad_deform: false,
            warned_instances: false,
            max_storage_binding: device.limits().max_storage_buffer_binding_size as usize,
            copy_palettes: false,
            view_buffer,
            view_stride,
            draw_buffer,
            instance_buffer,
            joint_buffer,
            morph_weight_buffer,
            line_buffer,
            lights_buffer: uniform_buffer(device, "lights", size_of::<LightsUniform>() as u64),
            fog_buffer: uniform_buffer(device, "fog params", size_of::<FogUniform>() as u64),
            ssao_buffer,
            bloom_buffer: uniform_buffer(device, "bloom params", size_of::<BloomUniform>() as u64),
            tonemap_buffer: uniform_buffer(
                device,
                "tonemap params",
                size_of::<TonemapUniform>() as u64,
            ),
            sky_buffer: uniform_buffer(device, "sky params", size_of::<SkyUniform>() as u64),
            exposure_params_buffer: uniform_buffer(
                device,
                "eye adaptation params",
                size_of::<ExposureUniform>() as u64,
            ),
            exposure_state_buffer,
            exposure_metering: false,
            meter: meter::MeterReadback::new(device),
            view_group,
            view_lightmaps: lightmaps.generation,
            lightmaps,
            lut: None,
            lut_view,
            tony_lut_view: None,
            frame_index: 0,
            warned_msaa: None,
            targets: None,
            msaa_resolve: None,
            shadow_map: ShadowMap::new(device, 1024, 1),
            shadow_atlas: ShadowAtlas::new(device, 1),
            shadow_cache: crate::shadow_cache::ShadowTileCache::default(),
            cascade_cache: [None; MAX_CASCADES],
            shadow_renders: ShadowRenderCounts::default(),
            last_cascades_rendered: 0,
            capture_session: 0,
            shadow_session: None,
            lighting_group: None,
            sky_group: None,
            tonemap_group: None,
            lens_dirt: None,
            light_textures: LightTextures::default(),
            readback: None,
            scratch: Scratch::default(),
            capture_storage,
            gi_storage: None,
            capture_kind: None,
            particles: particles::ParticleRenderer::new(device),
            dof_buffer: uniform_buffer(device, "dof params", size_of::<DofUniform>() as u64),
            tonemap_dof_group: None,
            probes_buffer: uniform_buffer(
                device,
                "reflection probes",
                size_of::<ProbesUniform>() as u64,
            ),
            probe_envs: Pool::default(),
            probe_atlas: probes::ProbeAtlas::placeholder(device),
            probe_refresh: std::collections::BTreeMap::new(),
            probe_faces_rendered: 0,
            draws_prepared: 0,
            draws_culled: 0,
            capturing: false,
            decals: decals::DecalPass::new(device, &pipelines.view_layout),
            gi: gi::GiState::new(device),
            fx: screen_fx::ScreenFxState::new(device),
            settle: settle::Settle::default(),
            draw_counter: stats::DrawCounter::default(),
            last_counts: (0, 0, 0, 0),
            slim_streams: true,
            facing_culling: true,
            last_shadow_tiles: Vec::new(),
            cpu_timings: Vec::new(),
            gpu_timer: None,
            outline_flood: None,
            gpu_timing: GpuTiming::Off,
            timing_lease: 0,
            draw_timing: false,
            draw_lease: 0,
            queue_gate: GateSlot::default(),
            unrecorded_plan: false,
            plan_generation: 0,
            resource_epoch: 0,
            pipelines: {
                // Pre-create the pipelines for the primary output and readback formats.
                pipelines.output(device, output_format);
                pipelines.output(device, Readback::FORMAT);
                pipelines
            },
        };
        Ok(renderer)
    }

    /// The output format passed to [`Self::new`].
    #[must_use]
    pub fn output_format(&self) -> wgpu::TextureFormat {
        self.output_format
    }

    fn create_view_group(
        device: &wgpu::Device,
        pipelines: &Pipelines,
        buffers: &ViewBuffers<'_>,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("view bind group"),
            layout: &pipelines.view_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: buffers.view,
                        offset: 0,
                        size: wgpu::BufferSize::new(size_of::<ViewUniform>() as u64),
                    }),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: buffers.draws.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: buffers.instances.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: buffers.joints.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: buffers.morph_weights.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: buffers.lightmap_uvs.as_entire_binding(),
                },
            ],
        })
    }

    // ------------------------------------------------------------------------------------
    // Meshes

    /// Uploads a mesh. Invalid data (indices out of range, NaN attributes, too large for the
    /// device) is logged and produces an empty mesh whose draws are skipped; use
    /// [`Self::try_create_mesh`] to handle the error instead.
    pub fn create_mesh(&mut self, ctx: &GpuContext, data: &MeshData) -> MeshHandle {
        match self.try_create_mesh(ctx, data) {
            Ok(handle) => handle,
            Err(e) => {
                log::error!("create_mesh: {e}; creating an empty mesh instead");
                self.insert_mesh(GpuMesh {
                    geometry: None,
                    index_count: 0,
                    aabb: None,
                    closed: false,
                    deform: None,
                    wire: None,
                    wire_tried: false,
                    facing: None,
                })
            }
        }
    }

    /// Uploads a mesh, returning an error for invalid data.
    pub fn try_create_mesh(
        &mut self,
        ctx: &GpuContext,
        data: &MeshData,
    ) -> Result<MeshHandle, RenderError> {
        data.validate()?;
        let max = ctx.device.limits().max_buffer_size;
        let vertex_bytes = size_of_val(data.vertices.as_slice()) as u64;
        let index_bytes = size_of_val(data.indices.as_slice()) as u64;
        if vertex_bytes > max || index_bytes > max {
            return Err(RenderError::LimitExceeded(format!(
                "mesh needs {vertex_bytes} vertex / {index_bytes} index bytes, device maximum buffer size is {max}"
            )));
        }
        let index_count = u32::try_from(data.indices.len())
            .map_err(|_| RenderError::LimitExceeded("more than u32::MAX indices".into()))?;
        let deform = if data.is_deformable() && !data.indices.is_empty() {
            Some(self.create_deform(ctx, data)?)
        } else {
            None
        };
        // Rigid meshes mostly made of axis-aligned faces draw only the directions that can
        // face the camera (`facing`); their indices are uploaded sorted by direction.
        let (indices, facing) = match deform
            .is_none()
            .then(|| crate::facing::FacingGroups::build(&data.vertices, &data.indices))
            .flatten()
        {
            Some((sorted, groups)) => (std::borrow::Cow::Owned(sorted), Some(groups)),
            None => (std::borrow::Cow::Borrowed(data.indices.as_slice()), None),
        };
        let geometry = if data.indices.is_empty() {
            None
        } else {
            Some(self.upload_geometry(ctx, data, &indices, deform.is_none()))
        };
        Ok(self.insert_mesh(GpuMesh {
            geometry,
            index_count: if data.indices.is_empty() {
                0
            } else {
                index_count
            },
            aabb: data.aabb(),
            closed: data.is_closed(),
            deform,
            wire: None,
            wire_tried: false,
            facing,
        }))
    }

    /// Uploads a mesh's vertices and indices: into the shared pool when `pooled` (rigid
    /// meshes; [`crate::mesh_pool`]) and it has room, otherwise into buffers of its own.
    /// Rigid meshes also get their slim vertex stream (see [`SlimVertex`]).
    fn upload_geometry(
        &mut self,
        ctx: &GpuContext,
        data: &MeshData,
        index_data: &[u32],
        pooled: bool,
    ) -> Geometry {
        let counts = u32::try_from(data.vertices.len())
            .ok()
            .zip(u32::try_from(index_data.len()).ok());
        if pooled
            && let Some((vertices, indices)) = counts
            && let Some(slot) = self.mesh_pool.alloc(&ctx.device, vertices, indices)
            && let Some(page) = self.mesh_pool.page(slot.page)
        {
            // A recorded frame may still draw from a range a destroyed mesh left behind.
            self.before_queue_writes();
            ctx.queue.write_buffer(
                &page.vertex,
                u64::from(slot.base_vertex) * size_of::<Vertex>() as u64,
                bytemuck::cast_slice(&data.vertices),
            );
            ctx.queue.write_buffer(
                &page.slim,
                u64::from(slot.base_vertex) * SlimVertex::STRIDE,
                bytemuck::cast_slice(&SlimVertex::from_vertices(&data.vertices)),
            );
            ctx.queue.write_buffer(
                &page.index,
                u64::from(slot.first_index) * 4,
                bytemuck::cast_slice(index_data),
            );
            return Geometry::Pooled(slot);
        }
        Geometry::Own {
            slim: (pooled && !data.vertices.is_empty()).then(|| {
                ctx.device
                    .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("mesh slim vertices"),
                        contents: bytemuck::cast_slice(&SlimVertex::from_vertices(&data.vertices)),
                        usage: wgpu::BufferUsages::VERTEX,
                    })
            }),
            vertex: ctx
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("mesh vertices"),
                    contents: bytemuck::cast_slice(&data.vertices),
                    usage: wgpu::BufferUsages::VERTEX,
                }),
            index: ctx
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("mesh indices"),
                    contents: bytemuck::cast_slice(index_data),
                    // COPY_SRC: read back once to build the wireframe edge list.
                    usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_SRC,
                }),
        }
    }

    /// Uploads the skin stream and morph deltas of a deformable mesh.
    fn create_deform(&self, ctx: &GpuContext, data: &MeshData) -> Result<GpuDeform, RenderError> {
        let device = &ctx.device;
        let count = data.vertices.len();
        let targets = data.morph_targets.len();
        let limits = device.limits();
        let delta_bytes = (count as u64)
            .saturating_mul(targets as u64)
            .saturating_mul(32);
        if delta_bytes > limits.max_storage_buffer_binding_size
            || delta_bytes > limits.max_buffer_size
        {
            return Err(RenderError::LimitExceeded(format!(
                "{targets} morph targets of {count} vertices need {delta_bytes} bytes, \
                 more than the device allows in one storage buffer"
            )));
        }
        let skin_stream: Vec<SkinVertex> = data
            .skin
            .clone()
            .unwrap_or_else(|| vec![SkinVertex::default(); count]);
        let skin_stream = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("mesh skin stream"),
            contents: bytemuck::cast_slice(&skin_stream),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let group = if targets == 0 {
            self.empty_deform_group.clone()
        } else {
            // [vertex][target][position, normal] so the shader needs no vertex count.
            let mut deltas: Vec<[f32; 4]> = Vec::with_capacity(count * targets * 2);
            for v in 0..count {
                for t in &data.morph_targets {
                    let p = t.positions.get(v).copied().unwrap_or_default();
                    let n = t.normals.get(v).copied().unwrap_or_default();
                    deltas.push([p[0], p[1], p[2], 0.0]);
                    deltas.push([n[0], n[1], n[2], 0.0]);
                }
            }
            let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("morph deltas"),
                contents: bytemuck::cast_slice(&deltas),
                usage: wgpu::BufferUsages::STORAGE,
            });
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("morph delta group"),
                layout: &self.pipelines.deform_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: buffer.as_entire_binding(),
                }],
            })
        };
        let (joint_bounds, unbound) = data.joint_bounds();
        Ok(GpuDeform {
            skin_stream,
            group,
            skinned: data.skin.is_some(),
            morph_targets: targets as u32,
            joint_bounds,
            unbound,
            morph_extents: data
                .morph_targets
                .iter()
                .map(crate::mesh::MorphTarget::max_displacement)
                .collect(),
        })
    }

    fn insert_mesh(&mut self, mesh: GpuMesh) -> MeshHandle {
        let (index, generation) = self.meshes.insert(mesh);
        MeshHandle { index, generation }
    }

    /// Index count of a mesh (`None` for unknown handles; 0 for empty meshes).
    #[must_use]
    pub fn mesh_index_count(&self, mesh: MeshHandle) -> Option<u32> {
        Some(self.meshes.get(mesh.index, mesh.generation)?.index_count)
    }

    /// Local-space bounds of a mesh (`None` for unknown handles and empty meshes).
    #[must_use]
    pub fn mesh_bounds(&self, mesh: MeshHandle) -> Option<Aabb> {
        self.meshes.get(mesh.index, mesh.generation)?.aabb
    }

    /// Frees a mesh. Returns `false` if the handle was already invalid.
    pub fn destroy_mesh(&mut self, mesh: MeshHandle) -> bool {
        match self.meshes.remove(mesh.index, mesh.generation) {
            Some(removed) => {
                self.resource_epoch += 1;
                if let Some(Geometry::Pooled(slot)) = removed.geometry {
                    self.mesh_pool.free(slot);
                }
                true
            }
            None => false,
        }
    }

    /// Number of live meshes.
    #[must_use]
    pub fn mesh_count(&self) -> usize {
        self.meshes.len()
    }

    // ------------------------------------------------------------------------------------
    // Textures

    /// Decodes a PNG or JPEG image and uploads it with a full mip chain. `srgb` selects
    /// sRGB (color) or linear (data) sampling.
    pub fn create_texture_from_bytes(
        &mut self,
        ctx: &GpuContext,
        bytes: &[u8],
        srgb: bool,
    ) -> Result<TextureHandle, RenderError> {
        self.create_texture_from_bytes_with(ctx, bytes, &TextureOptions::new(srgb))
    }

    /// Decodes a PNG/JPEG and uploads it with `options` (colour space, largest edge,
    /// mipmaps; see [`TextureOptions`]).
    pub fn create_texture_from_bytes_with(
        &mut self,
        ctx: &GpuContext,
        bytes: &[u8],
        options: &TextureOptions,
    ) -> Result<TextureHandle, RenderError> {
        let image = decode_rgba8(bytes)?;
        self.create_texture_image_with(ctx, image, options)
    }

    /// Uploads a decoded image with `options`, downscaling it first when it is larger than
    /// [`TextureOptions::max_size`] (see [`crate::texture_options::fit_image`]).
    pub fn create_texture_image_with(
        &mut self,
        ctx: &GpuContext,
        image: Rgba8Image,
        options: &TextureOptions,
    ) -> Result<TextureHandle, RenderError> {
        let image = crate::texture_options::fit_image(image, options);
        self.upload_texture(
            ctx,
            image.width,
            image.height,
            &image.pixels,
            options.srgb,
            options.mipmaps,
        )
    }

    /// Whether block-compressed textures ([`crate::texture_compress`]) can be uploaded:
    /// the device supports BC formats and compression was not turned off with
    /// [`Self::set_block_compression`]. Hosts upload RGBA8 otherwise.
    #[must_use]
    pub fn block_compression(&self) -> bool {
        self.block_compression
    }

    /// Turns the use of block-compressed textures off (`false`: every texture, including
    /// the compressed images of glTF models, uploads as RGBA8) or back on where the device
    /// supports it. Already uploaded textures are not changed.
    pub fn set_block_compression(&mut self, ctx: &GpuContext, on: bool) {
        self.block_compression = on
            && ctx
                .device
                .features()
                .contains(wgpu::Features::TEXTURE_COMPRESSION_BC);
    }

    /// Uploads a block-compressed texture with its mip levels.
    ///
    /// # Errors
    /// Block compression is unavailable ([`Self::block_compression`]), the texture's levels
    /// do not match its size, or it exceeds the device limits.
    pub fn create_compressed_texture(
        &mut self,
        ctx: &GpuContext,
        texture: &crate::texture_compress::CompressedTexture,
    ) -> Result<TextureHandle, RenderError> {
        if !self.block_compression {
            return Err(RenderError::InvalidInput(
                "block-compressed textures are not available on this device".into(),
            ));
        }
        let texture =
            gpu_util::upload_compressed(&ctx.device, &ctx.queue, texture, "user texture")?;
        let (index, generation) = self.textures.insert(texture);
        Ok(TextureHandle { index, generation })
    }

    /// Uploads tightly packed RGBA8 pixels with a full mip chain.
    pub fn create_texture_rgba8(
        &mut self,
        ctx: &GpuContext,
        width: u32,
        height: u32,
        pixels: &[u8],
        srgb: bool,
    ) -> Result<TextureHandle, RenderError> {
        self.upload_texture(ctx, width, height, pixels, srgb, true)
    }

    fn upload_texture(
        &mut self,
        ctx: &GpuContext,
        width: u32,
        height: u32,
        pixels: &[u8],
        srgb: bool,
        mipmaps: bool,
    ) -> Result<TextureHandle, RenderError> {
        let texture = gpu_util::upload_rgba8(
            &ctx.device,
            &ctx.queue,
            &mut self.mipgen,
            width,
            height,
            pixels,
            srgb,
            mipmaps,
            "user texture",
        )?;
        let (index, generation) = self.textures.insert(texture);
        Ok(TextureHandle { index, generation })
    }

    /// Frees a texture. Materials still referencing it fall back to defaults.
    pub fn destroy_texture(&mut self, texture: TextureHandle) -> bool {
        let removed = self
            .textures
            .remove(texture.index, texture.generation)
            .is_some();
        if removed {
            self.resource_epoch += 1;
            self.material_groups
                .retain(|key, _| !key.uses_texture(texture));
            self.material_epoch += 1;
            self.particles.forget_texture(texture);
        }
        removed
    }

    /// Size in pixels of a texture (`None` for unknown handles).
    #[must_use]
    pub fn texture_size(&self, texture: TextureHandle) -> Option<(u32, u32)> {
        self.textures
            .get(texture.index, texture.generation)
            .map(|t| (t.texture.width(), t.texture.height()))
    }

    /// Mip levels of a texture (`None` for unknown handles): 1 for textures uploaded without
    /// mipmaps.
    #[must_use]
    pub fn texture_mip_levels(&self, texture: TextureHandle) -> Option<u32> {
        self.textures
            .get(texture.index, texture.generation)
            .map(|t| t.texture.mip_level_count())
    }

    /// Storage format of a texture (`None` for unknown handles): RGBA8 or a
    /// block-compressed format.
    #[must_use]
    pub fn texture_format(&self, texture: TextureHandle) -> Option<wgpu::TextureFormat> {
        self.textures
            .get(texture.index, texture.generation)
            .map(|t| t.texture.format())
    }

    /// Number of live textures.
    #[must_use]
    pub fn texture_count(&self) -> usize {
        self.textures.len()
    }

    // ------------------------------------------------------------------------------------
    // glTF

    /// Imports a glTF/GLB document: uploads meshes and textures and returns the node
    /// hierarchy with per-primitive materials. External files are requested through
    /// `loader` (relative URI -> bytes). On error nothing stays allocated.
    pub fn import_gltf(
        &mut self,
        ctx: &GpuContext,
        bytes: &[u8],
        loader: &dyn Fn(&str) -> Option<Vec<u8>>,
    ) -> Result<ImportedModel, RenderError> {
        let scene = parse_gltf(bytes, loader)?;
        self.import_parsed_gltf(ctx, &scene)
    }

    /// Uploads a glTF document already parsed with
    /// [`crate::gltf_import::parse_gltf`] (which can run on another thread:
    /// loaders decode models off the main thread and only upload here). On
    /// error nothing stays allocated.
    pub fn import_parsed_gltf(
        &mut self,
        ctx: &GpuContext,
        scene: &crate::gltf_import::GltfScene,
    ) -> Result<ImportedModel, RenderError> {
        let mut model = ImportedModel::default();
        let result = self.upload_gltf(ctx, scene, &mut model);
        if let Err(e) = result {
            for mesh in model.meshes.drain(..) {
                self.destroy_mesh(mesh);
            }
            for texture in model.textures.drain(..) {
                self.destroy_texture(texture);
            }
            return Err(e);
        }
        Ok(model)
    }

    fn upload_gltf(
        &mut self,
        ctx: &GpuContext,
        scene: &crate::gltf_import::GltfScene,
        model: &mut ImportedModel,
    ) -> Result<(), RenderError> {
        for tex in &scene.textures {
            let handle = match &tex.compressed {
                Some(compressed) if self.block_compression => {
                    self.create_compressed_texture(ctx, compressed)?
                }
                _ => self.upload_texture(
                    ctx,
                    tex.image.width,
                    tex.image.height,
                    &tex.image.pixels,
                    tex.srgb,
                    tex.mipmaps,
                )?,
            };
            model.textures.push(handle);
        }
        let to_params = |m: &GltfMaterial, textures: &[TextureHandle]| MaterialParams {
            base_color: m.base_color,
            metallic: m.metallic,
            roughness: m.roughness,
            emissive: m.emissive,
            emissive_strength: m.emissive_strength,
            normal_scale: m.normal_scale,
            occlusion_strength: m.occlusion_strength,
            base_color_texture: m.base_color_texture.and_then(|i| textures.get(i).copied()),
            metallic_roughness_texture: m
                .metallic_roughness_texture
                .and_then(|i| textures.get(i).copied()),
            normal_texture: m.normal_texture.and_then(|i| textures.get(i).copied()),
            occlusion_texture: m.occlusion_texture.and_then(|i| textures.get(i).copied()),
            emissive_texture: m.emissive_texture.and_then(|i| textures.get(i).copied()),
            double_sided: m.double_sided,
            alpha_mode: m.alpha_mode,
            uv_transforms: m.uv_transforms,
            uv_transform: crate::frame::UvTransform::IDENTITY,
            sampler: crate::frame::SamplerOptions::default(),
            texture_samplers: m.samplers.map(Some),
            stylized: crate::effects::StylizedShading::default(),
            layers: m.layers,
            atlas: None,
            custom: None,
        };
        let default_material = to_params(&GltfMaterial::default(), &[]);
        let materials: Vec<MaterialParams> = scene
            .materials
            .iter()
            .map(|m| to_params(m, &model.textures))
            .collect();
        let mut mesh_primitives: Vec<Vec<(MeshHandle, MaterialParams)>> = Vec::new();
        let mut mesh_materials: Vec<Vec<Option<usize>>> = Vec::new();
        for primitives in &scene.meshes {
            let mut list = Vec::new();
            let mut indices = Vec::new();
            for p in primitives {
                let handle = self.try_create_mesh(ctx, &p.mesh)?;
                model.meshes.push(handle);
                let index = p.material.filter(|i| *i < materials.len());
                let material = index.map_or(default_material, |i| materials[i]);
                list.push((handle, material));
                indices.push(index);
            }
            mesh_primitives.push(list);
            mesh_materials.push(indices);
        }
        model.nodes = scene
            .nodes
            .iter()
            .map(|n| ImportedNode {
                name: n.name.clone(),
                parent: n.parent,
                translation: n.translation,
                rotation: n.rotation,
                scale: n.scale,
                primitives: n
                    .mesh
                    .and_then(|m| mesh_primitives.get(m).cloned())
                    .unwrap_or_default(),
                primitive_materials: n
                    .mesh
                    .and_then(|m| mesh_materials.get(m).cloned())
                    .unwrap_or_default(),
                skin: n.skin,
                weights: n.weights.clone(),
                visible: n.visible,
            })
            .collect();
        model.skins = scene.skins.clone();
        model.animations = scene.animations.clone();
        model.warnings = scene.warnings.clone();
        model.material_names = scene.materials.iter().map(|m| m.name.clone()).collect();
        Ok(())
    }

    // ------------------------------------------------------------------------------------
    // Environment

    /// Sets the environment from a Radiance `.hdr` equirectangular panorama, or restores the
    /// procedural gradient sky with `None`. Irradiance, specular prefiltering and the skybox
    /// cubemap are computed on the GPU. On error the previous environment stays active.
    pub fn set_environment_hdr(
        &mut self,
        ctx: &GpuContext,
        hdr_bytes: Option<&[u8]>,
    ) -> Result<(), RenderError> {
        self.set_environment_hdr_with_options(ctx, hdr_bytes, &EnvironmentOptions::default())
    }

    /// [`Self::set_environment_hdr`] with processing options (e.g. sun clamping).
    pub fn set_environment_hdr_with_options(
        &mut self,
        ctx: &GpuContext,
        hdr_bytes: Option<&[u8]>,
        options: &EnvironmentOptions,
    ) -> Result<(), RenderError> {
        let image = match hdr_bytes {
            Some(bytes) => decode_hdr(bytes)?,
            None => {
                ProceduralSky::default().to_equirect(PROCEDURAL_SKY_SIZE.0, PROCEDURAL_SKY_SIZE.1)
            }
        };
        self.set_environment_image(ctx, &image, options)
    }

    /// Sets the environment from a procedural gradient sky with custom colors.
    pub fn set_environment_procedural(
        &mut self,
        ctx: &GpuContext,
        sky: &ProceduralSky,
    ) -> Result<(), RenderError> {
        let image = sky.to_equirect(PROCEDURAL_SKY_SIZE.0, PROCEDURAL_SKY_SIZE.1);
        self.set_environment_image(ctx, &image, &EnvironmentOptions::default())
    }

    /// Sets the environment from an already decoded linear RGBA32F equirectangular image.
    pub fn set_environment_image(
        &mut self,
        ctx: &GpuContext,
        image: &RgbaF32Image,
        options: &EnvironmentOptions,
    ) -> Result<(), RenderError> {
        let env = self.filter_environment(ctx, image, options)?;
        self.set_filtered_environment(&env);
        Ok(())
    }

    /// Filters an equirectangular radiance image for image-based lighting without making it
    /// the current environment (keep it and switch with [`Self::set_filtered_environment`]).
    ///
    /// # Errors
    /// The image is empty, malformed or larger than the device allows.
    pub fn filter_environment(
        &self,
        ctx: &GpuContext,
        image: &RgbaF32Image,
        options: &EnvironmentOptions,
    ) -> Result<FilteredEnvironment, RenderError> {
        self.before_queue_writes();
        let env = self.ibl.generate(&ctx.device, &ctx.queue, image, options)?;
        Ok(FilteredEnvironment::new(env, &ctx.device, image.width))
    }

    /// Lights the scene with an environment filtered earlier (by this renderer or an
    /// [`crate::EnvironmentFilter`] on the same device): no GPU work, only the bind groups
    /// are rebuilt.
    pub fn set_filtered_environment(&mut self, env: &FilteredEnvironment) {
        self.environment = env.env.clone();
        self.lighting_group = None;
        self.sky_group = None;
    }

    // ------------------------------------------------------------------------------------
    // Rendering

    /// Renders `frame` into `target`, which must be a `width` x `height` view of a texture
    /// with [`Self::output_format`] and `RENDER_ATTACHMENT` usage. Size-dependent resources
    /// are recreated when the size changes. Commands are submitted before returning.
    /// Zero-sized or oversized (beyond the device texture limit) requests are skipped.
    pub fn render(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        target: &wgpu::TextureView,
        width: u32,
        height: u32,
    ) {
        self.render_with_format(ctx, frame, target, self.output_format, width, height);
    }

    /// Like [`Self::render`] for a target of a different color `format` than the one the
    /// renderer was created with (pipelines for new formats are created on first use).
    pub fn render_with_format(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        target: &wgpu::TextureView,
        format: wgpu::TextureFormat,
        width: u32,
        height: u32,
    ) {
        let Some(prepared) = self.prepare_with_format(ctx, frame, format, width, height) else {
            return;
        };
        let encoder = self.record(ctx, prepared, target);
        let submit = std::time::Instant::now();
        ctx.queue.submit([encoder.finish()]);
        self.frame_submitted(submit, submit.elapsed());
    }

    /// The first half of [`Self::render`] for callers that submit frames themselves (the
    /// player submits on a render thread): culling, batching, shadow planning and all
    /// buffer uploads of a `width` x `height` frame. `None` when nothing is drawn (zero or
    /// oversized target). [`Self::record`] then records it into the target, which does not
    /// have to be known (acquired) until then.
    ///
    /// The uploads are the first queue writes of the frame; the [queue
    /// gate](Self::set_queue_gate) is called right before them.
    ///
    /// With a [render scale](Self::set_render_scale) other than 1 the frame is planned at the
    /// scaled size; `width` x `height` stays the size of the target given to [`Self::record`].
    pub fn prepare(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        width: u32,
        height: u32,
    ) -> Option<PreparedFrame> {
        let max = ctx.device.limits().max_texture_dimension_2d;
        let scaled = scaled_size(width, height, self.render_scale, max);
        if scaled == (width, height) || width == 0 || height == 0 {
            if self.scaled_output.take().is_some() {
                log::debug!("render scale off: intermediate target released");
            }
            return self.prepare_with_format(ctx, frame, self.output_format, width, height);
        }
        let mut prepared =
            self.prepare_with_format(ctx, frame, self.output_format, scaled.0, scaled.1)?;
        prepared.scaled = Some((scaled, (width, height)));
        Some(prepared)
    }

    /// Renders live frames ([`Self::prepare`] / [`Self::record`]) at `scale` times the output
    /// size per side and resamples them to it (see the `scale` module docs): below 1 to
    /// save GPU time, above 1 to supersample. Clamped to
    /// [`MIN_RENDER_SCALE`]..=[`MAX_RENDER_SCALE`]; non-finite values mean 1. Screenshots,
    /// probe captures and bakes are not scaled.
    pub fn set_render_scale(&mut self, scale: f32) {
        self.render_scale = clamp_render_scale(scale);
    }

    /// The render scale set with [`Self::set_render_scale`] (1 by default).
    #[must_use]
    pub fn render_scale(&self) -> f32 {
        self.render_scale
    }

    fn prepare_with_format(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        format: wgpu::TextureFormat,
        width: u32,
        height: u32,
    ) -> Option<PreparedFrame> {
        if width == 0 || height == 0 {
            return None;
        }
        let max = ctx.device.limits().max_texture_dimension_2d;
        if width > max || height > max {
            log::error!(
                "render: {width}x{height} exceeds the device maximum texture size {max}; frame skipped"
            );
            return None;
        }
        let plan = self.plan_frame(ctx, frame, format, width, height);
        self.plan_generation = self.plan_generation.wrapping_add(1);
        Some(PreparedFrame {
            plan: Box::new(plan),
            generation: self.plan_generation,
            scaled: None,
        })
    }

    /// The scene depth of the last frame recorded: single-sample `Depth32Float` (resolved
    /// when MSAA is on), reverse Z (1 at the near plane, 0 at infinity), the frame's size.
    /// Overlays drawn after the frame read it to hide what scene geometry covers
    /// (depth-tested world-space UI). `None` before the first frame.
    pub fn scene_depth(&self) -> Option<&wgpu::TextureView> {
        self.targets.as_ref().map(|t| &t.depth_view)
    }

    /// Records a [prepared](Self::prepare) frame into `target`, a view of the prepared size
    /// and the output format, and returns the commands for the caller to submit. Submit
    /// them before the next frame's uploads (see [`Self::set_queue_gate`]), then call
    /// [`Self::frame_submitted`].
    ///
    /// Only the most recently prepared frame can be recorded: an older one (another frame
    /// was prepared or rendered since) records nothing.
    pub fn record(
        &mut self,
        ctx: &GpuContext,
        prepared: PreparedFrame,
        target: &wgpu::TextureView,
    ) -> wgpu::CommandEncoder {
        let mut encoder = ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("ember frame"),
            });
        if prepared.generation != self.plan_generation || !self.unrecorded_plan {
            log::warn!("render: a stale prepared frame was not recorded");
            return encoder;
        }
        let Some((size, output)) = prepared.scaled else {
            self.record_plan(ctx, &mut encoder, &prepared.plan, target);
            return encoder;
        };
        let format = self.output_format;
        let reuse = self
            .scaled_output
            .as_ref()
            .is_some_and(|o| o.size == size && o.format == format);
        if !reuse {
            self.scaled_output = Some(scale::ScaledOutput::new(
                &ctx.device,
                &self.pipelines.fxaa_layout,
                &self.samplers.linear_clamp,
                size,
                format,
            ));
        }
        let Some(scaled) = self.scaled_output.take() else {
            return encoder;
        };
        self.record_plan(ctx, &mut encoder, &prepared.plan, &scaled.view);
        // Fewer pixels than the output: upscale; more: downscale (supersampling).
        let upscale =
            u64::from(size.0) * u64::from(size.1) < u64::from(output.0) * u64::from(output.1);
        self.record_resample(&mut encoder, &prepared.plan, &scaled, target, upscale);
        self.scaled_output = Some(scaled);
        encoder
    }

    /// Sets a hook called before the renderer writes to the GPU queue (uploads, captures,
    /// environment and LUT changes). Queue writes take effect before any command buffer
    /// submitted after them, so a host that submits a recorded frame later, on another
    /// thread, installs a gate that blocks until that frame is submitted; everything the
    /// renderer does before its first write (culling, batching, shadow planning) then
    /// overlaps the submission. Creating new meshes and textures is not gated: nothing
    /// recorded uses them yet.
    pub fn set_queue_gate(&mut self, gate: Option<QueueGate>) {
        self.queue_gate = GateSlot(gate);
    }

    /// Calls the [queue gate](Self::set_queue_gate), if any. Hosts call this before
    /// writing to the queue for resources the renderer's frames use (a HUD drawn into
    /// the same frame).
    pub fn before_queue_writes(&self) {
        if let Some(gate) = &self.queue_gate.0 {
            gate();
        }
    }

    /// Tells the renderer that the encoder of the last [`Self::record`] was submitted,
    /// which started at `start` and took `duration` (reported as `renderer: submit` in
    /// [`FrameStats::cpu`]). Starts reading back that frame's GPU timings.
    pub fn frame_submitted(&mut self, start: std::time::Instant, duration: std::time::Duration) {
        self.after_submit();
        if !self.capturing {
            self.cpu_timings.push(CpuTiming {
                name: "renderer: submit",
                start,
                duration,
            });
        }
    }

    /// Whether the depth prepass and shadow casters of opaque rigid meshes read the slim
    /// vertex stream ([`SlimVertex`]: position and normal, 20 bytes a vertex) instead of
    /// the whole vertex (64 bytes). On by default; switching it off draws the same image
    /// from the whole vertices, for comparisons and measurements.
    pub fn set_slim_vertex_streams(&mut self, enabled: bool) {
        self.slim_streams = enabled;
    }

    /// Whether the depth prepass and the opaque forward pass leave out the faces of a mesh
    /// that face away from the camera, by direction. Rigid meshes made mostly of faces
    /// perpendicular to an axis (voxel terrain, buildings) are uploaded with their
    /// triangles sorted into six directions; a single-sided draw of one then skips the
    /// directions the camera is behind instead of transforming their vertices only for
    /// the rasterizer to cull them. The image is the same. On by default; off for
    /// comparisons (`FrameStats::facing_culled_triangles` counts what it leaves out).
    pub fn set_facing_culling(&mut self, enabled: bool) {
        self.facing_culling = enabled;
    }

    /// What the last rendered frame cost: draw calls, triangles and (while
    /// GPU timing is on and the GPU supports timestamp queries) GPU time per
    /// pass group and of the passes inside them (shadow cascades, forward
    /// draw groups) of a recent frame. Probe captures are not counted.
    pub fn frame_stats(&self) -> FrameStats {
        let latest = self.gpu_timer.as_ref().and_then(stats::GpuTimer::latest);
        FrameStats {
            draw_calls: self.last_counts.0,
            triangles: self.last_counts.1,
            slim_draw_calls: self.last_counts.2,
            facing_culled_triangles: self.last_counts.3,
            gpu_passes: latest.map(|m| m.groups.clone()),
            gpu_details: latest.map(|m| m.details.clone()),
            gpu_draws: latest.and_then(|m| m.draws.clone()),
            cpu: self.cpu_timings.clone(),
            local_shadow_tiles: self.last_shadow_tiles.clone(),
            shadow_cascades_rendered: self.last_cascades_rendered,
        }
    }

    /// How many shadow passes this renderer rendered since it was created, probe captures
    /// and irradiance bakes included: sun cascades and local-light atlas tiles. Cascades
    /// and tiles whose light and casters did not change keep their depth and are not
    /// counted, so this shows what the shadow caches save.
    #[must_use]
    pub fn shadow_render_counts(&self) -> ShadowRenderCounts {
        self.shadow_renders
    }

    /// Turns GPU pass timing on or off from the next frame. It is off by
    /// default: timing writes timestamps, maps a readback buffer and polls
    /// the device every frame, which only a statistics display needs.
    pub fn set_gpu_timing(&mut self, timing: GpuTiming) {
        self.gpu_timing = timing;
    }

    /// The timing set with [`Self::set_gpu_timing`].
    pub fn gpu_timing(&self) -> GpuTiming {
        self.gpu_timing
    }

    /// Keeps GPU timing on for the next [`GPU_TIMING_LEASE_FRAMES`] frames
    /// (for one-off requests such as an RPC call), whatever
    /// [`Self::set_gpu_timing`] says.
    pub fn request_gpu_timing(&mut self) {
        self.timing_lease = GPU_TIMING_LEASE_FRAMES;
    }

    /// Times each opaque and transparent forward draw too (from the next
    /// frame, while GPU timing is on), reported by
    /// [`FrameStats::gpu_draws`] costliest first. Off by default: the
    /// timestamps around every draw perturb the GPU more than the pass
    /// group marks, and only devices that write timestamps inside passes
    /// can do it. See [`stats`](self) and `docs/renderer.md`.
    pub fn set_draw_timing(&mut self, on: bool) {
        self.draw_timing = on;
    }

    /// Whether draw timing was turned on with [`Self::set_draw_timing`].
    pub fn draw_timing(&self) -> bool {
        self.draw_timing
    }

    /// Keeps GPU timing and draw timing on for the next
    /// [`GPU_TIMING_LEASE_FRAMES`] frames (for one-off requests such as an
    /// RPC call).
    pub fn request_draw_timing(&mut self) {
        self.timing_lease = GPU_TIMING_LEASE_FRAMES;
        self.draw_lease = GPU_TIMING_LEASE_FRAMES;
    }

    /// Whether GPU timing is measuring now (asked for, and the device can).
    pub fn gpu_timing_active(&self) -> bool {
        self.gpu_timer.is_some()
    }

    /// Creates or drops the GPU timer to match what was asked for. Called
    /// once per (non-capture) frame.
    fn sync_gpu_timer(&mut self, ctx: &GpuContext) {
        let wanted = match (self.gpu_timing, self.timing_lease) {
            (GpuTiming::Off, 0) => GpuTiming::Off,
            (GpuTiming::Off, _) => GpuTiming::On,
            (t, _) => t,
        };
        self.timing_lease = self.timing_lease.saturating_sub(1);
        let draws = self.draw_timing || self.draw_lease > 0;
        self.draw_lease = self.draw_lease.saturating_sub(1);
        if wanted == GpuTiming::Off {
            self.gpu_timer = None;
            return;
        }
        let at_passes = wanted == GpuTiming::PassBoundaries
            || !ctx
                .device
                .features()
                .contains(wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS);
        let matches = self
            .gpu_timer
            .as_ref()
            .is_some_and(|t| t.times_at_passes() == at_passes && t.draws_wanted() == draws);
        if !matches {
            self.gpu_timer = stats::GpuTimer::new(ctx, wanted, draws);
        }
    }

    /// The `timestamp_writes` of a render pass of the frame being encoded:
    /// where the device takes timestamps only at pass boundaries, each pass
    /// records when it begins and ends (`stats::GpuTimer::render_pass_writes`);
    /// `None` otherwise, and while capturing probes.
    pub(crate) fn pass_timestamps(&self) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        self.gpu_timer
            .as_ref()
            .filter(|_| !self.capturing)
            .and_then(stats::GpuTimer::render_pass_writes)
    }

    /// [`Self::pass_timestamps`] for a compute pass.
    pub(crate) fn compute_timestamps(&self) -> Option<wgpu::ComputePassTimestampWrites<'_>> {
        self.gpu_timer
            .as_ref()
            .filter(|_| !self.capturing)
            .and_then(stats::GpuTimer::compute_pass_writes)
    }

    /// Hands a submitted frame's timing buffers to the GPU for readback.
    fn after_submit(&mut self) {
        if let Some(t) = &mut self.gpu_timer {
            t.after_submit();
        }
        self.meter.after_submit();
    }

    /// Runs the exposure meter on every shaded frame, even with a fixed exposure, and reads
    /// it back asynchronously for [`Self::exposure_meter`] (an exposure readout and
    /// histogram in a tool). Costs one small compute dispatch and a 272-byte readback per
    /// frame; off by default.
    pub fn set_exposure_metering(&mut self, on: bool) {
        self.exposure_metering = on;
    }

    /// Whether the exposure meter runs on every frame ([`Self::set_exposure_metering`]).
    #[must_use]
    pub fn exposure_metering(&self) -> bool {
        self.exposure_metering
    }

    /// Whether drawing the same view again would still change the image: screen-space GI
    /// or temporal volumetric fog has not yet averaged enough frames since the view, the
    /// settings or the scene ([`Self::restart_settling`]) last changed, or eye adaptation
    /// has not arrived at its target. A host that draws only when something happens (a tool
    /// view that redraws on input) keeps drawing while this holds, so it never stops on a
    /// half-converged frame; a game drawing every frame can ignore it.
    #[must_use]
    pub fn settling(&self) -> bool {
        let adapting = self
            .settle
            .auto_exposure()
            .then(|| self.meter.latest())
            .flatten()
            .is_some_and(|m| {
                m.auto_exposure && (m.adapted_ev - m.target_ev).abs() > settle::ADAPTED_STOPS
            });
        self.settle.settling(adapting)
    }

    /// Tells [`Self::settling`] that the scene changed (an object moved, a light changed):
    /// the effects averaged over frames start converging again. View and settings
    /// changes are noticed without it.
    pub fn restart_settling(&mut self) {
        self.settle.restart();
    }

    /// What the exposure meter measured in a recent frame (a frame or two behind), while
    /// metering is on or auto exposure ran; `None` until a reading arrived.
    #[must_use]
    pub fn exposure_meter(&self) -> Option<&ExposureMeter> {
        self.meter.latest()
    }

    /// Waits for the exposure meter's readback in flight and returns the latest reading
    /// (tools and tests that render a frame and want its measurement at once).
    pub fn read_exposure_meter(&mut self, ctx: &GpuContext) -> Option<&ExposureMeter> {
        self.meter.collect(ctx, true);
        self.meter.latest()
    }

    /// Renders offscreen and reads the result back as tightly packed sRGB-encoded RGBA8
    /// (`width * height * 4` bytes, top row first).
    pub fn render_to_rgba(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, RenderError> {
        self.render_to_rgba_with_overlay(ctx, frame, width, height, &mut |_, _, _, _, _| {})
    }

    /// Like [`Self::render_to_rgba`], letting `overlay` encode extra passes
    /// (e.g. a 2D HUD) into the frame's color target before readback. The
    /// overlay receives the context, the frame's encoder, the target view,
    /// its format and the frame's [scene depth](Self::scene_depth); it must load (not
    /// clear) the existing contents.
    pub fn render_to_rgba_with_overlay(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        width: u32,
        height: u32,
        overlay: &mut dyn FnMut(
            &GpuContext,
            &mut wgpu::CommandEncoder,
            &wgpu::TextureView,
            wgpu::TextureFormat,
            Option<&wgpu::TextureView>,
        ),
    ) -> Result<Vec<u8>, RenderError> {
        self.before_queue_writes();
        if width == 0 || height == 0 {
            return Err(RenderError::InvalidInput(format!(
                "cannot render a {width}x{height} image"
            )));
        }
        let max = ctx.device.limits().max_texture_dimension_2d;
        if width > max || height > max {
            return Err(RenderError::LimitExceeded(format!(
                "{width}x{height} exceeds the device maximum of {max}"
            )));
        }
        if self
            .readback
            .as_ref()
            .is_none_or(|r| r.width != width || r.height != height)
        {
            self.readback = Some(Readback::new(&ctx.device, width, height));
        }
        let readback = self.readback.take().expect("readback target created above");
        if self.ssr_needs_history(ctx, frame, width, height) {
            // Screen-space reflections read the previous frame: a single image renders
            // one first so they are in it.
            let mut encoder = ctx
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("ember readback history frame"),
                });
            self.encode_frame(
                ctx,
                &mut encoder,
                frame,
                &readback.view,
                Readback::FORMAT,
                width,
                height,
            );
            ctx.queue.submit([encoder.finish()]);
        }
        let mut encoder = ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("ember readback frame"),
            });
        self.wait_for_shaders = true;
        self.encode_frame(
            ctx,
            &mut encoder,
            frame,
            &readback.view,
            Readback::FORMAT,
            width,
            height,
        );
        self.wait_for_shaders = false;
        let depth = self.scene_depth();
        overlay(ctx, &mut encoder, &readback.view, Readback::FORMAT, depth);
        encoder.copy_texture_to_buffer(
            readback.texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback.buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(readback.padded_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        ctx.queue.submit([encoder.finish()]);
        self.after_submit();
        let result = Self::read_buffer(ctx, &readback);
        self.readback = Some(readback);
        result
    }

    fn read_buffer(ctx: &GpuContext, readback: &Readback) -> Result<Vec<u8>, RenderError> {
        let (tx, rx) = mpsc::channel();
        readback
            .buffer
            .map_async(wgpu::MapMode::Read, .., move |result| {
                // The receiver only disappears if this function already returned.
                let _ = tx.send(result);
            });
        ctx.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| RenderError::Readback(e.to_string()))?;
        rx.recv()
            .map_err(|e| RenderError::Readback(e.to_string()))?
            .map_err(|e| RenderError::Readback(e.to_string()))?;
        let row = readback.width as usize * 4;
        let mut pixels = Vec::with_capacity(row * readback.height as usize);
        {
            let mapped = readback
                .buffer
                .get_mapped_range(..)
                .map_err(|e| RenderError::Readback(e.to_string()))?;
            for chunk in mapped
                .chunks(readback.padded_row as usize)
                .take(readback.height as usize)
            {
                pixels.extend_from_slice(&chunk[..row]);
            }
        }
        readback.buffer.unmap();
        Ok(pixels)
    }

    // ------------------------------------------------------------------------------------
    // Color grading LUT

    /// Sets the 3D color LUT applied by the tonemap pass (blended by
    /// [`crate::ColorGradingSettings::lut_strength`]), or removes it with `None`. A
    /// [`crate::lut::LutInput::Display`] LUT grades after the tone mapper, a
    /// [`crate::lut::LutInput::AcesCct`] (HDR) LUT replaces it.
    pub fn set_color_lut(&mut self, ctx: &GpuContext, lut: Option<&ColorLut>) {
        self.before_queue_writes();
        let info = lut.map(|l| {
            let (domain_min, domain_max) = l.domain();
            LutInfo {
                size: l.size(),
                domain_min,
                domain_max,
                input: l.input(),
            }
        });
        self.lut_view = Self::upload_lut(ctx, lut.unwrap_or(&ColorLut::identity(2)));
        self.lut = info;
        self.tonemap_group = None;
        self.tonemap_dof_group = None;
    }

    /// Sets the textures that shape lights: IES profiles of point and spot lights and
    /// cookies of spot lights and the primary sun ([`crate::ies`]). Lights refer to them
    /// by their index in `textures` ([`crate::LightTextureId`]); a light whose index is
    /// past the list is drawn without it. Replaces the previous set; at most
    /// [`MAX_LIGHT_TEXTURES`]. They are layers of the texture array that also holds the
    /// BRDF and area-light tables, so this costs one array allocation and upload (half a
    /// megabyte per texture), done only when the set changes.
    pub fn set_light_textures(
        &mut self,
        ctx: &GpuContext,
        textures: &[LightTexture],
    ) -> Result<(), RenderError> {
        if textures.len() > MAX_LIGHT_TEXTURES {
            return Err(RenderError::LimitExceeded(format!(
                "{} light textures (at most {MAX_LIGHT_TEXTURES})",
                textures.len()
            )));
        }
        self.lighting_group = None;
        if textures.is_empty() {
            self.light_textures = LightTextures::default();
            return Ok(());
        }
        let device = &ctx.device;
        let base = crate::ibl::BRDF_LUT_LAYERS;
        let size = crate::ies::LIGHT_TEXTURE_SIZE;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("brdf lut + light textures"),
            size: wgpu::Extent3d {
                width: size,
                height: size,
                depth_or_array_layers: base + textures.len() as u32,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: gpu_util::HDR_FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("light textures"),
        });
        encoder.copy_texture_to_texture(
            self.ibl.brdf_lut.as_image_copy(),
            texture.as_image_copy(),
            wgpu::Extent3d {
                width: size,
                height: size,
                depth_or_array_layers: base,
            },
        );
        ctx.queue.submit([encoder.finish()]);
        for (i, t) in textures.iter().enumerate() {
            let texels = match t {
                LightTexture::Profile(p) => p.texels(),
                LightTexture::Cookie(image) => crate::ies::cookie_texels(image),
            };
            ctx.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: 0,
                        y: 0,
                        z: base + i as u32,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                bytemuck::cast_slice(&texels),
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(size * 8),
                    rows_per_image: Some(size),
                },
                wgpu::Extent3d {
                    width: size,
                    height: size,
                    depth_or_array_layers: 1,
                },
            );
        }
        let view = texture.create_view(&wgpu::TextureViewDescriptor {
            label: Some("brdf lut + light textures"),
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        });
        self.light_textures = LightTextures {
            count: textures.len() as u32,
            view: Some(view),
        };
        Ok(())
    }

    /// How many light textures [`Self::set_light_textures`] holds.
    #[must_use]
    pub fn light_texture_count(&self) -> u32 {
        self.light_textures.count
    }

    /// Sets the lens dirt texture of the bloom (a texture made with this renderer, e.g.
    /// [`Self::create_texture_from_bytes`] in sRGB), stretched over the view and multiplying
    /// the glow by `1 + dirt × BloomSettings::dirt_intensity`; `None` removes it.
    pub fn set_lens_dirt(&mut self, dirt: Option<TextureHandle>) {
        if self.lens_dirt != dirt {
            self.lens_dirt = dirt;
            self.tonemap_group = None;
            self.tonemap_dof_group = None;
        }
    }

    /// Whether the depth-of-field targets exist. They are created the first time a frame
    /// uses the effect (a full-resolution HDR image and two small tile images) and then kept
    /// with the view's other size-dependent targets.
    #[must_use]
    pub fn depth_of_field_allocated(&self) -> bool {
        self.targets.as_ref().is_some_and(|t| t.dof.is_some())
    }

    /// Whether a color LUT is set.
    #[must_use]
    pub fn has_color_lut(&self) -> bool {
        self.lut.is_some()
    }

    /// Uploads the Tony McMapface LUT the first time a frame uses that tone mapper (the
    /// tonemap bind groups then pick it up).
    pub(super) fn ensure_tony_lut(&mut self, ctx: &GpuContext) {
        if self.tony_lut_view.is_some() {
            return;
        }
        let n = crate::lut::TONY_MC_MAPFACE_SIZE;
        let texture = ctx.device.create_texture_with_data(
            &ctx.queue,
            &wgpu::TextureDescriptor {
                label: Some("tony mc mapface lut"),
                size: wgpu::Extent3d {
                    width: n,
                    height: n,
                    depth_or_array_layers: n,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D3,
                format: wgpu::TextureFormat::Rgb9e5Ufloat,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            crate::lut::TONY_MC_MAPFACE_RGB9E5,
        );
        self.tony_lut_view = Some(texture.create_view(&wgpu::TextureViewDescriptor::default()));
        self.tonemap_group = None;
        self.tonemap_dof_group = None;
    }

    fn upload_lut(ctx: &GpuContext, lut: &ColorLut) -> wgpu::TextureView {
        let size = lut.size();
        let texture = ctx.device.create_texture_with_data(
            &ctx.queue,
            &wgpu::TextureDescriptor {
                label: Some("color grading lut"),
                size: wgpu::Extent3d {
                    width: size,
                    height: size,
                    depth_or_array_layers: size,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D3,
                format: wgpu::TextureFormat::Rgb10a2Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            bytemuck::cast_slice(&lut.packed_rgb10a2()),
        );
        texture.create_view(&wgpu::TextureViewDescriptor::default())
    }

    // ------------------------------------------------------------------------------------
    // Frame resources

    /// Largest MSAA sample count `<= requested` that the device supports for every
    /// multisampled target format (1 when none is).
    /// Compiles the pipelines nearly every lit frame needs (static and skinned meshes,
    /// their shadows, the sky) for `msaa` samples ahead of time: creating them costs the
    /// first frame that draws such meshes a second or more on some drivers, so a host
    /// warms them up while it shows something else (the editor does it on a worker
    /// thread while its window opens).
    pub fn warm_up_pipelines(&mut self, ctx: &GpuContext, msaa: u32) {
        let samples = self.supported_samples(ctx, msaa);
        for deformed in [false, true] {
            self.pipelines.ensure_mesh(&ctx.device, deformed, samples);
        }
    }

    fn supported_samples(&mut self, ctx: &GpuContext, requested: u32) -> u32 {
        if requested <= 1 {
            return 1;
        }
        let adapter_specific = ctx
            .device
            .features()
            .contains(wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES);
        let supported = |count: u32| {
            if !adapter_specific {
                // Without adapter-specific features WebGPU guarantees 4x for these formats.
                return count == 4;
            }
            [
                gpu_util::HDR_FORMAT,
                gpu_util::NORMAL_FORMAT,
                gpu_util::DEPTH_FORMAT,
            ]
            .iter()
            .all(|f| {
                ctx.adapter
                    .get_texture_format_features(*f)
                    .flags
                    .sample_count_supported(count)
            })
        };
        let chosen = [8, 4, 2]
            .into_iter()
            .filter(|&c| c <= requested)
            .find(|&c| supported(c))
            .unwrap_or(1);
        if chosen != requested && self.warned_msaa != Some(requested) {
            self.warned_msaa = Some(requested);
            log::warn!("{requested}x MSAA is not supported by this device; using {chosen}x");
        }
        chosen
    }

    fn ensure_targets(&mut self, device: &wgpu::Device, width: u32, height: u32, samples: u32) {
        if self
            .targets
            .as_ref()
            .is_some_and(|t| t.width == width && t.height == height && t.samples == samples)
        {
            return;
        }
        if samples > 1
            && self
                .msaa_resolve
                .as_ref()
                .is_none_or(|(s, _)| *s != samples)
        {
            self.msaa_resolve = Some((samples, self.pipelines.resolve_pipeline(device, samples)));
        }
        self.targets = Some(Targets::new(
            device,
            &self.pipelines,
            &self.samplers,
            &TargetBuffers {
                ssao: &self.ssao_buffer,
                bloom: &self.bloom_buffer,
                exposure_params: &self.exposure_params_buffer,
                exposure_state: &self.exposure_state_buffer,
            },
            (width, height),
            samples,
        ));
        self.lighting_group = None;
        self.tonemap_group = None;
        self.tonemap_dof_group = None;
    }

    fn ensure_shadow_map(&mut self, device: &wgpu::Device, resolution: u32, cascades: u32) {
        let resolution = resolution.min(device.limits().max_texture_dimension_2d);
        if self.shadow_map.resolution == resolution && self.shadow_map.cascades == cascades {
            return;
        }
        self.shadow_map = ShadowMap::new(device, resolution, cascades);
        self.cascade_cache = [None; MAX_CASCADES];
        self.lighting_group = None;
    }

    /// Makes the local shadow atlas `size` texels wide (1 when no tile is rendered).
    fn ensure_shadow_atlas(&mut self, device: &wgpu::Device, size: u32) {
        if self.shadow_atlas.size == size {
            return;
        }
        self.shadow_atlas = ShadowAtlas::new(device, size);
        self.shadow_cache.clear();
        self.lighting_group = None;
    }

    fn ensure_lighting_groups(&mut self, device: &wgpu::Device) {
        if self.lighting_group.is_none() {
            let targets = self
                .targets
                .as_ref()
                .expect("targets exist before lighting");

            self.lighting_group = Some(bind_group_with(
                device,
                "lighting bind group",
                &self.pipelines.lighting_layout,
                &[
                    self.lights_buffer.as_entire_binding(),
                    wgpu::BindingResource::TextureView(&self.shadow_map.array_view),
                    wgpu::BindingResource::Sampler(&self.samplers.shadow),
                    wgpu::BindingResource::TextureView(&self.environment.irradiance_view),
                    wgpu::BindingResource::TextureView(&self.environment.prefiltered_view),
                    wgpu::BindingResource::TextureView(
                        self.light_textures
                            .view
                            .as_ref()
                            .unwrap_or(&self.ibl.brdf_lut_view),
                    ),
                    wgpu::BindingResource::Sampler(&self.samplers.ibl),
                    // Screen-space GI takes the SSAO slot while it runs.
                    wgpu::BindingResource::TextureView(
                        targets
                            .fx
                            .as_ref()
                            .and_then(|f| f.ssgi.as_ref())
                            .map_or(&targets.ao_view, |g| &g.output),
                    ),
                    self.fog_buffer.as_entire_binding(),
                    wgpu::BindingResource::TextureView(&self.shadow_atlas.view),
                    self.probes_buffer.as_entire_binding(),
                    wgpu::BindingResource::TextureView(&self.probe_atlas.specular_view),
                    wgpu::BindingResource::TextureView(&self.probe_atlas.irradiance_view),
                    self.gi.uniform.as_entire_binding(),
                    self.gi.probe_binding().as_entire_binding(),
                    self.fx.uniform.as_entire_binding(),
                    wgpu::BindingResource::TextureView(self.fx.volume_view()),
                    targets
                        .fx
                        .as_ref()
                        .map_or(&self.fx.placeholder_depth, |f| &f.linear_depth)
                        .as_entire_binding(),
                    wgpu::BindingResource::TextureView(
                        targets
                            .fx
                            .as_ref()
                            .and_then(|f| f.history.as_ref())
                            .map_or(&self.black_view, |h| &h.view),
                    ),
                    self.fx.area.as_entire_binding(),
                ],
                &[
                    (
                        DECAL_BINDING,
                        wgpu::BindingResource::TextureView(self.decals.view()),
                    ),
                    (LIGHTMAP_BINDING, self.lightmaps.texels.as_entire_binding()),
                ],
            ));
        }
        if self.sky_group.is_none() {
            self.sky_group = Some(bind_group(
                device,
                "sky bind group",
                &self.pipelines.sky_layout,
                &[
                    wgpu::BindingResource::TextureView(&self.environment.env_view),
                    wgpu::BindingResource::Sampler(&self.samplers.ibl),
                    self.sky_buffer.as_entire_binding(),
                    self.fog_buffer.as_entire_binding(),
                    wgpu::BindingResource::TextureView(&self.environment.prefiltered_view),
                ],
            ));
        }
        let dof_missing = self.tonemap_dof_group.is_none()
            && self.targets.as_ref().is_some_and(|t| t.dof.is_some());
        if self.tonemap_group.is_none() || dof_missing {
            let targets = self.targets.as_ref().expect("targets exist before tonemap");
            let dirt = self
                .lens_dirt
                .and_then(|h| self.textures.get(h.index, h.generation))
                .map_or_else(|| self.black_view.clone(), |t| t.view.clone());
            let group = |label: &str, source: &wgpu::TextureView| {
                bind_group(
                    device,
                    label,
                    &self.pipelines.tonemap_layout,
                    &[
                        wgpu::BindingResource::TextureView(source),
                        wgpu::BindingResource::TextureView(targets.bloom_source(&self.black_view)),
                        wgpu::BindingResource::Sampler(&self.samplers.linear_clamp),
                        self.tonemap_buffer.as_entire_binding(),
                        wgpu::BindingResource::TextureView(&self.lut_view),
                        self.exposure_state_buffer.as_entire_binding(),
                        wgpu::BindingResource::TextureView(
                            self.tony_lut_view.as_ref().unwrap_or(&self.lut_view),
                        ),
                        wgpu::BindingResource::TextureView(&dirt),
                    ],
                )
            };
            self.tonemap_group = Some(group("tonemap bind group", &targets.hdr_view));
            self.tonemap_dof_group = targets
                .dof
                .as_ref()
                .map(|dof| group("tonemap (dof) bind group", &dof.view));
        }
    }

    fn texture_view(
        &self,
        handle: Option<TextureHandle>,
        fallback: &GpuTexture,
    ) -> wgpu::TextureView {
        handle
            .and_then(|h| self.textures.get(h.index, h.generation))
            .map_or_else(|| fallback.view.clone(), |t| t.view.clone())
    }

    /// Creates the bind groups of the frame's materials that have none. Keys include UV
    /// transforms, so animated transforms would grow the cache without bound: it starts
    /// over when the frame's new groups would take it past [`MAX_MATERIAL_GROUPS`]
    /// (groups are recreated on demand), before any is created, so every group of the
    /// frame exists when it is encoded.
    ///
    /// `checked` is the scratch's record of the keys that already have groups (see
    /// `Scratch::materials_checked`): only the keys added since are looked up, so a frame
    /// that adds no material hashes none (a key is ~180 bytes; a level's 50 keys cost a
    /// capture face 15 µs).
    fn ensure_material_groups(
        &mut self,
        device: &wgpu::Device,
        keys: &[MaterialKey],
        uvs: &[UvTransformUniform],
        checked: &mut Option<(u64, usize)>,
    ) {
        let mut from = match *checked {
            Some((epoch, count)) if epoch == self.material_epoch && count <= keys.len() => count,
            _ => 0,
        };
        let missing = keys[from..]
            .iter()
            .filter(|k| !self.material_groups.contains_key(*k))
            .count();
        if missing > 0 && self.material_groups.len() + missing > MAX_MATERIAL_GROUPS {
            self.material_groups.clear();
            self.material_epoch += 1;
            from = 0;
        }
        for (key, uv) in keys.iter().zip(uvs).skip(from) {
            self.ensure_material_group(device, *key, uv);
        }
        *checked = Some((self.material_epoch, keys.len()));
    }

    fn ensure_material_group(
        &mut self,
        device: &wgpu::Device,
        key: MaterialKey,
        uv: &UvTransformUniform,
    ) {
        if self.material_groups.contains_key(&key) {
            return;
        }
        let t = key.textures;
        let views = [
            self.texture_view(t[0], &self.white),
            self.texture_view(t[1], &self.white),
            self.texture_view(t[2], &self.flat_normal),
            self.texture_view(t[3], &self.white),
            self.texture_view(t[4], &self.white),
        ];
        let samplers = key
            .slot_samplers()
            .map(|o| self.samplers.material(device, o));
        let shader_textures = key.shader_textures.map(|extra| {
            let sampler = self.samplers.material(
                device,
                crate::frame::SamplerOptions::from_bits(extra.sampler),
            );
            let views: [wgpu::TextureView; crate::custom_shader::MAX_SHADER_TEXTURES] =
                std::array::from_fn(|i| {
                    let fallback = if extra.normal & (1 << i) != 0 {
                        &self.flat_normal
                    } else {
                        &self.white
                    };
                    self.texture_view(extra.textures[i], fallback)
                });
            (sampler, views)
        });
        let uv_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("material uv transforms"),
            contents: bytemuck::bytes_of(uv),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let mut entries: Vec<wgpu::BindGroupEntry<'_>> = views
            .iter()
            .enumerate()
            .map(|(i, view)| wgpu::BindGroupEntry {
                binding: i as u32,
                resource: wgpu::BindingResource::TextureView(view),
            })
            .collect();
        entries.push(wgpu::BindGroupEntry {
            binding: 6,
            resource: uv_buffer.as_entire_binding(),
        });
        // Base colour's sampler at 5 (`s_material`), the other slots' at 11..=14.
        for (slot, sampler) in samplers.iter().enumerate() {
            entries.push(wgpu::BindGroupEntry {
                binding: if slot == 0 { 5 } else { 10 + slot as u32 },
                resource: wgpu::BindingResource::Sampler(sampler),
            });
        }
        // A custom shader's own textures (only for shaders bound with the textured layout,
        // which exists whenever such keys are made).
        let mut layout = &self.pipelines.material_layout;
        if let (Some((sampler, views)), Some(textured)) = (
            &shader_textures,
            self.pipelines.textured_material_layout.as_ref(),
        ) {
            layout = textured;
            entries.push(wgpu::BindGroupEntry {
                binding: crate::custom_shader::SHADER_TEXTURE_BINDING,
                resource: wgpu::BindingResource::Sampler(sampler),
            });
            for (i, view) in views.iter().enumerate() {
                entries.push(wgpu::BindGroupEntry {
                    binding: crate::custom_shader::SHADER_TEXTURE_BINDING + 1 + i as u32,
                    resource: wgpu::BindingResource::TextureView(view),
                });
            }
        }
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("material bind group"),
            layout,
            entries: &entries,
        });
        self.material_groups.insert(key, group);
    }
}

/// How many joint matrices and morph weights one frame may upload.
#[derive(Clone, Copy, Debug)]
struct DeformCapacity {
    joints: usize,
    weights: usize,
}

/// The buffers bound in the view bind group (group 0).
struct ViewBuffers<'a> {
    view: &'a wgpu::Buffer,
    draws: &'a wgpu::Buffer,
    instances: &'a wgpu::Buffer,
    joints: &'a wgpu::Buffer,
    morph_weights: &'a wgpu::Buffer,
    lightmap_uvs: &'a wgpu::Buffer,
}

/// Most textures [`Renderer::set_light_textures`] takes.
pub const MAX_LIGHT_TEXTURES: usize = 32;

/// A texture that shapes a light ([`Renderer::set_light_textures`]).
#[derive(Clone, Debug)]
pub enum LightTexture {
    /// An IES photometric profile (point and spot lights).
    Profile(crate::ies::IesProfile),
    /// A cookie image (spot lights and the primary sun), sRGB colour times alpha.
    Cookie(Rgba8Image),
}

/// The light texture array: the BRDF and LTC tables followed by the light textures.
#[derive(Debug, Default)]
struct LightTextures {
    /// Light textures in the array.
    count: u32,
    /// The array; `None` without light textures (the plain BRDF table is bound then).
    view: Option<wgpu::TextureView>,
}

/// Converts a linear color to the `Vec4` expected by [`MaterialParams::base_color`] from an
/// sRGB-encoded 8-bit color (convenience for UI color pickers).
#[must_use]
pub fn srgb_to_linear(rgba: [u8; 4]) -> Vec4 {
    let f = |c: u8| {
        let c = f32::from(c) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    Vec4::new(
        f(rgba[0]),
        f(rgba[1]),
        f(rgba[2]),
        f32::from(rgba[3]) / 255.0,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copied_palettes_render_like_the_frame_palettes() {
        let Ok(ctx) = GpuContext::new_headless() else {
            log::warn!("no GPU adapter: skipping");
            return;
        };
        let mut renderer = Renderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
        let arm = renderer.create_mesh(&ctx, &crate::samples::arm_mesh());
        // A crowd of arms (enough for the parallel culling), each bent its own way, their
        // palettes after an unused, invalid matrix.
        let mut joint_matrices = vec![JointMatrix::from_mat4(&Mat4::NAN)];
        let mut draws = Vec::new();
        for i in 0..300u32 {
            let at = Vec3::new((i % 20) as f32 - 10.0, (i / 20) as f32 * 2.0 - 15.0, 0.0);
            let offset = joint_matrices.len() as u32;
            let up = Mat4::from_translation(Vec3::Y * crate::samples::ARM_BONE_LENGTH);
            let bend = Mat4::from_rotation_z(i as f32 * 0.05 - 1.5);
            let j1 = up * bend;
            joint_matrices.extend(
                [
                    Mat4::IDENTITY,
                    j1 * Mat4::from_translation(-Vec3::Y * crate::samples::ARM_BONE_LENGTH),
                    j1 * up
                        * Mat4::from_translation(-2.0 * Vec3::Y * crate::samples::ARM_BONE_LENGTH),
                ]
                .map(JointMatrix::from),
            );
            draws.push(crate::frame::DrawItem {
                mesh: arm,
                material: MaterialParams::default(),
                transform: Mat4::from_translation(at),
                cast_shadows: true,
                single_sided_shadows: false,
                decal_layers: crate::frame::DEFAULT_DECAL_LAYERS,
                deform: Some(crate::frame::Deform {
                    joint_offset: offset,
                    joint_count: 3,
                    ..Default::default()
                }),
                fade: 0.0,
                lod: crate::frame::DrawLod::ALL,
                lightmap: None,
            });
        }
        let settings = crate::RenderSettings::default();
        let camera = crate::frame::CameraDesc::look_at(
            Vec3::new(0.0, 0.0, 40.0),
            Vec3::ZERO,
            0.9,
            0.1,
            200.0,
        );
        let frame = FrameDesc {
            draws: &draws,
            joint_matrices: &joint_matrices,
            ..FrameDesc::new(camera, &settings)
        };
        let given = renderer.render_to_rgba(&ctx, &frame, 96, 96).unwrap();
        renderer.copy_palettes = true;
        let copied = renderer.render_to_rgba(&ctx, &frame, 96, 96).unwrap();
        assert!(given.iter().any(|&c| c > 40), "the arms are visible");
        assert_eq!(given, copied);
    }

    #[test]
    fn patched_lists_match_sorted_lists() {
        let item = |mesh: usize, draw: u32| SortItem {
            double_sided: draw.is_multiple_of(3),
            mirrored: false,
            masked: draw.is_multiple_of(5),
            deformed: false,
            shader: 0,
            material: draw as usize % 4,
            mesh,
            draw,
            count: 1,
        };
        let mut all: Vec<SortItem> = (0..200).map(|d| item(d as usize % 7, d)).collect();
        sort_items(&mut all);
        // Remove some, append others, merge: the same as sorting the result.
        let removed: Vec<u32> = vec![0, 3, 77, 150, 199];
        let mut positions: Vec<usize> = removed
            .iter()
            .map(|&d| {
                let old = all.iter().find(|i| i.draw == d).unwrap();
                all.binary_search_by_key(&sort_key(old), sort_key).unwrap()
            })
            .collect();
        positions.sort_unstable();
        let mut patched = all.clone();
        remove_positions(&mut patched, &positions);
        let sorted = patched.len();
        patched.extend([item(9, 3), item(0, 500), item(3, 77), item(6, 1000)]);
        let mut tmp = Vec::new();
        merge_sorted_tail(&mut patched, sorted, &mut tmp);
        let mut expected: Vec<SortItem> = all
            .iter()
            .filter(|i| !removed.contains(&i.draw))
            .copied()
            .chain([item(9, 3), item(0, 500), item(3, 77), item(6, 1000)])
            .collect();
        sort_items(&mut expected);
        assert_eq!(patched, expected);
        // Edge cases: nothing to remove or add, everything removed.
        let mut same = expected.clone();
        remove_positions(&mut same, &[]);
        merge_sorted_tail(&mut same, expected.len(), &mut tmp);
        assert_eq!(same, expected);
        let every: Vec<usize> = (0..same.len()).collect();
        remove_positions(&mut same, &every);
        assert!(same.is_empty());
        same.extend([item(1, 4), item(0, 2)]);
        merge_sorted_tail(&mut same, 0, &mut tmp);
        let mut expected = vec![item(0, 2), item(1, 4)];
        sort_items(&mut expected);
        assert_eq!(same, expected);
    }

    #[test]
    fn caster_sets_are_order_independent_and_patchable() {
        let mut a = CasterSet::default();
        let mut b = CasterSet::default();
        for h in [1, 2, 3, 0xdead_beef] {
            a.apply(Some(h), true);
        }
        for h in [0xdead_beef, 3, 1, 2] {
            b.apply(Some(h), true);
        }
        assert_eq!(a.hash(), b.hash());
        assert!(a.hash().is_some());
        // Removing and adding back is the identity; a different caster is not.
        a.apply(Some(3), false);
        assert_ne!(a.hash(), b.hash());
        a.apply(Some(3), true);
        assert_eq!(a.hash(), b.hash());
        a.apply(Some(2), false);
        a.apply(Some(4), true);
        assert_ne!(a.hash(), b.hash());
        // One duplicate more is a different set.
        let mut c = b;
        c.apply(Some(1), true);
        assert_ne!(c.hash(), b.hash());
        // A volatile caster makes the set unhashable until it leaves.
        b.apply(None, true);
        assert_eq!(b.hash(), None);
        b.apply(None, false);
        assert!(b.hash().is_some());
    }

    #[test]
    fn world_transforms_follow_parents() {
        let node = |parent, t: Vec3| ImportedNode {
            name: String::new(),
            parent,
            translation: t,
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
            primitives: vec![],
            primitive_materials: vec![],
            skin: None,
            weights: vec![],
            visible: true,
        };
        // Child listed before its parent.
        let model = ImportedModel {
            nodes: vec![
                node(Some(1), Vec3::X),
                node(None, Vec3::Y),
                node(Some(0), Vec3::Z),
            ],
            ..ImportedModel::default()
        };
        let world = model.world_transforms();
        assert_eq!(world[1].w_axis.truncate(), Vec3::Y);
        assert_eq!(world[0].w_axis.truncate(), Vec3::new(1.0, 1.0, 0.0));
        assert_eq!(world[2].w_axis.truncate(), Vec3::new(1.0, 1.0, 1.0));
        assert_eq!(model.roots(), vec![1]);
    }

    #[test]
    fn public_types_are_thread_safe_and_hashable() {
        fn send_sync<T: Send + Sync>() {}
        fn handle<T: Copy + Eq + std::hash::Hash + std::fmt::Debug>() {}
        send_sync::<Renderer>();
        send_sync::<GpuContext>();
        send_sync::<crate::WindowSurface>();
        send_sync::<ImportedModel>();
        handle::<MeshHandle>();
        handle::<TextureHandle>();
    }

    fn chain(count: usize) -> ImportedModel {
        ImportedModel {
            nodes: (0..count)
                .map(|i| ImportedNode {
                    name: String::new(),
                    parent: i.checked_sub(1),
                    translation: Vec3::X,
                    rotation: Quat::IDENTITY,
                    scale: Vec3::ONE,
                    primitives: vec![],
                    primitive_materials: vec![],
                    skin: None,
                    weights: vec![],
                    visible: true,
                })
                .collect(),
            ..ImportedModel::default()
        }
    }

    #[test]
    fn world_transforms_handle_deep_reversed_and_cyclic_hierarchies() {
        // 200k-node chain: no recursion, linear time.
        let model = chain(200_000);
        let world = model.world_transforms();
        assert_eq!(world[199_999].w_axis.x, 200_000.0);
        // Reversed order: every node's parent comes after it.
        let mut reversed = chain(1000);
        reversed.nodes.reverse();
        for (i, node) in reversed.nodes.iter_mut().enumerate() {
            node.parent = (i + 1 < 1000).then_some(i + 1);
        }
        let world = reversed.world_transforms();
        assert_eq!(world[0].w_axis.x, 1000.0);
        assert_eq!(world[999].w_axis.x, 1.0);
        // A parent cycle (only possible through the public fields) falls back to local
        // transforms for the cycle; nodes hanging off the cycle stay relative to it.
        let mut cyclic = chain(4);
        cyclic.nodes[0].parent = Some(2);
        let world = cyclic.world_transforms();
        for w in &world[..3] {
            assert_eq!(w.w_axis.x, 1.0);
        }
        assert_eq!(world[3].w_axis.x, 2.0);
        // Out-of-range and self parents are treated as roots.
        let mut odd = chain(2);
        odd.nodes[0].parent = Some(99);
        odd.nodes[1].parent = Some(1);
        assert!(odd.world_transforms().iter().all(|w| w.w_axis.x == 1.0));
    }

    #[test]
    fn deformed_bounds_follow_joints_and_morphs() {
        let base = Aabb::new(Vec3::ZERO, Vec3::new(1.0, 2.0, 1.0));
        let joint_bounds = [
            (0u16, Aabb::new(Vec3::ZERO, Vec3::ONE)),
            (1u16, Aabb::new(Vec3::Y, Vec3::new(1.0, 2.0, 1.0))),
        ];
        let data = DeformBounds {
            joint_bounds: &joint_bounds,
            unbound: None,
        };
        let id = JointMatrix::IDENTITY;
        // Bind pose: the union of the joint boxes is the mesh box.
        assert_eq!(deformed_bounds(&data, base, &[id, id], Vec3::ZERO), base);
        // Joint 1 moved 10 units: its vertices' box moves along.
        let moved = JointMatrix::from_mat4(&Mat4::from_translation(Vec3::new(10.0, 0.0, 0.0)));
        let b = deformed_bounds(&data, base, &[id, moved], Vec3::ZERO);
        assert!(b.contains(Vec3::new(11.0, 2.0, 1.0)) && b.contains(Vec3::ZERO));
        // Morph weights grow the box by the weighted displacement (negative weights too).
        let grow = morph_growth(&[Vec3::new(0.5, 0.0, 0.0)], [-2.0].into_iter());
        let b = deformed_bounds(&data, base, &[], grow);
        assert_eq!(b.min.x, -1.0);
        assert_eq!(b.max.x, 2.0);
        // Joint indices beyond the palette use its last matrix; unbound vertices count.
        let data = DeformBounds {
            joint_bounds: &[(7, Aabb::new(Vec3::ZERO, Vec3::ONE))],
            unbound: Some(Aabb::new(Vec3::splat(-3.0), Vec3::splat(-3.0))),
        };
        let b = deformed_bounds(&data, base, &[id, moved], Vec3::ZERO);
        assert!(b.contains(Vec3::new(10.5, 0.5, 0.5)) && b.contains(Vec3::splat(-3.0)));
    }

    #[test]
    fn palette_rows_transform_boxes_like_the_matrix() {
        let m = Mat4::from_scale_rotation_translation(
            Vec3::new(-1.0, 2.0, 0.5),
            Quat::from_rotation_y(0.8) * Quat::from_rotation_x(-0.3),
            Vec3::new(3.0, -1.0, 7.0),
        );
        let b = Aabb::new(Vec3::new(-1.0, 0.0, 2.0), Vec3::new(0.5, 3.0, 2.5));
        let rows = transform_aabb(&b, &JointMatrix::from_mat4(&m));
        let full = b.transformed(&m);
        assert!(rows.min.abs_diff_eq(full.min, 1e-5) && rows.max.abs_diff_eq(full.max, 1e-5));
        let det = joint_determinant(&JointMatrix::from_mat4(&m));
        assert!((det - Mat3::from_mat4(m).determinant()).abs() < 1e-5);
        assert!(det < 0.0, "a mirroring joint");
    }

    #[test]
    fn srgb_conversion() {
        assert_eq!(
            srgb_to_linear([0, 0, 0, 255]),
            Vec4::new(0.0, 0.0, 0.0, 1.0)
        );
        assert_eq!(
            srgb_to_linear([255, 255, 255, 0]),
            Vec4::new(1.0, 1.0, 1.0, 0.0)
        );
        let mid = srgb_to_linear([188, 188, 188, 255]);
        assert!((mid.x - 0.5).abs() < 0.01);
    }
}
