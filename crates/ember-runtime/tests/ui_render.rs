//! Headless GPU tests of the retained UI's pixels: 9-slice corners keep their size, fills
//! cover the right fraction, clip rects cut children, custom fonts are used, and colors and
//! alpha blending are correct in an sRGB target. Skipped without a GPU adapter.

use std::sync::{Arc, OnceLock};

use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::glam::{Vec2, Vec3, Vec4};
use ember_runtime::core::scene::SceneSettings;
use ember_runtime::core::ui::{UiCanvas, UiFillMethod, UiImage, UiRect, UiScaleMode, UiText};
use ember_runtime::core::{EntityId, World};
use ember_runtime::render::SceneRenderer;
use ember_runtime::renderer::{CameraDesc, GpuContext, wgpu};
use ember_runtime::ui::layout::UiResources;

struct Gpu {
    ctx: GpuContext,
    renderer: SceneRenderer,
}

/// One GPU device for the whole test binary, for speed (a device takes a few hundred
/// milliseconds to create). Per-test devices would be safe too: `GpuContext` serialises
/// device creation and teardown process-wide (`ember-renderer/tests/device_lifecycle.rs`).
fn shared_context() -> Option<GpuContext> {
    static CTX: OnceLock<Option<GpuContext>> = OnceLock::new();
    CTX.get_or_init(|| match GpuContext::new_headless() {
        Ok(ctx) => Some(ctx),
        Err(e) => {
            eprintln!("skipping GPU test: {e}");
            None
        }
    })
    .clone()
}

fn gpu() -> Option<Gpu> {
    let ctx = shared_context()?;
    let renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    Some(Gpu { ctx, renderer })
}

fn black_settings() -> SceneSettings {
    let mut s = SceneSettings::default();
    s.environment.hdri = None;
    s.environment.show_skybox = false;
    s.environment.clear_color = Vec3::ZERO;
    s.environment.bloom.enabled = false;
    s.environment.ssao.enabled = false;
    s
}

struct Image {
    w: u32,
    pixels: Vec<u8>,
}

impl Image {
    fn at(&self, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * self.w + x) * 4) as usize;
        [
            self.pixels[i],
            self.pixels[i + 1],
            self.pixels[i + 2],
            self.pixels[i + 3],
        ]
    }

    fn rgb(&self, x: u32, y: u32) -> [u8; 3] {
        let p = self.at(x, y);
        [p[0], p[1], p[2]]
    }

    /// Columns in which row band `y0..y1` has any non-black pixel.
    fn lit_extent(&self, y0: u32, y1: u32) -> Option<(u32, u32)> {
        let mut lo = None;
        let mut hi = None;
        for x in 0..self.w {
            if (y0..y1).any(|y| self.rgb(x, y).iter().any(|&c| c > 40)) {
                lo.get_or_insert(x);
                hi = Some(x);
            }
        }
        Some((lo?, hi?))
    }
}

fn render(g: &mut Gpu, world: &World, assets: &dyn AssetSource, w: u32, h: u32) -> Image {
    let camera = CameraDesc::look_at(Vec3::new(0.0, 0.0, 5.0), Vec3::ZERO, 1.0, 0.1, 50.0);
    let mut res = UiResources::default();
    let (_, cmds) = ember_runtime::ui::preview(
        world,
        assets,
        &mut res,
        Vec2::new(w as f32, h as f32),
        1.0,
        &camera,
        false,
    );
    assert!(res.take_errors().is_empty());
    let empty = World::new();
    let pixels = g
        .renderer
        .render_to_rgba(
            &g.ctx,
            &empty,
            &black_settings(),
            assets,
            camera,
            &[],
            &cmds,
            w,
            h,
        )
        .unwrap();
    Image { w, pixels }
}

fn canvas(world: &mut World) -> EntityId {
    let c = world.spawn_named("Canvas");
    world
        .insert(
            c,
            UiCanvas {
                scale_mode: UiScaleMode::ConstantPixelSize,
                ..UiCanvas::default()
            },
        )
        .unwrap();
    c
}

fn top_left(pos: Vec2, size: Vec2) -> UiRect {
    UiRect {
        anchor_min: Vec2::ZERO,
        anchor_max: Vec2::ZERO,
        pivot: Vec2::ZERO,
        position: pos,
        size,
        ..UiRect::default()
    }
}

fn element(world: &mut World, parent: EntityId, rect: UiRect, image: UiImage) -> EntityId {
    let e = world.spawn_named("el");
    world.set_parent(e, Some(parent)).unwrap();
    world.insert(e, rect).unwrap();
    world.insert(e, image).unwrap();
    e
}

/// A 64×64 texture: a 16-texel red border around a green centre.
fn bordered_texture(dir: &std::path::Path) {
    let img = image::RgbaImage::from_fn(64, 64, |x, y| {
        let border = !(16..48).contains(&x) || !(16..48).contains(&y);
        if border {
            image::Rgba([255, 0, 0, 255])
        } else {
            image::Rgba([0, 255, 0, 255])
        }
    });
    img.save(dir.join("border.png")).unwrap();
}

const RED: [u8; 3] = [255, 0, 0];
const GREEN: [u8; 3] = [0, 255, 0];
const BLACK: [u8; 3] = [0, 0, 0];

#[test]
fn nine_slice_corners_stay_unscaled() {
    let Some(mut g) = gpu() else { return };
    let dir = tempfile::tempdir().unwrap();
    bordered_texture(dir.path());
    let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(dir.path()));
    let mut w = World::new();
    let c = canvas(&mut w);
    let sliced = UiImage {
        image: "border.png".into(),
        slice_border: Vec4::splat(16.0),
        ..UiImage::default()
    };
    let e = element(
        &mut w,
        c,
        top_left(Vec2::ZERO, Vec2::new(400.0, 300.0)),
        sliced.clone(),
    );
    let img = render(&mut g, &w, assets.as_ref(), 420, 320);
    assert_eq!(img.rgb(8, 8), RED, "corner");
    assert_eq!(img.rgb(28, 28), GREEN, "the corner is 16 px, not scaled");
    assert_eq!(img.rgb(200, 8), RED, "top edge");
    assert_eq!(img.rgb(8, 150), RED, "left edge");
    assert_eq!(img.rgb(200, 150), GREEN, "centre");
    assert_eq!(img.rgb(391, 291), RED, "bottom-right corner");
    assert_eq!(img.rgb(371, 271), GREEN);
    assert_eq!(img.rgb(410, 310), BLACK, "outside");
    // A smaller element keeps the same corner size.
    w.insert(e, top_left(Vec2::ZERO, Vec2::new(120.0, 80.0)))
        .unwrap();
    let img = render(&mut g, &w, assets.as_ref(), 420, 320);
    assert_eq!(img.rgb(8, 8), RED);
    assert_eq!(img.rgb(28, 28), GREEN);
    assert_eq!(img.rgb(111, 71), RED);
    // Without slicing the border scales with the element (a quarter of its size).
    w.insert(
        e,
        UiImage {
            slice_border: Vec4::ZERO,
            ..sliced
        },
    )
    .unwrap();
    w.insert(e, top_left(Vec2::ZERO, Vec2::new(400.0, 300.0)))
        .unwrap();
    let img = render(&mut g, &w, assets.as_ref(), 420, 320);
    assert_eq!(img.rgb(28, 28), RED, "unsliced border is 100 px wide");
    assert_eq!(img.rgb(200, 150), GREEN);
}

#[test]
fn fill_amounts_cover_the_right_fraction() {
    let Some(mut g) = gpu() else { return };
    let dir = tempfile::tempdir().unwrap();
    let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(dir.path()));
    let mut w = World::new();
    let c = canvas(&mut w);
    let white = |method, amount| UiImage {
        fill_method: method,
        fill_amount: amount,
        ..UiImage::default()
    };
    element(
        &mut w,
        c,
        top_left(Vec2::ZERO, Vec2::new(200.0, 40.0)),
        white(UiFillMethod::Horizontal, 0.3),
    );
    element(
        &mut w,
        c,
        top_left(Vec2::new(0.0, 60.0), Vec2::new(40.0, 200.0)),
        white(UiFillMethod::Vertical, 0.25),
    );
    element(
        &mut w,
        c,
        top_left(Vec2::new(100.0, 100.0), Vec2::new(100.0, 100.0)),
        white(UiFillMethod::Radial, 0.25),
    );
    let img = render(&mut g, &w, assets.as_ref(), 256, 256);
    let lit = |x, y| img.rgb(x, y) == [255, 255, 255];
    let dark = |x, y| img.rgb(x, y) == BLACK;
    // Horizontal 30% of 200 px.
    assert!(lit(5, 20) && lit(57, 20), "filled part");
    assert!(dark(63, 20) && dark(150, 20), "empty part");
    // Vertical 25% of 200 px, from the bottom.
    assert!(lit(20, 255) && lit(20, 213), "bottom quarter");
    assert!(dark(20, 205) && dark(20, 100));
    // Radial quarter from 12 o'clock clockwise: the top-right quadrant.
    assert!(lit(175, 125), "top-right quadrant");
    assert!(dark(125, 125) && dark(175, 175) && dark(125, 175));
}

#[test]
fn clip_rects_cut_children() {
    let Some(mut g) = gpu() else { return };
    let dir = tempfile::tempdir().unwrap();
    let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(dir.path()));
    let mut w = World::new();
    let c = canvas(&mut w);
    let mask = element(
        &mut w,
        c,
        UiRect {
            clip_children: true,
            ..top_left(Vec2::new(50.0, 50.0), Vec2::new(100.0, 100.0))
        },
        UiImage {
            color: Vec4::new(0.0, 0.0, 1.0, 1.0),
            ..UiImage::default()
        },
    );
    element(
        &mut w,
        mask,
        UiRect::centered(Vec2::ZERO, Vec2::new(400.0, 400.0)),
        UiImage {
            color: Vec4::new(1.0, 0.0, 0.0, 1.0),
            ..UiImage::default()
        },
    );
    let img = render(&mut g, &w, assets.as_ref(), 256, 256);
    let reddish = |p: [u8; 3]| p[0] > 250 && p[1] < 4 && p[2] < 4;
    assert!(
        reddish(img.rgb(100, 100)),
        "inside the mask: {:?}",
        img.rgb(100, 100)
    );
    assert!(reddish(img.rgb(52, 52)));
    assert_eq!(img.rgb(20, 20), BLACK, "outside the mask");
    assert_eq!(img.rgb(200, 200), BLACK);
    assert_eq!(img.rgb(100, 155), BLACK);
}

#[test]
fn custom_fonts_render() {
    let Some(mut g) = gpu() else { return };
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/sandbox");
    let assets = FsAssetSource::new(&dir);
    let draw = |g: &mut Gpu, font: &str| {
        let mut w = World::new();
        let c = canvas(&mut w);
        let e = w.spawn_named("text");
        w.set_parent(e, Some(c)).unwrap();
        w.insert(e, top_left(Vec2::new(10.0, 10.0), Vec2::new(480.0, 60.0)))
            .unwrap();
        w.insert(
            e,
            UiText {
                text: "iiiiiiii".into(),
                font: font.into(),
                size: 40.0,
                wrap: false,
                ..UiText::default()
            },
        )
        .unwrap();
        render(g, &w, &assets, 500, 80)
    };
    let mono = draw(&mut g, "assets/fonts/JetBrainsMono-Regular.ttf");
    let builtin = draw(&mut g, "");
    let (m0, m1) = mono.lit_extent(10, 70).expect("monospace text drawn");
    let (b0, b1) = builtin.lit_extent(10, 70).expect("built-in text drawn");
    let (mw, bw) = (m1 - m0, b1 - b0);
    // Eight `i`s are as wide as eight of any glyph in a monospace font.
    assert!(
        mw as f32 > bw as f32 * 1.5,
        "mono {mw} px vs built-in {bw} px"
    );
    assert!(m0 >= 10 && b0 >= 10, "text starts inside its rect");
}

#[test]
fn srgb_colors_and_premultiplied_blending() {
    let Some(mut g) = gpu() else { return };
    let dir = tempfile::tempdir().unwrap();
    let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(dir.path()));
    let mut w = World::new();
    let c = canvas(&mut w);
    element(
        &mut w,
        c,
        top_left(Vec2::ZERO, Vec2::new(50.0, 50.0)),
        UiImage {
            color: Vec4::new(0.5, 0.5, 0.5, 1.0),
            ..UiImage::default()
        },
    );
    element(
        &mut w,
        c,
        top_left(Vec2::new(60.0, 0.0), Vec2::new(50.0, 50.0)),
        UiImage {
            color: Vec4::new(1.0, 1.0, 1.0, 0.5),
            ..UiImage::default()
        },
    );
    // Half-transparent red over opaque green.
    element(
        &mut w,
        c,
        top_left(Vec2::new(120.0, 0.0), Vec2::new(50.0, 50.0)),
        UiImage {
            color: Vec4::new(0.0, 1.0, 0.0, 1.0),
            ..UiImage::default()
        },
    );
    element(
        &mut w,
        c,
        top_left(Vec2::new(120.0, 0.0), Vec2::new(50.0, 50.0)),
        UiImage {
            color: Vec4::new(1.0, 0.0, 0.0, 0.5),
            ..UiImage::default()
        },
    );
    let img = render(&mut g, &w, assets.as_ref(), 200, 64);
    let close = |p: [u8; 3], e: [u8; 3]| {
        p.iter()
            .zip(e)
            .all(|(a, b)| (*a as i32 - b as i32).abs() <= 3)
    };
    // Display-space colors are stored as such in an sRGB target.
    assert!(
        close(img.rgb(25, 25), [128, 128, 128]),
        "{:?}",
        img.rgb(25, 25)
    );
    // Colors are premultiplied in display space (50% white over black stores 128)...
    assert!(
        close(img.rgb(85, 25), [128, 128, 128]),
        "{:?}",
        img.rgb(85, 25)
    );
    // ...and composited over the target in linear light, so a translucent layer keeps the
    // destination's brightness instead of darkening it (half of linear green is 188).
    assert!(
        close(img.rgb(145, 25), [128, 188, 0]),
        "{:?}",
        img.rgb(145, 25)
    );
    // Determinism: the same UI renders the same pixels.
    let again = render(&mut g, &w, assets.as_ref(), 200, 64);
    assert_eq!(img.pixels, again.pixels);
}

/// A world with a glowing blue wall covering the left half of the view (x < 0, z = 0) and a
/// red world-space canvas (4 m × 2 m) centred at depth `z`.
fn wall_and_world_canvas(z: f32, depth_test: bool) -> World {
    use ember_runtime::core::{Material, MeshRenderer, Primitive, Transform, ui::UiRenderMode};
    let mut world = World::new();
    let wall = world.spawn_named("Wall");
    world
        .insert(
            wall,
            MeshRenderer::primitive(
                Primitive::Cube,
                Material {
                    base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
                    emissive: Vec3::new(0.0, 0.0, 1.0),
                    emissive_strength: 1.0,
                    ..Material::default()
                },
            ),
        )
        .unwrap();
    let mut t = Transform::from_translation(Vec3::new(-3.0, 0.0, 0.0));
    t.scale = Vec3::new(6.0, 8.0, 0.2);
    world.insert(wall, t).unwrap();
    let c = world.spawn_named("World Canvas");
    world
        .insert(
            c,
            UiCanvas {
                render_mode: UiRenderMode::WorldSpace,
                reference_resolution: Vec2::new(400.0, 200.0),
                world_scale: 0.01,
                depth_test,
                ..UiCanvas::default()
            },
        )
        .unwrap();
    world
        .insert(c, Transform::from_translation(Vec3::new(0.0, 0.0, z)))
        .unwrap();
    element(
        &mut world,
        c,
        UiRect::stretch(),
        UiImage {
            color: Vec4::new(1.0, 0.0, 0.0, 1.0),
            ..UiImage::default()
        },
    );
    world.update_global_transforms();
    world
}

/// Renders `world`'s scene and UI together (the wall and the canvas).
fn render_scene(g: &mut Gpu, world: &World, w: u32, h: u32) -> Image {
    let camera = CameraDesc::look_at(Vec3::new(0.0, 0.0, 5.0), Vec3::ZERO, 1.0, 0.1, 50.0);
    let assets = FsAssetSource::new(std::env::temp_dir());
    let mut res = UiResources::default();
    let (_, cmds) = ember_runtime::ui::preview(
        world,
        &assets,
        &mut res,
        Vec2::new(w as f32, h as f32),
        1.0,
        &camera,
        false,
    );
    let pixels = g
        .renderer
        .render_to_rgba(
            &g.ctx,
            world,
            &black_settings(),
            &assets,
            camera,
            &[],
            &cmds,
            w,
            h,
        )
        .unwrap();
    Image { w, pixels }
}

#[test]
fn world_space_canvases_hide_behind_scene_geometry() {
    let Some(mut g) = gpu() else { return };
    let (w, h) = (256, 128);
    let (left, right, mid) = (w / 2 - 20, w / 2 + 20, h / 2);
    let red = |p: [u8; 3]| p[0] > 180 && p[1] < 60 && p[2] < 60;
    let wall = |p: [u8; 3]| p[2] > 40 && p[0] < 40;

    // Behind the wall: hidden where the wall is in front, drawn where it is not.
    let img = render_scene(&mut g, &wall_and_world_canvas(-1.0, true), w, h);
    assert!(wall(img.rgb(left, mid)), "{:?}", img.rgb(left, mid));
    assert!(red(img.rgb(right, mid)), "{:?}", img.rgb(right, mid));
    // The cut follows the wall's edge (the screen centre).
    assert!(wall(img.rgb(w / 2 - 3, mid)) && red(img.rgb(w / 2 + 3, mid)));

    // In front of the wall: drawn over it.
    let img = render_scene(&mut g, &wall_and_world_canvas(1.0, true), w, h);
    assert!(red(img.rgb(left, mid)), "{:?}", img.rgb(left, mid));
    assert!(red(img.rgb(right, mid)));

    // Without the depth test the canvas draws over everything, as before.
    let img = render_scene(&mut g, &wall_and_world_canvas(-1.0, false), w, h);
    assert!(red(img.rgb(left, mid)), "{:?}", img.rgb(left, mid));
    assert!(red(img.rgb(right, mid)));
}

/// Renders `world`'s scene and UI the way `ember-player` does (prepare, then record into
/// the target) at render scale `scale`.
fn render_live(g: &mut Gpu, world: &World, w: u32, h: u32, scale: f32) -> Image {
    let camera = CameraDesc::look_at(Vec3::new(0.0, 0.0, 5.0), Vec3::ZERO, 1.0, 0.1, 50.0);
    let assets = FsAssetSource::new(std::env::temp_dir());
    let mut res = UiResources::default();
    let (_, cmds) = ember_runtime::ui::preview(
        world,
        &assets,
        &mut res,
        Vec2::new(w as f32, h as f32),
        1.0,
        &camera,
        false,
    );
    g.renderer.set_render_scale(scale);
    let prepared = g.renderer.prepare(
        &g.ctx,
        world,
        &black_settings(),
        &assets,
        camera,
        &[],
        &[],
        w,
        h,
    );
    let texture = g.ctx.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("live target"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let mut encoder = g.renderer.record(&g.ctx, prepared, &cmds, &view);
    let padded = (w * 4).div_ceil(256) * 256;
    let buffer = g.ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("live readback"),
        size: u64::from(padded * h),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded),
                rows_per_image: Some(h),
            },
        },
        wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
    );
    let start = std::time::Instant::now();
    g.ctx.queue.submit([encoder.finish()]);
    g.renderer.submitted(start, start.elapsed());
    g.renderer.set_render_scale(1.0);
    buffer.map_async(wgpu::MapMode::Read, .., |r| r.unwrap());
    g.ctx
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    let mapped = buffer.get_mapped_range(..).unwrap();
    let pixels = mapped
        .chunks(padded as usize)
        .take(h as usize)
        .flat_map(|row| row[..w as usize * 4].to_vec())
        .collect();
    Image { w, pixels }
}

/// At a render scale the scene (and its depth buffer) has another size than the target the
/// HUD is drawn into: depth-tested canvases still hide behind the scene where it is in front.
#[test]
fn world_space_canvases_hide_behind_a_scaled_scene() {
    let Some(mut g) = gpu() else { return };
    let (w, h) = (256, 128);
    let (left, right, mid) = (w / 2 - 20, w / 2 + 20, h / 2);
    let red = |p: [u8; 3]| p[0] > 180 && p[1] < 60 && p[2] < 60;
    let wall = |p: [u8; 3]| p[2] > 40 && p[0] < 40;
    for scale in [1.0, 0.5, 2.0] {
        let img = render_live(&mut g, &wall_and_world_canvas(-1.0, true), w, h, scale);
        assert!(
            wall(img.rgb(left, mid)),
            "{scale}: {:?}",
            img.rgb(left, mid)
        );
        assert!(
            red(img.rgb(right, mid)),
            "{scale}: {:?}",
            img.rgb(right, mid)
        );
        assert!(
            wall(img.rgb(w / 2 - 4, mid)) && red(img.rgb(w / 2 + 4, mid)),
            "{scale}: the cut follows the wall's edge"
        );
        let img = render_live(&mut g, &wall_and_world_canvas(1.0, true), w, h, scale);
        assert!(red(img.rgb(left, mid)), "{scale}: in front of the wall");
    }
}

#[test]
fn hebrew_paragraphs_start_at_the_right_edge() {
    let Some(mut g) = gpu() else { return };
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/sandbox");
    let assets = FsAssetSource::new(&dir);
    let draw = |g: &mut Gpu, text: &str| {
        let mut w = World::new();
        let c = canvas(&mut w);
        let e = w.spawn_named("text");
        w.set_parent(e, Some(c)).unwrap();
        w.insert(e, top_left(Vec2::new(10.0, 10.0), Vec2::new(480.0, 60.0)))
            .unwrap();
        w.insert(
            e,
            UiText {
                text: text.into(),
                font: "assets/fonts/NotoSansHebrew-Regular.ttf".into(),
                size: 36.0,
                wrap: false,
                ..UiText::default()
            },
        )
        .unwrap();
        render(g, &w, &assets, 500, 80)
    };
    // "Hello world": a right-to-left paragraph starts at the right edge of its (start-aligned)
    // rect, and its glyphs come from the Hebrew font (the built-in fonts have none, which
    // would leave it blank or as boxes of a different width).
    let hebrew = draw(&mut g, "שלום עולם");
    let (h0, h1) = hebrew.lit_extent(10, 70).expect("Hebrew text drawn");
    assert!(h1 > 440 && h1 <= 492, "ends at the right edge: {h0}..{h1}");
    assert!(h0 > 200, "short paragraph stays on the right: {h0}..{h1}");
    // Latin text in the same element still starts at the left.
    let latin = draw(&mut g, "-- --");
    let (l0, _) = latin.lit_extent(10, 70).expect("dashes drawn");
    assert!(l0 < 60, "{l0}");
}

#[test]
fn fallback_fonts_draw_the_glyphs_the_font_lacks() {
    let Some(mut g) = gpu() else { return };
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/sandbox");
    let assets = FsAssetSource::new(&dir);
    let draw = |g: &mut Gpu, font: &str, fallbacks: &[&str]| {
        let mut w = World::new();
        let c = canvas(&mut w);
        let e = w.spawn_named("text");
        w.set_parent(e, Some(c)).unwrap();
        w.insert(e, top_left(Vec2::new(10.0, 10.0), Vec2::new(480.0, 60.0)))
            .unwrap();
        w.insert(
            e,
            UiText {
                text: "iiiiiiii".into(),
                font: font.into(),
                fallback_fonts: fallbacks.iter().map(|f| f.to_string()).collect(),
                size: 36.0,
                wrap: false,
                ..UiText::default()
            },
        )
        .unwrap();
        render(g, &w, &assets, 500, 80)
            .lit_extent(10, 70)
            .expect("text drawn")
    };
    const HEBREW: &str = "assets/fonts/NotoSansHebrew-Regular.ttf";
    const MONO: &str = "assets/fonts/JetBrainsMono-Regular.ttf";
    // The Hebrew font has no Latin letters: alone, the narrow built-in "i" is drawn; with
    // the monospace font as fallback, its wide "i" cell is.
    let alone = draw(&mut g, HEBREW, &[]);
    let chained = draw(&mut g, HEBREW, &[MONO]);
    let mono = draw(&mut g, MONO, &[]);
    let width = |(a, b): (u32, u32)| b - a;
    assert!(width(alone) * 3 < width(mono) * 2, "{alone:?} vs {mono:?}");
    assert!(
        width(chained).abs_diff(width(mono)) <= 2,
        "{chained:?} vs {mono:?}"
    );
}

#[test]
fn rotated_clip_parents_cut_images_and_text_exactly() {
    let Some(mut g) = gpu() else { return };
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/sandbox");
    let assets = FsAssetSource::new(&dir);
    let mut w = World::new();
    let c = canvas(&mut w);
    // A 100×100 mask rotated by 45° about the centre of the 256×256 target: a diamond with
    // a half-diagonal of 70.7 px, whose bounding box is twice as large.
    let mask = element(
        &mut w,
        c,
        UiRect {
            size: Vec2::new(100.0, 100.0),
            rotation: 45.0,
            clip_children: true,
            ..UiRect::default()
        },
        UiImage {
            color: Vec4::new(0.0, 0.0, 0.0, 0.0),
            ..UiImage::default()
        },
    );
    // A red child covering everything, and white text across the middle (unrotated
    // relative to the screen: rotated back by -45°).
    element(
        &mut w,
        mask,
        UiRect::centered(Vec2::ZERO, Vec2::new(400.0, 400.0)),
        UiImage {
            color: Vec4::new(1.0, 0.0, 0.0, 0.5),
            ..UiImage::default()
        },
    );
    let text = w.spawn_named("text");
    w.set_parent(text, Some(mask)).unwrap();
    w.insert(
        text,
        UiRect {
            size: Vec2::new(400.0, 60.0),
            rotation: -45.0,
            ..UiRect::default()
        },
    )
    .unwrap();
    w.insert(
        text,
        UiText {
            text: "MMMMMMMMMMMMMMMMMMMM".into(),
            size: 48.0,
            wrap: false,
            color: Vec4::ONE,
            valign: ember_runtime::core::ui::UiVAlign::Middle,
            ..UiText::default()
        },
    )
    .unwrap();
    let img = render(&mut g, &w, &assets, 256, 256);
    let centre = Vec2::splat(128.0);
    let diamond = |x: u32, y: u32| {
        let d = (Vec2::new(x as f32 + 0.5, y as f32 + 0.5) - centre).abs();
        d.x + d.y
    };
    let (mut lit_inside, mut text_inside) = (0, 0);
    for y in 0..256 {
        for x in 0..256 {
            let p = img.rgb(x, y);
            let r = diamond(x, y);
            if r > 70.7 + 1.5 {
                assert_eq!(p, BLACK, "({x}, {y}) is outside the diamond");
            } else if r < 70.7 - 1.5 {
                lit_inside += u32::from(p[0] > 100);
                text_inside += u32::from(p[1] > 200 && p[2] > 200);
            }
        }
    }
    // The diamond holds 2 × 70.7² ≈ 10000 pixels.
    assert!(lit_inside > 9000, "{lit_inside}");
    assert!(text_inside > 200, "the text is drawn inside: {text_inside}");
}

#[test]
fn world_canvases_partly_behind_the_camera_draw_their_visible_part() {
    use ember_runtime::core::{Transform, glam::Quat, ui::UiRenderMode};
    let Some(mut g) = gpu() else { return };
    let mut w = World::new();
    let c = w.spawn_named("Floor");
    // A 20 m floor 1 m under the camera (at z = 5, looking down -Z), from z = -5 to 15: the
    // part from z = 5 on is behind the camera.
    w.insert(
        c,
        UiCanvas {
            render_mode: UiRenderMode::WorldSpace,
            reference_resolution: Vec2::new(2000.0, 2000.0),
            world_scale: 0.01,
            depth_test: false,
            ..UiCanvas::default()
        },
    )
    .unwrap();
    let mut t = Transform::from_translation(Vec3::new(0.0, -1.0, 5.0));
    t.rotation = Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2);
    w.insert(c, t).unwrap();
    element(
        &mut w,
        c,
        UiRect::stretch(),
        UiImage {
            color: Vec4::new(1.0, 0.0, 0.0, 1.0),
            ..UiImage::default()
        },
    );
    w.update_global_transforms();
    let dir = tempfile::tempdir().unwrap();
    let img = render(&mut g, &w, &FsAssetSource::new(dir.path()), 200, 100);
    let red = |p: [u8; 3]| p[0] > 200 && p[1] < 30 && p[2] < 30;
    // The floor fills the view below the horizon (the screen's middle row) and nothing
    // above it: the part behind the camera is neither drawn nor mirrored into the sky.
    for x in [5, 100, 195] {
        assert!(
            red(img.rgb(x, 95)),
            "floor at ({x}, 95): {:?}",
            img.rgb(x, 95)
        );
        assert_eq!(img.rgb(x, 5), BLACK, "sky at ({x}, 5)");
    }
    assert!(red(img.rgb(100, 60)));
}
