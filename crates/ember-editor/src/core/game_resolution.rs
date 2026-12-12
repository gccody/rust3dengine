//! The size of the game view while playing in the editor: Unity's Game
//! view resolution menu and Godot's window size override.
//!
//! A game laid out for 16:9 can look fine in a wide editor and break on a
//! 4:3 or portrait screen, and a HUD placed for 1920×1080 must be checked
//! at that size. The editor therefore shows the running game at a chosen
//! aspect ratio (letterboxed inside the scene view, black bars around it)
//! or at a fixed resolution (scaled down to fit, never up, so its pixels
//! stay sharp), and the game sees that size: `ui.screen_size()`, the HUD's
//! layout, mouse positions and the camera's aspect all follow it, exactly
//! as in an exported game run in a window of that size.
//!
//! The geometry is plain functions on sizes ([`GameResolution::fit`]) so
//! it is tested without a GUI; the choice is remembered per project with
//! the editor session and set over RPC with `play.resolution`.

use ember_runtime::core::glam::Vec2;
use serde::{Deserialize, Serialize};

/// Largest width or height a resolution may have (pixels).
pub const MAX_SIDE: u32 = 16384;

/// The game view's size rule.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum GameResolution {
    /// The whole scene view (the game follows its size).
    #[default]
    Free,
    /// The largest `w:h` rectangle that fits, centred.
    Aspect {
        /// Width part of the ratio.
        w: u32,
        /// Height part of the ratio.
        h: u32,
    },
    /// Exactly `w × h` game pixels, shown at most at their own size.
    Fixed {
        /// Width in pixels.
        w: u32,
        /// Height in pixels.
        h: u32,
    },
}

/// The choices the game view's menu lists, in order.
pub const PRESETS: [(&str, GameResolution); 12] = [
    ("Free Aspect", GameResolution::Free),
    ("16:9", GameResolution::Aspect { w: 16, h: 9 }),
    ("16:10", GameResolution::Aspect { w: 16, h: 10 }),
    ("4:3", GameResolution::Aspect { w: 4, h: 3 }),
    ("21:9 Ultrawide", GameResolution::Aspect { w: 21, h: 9 }),
    ("9:16 Portrait", GameResolution::Aspect { w: 9, h: 16 }),
    ("1280×720 (HD)", GameResolution::Fixed { w: 1280, h: 720 }),
    (
        "1366×768 (Laptop)",
        GameResolution::Fixed { w: 1366, h: 768 },
    ),
    (
        "1920×1080 (Full HD)",
        GameResolution::Fixed { w: 1920, h: 1080 },
    ),
    (
        "2560×1440 (QHD)",
        GameResolution::Fixed { w: 2560, h: 1440 },
    ),
    ("3840×2160 (4K)", GameResolution::Fixed { w: 3840, h: 2160 }),
    (
        "1080×1920 (Phone)",
        GameResolution::Fixed { w: 1080, h: 1920 },
    ),
];

/// Where the game image goes in the scene view and what the game sees.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GameFit {
    /// Offset of the image from the area's top-left corner (points).
    pub offset: Vec2,
    /// Size of the image (points).
    pub size: Vec2,
    /// The game's screen size (logical game pixels: `ui.screen_size()`).
    pub screen: Vec2,
    /// The game's display scale factor (physical pixels per logical one).
    pub scale_factor: f32,
}

impl GameResolution {
    /// The menu's name for it: a preset's label, or `W×H` / `W:H`.
    pub fn label(self) -> String {
        if let Some((name, _)) = PRESETS.iter().find(|(_, r)| *r == self) {
            return (*name).to_string();
        }
        match self {
            GameResolution::Free => "Free Aspect".into(),
            GameResolution::Aspect { w, h } => format!("{w}:{h}"),
            GameResolution::Fixed { w, h } => format!("{w}×{h}"),
        }
    }

    /// Short text for RPC and the session: `free`, `16:9` or `1920x1080`
    /// (what [`GameResolution::parse`] reads).
    pub fn spec(self) -> String {
        match self {
            GameResolution::Free => "free".into(),
            GameResolution::Aspect { w, h } => format!("{w}:{h}"),
            GameResolution::Fixed { w, h } => format!("{w}x{h}"),
        }
    }

    /// Reads `free`, `W:H` or `WxH` (also `W×H`), sides 1..=[`MAX_SIDE`].
    pub fn parse(text: &str) -> Result<Self, String> {
        let t = text.trim().to_ascii_lowercase();
        if t == "free" || t == "free aspect" {
            return Ok(GameResolution::Free);
        }
        let pair = |sep: char| -> Option<(u32, u32)> {
            let (a, b) = t.split_once(sep)?;
            Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
        };
        let r = if let Some((w, h)) = pair(':') {
            GameResolution::Aspect { w, h }
        } else if let Some((w, h)) = pair('x').or_else(|| pair('×')) {
            GameResolution::Fixed { w, h }
        } else {
            return Err(format!(
                "`{text}` is not a game view size: use `free`, an aspect such as `16:9` or a resolution such as `1920x1080`"
            ));
        };
        r.validate()
    }

    /// The resolution when both sides are within 1..=[`MAX_SIDE`].
    pub fn validate(self) -> Result<Self, String> {
        match self {
            GameResolution::Free => Ok(self),
            GameResolution::Aspect { w, h } | GameResolution::Fixed { w, h } => {
                if (1..=MAX_SIDE).contains(&w) && (1..=MAX_SIDE).contains(&h) {
                    Ok(self)
                } else {
                    Err(format!(
                        "game view sides must be within 1..={MAX_SIDE} (got {w} and {h})"
                    ))
                }
            }
        }
    }

    /// Where the game goes in a view `area` points large on a display of
    /// `pixels_per_point`, the window's scale factor being `scale`. A
    /// fixed resolution is shown at most at one image pixel per game pixel
    /// and the game sees exactly its size (scale factor 1); the other
    /// rules give the game the image's size in logical pixels.
    pub fn fit(self, area: Vec2, pixels_per_point: f32, scale: f32) -> GameFit {
        let area = Vec2::new(
            finite_or(area.x, 1.0).max(1.0),
            finite_or(area.y, 1.0).max(1.0),
        );
        let ppp = finite_or(pixels_per_point, 1.0).clamp(0.25, 8.0);
        let scale = finite_or(scale, 1.0).clamp(0.25, 8.0);
        let aspect_fit = |w: u32, h: u32| {
            let r = w.max(1) as f32 / h.max(1) as f32;
            if area.x / area.y > r {
                Vec2::new(area.y * r, area.y)
            } else {
                Vec2::new(area.x, area.x / r)
            }
        };
        let (size, screen, scale_factor) = match self {
            GameResolution::Free => (area, area * ppp / scale, scale),
            GameResolution::Aspect { w, h } => {
                // Whole pixels, so the image is not resampled.
                let s = (aspect_fit(w, h) * ppp).floor().max(Vec2::ONE) / ppp;
                (s, s * ppp / scale, scale)
            }
            GameResolution::Fixed { w, h } => {
                let native = Vec2::new(w.max(1) as f32, h.max(1) as f32) / ppp;
                let s = aspect_fit(w, h).min(native);
                let s = (s * ppp).floor().max(Vec2::ONE) / ppp;
                (s, Vec2::new(w.max(1) as f32, h.max(1) as f32), 1.0)
            }
        };
        GameFit {
            offset: ((area - size) * 0.5).floor(),
            size,
            screen,
            scale_factor,
        }
    }

    /// The game's screen size and scale factor without a view to fit
    /// (headless play): a fixed resolution's own size, an aspect fitted
    /// into 1280×720, `None` for free (the game keeps its default).
    pub fn headless_screen(self) -> Option<(Vec2, f32)> {
        match self {
            GameResolution::Free => None,
            other => {
                let f = other.fit(Vec2::new(1280.0, 720.0), 1.0, 1.0);
                Some((f.screen, f.scale_factor))
            }
        }
    }
}

fn finite_or(v: f32, fallback: f32) -> f32 {
    if v.is_finite() { v } else { fallback }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aspects_letterbox_and_the_game_sees_the_image_size() {
        let area = Vec2::new(1000.0, 400.0);
        let free = GameResolution::Free.fit(area, 1.0, 1.0);
        assert_eq!(
            (free.offset, free.size, free.screen),
            (Vec2::ZERO, area, area)
        );
        // 16:9 in a wide view: bars left and right.
        let wide = GameResolution::Aspect { w: 16, h: 9 }.fit(area, 1.0, 1.0);
        assert_eq!(wide.size, Vec2::new(711.0, 400.0));
        assert_eq!(wide.offset, Vec2::new(144.0, 0.0));
        assert_eq!(wide.screen, wide.size);
        // Portrait in the same view; and a HiDPI display at scale 2.
        let tall = GameResolution::Aspect { w: 9, h: 16 }.fit(area, 2.0, 2.0);
        assert_eq!(tall.size.y, 400.0);
        assert!((tall.size.x - 225.0).abs() < 0.5, "{tall:?}");
        assert_eq!(tall.screen, tall.size, "logical pixels");
        assert_eq!(tall.scale_factor, 2.0);
        // A 4:3 in a tall view: bars above and below.
        let boxy = GameResolution::Aspect { w: 4, h: 3 }.fit(Vec2::new(400.0, 1000.0), 1.0, 1.0);
        assert_eq!(boxy.size, Vec2::new(400.0, 300.0));
        assert_eq!(boxy.offset, Vec2::new(0.0, 350.0));
    }

    #[test]
    fn a_fixed_resolution_is_what_the_game_sees_and_is_never_enlarged() {
        let full_hd = GameResolution::Fixed { w: 1920, h: 1080 };
        // Smaller view: scaled down to fit, the game still 1920×1080.
        let f = full_hd.fit(Vec2::new(960.0, 800.0), 1.0, 1.5);
        assert_eq!(f.size, Vec2::new(960.0, 540.0));
        assert_eq!(f.screen, Vec2::new(1920.0, 1080.0));
        assert_eq!(f.scale_factor, 1.0);
        // Bigger view: one pixel per game pixel, centred.
        let small =
            GameResolution::Fixed { w: 640, h: 360 }.fit(Vec2::new(2000.0, 1000.0), 1.0, 1.0);
        assert_eq!(small.size, Vec2::new(640.0, 360.0));
        assert_eq!(small.offset, Vec2::new(680.0, 320.0));
        // On a HiDPI display a point holds two pixels.
        let hidpi =
            GameResolution::Fixed { w: 640, h: 360 }.fit(Vec2::new(2000.0, 1000.0), 2.0, 2.0);
        assert_eq!(hidpi.size, Vec2::new(320.0, 180.0));
        // Nonsense areas never panic or give empty images.
        let odd = full_hd.fit(Vec2::new(f32::NAN, -5.0), f32::INFINITY, 0.0);
        assert!(odd.size.x >= 0.0 && odd.size.is_finite());
    }

    #[test]
    fn sizes_parse_print_and_are_bounded() {
        for (_, r) in PRESETS {
            assert_eq!(GameResolution::parse(&r.spec()), Ok(r));
            assert!(!r.label().is_empty());
        }
        assert_eq!(GameResolution::parse(" Free "), Ok(GameResolution::Free));
        assert_eq!(
            GameResolution::parse("800×600"),
            Ok(GameResolution::Fixed { w: 800, h: 600 })
        );
        assert_eq!(GameResolution::Fixed { w: 800, h: 600 }.label(), "800×600");
        assert_eq!(GameResolution::Aspect { w: 3, h: 2 }.label(), "3:2");
        assert!(GameResolution::parse("0:9").is_err());
        assert!(GameResolution::parse("99999x10").is_err());
        assert!(GameResolution::parse("big").is_err());
        assert_eq!(GameResolution::Free.headless_screen(), None);
        assert_eq!(
            GameResolution::Aspect { w: 4, h: 3 }.headless_screen(),
            Some((Vec2::new(960.0, 720.0), 1.0))
        );
        assert_eq!(
            GameResolution::Fixed { w: 1920, h: 1080 }.headless_screen(),
            Some((Vec2::new(1920.0, 1080.0), 1.0))
        );
    }
}
