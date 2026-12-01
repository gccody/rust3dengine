//! The clip cache: decoded (static) and streamed clips.
//!
//! Short sounds are decoded once into memory ([`StaticSoundData`]) so they
//! start instantly and can overlap freely. Long sounds (music, ambience) are
//! *streamed*: a cache entry only remembers where the encoded data lives and
//! every voice decodes it incrementally on kira's decoder thread into a small
//! ring buffer. Decoded PCM costs 8 bytes per frame (stereo `f32`), which is
//! ~21 MB per minute at 44.1 kHz, so streaming is what keeps a game with a
//! soundtrack within a predictable memory budget. Streams read straight from
//! the file when the asset source is a plain directory
//! ([`ClipSource::File`]); packed bundles keep only the *encoded* bytes.

use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use kira::Frame;
use kira::sound::FromFileError;
use kira::sound::static_sound::StaticSoundData;
use kira::sound::streaming::StreamingSoundData;

/// Largest encoded clip accepted into memory (bytes).
pub const MAX_CLIP_BYTES: u64 = 512 * 1024 * 1024;

/// Approximate memory a streaming voice holds while playing: kira's decode
/// ring buffer of 16 384 timestamped frames plus decoder state.
pub const STREAM_VOICE_BYTES: usize = 16_384 * 16 + 32 * 1024;

/// Where a clip's encoded data comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipSource {
    /// The complete encoded file in memory.
    Bytes(Vec<u8>),
    /// A file on disk (streamed directly from it when streaming).
    File(PathBuf),
}

/// How a clip should be held.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoadMode {
    /// Stream clips at least `stream_min_seconds` long, decode the rest.
    #[default]
    Auto,
    /// Always decode into memory.
    Static,
    /// Always stream.
    Stream,
}

/// Encoded data a stream decodes from.
#[derive(Clone, Debug)]
pub(crate) enum StreamSource {
    File(PathBuf),
    Memory(Arc<[u8]>),
}

impl StreamSource {
    pub(crate) fn open(&self) -> Result<StreamingSoundData<FromFileError>, FromFileError> {
        match self {
            Self::File(path) => StreamingSoundData::from_file(path),
            Self::Memory(bytes) => StreamingSoundData::from_cursor(Cursor::new(bytes.clone())),
        }
    }

    fn resident_bytes(&self) -> usize {
        match self {
            Self::File(_) => 0,
            Self::Memory(bytes) => bytes.len(),
        }
    }
}

/// A cached clip.
pub(crate) enum ClipData {
    Static(Box<StaticSoundData>),
    Stream(StreamSource),
}

pub(crate) struct Clip {
    pub(crate) data: ClipData,
    pub(crate) duration: f64,
    pub(crate) keep_loaded: bool,
}

impl Clip {
    pub(crate) fn streamed(&self) -> bool {
        matches!(self.data, ClipData::Stream(_))
    }

    /// Bytes the cache entry itself keeps alive.
    pub(crate) fn resident_bytes(&self) -> usize {
        match &self.data {
            ClipData::Static(d) => d.num_frames() * size_of::<Frame>(),
            ClipData::Stream(s) => s.resident_bytes(),
        }
    }
}

fn decode_error(path: &str, e: impl std::fmt::Display) -> crate::AudioError {
    crate::AudioError::Decode {
        path: path.to_string(),
        message: e.to_string(),
    }
}

fn read_file(path: &str, file: &PathBuf) -> Result<Vec<u8>, crate::AudioError> {
    let len = std::fs::metadata(file)
        .map_err(|e| decode_error(path, e))?
        .len();
    if len > MAX_CLIP_BYTES {
        return Err(decode_error(
            path,
            format!("file is {len} bytes; clips held in memory are limited to {MAX_CLIP_BYTES}"),
        ));
    }
    std::fs::read(file).map_err(|e| decode_error(path, e))
}

/// Loads a clip according to `mode`.
pub(crate) fn load(
    path: &str,
    source: ClipSource,
    mode: LoadMode,
    stream_min_seconds: f64,
) -> Result<Clip, crate::AudioError> {
    let stream_source = match source {
        ClipSource::File(f) => StreamSource::File(f),
        ClipSource::Bytes(b) => {
            if b.len() as u64 > MAX_CLIP_BYTES {
                return Err(decode_error(
                    path,
                    format!("{} bytes exceeds the {MAX_CLIP_BYTES} byte limit", b.len()),
                ));
            }
            StreamSource::Memory(Arc::from(b))
        }
    };
    if mode != LoadMode::Static {
        // Probing only parses headers; nothing is decoded.
        match stream_source.open() {
            Ok(probe) => {
                let duration = probe.duration().as_secs_f64();
                if mode == LoadMode::Stream || duration >= stream_min_seconds {
                    drop(probe);
                    return Ok(Clip {
                        data: ClipData::Stream(stream_source),
                        duration,
                        keep_loaded: false,
                    });
                }
            }
            Err(e) => {
                // Formats without a frame count in their headers (some MP3s)
                // cannot be streamed; decoding them fully still works.
                if mode == LoadMode::Stream {
                    log::warn!("`{path}` cannot be streamed ({e}); decoding it into memory");
                }
            }
        }
    }
    let data = match stream_source {
        StreamSource::Memory(bytes) => StaticSoundData::from_cursor(Cursor::new(bytes)),
        StreamSource::File(f) => StaticSoundData::from_cursor(Cursor::new(read_file(path, &f)?)),
    }
    .map_err(|e| decode_error(path, e))?;
    let duration = data.duration().as_secs_f64();
    Ok(Clip {
        data: ClipData::Static(Box::new(data)),
        duration,
        keep_loaded: false,
    })
}

/// Duration helper used by the public API.
pub(crate) fn duration_of(clip: &Clip) -> Duration {
    Duration::from_secs_f64(clip.duration.max(0.0))
}
