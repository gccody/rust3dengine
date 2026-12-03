//! Runtime window settings requested by scripts (fullscreen mode,
//! resolution, vsync, frame-rate caps, cursor visibility).
//!
//! Scripts (`display.*`) cannot touch the OS window directly: the simulation also runs
//! headless (tests, the editor's RPC play mode) and inside the editor's
//! viewport. Instead, the bindings validate the request and record it
//! in [`WindowState`]; whoever owns a real window (the player) drains the
//! pending changes after each frame with [`WindowState::take_changes`],
//! applies what the platform supports and reports the outcome back
//! ([`WindowState::set_actual`]). Without a window host the requested values
//! simply become the reported state, so scripts behave identically
//! everywhere and settings menus are testable headless.
//!
//! The game decides what to persist: a settings menu typically stores the
//! chosen mode in `prefs` and re-applies it in `on_start`.

use std::fmt;

/// Smallest window or video-mode dimension accepted from scripts.
pub const MIN_WINDOW_SIZE: u32 = 320;
/// Largest window or video-mode dimension accepted from scripts.
pub const MAX_WINDOW_SIZE: u32 = 16384;
/// Most distinct resolutions reported to scripts.
pub const MAX_RESOLUTIONS: usize = 256;

/// How the game window covers the screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FullscreenMode {
    /// A normal window.
    #[default]
    Windowed,
    /// A borderless window covering the monitor (fast alt-tab, desktop
    /// resolution).
    Borderless,
    /// Exclusive fullscreen at a specific video mode (resolution and
    /// refresh rate). Falls back to borderless where unsupported.
    Exclusive,
}

impl FullscreenMode {
    /// Name used by scripts.
    pub fn name(self) -> &'static str {
        match self {
            FullscreenMode::Windowed => "windowed",
            FullscreenMode::Borderless => "borderless",
            FullscreenMode::Exclusive => "exclusive",
        }
    }

    /// Parses a script name (case-insensitive; `"fullscreen"` means
    /// borderless).
    pub fn from_name(name: &str) -> Result<FullscreenMode, String> {
        match name.to_ascii_lowercase().as_str() {
            "windowed" | "window" => Ok(FullscreenMode::Windowed),
            "borderless" | "fullscreen" => Ok(FullscreenMode::Borderless),
            "exclusive" => Ok(FullscreenMode::Exclusive),
            other => Err(format!(
                "unknown fullscreen mode `{other}` (expected windowed, borderless or exclusive)"
            )),
        }
    }
}

impl fmt::Display for FullscreenMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Validates a requested size in physical pixels.
pub fn validate_size(width: i64, height: i64) -> Result<(u32, u32), String> {
    let range = i64::from(MIN_WINDOW_SIZE)..=i64::from(MAX_WINDOW_SIZE);
    if !range.contains(&width) || !range.contains(&height) {
        return Err(format!(
            "window size must be between {MIN_WINDOW_SIZE} and {MAX_WINDOW_SIZE} pixels per side, got {width}x{height}"
        ));
    }
    // Both are within u32 range after the check above.
    Ok((width as u32, height as u32))
}

/// A monitor video mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoMode {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Refresh rate in millihertz.
    pub refresh_millihertz: u32,
}

/// Distinct refresh rates of `modes` in whole hertz (rounded), highest
/// first.
pub fn distinct_refresh_rates(modes: &[VideoMode]) -> Vec<u32> {
    let mut rates: Vec<u32> = modes
        .iter()
        .map(|m| (m.refresh_millihertz + 500) / 1000)
        .filter(|r| *r > 0)
        .collect();
    rates.sort_unstable_by(|a, b| b.cmp(a));
    rates.dedup();
    rates
}

/// Distinct resolutions of `modes`, largest first (by pixel count, then
/// width), at most [`MAX_RESOLUTIONS`].
pub fn distinct_resolutions(modes: &[VideoMode]) -> Vec<(u32, u32)> {
    let mut sizes: Vec<(u32, u32)> = modes.iter().map(|m| (m.width, m.height)).collect();
    sizes.sort_by(|a, b| {
        (u64::from(b.0) * u64::from(b.1), b.0).cmp(&(u64::from(a.0) * u64::from(a.1), a.0))
    });
    sizes.dedup();
    sizes.truncate(MAX_RESOLUTIONS);
    sizes
}

/// The size an exclusive-fullscreen switch asks for: the size the game
/// requested with this change, else the monitor's current resolution (so
/// switching a 1280x720 window to exclusive fullscreen does not drop the
/// monitor to 720p), else the window's size.
pub fn exclusive_size(
    requested: Option<(u32, u32)>,
    monitor: Option<(u32, u32)>,
    window: (u32, u32),
) -> (u32, u32) {
    requested.or(monitor).unwrap_or(window)
}

/// The best video mode for an exclusive-fullscreen request: an exact size
/// match with the highest refresh rate, else `None` (callers fall back to
/// borderless).
pub fn choose_video_mode(modes: &[VideoMode], width: u32, height: u32) -> Option<VideoMode> {
    modes
        .iter()
        .filter(|m| m.width == width && m.height == height)
        .max_by_key(|m| m.refresh_millihertz)
        .copied()
}

/// Changes requested by scripts since the host last applied them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WindowChanges {
    /// New fullscreen mode.
    pub fullscreen: Option<FullscreenMode>,
    /// New size in physical pixels (window size, or the video mode for
    /// exclusive fullscreen).
    pub size: Option<(u32, u32)>,
    /// New vsync setting.
    pub vsync: Option<bool>,
    /// New cursor visibility.
    pub cursor_visible: Option<bool>,
}

impl WindowChanges {
    /// Is nothing requested?
    pub fn is_empty(&self) -> bool {
        *self == WindowChanges::default()
    }
}

/// Window settings as scripts see them, plus pending requests.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowState {
    /// Current fullscreen mode.
    pub fullscreen: FullscreenMode,
    /// Current window size in physical pixels.
    pub size: (u32, u32),
    /// Is vsync on?
    pub vsync: bool,
    /// Is the cursor shown (when not locked)?
    pub cursor_visible: bool,
    /// Resolutions of the current monitor, largest first (empty without a
    /// window host).
    pub resolutions: Vec<(u32, u32)>,
    /// Refresh rates of the current monitor in hertz, highest first (empty
    /// without a window host).
    pub refresh_rates: Vec<u32>,
    /// Frame-rate limits (see [`crate::frame_pacing`]); the host reads them
    /// every frame.
    pub pacing: crate::frame_pacing::FramePacer,
    pending: WindowChanges,
}

impl Default for WindowState {
    fn default() -> Self {
        Self {
            fullscreen: FullscreenMode::Windowed,
            size: (1280, 720),
            vsync: true,
            cursor_visible: true,
            resolutions: Vec::new(),
            refresh_rates: Vec::new(),
            pacing: crate::frame_pacing::FramePacer::default(),
            pending: WindowChanges::default(),
        }
    }
}

impl WindowState {
    /// Requests a fullscreen mode.
    pub fn request_fullscreen(&mut self, mode: FullscreenMode) {
        self.fullscreen = mode;
        self.pending.fullscreen = Some(mode);
    }

    /// Requests a size (validated, physical pixels).
    pub fn request_size(&mut self, width: i64, height: i64) -> Result<(), String> {
        let size = validate_size(width, height)?;
        self.size = size;
        self.pending.size = Some(size);
        Ok(())
    }

    /// Requests vsync on or off.
    pub fn request_vsync(&mut self, vsync: bool) {
        self.vsync = vsync;
        self.pending.vsync = Some(vsync);
    }

    /// Requests cursor visibility.
    pub fn request_cursor_visible(&mut self, visible: bool) {
        self.cursor_visible = visible;
        self.pending.cursor_visible = Some(visible);
    }

    /// Takes the pending changes (the host applies them).
    pub fn take_changes(&mut self) -> WindowChanges {
        std::mem::take(&mut self.pending)
    }

    /// Records what the host actually achieved (e.g. after a fallback or
    /// a user resize).
    pub fn set_actual(&mut self, fullscreen: FullscreenMode, size: (u32, u32), vsync: bool) {
        self.fullscreen = fullscreen;
        self.size = size;
        self.vsync = vsync;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_names() {
        for m in [
            FullscreenMode::Windowed,
            FullscreenMode::Borderless,
            FullscreenMode::Exclusive,
        ] {
            assert_eq!(FullscreenMode::from_name(m.name()), Ok(m));
            assert_eq!(FullscreenMode::from_name(&m.name().to_uppercase()), Ok(m));
        }
        assert_eq!(
            FullscreenMode::from_name("fullscreen"),
            Ok(FullscreenMode::Borderless)
        );
        assert!(FullscreenMode::from_name("maximized").is_err());
        assert!(FullscreenMode::from_name("").is_err());
    }

    #[test]
    fn size_validation() {
        assert_eq!(validate_size(1920, 1080), Ok((1920, 1080)));
        assert_eq!(validate_size(320, 320), Ok((320, 320)));
        assert!(validate_size(319, 480).is_err());
        assert!(validate_size(0, 0).is_err());
        assert!(validate_size(-1920, 1080).is_err());
        assert!(validate_size(16385, 1080).is_err());
        assert!(validate_size(i64::MAX, i64::MIN).is_err());
    }

    #[test]
    fn requests_are_recorded_and_drained() {
        let mut w = WindowState::default();
        assert!(w.take_changes().is_empty());
        w.request_fullscreen(FullscreenMode::Exclusive);
        assert!(w.request_size(100, 100).is_err());
        w.request_size(2560, 1440).unwrap();
        w.request_vsync(false);
        w.request_cursor_visible(false);
        assert_eq!(w.fullscreen, FullscreenMode::Exclusive);
        assert_eq!(w.size, (2560, 1440));
        let c = w.take_changes();
        assert_eq!(c.fullscreen, Some(FullscreenMode::Exclusive));
        assert_eq!(c.size, Some((2560, 1440)));
        assert_eq!(c.vsync, Some(false));
        assert_eq!(c.cursor_visible, Some(false));
        assert!(w.take_changes().is_empty(), "drained");
        w.set_actual(FullscreenMode::Borderless, (1920, 1080), false);
        assert_eq!(w.fullscreen, FullscreenMode::Borderless);
    }

    #[test]
    fn video_modes() {
        let m = |w, h, r| VideoMode {
            width: w,
            height: h,
            refresh_millihertz: r,
        };
        let modes = [
            m(1280, 720, 60_000),
            m(1920, 1080, 60_000),
            m(1920, 1080, 144_000),
            m(1920, 1200, 60_000),
            m(800, 600, 60_000),
        ];
        assert_eq!(
            distinct_resolutions(&modes),
            vec![(1920, 1200), (1920, 1080), (1280, 720), (800, 600)]
        );
        assert_eq!(
            choose_video_mode(&modes, 1920, 1080).map(|v| v.refresh_millihertz),
            Some(144_000)
        );
        assert_eq!(choose_video_mode(&modes, 1600, 900), None);
        assert!(distinct_resolutions(&[]).is_empty());
        assert_eq!(distinct_refresh_rates(&modes), vec![144, 60]);
        assert_eq!(
            distinct_refresh_rates(&[m(1920, 1080, 59_940), m(1920, 1080, 0)]),
            vec![60]
        );
    }

    #[test]
    fn exclusive_fullscreen_defaults_to_the_monitor_mode() {
        // A 1280x720 window switched to exclusive without a size keeps the
        // monitor at its native resolution.
        assert_eq!(
            exclusive_size(None, Some((2560, 1440)), (1280, 720)),
            (2560, 1440)
        );
        assert_eq!(
            exclusive_size(Some((1920, 1080)), Some((2560, 1440)), (1280, 720)),
            (1920, 1080),
            "an explicit size wins"
        );
        assert_eq!(exclusive_size(None, None, (1280, 720)), (1280, 720));
    }
}
