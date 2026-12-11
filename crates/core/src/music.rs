//! The core's music side: the library index, the folder watcher, the player
//! and the lyrics of the playing song.

use std::collections::hash_map::Entry;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sloppy_core_api::{
    Action, AlbumSort, AlbumSummary, ArtistSort, ArtistSummary, Command, Event, NowPlaying,
    PlaybackState, RepeatMode, SongSort, SongSummary,
};
use sloppy_library::{AlbumRow, FolderWatch, Library, LibraryError, SongRow};
use sloppy_player::lrc::Lyrics;
use sloppy_player::{PlayState, Player, PlayerCommand, PlayerEvent, QueueItem, Repeat};
use tokio::sync::mpsc::UnboundedSender;

use crate::EventSink;

/// Messages to the core from its own helpers.
#[derive(Debug)]
pub(crate) enum Internal {
    Player(PlayerEvent),
    FolderChanged,
    LyricsLoaded {
        song_id: i64,
        lyrics: Option<Lyrics>,
    },
    /// The CD task measured a drive's offset; save it (`settled`: enough
    /// discs agree on this offset).
    OffsetMeasured {
        model: String,
        measurements: Vec<sloppy_settings::OffsetMeasurement>,
        settled: Option<i32>,
    },
    /// The send task checked and saved (or forgot) the server.
    ServerSaved(sloppy_settings::Server),
    /// The CD task filed an album while offline: its songs' lyrics are
    /// downloaded later, once online.
    LyricsLater(Vec<std::path::PathBuf>),
    /// The editor tried those songs again (`offline`: still no internet).
    LyricsLaterDone {
        paths: Vec<std::path::PathBuf>,
        offline: bool,
    },
}

/// A queue entry as the core knows it.
#[derive(Debug, Clone)]
struct QueueEntry {
    song: SongRow,
    thumb: Option<std::path::PathBuf>,
    /// The album's cover file (`None`: embedded in the songs only).
    cover_file: Option<std::path::PathBuf>,
}

pub(crate) struct Music {
    library: Option<Arc<Mutex<Library>>>,
    watch: Option<FolderWatch>,
    player: Option<Player>,
    itx: UnboundedSender<Internal>,
    queue: Vec<QueueEntry>,
    now: NowPlaying,
    lyrics: Option<Lyrics>,
    line: Option<usize>,
}

fn album_summary(a: AlbumRow) -> AlbumSummary {
    AlbumSummary {
        id: a.id,
        title: a.title,
        artist: a.artist,
        year: a.year,
        genre: a.genre,
        track_count: a.track_count,
        duration_ms: a.duration_ms,
        thumb: a.thumb,
    }
}

fn song_summary(s: &SongRow) -> SongSummary {
    SongSummary {
        id: s.id,
        album_id: s.album_id,
        title: s.title.clone(),
        artist: s.artist.clone(),
        album: s.album.clone(),
        disc_no: s.disc_no,
        track_no: s.track_no,
        duration_ms: s.duration_ms,
        has_lyrics: s.lyrics_file.is_some() || s.has_lyrics_tag,
        genre: s.genre.clone(),
        size_bytes: s.size,
        sample_rate: s.sample_rate,
        bits: s.bits,
    }
}

fn album_sort(s: AlbumSort) -> sloppy_library::AlbumSort {
    match s {
        AlbumSort::Artist => sloppy_library::AlbumSort::Artist,
        AlbumSort::Title => sloppy_library::AlbumSort::Title,
        AlbumSort::Year => sloppy_library::AlbumSort::Year,
        AlbumSort::RecentlyAdded => sloppy_library::AlbumSort::RecentlyAdded,
    }
}

fn artist_sort(s: ArtistSort) -> sloppy_library::ArtistSort {
    match s {
        ArtistSort::Name => sloppy_library::ArtistSort::Name,
        ArtistSort::MostAlbums => sloppy_library::ArtistSort::MostAlbums,
        ArtistSort::MostSongs => sloppy_library::ArtistSort::MostSongs,
    }
}

fn song_sort(s: SongSort) -> sloppy_library::SongSort {
    match s {
        SongSort::Artist => sloppy_library::SongSort::Artist,
        SongSort::Title => sloppy_library::SongSort::Title,
        SongSort::Album => sloppy_library::SongSort::Album,
        SongSort::Duration => sloppy_library::SongSort::Duration,
    }
}

fn state(s: PlayState) -> PlaybackState {
    match s {
        PlayState::Stopped => PlaybackState::Stopped,
        PlayState::Loading => PlaybackState::Loading,
        PlayState::Playing => PlaybackState::Playing,
        PlayState::Paused => PlaybackState::Paused,
        PlayState::Error => PlaybackState::Error,
    }
}

fn repeat_to_player(r: RepeatMode) -> Repeat {
    match r {
        RepeatMode::Off => Repeat::Off,
        RepeatMode::All => Repeat::All,
        RepeatMode::One => Repeat::One,
    }
}

fn repeat_from_player(r: Repeat) -> RepeatMode {
    match r {
        Repeat::Off => RepeatMode::Off,
        Repeat::All => RepeatMode::All,
        Repeat::One => RepeatMode::One,
    }
}

fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// The song's lyrics: the `.lrc`/`.txt` beside it, else the `LYRICS` tag.
pub(crate) fn load_lyrics(song: &SongRow) -> Option<Lyrics> {
    if let Some(file) = &song.lyrics_file
        && let Ok(text) = std::fs::read_to_string(file)
    {
        return Some(Lyrics::parse(&text));
    }
    if song.has_lyrics_tag {
        let info = sloppy_tags::read_file_info(&song.path).ok()?;
        let text = info
            .tags
            .iter()
            .find(|(k, _)| k == "LYRICS")
            .or_else(|| info.tags.iter().find(|(k, _)| k == "UNSYNCEDLYRICS"))
            .map(|(_, v)| v.clone())?;
        return Some(Lyrics::parse(&text));
    }
    None
}

impl Music {
    pub(crate) fn new(player: Option<Player>, itx: UnboundedSender<Internal>) -> Self {
        Self {
            library: None,
            watch: None,
            player,
            itx,
            queue: Vec::new(),
            now: NowPlaying::default(),
            lyrics: None,
            line: None,
        }
    }

    pub(crate) fn shutdown(&mut self) {
        self.watch = None;
        // Dropping the player stops the sound and joins its thread.
        self.player = None;
    }

    pub(crate) fn set_volume(&mut self, v: u8) {
        self.now.volume = v.min(100);
        if let Some(p) = &self.player {
            p.send(PlayerCommand::Volume(f32::from(self.now.volume) / 100.0));
        }
    }

    /// Forget the library (the music folder is changing).
    pub(crate) fn drop_library(&mut self) {
        self.watch = None;
        self.library = None;
    }

    pub(crate) async fn set_library(
        &mut self,
        lib: Library,
        root: &Path,
        sink: &Arc<dyn EventSink>,
    ) {
        self.library = Some(Arc::new(Mutex::new(lib)));
        let _ = self.rescan(sink).await;
        let itx = self.itx.clone();
        match sloppy_library::watch_folder(root, sloppy_library::watch::QUIET, move || {
            let _ = itx.send(Internal::FolderChanged);
        }) {
            Ok(w) => self.watch = Some(w),
            // Not fatal: "Check for new music" still works.
            Err(e) => tracing::warn!(error = %e, "music folder is not watched"),
        }
    }

    /// Run `f` on the library on a blocking thread. Failures are logged and
    /// shown as a problem; `None` then.
    pub(crate) async fn with_library<T: Send + 'static>(
        &self,
        sink: &Arc<dyn EventSink>,
        f: impl FnOnce(&mut Library) -> Result<T, LibraryError> + Send + 'static,
    ) -> Option<T> {
        let lib = self.library.clone()?;
        let result = tokio::task::spawn_blocking(move || {
            let mut guard = lib.lock().unwrap_or_else(|p| p.into_inner());
            f(&mut guard)
        })
        .await;
        match result {
            Ok(Ok(v)) => Some(v),
            Ok(Err(e)) => {
                tracing::error!(error = %e, "library");
                sink.send(Event::Problem {
                    message: "Your music list could not be read.".into(),
                    action: Action::CopyDiagnostics,
                });
                None
            }
            Err(e) => {
                tracing::error!(error = %e, "library task failed");
                None
            }
        }
    }

    /// Bring the index up to date. True when songs were added, changed or
    /// removed.
    pub(crate) async fn rescan(&mut self, sink: &Arc<dyn EventSink>) -> bool {
        let progress_sink = sink.clone();
        let counts = self
            .with_library(sink, move |lib| {
                let report = lib.scan(&|p| {
                    progress_sink.send(Event::LibraryScanning {
                        done: p.done,
                        total: p.total,
                    })
                })?;
                let albums = lib.albums(sloppy_library::AlbumSort::Artist, "")?.len();
                Ok((albums, lib.track_count()?, report.read + report.removed > 0))
            })
            .await;
        match counts {
            Some((albums, tracks, changed)) => {
                sink.send(Event::LibraryReady { albums, tracks });
                changed
            }
            None => false,
        }
    }

    fn no_player(&self, sink: &Arc<dyn EventSink>) -> Option<&Player> {
        if self.player.is_none() {
            sink.send(Event::Problem {
                message: "No sound device could be opened, so music cannot be played. Check that speakers or headphones are connected, then restart the app.".into(),
                action: Action::CopyDiagnostics,
            });
        }
        self.player.as_ref()
    }

    pub(crate) async fn handle(&mut self, command: Command, sink: &Arc<dyn EventSink>) {
        match command {
            Command::RescanLibrary => {
                let _ = self.rescan(sink).await;
            }
            Command::ListAlbums { sort, search } => {
                if let Some(rows) = self
                    .with_library(sink, move |l| l.albums(album_sort(sort), &search))
                    .await
                {
                    sink.send(Event::Albums(rows.into_iter().map(album_summary).collect()));
                }
            }
            Command::ListSongs { sort, search } => {
                if let Some(rows) = self
                    .with_library(sink, move |l| l.songs(song_sort(sort), &search))
                    .await
                {
                    sink.send(Event::Songs(rows.iter().map(song_summary).collect()));
                }
            }
            Command::ListArtists { sort, search } => {
                if let Some(rows) = self
                    .with_library(sink, move |l| l.artists(artist_sort(sort), &search))
                    .await
                {
                    sink.send(Event::Artists(
                        rows.into_iter()
                            .map(|a| ArtistSummary {
                                name: a.name,
                                album_count: a.album_count,
                                track_count: a.track_count,
                            })
                            .collect(),
                    ));
                }
            }
            Command::OpenArtist(name) => {
                let n = name.clone();
                if let Some(rows) = self.with_library(sink, move |l| l.albums_by(&n)).await {
                    sink.send(Event::ArtistAlbums {
                        artist: name,
                        albums: rows.into_iter().map(album_summary).collect(),
                    });
                }
            }
            Command::OpenAlbumOfSong { songs, album_id } => {
                let found = self
                    .with_library(sink, move |l| {
                        let id = l
                            .songs_by_id(&songs)?
                            .into_iter()
                            .next()
                            .map_or(album_id, |s| s.album_id);
                        l.album(id)
                    })
                    .await;
                if let Some(Some((album, songs))) = found {
                    sink.send(Event::AlbumOpened {
                        album: album_summary(album),
                        songs: songs.iter().map(song_summary).collect(),
                    });
                }
            }
            Command::OpenAlbum(id) => {
                if let Some(Some((album, songs))) =
                    self.with_library(sink, move |l| l.album(id)).await
                {
                    sink.send(Event::AlbumOpened {
                        album: album_summary(album),
                        songs: songs.iter().map(song_summary).collect(),
                    });
                }
            }
            Command::PlayAlbum {
                album_id,
                start,
                shuffle,
            } => {
                if self.no_player(sink).is_none() {
                    return;
                }
                let Some(Some((album, songs))) =
                    self.with_library(sink, move |l| l.album(album_id)).await
                else {
                    return;
                };
                let entries: Vec<QueueEntry> = songs
                    .into_iter()
                    .map(|song| QueueEntry {
                        song,
                        thumb: album.thumb.clone(),
                        cover_file: album.cover_file.clone(),
                    })
                    .collect();
                let start = if shuffle && !entries.is_empty() {
                    let nanos = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.subsec_nanos())
                        .unwrap_or(0);
                    nanos as usize % entries.len()
                } else {
                    start
                };
                if let Some(p) = &self.player {
                    p.send(PlayerCommand::Shuffle(shuffle));
                }
                self.play(entries, start);
            }
            Command::PlaySongs { song_ids, start } => {
                if self.no_player(sink).is_none() {
                    return;
                }
                let Some(entries) = self
                    .with_library(sink, move |l| {
                        let songs = l.songs_by_id(&song_ids)?;
                        type Covers = (Option<std::path::PathBuf>, Option<std::path::PathBuf>);
                        let mut covers: std::collections::HashMap<i64, Covers> =
                            std::collections::HashMap::new();
                        let mut out = Vec::with_capacity(songs.len());
                        for song in songs {
                            let (thumb, cover_file) = match covers.entry(song.album_id) {
                                Entry::Occupied(e) => e.get().clone(),
                                Entry::Vacant(e) => e
                                    .insert(
                                        l.album_row(song.album_id)?
                                            .map(|a| (a.thumb, a.cover_file))
                                            .unwrap_or_default(),
                                    )
                                    .clone(),
                            };
                            out.push(QueueEntry {
                                song,
                                thumb,
                                cover_file,
                            });
                        }
                        Ok(out)
                    })
                    .await
                else {
                    return;
                };
                self.play(entries, start);
            }
            Command::SeekToLyricLine(i) => {
                if let (Some(Lyrics::Synced(lines)), Some(p)) = (&self.lyrics, &self.player)
                    && let Some(line) = lines.get(i)
                {
                    p.send(PlayerCommand::Seek(line.at));
                }
            }
            other => {
                let cmd = match other {
                    Command::TogglePause => PlayerCommand::TogglePause,
                    Command::Pause => PlayerCommand::Pause,
                    Command::Resume => PlayerCommand::Resume,
                    Command::Stop => PlayerCommand::Stop,
                    Command::Next => PlayerCommand::Next,
                    Command::Previous => PlayerCommand::Previous,
                    Command::Seek(at) => PlayerCommand::Seek(Duration::from_millis(at)),
                    Command::SetShuffle(on) => PlayerCommand::Shuffle(on),
                    Command::SetRepeat(r) => PlayerCommand::Repeat(repeat_to_player(r)),
                    Command::JumpToQueue(i) => PlayerCommand::JumpTo(i),
                    _ => return,
                };
                if let Some(p) = self.no_player(sink) {
                    p.send(cmd);
                }
            }
        }
    }

    fn play(&mut self, entries: Vec<QueueEntry>, start: usize) {
        let queue = entries
            .iter()
            .map(|e| QueueItem {
                path: e.song.path.clone(),
                song_id: e.song.id,
                album_id: e.song.album_id,
                title: e.song.title.clone(),
                artist: e.song.artist.clone(),
                album: e.song.album.clone(),
                duration_ms: e.song.duration_ms,
            })
            .collect();
        self.queue = entries;
        if let Some(p) = &self.player {
            p.send(PlayerCommand::Play { queue, start });
        }
    }

    pub(crate) async fn internal(&mut self, msg: Internal, sink: &Arc<dyn EventSink>) {
        match msg {
            Internal::Player(PlayerEvent::Now {
                state: st,
                index,
                queue_len,
                shuffle,
                repeat,
                ..
            }) => {
                let entry = index.and_then(|i| self.queue.get(i)).cloned();
                let old_song = self.now.song.as_ref().map(|s| s.id);
                let old_thumb = self.now.thumb.clone();
                self.now = NowPlaying {
                    state: state(st),
                    song: entry.as_ref().map(|e| song_summary(&e.song)),
                    thumb: entry.as_ref().and_then(|e| e.thumb.clone()),
                    queue_index: index,
                    queue_len,
                    shuffle,
                    repeat: repeat_from_player(repeat),
                    volume: self.now.volume,
                };
                sink.send(Event::NowPlaying(self.now.clone()));
                // A new album: make (or find) its large cover.
                if let Some(e) = &entry
                    && let Some(thumb) = e.thumb.clone()
                    && self.now.thumb != old_thumb
                {
                    let cover_file = e.cover_file.clone();
                    let track = e.song.path.clone();
                    let sink = sink.clone();
                    tokio::task::spawn_blocking(move || {
                        if let Some(cover) = sloppy_library::covers::large_cover(
                            &thumb,
                            cover_file.as_deref(),
                            &track,
                        ) {
                            sink.send(Event::LargeCover { thumb, cover });
                        }
                    });
                }
                let new_song = entry.as_ref().map(|e| e.song.id);
                if new_song != old_song {
                    self.lyrics = None;
                    self.line = None;
                    sink.send(Event::Lyrics {
                        lines: Vec::new(),
                        synced: false,
                    });
                    if let Some(e) = entry {
                        let itx = self.itx.clone();
                        tokio::task::spawn_blocking(move || {
                            let lyrics = load_lyrics(&e.song);
                            let _ = itx.send(Internal::LyricsLoaded {
                                song_id: e.song.id,
                                lyrics,
                            });
                        });
                    }
                }
            }
            Internal::Player(PlayerEvent::Position { position, duration }) => {
                sink.send(Event::Position {
                    position_ms: ms(position),
                    duration_ms: ms(duration),
                });
                if let Some(l) = &self.lyrics {
                    let line = l.active_line(position);
                    if line != self.line {
                        self.line = line;
                        sink.send(Event::LyricLine(line));
                    }
                }
            }
            Internal::Player(PlayerEvent::Problem(message)) => {
                sink.send(Event::Problem {
                    message,
                    action: Action::CopyDiagnostics,
                });
            }
            Internal::LyricsLoaded { song_id, lyrics } => {
                if self.now.song.as_ref().map(|s| s.id) != Some(song_id) {
                    return; // the song changed meanwhile
                }
                if let Some(l) = &lyrics {
                    sink.send(Event::Lyrics {
                        lines: l.texts(),
                        synced: l.is_synced(),
                    });
                    self.line = None;
                    sink.send(Event::LyricLine(None));
                }
                self.lyrics = lyrics;
            }
            Internal::FolderChanged => {
                let _ = self.rescan(sink).await;
            }
            // Handled by the core.
            Internal::OffsetMeasured { .. }
            | Internal::ServerSaved(_)
            | Internal::LyricsLater(_)
            | Internal::LyricsLaterDone { .. } => {}
        }
    }
}
