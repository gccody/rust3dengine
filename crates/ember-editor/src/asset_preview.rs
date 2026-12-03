//! Offscreen pictures of assets: a material on a sphere, a model framed by its bounds, an
//! HDRI sky around a mirror ball.
//!
//! The asset browser's thumbnails, the material inspector's preview sphere
//! ([`crate::gui::previews`]) and the `asset.preview` RPC method all draw through
//! [`render`], so an agent sees the same picture a user does. A preview is a small world of
//! its own (the asset plus a key light) rendered with the engine's `SceneRenderer`; give it a
//! renderer that does not draw the scene, so the scene's cached assets and level-of-detail
//! memory stay untouched.

use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::{EulerRot, Quat, Vec3, Vec4};
use ember_runtime::core::lookdev::MATERIAL_EXTENSION;
use ember_runtime::core::scene::SceneSettings;
use ember_runtime::core::{
    DirectionalLight, MeshRenderer, MeshSource, Primitive, Transform, World,
};
use ember_runtime::render::{SceneRenderer, instantiate_model, load_model_nodes};
use ember_runtime::renderer::{CameraDesc, GpuContext};

use crate::core::{EditorCore, EditorError, EditorResult};

/// HDRI files larger than this are not previewed (decoding would stall the editor).
const MAX_HDRI_BYTES: u64 = 256 * 1024 * 1024;
/// Smallest and largest preview edge in pixels.
pub const SIZE_RANGE: (u32, u32) = (16, 1024);

/// What a preview shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewKind {
    /// A `.material.ron` on a sphere.
    Material,
    /// A glTF model framed by its bounds.
    Model,
    /// An HDRI sky around a mirror ball.
    Hdri,
}

impl PreviewKind {
    /// The preview kind of an asset path, if it has previews.
    pub fn of(path: &str) -> Option<Self> {
        let p = path.to_ascii_lowercase();
        if p.ends_with(MATERIAL_EXTENSION) {
            Some(Self::Material)
        } else if p.ends_with(".glb") || p.ends_with(".gltf") {
            Some(Self::Model)
        } else if p.ends_with(".hdr") {
            Some(Self::Hdri)
        } else {
            None
        }
    }
}

/// One preview to render.
#[derive(Clone, Debug, PartialEq)]
pub struct PreviewJob {
    /// The asset.
    pub path: String,
    /// Edge length in pixels.
    pub size: u32,
    /// What to draw.
    pub kind: PreviewKind,
    /// Rotation of a model's root from its import settings (Z-up models stand up).
    pub root_rotation: Quat,
}

impl PreviewJob {
    /// The preview of a project asset at `size` pixels (clamped to [`SIZE_RANGE`]).
    pub fn for_asset(core: &EditorCore, path: &str, size: u32) -> EditorResult<Self> {
        let path = ember_runtime::core::assets::normalize_path(path)
            .map_err(|e| EditorError::Invalid(e.to_string()))?;
        let kind = PreviewKind::of(&path).ok_or_else(|| {
            EditorError::Invalid(format!(
                "`{path}` has no preview (materials, .glb/.gltf models and .hdr skies do)"
            ))
        })?;
        let root_rotation = match kind {
            PreviewKind::Model => core
                .model_import_settings(&path)
                .map(|s| s.rotation())
                .unwrap_or(Quat::IDENTITY),
            _ => Quat::IDENTITY,
        };
        Ok(Self {
            path,
            size: size.clamp(SIZE_RANGE.0, SIZE_RANGE.1),
            kind,
            root_rotation,
        })
    }
}

/// Settings of the preview stage: a neutral background lit by the procedural sky (or the
/// previewed HDRI), no fog or eye adaptation.
fn stage_settings(job: &PreviewJob) -> SceneSettings {
    let mut s = SceneSettings::default();
    let env = &mut s.environment;
    match job.kind {
        PreviewKind::Hdri => {
            env.hdri = Some(job.path.clone());
            env.show_skybox = true;
        }
        _ => {
            env.show_skybox = false;
            env.clear_color = Vec3::new(0.035, 0.037, 0.045);
        }
    }
    env.fog.enabled = false;
    env.auto_exposure.enabled = false;
    s
}

/// A world with a key light for the preview.
fn stage_world() -> World {
    let mut world = World::new();
    let sun = world.spawn_named("Preview light");
    let _ = world.insert(
        sun,
        Transform {
            rotation: Quat::from_euler(EulerRot::YXZ, -0.7, -0.75, 0.0),
            ..Transform::default()
        },
    );
    let _ = world.insert(
        sun,
        DirectionalLight {
            cast_shadows: false,
            ..DirectionalLight::default()
        },
    );
    world
}

fn sphere(world: &mut World, renderer: MeshRenderer) {
    let id = world.spawn_named("Preview sphere");
    let _ = world.insert(id, Transform::default());
    let _ = world.insert(
        id,
        MeshRenderer {
            mesh: MeshSource::Primitive(Primitive::Sphere),
            cast_shadows: false,
            ..renderer
        },
    );
}

/// Renders one preview: RGBA8 (sRGB), `job.size`² pixels, top row first.
pub fn render(
    ctx: &GpuContext,
    renderer: &mut SceneRenderer,
    assets: &dyn AssetSource,
    job: &PreviewJob,
) -> Result<Vec<u8>, String> {
    if !(SIZE_RANGE.0..=SIZE_RANGE.1).contains(&job.size) {
        return Err(format!("preview size {} is out of range", job.size));
    }
    // Files changed since the last preview are read again.
    renderer.reload_changed_materials(assets);
    renderer.reload_changed_assets(assets);
    let settings = stage_settings(job);
    let mut world = stage_world();
    let camera = match job.kind {
        PreviewKind::Material => {
            if !assets.exists(&job.path) {
                return Err(format!("{} does not exist", job.path));
            }
            sphere(
                &mut world,
                MeshRenderer {
                    material_asset: Some(job.path.clone()),
                    ..MeshRenderer::default()
                },
            );
            world.update_global_transforms();
            CameraDesc::look_at(Vec3::new(0.0, 0.0, 1.55), Vec3::ZERO, 0.75, 0.05, 20.0)
        }
        PreviewKind::Hdri => {
            let size = assets.size(&job.path).unwrap_or(0);
            if size > MAX_HDRI_BYTES {
                return Err(format!("{} is too large to preview", job.path));
            }
            let mut mirror = MeshRenderer::default();
            mirror.material.base_color = Vec4::ONE;
            mirror.material.metallic = 1.0;
            mirror.material.roughness = 0.06;
            sphere(&mut world, mirror);
            world.update_global_transforms();
            CameraDesc::look_at(Vec3::new(0.0, 0.25, 2.2), Vec3::ZERO, 1.25, 0.05, 50.0)
        }
        PreviewKind::Model => {
            let layout = load_model_nodes(assets, &job.path)?;
            let name = job.path.rsplit('/').next().unwrap_or(&job.path).to_string();
            let root = instantiate_model(&mut world, &layout, &job.path, &name);
            let _ = world.insert(
                root,
                Transform {
                    rotation: job.root_rotation,
                    ..Transform::default()
                },
            );
            world.update_global_transforms();
            let (center, radius) = model_bounds(ctx, renderer, assets, &world)
                .ok_or_else(|| format!("{} has no visible meshes", job.path))?;
            framing_camera(center, radius)
        }
    };
    let pixels = renderer
        .render_to_rgba(
            ctx,
            &world,
            &settings,
            assets,
            camera,
            &[],
            &[],
            job.size,
            job.size,
        )
        .map_err(|e| e.to_string())?;
    for e in renderer.take_errors() {
        log::debug!("preview of {}: {e}", job.path);
    }
    Ok(pixels)
}

/// World-space bounding sphere (centre, radius) of every mesh in `world`.
fn model_bounds(
    ctx: &GpuContext,
    renderer: &mut SceneRenderer,
    assets: &dyn AssetSource,
    world: &World,
) -> Option<(Vec3, f32)> {
    let mut ids = world.entities();
    ids.sort();
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    for id in ids {
        if world.get::<MeshRenderer>(id).is_none() {
            continue;
        }
        let Some(b) = renderer.local_bounds(ctx, assets, world, id) else {
            continue;
        };
        let m = world.global_transform(id).matrix();
        for i in 0..8 {
            let corner = Vec3::new(
                if i & 1 == 0 { b.min.x } else { b.max.x },
                if i & 2 == 0 { b.min.y } else { b.max.y },
                if i & 4 == 0 { b.min.z } else { b.max.z },
            );
            let p = m.transform_point3(corner);
            min = min.min(p);
            max = max.max(p);
        }
    }
    if !(min.is_finite() && max.is_finite()) {
        return None;
    }
    let center = (min + max) * 0.5;
    let radius = ((max - min).length() * 0.5).max(1e-3);
    Some((center, radius))
}

/// A three-quarter view that fits a bounding sphere.
pub fn framing_camera(center: Vec3, radius: f32) -> CameraDesc {
    let fov: f32 = 0.7;
    let distance = radius / (fov * 0.5).sin() * 1.02;
    let dir = Vec3::new(0.8, 0.55, 1.0).normalize();
    let eye = center + dir * distance;
    let near = (distance - radius * 1.5).max(distance * 0.001).max(1e-4);
    let far = distance + radius * 4.0;
    CameraDesc::look_at(eye, center, fov, near, far)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::renderer::wgpu;

    fn editor_with_crate() -> (tempfile::TempDir, EditorCore) {
        let dir = tempfile::tempdir().unwrap();
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../projects/sandbox/assets/models/textured_crate.glb");
        std::fs::create_dir_all(dir.path().join("models")).unwrap();
        std::fs::copy(src, dir.path().join("models/crate.glb")).unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        (dir, core)
    }

    #[test]
    fn only_materials_models_and_skies_have_previews() {
        assert_eq!(
            PreviewKind::of("a/b.material.ron"),
            Some(PreviewKind::Material)
        );
        assert_eq!(PreviewKind::of("m.GLB"), Some(PreviewKind::Model));
        assert_eq!(PreviewKind::of("m.gltf"), Some(PreviewKind::Model));
        assert_eq!(PreviewKind::of("sky.hdr"), Some(PreviewKind::Hdri));
        assert_eq!(PreviewKind::of("t.png"), None);
        assert_eq!(PreviewKind::of("main.scene.ron"), None);
        assert_eq!(PreviewKind::of("m.glb.import.ron"), None);
    }

    #[test]
    fn jobs_validate_the_asset() {
        let (_dir, mut core) = editor_with_crate();
        core.set_model_import_settings(
            "models/crate.glb",
            crate::core::ModelImportSettings {
                up_axis: crate::core::UpAxis::Z,
                ..Default::default()
            },
        )
        .unwrap();
        let job = PreviewJob::for_asset(&core, "models/crate.glb", 5000).unwrap();
        assert_eq!(job.size, SIZE_RANGE.1);
        assert_ne!(job.root_rotation, Quat::IDENTITY, "Z-up stands up");
        assert!(PreviewJob::for_asset(&core, "../x.glb", 64).is_err());
        assert!(PreviewJob::for_asset(&core, "a.png", 64).is_err());
    }

    #[test]
    fn framing_fits_the_bounds() {
        let cam = framing_camera(Vec3::new(1.0, 2.0, 3.0), 2.0);
        let d = cam.position.distance(Vec3::new(1.0, 2.0, 3.0));
        assert!(d > 2.0 / (0.35f32).sin() && d < 2.0 / (0.35f32).sin() * 1.1);
        assert!(cam.near > 0.0 && cam.near < d - 2.0 && cam.far > d + 2.0);
    }

    #[test]
    fn previews_render_on_the_gpu() {
        let Ok(gpu) = GpuContext::new_headless() else {
            log::warn!("no GPU adapter: skipping the preview render test");
            return;
        };
        let (_dir, mut core) = editor_with_crate();
        core.create_material(
            "red.material.ron",
            Some(serde_json::json!({"base_color": [1.0, 0.0, 0.0, 1.0], "roughness": 0.4})),
            false,
        )
        .unwrap();
        let mut renderer = SceneRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
        let job = PreviewJob::for_asset(&core, "red.material.ron", 64).unwrap();
        let pixels = render(&gpu, &mut renderer, core.assets.as_ref(), &job).unwrap();
        assert_eq!(pixels.len(), 64 * 64 * 4);
        let centre = &pixels[(32 * 64 + 32) * 4..][..4];
        assert!(
            centre[0] > 60 && centre[0] > centre[1] * 2 && centre[0] > centre[2] * 2,
            "a red sphere in the middle: {centre:?}"
        );
        let corner = &pixels[..4];
        assert!(corner[0] < 40, "dark background: {corner:?}");

        let job = PreviewJob::for_asset(&core, "models/crate.glb", 64).unwrap();
        let pixels = render(&gpu, &mut renderer, core.assets.as_ref(), &job).unwrap();
        let centre = &pixels[(32 * 64 + 32) * 4..][..4];
        assert!(
            centre[..3].iter().map(|c| u32::from(*c)).sum::<u32>() > 60,
            "the crate fills the middle: {centre:?}"
        );

        let missing = PreviewJob {
            path: "nope.glb".into(),
            ..job
        };
        assert!(render(&gpu, &mut renderer, core.assets.as_ref(), &missing).is_err());
    }
}
