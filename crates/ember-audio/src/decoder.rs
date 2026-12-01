//! Ember's streaming decoder and audio file validation.
//!
//! kira streams through any [`kira::sound::streaming::Decoder`]. Ember
//! supplies its own instead of kira's built-in one for three reasons:
//!
//! * **No I/O on the game thread.** kira's decoder opens and probes the file
//!   when a sound is *started*, which costs milliseconds per play for OGG.
//!   [`StreamDecoder`] is built from a [`ProbeInfo`] cached when the clip
//!   was loaded and opens the file lazily on kira's decode thread.
//! * **Truncated data fails loudly.** kira's decoder returns an empty chunk
//!   at an unexpected end of data and its decode loop then spins forever.
//!   This decoder pads a few missing frames at the very end (encoders
//!   disagree slightly about lengths) and otherwise reports an error, which
//!   the audio system turns into a stopped voice and a log entry.
//! * **Unknown lengths.** Formats without a frame count in their headers
//!   (MP3 without a Xing/Info frame) are measured once at load by scanning
//!   packet durations — no decoding — so they can still be streamed instead
//!   of being decoded into hundreds of megabytes.
//!
//! [`probe`] also validates clips when they are loaded: it decodes a packet
//! near the end of the stream, so a file whose header promises more audio
//! than it contains is rejected before it can fail mid-game.

use std::fmt;
use std::io::Cursor;

use kira::Frame;
use symphonia::core::audio::conv::{FromSample, IntoSample};
use symphonia::core::audio::sample::Sample;
use symphonia::core::audio::{Audio as _, AudioBuffer, GenericAudioBufferRef};
use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::AudioDecoder;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::units::Timestamp;

use crate::clip::StreamSource;

/// Container format of a clip, from its magic bytes (used for memory
/// accounting; decoding does not depend on it).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioFormat {
    /// RIFF/WAVE (PCM).
    Wav,
    /// Ogg (Vorbis).
    Ogg,
    /// MPEG layer 3.
    Mp3,
    /// FLAC.
    Flac,
    /// Anything else symphonia recognizes.
    Other,
}

impl AudioFormat {
    fn sniff(head: &[u8]) -> Self {
        if head.starts_with(b"RIFF") {
            Self::Wav
        } else if head.starts_with(b"OggS") {
            Self::Ogg
        } else if head.starts_with(b"fLaC") {
            Self::Flac
        } else if head.starts_with(b"ID3")
            || (head.len() >= 2 && head[0] == 0xFF && head[1] & 0xE0 == 0xE0)
        {
            Self::Mp3
        } else {
            Self::Other
        }
    }

    /// Measured resident memory of one playing stream of this format: kira's
    /// decode ring buffer (16 384 timestamped frames, 256 KiB), the decode
    /// thread's stack and the decoder state (symphonia's read buffer and,
    /// for Vorbis, its sizeable setup and window tables). See
    /// `tests/stream_resources.rs`, which checks these figures against the
    /// process's real RSS.
    pub fn stream_bytes(self) -> usize {
        const KIB: usize = 1024;
        match self {
            Self::Wav => 480 * KIB,
            Self::Flac => 640 * KIB,
            Self::Mp3 => 640 * KIB,
            Self::Ogg | Self::Other => 1800 * KIB,
        }
    }
}

/// What [`probe`] learned about a clip; cached with the clip so starting a
/// stream needs no I/O.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ProbeInfo {
    pub(crate) sample_rate: u32,
    pub(crate) num_frames: usize,
    pub(crate) format: AudioFormat,
}

impl ProbeInfo {
    pub(crate) fn duration(&self) -> f64 {
        self.num_frames as f64 / f64::from(self.sample_rate.max(1))
    }
}

/// An error while streaming (shown in the engine log).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamError(pub String);

impl fmt::Display for StreamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for StreamError {}

fn err(what: &str, e: impl fmt::Display) -> StreamError {
    StreamError(format!("{what}: {e}"))
}

fn media(source: &StreamSource) -> Result<(Box<dyn MediaSource>, AudioFormat), StreamError> {
    match source {
        StreamSource::File(path) => {
            let mut file = std::fs::File::open(path).map_err(|e| err("cannot open", e))?;
            let mut head = [0u8; 4];
            let n = std::io::Read::read(&mut file, &mut head).map_err(|e| err("cannot read", e))?;
            std::io::Seek::rewind(&mut file).map_err(|e| err("cannot read", e))?;
            Ok((Box::new(file), AudioFormat::sniff(&head[..n])))
        }
        StreamSource::Memory(bytes) => Ok((
            Box::new(Cursor::new(bytes.clone())),
            AudioFormat::sniff(&bytes[..bytes.len().min(4)]),
        )),
    }
}

struct Open {
    reader: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    sample_rate: u32,
    header_frames: Option<u64>,
    /// Frame index of the next decoded frame.
    position: usize,
}

fn open(source: &StreamSource) -> Result<(Open, AudioFormat), StreamError> {
    let (media, format) = media(source)?;
    let mss = MediaSourceStream::new(media, Default::default());
    let reader = symphonia::default::get_probe()
        .probe(&Hint::new(), mss, Default::default(), Default::default())
        .map_err(|e| err("unrecognized audio data", e))?;
    let track = reader
        .default_track(TrackType::Audio)
        .ok_or_else(|| StreamError("no audio track".into()))?;
    let track_id = track.id;
    let header_frames = track.num_frames;
    let Some(CodecParameters::Audio(params)) = track.codec_params.as_ref() else {
        return Err(StreamError("no audio track".into()));
    };
    let sample_rate = params
        .sample_rate
        .filter(|r| *r > 0)
        .ok_or_else(|| StreamError("unknown sample rate".into()))?;
    if let Some(ch) = &params.channels
        && !(1..=2).contains(&ch.count())
    {
        return Err(StreamError(format!(
            "{} channels are not supported (mono or stereo only)",
            ch.count()
        )));
    }
    let decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &Default::default())
        .map_err(|e| err("unsupported codec", e))?;
    Ok((
        Open {
            reader,
            decoder,
            track_id,
            sample_rate,
            header_frames,
            position: 0,
        },
        format,
    ))
}

fn frames_of<S: Sample>(buffer: &AudioBuffer<S>) -> Result<Vec<Frame>, StreamError>
where
    f32: FromSample<S>,
{
    match (buffer.plane(0), buffer.plane(1), buffer.num_planes()) {
        (Some(mono), _, 1) => Ok(mono
            .iter()
            .map(|s| Frame::from_mono((*s).into_sample()))
            .collect()),
        (Some(left), Some(right), 2) => Ok(left
            .iter()
            .zip(right.iter())
            .map(|(l, r)| Frame::new((*l).into_sample(), (*r).into_sample()))
            .collect()),
        _ => Err(StreamError(
            "unsupported channel layout (mono or stereo only)".into(),
        )),
    }
}

fn to_frames(buffer: &GenericAudioBufferRef<'_>) -> Result<Vec<Frame>, StreamError> {
    match buffer {
        GenericAudioBufferRef::U8(b) => frames_of(b),
        GenericAudioBufferRef::U16(b) => frames_of(b),
        GenericAudioBufferRef::U24(b) => frames_of(b),
        GenericAudioBufferRef::U32(b) => frames_of(b),
        GenericAudioBufferRef::S8(b) => frames_of(b),
        GenericAudioBufferRef::S16(b) => frames_of(b),
        GenericAudioBufferRef::S24(b) => frames_of(b),
        GenericAudioBufferRef::S32(b) => frames_of(b),
        GenericAudioBufferRef::F32(b) => frames_of(b),
        GenericAudioBufferRef::F64(b) => frames_of(b),
    }
}

/// The result of reading one packet.
enum Next {
    Frames(Vec<Frame>),
    End,
}

impl Open {
    fn next(&mut self) -> Result<Next, StreamError> {
        loop {
            match self.reader.next_packet() {
                Ok(Some(packet)) if packet.track_id == self.track_id => {
                    match self.decoder.decode(&packet) {
                        Ok(buffer) => {
                            let frames = to_frames(&buffer)?;
                            self.position += frames.len();
                            return Ok(Next::Frames(frames));
                        }
                        Err(e) => return Err(err("corrupt audio data", e)),
                    }
                }
                Ok(Some(_)) => {}
                Ok(None) => return Ok(Next::End),
                Err(SymphoniaError::IoError(e))
                    if e.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    return Ok(Next::End);
                }
                Err(e) => return Err(err("cannot read audio data", e)),
            }
        }
    }

    /// Positions the reader at or before `index`; returns the frame index
    /// the next packet starts at.
    fn seek(&mut self, index: usize) -> Result<usize, StreamError> {
        let seeked = self
            .reader
            .seek(
                SeekMode::Accurate,
                SeekTo::Timestamp {
                    ts: Timestamp::new(i64::try_from(index).unwrap_or(i64::MAX)),
                    track_id: self.track_id,
                },
            )
            .map_err(|e| err("cannot seek", e))?;
        self.decoder.reset();
        self.position = usize::try_from(seeked.actual_ts.get().max(0)).unwrap_or(0);
        Ok(self.position)
    }
}

/// Probes and validates a clip without decoding it fully.
pub(crate) fn probe(source: &StreamSource) -> Result<ProbeInfo, StreamError> {
    let (mut o, format) = open(source)?;
    let sample_rate = o.sample_rate;
    let num_frames = match o.header_frames {
        Some(n) => {
            let n = usize::try_from(n).unwrap_or(usize::MAX);
            // Decode a packet near the end: a truncated file fails here.
            let near_end = n.saturating_sub(sample_rate as usize / 2);
            if near_end > 0 {
                o.seek(near_end)?;
            }
            // Some codecs (Vorbis) need a packet of history after a seek
            // before they output frames.
            let mut found = false;
            for _ in 0..8 {
                match o.next()? {
                    Next::Frames(f) if !f.is_empty() => {
                        found = true;
                        break;
                    }
                    Next::Frames(_) => {}
                    Next::End => break,
                }
            }
            if !found {
                return Err(StreamError(format!(
                    "the file is truncated: its header promises {:.2} s of audio but the data ends earlier",
                    n as f64 / f64::from(sample_rate)
                )));
            }
            n
        }
        None => {
            // No length in the headers: add up packet durations (no decoding).
            let mut total: u64 = 0;
            loop {
                match o.reader.next_packet() {
                    Ok(Some(p)) if p.track_id == o.track_id => total += p.dur.get(),
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(SymphoniaError::IoError(e))
                        if e.kind() == std::io::ErrorKind::UnexpectedEof =>
                    {
                        break;
                    }
                    Err(e) => return Err(err("cannot read audio data", e)),
                }
            }
            usize::try_from(total).unwrap_or(usize::MAX)
        }
    };
    if num_frames == 0 {
        return Err(StreamError("the file contains no audio".into()));
    }
    Ok(ProbeInfo {
        sample_rate,
        num_frames,
        format,
    })
}

/// A lazily opened streaming decoder (see the module docs).
pub(crate) struct StreamDecoder {
    source: StreamSource,
    info: ProbeInfo,
    open: Option<Open>,
    /// Index of the next frame kira expects.
    next: usize,
    /// A seek kira requested that has not been performed yet.
    pending_seek: Option<usize>,
}

impl StreamDecoder {
    pub(crate) fn new(source: StreamSource, info: ProbeInfo) -> Self {
        Self {
            source,
            info,
            open: None,
            next: 0,
            pending_seek: None,
        }
    }

    /// Largest shortfall at the end of the data that is padded with
    /// silence instead of failing (a quarter second).
    fn tolerance(&self) -> usize {
        self.info.sample_rate as usize / 4
    }
}

impl kira::sound::streaming::Decoder for StreamDecoder {
    type Error = StreamError;

    fn sample_rate(&self) -> u32 {
        self.info.sample_rate
    }

    fn num_frames(&self) -> usize {
        self.info.num_frames
    }

    fn decode(&mut self) -> Result<Vec<Frame>, StreamError> {
        if self.open.is_none() {
            let (o, _) = open(&self.source)?;
            self.open = Some(o);
        }
        let tolerance = self.tolerance();
        let total = self.info.num_frames;
        let Some(o) = self.open.as_mut() else {
            return Err(StreamError("stream is not open".into()));
        };
        // Far targets (or ones behind us) seek; near ones decode forward.
        if let Some(target) = self.pending_seek.take()
            && (target < o.position || target > o.position + tolerance * 8)
            && (o.seek(target).is_err() || o.position > target)
        {
            // Unseekable or overshooting: start over and skip forward.
            let (fresh, _) = open(&self.source)?;
            *o = fresh;
        }
        loop {
            let start = o.position;
            match o.next()? {
                Next::Frames(mut frames) => {
                    let end = o.position;
                    if end <= self.next {
                        continue;
                    }
                    if start < self.next {
                        frames.drain(..self.next - start);
                    }
                    self.next = end;
                    return Ok(frames);
                }
                Next::End => {
                    let missing = total.saturating_sub(self.next);
                    if missing <= tolerance {
                        let n = missing.clamp(1, 4096);
                        self.next += n;
                        o.position = o.position.max(self.next);
                        return Ok(vec![Frame::ZERO; n]);
                    }
                    return Err(StreamError(format!(
                        "the audio data ends at {:.2} s but the file promised {:.2} s (truncated or modified while playing)",
                        self.next as f64 / f64::from(self.info.sample_rate),
                        self.info.duration()
                    )));
                }
            }
        }
    }

    fn seek(&mut self, index: usize) -> Result<usize, StreamError> {
        let index = index.min(self.info.num_frames);
        self.next = index;
        self.pending_seek = Some(index);
        Ok(index)
    }
}

/// An in-memory source (tests).
#[cfg(test)]
pub(crate) fn memory_source(bytes: Vec<u8>) -> StreamSource {
    StreamSource::Memory(std::sync::Arc::from(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kira::sound::streaming::Decoder as _;

    fn data(name: &str) -> std::path::PathBuf {
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data")
            .join(name)
    }

    #[test]
    fn probes_every_bundled_format() {
        for (file, format, secs) in [
            ("tone.ogg", AudioFormat::Ogg, 2.0),
            ("tone.mp3", AudioFormat::Mp3, 2.0),
            ("tone_noxing.mp3", AudioFormat::Mp3, 2.0),
            ("tone.flac", AudioFormat::Flac, 1.0),
        ] {
            let info =
                probe(&StreamSource::File(data(file))).unwrap_or_else(|e| panic!("{file}: {e}"));
            assert_eq!(info.format, format, "{file}");
            assert!(
                (info.duration() - secs).abs() < 0.1,
                "{file}: {}",
                info.duration()
            );
        }
        let wav = crate::tests::wav(1.5, 8000);
        let info = probe(&memory_source(wav)).unwrap();
        assert_eq!(info.format, AudioFormat::Wav);
        assert_eq!(info.num_frames, 12_000);
    }

    #[test]
    fn rejects_truncated_corrupt_and_missing() {
        let mut wav = crate::tests::wav(10.0, 8000);
        wav.truncate(44 + 8000); // half a second of the promised ten
        let e = probe(&memory_source(wav)).unwrap_err();
        assert!(e.0.contains("truncated"), "{e}");
        assert!(probe(&memory_source(b"not audio at all".to_vec())).is_err());
        assert!(probe(&memory_source(Vec::new())).is_err());
        assert!(probe(&StreamSource::File(data("missing.ogg"))).is_err());
        let ogg = std::fs::read(data("tone.ogg")).unwrap();
        assert!(probe(&memory_source(ogg[..ogg.len() / 3].to_vec())).is_err());
    }

    #[test]
    fn decoder_streams_seeks_and_reports_truncation() {
        let wav = crate::tests::wav(1.0, 8000);
        let src = memory_source(wav.clone());
        let info = probe(&src).unwrap();
        let mut d = StreamDecoder::new(src, info);
        assert_eq!(d.seek(4000).unwrap(), 4000, "seeks lazily");
        let mut got = 0;
        while got < 4000 {
            let f = d.decode().unwrap();
            assert!(!f.is_empty());
            got += f.len();
        }
        assert_eq!(got, 4000, "exactly the frames after the seek point");
        // Data that disappears after the probe (file rewritten mid-game).
        let mut short = wav;
        short.truncate(44 + 2000);
        let mut d = StreamDecoder::new(memory_source(short), info);
        let mut result = Ok(Vec::new());
        for _ in 0..100 {
            result = d.decode();
            if result.is_err() {
                break;
            }
        }
        assert!(result.unwrap_err().0.contains("ends at"));
    }
}
