//! Profiling sessions of the player: `EMBER_PROFILE=<trace.json>`.
//!
//! The frame profiler ([`ember_core::profiler`]) records into memory; this
//! module decides when a game run records and where the result goes, so
//! profiling a game needs no code change and no rebuild:
//!
//! ```sh
//! EMBER_PROFILE=trace.json ember-player --project projects/brackeys3d
//! ```
//!
//! records every frame until the game quits (or [`ember_core::profiler::MAX_FRAMES`]
//! frames, or `EMBER_PROFILE_FRAMES`), skips the first `EMBER_PROFILE_SKIP`
//! frames (default 60: shader compilation and uploads are not the game's
//! steady state), then writes the Chrome trace to `trace.json` (open it in
//! <https://ui.perfetto.dev>) and the summary table to `trace.txt`, and logs
//! the summary.

use std::path::{Path, PathBuf};

use ember_core::profiler::{self, Capture};

/// Environment variable naming the trace file; profiling is on when set.
pub const PROFILE_ENV: &str = "EMBER_PROFILE";
/// Environment variable limiting the recorded frames.
pub const PROFILE_FRAMES_ENV: &str = "EMBER_PROFILE_FRAMES";
/// Environment variable setting the warm-up frames left out of the result.
pub const PROFILE_SKIP_ENV: &str = "EMBER_PROFILE_SKIP";
/// Warm-up frames skipped by default.
pub const DEFAULT_SKIP: usize = 60;

/// A running capture and where it goes.
#[derive(Debug)]
pub struct ProfileSession {
    trace: PathBuf,
    skip: usize,
}

/// Where a finished session wrote its files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileOutput {
    /// The Chrome trace (JSON).
    pub trace: PathBuf,
    /// The summary table (text).
    pub summary: PathBuf,
}

impl ProfileSession {
    /// Starts a session when [`PROFILE_ENV`] is set.
    pub fn from_env() -> Option<Self> {
        let get = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        let trace = get(PROFILE_ENV)?;
        let frames = get(PROFILE_FRAMES_ENV).and_then(|v| v.trim().parse().ok());
        let skip = get(PROFILE_SKIP_ENV).and_then(|v| v.trim().parse().ok());
        Some(Self::start(PathBuf::from(trace), frames, skip))
    }

    /// Starts recording up to `frames` frames (plus the skipped ones) into
    /// `trace`, leaving out the first `skip` frames (default
    /// [`DEFAULT_SKIP`]).
    pub fn start(trace: PathBuf, frames: Option<usize>, skip: Option<usize>) -> Self {
        let skip = skip.unwrap_or(DEFAULT_SKIP);
        let frames = frames.map_or(profiler::MAX_FRAMES, |f| f.saturating_add(skip));
        profiler::start(frames);
        log::info!(
            "profiling into {} (skipping {skip} warm-up frames)",
            trace.display()
        );
        Self { trace, skip }
    }

    /// Has the capture recorded all the frames it was started for?
    pub fn is_full(&self) -> bool {
        profiler::is_full()
    }

    /// Stops the capture and writes the trace and summary files.
    pub fn finish(self) -> std::io::Result<ProfileOutput> {
        let mut capture = profiler::stop().unwrap_or_default();
        capture.skip_frames(self.skip);
        write_capture(&capture, &self.trace)
    }
}

/// Writes `capture` as a Chrome trace to `trace` and its summary table
/// next to it (`.txt`), and logs the summary.
pub fn write_capture(capture: &Capture, trace: &Path) -> std::io::Result<ProfileOutput> {
    let summary_path = trace.with_extension("txt");
    let text = capture.summary_text();
    let json = serde_json::to_vec(&capture.chrome_trace()).map_err(std::io::Error::other)?;
    if let Some(dir) = trace.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    ember_core::fsutil::atomic_write(trace, &json)?;
    ember_core::fsutil::atomic_write(&summary_path, text.as_bytes())?;
    log::info!(
        "profile of {} frames written to {} (summary: {}):\n{text}",
        capture.frames().len(),
        trace.display(),
        summary_path.display()
    );
    Ok(ProfileOutput {
        trace: trace.to_path_buf(),
        summary: summary_path,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_writes_a_trace_and_a_summary() {
        let dir = tempfile::tempdir().unwrap();
        let trace = dir.path().join("out").join("trace.json");
        let session = ProfileSession::start(trace.clone(), Some(3), Some(2));
        let mut frames = 0;
        while !session.is_full() {
            {
                let _s = profiler::scope("work");
            }
            profiler::end_frame();
            frames += 1;
            assert!(frames <= 5, "the capture never filled");
        }
        assert_eq!(frames, 5);
        let out = session.finish().unwrap();
        assert_eq!(out.summary, dir.path().join("out").join("trace.txt"));
        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&out.trace).unwrap()).unwrap();
        let events = json["traceEvents"].as_array().unwrap();
        // Two warm-up frames were dropped, three remain.
        assert_eq!(
            events
                .iter()
                .filter(|e| e["name"].as_str().is_some_and(|n| n.starts_with("frame ")))
                .count(),
            3
        );
        let text = std::fs::read_to_string(&out.summary).unwrap();
        assert!(text.contains("work"), "{text}");
        assert!(!profiler::is_enabled());
    }
}
