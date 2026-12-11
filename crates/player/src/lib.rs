//! Playback: a queue, a state machine, gapless output and the lyric clock.
//!
//! [`Player::start`] runs a controller thread. Commands go in with
//! [`Player::send`]; [`PlayerEvent`]s come out through the callback, with a
//! position tick every [`TICK`] while playing.

pub mod lrc;
pub mod output;
mod resample;
pub mod stream;

use std::path::PathBuf;
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub use output::{AudioOutput, DeviceOutput, ManualOutput, OutputError};
use stream::{GaplessSource, Shared, StreamEvent};

/// Position updates while playing (the lyrics view moves on these).
pub const TICK: Duration = Duration::from_millis(50);
/// "Previous" within this time of a track's start goes to the previous
/// track; later it restarts the current one.
pub const RESTART_THRESHOLD: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueItem {
    pub path: PathBuf,
    /// Library song ID (for the UI), or 0.
    pub song_id: i64,
    pub album_id: i64,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlayState {
    #[default]
    Stopped,
    Loading,
    Playing,
    Paused,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PlayerCommand {
    /// Replace the queue and start at `start`.
    Play {
        queue: Vec<QueueItem>,
        start: usize,
    },
    TogglePause,
    Pause,
    Resume,
    Next,
    Previous,
    /// Jump to a queue position.
    JumpTo(usize),
    Seek(Duration),
    /// 0.0 to 1.0.
    Volume(f32),
    Shuffle(bool),
    Repeat(Repeat),
    Stop,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PlayerEvent {
    /// What is playing changed (track, state, queue or modes).
    Now {
        state: PlayState,
        /// Index into `queue`.
        index: Option<usize>,
        item: Option<QueueItem>,
        queue_len: usize,
        shuffle: bool,
        repeat: Repeat,
        volume: f32,
    },
    Position {
        position: Duration,
        duration: Duration,
    },
    /// Plain words for the user.
    Problem(String),
}

#[derive(Debug, thiserror::Error)]
pub enum PlayerError {
    #[error(transparent)]
    Output(#[from] OutputError),
}

enum Msg {
    Cmd(PlayerCommand),
    Quit,
}

pub struct Player {
    tx: mpsc::Sender<Msg>,
    join: Option<JoinHandle<()>>,
}

impl Player {
    /// Attach the stream to `output` and start the controller thread.
    pub fn start(
        mut output: impl AudioOutput,
        on_event: impl Fn(PlayerEvent) + Send + 'static,
    ) -> Result<Self, PlayerError> {
        let shared = Shared::default();
        output.attach(GaplessSource::new(shared.clone()))?;
        let (tx, rx) = mpsc::channel();
        let join = std::thread::Builder::new()
            .name("player".into())
            .spawn(move || {
                let _output = output; // keeps the device open
                Controller::new(shared, Box::new(on_event)).run(rx);
            })
            .map_err(|e| OutputError::NoDevice(e.to_string()))?;
        Ok(Self {
            tx,
            join: Some(join),
        })
    }

    pub fn send(&self, cmd: PlayerCommand) {
        let _ = self.tx.send(Msg::Cmd(cmd));
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Quit);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

struct Controller {
    shared: Shared,
    on_event: Box<dyn Fn(PlayerEvent) + Send>,
    queue: Vec<QueueItem>,
    /// Play order: indices into `queue` (shuffled or not).
    order: Vec<usize>,
    /// Position in `order`.
    at: Option<usize>,
    state: PlayState,
    shuffle: bool,
    repeat: Repeat,
    volume: f32,
    /// Bumped on every new queue, so stale stream events are ignored.
    generation: u64,
}

/// Token = generation in the high bits, order position in the low bits.
fn token(generation: u64, pos: usize) -> u64 {
    (generation << 32) | (pos as u64 & 0xffff_ffff)
}

fn shuffled(n: usize, first: usize) -> Vec<usize> {
    // Small xorshift; quality is irrelevant here.
    let mut x = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9e37_79b9)
        | 1;
    let mut rest: Vec<usize> = (0..n).filter(|&i| i != first).collect();
    for i in (1..rest.len()).rev() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let j = (x % (i as u64 + 1)) as usize;
        rest.swap(i, j);
    }
    let mut order = vec![first];
    order.extend(rest);
    order
}

impl Controller {
    fn new(shared: Shared, on_event: Box<dyn Fn(PlayerEvent) + Send>) -> Self {
        Self {
            shared,
            on_event,
            queue: Vec::new(),
            order: Vec::new(),
            at: None,
            state: PlayState::Stopped,
            shuffle: false,
            repeat: Repeat::Off,
            volume: 1.0,
            generation: 0,
        }
    }

    fn run(mut self, rx: mpsc::Receiver<Msg>) {
        let mut next_tick = Instant::now() + TICK;
        loop {
            let wait = next_tick.saturating_duration_since(Instant::now());
            match rx.recv_timeout(wait) {
                Ok(Msg::Cmd(c)) => self.handle(c),
                Ok(Msg::Quit) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            self.stream_events();
            if Instant::now() >= next_tick {
                next_tick = Instant::now() + TICK;
                if self.state == PlayState::Playing || self.state == PlayState::Paused {
                    self.emit_position();
                }
            }
        }
        self.shared.stop();
    }

    fn emit(&self, e: PlayerEvent) {
        (self.on_event)(e);
    }

    fn current(&self) -> Option<(usize, &QueueItem)> {
        let i = *self.order.get(self.at?)?;
        Some((i, self.queue.get(i)?))
    }

    fn emit_now(&self) {
        let cur = self.current();
        self.emit(PlayerEvent::Now {
            state: self.state,
            index: cur.map(|(i, _)| i),
            item: cur.map(|(_, it)| it.clone()),
            queue_len: self.queue.len(),
            shuffle: self.shuffle,
            repeat: self.repeat,
            volume: self.volume,
        });
    }

    fn emit_position(&self) {
        let duration = self
            .current()
            .map(|(_, it)| Duration::from_millis(it.duration_ms))
            .unwrap_or_default();
        self.emit(PlayerEvent::Position {
            position: self.shared.position(),
            duration,
        });
    }

    /// Order position after `pos`, following repeat (not Repeat::One, which
    /// the stream handles by queuing the same track).
    fn after(&self, pos: usize) -> Option<usize> {
        if self.repeat == Repeat::One {
            return Some(pos);
        }
        if pos + 1 < self.order.len() {
            Some(pos + 1)
        } else if self.repeat == Repeat::All && !self.order.is_empty() {
            Some(0)
        } else {
            None
        }
    }

    /// Load order position `pos` and start it now.
    fn start_at(&mut self, pos: usize) {
        let Some(&i) = self.order.get(pos) else {
            self.stop();
            return;
        };
        let Some(item) = self.queue.get(i).cloned() else {
            return;
        };
        self.at = Some(pos);
        self.state = PlayState::Loading;
        self.emit_now();
        match stream::load(&item.path, token(self.generation, pos)) {
            Ok(track) => {
                self.shared.play_now(track);
                self.shared.set_paused(false);
                self.state = PlayState::Playing;
                self.preload();
                self.emit_now();
            }
            Err(e) => {
                tracing::warn!(error = %e, "could not play");
                self.emit(PlayerEvent::Problem(format!(
                    "\"{}\" could not be played. The file may be damaged or missing.",
                    item.title
                )));
                // Skip to the next playable track.
                match self.after(pos).filter(|&n| n != pos) {
                    Some(n) if n > pos => self.start_at(n),
                    _ => {
                        self.state = PlayState::Error;
                        self.shared.stop();
                        self.emit_now();
                    }
                }
            }
        }
    }

    /// Open the track after the current one so it starts without a gap.
    fn preload(&mut self) {
        let Some(pos) = self.at else { return };
        let Some(next) = self.after(pos) else {
            self.shared.set_next(None);
            return;
        };
        let Some(item) = self.order.get(next).and_then(|&i| self.queue.get(i)) else {
            return;
        };
        match stream::load(&item.path, token(self.generation, next)) {
            Ok(t) => self.shared.set_next(Some(t)),
            Err(e) => {
                tracing::warn!(error = %e, "could not preload the next track");
                self.shared.set_next(None);
            }
        }
    }

    fn stream_events(&mut self) {
        for e in self.shared.take_events() {
            match e {
                StreamEvent::Started(t) => {
                    if t >> 32 != self.generation {
                        continue;
                    }
                    let pos = (t & 0xffff_ffff) as usize;
                    if self.at != Some(pos) || self.repeat == Repeat::One {
                        self.at = Some(pos);
                        self.preload();
                        self.emit_now();
                    }
                }
                StreamEvent::Finished(t) => {
                    if t >> 32 != self.generation {
                        continue;
                    }
                    // Nothing was queued: either the end, or the next track
                    // could not be opened in advance (start_at reports it
                    // and skips on).
                    let pos = (t & 0xffff_ffff) as usize;
                    match self.after(pos) {
                        Some(n) => self.start_at(n),
                        None => {
                            self.state = PlayState::Stopped;
                            self.at = None;
                            self.emit_now();
                        }
                    }
                }
            }
        }
    }

    fn stop(&mut self) {
        self.shared.stop();
        self.state = PlayState::Stopped;
        self.at = None;
        self.emit_now();
    }

    fn handle(&mut self, cmd: PlayerCommand) {
        match cmd {
            PlayerCommand::Play { queue, start } => {
                if queue.is_empty() {
                    return self.stop();
                }
                self.generation += 1;
                let start = start.min(queue.len() - 1);
                self.queue = queue;
                self.order = if self.shuffle {
                    shuffled(self.queue.len(), start)
                } else {
                    (0..self.queue.len()).collect()
                };
                let pos = self.order.iter().position(|&i| i == start).unwrap_or(0);
                self.start_at(pos);
            }
            PlayerCommand::TogglePause => match self.state {
                PlayState::Playing => self.handle(PlayerCommand::Pause),
                PlayState::Paused => self.handle(PlayerCommand::Resume),
                PlayState::Stopped if !self.queue.is_empty() => self.start_at(0),
                _ => {}
            },
            PlayerCommand::Pause => {
                if self.state == PlayState::Playing {
                    self.shared.set_paused(true);
                    self.state = PlayState::Paused;
                    self.emit_now();
                }
            }
            PlayerCommand::Resume => match self.state {
                PlayState::Paused => {
                    self.shared.set_paused(false);
                    self.state = PlayState::Playing;
                    self.emit_now();
                }
                // After the end (or Stop), Play starts the queue again.
                PlayState::Stopped | PlayState::Error if !self.queue.is_empty() => self.start_at(0),
                _ => {}
            },
            PlayerCommand::Next => {
                if let Some(pos) = self.at {
                    let next = if pos + 1 < self.order.len() {
                        Some(pos + 1)
                    } else if self.repeat != Repeat::Off {
                        Some(0)
                    } else {
                        None
                    };
                    match next {
                        Some(n) => self.start_at(n),
                        None => self.stop(),
                    }
                }
            }
            PlayerCommand::Previous => {
                if let Some(pos) = self.at {
                    if self.shared.position() > RESTART_THRESHOLD || pos == 0 {
                        let _ = self.shared.seek(Duration::ZERO);
                        self.emit_position();
                    } else {
                        self.start_at(pos - 1);
                    }
                }
            }
            PlayerCommand::JumpTo(i) => {
                if let Some(pos) = self.order.iter().position(|&o| o == i) {
                    self.start_at(pos);
                }
            }
            PlayerCommand::Seek(to) => {
                if let Err(e) = self.shared.seek(to) {
                    tracing::warn!(error = %e, "seek failed");
                }
                self.emit_position();
            }
            PlayerCommand::Volume(v) => {
                self.volume = v.clamp(0.0, 1.0);
                self.shared.set_volume(self.volume);
                self.emit_now();
            }
            PlayerCommand::Shuffle(on) => {
                self.shuffle = on;
                if let Some((cur, _)) = self.current() {
                    self.order = if on {
                        shuffled(self.queue.len(), cur)
                    } else {
                        (0..self.queue.len()).collect()
                    };
                    self.at = self.order.iter().position(|&i| i == cur);
                    self.generation += 1;
                    // Re-token the playing track's successor under the new order.
                    self.preload();
                }
                self.emit_now();
            }
            PlayerCommand::Repeat(r) => {
                self.repeat = r;
                self.preload();
                self.emit_now();
            }
            PlayerCommand::Stop => self.stop(),
        }
    }
}
