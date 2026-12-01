//! The clip cache: decoded (static) and streamed clips.
//!
//! Short sounds are decoded once into memory ([`StaticSoundData`]) so they
//! start instantly and can overlap freely. Long sounds (music, ambience) are
//! *streamed*: a cache entry only remembers where the encoded data lives
//! (plus the probed length and format) and every voice decodes it
//! incrementally on its own kira decode thread into a ring buffer. Decoded
//! PCM costs 8 bytes per frame (stereo `f32`), ~21 MB per minute at 44.1 kHz,
//! so streaming is what keeps a game with a soundtrack within a predictable
//! memory budget. Streams read straight from the file when the asset source
//! is a plain directory ([`ClipSource::File`]); packed bundles keep only the
//! *encoded* bytes.
//!
//! Every streamed clip is probed and validated once when it is loaded
//! ([`crate::decoder::probe`]); starting a stream then does no I/O on the
//! game thread.

use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use kira::Frame;
use kira::sound::static_sound::StaticSoundData;

use crate::decoder::{AudioFormat, ProbeInfo};

/// Largest encoded clip accepted into memory (bytes).
pub const MAX_CLIP_BYTES: u64 = 512 * 1024 * 1024;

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
    fn resident_bytes(&self) -> usize {
        match self {
            Self::File(_) => 0,
            Self::Memory(bytes) => bytes.len(),
        }
    }

    /// Cheap check (no decoding) that the data is still there: a stream
    /// whose file was deleted fails `play` instead of starting silently.
    pub(crate) fn available(&self) -> Result<(), String> {
        match self {
            Self::File(path) if !path.is_file() => {
                Err(format!("the file {} no longer exists", path.display()))
            }
            _ => Ok(()),
        }
    }
}

/// A cached clip.
pub(crate) enum ClipData {
    Static(Box<StaticSoundData>),
    Stream {
        source: StreamSource,
        info: ProbeInfo,
    },
}

pub(crate) struct Clip {
    pub(crate) data: ClipData,
    pub(crate) duration: f64,
    pub(crate) keep_loaded: bool,
}

impl Clip {
    pub(crate) fn streamed(&self) -> bool {
        matches!(self.data, ClipData::Stream { .. })
    }

    /// Format of a streamed clip.
    pub(crate) fn stream_format(&self) -> Option<AudioFormat> {
        match &self.data {
            ClipData::Stream { info, .. } => Some(info.format),
            ClipData::Static(_) => None,
        }
    }

    /// Bytes the cache entry itself keeps alive.
    pub(crate) fn resident_bytes(&self) -> usize {
        match &self.data {
            ClipData::Static(d) => d.num_frames() * size_of::<Frame>(),
            ClipData::Stream { source, .. } => source.resident_bytes(),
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
///
/// `Stream` and `Auto` probe and validate the data first (a truncated or
/// corrupt file is rejected). `Auto` falls back to a full decode when the
/// probe fails but the decoder can still recover audio from the data.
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
    let stream_clip = |source: StreamSource, info: ProbeInfo| Clip {
        data: ClipData::Stream { source, info },
        duration: info.duration(),
        keep_loaded: false,
    };
    let mut probed = None;
    if mode != LoadMode::Static {
        match crate::decoder::probe(&stream_source) {
            Ok(info) => {
                if mode == LoadMode::Stream || info.duration() >= stream_min_seconds {
                    return Ok(stream_clip(stream_source, info));
                }
                probed = Some(info);
            }
            Err(e) if mode == LoadMode::Stream => return Err(decode_error(path, e)),
            Err(e) => {
                log::warn!("`{path}`: {e}; trying a full decode");
            }
        }
    }
    let decoded = match &stream_source {
        StreamSource::Memory(bytes) => StaticSoundData::from_cursor(Cursor::new(bytes.clone())),
        StreamSource::File(f) => StaticSoundData::from_cursor(Cursor::new(read_file(path, f)?)),
    };
    let data = match (decoded, probed) {
        (Ok(data), _) => data,
        // The full decode is stricter than streaming (it fails on a damaged
        // tail); the validated stream still plays everything that is there.
        (Err(e), Some(info)) => {
            log::warn!("`{path}`: {e}; streaming it instead");
            return Ok(stream_clip(stream_source, info));
        }
        (Err(e), None) => return Err(decode_error(path, e)),
    };
    if data.num_frames() == 0 {
        return Err(decode_error(path, "the file contains no audio"));
    }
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
