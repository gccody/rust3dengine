//! IES photometric profiles and light cookies: the textures that shape a light.
//!
//! Real lamps do not shine evenly. A downlight throws a cone with a bright rim, a wall
//! washer a fan, a bare bulb under a shade a dark top. Lighting designers describe that
//! with IES LM-63 files (what Unreal's and Unity's "IES profiles" read): the candela a
//! luminaire emits per direction, measured on a grid of vertical angles (0° straight
//! down, the nadir) and horizontal angles around it. A cookie (gobo) is the other
//! classic: an image projected through a spot light (a window frame, leaves) or tiled
//! over the world by the sun (cloud shadows).
//!
//! Both end up as layers of one texture array the forward shader samples
//! ([`crate::Renderer::set_light_textures`]): a profile as a 256 × 256 table of relative
//! intensity over (vertical, horizontal) angle, a cookie resampled to 256 × 256. A
//! profile is normalised to its peak, so the light's own intensity stays the peak
//! intensity and swapping profiles never changes how bright a light is set.

use half::f16;

use crate::error::RenderError;
use crate::image_data::Rgba8Image;

/// Edge of one light texture layer in texels (profiles and cookies alike).
pub const LIGHT_TEXTURE_SIZE: u32 = 256;

/// Largest IES file read (real files are a few kilobytes).
pub const MAX_IES_BYTES: usize = 1 << 20;

/// Largest angle grid accepted per axis (real files use at most a few hundred).
const MAX_ANGLES: usize = 4096;

/// A parsed IES (LM-63) type C photometric profile.
#[derive(Clone, Debug, PartialEq)]
pub struct IesProfile {
    /// Vertical angles in degrees, ascending (0 = straight down, 180 = straight up).
    vertical: Vec<f32>,
    /// Horizontal angles in degrees, ascending.
    horizontal: Vec<f32>,
    /// Candela per horizontal angle (outer) and vertical angle (inner), multiplier applied.
    candela: Vec<f32>,
    /// Largest value of `candela`.
    peak: f32,
}

impl IesProfile {
    /// Parses the text of an IES LM-63 file (1986, 1991, 1995, 2002 and 2019 variants;
    /// `TILT=INCLUDE` data is skipped). Only type C photometry (every architectural
    /// luminaire) is accepted.
    pub fn parse(bytes: &[u8]) -> Result<Self, RenderError> {
        let bad = |what: &str| RenderError::InvalidInput(format!("IES profile: {what}"));
        if bytes.len() > MAX_IES_BYTES {
            return Err(bad("the file is larger than 1 MiB"));
        }
        let text = String::from_utf8_lossy(bytes);
        let mut lines = text.lines();
        // Header lines until TILT=.
        let tilt = loop {
            let line = lines.next().ok_or_else(|| bad("no TILT= line"))?;
            if let Some(rest) = line.trim_start().strip_prefix("TILT=") {
                break rest.trim().to_ascii_uppercase();
            }
        };
        let rest: Vec<&str> = lines.collect();
        let mut numbers = rest
            .iter()
            .flat_map(|l| l.split(|c: char| c.is_whitespace() || c == ','))
            .filter(|t| !t.is_empty())
            .map(|t| {
                t.parse::<f32>()
                    .map_err(|_| bad(&format!("`{t}` is not a number")))
            });
        let mut next = || {
            numbers
                .next()
                .unwrap_or_else(|| Err(bad("the file ends early")))
        };
        if tilt == "INCLUDE" {
            let _geometry = next()?;
            let count = count(next()?, "tilt angle count")?;
            for _ in 0..count * 2 {
                next()?;
            }
        }
        let _lamps = next()?;
        let _lumens = next()?;
        let multiplier = next()?;
        let n_vertical = count(next()?, "vertical angle count")?;
        let n_horizontal = count(next()?, "horizontal angle count")?;
        let photometric_type = next()?;
        for _ in 0..4 {
            // Units, width, length, height.
            next()?;
        }
        for _ in 0..3 {
            // Ballast factor, future use, input watts.
            next()?;
        }
        if photometric_type != 1.0 {
            return Err(bad(
                "only type C photometry is supported (type A and B are for floodlights and vehicles)",
            ));
        }
        let vertical = (0..n_vertical)
            .map(|_| next())
            .collect::<Result<Vec<_>, _>>()?;
        let horizontal = (0..n_horizontal)
            .map(|_| next())
            .collect::<Result<Vec<_>, _>>()?;
        let candela = (0..n_vertical * n_horizontal)
            .map(|_| next().map(|v| v * multiplier))
            .collect::<Result<Vec<_>, _>>()?;
        let ascending = |a: &[f32]| a.windows(2).all(|w| w[0] < w[1]);
        if !ascending(&vertical) || !ascending(&horizontal) {
            return Err(bad("angles must be ascending"));
        }
        let in_range =
            |a: &[f32], hi: f32| a.iter().all(|v| v.is_finite() && (0.0..=hi).contains(v));
        if !in_range(&vertical, 180.0) || !in_range(&horizontal, 360.0) {
            return Err(bad("angles out of range"));
        }
        if candela.iter().any(|c| !c.is_finite() || *c < 0.0) {
            return Err(bad("negative or invalid candela values"));
        }
        let peak = candela.iter().copied().fold(0.0, f32::max);
        if peak <= 0.0 {
            return Err(bad("the luminaire emits no light"));
        }
        Ok(Self {
            vertical,
            horizontal,
            candela,
            peak,
        })
    }

    /// The brightest candela value of the file (the light's intensity is this peak).
    #[must_use]
    pub fn peak_candela(&self) -> f32 {
        self.peak
    }

    /// Whether the light is the same all around its vertical axis.
    #[must_use]
    pub fn is_symmetric(&self) -> bool {
        self.horizontal.len() == 1
    }

    /// Relative intensity (0–1 of the peak) towards `vertical` degrees from the nadir and
    /// `horizontal` degrees around it, using the file's symmetry for angles it leaves out.
    #[must_use]
    pub fn sample(&self, vertical: f32, horizontal: f32) -> f32 {
        let h = self.fold_horizontal(horizontal);
        let (h0, h1, th) = bracket(&self.horizontal, h);
        let nv = self.vertical.len();
        let plane = |i: usize| -> f32 {
            let row = &self.candela[i * nv..(i + 1) * nv];
            if vertical < self.vertical[0] || vertical > self.vertical[nv - 1] {
                return 0.0;
            }
            let (v0, v1, tv) = bracket(&self.vertical, vertical);
            row[v0] + (row[v1] - row[v0]) * tv
        };
        let c = plane(h0) + (plane(h1) - plane(h0)) * th;
        (c / self.peak).clamp(0.0, 1.0)
    }

    /// Maps a horizontal angle onto the measured range by the symmetry the range implies
    /// (LM-63: 0° only = round, 0–90° = quadrants, 0–180° and 90–270° = bilateral).
    fn fold_horizontal(&self, angle: f32) -> f32 {
        let (first, last) = (
            self.horizontal[0],
            self.horizontal[self.horizontal.len() - 1],
        );
        let a = angle.rem_euclid(360.0);
        if self.horizontal.len() == 1 {
            return first;
        }
        let span = last - first;
        if span <= 90.0 + 1e-3 {
            let a = if a > 180.0 { 360.0 - a } else { a };
            if a > 90.0 { 180.0 - a } else { a }
        } else if span <= 180.0 + 1e-3 {
            if first < 45.0 {
                if a > 180.0 { 360.0 - a } else { a }
            } else if a < 90.0 {
                180.0 - a
            } else if a > 270.0 {
                540.0 - a
            } else {
                a
            }
        } else {
            a
        }
    }

    /// The profile as one light texture layer: relative intensity in red (and the other
    /// channels) over the vertical angle (x, 0–180°) and the horizontal angle (y, 0–360°),
    /// sampled at texel centres, as half floats.
    #[must_use]
    pub fn texels(&self) -> Vec<u16> {
        let n = LIGHT_TEXTURE_SIZE as usize;
        let mut out = Vec::with_capacity(n * n * 4);
        for y in 0..n {
            let horizontal = (y as f32 + 0.5) / n as f32 * 360.0;
            for x in 0..n {
                let vertical = (x as f32 + 0.5) / n as f32 * 180.0;
                let v = f16::from_f32(self.sample(vertical, horizontal)).to_bits();
                out.extend([v, v, v, f16::ONE.to_bits()]);
            }
        }
        out
    }
}

/// A count read as a float, checked to be a whole number in range.
fn count(v: f32, what: &str) -> Result<usize, RenderError> {
    if v.fract() != 0.0 || !(0.0..=MAX_ANGLES as f32).contains(&v) {
        return Err(RenderError::InvalidInput(format!(
            "IES profile: bad {what} {v}"
        )));
    }
    Ok(v as usize)
}

/// The indices around `x` in the ascending `a` and the blend between them (clamped).
fn bracket(a: &[f32], x: f32) -> (usize, usize, f32) {
    let i = a.partition_point(|v| *v <= x);
    if i == 0 {
        return (0, 0, 0.0);
    }
    if i >= a.len() {
        return (a.len() - 1, a.len() - 1, 0.0);
    }
    let (lo, hi) = (a[i - 1], a[i]);
    (i - 1, i, ((x - lo) / (hi - lo)).clamp(0.0, 1.0))
}

/// A cookie image as one light texture layer: resampled bilinearly to
/// [`LIGHT_TEXTURE_SIZE`]², colour decoded from sRGB and multiplied by alpha (so both
/// greyscale masks and cut-out PNGs work), as half floats.
#[must_use]
pub fn cookie_texels(image: &Rgba8Image) -> Vec<u16> {
    let n = LIGHT_TEXTURE_SIZE as usize;
    let (w, h) = (image.width.max(1) as usize, image.height.max(1) as usize);
    let texel = |x: usize, y: usize| -> [f32; 4] {
        let i = (y.min(h - 1) * w + x.min(w - 1)) * 4;
        let p = image.pixels.get(i..i + 4).unwrap_or(&[0, 0, 0, 0]);
        let c = crate::srgb_to_linear([p[0], p[1], p[2], p[3]]);
        [c.x * c.w, c.y * c.w, c.z * c.w, 1.0]
    };
    let mut out = Vec::with_capacity(n * n * 4);
    for y in 0..n {
        let fy = ((y as f32 + 0.5) / n as f32 * h as f32 - 0.5).max(0.0);
        let (y0, ty) = (fy.floor() as usize, fy.fract());
        for x in 0..n {
            let fx = ((x as f32 + 0.5) / n as f32 * w as f32 - 0.5).max(0.0);
            let (x0, tx) = (fx.floor() as usize, fx.fract());
            let (a, b, c, d) = (
                texel(x0, y0),
                texel(x0 + 1, y0),
                texel(x0, y0 + 1),
                texel(x0 + 1, y0 + 1),
            );
            for k in 0..4 {
                let top = a[k] + (b[k] - a[k]) * tx;
                let bottom = c[k] + (d[k] - c[k]) * tx;
                out.push(f16::from_f32(top + (bottom - top) * ty).to_bits());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A round downlight: full intensity to 30°, half at 45°, dark from 60°.
    pub(crate) const DOWNLIGHT: &str = "IESNA:LM-63-2002\n[TEST] downlight\n[MANUFAC] Ember\nTILT=NONE\n\
        1 1000 2 5 1 1 2 0.1 0.1 0\n1 1 50\n0 30 45 60 90\n0\n400 400 200 0 0\n";

    #[test]
    fn a_round_profile_falls_off_with_the_vertical_angle() {
        let p = IesProfile::parse(DOWNLIGHT.as_bytes()).unwrap();
        assert!(p.is_symmetric());
        assert_eq!(p.peak_candela(), 800.0);
        assert_eq!(p.sample(0.0, 0.0), 1.0);
        assert_eq!(p.sample(30.0, 123.0), 1.0);
        assert!((p.sample(45.0, 300.0) - 0.5).abs() < 1e-6);
        assert!((p.sample(52.5, 10.0) - 0.25).abs() < 1e-6);
        assert_eq!(
            p.sample(120.0, 0.0),
            0.0,
            "nothing above the measured range"
        );
        let t = p.texels();
        assert_eq!(
            t.len(),
            (LIGHT_TEXTURE_SIZE * LIGHT_TEXTURE_SIZE * 4) as usize
        );
        assert_eq!(f16::from_bits(t[0]).to_f32(), 1.0);
        let last = (LIGHT_TEXTURE_SIZE as usize - 1) * 4;
        assert_eq!(f16::from_bits(t[last]).to_f32(), 0.0);
    }

    #[test]
    fn symmetric_files_fill_the_angles_they_leave_out() {
        // Quadrant symmetry: 0° bright, 90° dim; 180° mirrors 0°, 270° mirrors 90°.
        let quadrant = "TILT=NONE\n1 -1 1 2 2 1 2 0 0 0\n1 1 0\n0 90\n0 90\n100 100 20 20\n";
        let p = IesProfile::parse(quadrant.as_bytes()).unwrap();
        assert_eq!(p.sample(0.0, 0.0), 1.0);
        assert!((p.sample(0.0, 90.0) - 0.2).abs() < 1e-6);
        assert!((p.sample(0.0, 180.0) - 1.0).abs() < 1e-6);
        assert!((p.sample(0.0, 270.0) - 0.2).abs() < 1e-6);
        assert!((p.sample(0.0, 45.0) - 0.6).abs() < 1e-6);
        // Bilateral about the 90–270° plane: 0° mirrors 180°, 45° mirrors 135°.
        let wide =
            "TILT=NONE\n1 -1 1 2 3 1 2 0 0 0\n1 1 0\n0 90\n90 180 270\n10 10 100 100 10 10\n";
        let p = IesProfile::parse(wide.as_bytes()).unwrap();
        assert_eq!(p.sample(0.0, 180.0), 1.0);
        assert_eq!(p.sample(0.0, 0.0), 1.0);
        assert!((p.sample(0.0, 90.0) - 0.1).abs() < 1e-6);
        assert!((p.sample(0.0, 45.0) - p.sample(0.0, 135.0)).abs() < 1e-6);
        // Tilt data is skipped; commas separate numbers too.
        let tilted = "IESNA91\nTILT=INCLUDE\n1\n2\n0, 90\n1, 1\n1 1000 1 2 1 1 2 0 0 0\n1 1 0\n0 90\n0\n5 1\n";
        let p = IesProfile::parse(tilted.as_bytes()).unwrap();
        assert_eq!(p.peak_candela(), 5.0);
    }

    #[test]
    fn broken_files_are_errors() {
        for bad in [
            "no tilt line\n1 2 3",
            "TILT=NONE\n1 1000 1 2 1 1 2 0 0 0\n1 1 0\n0 90\n0\n5\n",
            "TILT=NONE\n1 1000 1 2 1 2 2 0 0 0\n1 1 0\n0 90\n0\n5 1\n",
            "TILT=NONE\n1 1000 1 2 1 1 2 0 0 0\n1 1 0\n90 0\n0\n5 1\n",
            "TILT=NONE\n1 1000 1 2 1 1 2 0 0 0\n1 1 0\n0 90\n0\n0 0\n",
            "TILT=NONE\n1 1000 1 2.5 1 1 2 0 0 0\n1 1 0\n0 90\n0\n5 1\n",
            "TILT=NONE\n1 1000 1 2 1 1 2 0 0 0\n1 1 0\n0 x\n0\n5 1\n",
            "TILT=NONE\n1 1000 1 99999 1 1 2 0 0 0\n",
        ] {
            assert!(IesProfile::parse(bad.as_bytes()).is_err(), "{bad}");
        }
        assert!(IesProfile::parse(&vec![b' '; MAX_IES_BYTES + 1]).is_err());
    }

    #[test]
    fn cookies_are_resampled_and_masked_by_alpha() {
        // 2 × 1: opaque white on the left, transparent white on the right.
        let image = Rgba8Image {
            width: 2,
            height: 1,
            pixels: vec![255, 255, 255, 255, 255, 255, 255, 0],
        };
        let t = cookie_texels(&image);
        let n = LIGHT_TEXTURE_SIZE as usize;
        assert_eq!(t.len(), n * n * 4);
        let r = |x: usize| f16::from_bits(t[x * 4]).to_f32();
        assert_eq!(r(0), 1.0);
        assert_eq!(r(n - 1), 0.0);
        assert!(r(n / 2) > 0.3 && r(n / 2) < 0.7);
    }
}
