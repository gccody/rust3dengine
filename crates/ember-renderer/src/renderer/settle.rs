//! Whether the image is still settling, and how long the view has been still. Effects
//! that average their result over frames (screen-space GI, temporal volumetric fog) and
//! eye adaptation need several frames of an unchanged view to reach their final look.
//!
//! Two things read it. SSGI's accumulation keeps a longer memory once the view has been
//! still for a while (see `ssgi::history_weight`): a moving view needs a short one to
//! follow the changes, but a still one would otherwise keep showing its few rays per
//! pixel as blotches, which up close cover a lot of the screen. And
//! [`Renderer::settling`](super::Renderer::settling) tells a host that draws only when
//! something happens (an idle tool view, a paused game) whether one more frame would still
//! change the image, so it never stops on a half-converged one.
//!
//! The count restarts when the view (camera, projection, size) or the render settings
//! change; the host restarts it when the scene changed
//! ([`Renderer::restart_settling`](super::Renderer::restart_settling)), which the renderer
//! cannot tell from its draw list alone (a skinned character is redrawn every frame
//! whether or not it moved).

use glam::Mat4;

use crate::settings::RenderSettings;

/// Frames of a still view after which the effects averaged over frames have converged:
/// SSGI averages its first 40 or so frames evenly and then keeps 0.975 of its history
/// per frame (see `ssgi::history_weight`), the fog 0.9, so after 60 frames another one
/// changes the image by a few percent of its noise at most.
pub(crate) const TEMPORAL_SETTLE_FRAMES: u32 = 60;
/// Most frames spent waiting for eye adaptation (a slow adaptation across many stops takes
/// seconds; one that cannot get there, at speed 0, must not keep the host drawing forever).
pub(crate) const ADAPT_SETTLE_FRAMES: u32 = 1200;
/// Eye adaptation within this many stops of its target counts as arrived.
pub(crate) const ADAPTED_STOPS: f32 = 0.05;

/// A main frame's view: camera, projection and size in pixels.
pub(crate) type View = (Mat4, Mat4, u32, u32);

/// The settling state of a renderer's main view.
#[derive(Debug, Default)]
pub(crate) struct Settle {
    /// Main frames since the view, the settings or the scene last changed.
    frames: u32,
    /// Whether the last main frame ran an effect averaged over frames.
    temporal: bool,
    /// The last main frame's view, projection and size.
    view: Option<View>,
    /// The last main frame's settings.
    settings: Option<RenderSettings>,
}

impl Settle {
    /// Notes a main frame with this view, these settings, and whether an effect averaged
    /// over frames ran.
    pub(crate) fn frame(&mut self, view: View, settings: &RenderSettings, temporal: bool) {
        let still = self.view == Some(view);
        let same = self.settings.as_ref() == Some(settings);
        if !same {
            self.settings = Some(settings.clone());
        }
        self.view = Some(view);
        self.frames = if still && same {
            self.frames.saturating_add(1)
        } else {
            0
        };
        self.temporal = temporal;
    }

    /// Main frames since the view, the settings or the scene last changed.
    pub(crate) fn frames(&self) -> u32 {
        self.frames
    }

    /// Whether the last main frame had auto exposure on.
    pub(crate) fn auto_exposure(&self) -> bool {
        self.settings
            .as_ref()
            .is_some_and(|s| s.auto_exposure.enabled)
    }

    /// Starts the count again (the scene changed).
    pub(crate) fn restart(&mut self) {
        self.frames = 0;
    }

    /// Whether another frame would still change the image: an effect averaged over frames
    /// has not converged, or eye adaptation (`adapting`: it is on and not at its target
    /// yet) is still on its way.
    pub(crate) fn settling(&self, adapting: bool) -> bool {
        (self.temporal && self.frames < TEMPORAL_SETTLE_FRAMES)
            || (adapting && self.frames < ADAPT_SETTLE_FRAMES)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec3;

    fn frames(s: &mut Settle, n: u32, view: Mat4, settings: &RenderSettings, temporal: bool) {
        for _ in 0..n {
            s.frame((view, Mat4::IDENTITY, 64, 48), settings, temporal);
        }
    }

    /// A still view settles after the temporal frames; moving the camera, changing the
    /// settings or the scene starts over, and without temporal effects nothing waits.
    #[test]
    fn a_still_view_settles_and_any_change_starts_over() {
        let settings = RenderSettings::default();
        let view = Mat4::IDENTITY;
        let mut s = Settle::default();
        assert!(!s.settling(false), "nothing drawn yet, nothing to wait for");
        frames(&mut s, 1, view, &settings, true);
        assert!(s.settling(false));
        frames(&mut s, TEMPORAL_SETTLE_FRAMES, view, &settings, true);
        assert!(!s.settling(false), "settled after a still stretch");

        let moved = Mat4::from_translation(Vec3::X);
        frames(&mut s, 1, moved, &settings, true);
        assert!(s.settling(false), "the camera moved");
        frames(&mut s, TEMPORAL_SETTLE_FRAMES, moved, &settings, true);
        assert!(!s.settling(false));

        let mut brighter = settings.clone();
        brighter.exposure *= 2.0;
        frames(&mut s, 1, moved, &brighter, true);
        assert!(s.settling(false), "the settings changed");
        frames(&mut s, TEMPORAL_SETTLE_FRAMES, moved, &brighter, true);
        s.restart();
        assert!(s.settling(false), "the host said the scene changed");

        frames(&mut s, 1, moved, &brighter, false);
        assert!(!s.settling(false), "no effect averages over frames");
    }

    /// Eye adaptation keeps the view drawing until it arrives, but not forever.
    #[test]
    fn adaptation_waits_but_gives_up() {
        let settings = RenderSettings::default();
        let mut s = Settle::default();
        frames(
            &mut s,
            TEMPORAL_SETTLE_FRAMES + 5,
            Mat4::IDENTITY,
            &settings,
            false,
        );
        assert!(s.settling(true));
        assert!(!s.settling(false));
        frames(
            &mut s,
            ADAPT_SETTLE_FRAMES,
            Mat4::IDENTITY,
            &settings,
            false,
        );
        assert!(
            !s.settling(true),
            "an adaptation that never arrives stops waiting"
        );
    }
}
