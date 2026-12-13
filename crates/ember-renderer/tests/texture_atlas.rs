//! Atlas materials (`MaterialParams::atlas`): a UV's whole part picks an atlas cell and the
//! rest repeats within it, so one quad can show a cell's texture several times (what a
//! greedy-meshed voxel face needs). One 3 x 2 quad addressing a cell must look exactly like
//! six unit quads with plain texture coordinates on the same cell's texture.

mod common;

use common::*;
use ember_renderer::glam::{Mat4, Vec2, Vec3, Vec4};
use ember_renderer::{
    CameraDesc, DebugView, FrameDesc, GpuContext, MaterialParams, MeshData, RenderSettings,
    Renderer, SamplerOptions, TextureAtlas, TextureFilter, TextureHandle, Vertex,
};

/// Cell size of the test atlas in pixels, and of the texture inside each cell (the rest
/// is a margin repeating the texture's edge, inset 0.25).
const CELL: usize = 8;
const INNER: usize = 4;

/// A 2 x 2 atlas: each cell's 4 x 4 texture is a 2 x 2 checker of two colours of its own.
fn atlas_pixels() -> Vec<u8> {
    let colours = [
        [[255, 0, 0], [0, 0, 255]],
        [[0, 255, 0], [255, 255, 0]],
        [[0, 255, 255], [255, 0, 255]],
        [[255, 255, 255], [40, 40, 40]],
    ];
    let size = CELL * 2;
    let mut pixels = vec![0u8; size * size * 4];
    let margin = (CELL - INNER) / 2;
    for y in 0..size {
        for x in 0..size {
            let cell = (y / CELL) * 2 + x / CELL;
            // Position inside the cell's texture, the margin repeating its edge.
            let tx = (x % CELL).clamp(margin, margin + INNER - 1) - margin;
            let ty = (y % CELL).clamp(margin, margin + INNER - 1) - margin;
            let c = colours[cell][(tx / 2 + ty / 2) % 2];
            let i = (y * size + x) * 4;
            pixels[i..i + 3].copy_from_slice(&c);
            pixels[i + 3] = 255;
        }
    }
    pixels
}

/// A quad in the XY plane facing +Z with corner UVs from `uv(local)`, `local` running
/// over the quad's own units.
fn quad(x0: f32, y0: f32, w: f32, h: f32, uv: impl Fn(Vec2) -> Vec2) -> (Vec<Vertex>, [u32; 6]) {
    let corners = [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)];
    let vertices = corners
        .iter()
        .map(|&(cx, cy)| {
            // Texture v runs down the quad.
            Vertex::new(
                Vec3::new(x0 + cx, y0 + cy, 0.0),
                Vec3::Z,
                uv(Vec2::new(cx, h - cy)),
            )
        })
        .collect();
    (vertices, [0, 1, 2, 0, 2, 3])
}

fn mesh(quads: Vec<(Vec<Vertex>, [u32; 6])>) -> MeshData {
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    for (v, i) in quads {
        let base = vertices.len() as u32;
        vertices.extend(v);
        indices.extend(i.map(|i| i + base));
    }
    let mut mesh = MeshData::new(vertices, indices);
    mesh.generate_tangents();
    mesh
}

fn shoot(
    renderer: &mut Renderer,
    ctx: &GpuContext,
    mesh: &MeshData,
    texture: TextureHandle,
    atlas: Option<TextureAtlas>,
) -> Image {
    let handle = renderer.create_mesh(ctx, mesh);
    let material = MaterialParams {
        base_color: Vec4::ONE,
        base_color_texture: Some(texture),
        sampler: SamplerOptions {
            filter: TextureFilter::Nearest,
            ..SamplerOptions::default()
        },
        atlas,
        ..MaterialParams::default()
    };
    let draws = [draw(handle, material, Mat4::IDENTITY, false)];
    let settings = RenderSettings::default();
    // 3 x 2 units over 96 x 64 pixels: 32 pixels a unit, 8 per checker square.
    let camera = CameraDesc::orthographic(
        Vec3::new(1.5, 1.0, 5.0),
        Vec3::new(1.5, 1.0, 0.0),
        1.0,
        0.1,
        10.0,
    );
    let frame = FrameDesc {
        draws: &draws,
        debug_view: DebugView::Unlit,
        ..FrameDesc::new(camera, &settings)
    };
    let image = render(renderer, ctx, &frame, 96, 64);
    renderer.destroy_mesh(handle);
    image
}

#[test]
fn an_atlas_quad_repeats_its_cell_like_separate_quads() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let size = (CELL * 2) as u32;
    let texture = renderer
        .create_texture_rgba8(&ctx, size, size, &atlas_pixels(), true)
        .unwrap();
    let atlas = TextureAtlas {
        columns: 2,
        rows: 2,
        inset: 0.25,
    };
    // Cell (1, 0): green and yellow.
    let one = mesh(vec![quad(0.0, 0.0, 3.0, 2.0, |l| {
        TextureAtlas::uv(1, 0, l)
    })]);
    // The same cell's texture on six unit quads, plain coordinates: u in [0.625, 0.875],
    // v in [0.125, 0.375].
    let mut six = Vec::new();
    for y in 0..2 {
        for x in 0..3 {
            six.push(quad(x as f32, y as f32, 1.0, 1.0, |l| {
                Vec2::new(0.625, 0.125) + l * 0.25
            }));
        }
    }
    let six = mesh(six);
    let repeated = shoot(&mut renderer, &ctx, &one, texture, Some(atlas));
    let separate = shoot(&mut renderer, &ctx, &six, texture, None);
    repeated.save("texture_atlas_repeated");
    separate.save("texture_atlas_separate");
    let differing = repeated
        .pixels
        .chunks(4)
        .zip(separate.pixels.chunks(4))
        .filter(|(a, b)| a.iter().zip(*b).any(|(p, q)| p.abs_diff(*q) > 2))
        .count();
    assert_eq!(differing, 0, "pixels differ");
    // Green and yellow, nothing from the other cells or the margins' neighbours.
    let mut green = 0;
    let mut yellow = 0;
    for p in repeated.pixels.chunks(4) {
        match (p[0] > 128, p[1] > 128, p[2] > 128) {
            (false, true, false) => green += 1,
            (true, true, false) => yellow += 1,
            other => panic!("unexpected colour {p:?} ({other:?})"),
        }
    }
    // Six repeats of a 2 x 2 checker: half and half.
    assert_eq!(green, 96 * 64 / 2);
    assert_eq!(yellow, 96 * 64 / 2);

    // Without the atlas the same UVs are plain coordinates far outside the texture:
    // repeated wrapping shows other cells, so the atlas is what made the difference.
    let plain = shoot(&mut renderer, &ctx, &one, texture, None);
    assert_ne!(plain.pixels, repeated.pixels);
}

#[test]
fn far_repeats_keep_to_their_cell() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let size = (CELL * 2) as u32;
    let texture = renderer
        .create_texture_rgba8(&ctx, size, size, &atlas_pixels(), true)
        .unwrap();
    let atlas = TextureAtlas {
        columns: 2,
        rows: 2,
        inset: 0.25,
    };
    // 768 x 512 repeats over 96 x 64 pixels: eight repeats a pixel, far past the mip level
    // where a texel of this atlas spans several cells. Green and yellow average to a
    // yellowish green; every other cell holds blue.
    let far = mesh(vec![quad(0.0, 0.0, 3.0, 2.0, |l| {
        TextureAtlas::uv(1, 0, l * 256.0)
    })]);
    let image = shoot(&mut renderer, &ctx, &far, texture, Some(atlas));
    image.save("texture_atlas_far");
    for p in image.pixels.chunks(4) {
        assert!(p[2] < 8 && p[1] > 128, "{p:?} mixes in other cells");
    }
}
