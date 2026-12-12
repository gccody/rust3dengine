//! Shared helpers for the GPU integration tests.

#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::OnceLock;

use ember_renderer::glam::{Mat4, Vec2, Vec3, Vec4};
use ember_renderer::wgpu;
use ember_renderer::{
    CameraDesc, DrawItem, FrameDesc, GpuContext, MaterialParams, MeshData, MeshHandle,
    RenderSettings, Renderer,
};

/// Output format used by the tests.
pub const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;

/// Returns the shared GPU context, or `None` (after logging) when the machine has no usable
/// adapter so GPU tests can skip gracefully on CI.
///
/// All tests of a binary share one device, like the engine does (one device per process),
/// for speed. `tests/device_lifecycle.rs` checks that per-test devices are safe too.
pub fn gpu() -> Option<GpuContext> {
    static CONTEXT: OnceLock<Option<GpuContext>> = OnceLock::new();
    let ctx = CONTEXT.get_or_init(|| match GpuContext::new_headless() {
        Ok(ctx) => Some(ctx),
        Err(e) => {
            eprintln!("skipping GPU tests: {e}");
            None
        }
    });
    ctx.clone()
}

/// `gpu()` + a renderer, or `None` to skip.
pub fn setup() -> Option<(GpuContext, Renderer)> {
    let ctx = gpu()?;
    let renderer = Renderer::new(&ctx, FORMAT).expect("renderer creation");
    Some((ctx, renderer))
}

/// Path of the sandbox assets directory.
pub fn assets_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/sandbox/assets")
}

/// Shipped HDRI bytes.
pub fn hdri() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| {
        std::fs::read(assets_dir().join("hdri/kloofendal_48d_partly_cloudy_puresky_1k.hdr"))
            .expect("sandbox HDRI")
    })
}

/// Simple RGBA8 image wrapper with sampling helpers.
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl Image {
    pub fn new(width: u32, height: u32, pixels: Vec<u8>) -> Self {
        assert_eq!(pixels.len(), (width * height * 4) as usize, "readback size");
        Self {
            width,
            height,
            pixels,
        }
    }

    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * self.width + x) * 4) as usize;
        [
            self.pixels[i],
            self.pixels[i + 1],
            self.pixels[i + 2],
            self.pixels[i + 3],
        ]
    }

    /// Relative luminance (0-255 scale, on sRGB-encoded values).
    pub fn luma(&self, x: u32, y: u32) -> f32 {
        let p = self.pixel(x, y);
        0.2126 * f32::from(p[0]) + 0.7152 * f32::from(p[1]) + 0.0722 * f32::from(p[2])
    }

    /// Mean luminance over a square window centered at (x, y).
    pub fn mean_luma(&self, x: u32, y: u32, radius: u32) -> f32 {
        let mut sum = 0.0;
        let mut n = 0.0;
        for yy in y.saturating_sub(radius)..=(y + radius).min(self.height - 1) {
            for xx in x.saturating_sub(radius)..=(x + radius).min(self.width - 1) {
                sum += self.luma(xx, yy);
                n += 1.0;
            }
        }
        sum / n
    }

    /// Mean color over a window.
    pub fn mean_rgb(&self, x: u32, y: u32, radius: u32) -> Vec3 {
        let mut sum = Vec3::ZERO;
        let mut n = 0.0;
        for yy in y.saturating_sub(radius)..=(y + radius).min(self.height - 1) {
            for xx in x.saturating_sub(radius)..=(x + radius).min(self.width - 1) {
                let p = self.pixel(xx, yy);
                sum += Vec3::new(f32::from(p[0]), f32::from(p[1]), f32::from(p[2]));
                n += 1.0;
            }
        }
        sum / n
    }

    pub fn total_luma(&self) -> f32 {
        let mut sum = 0.0;
        for y in 0..self.height {
            for x in 0..self.width {
                sum += self.luma(x, y);
            }
        }
        sum / (self.width * self.height) as f32
    }

    /// Writes the image next to the test binaries for manual inspection.
    pub fn save(&self, name: &str) {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("render-tests");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(format!("{name}.png"));
        image::save_buffer(
            &path,
            &self.pixels,
            self.width,
            self.height,
            image::ExtendedColorType::Rgba8,
        )
        .expect("save png");
    }
}

/// Renders a frame and wraps the result.
pub fn render(
    renderer: &mut Renderer,
    ctx: &GpuContext,
    frame: &FrameDesc<'_>,
    w: u32,
    h: u32,
) -> Image {
    let pixels = renderer
        .render_to_rgba(ctx, frame, w, h)
        .expect("render_to_rgba");
    Image::new(w, h, pixels)
}

/// Projects a world point to pixel coordinates for the given camera and image size.
pub fn project(camera: &CameraDesc, w: u32, h: u32, p: Vec3) -> (u32, u32) {
    let clip = camera.projection(w as f32 / h as f32) * camera.view * p.extend(1.0);
    let ndc = clip.truncate() / clip.w;
    let x = (ndc.x * 0.5 + 0.5) * w as f32;
    let y = (0.5 - ndc.y * 0.5) * h as f32;
    (
        x.clamp(0.0, (w - 1) as f32) as u32,
        y.clamp(0.0, (h - 1) as f32) as u32,
    )
}

/// Settings with every optional effect off (deterministic comparisons).
pub fn plain_settings() -> RenderSettings {
    let mut s = RenderSettings::default();
    s.bloom.enabled = false;
    s.ssao.enabled = false;
    s.shadows.enabled = false;
    s
}

pub fn draw(
    mesh: MeshHandle,
    material: MaterialParams,
    transform: Mat4,
    cast_shadows: bool,
) -> DrawItem {
    DrawItem {
        mesh,
        material,
        transform,
        cast_shadows,
        single_sided_shadows: false,
        decal_layers: ember_renderer::DEFAULT_DECAL_LAYERS,
        deform: None,
        fade: 0.0,
        lod: ember_renderer::DrawLod::ALL,
        lightmap: None,
    }
}

pub fn gray(v: f32, roughness: f32) -> MaterialParams {
    MaterialParams::color(Vec4::new(v, v, v, 1.0), 0.0, roughness)
}

pub fn ground(renderer: &mut Renderer, ctx: &GpuContext, size: f32) -> MeshHandle {
    renderer.create_mesh(ctx, &MeshData::plane(Vec2::splat(size), 0))
}
