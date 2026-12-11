//! One endless audio stream that plays the current track and switches to the
//! next one at the exact sample: gapless albums stay gapless.
//!
//! The audio thread pulls chunks with [`Shared::pull`]; the controller
//! thread loads tracks, seeks and changes volume through the same lock. Files
//! are read into memory before they are handed over, so the audio thread
//! never waits for the disk.

use std::io::Cursor;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rodio::Source;

use crate::resample::Converter;

/// Samples handed to the device per pull (all channels), about 46 ms of CD
/// stereo: also the longest a pause takes to be heard.
pub const CHUNK_SAMPLES: usize = 4096;
const IDLE_RATE: u32 = 44_100;
const IDLE_CHANNELS: u16 = 2;

pub type TrackDecoder = rodio::Decoder<Cursor<Vec<u8>>>;

#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error("could not read {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("{path} could not be decoded: {message}")]
    Decode { path: String, message: String },
}

/// A track ready to play.
pub struct Loaded {
    /// Who this is (the controller's queue position).
    pub token: u64,
    pub decoder: TrackDecoder,
    pub channels: u16,
    pub rate: u32,
}

impl std::fmt::Debug for Loaded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Loaded")
            .field("token", &self.token)
            .field("channels", &self.channels)
            .field("rate", &self.rate)
            .finish()
    }
}

/// Read a file into memory and open its decoder.
pub fn load(path: &Path, token: u64) -> Result<Loaded, LoadError> {
    let bytes = std::fs::read(path).map_err(|source| LoadError::Io {
        path: path.display().to_string(),
        source,
    })?;
    let len = bytes.len() as u64;
    let decoder = rodio::Decoder::builder()
        .with_data(Cursor::new(bytes))
        .with_byte_len(len)
        .with_hint("flac")
        .with_gapless(true)
        .with_seekable(true)
        .build()
        .map_err(|e| LoadError::Decode {
            path: path.display().to_string(),
            message: e.to_string(),
        })?;
    Ok(Loaded {
        token,
        channels: decoder.channels().get(),
        rate: decoder.sample_rate().get(),
        decoder,
    })
}

/// What happened inside the stream, for the controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamEvent {
    /// The track with this token began (at the sample).
    Started(u64),
    /// The last loaded track ended and nothing was queued after it.
    Finished(u64),
}

#[derive(Debug, Default)]
struct State {
    current: Option<Loaded>,
    next: Option<Loaded>,
    paused: bool,
    volume: f32,
    /// Frames of the current track already handed to the device.
    frames: u64,
    events: Vec<StreamEvent>,
}

/// The shared side of the stream.
#[derive(Debug, Clone)]
pub struct Shared(Arc<Mutex<State>>);

impl Default for Shared {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(State {
            volume: 1.0,
            ..State::default()
        })))
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        // A panic while holding the lock leaves plain data behind; keep going.
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Start playing `track` now (drops the current and queued ones).
    pub fn play_now(&self, track: Loaded) {
        let mut s = self.lock();
        s.events.push(StreamEvent::Started(track.token));
        s.current = Some(track);
        s.next = None;
        s.frames = 0;
    }

    /// Queue `track` to start the moment the current one ends.
    pub fn set_next(&self, track: Option<Loaded>) {
        self.lock().next = track;
    }

    pub fn has_next(&self) -> bool {
        self.lock().next.is_some()
    }

    pub fn stop(&self) {
        let mut s = self.lock();
        s.current = None;
        s.next = None;
        s.frames = 0;
    }

    pub fn set_paused(&self, paused: bool) {
        self.lock().paused = paused;
    }

    pub fn set_volume(&self, volume: f32) {
        self.lock().volume = volume.clamp(0.0, 1.0);
    }

    /// Position in the current track.
    pub fn position(&self) -> Duration {
        let s = self.lock();
        match &s.current {
            Some(c) if c.rate > 0 => Duration::from_millis(s.frames * 1000 / u64::from(c.rate)),
            _ => Duration::ZERO,
        }
    }

    pub fn seek(&self, pos: Duration) -> Result<(), String> {
        let mut s = self.lock();
        let Some(cur) = s.current.as_mut() else {
            return Ok(());
        };
        cur.decoder.try_seek(pos).map_err(|e| e.to_string())?;
        let rate = u64::from(cur.rate);
        s.frames = u64::try_from(pos.as_millis()).unwrap_or(u64::MAX) * rate / 1000;
        Ok(())
    }

    /// Events since the last call.
    pub fn take_events(&self) -> Vec<StreamEvent> {
        std::mem::take(&mut self.lock().events)
    }

    /// Fill `out` with up to `max` interleaved samples, all in one format,
    /// and return that format (channels, rate). When the current track runs
    /// out and the next has the same format, the next continues in the same
    /// chunk; otherwise the chunk ends there. Paused or idle: silence.
    pub fn pull(&self, out: &mut Vec<f32>, max: usize) -> (u16, u32) {
        let mut s = self.lock();
        // A switch to a track in another format can leave a chunk empty; then
        // the new track fills it straight away.
        for _ in 0..2 {
            if let Some(format) = fill(&mut s, out, max) {
                return format;
            }
        }
        out.clear();
        out.resize(max - max % usize::from(IDLE_CHANNELS), 0.0);
        (IDLE_CHANNELS, IDLE_RATE)
    }
}

/// One attempt at a chunk; `None` when nothing was produced but a new track
/// (in another format) is now current.
fn fill(s: &mut State, out: &mut Vec<f32>, max: usize) -> Option<(u16, u32)> {
    out.clear();
    let State {
        current,
        next,
        paused,
        volume,
        frames,
        events,
    } = s;
    let Some(first) = current.as_ref() else {
        out.resize(max - max % usize::from(IDLE_CHANNELS), 0.0);
        return Some((IDLE_CHANNELS, IDLE_RATE));
    };
    let channels = first.channels.max(1);
    let rate = first.rate;
    let max = max - max % usize::from(channels);
    if *paused {
        out.resize(max, 0.0);
        return Some((channels, rate));
    }
    let mut start = 0;
    let mut same_track = true;
    while let Some(cur) = current.as_mut() {
        while out.len() < max {
            match cur.decoder.next() {
                Some(sample) => out.push(sample * *volume),
                None => break,
            }
        }
        let pushed = ((out.len() - start) / usize::from(channels)) as u64;
        if same_track {
            *frames += pushed;
        } else {
            *frames = pushed;
        }
        if out.len() == max {
            break;
        }
        // The current track ended inside this chunk.
        let ended = cur.token;
        match next.take() {
            Some(n) if n.channels == channels && n.rate == rate => {
                // Gapless: the next track continues in the same chunk.
                events.push(StreamEvent::Started(n.token));
                *current = Some(n);
                start = out.len();
                same_track = false;
            }
            Some(n) => {
                events.push(StreamEvent::Started(n.token));
                *current = Some(n);
                *frames = 0;
                break;
            }
            None => {
                events.push(StreamEvent::Finished(ended));
                *current = None;
                *frames = 0;
                break;
            }
        }
    }
    if out.is_empty() {
        return if current.is_some() {
            None
        } else {
            out.resize(max, 0.0);
            Some((channels, rate))
        };
    }
    Some((channels, rate))
}

/// The rodio side: an endless [`Source`] reading chunks from [`Shared`].
/// With an output rate set, tracks at other rates are converted here, in
/// one continuous stream, so rodio never has to convert anything.
pub struct GaplessSource {
    shared: Shared,
    buf: Vec<f32>,
    pos: usize,
    channels: u16,
    rate: u32,
    output_rate: Option<u32>,
    converter: Option<Converter>,
    /// A chunk pulled but not used yet (it came after a format change).
    carry: Option<(Vec<f32>, u16, u32)>,
}

impl GaplessSource {
    pub fn new(shared: Shared) -> Self {
        Self {
            shared,
            buf: Vec::with_capacity(CHUNK_SAMPLES),
            pos: 0,
            channels: IDLE_CHANNELS,
            rate: IDLE_RATE,
            output_rate: None,
            converter: None,
            carry: None,
        }
    }

    /// Hand everything over at this rate (the sound card's).
    #[must_use]
    pub fn at_rate(mut self, rate: u32) -> Self {
        self.output_rate = Some(rate);
        self
    }

    fn refill(&mut self) {
        self.buf.clear();
        self.pos = 0;
        while self.buf.is_empty() {
            let (data, c, r) = match self.carry.take() {
                Some(carry) => carry,
                None => {
                    let mut data = Vec::with_capacity(CHUNK_SAMPLES);
                    let (c, r) = self.shared.pull(&mut data, CHUNK_SAMPLES);
                    (data, c, r)
                }
            };
            let wanted = self.output_rate.filter(|to| *to != r);
            // A converter for another format finishes first.
            if let Some(conv) = self.converter.as_mut()
                && (wanted.is_none() || conv.channels != c.max(1) || conv.from != r)
            {
                conv.flush(&mut self.buf);
                self.channels = conv.channels;
                self.rate = conv.to;
                self.converter = None;
                self.carry = Some((data, c, r));
                continue;
            }
            let Some(to) = wanted else {
                self.buf = data;
                self.channels = c;
                self.rate = r;
                continue;
            };
            if self.converter.is_none() {
                self.converter = Converter::new(c, r, to);
            }
            match self.converter.as_mut() {
                Some(conv) => {
                    conv.push(&data, &mut self.buf);
                    self.channels = conv.channels;
                    self.rate = to;
                }
                None => {
                    // Rates rubato cannot do: play as is, rodio converts.
                    self.buf = data;
                    self.channels = c;
                    self.rate = r;
                }
            }
        }
    }
}

impl Iterator for GaplessSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.pos >= self.buf.len() {
            self.refill();
        }
        let s = self.buf.get(self.pos).copied();
        self.pos += 1;
        // Never ends: silence when there is nothing to play.
        Some(s.unwrap_or(0.0))
    }
}

impl Source for GaplessSource {
    fn current_span_len(&self) -> Option<usize> {
        // Format may change at chunk boundaries; tell rodio where they are.
        let left = self.buf.len().saturating_sub(self.pos);
        Some(if left == 0 { CHUNK_SAMPLES } else { left })
    }

    fn channels(&self) -> rodio::ChannelCount {
        std::num::NonZero::new(self.channels.max(1)).unwrap_or(std::num::NonZero::<u16>::MIN)
    }

    fn sample_rate(&self) -> rodio::SampleRate {
        std::num::NonZero::new(self.rate.max(1)).unwrap_or(std::num::NonZero::<u32>::MIN)
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}
