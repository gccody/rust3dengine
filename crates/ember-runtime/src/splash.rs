//! The start of a shipped game: the optional splash screen, and when the
//! game's clock starts.
//!
//! # Why
//!
//! Testers saw a game's countdown read 0:56 in the very first frame they
//! saw: the simulation started with the process, while the window was still
//! opening and the first frame's shaders compiled. A player's clock must
//! start with the first frame on screen. [`Startup`] decides, frame by
//! frame, what the game does:
//!
//! * until a frame has been presented, the game only gets ready
//!   ([`Advance::Prepare`]: one frame with no time passing, so `on_start`
//!   runs and the HUD is filled in), then the clock starts at zero;
//! * with a splash screen ([`SplashSettings`]: an image, "Made with Ember",
//!   or both), the splash covers the window from the first frame; the game
//!   does not run at all ([`Advance::Hold`]) until the splash has been on
//!   screen for its duration (a key or click skips it), then the game
//!   starts at time zero while the splash fades out. The scene is drawn
//!   under the splash meanwhile, so its loading and shader compilation
//!   happen behind it.
//!
//! The player executable feeds it (`ember-player`); it is plain state so it
//! is tested without a window.

use ember_core::assets::AssetSource;
use ember_core::glam::{Vec2, Vec4};
use ember_core::project::{MAX_SPLASH_SECONDS, SplashSettings};

use crate::game_icon::GameIcon;
use crate::hud::{TextAlign, UiCommand, UiMesh, UiVertex, push_mesh};
use crate::ui::image::{UiTexture, decode_image};

/// Seconds the splash fades out while the game starts under it.
pub const FADE_OUT: f64 = 0.4;
/// Seconds the splash's image and logo fade in.
pub const FADE_IN: f64 = 0.3;
/// Seconds a splash must have been on screen before a key or click skips it.
pub const MIN_BEFORE_SKIP: f64 = 0.3;
/// Side of the Ember logo texture (pixels).
const LOGO_SIZE: u32 = 128;
/// Part of the screen the splash image may cover (each axis).
const IMAGE_SCREEN_SHARE: f32 = 0.7;

/// A splash screen ready to draw.
#[derive(Debug, Clone)]
pub struct Splash {
    image: Option<UiTexture>,
    logo: Option<UiTexture>,
    seconds: f64,
    background: Vec4,
}

impl Splash {
    /// Loads the splash `settings` describe (`Ok(None)` when it is off).
    /// An image that cannot be loaded is an error; the caller decides
    /// whether to start without it.
    pub fn load(
        assets: &dyn AssetSource,
        settings: &SplashSettings,
    ) -> Result<Option<Splash>, String> {
        if !settings.enabled() {
            return Ok(None);
        }
        let path = settings.image.trim();
        let image = if path.is_empty() {
            None
        } else {
            let bytes = assets.read(path).map_err(|e| format!("{path}: {e}"))?;
            Some(decode_image(&format!("@splash/{path}"), 0, &bytes)?)
        };
        Ok(Some(Self::new(image, settings)))
    }

    /// A splash of `image` (decoded already) as `settings` describe.
    pub fn new(image: Option<UiTexture>, settings: &SplashSettings) -> Splash {
        let logo = settings.made_with_ember.then(|| {
            let icon = GameIcon::Ember.image(LOGO_SIZE);
            UiTexture::from_rgba("@splash/ember", 0, LOGO_SIZE, LOGO_SIZE, icon.rgba)
        });
        let [r, g, b] = background_display(settings.background);
        let seconds = f64::from(settings.seconds);
        Splash {
            image,
            logo: logo.flatten(),
            seconds: if seconds.is_finite() {
                seconds.clamp(0.0, f64::from(MAX_SPLASH_SECONDS))
            } else {
                0.0
            },
            // The HUD draws in display space; the setting is linear.
            background: Vec4::new(r, g, b, 1.0),
        }
    }

    /// Seconds the splash stays on screen.
    pub fn seconds(&self) -> f64 {
        self.seconds
    }

    /// The splash over a `screen` of logical pixels: `cover` is the opacity
    /// of the whole splash (1 until it fades out), `content` that of the
    /// image and the logo (fading in).
    pub fn commands(&self, screen: Vec2, cover: f32, content: f32) -> Vec<UiCommand> {
        let cover = cover.clamp(0.0, 1.0);
        let content = content.clamp(0.0, 1.0) * cover;
        let mut out = vec![UiCommand::Rect {
            pos: Vec2::ZERO,
            size: screen.max(Vec2::ONE),
            color: self.background * Vec4::new(1.0, 1.0, 1.0, cover),
        }];
        let layout = SplashLayout::new(
            screen,
            self.image.as_ref().map(UiTexture::size),
            self.logo.is_some(),
        );
        if let (Some(img), Some((pos, size))) = (&self.image, layout.image) {
            push_mesh(&mut out, quad(img, pos, size, content));
        }
        if let (Some(logo), Some((pos, size))) = (&self.logo, layout.logo) {
            push_mesh(&mut out, quad(logo, pos, size, content));
        }
        if let Some((pos, size)) = layout.text {
            out.push(UiCommand::Text {
                text: MADE_WITH_EMBER.into(),
                pos,
                size,
                color: Vec4::new(0.92, 0.92, 0.95, content),
                align: TextAlign::Center,
            });
        }
        out
    }
}

/// The line under the logo.
pub const MADE_WITH_EMBER: &str = "Made with Ember";

/// Where the parts of a splash go on a screen (logical pixels), shared by
/// the game and the editor's preview so the preview is what players see.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SplashLayout {
    /// The image's top-left corner and size, scaled to fit above the logo.
    pub image: Option<(Vec2, Vec2)>,
    /// The Ember logo's top-left corner and size.
    pub logo: Option<(Vec2, Vec2)>,
    /// The centre-top of [`MADE_WITH_EMBER`] and its font size.
    pub text: Option<(Vec2, f32)>,
}

impl SplashLayout {
    /// The layout on `screen` for an image of `image` pixels (if any) and
    /// the logo (if shown).
    pub fn new(screen: Vec2, image: Option<Vec2>, logo: bool) -> SplashLayout {
        let screen = screen.max(Vec2::ONE);
        let logo_block = if logo {
            (screen.y * 0.16).clamp(48.0, 140.0)
        } else {
            0.0
        };
        let image = image.filter(|s| s.x > 0.0 && s.y > 0.0).map(|size| {
            let room = Vec2::new(
                screen.x * IMAGE_SCREEN_SHARE,
                (screen.y - logo_block * 1.6) * IMAGE_SCREEN_SHARE,
            )
            .max(Vec2::ONE);
            let scale = (room.x / size.x).min(room.y / size.y);
            let drawn = size * scale;
            let top = (screen.y - drawn.y - logo_block * 1.2) * 0.5;
            (Vec2::new((screen.x - drawn.x) * 0.5, top.max(0.0)), drawn)
        });
        let (logo, text) = if logo {
            let icon = logo_block * 0.6;
            let y = if image.is_some() {
                screen.y - logo_block * 1.4
            } else {
                (screen.y - logo_block) * 0.5
            };
            (
                Some((Vec2::new((screen.x - icon) * 0.5, y), Vec2::splat(icon))),
                Some((
                    Vec2::new(screen.x * 0.5, y + icon + logo_block * 0.08),
                    (logo_block * 0.2).max(14.0),
                )),
            )
        } else {
            (None, None)
        };
        SplashLayout { image, logo, text }
    }
}

/// The background colour as the screen shows it (sRGB 0..1) for a linear
/// setting.
pub fn background_display(linear: [f32; 3]) -> [f32; 3] {
    let finite = |v: f32| {
        if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        }
    };
    linear.map(|c| linear_to_srgb(finite(c)))
}

/// A textured quad.
fn quad(tex: &UiTexture, pos: Vec2, size: Vec2, alpha: f32) -> UiMesh {
    let color = Vec4::new(1.0, 1.0, 1.0, alpha);
    let corners = [
        (Vec2::ZERO, Vec2::ZERO),
        (Vec2::new(size.x, 0.0), Vec2::new(1.0, 0.0)),
        (size, Vec2::ONE),
        (Vec2::new(0.0, size.y), Vec2::new(0.0, 1.0)),
    ];
    UiMesh {
        vertices: corners
            .iter()
            .map(|(p, uv)| UiVertex {
                pos: pos + *p,
                uv: *uv,
                color,
            })
            .collect(),
        indices: vec![0, 1, 2, 0, 2, 3],
        texture: Some(tex.clone()),
        clip: None,
        clip_shape: None,
    }
}

fn linear_to_srgb(c: f32) -> f32 {
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// What the game does this frame (see the module docs).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Advance {
    /// Nothing: the splash is showing (input given meanwhile is dropped).
    Hold,
    /// Get ready: run one frame with no time passing.
    Prepare,
    /// Run a frame of this many seconds.
    Run(f64),
}

/// Where the start of the game is.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    /// No frame presented yet.
    Waiting,
    /// The splash is on screen (seconds shown).
    Splash(f64),
    /// The game runs; the splash fades out (seconds since).
    FadeOut(f64),
    /// The game runs.
    Running,
}

/// The start of a shipped game (see the module docs).
#[derive(Debug, Clone)]
pub struct Startup {
    splash: Option<Splash>,
    phase: Phase,
    skip: bool,
}

impl Startup {
    /// A start with `splash` (or without).
    pub fn new(splash: Option<Splash>) -> Startup {
        Startup {
            splash,
            phase: Phase::Waiting,
            skip: false,
        }
    }

    /// Decides what the game does this frame, given the real seconds since
    /// the last frame and whether a frame has reached the screen yet.
    pub fn advance(&mut self, real_dt: f64, presented: bool) -> Advance {
        let dt = if real_dt.is_finite() {
            real_dt.max(0.0)
        } else {
            0.0
        };
        match self.phase {
            Phase::Waiting => match (&self.splash, presented) {
                (None, false) => Advance::Prepare,
                (None, true) => {
                    // The clock starts at the first frame on screen.
                    self.phase = Phase::Running;
                    Advance::Run(0.0)
                }
                (Some(_), false) => Advance::Hold,
                (Some(_), true) => {
                    // The splash's time counts from when it is first seen.
                    self.phase = Phase::Splash(0.0);
                    Advance::Hold
                }
            },
            Phase::Splash(shown) => {
                let shown = shown + dt;
                let length = self.splash.as_ref().map_or(0.0, Splash::seconds);
                if shown >= length || (self.skip && shown >= MIN_BEFORE_SKIP) {
                    self.phase = Phase::FadeOut(0.0);
                    // The game's first frame: `on_start`, no time passing.
                    Advance::Run(0.0)
                } else {
                    self.phase = Phase::Splash(shown);
                    Advance::Hold
                }
            }
            Phase::FadeOut(t) => {
                let t = t + dt;
                self.phase = if t >= FADE_OUT {
                    Phase::Running
                } else {
                    Phase::FadeOut(t)
                };
                Advance::Run(dt)
            }
            Phase::Running => Advance::Run(dt),
        }
    }

    /// A key or click while the splash shows: skip the rest of it.
    pub fn skip(&mut self) {
        if matches!(self.phase, Phase::Waiting | Phase::Splash(_)) {
            self.skip = true;
        }
    }

    /// Is the splash covering the game (input belongs to it)?
    pub fn splash_showing(&self) -> bool {
        self.splash.is_some() && matches!(self.phase, Phase::Waiting | Phase::Splash(_))
    }

    /// Has the game's clock started?
    pub fn running(&self) -> bool {
        matches!(self.phase, Phase::FadeOut(_) | Phase::Running)
    }

    /// The splash over a `screen` of logical pixels (empty once it is gone).
    pub fn overlay(&self, screen: Vec2) -> Vec<UiCommand> {
        let Some(splash) = &self.splash else {
            return Vec::new();
        };
        match self.phase {
            Phase::Waiting => splash.commands(screen, 1.0, 0.0),
            Phase::Splash(shown) => splash.commands(screen, 1.0, (shown / FADE_IN).min(1.0) as f32),
            Phase::FadeOut(t) => {
                let left = (1.0 - t / FADE_OUT).clamp(0.0, 1.0) as f32;
                splash.commands(screen, left, 1.0)
            }
            Phase::Running => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f64 = 1.0 / 60.0;

    fn splash(seconds: f32) -> Splash {
        Splash::new(
            None,
            &SplashSettings {
                made_with_ember: true,
                seconds,
                ..SplashSettings::default()
            },
        )
    }

    #[test]
    fn without_a_splash_the_clock_starts_at_the_first_frame_on_screen() {
        let mut s = Startup::new(None);
        // A slow first frame (window opening, shaders compiling): no time passes.
        assert_eq!(s.advance(DT, false), Advance::Prepare);
        assert_eq!(s.advance(3.0, false), Advance::Prepare);
        assert!(!s.running());
        // Shown: the clock starts at zero, then runs.
        assert_eq!(s.advance(4.0, true), Advance::Run(0.0));
        assert!(s.running());
        assert_eq!(s.advance(DT, true), Advance::Run(DT));
        assert!(s.overlay(Vec2::new(800.0, 600.0)).is_empty());
        assert!(!s.splash_showing());
    }

    #[test]
    fn the_splash_holds_the_game_for_its_duration_then_fades_out() {
        let mut s = Startup::new(Some(splash(1.0)));
        assert!(s.splash_showing());
        // Covers the window before the first frame is on screen, without the logo.
        assert_eq!(s.advance(DT, false), Advance::Hold);
        assert_eq!(s.overlay(Vec2::new(800.0, 600.0)).len(), 3);
        // The splash's second counts from the first frame on screen.
        assert_eq!(s.advance(5.0, true), Advance::Hold);
        let mut held = 0;
        while s.advance(0.1, true) == Advance::Hold {
            held += 1;
            assert!(held < 100);
        }
        assert!((9..=10).contains(&held), "{held} frames of 0.1 s");
        assert!(s.running());
        // Fading out over the running game.
        let fading = s.overlay(Vec2::new(800.0, 600.0));
        assert!(!fading.is_empty());
        assert_eq!(s.advance(0.25, true), Advance::Run(0.25));
        assert_eq!(s.advance(0.25, true), Advance::Run(0.25));
        assert!(s.overlay(Vec2::new(800.0, 600.0)).is_empty());
        assert!(!s.splash_showing());
    }

    #[test]
    fn the_layout_keeps_the_image_above_the_logo_and_on_screen() {
        let screen = Vec2::new(1280.0, 720.0);
        for image in [Vec2::new(2000.0, 500.0), Vec2::new(300.0, 900.0)] {
            let l = SplashLayout::new(screen, Some(image), true);
            let (pos, size) = l.image.unwrap();
            assert!(
                (size.x / size.y - image.x / image.y).abs() < 1e-3,
                "keeps its shape"
            );
            assert!(pos.x >= 0.0 && pos.y >= 0.0 && pos.x + size.x <= screen.x);
            let (logo_pos, logo) = l.logo.unwrap();
            assert!(pos.y + size.y <= logo_pos.y, "{l:?}");
            let (text, font) = l.text.unwrap();
            assert!(text.y >= logo_pos.y + logo.y && text.y + font <= screen.y);
            assert!((text.x - screen.x / 2.0).abs() < 1e-3);
        }
        // The logo alone is centred; no logo, no text.
        let l = SplashLayout::new(screen, None, true);
        let (pos, size) = l.logo.unwrap();
        assert!((pos.x + size.x / 2.0 - screen.x / 2.0).abs() < 1e-3);
        let l = SplashLayout::new(screen, Some(Vec2::new(10.0, 10.0)), false);
        assert!(l.logo.is_none() && l.text.is_none() && l.image.is_some());
        let shown = background_display([1.0, 0.0, f32::NAN]);
        assert!((shown[0] - 1.0).abs() < 1e-5 && shown[1] == 0.0 && shown[2] == 0.0);
    }

    #[test]
    fn a_key_skips_the_splash_after_a_moment() {
        let mut s = Startup::new(Some(splash(8.0)));
        s.skip();
        assert_eq!(s.advance(DT, true), Advance::Hold);
        assert_eq!(s.advance(0.1, true), Advance::Hold, "not at once");
        assert_eq!(s.advance(0.3, true), Advance::Run(0.0));
        // Skipping later does nothing.
        s.skip();
        assert_eq!(s.advance(DT, true), Advance::Run(DT));
    }

    #[test]
    fn splash_settings_are_bounded_and_loaded() {
        let s = Splash::new(
            None,
            &SplashSettings {
                seconds: f32::NAN,
                background: [f32::INFINITY, 2.0, -1.0],
                ..SplashSettings::default()
            },
        );
        assert_eq!(s.seconds(), 0.0);
        assert!(
            (s.background - Vec4::new(0.0, 1.0, 0.0, 1.0))
                .abs()
                .max_element()
                < 1e-5
        );
        assert!(s.logo.is_none());
        let long = Splash::new(
            None,
            &SplashSettings {
                seconds: 1000.0,
                ..SplashSettings::default()
            },
        );
        assert_eq!(long.seconds(), f64::from(MAX_SPLASH_SECONDS));

        let dir = tempfile::tempdir().unwrap();
        let assets = ember_core::assets::FsAssetSource::new(dir.path());
        assert!(
            Splash::load(&assets, &SplashSettings::default())
                .unwrap()
                .is_none(),
            "off by default"
        );
        let img = image::RgbaImage::from_pixel(40, 20, image::Rgba([200, 10, 10, 255]));
        img.save(dir.path().join("splash.png")).unwrap();
        let settings = SplashSettings {
            image: "splash.png".into(),
            ..SplashSettings::default()
        };
        let s = Splash::load(&assets, &settings).unwrap().unwrap();
        // The image keeps its shape, centred.
        let cmds = s.commands(Vec2::new(1000.0, 500.0), 1.0, 1.0);
        let UiCommand::Mesh(m) = &cmds[1] else {
            panic!("{cmds:?}");
        };
        let w = m.vertices[1].pos.x - m.vertices[0].pos.x;
        let h = m.vertices[3].pos.y - m.vertices[0].pos.y;
        assert!((w / h - 2.0).abs() < 1e-3, "{w} x {h}");
        assert!((m.vertices[0].pos.x + w * 0.5 - 500.0).abs() < 1e-3);
        let missing = SplashSettings {
            image: "nope.png".into(),
            ..SplashSettings::default()
        };
        assert!(Splash::load(&assets, &missing).is_err());
    }
}
