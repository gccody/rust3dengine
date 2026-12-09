//! Projected box decals: bullet holes, graffiti, puddles, signage, dirt and cracks laid onto
//! whatever geometry is inside a box, without UV work or extra meshes.
//!
//! A [`Decal`] entity's transform places a box of [`Decal::size`] (centred on the entity);
//! the decal projects along the box's local -Z (the way the entity faces, like a spot
//! light) onto every opaque surface inside it. It can replace the surface colour (a tinted
//! texture with alpha), bend its normals (a normal map, for dents and cracks without
//! colour), replace its roughness and metalness (a wet puddle on dry asphalt, rust on
//! paint) and add emission (a glowing sign or lava crack), in any combination. Each has a
//! map next to its constant (colour texture, normal map, roughness-metalness map, emission
//! map), and [`Decal::material`] takes all of them from a material asset instead.
//! Overlapping decals are layered by [`Decal::sort`], then by entity order, so the result
//! never depends on hash order.
//!
//! **Moving objects.** A decal paints whatever is inside its box, including a character
//! walking through it. Decal layers keep them apart: put moving objects on a layer the
//! decal's [`Decal::cull_mask`] leaves out (for example meshes with
//! `decal_layers = 2` and decals painting only layer 1, [`STATIC_DECAL_LAYERS`]).
//!
//! This module holds the scene-side data and its sanitising rules (sizes, angles and
//! colours come from scenes, the inspector and RPC, so every value is clamped to something
//! drawable). The runtime maps it onto the renderer's `DecalDesc`; the renderer never sees
//! the ECS.

use glam::{Mat4, Vec3, Vec4};
use serde::{Deserialize, Serialize};

/// Largest decal box extent (world units) along any axis.
pub const MAX_DECAL_SIZE: f32 = 1_000.0;
/// Smallest decal box extent: thinner boxes would make the projection degenerate.
pub const MIN_DECAL_SIZE: f32 = 0.001;
/// Largest normal map strength.
pub const MAX_DECAL_NORMAL_STRENGTH: f32 = 8.0;
/// Largest emission strength.
pub const MAX_DECAL_EMISSION: f32 = 1_000.0;
/// A [`Decal::cull_mask`] painting layer 1 only: the default layer of mesh renderers, so
/// moving objects moved to layer 2 are left alone.
pub const STATIC_DECAL_LAYERS: u8 = 1;

/// A projected box decal (see the module docs).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Decal {
    /// Box size in the entity's local space: width (X), height (Y) and projection depth
    /// (Z). Multiplied with the entity's scale.
    pub size: Vec3,
    /// Linear colour multiplied with the texture; `w` is the opacity.
    pub color: Vec4,
    /// Colour texture (sRGB, alpha cuts the shape); `None` paints solid `color`.
    pub texture: Option<String>,
    /// Tangent-space normal map (OpenGL convention); `None` keeps the surface normals.
    pub normal_texture: Option<String>,
    /// Strength of the normal map (0–8).
    pub normal_strength: f32,
    /// Surfaces turned further than this many degrees from the projection direction fade
    /// out (0–90): it keeps a floor decal from smearing down the sides of steps.
    pub max_angle: f32,
    /// Fraction of the box depth over which the decal fades out at its front and back
    /// (0 = hard cut, 1 = fades over the whole depth).
    pub depth_fade: f32,
    /// Whether the decal changes the surface colour. Off: only the normal map applies.
    pub affect_color: bool,
    /// Whether the decal replaces the surface's roughness and metalness with its own
    /// (weighted by its opacity and the texture's alpha).
    pub affect_surface: bool,
    /// Roughness painted where [`Self::affect_surface`] is on (0–1).
    pub roughness: f32,
    /// Metalness painted where [`Self::affect_surface`] is on (0–1).
    pub metallic: f32,
    /// Roughness (G) and metalness (B) map (linear, the glTF metallic-roughness layout)
    /// multiplying [`Self::roughness`] and [`Self::metallic`].
    pub surface_texture: Option<String>,
    /// Linear emission colour, multiplied with the emission texture (else the colour
    /// texture) and the opacity, added to the surface's own emission.
    pub emission: Vec3,
    /// Emission colour map (sRGB); `None`: the colour texture gives the glow its colour.
    pub emission_texture: Option<String>,
    /// Multiplier of [`Self::emission`] (0 = no emission, at most [`MAX_DECAL_EMISSION`]).
    pub emission_strength: f32,
    /// Layer order where decals overlap: higher values are drawn on top.
    pub sort: i32,
    /// Decal layers the decal paints (bit `i` = layer `i + 1`): only meshes whose
    /// [`crate::components::MeshRenderer::decal_layers`] share one receive it. All eight
    /// layers by default.
    pub cull_mask: u8,
    /// A material asset (`.material.ron`) the decal paints instead of its own colour,
    /// maps, roughness, metalness and emission (see [`Self::with_material`]); `None`: the
    /// decal's own values.
    pub material: Option<String>,
}

impl Default for Decal {
    fn default() -> Self {
        Self {
            size: Vec3::ONE,
            color: Vec4::ONE,
            texture: None,
            normal_texture: None,
            normal_strength: 1.0,
            max_angle: 80.0,
            depth_fade: 0.1,
            affect_color: true,
            affect_surface: false,
            roughness: 0.5,
            metallic: 0.0,
            surface_texture: None,
            emission: Vec3::ONE,
            emission_texture: None,
            emission_strength: 0.0,
            sort: 0,
            cull_mask: u8::MAX,
            material: None,
        }
    }
}

fn clamp_or(v: f32, lo: f32, hi: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.clamp(lo, hi)
    } else {
        fallback
    }
}

/// A texture path as drawn: blank paths mean no texture.
fn path(p: &Option<String>) -> Option<String> {
    p.as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_string)
}

impl Decal {
    /// The decal with every value clamped to its documented range (non-finite values take
    /// the defaults; blank texture paths become `None`).
    #[must_use]
    pub fn sanitized(&self) -> Self {
        let d = Self::default();
        let size = |v: f32, f: f32| clamp_or(v.abs(), MIN_DECAL_SIZE, MAX_DECAL_SIZE, f);
        Self {
            size: Vec3::new(
                size(self.size.x, d.size.x),
                size(self.size.y, d.size.y),
                size(self.size.z, d.size.z),
            ),
            color: Vec4::new(
                clamp_or(self.color.x, 0.0, 64.0, 1.0),
                clamp_or(self.color.y, 0.0, 64.0, 1.0),
                clamp_or(self.color.z, 0.0, 64.0, 1.0),
                clamp_or(self.color.w, 0.0, 1.0, 1.0),
            ),
            texture: path(&self.texture),
            normal_texture: path(&self.normal_texture),
            normal_strength: clamp_or(
                self.normal_strength,
                0.0,
                MAX_DECAL_NORMAL_STRENGTH,
                d.normal_strength,
            ),
            max_angle: clamp_or(self.max_angle, 0.0, 90.0, d.max_angle),
            depth_fade: clamp_or(self.depth_fade, 0.0, 1.0, d.depth_fade),
            affect_color: self.affect_color,
            affect_surface: self.affect_surface,
            roughness: clamp_or(self.roughness, 0.0, 1.0, d.roughness),
            metallic: clamp_or(self.metallic, 0.0, 1.0, d.metallic),
            surface_texture: path(&self.surface_texture),
            emission_texture: path(&self.emission_texture),
            material: path(&self.material),
            emission: Vec3::new(
                clamp_or(self.emission.x, 0.0, 64.0, 1.0),
                clamp_or(self.emission.y, 0.0, 64.0, 1.0),
                clamp_or(self.emission.z, 0.0, 64.0, 1.0),
            ),
            emission_strength: clamp_or(self.emission_strength, 0.0, MAX_DECAL_EMISSION, 0.0),
            sort: self.sort,
            cull_mask: self.cull_mask,
        }
    }

    /// The decal painting `material` (a material asset): its colour (times this decal's
    /// colour, which stays a tint and the opacity), base colour, normal, metallic-roughness
    /// and emissive textures, normal scale, roughness, metalness and emission. The
    /// material always paints its roughness and metalness ([`Self::affect_surface`] on);
    /// the box, fades, [`Self::affect_color`], sort and layers stay the decal's.
    #[must_use]
    pub fn with_material(&self, material: &crate::components::Material) -> Self {
        Self {
            color: self.color * material.base_color,
            texture: material.base_color_texture.clone(),
            normal_texture: material.normal_texture.clone(),
            normal_strength: material.normal_scale,
            affect_surface: true,
            roughness: material.roughness,
            metallic: material.metallic,
            surface_texture: material.metallic_roughness_texture.clone(),
            emission: material.emissive,
            emission_strength: material.emissive_strength,
            emission_texture: material.emissive_texture.clone(),
            ..self.clone()
        }
        .sanitized()
    }

    /// The linear emission the decal adds (colour × strength; zero when it adds none).
    #[must_use]
    pub fn emission_linear(&self) -> Vec3 {
        let d = self.sanitized();
        d.emission * d.emission_strength
    }

    /// The box-to-world matrix for an entity at `global`: the unit box scaled by
    /// [`Self::size`], then placed by the entity.
    #[must_use]
    pub fn box_matrix(&self, global: Mat4) -> Mat4 {
        global * Mat4::from_scale(self.sanitized().size)
    }

    /// Cosine of [`Self::max_angle`]: the renderer fades the decal out on surfaces whose
    /// normal is closer than this to perpendicular to the projection.
    #[must_use]
    pub fn angle_fade_cos(&self) -> f32 {
        self.sanitized()
            .max_angle
            .to_radians()
            .cos()
            .clamp(-1.0, 0.99)
    }

    /// Whether the decal draws anything: it paints at least one layer, and paints colour,
    /// surface, emission or a material with some opacity or has a normal map with some
    /// strength.
    #[must_use]
    pub fn is_visible(&self) -> bool {
        let d = self.sanitized();
        let paints = d.color.w > 0.0
            && (d.affect_color
                || d.affect_surface
                || d.material.is_some()
                || d.emission_linear() != Vec3::ZERO);
        d.cull_mask != 0 && (paints || (d.normal_texture.is_some() && d.normal_strength > 0.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitising_clamps_and_replaces_bad_values() {
        let d = Decal {
            size: Vec3::new(-2.0, f32::NAN, 1e9),
            color: Vec4::new(f32::INFINITY, -1.0, 0.5, 3.0),
            texture: Some("  ".into()),
            normal_texture: Some(" decals/crack_n.png ".into()),
            normal_strength: 100.0,
            max_angle: f32::NAN,
            depth_fade: -1.0,
            affect_color: false,
            affect_surface: true,
            roughness: 2.0,
            metallic: f32::NAN,
            emission: Vec3::new(f32::NAN, -1.0, 100.0),
            emission_strength: f32::INFINITY,
            sort: -4,
            cull_mask: 0b10,
            surface_texture: Some(" ".into()),
            emission_texture: Some(" decals/glow.png".into()),
            material: Some("".into()),
        }
        .sanitized();
        assert_eq!(d.surface_texture, None);
        assert_eq!(d.emission_texture.as_deref(), Some("decals/glow.png"));
        assert_eq!(d.material, None);
        assert_eq!((d.roughness, d.metallic), (1.0, 0.0));
        assert_eq!(d.emission, Vec3::new(1.0, 0.0, 64.0));
        assert_eq!(d.emission_strength, 0.0);
        assert!(d.affect_surface);
        assert_eq!(d.size, Vec3::new(2.0, 1.0, MAX_DECAL_SIZE));
        assert_eq!(d.color, Vec4::new(1.0, 0.0, 0.5, 1.0));
        assert_eq!(d.texture, None);
        assert_eq!(d.normal_texture.as_deref(), Some("decals/crack_n.png"));
        assert_eq!(d.normal_strength, MAX_DECAL_NORMAL_STRENGTH);
        assert_eq!(d.max_angle, 80.0);
        assert_eq!(d.depth_fade, 0.0);
        assert_eq!(d.sort, -4);
        assert_eq!(d.cull_mask, 0b10);
        let tiny = Decal {
            size: Vec3::ZERO,
            ..Decal::default()
        };
        assert_eq!(tiny.sanitized().size, Vec3::splat(MIN_DECAL_SIZE));
    }

    #[test]
    fn materials_supply_every_map_and_value() {
        let material = crate::components::Material {
            base_color: Vec4::new(0.5, 1.0, 1.0, 0.8),
            base_color_texture: Some("rust/albedo.png".into()),
            normal_texture: Some("rust/normal.png".into()),
            normal_scale: 2.0,
            metallic_roughness_texture: Some("rust/mr.png".into()),
            roughness: 0.7,
            metallic: 0.9,
            emissive: Vec3::new(1.0, 0.5, 0.0),
            emissive_strength: 3.0,
            emissive_texture: Some("rust/glow.png".into()),
            ..Default::default()
        };
        let decal = Decal {
            color: Vec4::new(1.0, 1.0, 0.5, 0.5),
            affect_color: false,
            size: Vec3::splat(2.0),
            sort: 7,
            material: Some("rust.material.ron".into()),
            ..Decal::default()
        };
        let d = decal.with_material(&material);
        assert_eq!(
            d.color,
            Vec4::new(0.5, 1.0, 0.5, 0.4),
            "the decal tints the material"
        );
        assert_eq!(d.texture.as_deref(), Some("rust/albedo.png"));
        assert_eq!(d.normal_texture.as_deref(), Some("rust/normal.png"));
        assert_eq!(d.normal_strength, 2.0);
        assert_eq!(d.surface_texture.as_deref(), Some("rust/mr.png"));
        assert_eq!(d.emission_texture.as_deref(), Some("rust/glow.png"));
        assert!(d.affect_surface && !d.affect_color);
        assert_eq!((d.roughness, d.metallic), (0.7, 0.9));
        assert_eq!(d.emission_linear(), Vec3::new(3.0, 1.5, 0.0));
        assert_eq!(
            (d.size, d.sort),
            (Vec3::splat(2.0), 7),
            "the box stays the decal's"
        );
    }

    #[test]
    fn box_matrix_scales_by_size_then_places() {
        let d = Decal {
            size: Vec3::new(2.0, 3.0, 4.0),
            ..Decal::default()
        };
        let global = Mat4::from_translation(Vec3::new(1.0, 2.0, 3.0));
        let m = d.box_matrix(global);
        assert_eq!(
            m.transform_point3(Vec3::splat(0.5)),
            Vec3::new(2.0, 3.5, 5.0)
        );
    }

    #[test]
    fn angle_fade_and_visibility() {
        let d = Decal::default();
        assert!((d.angle_fade_cos() - 80f32.to_radians().cos()).abs() < 1e-6);
        assert_eq!(d.cull_mask, u8::MAX, "every layer by default");
        let flat = Decal {
            max_angle: 0.0,
            ..Decal::default()
        };
        assert_eq!(flat.angle_fade_cos(), 0.99);
        assert!(d.is_visible());
        let clear = Decal {
            color: Vec4::new(1.0, 1.0, 1.0, 0.0),
            ..Decal::default()
        };
        assert!(!clear.is_visible());
        let dent = Decal {
            affect_color: false,
            normal_texture: Some("n.png".into()),
            ..Decal::default()
        };
        assert!(dent.is_visible());
        let masked_out = Decal {
            cull_mask: 0,
            ..Decal::default()
        };
        assert!(!masked_out.is_visible(), "paints no layer");
        // A material decal paints the material's surface whatever its own flags say.
        let painted = Decal {
            affect_color: false,
            material: Some("m.material.ron".into()),
            ..Decal::default()
        };
        assert!(painted.is_visible());
        // Surface-only and emission-only decals draw too.
        let wet = Decal {
            affect_color: false,
            affect_surface: true,
            roughness: 0.05,
            ..Decal::default()
        };
        assert!(wet.is_visible());
        let glow = Decal {
            affect_color: false,
            emission_strength: 4.0,
            ..Decal::default()
        };
        assert!(glow.is_visible());
        assert_eq!(glow.emission_linear(), Vec3::splat(4.0));
        assert_eq!(Decal::default().emission_linear(), Vec3::ZERO);
    }

    #[test]
    fn scenes_fill_missing_fields_with_defaults() {
        let d: Decal = ron::from_str("(size: (2.0, 2.0, 0.5))").unwrap();
        assert_eq!(d.size, Vec3::new(2.0, 2.0, 0.5));
        assert_eq!(d.color, Vec4::ONE);
        assert!(d.affect_color);
        assert!(!d.affect_surface, "old scenes keep the surface's roughness");
        assert_eq!(d.emission_strength, 0.0, "and add no emission");
        let back: Decal = ron::from_str(&ron::to_string(&d).unwrap()).unwrap();
        assert_eq!(back, d);
    }
}
