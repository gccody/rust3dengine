//! Built-in components.
//!
//! Every component is plain data with `serde` support so it can be stored in
//! scene and prefab files, edited through the inspector and read or written
//! over the JSON-RPC control server. Runtime-only state (for example the
//! computed [`GlobalTransform`]) is not serialized.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use glam::{Affine3A, EulerRot, Mat3, Mat4, Quat, Vec2, Vec3, Vec4};
use serde::{Deserialize, Serialize};

use crate::EntityId;
use crate::audio::AudioRolloff;
use crate::lookdev::{
    ColorGradingSettings, DEFAULT_TEMPERATURE, MaterialOverrides, TextureFilter, TextureSamplers,
    TextureSampling, TextureTransforms, TextureWrap, UvTransform,
};
use crate::render_features::{DepthOfField, MaterialLayers, StylizedShading};

/// Human readable entity name.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Name(pub String);

/// Free-form tags used for gameplay queries (`world.find_by_tag`, `has_tag`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Tags(pub Vec<String>);

impl Tags {
    /// Returns `true` if `tag` is present.
    pub fn contains(&self, tag: &str) -> bool {
        self.0.iter().any(|t| t == tag)
    }
}

/// Local transform relative to the parent entity (or the world for roots).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Transform {
    /// Translation in parent space.
    pub translation: Vec3,
    /// Rotation in parent space.
    pub rotation: Quat,
    /// Non-uniform scale.
    pub scale: Vec3,
}

impl Default for Transform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Transform {
    /// The identity transform.
    pub const IDENTITY: Transform = Transform {
        translation: Vec3::ZERO,
        rotation: Quat::IDENTITY,
        scale: Vec3::ONE,
    };

    /// A transform positioned at `translation`.
    pub fn from_translation(translation: Vec3) -> Self {
        Self {
            translation,
            ..Self::IDENTITY
        }
    }

    /// Builder: sets the rotation.
    pub fn with_rotation(mut self, rotation: Quat) -> Self {
        self.rotation = rotation;
        self
    }

    /// Builder: sets the scale.
    pub fn with_scale(mut self, scale: Vec3) -> Self {
        self.scale = scale;
        self
    }

    /// Builder: rotates so that -Z points at `target` with the given `up`.
    pub fn looking_at(mut self, target: Vec3, up: Vec3) -> Self {
        self.rotation = look_rotation(target - self.translation, up).unwrap_or(self.rotation);
        self
    }

    /// Local-to-parent matrix.
    pub fn to_affine(&self) -> Affine3A {
        Affine3A::from_scale_rotation_translation(self.scale, self.rotation, self.translation)
    }

    /// Decomposes an affine matrix back into a transform.
    pub fn from_affine(affine: &Affine3A) -> Self {
        let (scale, rotation, translation) = affine.to_scale_rotation_translation();
        Self {
            translation,
            rotation: rotation.normalize(),
            scale,
        }
    }

    /// Unit vector pointing forward (-Z) in parent space.
    pub fn forward(&self) -> Vec3 {
        self.rotation * Vec3::NEG_Z
    }

    /// Unit vector pointing right (+X) in parent space.
    pub fn right(&self) -> Vec3 {
        self.rotation * Vec3::X
    }

    /// Unit vector pointing up (+Y) in parent space.
    pub fn up(&self) -> Vec3 {
        self.rotation * Vec3::Y
    }

    /// Euler angles in degrees (YXZ order: yaw, then pitch, then roll) of
    /// the rotation, as shown by the editor inspector.
    pub fn euler_degrees(&self) -> Vec3 {
        let (y, x, z) = self.rotation.to_euler(EulerRot::YXZ);
        Vec3::new(x.to_degrees(), y.to_degrees(), z.to_degrees())
    }

    /// Sets the rotation from inspector Euler angles in degrees (YXZ order).
    pub fn set_euler_degrees(&mut self, degrees: Vec3) {
        self.rotation = Quat::from_euler(
            EulerRot::YXZ,
            degrees.y.to_radians(),
            degrees.x.to_radians(),
            degrees.z.to_radians(),
        );
    }
}

/// Rotation whose -Z axis points along `forward` and whose +Y axis is as close
/// to `up` as possible. Returns `None` if `forward` is zero. If `forward` is
/// parallel to `up`, an alternative up axis is chosen.
pub fn look_rotation(forward: Vec3, up: Vec3) -> Option<Quat> {
    let f = forward.normalize_or_zero();
    if f == Vec3::ZERO {
        return None;
    }
    let mut right = f.cross(up);
    if right.length_squared() < 1e-10 {
        let alt = if f.y.abs() < 0.99 { Vec3::Y } else { Vec3::Z };
        right = f.cross(alt);
    }
    let right = right.normalize();
    let true_up = right.cross(f);
    Some(Quat::from_mat3(&Mat3::from_cols(right, true_up, -f)).normalize())
}

/// World-space transform computed from the hierarchy each frame. Not serialized.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlobalTransform(pub Affine3A);

impl Default for GlobalTransform {
    fn default() -> Self {
        Self(Affine3A::IDENTITY)
    }
}

impl GlobalTransform {
    /// World-space translation.
    pub fn translation(&self) -> Vec3 {
        self.0.translation.into()
    }

    /// Decomposed world transform.
    pub fn to_transform(&self) -> Transform {
        Transform::from_affine(&self.0)
    }

    /// World matrix.
    pub fn matrix(&self) -> Mat4 {
        Mat4::from(self.0)
    }
}

/// Parent link. The child's [`Transform`] is relative to this entity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Parent(pub EntityId);

/// Perspective or orthographic camera. The active camera is the first enabled one with
/// `primary = true` (or the first camera if none is primary).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Camera {
    /// Vertical field of view in degrees (perspective).
    pub fov_y_degrees: f32,
    /// Near clip plane distance.
    pub near: f32,
    /// Far clip plane distance.
    pub far: f32,
    /// Preferred camera for rendering the game view.
    pub primary: bool,
    /// Orthographic (parallel) projection instead of perspective.
    pub orthographic: bool,
    /// Orthographic size: half of the visible height in world units.
    pub ortho_size: f32,
    /// Exposure offset of this camera in stops, added to the scene's.
    pub exposure_compensation: f32,
    /// Replace the scene's color grading with `grading` when viewing through this camera.
    pub override_grading: bool,
    /// Per-camera color grading (used with `override_grading`).
    pub grading: ColorGradingSettings,
    /// Depth of field (lens blur outside the focus distance).
    pub depth_of_field: DepthOfField,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            fov_y_degrees: 60.0,
            near: 0.1,
            far: 500.0,
            primary: true,
            orthographic: false,
            ortho_size: 5.0,
            exposure_compensation: 0.0,
            override_grading: false,
            grading: ColorGradingSettings::default(),
            depth_of_field: DepthOfField::default(),
        }
    }
}

/// Built-in procedural mesh shapes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Primitive {
    /// Unit cube centred at the origin (extent -0.5..0.5).
    Cube,
    /// Sphere of radius 0.5.
    Sphere,
    /// 1x1 plane in XZ facing +Y.
    Plane,
    /// Cylinder of radius 0.5 and height 1.
    Cylinder,
    /// Capsule of radius 0.5 and total height 2.
    Capsule,
    /// Cone of radius 0.5 and height 1.
    Cone,
    /// Unit wedge (a ramp) centred at the origin: the bottom face at
    /// `y = -0.5`, a vertical back face at `z = +0.5`, and a slope rising
    /// from the bottom's front edge (`z = -0.5`) to the back face's top.
    Wedge,
}

impl Primitive {
    /// All primitives, in a stable order.
    pub const ALL: [Primitive; 7] = [
        Primitive::Cube,
        Primitive::Sphere,
        Primitive::Plane,
        Primitive::Cylinder,
        Primitive::Capsule,
        Primitive::Cone,
        Primitive::Wedge,
    ];
}

/// Where a renderable mesh comes from.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MeshSource {
    /// A procedural primitive.
    Primitive(Primitive),
    /// One node of a glTF/GLB asset (all of the node's primitives).
    Gltf {
        /// Project-relative asset path.
        path: String,
        /// Node index inside the glTF document.
        node: usize,
    },
    /// A polygon mesh stored in the scene itself (the editor's mesh edit
    /// mode makes and changes these; see [`crate::editable_mesh`]). Shared
    /// (`Arc`) so undo snapshots, colliders and copies do not duplicate it.
    Editable(std::sync::Arc<crate::editable_mesh::EditableMesh>),
    /// A triangle mesh made by code at run time (a script's
    /// `entity.set_mesh_data`; see [`crate::generated_mesh`]). Shared (`Arc`)
    /// and replaced, never changed, so caches keyed by the version see edits.
    Generated(std::sync::Arc<crate::generated_mesh::GeneratedMesh>),
}

impl MeshSource {
    /// The editable mesh, when this is one.
    pub fn editable(&self) -> Option<&crate::editable_mesh::EditableMesh> {
        match self {
            MeshSource::Editable(m) => Some(m),
            _ => None,
        }
    }

    /// The generated mesh, when this is one.
    pub fn generated(&self) -> Option<&crate::generated_mesh::GeneratedMesh> {
        match self {
            MeshSource::Generated(m) => Some(m),
            _ => None,
        }
    }
}

impl Default for MeshSource {
    fn default() -> Self {
        Self::Primitive(Primitive::Cube)
    }
}

/// How a material uses its alpha (`base_color.w` times the base color texture alpha).
///
/// Alpha is ignored unless the mode says otherwise, so lowering `base_color.w` on an
/// [`AlphaMode::Opaque`] material never makes it transparent by accident.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum AlphaMode {
    /// Fully opaque (alpha ignored).
    #[default]
    Opaque,
    /// Alpha test: fragments with alpha below the cutoff (`0..=1`) are discarded. Casts
    /// cut-out shadows.
    Mask(f32),
    /// Alpha blending (smoke, glass, ghosts, fading particles): drawn after opaque
    /// geometry, sorted back to front; casts no shadow.
    Blend,
}

impl AlphaMode {
    /// Default cutoff for [`AlphaMode::Mask`] (glTF's default).
    pub const DEFAULT_CUTOFF: f32 = 0.5;

    /// Short lowercase name: `"opaque"`, `"mask"` or `"blend"`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Opaque => "opaque",
            Self::Mask(_) => "mask",
            Self::Blend => "blend",
        }
    }
}

/// A texture atlas of `columns` x `rows` equal cells that a mesh's UVs address cell by cell,
/// so one face can repeat a cell's texture across it (a greedy-meshed voxel face of 5 x 3
/// blocks is one quad showing fifteen block textures).
///
/// A UV's whole part divided by [`TextureAtlas::SPAN`] (1024) picks the cell (`u` its
/// column, `v` its row, from the top left) and the rest is the position within it in
/// repeats: `u = column * 1024 + x`, `v = row * 1024 + y`, `x` and `y` from 0 to 1023
/// (split longer quads). At most 64 cells a side. Each repeat shows the cell
/// without its `inset` margin (the padding an atlas keeps around each texture so mipmaps
/// do not bleed between cells). The UV transforms do not apply to an atlas material.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextureAtlas {
    /// Cells across, at most 64 (0: no atlas, the UVs are plain texture coordinates).
    pub columns: u32,
    /// Cells down, at most 64 (0: no atlas).
    pub rows: u32,
    /// The margin around each cell's texture as a fraction of the cell (0 to 0.49): an atlas
    /// of 32-pixel cells holding 16-pixel textures has 0.25.
    pub inset: f32,
}

impl TextureAtlas {
    /// How far apart cells are in UV units (positions within a cell stay below it).
    pub const SPAN: f32 = 1024.0;

    /// Whether the material has no atlas (`columns` or `rows` is zero).
    pub fn is_off(&self) -> bool {
        self.columns == 0 || self.rows == 0
    }
}

/// PBR metallic-roughness material parameters.
///
/// For [`MeshSource::Gltf`] meshes the asset's own materials are used unless
/// `override_asset` is set; in that case `base_color` still tints the asset
/// material multiplicatively and `emissive` is added.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Material {
    /// Material instances: the `.material.ron` asset this material inherits every field
    /// it does not override from (see [`crate::material_instance`]). `None`: a standalone
    /// material. Only material assets use it. Not written when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// The fields (top-level names, such as `"roughness"`) a material instance sets itself;
    /// the others come from `parent`. Not written when empty.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub overrides: BTreeSet<String>,
    /// The parameters a parent material exposes to its instances, with display names and
    /// groups (like Unreal's material parameters): an instance's inspector lists these.
    /// Instances inherit the list from their parents. Empty: every standard field is a
    /// parameter. Not written when empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub parameters: Vec<crate::material_instance::MaterialParameter>,
    /// Linear RGBA base color (multiplied with the base color texture).
    pub base_color: Vec4,
    /// Metalness in `[0, 1]`.
    pub metallic: f32,
    /// Perceptual roughness in `[0, 1]`.
    pub roughness: f32,
    /// Linear emissive color.
    pub emissive: Vec3,
    /// Emissive multiplier (HDR).
    pub emissive_strength: f32,
    /// Strength of the normal map's tangent-space X/Y (1 = as authored).
    pub normal_scale: f32,
    /// Strength of the occlusion texture (0–1).
    pub occlusion_strength: f32,
    /// Optional base color texture (sRGB) asset path.
    pub base_color_texture: Option<String>,
    /// Optional metallic (B) / roughness (G) texture asset path.
    pub metallic_roughness_texture: Option<String>,
    /// Optional tangent-space normal map asset path.
    pub normal_texture: Option<String>,
    /// Optional ambient occlusion texture asset path.
    pub occlusion_texture: Option<String>,
    /// Optional emissive texture (sRGB) asset path.
    pub emissive_texture: Option<String>,
    /// Disable back-face culling.
    pub double_sided: bool,
    /// For glTF meshes: replace the asset material with this one.
    pub override_asset: bool,
    /// Opaque, alpha-tested or alpha-blended. For glTF meshes without `override_asset` a
    /// non-opaque mode replaces the asset's mode (so a model can be faded out).
    pub alpha_mode: AlphaMode,
    /// Material-wide UV tiling, offset and rotation (applied after the per-slot transforms).
    pub uv_transform: UvTransform,
    /// Per-texture-slot UV transforms.
    pub texture_transforms: TextureTransforms,
    /// Texture filtering.
    pub filter: TextureFilter,
    /// Texture wrapping along U.
    pub wrap_u: TextureWrap,
    /// Texture wrapping along V.
    pub wrap_v: TextureWrap,
    /// Texture slots with their own filter and wrap modes (the others use `filter`,
    /// `wrap_u` and `wrap_v`). Not written when empty, so materials without them keep
    /// their files unchanged.
    #[serde(skip_serializing_if = "TextureSamplers::is_empty")]
    pub texture_samplers: TextureSamplers,
    /// Toon bands, rim light and outlines (plain PBR by default).
    pub stylized: StylizedShading,
    /// Clearcoat, sheen and specular layers (none by default). Not written when they are
    /// the defaults, so materials without them keep their files unchanged.
    #[serde(skip_serializing_if = "MaterialLayers::is_default")]
    pub layers: MaterialLayers,
    /// The textures are an atlas of equal cells that the mesh's UVs address cell by cell,
    /// repeating within a cell (see [`TextureAtlas`]): one quad of a greedy-meshed voxel
    /// face shows a block texture per block. Off by default; not written when off.
    #[serde(skip_serializing_if = "TextureAtlas::is_off")]
    pub atlas: TextureAtlas,
    /// Custom material shader: `builtin:<id>` (a preset such as `builtin:dissolve`) or a
    /// project `.wgsl` file (see [`crate::material_shader`] and `docs/custom-shaders.md`).
    /// `None`: the built-in shading.
    pub shader: Option<String>,
    /// Values of the shader's `@param`s by name (each uses as many components as the
    /// parameter has; missing ones take the shader's defaults).
    pub shader_params: BTreeMap<String, Vec4>,
    /// Texture asset paths of the shader's `@texture`s by name (missing ones read the
    /// declared kind's fallback). Not written when empty, so materials without them keep
    /// their files unchanged.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub shader_textures: BTreeMap<String, String>,
}

impl Default for Material {
    fn default() -> Self {
        Self {
            parent: None,
            overrides: BTreeSet::new(),
            parameters: Vec::new(),
            base_color: Vec4::ONE,
            metallic: 0.0,
            roughness: 0.5,
            emissive: Vec3::ZERO,
            emissive_strength: 1.0,
            normal_scale: 1.0,
            occlusion_strength: 1.0,
            base_color_texture: None,
            metallic_roughness_texture: None,
            normal_texture: None,
            occlusion_texture: None,
            emissive_texture: None,
            double_sided: false,
            override_asset: false,
            alpha_mode: AlphaMode::Opaque,
            uv_transform: UvTransform::default(),
            texture_transforms: TextureTransforms::default(),
            filter: TextureFilter::Linear,
            wrap_u: TextureWrap::Repeat,
            wrap_v: TextureWrap::Repeat,
            texture_samplers: TextureSamplers::default(),
            stylized: StylizedShading::default(),
            layers: MaterialLayers::default(),
            atlas: TextureAtlas::default(),
            shader: None,
            shader_params: BTreeMap::new(),
            shader_textures: BTreeMap::new(),
        }
    }
}

impl Material {
    /// The material-wide filter and wrap modes (what slots without their own use).
    pub fn sampling(&self) -> TextureSampling {
        TextureSampling {
            filter: self.filter,
            wrap_u: self.wrap_u,
            wrap_v: self.wrap_v,
        }
    }

    /// The filter and wrap modes of each texture slot: its own, else the material's.
    pub fn slot_samplings(&self) -> [TextureSampling; 5] {
        let own = self.sampling();
        self.texture_samplers.slots().map(|s| s.unwrap_or(own))
    }

    /// A plain colored dielectric material.
    pub fn color(rgb: Vec3) -> Self {
        Self {
            base_color: rgb.extend(1.0),
            ..Self::default()
        }
    }

    /// Iterates over the texture paths referenced by the material.
    pub fn texture_paths(&self) -> impl Iterator<Item = &str> {
        [
            &self.base_color_texture,
            &self.metallic_roughness_texture,
            &self.normal_texture,
            &self.occlusion_texture,
            &self.emissive_texture,
        ]
        .into_iter()
        .filter_map(|p| p.as_deref())
    }
}

/// The decal layers of a mesh renderer that does not choose them
/// ([`MeshRenderer::decal_layers`]): layer 1.
pub const DEFAULT_DECAL_LAYERS: u8 = 1;

/// Renders a mesh with a material at the entity's global transform.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MeshRenderer {
    /// Mesh to draw.
    pub mesh: MeshSource,
    /// Material parameters.
    pub material: Material,
    /// Whether the mesh casts shadows (sun cascades and shadowed point/spot lights).
    pub cast_shadows: bool,
    /// Whether both faces of the mesh cast shadows (the default). Off: the faces turned
    /// away from the light cast none unless the material is double sided, so an
    /// open-topped mesh (a roof tile, a lampshade) lets light through its open side, like
    /// Godot's default shadow mode. Closed meshes cast the same shadow either way, and
    /// alpha-masked materials always cast from both faces.
    pub double_sided_shadows: bool,
    /// Decal layers the mesh is on (bit `i` = layer `i + 1`, eight layers): a decal paints
    /// it only when its [`crate::decal::Decal::cull_mask`] shares a layer. Layer 1 by
    /// default; 0 receives no decals (e.g. a car under its own blob shadow).
    pub decal_layers: u8,
    /// Whether the mesh is drawn at all.
    pub visible: bool,
    /// Dithered cross-fade, set at run time (scripts' `fade`; not saved): `0` draws the
    /// whole mesh; `t` in `(0, 1)` only the pixels whose screen-space dither value is below
    /// `t`, and `-t` the others, so a mesh fading in at `t` and one fading out at `-t`
    /// cover every pixel exactly once (swapping script-built levels of detail without a
    /// pop). Fading meshes render alpha-tested. Ignored on entities with a [`crate::Lod`]:
    /// their levels cross-fade on their own.
    #[serde(skip)]
    pub fade: f32,
    /// Optional `.material.ron` asset. When set (and loadable) it replaces `material`,
    /// except that `material.base_color` still tints it, `material.emissive ×
    /// emissive_strength` is added, and a non-opaque `material.alpha_mode` overrides the
    /// asset's (for fading). It also replaces a glTF mesh's own materials.
    pub material_asset: Option<String>,
    /// Material assets for the primitives of a glTF mesh node (the editor writes them when
    /// it extracts a model's materials or a material is dropped on a primitive). A loadable
    /// entry replaces its primitive's material and wins over `material_asset`; `None`, a
    /// missing entry or an unloadable file leaves the primitive to the other rules. Tinting
    /// by `material` works as for `material_asset`. Ignored for primitive meshes.
    ///
    /// An entry with a key in [`Self::material_slot_names`] belongs to the primitives
    /// whose glTF material has that key ([`material_slot_key`]: the material's name, or a
    /// generated key for unnamed and duplicate names), wherever they are, so the assignment
    /// survives a re-export that reorders the primitives, and also reaches the model's
    /// coarser LOD levels that have materials of their own (entries past the node's
    /// primitives). An entry without a key (scenes written before keys, or before unnamed
    /// materials had them) is addressed by the primitive's index. See
    /// [`Self::material_slot_for`].
    pub material_slots: Vec<Option<String>>,
    /// The glTF material slot key ([`material_slot_key`]) each entry of
    /// [`Self::material_slots`] was assigned for, in the same order; a missing or empty
    /// key addresses the entry by index.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub material_slot_names: Vec<String>,
    /// Per-parameter overrides applied on top of the resolved material (asset, slot, glTF
    /// or inline), keeping its textures. See [`MaterialOverrides`] and
    /// [`crate::lookdev::layer_material`].
    pub material_overrides: MaterialOverrides,
    /// Whether and how densely the mesh is lightmapped (static meshes only).
    #[serde(skip_serializing_if = "MeshLightmap::is_default")]
    pub lightmap: MeshLightmap,
    /// Vertex colours painted onto this instance (the editor's paint mode), replacing the
    /// mesh's own; see [`crate::vertex_paint`]. Skinned meshes ignore them.
    #[serde(skip_serializing_if = "crate::vertex_paint::VertexPaint::is_empty")]
    pub vertex_paint: crate::vertex_paint::VertexPaint,
}

/// A mesh's part in the scene's baked lightmaps (`docs/renderer.md`, "Baked lightmaps").
///
/// A lightmapped mesh is static: the bake gives it texels of its own holding the indirect
/// light that reaches it (sky, bounced light, emissive surfaces) and it blocks and bounces
/// light for the others. Moving it afterwards (or changing its mesh) makes its lightmap
/// stale: it then draws with the volumes' and sky's light until the next bake. Skinned and
/// morphed meshes are never lightmapped.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MeshLightmap {
    /// Takes part in lightmap bakes.
    pub enabled: bool,
    /// Multiplies the scene's texel density for this mesh (`0.01..=100`).
    pub scale: f32,
}

impl Default for MeshLightmap {
    fn default() -> Self {
        Self {
            enabled: false,
            scale: 1.0,
        }
    }
}

impl MeshLightmap {
    /// Whether these are the defaults (scenes do not write them then).
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The scale clamped to its range (non-finite: 1).
    #[must_use]
    pub fn sanitized_scale(&self) -> f32 {
        if self.scale.is_finite() {
            self.scale.clamp(0.01, 100.0)
        } else {
            1.0
        }
    }
}

impl Default for MeshRenderer {
    fn default() -> Self {
        Self {
            mesh: MeshSource::default(),
            material: Material::default(),
            cast_shadows: true,
            double_sided_shadows: true,
            decal_layers: DEFAULT_DECAL_LAYERS,
            visible: true,
            fade: 0.0,
            material_asset: None,
            material_slots: Vec::new(),
            material_slot_names: Vec::new(),
            material_overrides: MaterialOverrides::default(),
            lightmap: MeshLightmap::default(),
            vertex_paint: crate::vertex_paint::VertexPaint::default(),
        }
    }
}

impl MeshRenderer {
    /// Whether `other` draws the same as this mesh renderer apart from its
    /// [`Self::fade`] (a renderer can keep its draws and only change their fade).
    #[must_use]
    pub fn same_except_fade(&self, other: &Self) -> bool {
        // Destructured in full: a new field must be compared here too.
        let Self {
            mesh,
            material,
            cast_shadows,
            double_sided_shadows,
            decal_layers,
            visible,
            fade: _,
            material_asset,
            material_slots,
            material_slot_names,
            material_overrides,
            lightmap,
            vertex_paint,
        } = self;
        *mesh == other.mesh
            && *material == other.material
            && *cast_shadows == other.cast_shadows
            && *double_sided_shadows == other.double_sided_shadows
            && *decal_layers == other.decal_layers
            && *visible == other.visible
            && *material_asset == other.material_asset
            && *material_slots == other.material_slots
            && *material_slot_names == other.material_slot_names
            && *material_overrides == other.material_overrides
            && *lightmap == other.lightmap
            && *vertex_paint == other.vertex_paint
    }
}

/// The key that addresses glTF material `index` of a model in
/// [`MeshRenderer::material_slot_names`], from the model's material names in document
/// order (empty: `index` is out of range).
///
/// * A name that no other material of the model has is its own key.
/// * An unnamed material is keyed by its position among the model's unnamed materials:
///   `#0`, `#1`, ...
/// * A name shared by several materials is keyed by the material's position among them:
///   `#0:Metal`, `#1:Metal`, ...
///
/// So a slot stays with its material when a re-export reorders the primitives or the
/// meshes, and when other materials are added or removed; only reordering the unnamed (or
/// same-named) materials among themselves moves their slots. A generated key that happens
/// to be another material's name gets another leading `#` (`##0`) until it is not; the
/// generated keys are distinct from each other by construction (the ordinal ends at the
/// first `:`). Borrowed for names, allocated for generated keys.
pub fn material_slot_key<S: AsRef<str>>(names: &[S], index: usize) -> Cow<'_, str> {
    let Some(name) = names.get(index).map(AsRef::as_ref) else {
        return Cow::Borrowed("");
    };
    let mut same = names.iter().map(AsRef::as_ref).filter(|n| *n == name);
    if !name.is_empty() && same.nth(1).is_none() {
        return Cow::Borrowed(name);
    }
    let ordinal = names[..index].iter().filter(|n| n.as_ref() == name).count();
    let mut key = if name.is_empty() {
        format!("#{ordinal}")
    } else {
        format!("#{ordinal}:{name}")
    };
    while names.iter().any(|n| n.as_ref() == key) {
        key.insert(0, '#');
    }
    Cow::Owned(key)
}

/// Whether `key` is the [`material_slot_key`] of one of the model's materials (allocates
/// only for materials with generated keys).
pub fn is_material_slot_key<S: AsRef<str>>(names: &[S], key: &str) -> bool {
    !key.is_empty() && (0..names.len()).any(|m| material_slot_key(names, m) == key)
}

/// Which of a list of entries keyed by glTF material slot keys (`keys[j]` is entry `j`'s;
/// missing or empty: addressed by position) applies to a material with key `key` found at
/// position `index`: an entry with its key (the one at `index` first), else the entry at
/// `index` when it has no key or one that `is_material` no longer knows (a renamed
/// material), never one that belongs to another material. `len` is the number of entries;
/// the result may be past it. This is how [`MeshRenderer::material_slot_for`] finds slots
/// and how extracted materials remembered by glTF material are matched to a re-exported
/// model.
pub fn keyed_entry(
    keys: &[String],
    len: usize,
    index: Option<usize>,
    key: &str,
    is_material: impl Fn(&str) -> bool,
) -> Option<usize> {
    let key_of = |j: usize| keys.get(j).map_or("", String::as_str);
    if !key.is_empty() {
        if let Some(i) = index
            && key_of(i) == key
        {
            return Some(i);
        }
        if let Some(j) = (0..len.max(keys.len())).find(|&j| key_of(j) == key) {
            return Some(j);
        }
    }
    let i = index?;
    let own = key_of(i);
    (own.is_empty() || !is_material(own)).then_some(i)
}

/// [`material_slot_key`] of every material.
pub fn material_slot_keys<S: AsRef<str>>(names: &[S]) -> Vec<String> {
    (0..names.len())
        .map(|i| material_slot_key(names, i).into_owned())
        .collect()
}

impl MeshRenderer {
    /// A primitive with a material.
    pub fn primitive(primitive: Primitive, material: Material) -> Self {
        Self {
            mesh: MeshSource::Primitive(primitive),
            material,
            ..Self::default()
        }
    }

    /// The slot key of entry `j` of [`Self::material_slots`] (empty: addressed by index).
    fn slot_key(&self, j: usize) -> &str {
        self.material_slot_names.get(j).map_or("", String::as_str)
    }

    /// Which entry of [`Self::material_slots`] applies to a primitive whose glTF material
    /// has slot key `key` ([`material_slot_key`]; empty when it has none). `index` is the
    /// primitive's position in the mesh renderer's own node; for a primitive of a coarser
    /// LOD level it is the position of the own primitive with the same glTF material, if
    /// any. `is_material` tells whether a key belongs to a material of the model.
    ///
    /// An entry with the primitive's key wins (the one at `index` first); otherwise the
    /// entry at `index` applies when it has no key or a key the model no longer has (the
    /// material was renamed), never when it belongs to another material of the model. The
    /// result may be past the end of `material_slots` (no asset).
    pub fn material_slot_for(
        &self,
        index: Option<usize>,
        key: &str,
        is_material: impl Fn(&str) -> bool,
    ) -> Option<usize> {
        keyed_entry(
            &self.material_slot_names,
            self.material_slots.len(),
            index,
            key,
            is_material,
        )
    }

    /// The material asset of a primitive's slot (see [`Self::material_slot_for`]), when one
    /// is set.
    pub fn material_slot(
        &self,
        index: Option<usize>,
        key: &str,
        is_material: impl Fn(&str) -> bool,
    ) -> Option<&str> {
        if self.material_slots.is_empty() {
            return None;
        }
        let j = self.material_slot_for(index, key, is_material)?;
        self.material_slots
            .get(j)?
            .as_deref()
            .filter(|p| !p.is_empty())
    }

    /// Sets (or with `None` clears) the material asset of primitive `index` of the own
    /// node, whose glTF material has slot key `key`: the entry that applies to it now is
    /// changed, or the primitive gets its own (an entry of another material of the model at
    /// its index moves to the end). Trailing empty entries are dropped.
    pub fn set_material_slot(
        &mut self,
        index: usize,
        key: &str,
        path: Option<String>,
        is_material: impl Fn(&str) -> bool,
    ) {
        let path = path.filter(|p| !p.is_empty());
        let j = match self.material_slot_for(Some(index), key, &is_material) {
            Some(j) => j,
            None if path.is_none() => return,
            None => {
                // Entry `index` belongs to another material: move it out of the way.
                let moved = self.material_slots.get(index).cloned().flatten();
                let moved_key = self.slot_key(index).to_string();
                self.material_slots.push(moved);
                self.material_slot_names
                    .resize(self.material_slots.len() - 1, String::new());
                self.material_slot_names.push(moved_key);
                index
            }
        };
        if self.material_slots.len() <= j {
            self.material_slots.resize(j + 1, None);
        }
        if self.material_slot_names.len() <= j {
            self.material_slot_names.resize(j + 1, String::new());
        }
        self.material_slots[j] = path;
        self.material_slot_names[j] = key.to_string();
        self.compact_material_slots();
    }

    /// Normalises [`Self::material_slots`] and its keys: empty paths become `None`, unset
    /// entries lose their key, trailing unset entries and keys are dropped.
    pub fn compact_material_slots(&mut self) {
        for s in &mut self.material_slots {
            if s.as_deref().is_some_and(str::is_empty) {
                *s = None;
            }
        }
        for (j, s) in self.material_slots.iter().enumerate() {
            if s.is_none()
                && let Some(k) = self.material_slot_names.get_mut(j)
            {
                k.clear();
            }
        }
        while self.material_slots.last().is_some_and(Option::is_none) {
            self.material_slots.pop();
        }
        self.material_slot_names.truncate(self.material_slots.len());
        while self
            .material_slot_names
            .last()
            .is_some_and(String::is_empty)
        {
            self.material_slot_names.pop();
        }
    }
}

/// Sun-like light shining along the entity's forward (-Z) axis.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DirectionalLight {
    /// Linear RGB color.
    pub color: Vec3,
    /// Illuminance multiplier.
    pub intensity: f32,
    /// Render cascaded shadow maps for this light (only the primary directional light, the
    /// first shadow caster in entity order, casts shadows).
    pub cast_shadows: bool,
    /// Tint the light by the black-body color of `temperature`.
    pub use_temperature: bool,
    /// Color temperature in Kelvin (1000–40000).
    pub temperature: f32,
}

impl Default for DirectionalLight {
    fn default() -> Self {
        Self {
            color: Vec3::ONE,
            intensity: 3.0,
            cast_shadows: true,
            use_temperature: false,
            temperature: DEFAULT_TEMPERATURE,
        }
    }
}

/// Omnidirectional light with finite range.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PointLight {
    /// Linear RGB color.
    pub color: Vec3,
    /// Intensity multiplier.
    pub intensity: f32,
    /// Distance at which the light fades to zero.
    pub range: f32,
    /// Request a shadow map (six atlas tiles, subject to the scene's local shadow budget).
    pub cast_shadows: bool,
    /// Tint the light by the black-body color of `temperature`.
    pub use_temperature: bool,
    /// Color temperature in Kelvin (1000–40000).
    pub temperature: f32,
}

impl Default for PointLight {
    fn default() -> Self {
        Self {
            color: Vec3::ONE,
            intensity: 10.0,
            range: 10.0,
            cast_shadows: false,
            use_temperature: false,
            temperature: DEFAULT_TEMPERATURE,
        }
    }
}

/// How a rigid body is simulated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BodyType {
    /// Fully simulated by forces, gravity and contacts.
    #[default]
    Dynamic,
    /// Never moves.
    Fixed,
    /// Moved by setting its transform; pushes dynamic bodies.
    KinematicPosition,
    /// Moved by setting its velocity; pushes dynamic bodies.
    KinematicVelocity,
}

/// Rigid body simulation parameters. Requires a [`Collider`] on the same entity
/// (or on children) to interact with other bodies.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RigidBody {
    /// Simulation mode.
    pub body_type: BodyType,
    /// Additional mass in kilograms on top of collider density mass
    /// (ignored when [`RigidBody::mass`] is set).
    pub additional_mass: f32,
    /// Linear velocity damping.
    pub linear_damping: f32,
    /// Angular velocity damping.
    pub angular_damping: f32,
    /// Gravity multiplier.
    pub gravity_scale: f32,
    /// Prevent rotation (useful for character controllers). Shorthand for
    /// locking all three [`RigidBody::lock_rotation`] axes.
    pub lock_rotations: bool,
    /// Continuous collision detection for fast bodies.
    pub ccd: bool,
    /// Allow the body to fall asleep when at rest.
    pub can_sleep: bool,
    /// Prevent translation along the world X, Y and Z axes.
    pub lock_translation: [bool; 3],
    /// Prevent rotation about the X, Y and Z axes.
    pub lock_rotation: [bool; 3],
    /// Explicit total mass in kilograms; `0` derives the mass from the
    /// colliders' densities. The inertia keeps the shape the colliders give.
    pub mass: f32,
    /// Explicit centre of mass in the body's local space; `None` uses the
    /// colliders' centre.
    pub center_of_mass: Option<Vec3>,
    /// Draw the body interpolated between fixed physics steps (smooth motion
    /// on displays faster than the physics rate). Scripts always read the
    /// simulated pose.
    pub interpolate: bool,
}

impl Default for RigidBody {
    fn default() -> Self {
        Self {
            body_type: BodyType::Dynamic,
            additional_mass: 0.0,
            linear_damping: 0.0,
            angular_damping: 0.05,
            gravity_scale: 1.0,
            lock_rotations: false,
            ccd: false,
            can_sleep: true,
            lock_translation: [false; 3],
            lock_rotation: [false; 3],
            mass: 0.0,
            center_of_mass: None,
            interpolate: true,
        }
    }
}

/// Linear and angular velocity. Initial value when authored; kept in sync with
/// the physics simulation at runtime.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Velocity {
    /// Linear velocity (m/s, world space).
    pub linear: Vec3,
    /// Angular velocity (rad/s, world space).
    pub angular: Vec3,
}

/// Collision shape (dimensions are scaled by the entity's global scale).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum ColliderShape {
    /// Axis-aligned box in local space.
    Box {
        /// Half extents.
        half_extents: Vec3,
    },
    /// Sphere.
    Sphere {
        /// Radius.
        radius: f32,
    },
    /// Y-aligned capsule.
    Capsule {
        /// Half height of the cylindrical part.
        half_height: f32,
        /// Radius.
        radius: f32,
    },
    /// Y-aligned cylinder.
    Cylinder {
        /// Half height.
        half_height: f32,
        /// Radius.
        radius: f32,
    },
}

impl Default for ColliderShape {
    fn default() -> Self {
        Self::Box {
            half_extents: Vec3::splat(0.5),
        }
    }
}

/// How the friction coefficients of two touching colliders are combined.
///
/// Character controllers need [`CombineRule::Min`] with a friction of `0`:
/// with the default average, a frictionless capsule still gets half the
/// friction of the wall it presses against and sticks to it in mid-air.
/// When the two colliders use different rules, the rule that comes later in
/// the order `Average`, `Min`, `Multiply`, `Max` wins.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CombineRule {
    /// `(a + b) / 2` (the default).
    #[default]
    Average,
    /// `min(a, b)`.
    Min,
    /// `a * b`.
    Multiply,
    /// `max(a, b)`.
    Max,
}

impl CombineRule {
    /// Every rule, in precedence order.
    pub const ALL: [CombineRule; 4] = [
        CombineRule::Average,
        CombineRule::Min,
        CombineRule::Multiply,
        CombineRule::Max,
    ];
}

/// Collision geometry and surface properties.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Collider {
    /// Shape (replaced by a [`MeshCollider`](crate::MeshCollider) on the
    /// same entity).
    pub shape: ColliderShape,
    /// Offset of the shape from the entity origin (local space).
    pub offset: Vec3,
    /// Rotation of the shape relative to the entity (applied after
    /// `offset`), e.g. to lay a capsule on its side.
    pub rotation: Quat,
    /// Coulomb friction coefficient.
    pub friction: f32,
    /// How this collider's friction combines with the other collider's.
    pub friction_combine: CombineRule,
    /// Bounciness in `[0, 1]`.
    pub restitution: f32,
    /// Density used to compute mass (kg/m³).
    pub density: f32,
    /// Sensors detect overlaps but produce no contact forces.
    pub is_sensor: bool,
    /// Collision layers this collider belongs to (bit `i` is the project's
    /// layer `i`; bit 0 is `default`).
    pub layers: u32,
    /// Layers this collider interacts with. Two colliders touch (or a
    /// sensor reports an overlap) only if each one's `layers` intersect the
    /// other's `mask`.
    pub mask: u32,
    /// `on_contact` fires when the contact force between this collider and
    /// another rises above this value (N, the smaller threshold of the pair
    /// wins); `0` reports every new impact. Raise it to ignore the light
    /// touches of resting, jittering contacts.
    pub contact_force_threshold: f32,
}

impl Default for Collider {
    fn default() -> Self {
        Self {
            shape: ColliderShape::default(),
            offset: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            friction: 0.5,
            friction_combine: CombineRule::Average,
            restitution: 0.0,
            density: 1.0,
            is_sensor: false,
            layers: crate::physics::DEFAULT_LAYER,
            mask: crate::physics::ALL_LAYERS,
            contact_force_threshold: 0.0,
        }
    }
}

/// A value stored in a script's exported field.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum FieldValue {
    /// Boolean.
    Bool(bool),
    /// 64-bit integer.
    Int(i64),
    /// 64-bit float.
    Float(f64),
    /// String.
    Str(String),
    /// 2D vector.
    Vec2(Vec2),
    /// 3D vector.
    Vec3(Vec3),
    /// Rotation.
    Quat(Quat),
    /// Entity reference (remapped on prefab instantiation).
    Entity(EntityId),
}

/// Attaches Spark scripts (`.spk`) to an entity.
///
/// An entity runs an ordered list of scripts, like a Unity GameObject's
/// MonoBehaviours or Godot's node scripts: each has its own exported
/// fields, its own instance and its own signal connections, and every
/// hook runs the scripts in list order. The first script lives in the
/// top-level fields (`path`, `fields`, ...), further ones in [`Script::more`]:
/// scenes written before an entity could run several scripts are this
/// shape with an empty `more`, and save the same bytes as before (`more`
/// and `connections` are left out when empty).
///
/// Code that works on every script goes through [`Script::slots`] /
/// [`Script::slot_mut`]; [`Script::entries`] and [`Script::set_entries`]
/// restructure the list (add, remove, reorder).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Script {
    /// Project-relative path of the first script.
    pub path: String,
    /// Overrides for the first script's `export` fields.
    pub fields: BTreeMap<String, FieldValue>,
    /// The first script is disabled (not run).
    pub disabled: bool,
    /// The first script's signal connections, in call order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub connections: Vec<SignalConnection>,
    /// The scripts after the first, in run order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub more: Vec<ScriptEntry>,
}

/// One script of an entity's list (see [`Script`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScriptEntry {
    /// Project-relative script path.
    pub path: String,
    /// Overrides for the script's `export` fields.
    pub fields: BTreeMap<String, FieldValue>,
    /// Disabled scripts are not run.
    pub disabled: bool,
    /// Signal connections made in the editor, in call order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub connections: Vec<SignalConnection>,
}

impl ScriptEntry {
    /// A script with no field overrides or connections.
    pub fn new(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            ..Self::default()
        }
    }
}

/// A signal of a script connected to a function of a script on another
/// (or the same) entity, made in the editor's Events section: when the
/// script emits `signal`, `function` runs on `target` with the signal's
/// values followed by `args` (or only `args`, if that is all the function
/// takes). Like UnityEvents or Godot's saved connections.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SignalConnection {
    /// The emitting script's signal.
    pub signal: String,
    /// The entity whose script function is called (remapped like every
    /// entity reference when instancing prefabs or duplicating).
    pub target: EntityId,
    /// Path of the target's script that declares `function`; empty means
    /// the first script of `target` that has a `pub fn` of that name.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub script: String,
    /// The `pub fn` to call.
    pub function: String,
    /// Constant arguments passed after the signal's values.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<FieldValue>,
}

/// A borrowed view of one script of a [`Script`] list.
#[derive(Clone, Copy, Debug)]
pub struct ScriptSlot<'a> {
    /// Position in the list (0 is the first script).
    pub index: usize,
    /// Project-relative script path.
    pub path: &'a str,
    /// Overrides for the script's `export` fields.
    pub fields: &'a BTreeMap<String, FieldValue>,
    /// The script is disabled.
    pub disabled: bool,
    /// Its signal connections.
    pub connections: &'a [SignalConnection],
}

/// A mutable view of one script of a [`Script`] list.
#[derive(Debug)]
pub struct ScriptSlotMut<'a> {
    /// Project-relative script path.
    pub path: &'a mut String,
    /// Overrides for the script's `export` fields.
    pub fields: &'a mut BTreeMap<String, FieldValue>,
    /// The script is disabled.
    pub disabled: &'a mut bool,
    /// Its signal connections.
    pub connections: &'a mut Vec<SignalConnection>,
}

impl Script {
    /// A script with no field overrides.
    pub fn new(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            ..Self::default()
        }
    }

    /// An entity's script list from its entries (`None` when empty).
    pub fn from_entries(entries: Vec<ScriptEntry>) -> Option<Self> {
        let mut it = entries.into_iter();
        let first = it.next()?;
        Some(Self {
            path: first.path,
            fields: first.fields,
            disabled: first.disabled,
            connections: first.connections,
            more: it.collect(),
        })
    }

    /// The scripts as owned entries, in run order.
    pub fn entries(&self) -> Vec<ScriptEntry> {
        let mut out = Vec::with_capacity(1 + self.more.len());
        out.push(ScriptEntry {
            path: self.path.clone(),
            fields: self.fields.clone(),
            disabled: self.disabled,
            connections: self.connections.clone(),
        });
        out.extend(self.more.iter().cloned());
        out
    }

    /// Replaces the list (an empty list leaves one empty script, since a
    /// `Script` component always has a first script; remove the component
    /// instead).
    pub fn set_entries(&mut self, entries: Vec<ScriptEntry>) {
        *self = Self::from_entries(entries).unwrap_or_default();
    }

    /// Number of scripts in the list.
    pub fn len(&self) -> usize {
        1 + self.more.len()
    }

    /// Always `false`: a `Script` component has at least its first
    /// script (whose path may still be empty).
    pub fn is_empty(&self) -> bool {
        false
    }

    /// Every script in run order.
    pub fn slots(&self) -> impl Iterator<Item = ScriptSlot<'_>> {
        std::iter::once(ScriptSlot {
            index: 0,
            path: &self.path,
            fields: &self.fields,
            disabled: self.disabled,
            connections: &self.connections,
        })
        .chain(self.more.iter().enumerate().map(|(i, e)| ScriptSlot {
            index: i + 1,
            path: &e.path,
            fields: &e.fields,
            disabled: e.disabled,
            connections: &e.connections,
        }))
    }

    /// The script at `index`.
    pub fn slot(&self, index: usize) -> Option<ScriptSlot<'_>> {
        self.slots().nth(index)
    }

    /// The script at `index`, mutably.
    pub fn slot_mut(&mut self, index: usize) -> Option<ScriptSlotMut<'_>> {
        if index == 0 {
            return Some(ScriptSlotMut {
                path: &mut self.path,
                fields: &mut self.fields,
                disabled: &mut self.disabled,
                connections: &mut self.connections,
            });
        }
        self.more.get_mut(index - 1).map(|e| ScriptSlotMut {
            path: &mut e.path,
            fields: &mut e.fields,
            disabled: &mut e.disabled,
            connections: &mut e.connections,
        })
    }

    /// Index of the first script with this path.
    pub fn index_of(&self, path: &str) -> Option<usize> {
        self.slots().position(|s| s.path == path)
    }

    /// Appends a script to the list.
    pub fn push(&mut self, entry: ScriptEntry) {
        self.more.push(entry);
    }

    /// Rewrites every entity reference (entity-typed fields, connection
    /// targets and entity arguments) of every script; `None` turns the
    /// reference into [`EntityId::INVALID`]. Invalid ids are left alone.
    pub fn remap_entities(&mut self, f: &mut dyn FnMut(EntityId) -> Option<EntityId>) {
        let mut remap = |e: &mut EntityId| {
            if e.is_valid() {
                *e = f(*e).unwrap_or(EntityId::INVALID);
            }
        };
        for i in 0..self.len() {
            let Some(slot) = self.slot_mut(i) else {
                continue;
            };
            for v in slot.fields.values_mut() {
                if let FieldValue::Entity(e) = v {
                    remap(e);
                }
            }
            for c in slot.connections.iter_mut() {
                remap(&mut c.target);
                for a in &mut c.args {
                    if let FieldValue::Entity(e) = a {
                        remap(e);
                    }
                }
            }
        }
    }
}

/// Plays an audio clip from the entity.
///
/// Voices started from a source follow the entity (position, facing and,
/// for doppler, velocity) until they finish. See `docs/audio.md` for the
/// mixer, voice management and 3D model these fields configure.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioSource {
    /// Project-relative audio file (wav, ogg, mp3, flac).
    pub path: String,
    /// Linear volume.
    pub volume: f32,
    /// Playback rate.
    pub pitch: f32,
    /// Loop the clip.
    pub looping: bool,
    /// Position the sound at the entity (3D attenuation and panning).
    pub spatial: bool,
    /// Start playing when play mode starts.
    pub play_on_start: bool,
    /// Distance at which spatial sounds become silent.
    pub max_distance: f32,
    /// Mixer bus the voice plays on (`sfx` when empty).
    pub bus: String,
    /// Stream the clip from disk instead of decoding it into memory (long
    /// music or ambience). Clips at least `audio.stream_min_seconds` long
    /// (project manifest) are streamed automatically.
    pub stream: bool,
    /// Voice priority (-1000..=1000, higher wins). Past the voice limit a
    /// new sound steals the lowest-priority, oldest voice.
    pub priority: i32,
    /// Most simultaneous voices of this clip (0 = unlimited); one more
    /// recycles the oldest instance (one-shot pooling for rapid fire), or is
    /// not played when `refuse_over_limit` is set.
    pub max_instances: u32,
    /// Past `max_instances`, skip the new sound instead of recycling the
    /// oldest (footsteps and impacts that should not pile up).
    pub refuse_over_limit: bool,
    /// Fade-in time in seconds when the voice starts.
    pub fade_in: f32,
    /// Distance attenuation model.
    pub rolloff: AudioRolloff,
    /// Rolloff factor (steepness) of the model; 1 = nominal.
    pub rolloff_factor: f32,
    /// Distance within which spatial sounds play at full volume.
    pub min_distance: f32,
    /// Doppler strength: 0 disables the pitch shift, 1 is physically
    /// accurate, larger values exaggerate it.
    pub doppler: f32,
    /// Full angle (degrees) of the cone around the entity's forward (-Z)
    /// axis that hears the sound at full volume. 360 = omnidirectional.
    pub cone_inner_angle: f32,
    /// Full angle (degrees) outside of which listeners hear
    /// `cone_outer_volume`; between the cones the volume blends.
    pub cone_outer_angle: f32,
    /// Linear volume factor behind the outer cone.
    pub cone_outer_volume: f32,
}

impl Default for AudioSource {
    fn default() -> Self {
        Self {
            path: String::new(),
            volume: 1.0,
            pitch: 1.0,
            looping: false,
            spatial: true,
            play_on_start: false,
            max_distance: 50.0,
            bus: String::new(),
            stream: false,
            priority: 0,
            max_instances: 0,
            refuse_over_limit: false,
            fade_in: 0.0,
            rolloff: AudioRolloff::LinearDb,
            rolloff_factor: 1.0,
            min_distance: 1.0,
            doppler: 0.0,
            cone_inner_angle: 360.0,
            cone_outer_angle: 360.0,
            cone_outer_volume: 0.0,
        }
    }
}

/// Marks the entity whose transform is used as the listener for spatial audio.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioListener {
    /// Master volume applied to everything this listener hears.
    pub volume: f32,
}

impl Default for AudioListener {
    fn default() -> Self {
        Self { volume: 1.0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mesh_renderers_fade_is_run_time_state() {
        let mr = MeshRenderer::default();
        let mut fading = mr.clone();
        fading.fade = 0.5;
        // Never saved: a scene loads whole meshes.
        let text = ron::to_string(&fading).unwrap();
        assert!(!text.contains("fade"), "{text}");
        let loaded: MeshRenderer = ron::from_str(&text).unwrap();
        assert_eq!(loaded.fade, 0.0);
        // Draws the same mesh, only faded.
        assert!(mr.same_except_fade(&fading));
        assert_ne!(mr, fading);
        let mut hidden = fading.clone();
        hidden.visible = false;
        assert!(!mr.same_except_fade(&hidden));
        let mut tinted = mr.clone();
        tinted.material.base_color.x = 0.5;
        assert!(!mr.same_except_fade(&tinted));
    }

    #[test]
    fn mesh_lightmaps_are_off_and_unwritten_by_default() {
        let mr = MeshRenderer::default();
        assert!(!mr.lightmap.enabled);
        let text = ron::to_string(&mr).unwrap();
        assert!(!text.contains("lightmap"), "{text}");
        let mut lit = mr.clone();
        lit.lightmap = MeshLightmap {
            enabled: true,
            scale: 2.0,
        };
        let back: MeshRenderer = ron::from_str(&ron::to_string(&lit).unwrap()).unwrap();
        assert_eq!(back.lightmap, lit.lightmap);
        let wild = MeshLightmap {
            enabled: true,
            scale: f32::INFINITY,
        };
        assert_eq!(wild.sanitized_scale(), 1.0);
        assert_eq!(MeshLightmap { scale: 1e9, ..wild }.sanitized_scale(), 100.0);
    }

    #[test]
    fn single_scripts_keep_their_old_format() {
        let mut s = Script::new("scripts/a.spk");
        s.fields.insert("speed".into(), FieldValue::Float(2.0));
        let text = ron::to_string(&s).unwrap();
        assert_eq!(
            text,
            r#"(path:"scripts/a.spk",fields:{"speed":Float(2.0)},disabled:false)"#
        );
        let old: Script = ron::from_str(r#"(path: "x.spk", fields: {})"#).unwrap();
        assert_eq!(old.len(), 1);
        assert_eq!(old.path, "x.spk");
    }

    #[test]
    fn script_lists_round_trip_and_restructure() {
        let mut s = Script::new("a.spk");
        s.connections.push(SignalConnection {
            signal: "opened".into(),
            target: EntityId(7),
            script: "b.spk".into(),
            function: "on_open".into(),
            args: vec![FieldValue::Int(3), FieldValue::Entity(EntityId(9))],
        });
        s.push(ScriptEntry::new("b.spk"));
        s.push(ScriptEntry::new("c.spk"));
        let text = ron::to_string(&s).unwrap();
        let back: Script = ron::from_str(&text).unwrap();
        assert_eq!(back, s);
        let paths: Vec<&str> = s.slots().map(|x| x.path).collect();
        assert_eq!(paths, ["a.spk", "b.spk", "c.spk"]);
        assert_eq!(s.index_of("c.spk"), Some(2));
        *s.slot_mut(2).unwrap().disabled = true;
        assert!(s.slot(2).unwrap().disabled);
        // Reorder: c first; the first script's data moves with it.
        let mut entries = s.entries();
        entries.rotate_right(1);
        s.set_entries(entries);
        let paths: Vec<&str> = s.slots().map(|x| x.path).collect();
        assert_eq!(paths, ["c.spk", "a.spk", "b.spk"]);
        assert!(s.disabled);
        assert_eq!(s.more[0].connections.len(), 1);
        assert!(Script::from_entries(Vec::new()).is_none());
    }

    #[test]
    fn script_entity_references_are_remapped_everywhere() {
        let mut s = Script::new("a.spk");
        s.fields.insert("t".into(), FieldValue::Entity(EntityId(1)));
        let mut b = ScriptEntry::new("b.spk");
        b.fields.insert("u".into(), FieldValue::Entity(EntityId(2)));
        b.connections.push(SignalConnection {
            signal: "s".into(),
            target: EntityId(1),
            function: "f".into(),
            args: vec![FieldValue::Entity(EntityId(3))],
            ..SignalConnection::default()
        });
        s.push(b);
        s.remap_entities(&mut |e| (e != EntityId(3)).then_some(EntityId(e.0 + 10)));
        assert_eq!(s.fields["t"], FieldValue::Entity(EntityId(11)));
        assert_eq!(s.more[0].fields["u"], FieldValue::Entity(EntityId(12)));
        assert_eq!(s.more[0].connections[0].target, EntityId(11));
        assert_eq!(
            s.more[0].connections[0].args[0],
            FieldValue::Entity(EntityId::INVALID)
        );
    }

    fn slots(mr: &MeshRenderer) -> Vec<(Option<&str>, &str)> {
        mr.material_slots
            .iter()
            .enumerate()
            .map(|(j, s)| {
                (
                    s.as_deref(),
                    mr.material_slot_names.get(j).map_or("", String::as_str),
                )
            })
            .collect()
    }

    #[test]
    fn material_slot_keys_are_unique_names_or_ordinals() {
        assert_eq!(
            material_slot_keys(&["rock", "", "moss", "rock", "bark", ""]),
            ["#0:rock", "#0", "moss", "#1:rock", "bark", "#1"]
        );
        assert_eq!(material_slot_key(&["a"], 1), "", "out of range");
        // A generated key never equals another material's name, nor another generated key.
        let names = ["#0", "", "##0", "x", "x", "#0:x"];
        let keys = material_slot_keys(&names);
        assert_eq!(keys, ["#0", "###0", "##0", "##0:x", "#1:x", "#0:x"]);
        let mut unique = keys.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), keys.len());
        assert!(is_material_slot_key(&names, "###0"));
        assert!(!is_material_slot_key(&names, "x"), "x is shared, not a key");
        assert!(!is_material_slot_key(&names, ""));
    }

    #[test]
    fn unnamed_material_slots_survive_a_primitive_reorder() {
        // Two unnamed materials and two named "metal": every slot gets a key of its own.
        let names = ["", "metal", "", "metal"];
        let keys = material_slot_keys(&names);
        let is_material = |k: &str| is_material_slot_key(&names, k);
        let mut mr = MeshRenderer::default();
        // Primitive i uses material i; slots for materials 2 and 3.
        mr.set_material_slot(2, &keys[2], Some("u1.ron".into()), is_material);
        mr.set_material_slot(3, &keys[3], Some("m1.ron".into()), is_material);
        // A re-export reverses the primitives: primitive i now uses material 3 - i.
        let slot = |i: usize| {
            mr.material_slot(Some(i), &keys[3 - i], is_material)
                .map(str::to_string)
        };
        assert_eq!(slot(0).as_deref(), Some("m1.ron"));
        assert_eq!(slot(1).as_deref(), Some("u1.ron"));
        assert_eq!(slot(2), None);
        assert_eq!(slot(3), None);
        // Slots written before generated keys existed (no key) still go by index.
        let old = MeshRenderer {
            material_slots: vec![None, None, Some("old.ron".into())],
            ..MeshRenderer::default()
        };
        assert_eq!(
            old.material_slot(Some(2), &keys[2], is_material),
            Some("old.ron")
        );
    }

    #[test]
    fn material_slots_follow_their_material() {
        let in_model = |k: &str| ["a", "b", "lod"].contains(&k);
        let mr = MeshRenderer {
            material_slots: vec![
                Some("a.ron".into()),
                Some("b.ron".into()),
                Some("l.ron".into()),
            ],
            material_slot_names: vec!["a".into(), "b".into(), "lod".into()],
            ..MeshRenderer::default()
        };
        // The same order, then the primitives swapped by a re-export.
        assert_eq!(mr.material_slot(Some(0), "a", in_model), Some("a.ron"));
        assert_eq!(mr.material_slot(Some(0), "b", in_model), Some("b.ron"));
        assert_eq!(mr.material_slot(Some(1), "a", in_model), Some("a.ron"));
        // A LOD level's own material, and its copy of an own one.
        assert_eq!(mr.material_slot(None, "lod", in_model), Some("l.ron"));
        assert_eq!(mr.material_slot(Some(1), "b", in_model), Some("b.ron"));
        // An unnamed material at a position that belongs to a named one: nothing.
        assert_eq!(mr.material_slot(Some(1), "", in_model), None);
        // A renamed material keeps the entry at its position.
        let renamed = |k: &str| ["a2", "b"].contains(&k);
        assert_eq!(mr.material_slot(Some(0), "a2", renamed), Some("a.ron"));
        assert_eq!(mr.material_slot(Some(1), "", renamed), None, "b's");
        assert_eq!(mr.material_slot(None, "x", in_model), None);

        // Older scenes: no keys, by index.
        let old = MeshRenderer {
            material_slots: vec![None, Some("b.ron".into())],
            ..MeshRenderer::default()
        };
        assert_eq!(old.material_slot(Some(1), "a", in_model), Some("b.ron"));
        assert_eq!(old.material_slot(Some(0), "b", in_model), None);
        assert_eq!(
            MeshRenderer::default().material_slot(Some(0), "a", in_model),
            None
        );
    }

    #[test]
    fn setting_a_slot_keeps_the_others() {
        let in_model = |k: &str| ["a", "b"].contains(&k);
        let mut mr = MeshRenderer::default();
        mr.set_material_slot(1, "b", Some("b.ron".into()), in_model);
        assert_eq!(slots(&mr), [(None, ""), (Some("b.ron"), "b")]);
        // After a reorder `a` is primitive 1, where `b`'s entry is: that one moves.
        mr.set_material_slot(1, "a", Some("a.ron".into()), in_model);
        assert_eq!(
            slots(&mr),
            [(None, ""), (Some("a.ron"), "a"), (Some("b.ron"), "b")]
        );
        assert_eq!(mr.material_slot(Some(0), "b", in_model), Some("b.ron"));
        // Clearing goes through the key too; clearing what is not set changes nothing.
        mr.set_material_slot(0, "b", None, in_model);
        assert_eq!(slots(&mr), [(None, ""), (Some("a.ron"), "a")]);
        let before = mr.clone();
        mr.set_material_slot(0, "b", None, in_model);
        assert_eq!(mr, before);
        // An unkeyed entry of an older scene is taken over (and keyed).
        let mut old = MeshRenderer {
            material_slots: vec![Some("x.ron".into())],
            ..MeshRenderer::default()
        };
        old.set_material_slot(0, "a", Some("a.ron".into()), in_model);
        assert_eq!(slots(&old), [(Some("a.ron"), "a")]);
        old.set_material_slot(0, "a", Some(String::new()), in_model);
        assert!(old.material_slots.is_empty() && old.material_slot_names.is_empty());
    }

    #[test]
    fn transform_affine_round_trip() {
        let t = Transform::from_translation(Vec3::new(1.0, 2.0, 3.0))
            .with_rotation(Quat::from_rotation_y(0.7))
            .with_scale(Vec3::new(2.0, 1.0, 0.5));
        let back = Transform::from_affine(&t.to_affine());
        assert!(back.translation.abs_diff_eq(t.translation, 1e-5));
        assert!(back.rotation.abs_diff_eq(t.rotation, 1e-5));
        assert!(back.scale.abs_diff_eq(t.scale, 1e-5));
    }

    #[test]
    fn transform_directions() {
        let t = Transform::IDENTITY;
        assert!(t.forward().abs_diff_eq(Vec3::NEG_Z, 1e-6));
        assert!(t.right().abs_diff_eq(Vec3::X, 1e-6));
        assert!(t.up().abs_diff_eq(Vec3::Y, 1e-6));
    }

    #[test]
    fn looking_at_points_forward_at_target() {
        let t =
            Transform::from_translation(Vec3::new(0.0, 0.0, 5.0)).looking_at(Vec3::ZERO, Vec3::Y);
        assert!(t.forward().abs_diff_eq(Vec3::NEG_Z, 1e-5));
        let t =
            Transform::from_translation(Vec3::new(3.0, 3.0, 3.0)).looking_at(Vec3::ZERO, Vec3::Y);
        let expected = (-Vec3::new(3.0, 3.0, 3.0)).normalize();
        assert!(t.forward().abs_diff_eq(expected, 1e-5));
    }

    #[test]
    fn look_rotation_handles_parallel_up() {
        let q = look_rotation(Vec3::Y, Vec3::Y).unwrap();
        assert!((q * Vec3::NEG_Z).abs_diff_eq(Vec3::Y, 1e-5));
        let q = look_rotation(Vec3::NEG_Y, Vec3::Y).unwrap();
        assert!((q * Vec3::NEG_Z).abs_diff_eq(Vec3::NEG_Y, 1e-5));
        assert!(look_rotation(Vec3::ZERO, Vec3::Y).is_none());
        let q = look_rotation(Vec3::X, Vec3::Y).unwrap();
        assert!((q * Vec3::Y).abs_diff_eq(Vec3::Y, 1e-5));
    }

    #[test]
    fn looking_at_own_position_keeps_rotation() {
        let t = Transform::IDENTITY.looking_at(Vec3::ZERO, Vec3::Y);
        assert_eq!(t.rotation, Quat::IDENTITY);
    }

    #[test]
    fn euler_degrees_round_trip() {
        let mut t = Transform::IDENTITY;
        let e = Vec3::new(30.0, 45.0, -10.0);
        t.set_euler_degrees(e);
        assert!(t.euler_degrees().abs_diff_eq(e, 1e-3));
    }

    #[test]
    fn global_transform_accessors() {
        let g = GlobalTransform(Affine3A::from_translation(Vec3::new(1.0, 2.0, 3.0)));
        assert_eq!(g.translation(), Vec3::new(1.0, 2.0, 3.0));
        assert_eq!(g.matrix(), Mat4::from_translation(Vec3::new(1.0, 2.0, 3.0)));
        assert!(
            g.to_transform()
                .translation
                .abs_diff_eq(Vec3::new(1.0, 2.0, 3.0), 1e-6)
        );
    }

    #[test]
    fn material_texture_paths() {
        let m = Material {
            base_color_texture: Some("a.png".into()),
            normal_texture: Some("n.png".into()),
            ..Material::default()
        };
        assert_eq!(
            m.texture_paths().collect::<Vec<_>>(),
            vec!["a.png", "n.png"]
        );
    }

    #[test]
    fn material_alpha_mode_is_backward_compatible() {
        // Scenes written before alpha modes existed load as opaque.
        let old = "(base_color: (1.0, 0.0, 0.0, 0.5), metallic: 0.2)";
        let m: Material = ron::from_str(old).unwrap();
        assert_eq!(m.alpha_mode, AlphaMode::Opaque);
        assert_eq!(m.base_color.w, 0.5);
        let m: Material = serde_json::from_str(r#"{"roughness":0.3}"#).unwrap();
        assert_eq!(m.alpha_mode, AlphaMode::Opaque);
        // Every mode round-trips through RON and JSON.
        for mode in [AlphaMode::Opaque, AlphaMode::Mask(0.25), AlphaMode::Blend] {
            let m = Material {
                alpha_mode: mode,
                ..Material::default()
            };
            assert_eq!(
                ron::from_str::<Material>(&ron::to_string(&m).unwrap()).unwrap(),
                m
            );
            let json = serde_json::to_string(&m).unwrap();
            assert_eq!(serde_json::from_str::<Material>(&json).unwrap(), m);
        }
        assert_eq!(AlphaMode::Mask(0.5).name(), "mask");
    }

    #[test]
    fn tags_contains() {
        let tags = Tags(vec!["enemy".into(), "boss".into()]);
        assert!(tags.contains("boss"));
        assert!(!tags.contains("player"));
    }

    #[test]
    fn components_round_trip_ron() {
        let mr = MeshRenderer::primitive(Primitive::Sphere, Material::color(Vec3::X));
        let s = ron::to_string(&mr).unwrap();
        assert_eq!(ron::from_str::<MeshRenderer>(&s).unwrap(), mr);

        let c = Collider {
            shape: ColliderShape::Capsule {
                half_height: 0.5,
                radius: 0.25,
            },
            ..Collider::default()
        };
        let s = ron::to_string(&c).unwrap();
        assert_eq!(ron::from_str::<Collider>(&s).unwrap(), c);
    }

    #[test]
    fn friction_combine_defaults_to_average_and_parses() {
        let c: Collider = ron::from_str("(friction: 0.0)").unwrap();
        assert_eq!(c.friction_combine, CombineRule::Average);
        let c: Collider = ron::from_str("(friction: 0.0, friction_combine: Min)").unwrap();
        assert_eq!(c.friction_combine, CombineRule::Min);
        let json = serde_json::to_value(c).unwrap();
        assert_eq!(json["friction_combine"], "Min");
    }

    #[test]
    fn partial_component_uses_defaults() {
        let rb: RigidBody = ron::from_str("(body_type: Fixed)").unwrap();
        assert_eq!(rb.body_type, BodyType::Fixed);
        assert_eq!(rb.gravity_scale, 1.0);
        let cam: Camera = serde_json::from_str(r#"{"fov_y_degrees": 90.0}"#).unwrap();
        assert_eq!(cam.fov_y_degrees, 90.0);
        assert!(cam.primary);
    }

    #[test]
    fn audio_source_old_scenes_get_new_defaults() {
        // A source written before the mixer existed keeps working.
        let src: AudioSource =
            ron::from_str(r#"(path: "a.wav", looping: true, max_distance: 20.0)"#).unwrap();
        assert_eq!(src.path, "a.wav");
        assert!(src.looping);
        assert_eq!(src.max_distance, 20.0);
        assert_eq!(src.bus, "");
        assert_eq!(
            src.rolloff,
            AudioRolloff::LinearDb,
            "old scenes keep the curve they were mixed with"
        );
        assert_eq!(src.min_distance, 1.0);
        assert_eq!(src.doppler, 0.0);
        assert_eq!(src.cone_inner_angle, 360.0);
        let src: AudioSource =
            serde_json::from_str(r#"{"bus": "music", "rolloff": "linear", "priority": 5}"#)
                .unwrap();
        assert_eq!(src.bus, "music");
        assert_eq!(src.rolloff, AudioRolloff::Linear);
        assert_eq!(src.priority, 5);
        let json = serde_json::to_value(&src).unwrap();
        assert_eq!(json["rolloff"], "Linear");
        let src: AudioSource = ron::from_str("(rolloff: Exponential)").unwrap();
        assert_eq!(src.rolloff, AudioRolloff::Exponential);
    }
}
