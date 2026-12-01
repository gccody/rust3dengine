//! The backend seam: a real audio device or kira's mock backend.
//!
//! `AudioManager<B>` is generic over its backend, but the rest of the audio
//! system only needs a handful of manager-level operations (creating the
//! listener and bus tracks); everything below that works through
//! backend-agnostic kira handles. Hiding the manager behind [`Driver`] lets
//! [`crate::Audio`] run identically on a sound card and on the silent mock
//! backend used by tests, CI and headless servers.

use glam::{Quat, Vec3};
use kira::backend::Backend;
use kira::backend::mock::{MockBackend, MockBackendSettings};
use kira::listener::ListenerHandle;
use kira::track::{MainTrackBuilder, MainTrackHandle, TrackBuilder, TrackHandle};
use kira::{AudioManager, AudioManagerSettings, Capacities, DefaultBackend};

use crate::{MAX_BUSES, MAX_VOICES};

/// Manager-level operations the audio system needs.
pub(crate) trait Driver: Send {
    fn add_listener(&mut self, position: Vec3, rotation: Quat) -> Option<ListenerHandle>;
    fn add_sub_track(&mut self, builder: TrackBuilder) -> Result<TrackHandle, String>;
    fn main_track(&mut self) -> &mut MainTrackHandle;
    fn is_device(&self) -> bool;
    /// Called once per frame after `dt` seconds of real time: lets backends
    /// without an audio thread render and reclaim finished resources.
    fn maintain(&mut self, dt: f32);
}

/// How a backend without an audio thread is driven.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Pump {
    /// A real device renders on its own thread.
    Off,
    /// Silent mock: render one short block per frame (enough to apply
    /// commands and free finished sounds; the logical model keeps time).
    Minimal,
    /// Device stand-in: render exactly the elapsed time.
    Realtime { pending: f64 },
}

struct KiraDriver<B: Backend> {
    manager: AudioManager<B>,
    device: bool,
    pump: Pump,
    render: Option<fn(&mut AudioManager<B>, usize)>,
}

/// Renders `blocks` blocks on the mock backend, then lets it remove
/// finished sounds and, in further passes, their now empty spatial and bus
/// tracks.
fn render_mock(manager: &mut AudioManager<MockBackend>, blocks: usize) {
    let backend = manager.backend_mut();
    for _ in 0..blocks {
        backend.on_start_processing();
        backend.process();
    }
    backend.on_start_processing();
    backend.on_start_processing();
    backend.on_start_processing();
}

/// Frames per mock block (kira's internal buffer size).
const BLOCK_FRAMES: f64 = 128.0;
/// Sample rate of the mock backends.
const MOCK_RATE: u32 = 48_000;

impl<B: Backend> Driver for KiraDriver<B>
where
    AudioManager<B>: Send,
{
    fn add_listener(&mut self, position: Vec3, rotation: Quat) -> Option<ListenerHandle> {
        self.manager.add_listener(position, rotation).ok()
    }

    fn add_sub_track(&mut self, builder: TrackBuilder) -> Result<TrackHandle, String> {
        self.manager
            .add_sub_track(builder)
            .map_err(|e| e.to_string())
    }

    fn main_track(&mut self) -> &mut MainTrackHandle {
        self.manager.main_track()
    }

    fn is_device(&self) -> bool {
        self.device
    }

    fn maintain(&mut self, dt: f32) {
        let Some(render) = self.render else {
            return;
        };
        let blocks = match &mut self.pump {
            Pump::Off => return,
            Pump::Minimal => 1,
            Pump::Realtime { pending } => {
                *pending += f64::from(dt.max(0.0)) * f64::from(MOCK_RATE) / BLOCK_FRAMES;
                // At most ten seconds per frame: a stand-in, not a stress test.
                let n = pending.floor().min(3750.0);
                *pending -= n;
                n as usize
            }
        };
        render(&mut self.manager, blocks);
    }
}

/// Manager settings with room for every voice and bus. Voices never play on
/// the main track directly: the main track only carries the listener volume
/// and feeds the `master` bus track.
fn manager_settings<B: Backend>() -> AudioManagerSettings<B>
where
    B::Settings: Default,
{
    AudioManagerSettings {
        capacities: Capacities {
            // Bus tracks, plus headroom for buses being rebuilt by
            // `Audio::configure` while the old ones are still draining.
            sub_track_capacity: MAX_BUSES * 2 + 8,
            ..Capacities::default()
        },
        main_track_builder: MainTrackBuilder::new().sound_capacity(8),
        ..AudioManagerSettings::default()
    }
}

/// Opens the default output device.
pub(crate) fn device() -> Result<Box<dyn Driver>, String> {
    let manager =
        AudioManager::<DefaultBackend>::new(manager_settings()).map_err(|e| e.to_string())?;
    Ok(Box::new(KiraDriver {
        manager,
        device: true,
        pump: Pump::Off,
        render: None,
    }))
}

fn mock_manager() -> Result<AudioManager<MockBackend>, String> {
    // A realistic sample rate keeps rendering cheap: the mock's default of
    // 1 Hz makes kira resample every clip thousands of times over.
    let settings = AudioManagerSettings {
        backend_settings: MockBackendSettings {
            sample_rate: MOCK_RATE,
        },
        ..manager_settings()
    };
    AudioManager::<MockBackend>::new(settings).map_err(|e| format!("{e:?}"))
}

/// kira's mock backend: renders nothing audible, but runs the full mixer
/// graph.
pub(crate) fn mock() -> Result<Box<dyn Driver>, String> {
    Ok(Box::new(KiraDriver {
        manager: mock_manager()?,
        device: false,
        pump: Pump::Minimal,
        render: Some(render_mock),
    }))
}

/// The mock backend rendering in real time and reporting itself as a device
/// (see `Audio::simulated_device`).
pub(crate) fn simulated() -> Result<Box<dyn Driver>, String> {
    Ok(Box::new(KiraDriver {
        manager: mock_manager()?,
        device: true,
        pump: Pump::Realtime { pending: 0.0 },
        render: Some(render_mock),
    }))
}

/// Track builder for a bus: room for every voice (sounds and spatial
/// sub-tracks) twice over — stolen voices keep their slot until the audio
/// thread has faded them out, so a frame that replaces every voice needs
/// both generations at once — plus child buses.
pub(crate) fn bus_track_builder() -> TrackBuilder {
    TrackBuilder::new()
        .sound_capacity(MAX_VOICES * 2 + 16)
        .sub_track_capacity(MAX_VOICES * 2 + MAX_BUSES + 16)
}
