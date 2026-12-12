//! The exposure meter: what eye adaptation measured, read back for tools.
//!
//! Lighting artists judge exposure with numbers, not by eye: Unreal's "HDR (Eye
//! Adaptation)" visualisation shows the scene's luminance histogram and the EV the camera
//! settled on, and a cinema camera's false colour shows which stops a pixel sits in. The
//! eye adaptation pass (`exposure.wgsl`) already builds that histogram every frame it
//! runs; with metering on ([`super::Renderer::set_exposure_metering`]) it runs even with
//! a fixed exposure, and its state (adapted and target EV, the unclamped average and the
//! 64-bin histogram) is copied to a small staging buffer and mapped asynchronously, at
//! most one readback in flight, so reading it never stalls a frame. The result is what a
//! recent frame measured ([`ExposureMeter`]).

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use crate::context::GpuContext;

/// Bins of the histogram.
pub const METER_BINS: usize = 64;
/// EV (log2 of luminance / 0.18) of the low edge of the first bin.
pub const METER_MIN_EV: f32 = -16.0;
/// EV of the high edge of the last bin.
pub const METER_MAX_EV: f32 = 16.0;
/// Floats of the eye adaptation state buffer: adapted EV, target EV, adapted flag,
/// unclamped average EV, then the histogram.
pub(crate) const STATE_FLOATS: usize = 4 + METER_BINS;

const IDLE: u8 = 0;
const ENCODED: u8 = 1;
const MAPPING: u8 = 2;
const READY: u8 = 3;
const FAILED: u8 = 4;

/// What the exposure meter measured in a recent frame. EVs are stops of the scene's
/// luminance relative to middle grey (0.18) before any exposure; a host adds its own
/// reference (Ember: camera EV100 15 at exposure 0) to show EV100.
#[derive(Clone, Debug, PartialEq)]
pub struct ExposureMeter {
    /// Average scene luminance in EV (centre-weighted, between the auto exposure's
    /// percentiles), not clamped to its range.
    pub average_ev: f32,
    /// The EV eye adaptation aims at (the average clamped to its range).
    pub target_ev: f32,
    /// The EV it has adapted to (what the image was exposed with when auto exposure is on).
    pub adapted_ev: f32,
    /// Whether auto exposure was on for that frame (else `adapted_ev` was not applied).
    pub auto_exposure: bool,
    /// The fixed exposure of that frame in stops (manual exposure and compensations).
    pub exposure_stops: f32,
    /// Share of the (centre-weighted) samples in each of [`METER_BINS`] bins, evenly
    /// spaced from [`METER_MIN_EV`] to [`METER_MAX_EV`].
    pub histogram: Vec<f32>,
}

impl ExposureMeter {
    /// The stops the image was exposed with in total: the fixed exposure, minus the
    /// adaptation when auto exposure is on.
    #[must_use]
    pub fn applied_stops(&self) -> f32 {
        if self.auto_exposure {
            self.exposure_stops - self.adapted_ev
        } else {
            self.exposure_stops
        }
    }

    /// The EV at the centre of histogram bin `bin`.
    #[must_use]
    pub fn bin_ev(bin: usize) -> f32 {
        METER_MIN_EV + (bin as f32 + 0.5) * (METER_MAX_EV - METER_MIN_EV) / METER_BINS as f32
    }

    fn from_state(state: &[f32], auto_exposure: bool, exposure_stops: f32) -> Option<Self> {
        if state.len() < STATE_FLOATS || state[2] < 0.5 {
            return None;
        }
        let finite = |v: f32| if v.is_finite() { v } else { 0.0 };
        Some(Self {
            adapted_ev: finite(state[0]),
            target_ev: finite(state[1]),
            average_ev: finite(state[3]),
            auto_exposure,
            exposure_stops: finite(exposure_stops),
            histogram: state[4..STATE_FLOATS]
                .iter()
                .map(|v| finite(*v).max(0.0))
                .collect(),
        })
    }
}

/// The staging buffer and the latest reading.
pub(crate) struct MeterReadback {
    buffer: wgpu::Buffer,
    state: Arc<AtomicU8>,
    /// Auto exposure and fixed stops of the frame being read.
    pending: (bool, f32),
    latest: Option<ExposureMeter>,
}

impl std::fmt::Debug for MeterReadback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MeterReadback")
            .field("latest", &self.latest)
            .finish_non_exhaustive()
    }
}

impl MeterReadback {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        Self {
            buffer: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("exposure meter readback"),
                size: (STATE_FLOATS * 4) as u64,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            state: Arc::new(AtomicU8::new(IDLE)),
            pending: (false, 0.0),
            latest: None,
        }
    }

    /// Copies the meter's state into the staging buffer unless a readback is in flight.
    pub(crate) fn encode(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        state: &wgpu::Buffer,
        auto_exposure: bool,
        exposure_stops: f32,
    ) {
        if self.state.load(Ordering::Acquire) != IDLE {
            return;
        }
        encoder.copy_buffer_to_buffer(state, 0, &self.buffer, 0, (STATE_FLOATS * 4) as u64);
        self.pending = (auto_exposure, exposure_stops);
        self.state.store(ENCODED, Ordering::Release);
    }

    /// Starts mapping a submitted copy.
    pub(crate) fn after_submit(&mut self) {
        if self.state.load(Ordering::Acquire) != ENCODED {
            return;
        }
        self.state.store(MAPPING, Ordering::Release);
        let state = Arc::clone(&self.state);
        self.buffer
            .map_async(wgpu::MapMode::Read, .., move |result| {
                state.store(
                    if result.is_ok() { READY } else { FAILED },
                    Ordering::Release,
                );
            });
    }

    /// Reads a finished copy; with `wait`, blocks until a mapping in flight finishes.
    pub(crate) fn collect(&mut self, ctx: &GpuContext, wait: bool) {
        if self.state.load(Ordering::Acquire) == MAPPING {
            let poll = if wait {
                wgpu::PollType::wait_indefinitely()
            } else {
                wgpu::PollType::Poll
            };
            let _ = ctx.device.poll(poll);
        }
        match self.state.load(Ordering::Acquire) {
            READY => {
                let floats: Option<Vec<f32>> = self
                    .buffer
                    .get_mapped_range(..)
                    .ok()
                    .map(|m| bytemuck::cast_slice::<u8, f32>(&m).to_vec());
                self.buffer.unmap();
                if let Some(floats) = floats
                    && let Some(m) =
                        ExposureMeter::from_state(&floats, self.pending.0, self.pending.1)
                {
                    self.latest = Some(m);
                }
                self.state.store(IDLE, Ordering::Release);
            }
            FAILED => self.state.store(IDLE, Ordering::Release),
            _ => {}
        }
    }

    pub(crate) fn latest(&self) -> Option<&ExposureMeter> {
        self.latest.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readings_need_a_metered_frame_and_are_sanitised() {
        let mut state = vec![0.0; STATE_FLOATS];
        assert!(
            ExposureMeter::from_state(&state, true, 0.0).is_none(),
            "never adapted"
        );
        state[0] = -3.0;
        state[1] = -2.0;
        state[2] = 1.0;
        state[3] = f32::NAN;
        state[4 + 10] = 0.75;
        state[4 + 11] = -1.0;
        let m = ExposureMeter::from_state(&state, true, 2.0).unwrap();
        assert_eq!(m.average_ev, 0.0, "NaN becomes 0");
        assert_eq!(m.histogram.len(), METER_BINS);
        assert_eq!(m.histogram[10], 0.75);
        assert_eq!(m.histogram[11], 0.0);
        assert_eq!(
            m.applied_stops(),
            5.0,
            "2 stops of exposure, adapted 3 brighter"
        );
        let fixed = ExposureMeter::from_state(&state, false, 2.0).unwrap();
        assert_eq!(fixed.applied_stops(), 2.0);
        assert!((ExposureMeter::bin_ev(0) - (-15.75)).abs() < 1e-6);
        assert!((ExposureMeter::bin_ev(METER_BINS - 1) - 15.75).abs() < 1e-6);
    }
}
