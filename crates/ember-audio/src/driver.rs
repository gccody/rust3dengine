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
    /// Lets the backend reclaim finished and dropped resources.
    fn maintain(&mut self);
}

struct KiraDriver<B: Backend> {
    manager: AudioManager<B>,
    device: bool,
    /// Drives the renderer of backends without an audio thread (the mock
    /// backend): without it, finished sounds and dropped tracks are never
    /// freed and the resource capacity eventually runs out.
    pump: Option<fn(&mut AudioManager<B>)>,
}

fn pump_mock(manager: &mut AudioManager<MockBackend>) {
    let backend = manager.backend_mut();
    // Apply queued commands (new sounds, stops), render one short block so
    // stopped sounds reach their end, then remove the finished sounds and,
    // in further passes, their now empty spatial and bus tracks.
    backend.on_start_processing();
    backend.process();
    backend.on_start_processing();
    backend.on_start_processing();
    backend.on_start_processing();
}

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

    fn maintain(&mut self) {
        if let Some(pump) = self.pump {
            pump(&mut self.manager);
        }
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
    AudioManager::<DefaultBackend>::new(manager_settings())
        .map(|manager| {
            Box::new(KiraDriver {
                manager,
                device: true,
                pump: None,
            }) as Box<dyn Driver>
        })
        .map_err(|e| e.to_string())
}

/// kira's mock backend: renders nothing, but runs the full mixer graph.
pub(crate) fn mock() -> Result<Box<dyn Driver>, String> {
    // A realistic sample rate keeps rendering cheap: the mock's default of
    // 1 Hz makes kira resample every clip thousands of times over.
    let settings = AudioManagerSettings {
        backend_settings: MockBackendSettings {
            sample_rate: 48_000,
        },
        ..manager_settings()
    };
    AudioManager::<MockBackend>::new(settings)
        .map(|manager| {
            Box::new(KiraDriver {
                manager,
                device: false,
                pump: Some(pump_mock),
            }) as Box<dyn Driver>
        })
        .map_err(|e| format!("{e:?}"))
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
