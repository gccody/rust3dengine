//! Real resource bounds of streaming, per format: resident memory and decode
//! threads measured from `/proc/self` (Linux only; skipped elsewhere), and
//! the effect chain's CPU cost.
//!
//! Kept in their own test binary with one test each so no other test of the
//! process allocates or spawns threads while they measure.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use ember_audio::{
    Audio, AudioConfig, AudioFormat, BusConfig, ClipSource, EffectKind, LoadMode, PlayParams,
};

/// The measurements must not overlap (they read process-wide counters).
static SERIAL: Mutex<()> = Mutex::new(());

fn data(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

fn status(key: &str) -> Option<u64> {
    let s = std::fs::read_to_string("/proc/self/status").ok()?;
    s.lines()
        .find_map(|l| l.strip_prefix(key))
        .and_then(|rest| rest.trim_start_matches(':').split_whitespace().next())
        .and_then(|v| v.parse().ok())
}

fn rss_kib() -> u64 {
    status("VmRSS").unwrap_or(0)
}

fn threads() -> u64 {
    status("Threads").unwrap_or(0)
}

/// Spins (yielding) until `done` or the deadline; returns whether it held.
fn wait_until(deadline: Duration, mut done: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < deadline {
        if done() {
            return true;
        }
        std::thread::yield_now();
    }
    done()
}

/// A 2 s stereo 44.1 kHz WAV.
fn write_wav(path: &Path) {
    let rate = 44_100u32;
    let frames = rate * 2;
    let mut b = Vec::new();
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + frames * 4).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&rate.to_le_bytes());
    b.extend_from_slice(&(rate * 4).to_le_bytes());
    b.extend_from_slice(&4u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&(frames * 4).to_le_bytes());
    for i in 0..frames {
        let s = ((i as f32 / rate as f32 * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16;
        b.extend_from_slice(&s.to_le_bytes());
        b.extend_from_slice(&s.to_le_bytes());
    }
    std::fs::write(path, b).unwrap();
}

#[test]
fn streams_stay_within_their_documented_memory_and_threads() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    if status("VmRSS").is_none() {
        eprintln!("no /proc/self/status; skipping resource measurement");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("tone.wav");
    write_wav(&wav);
    const STREAMS: usize = 16;
    for (file, format) in [
        (wav, AudioFormat::Wav),
        (data("tone.ogg"), AudioFormat::Ogg),
        (data("tone.mp3"), AudioFormat::Mp3),
        (data("tone.flac"), AudioFormat::Flac),
    ] {
        let mut a = Audio::silent();
        a.configure(&AudioConfig {
            max_streams: STREAMS,
            ..AudioConfig::default()
        });
        a.load_clip_from("m", ClipSource::File(file.clone()), LoadMode::Stream)
            .unwrap();
        let looped = || PlayParams {
            looping: true,
            ..PlayParams::default()
        };
        // Warm up allocator pools and code paths with one stream.
        let base = threads();
        let warm = a.play("m", looped()).unwrap();
        a.update(0.01);
        wait_until(Duration::from_millis(300), || false);
        a.stop(warm);
        a.update(0.01);
        assert!(
            wait_until(Duration::from_secs(3), || threads() <= base),
            "warm-up thread ended"
        );
        let (t0, r0) = (threads(), rss_kib());

        for _ in 0..STREAMS {
            a.play("m", looped()).unwrap();
        }
        a.update(0.01);
        assert_eq!(a.streaming_voice_count(), STREAMS);
        // One decode thread per stream, each filling its ring buffer.
        let started = wait_until(Duration::from_secs(3), || threads() >= t0 + STREAMS as u64);
        a.update(0.01);
        assert!(
            started,
            "{format:?}: decode threads did not start ({} -> {}), errors {:?}, voices {}",
            t0,
            threads(),
            a.take_errors(),
            a.voice_count()
        );
        wait_until(Duration::from_millis(800), || false);
        let (t1, r1) = (threads(), rss_kib());
        let per_stream = (r1.saturating_sub(r0)) * 1024 / STREAMS as u64;
        let estimate = format.stream_bytes() as u64;
        eprintln!(
            "{format:?}: {STREAMS} streams +{} threads, {} KiB per stream (documented {} KiB)",
            t1 - t0,
            per_stream / 1024,
            estimate / 1024
        );
        assert_eq!(t1 - t0, STREAMS as u64, "{format:?}: one thread per stream");
        assert!(
            per_stream <= estimate + estimate / 4,
            "{format:?}: {} KiB per stream exceeds the documented {} KiB",
            per_stream / 1024,
            estimate / 1024
        );
        assert_eq!(
            a.resident_bytes(),
            STREAMS * format.stream_bytes(),
            "the engine accounts every stream"
        );
        // A 17th, less important stream does not get a thread: it waits
        // virtual.
        let extra = a
            .play(
                "m",
                PlayParams {
                    priority: -1,
                    ..looped()
                },
            )
            .unwrap();
        assert!(a.is_virtual(extra));
        a.update(0.01);
        assert!(threads() <= t1, "{format:?}: the stream cap holds");

        a.stop_all();
        a.update(0.01);
        assert!(
            wait_until(Duration::from_secs(3), || threads() <= t0),
            "{format:?}: decode threads end with their streams ({} left)",
            threads() - t0
        );
    }
}

#[test]
fn idle_buses_cost_no_effect_processing() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let blocks = 2000u32;
    let block_secs = 128.0 / 48_000.0;
    let measure = |a: &mut Audio| {
        // Best of three to shrug off scheduler noise.
        (0..3)
            .map(|_| {
                let t = Instant::now();
                for _ in 0..blocks {
                    a.update(0.0);
                }
                t.elapsed().as_secs_f64() / f64::from(blocks)
            })
            .fold(f64::INFINITY, f64::min)
    };
    let mut config = AudioConfig::default();
    for i in 0..35 {
        config.buses.push(BusConfig {
            name: format!("b{i}"),
            ..BusConfig::default()
        });
    }
    let mut idle = Audio::silent();
    assert!(idle.configure(&config).is_empty());
    assert_eq!(idle.bus_names().len(), 40);
    let idle_cost = measure(&mut idle);

    // The same 40 buses with every effect enabled: the cost idle buses no
    // longer pay.
    let mut busy = Audio::silent();
    busy.configure(&config);
    for bus in busy.bus_names() {
        for kind in EffectKind::ALL {
            busy.add_bus_effect(&bus, kind.name()).unwrap();
        }
        assert_eq!(busy.bus_running_effects(&bus).unwrap(), 5);
    }
    let busy_cost = measure(&mut busy);
    eprintln!(
        "40 buses: idle {:.1} us/block ({:.2}% of real time), all effects {:.1} us/block ({:.1}%)",
        idle_cost * 1e6,
        idle_cost / block_secs * 100.0,
        busy_cost * 1e6,
        busy_cost / block_secs * 100.0
    );
    assert!(
        idle_cost < block_secs * 0.05,
        "40 idle buses cost {:.1}% of real time",
        idle_cost / block_secs * 100.0
    );
    assert!(
        idle_cost * 4.0 < busy_cost,
        "disabled effects must not be processed"
    );

    // Removing the effects releases them again.
    for bus in busy.bus_names() {
        for kind in EffectKind::ALL {
            busy.remove_bus_effect(&bus, kind.name()).unwrap();
        }
    }
    for _ in 0..20 {
        busy.update(1.0 / 60.0);
    }
    for bus in busy.bus_names() {
        assert_eq!(busy.bus_running_effects(&bus).unwrap(), 0, "{bus}");
    }
    let released = measure(&mut busy);
    assert!(released * 2.0 < busy_cost, "released effects stop costing");
}
