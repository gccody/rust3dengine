//! The engine's built-in particle textures (`builtin:soft`, `builtin:smoke`,
//! `builtin:flame`, `builtin:spark`, `builtin:dust`), generated procedurally.
//!
//! **Why generated.** The effect presets should look like fire and smoke the moment they are
//! added, in a new project with no images. Shipping image files would tie every project to
//! copies of them (and to their licences); generating them from deterministic value noise
//! costs a few milliseconds once per renderer and nothing on disk. The textures are white
//! (the emitter's colour and gradient tint them), with the shape in alpha and some shading
//! in the brightness, and are sRGB like any colour texture.
//!
//! The flame is a 4×4 flipbook whose frames loop seamlessly (the noise is sampled on a
//! circle through a third dimension), so it can play at any frame rate from any start
//! frame.

use ember_core::glam::Vec3;
use ember_core::particles::{BuiltinParticleTexture, value_noise};

/// A generated texture: tightly packed sRGB RGBA8 rows, top row first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GeneratedTexture {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// `width * height * 4` bytes.
    pub pixels: Vec<u8>,
}

/// Pixels of one flame flipbook frame (the sheet is 4×4 of them).
const FLAME_FRAME: u32 = 64;

/// Generates `texture` (deterministic: the same bytes on every machine).
#[must_use]
pub fn generate(texture: BuiltinParticleTexture) -> GeneratedTexture {
    match texture {
        BuiltinParticleTexture::Soft => single(64, soft),
        BuiltinParticleTexture::Smoke => single(128, smoke),
        BuiltinParticleTexture::Spark => single(64, spark),
        BuiltinParticleTexture::Dust => single(32, dust),
        BuiltinParticleTexture::Flame => flame(),
    }
}

/// Fractal value noise in about `-1..=1`.
fn fbm(p: Vec3, octaves: u32) -> f32 {
    let (mut sum, mut amp, mut norm, mut q) = (0.0, 1.0, 0.0, p);
    for _ in 0..octaves {
        sum += amp * value_noise(q);
        norm += amp;
        amp *= 0.5;
        q = q * 2.03 + Vec3::new(5.1, 1.7, 9.3);
    }
    sum / norm
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// A square texture of `size` pixels whose `(brightness, alpha)` comes from `f` at centred
/// coordinates in `-1..=1` (`y` up).
fn single(size: u32, f: impl Fn(f32, f32) -> (f32, f32)) -> GeneratedTexture {
    let mut pixels = Vec::with_capacity((size * size * 4) as usize);
    for row in 0..size {
        for col in 0..size {
            let x = (col as f32 + 0.5) / size as f32 * 2.0 - 1.0;
            let y = 1.0 - (row as f32 + 0.5) / size as f32 * 2.0;
            push(&mut pixels, f(x, y));
        }
    }
    GeneratedTexture {
        width: size,
        height: size,
        pixels,
    }
}

/// Appends one pixel: grey `brightness` (linear, encoded to sRGB) and linear `alpha`.
fn push(pixels: &mut Vec<u8>, (brightness, alpha): (f32, f32)) {
    let b = brightness.clamp(0.0, 1.0);
    let srgb = if b <= 0.003_130_8 {
        b * 12.92
    } else {
        1.055 * b.powf(1.0 / 2.4) - 0.055
    };
    let v = (srgb * 255.0).round() as u8;
    let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
    pixels.extend_from_slice(&[v, v, v, a]);
}

/// A soft round glow: a smooth falloff to zero at the edge.
fn soft(x: f32, y: f32) -> (f32, f32) {
    let r = (x * x + y * y).sqrt();
    let a = (1.0 - r).max(0.0);
    (1.0, a * a * (3.0 - 2.0 * a))
}

/// A wispy smoke puff: a round mask eaten into by noise, darker in the creases.
fn smoke(x: f32, y: f32) -> (f32, f32) {
    let r = (x * x + y * y).sqrt();
    let n = fbm(Vec3::new(x * 2.2, y * 2.2, 0.37), 5) * 0.5 + 0.5;
    let warp = fbm(Vec3::new(x * 1.3 + 7.0, y * 1.3, 2.1), 3) * 0.25;
    let mask = 1.0 - smoothstep(0.35, 1.0, r + warp);
    let alpha = mask * smoothstep(0.2, 0.75, n * (0.6 + 0.6 * mask));
    let brightness = 0.72 + 0.28 * n;
    (brightness, alpha)
}

/// A four-pointed glint: a hot core with thin horizontal and vertical streaks.
fn spark(x: f32, y: f32) -> (f32, f32) {
    let r = (x * x + y * y).sqrt();
    let core = (-r * r * 40.0).exp();
    let halo = (1.0 - r).max(0.0).powi(3) * 0.35;
    let streak = |along: f32, across: f32| {
        (1.0 - along.abs()).max(0.0).powi(2) * (-(across * across) * 900.0).exp()
    };
    let a = (core + halo + streak(x, y) + streak(y, x) * 0.8).min(1.0);
    (1.0, a)
}

/// A small irregular speck with a soft edge.
fn dust(x: f32, y: f32) -> (f32, f32) {
    let angle = y.atan2(x);
    let wobble = fbm(Vec3::new(angle.cos() * 1.5, angle.sin() * 1.5, 4.2), 2) * 0.22;
    let r = (x * x + y * y).sqrt() / (0.75 + wobble);
    let a = 1.0 - smoothstep(0.55, 1.0, r);
    (0.85 + 0.15 * (1.0 - r).max(0.0), a)
}

/// The 4×4 flame flipbook (frames left to right, top to bottom).
fn flame() -> GeneratedTexture {
    let size = FLAME_FRAME * 4;
    let mut pixels = Vec::with_capacity((size * size * 4) as usize);
    for row in 0..size {
        for col in 0..size {
            let frame = (row / FLAME_FRAME) * 4 + col / FLAME_FRAME;
            let fx = (col % FLAME_FRAME) as f32 + 0.5;
            let fy = (row % FLAME_FRAME) as f32 + 0.5;
            let x = fx / FLAME_FRAME as f32 * 2.0 - 1.0;
            let y = 1.0 - fy / FLAME_FRAME as f32 * 2.0;
            push(&mut pixels, flame_pixel(x, y, frame as f32 / 16.0));
        }
    }
    GeneratedTexture {
        width: size,
        height: size,
        pixels,
    }
}

/// One flame tongue at phase `phase` (0..1, loops): wide and bright at the bottom, licking
/// upwards into flickering, breaking tips.
fn flame_pixel(x: f32, y: f32, phase: f32) -> (f32, f32) {
    // Height above the base in 0..1 (the base sits a little above the bottom edge).
    let h = ((y + 0.8) / 1.62).clamp(0.0, 1.0);
    // A circle through the third axis makes the animation loop; the field also rises.
    let (s, c) = (phase * std::f32::consts::TAU).sin_cos();
    let ring = Vec3::new(0.0, c * 0.7, s * 0.7);
    let rise = phase * 1.5;
    // Domain warp: the higher, the more the flame is bent sideways.
    let warp = fbm(Vec3::new(x * 1.2, y * 1.4 - rise, 1.3) + ring, 3);
    let wx = x - warp * 0.45 * h;
    let detail = fbm(
        Vec3::new(wx * 3.0, y * 2.6 - rise * 2.0, 4.7) + ring * 1.4,
        4,
    );
    // Half-width of the tongue: a rounded base tapering to a point.
    let width = 0.7 * (1.0 - h).powf(0.8) * (h * 4.0).min(1.0).sqrt().max(0.35);
    let d = wx.abs() / width.max(1e-3);
    // The edge and the tips are eaten into by the detail noise.
    let edge = d + detail * 0.55 * (0.3 + h);
    // A rounded bottom (the corners fade first).
    let base = smoothstep(-0.92, -0.55, y - 1.4 * x * x);
    let alpha = (1.0 - smoothstep(0.55, 0.95, edge)) * base;
    // Hot near the base and the axis, flickering inside.
    let brightness = (1.0 - 0.5 * h) * (1.0 - 0.4 * d.min(1.0)) + 0.2 * detail;
    (brightness.clamp(0.3, 1.0), alpha)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alpha_at(t: &GeneratedTexture, x: u32, y: u32) -> u8 {
        t.pixels[((y * t.width + x) * 4 + 3) as usize]
    }

    #[test]
    fn every_texture_is_well_formed_and_deterministic() {
        for kind in BuiltinParticleTexture::ALL {
            let t = generate(kind);
            assert_eq!(
                t.pixels.len(),
                (t.width * t.height * 4) as usize,
                "{kind:?}"
            );
            assert_eq!(generate(kind), t, "{kind:?} is deterministic");
            let (cols, rows) = kind.grid();
            assert_eq!(t.width % cols, 0);
            assert_eq!(t.height % rows, 0);
            // Every frame shows something, and the corners of each frame are clear (no
            // hard square edges on the billboard).
            let (fw, fh) = (t.width / cols, t.height / rows);
            for fr in 0..rows {
                for fc in 0..cols {
                    let (x0, y0) = (fc * fw, fr * fh);
                    let covered = (y0..y0 + fh)
                        .flat_map(|y| (x0..x0 + fw).map(move |x| (x, y)))
                        .filter(|&(x, y)| alpha_at(&t, x, y) > 128)
                        .count();
                    assert!(
                        covered > (fw * fh / 40) as usize,
                        "{kind:?} frame {fr},{fc}"
                    );
                    for (x, y) in [(x0, y0), (x0 + fw - 1, y0), (x0, y0 + fh - 1)] {
                        assert!(alpha_at(&t, x, y) < 8, "{kind:?} corner {x},{y}");
                    }
                }
            }
        }
    }

    #[test]
    fn flame_frames_differ_and_loop() {
        let t = generate(BuiltinParticleTexture::Flame);
        let frame = |i: u32| {
            let (x0, y0) = ((i % 4) * FLAME_FRAME, (i / 4) * FLAME_FRAME);
            (y0..y0 + FLAME_FRAME)
                .flat_map(|y| (x0..x0 + FLAME_FRAME).map(move |x| (x, y)))
                .map(|(x, y)| i32::from(alpha_at(&t, x, y)))
                .collect::<Vec<_>>()
        };
        let diff = |a: &[i32], b: &[i32]| a.iter().zip(b).map(|(a, b)| (a - b).abs()).sum::<i32>();
        let frames: Vec<_> = (0..16).map(frame).collect();
        let step = diff(&frames[0], &frames[1]);
        assert!(step > 0, "the flame moves");
        // Wrapping from the last frame to the first is no bigger a jump than a normal step.
        let wrap = diff(&frames[15], &frames[0]);
        assert!(wrap < step * 3, "loops: wrap {wrap}, step {step}");
        // The tongue is wider at the bottom than at the top.
        let f = &frames[0];
        let row_cover = |y: u32| {
            (0..FLAME_FRAME)
                .filter(|&x| f[(y * FLAME_FRAME + x) as usize] > 128)
                .count()
        };
        assert!(row_cover(FLAME_FRAME * 3 / 4) > row_cover(FLAME_FRAME / 5));
    }
}
