//! The core owns all app state and long-running work. It runs on a tokio
//! runtime, takes [`Command`]s from the UI and reports back with [`Event`]s.

pub mod accuraterip;
pub mod cd;
mod drive_list;
mod edit;
mod music;
pub mod options;
pub mod picard_diff;
pub mod pipeline;
pub mod second_opinion;
pub mod send;
mod update;

use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use cd::{CdDeps, STUCK_AFTER};
use music::{Internal, Music};
pub use send::SendDeps;
use sloppy_core_api::{Action, Command, Event, Setting};
use sloppy_library::Library;
use sloppy_player::Player;
pub use sloppy_player::{AudioOutput, DeviceOutput, ManualOutput};
use sloppy_settings::Settings;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// Where the core sends its events. The app wires this to the Slint event loop;
/// tests collect events into a channel.
pub trait EventSink: Send + Sync + 'static {
    fn send(&self, event: Event);
}

impl<F: Fn(Event) + Send + Sync + 'static> EventSink for F {
    fn send(&self, event: Event) {
        self(event)
    }
}

/// The UI's handle to the core. Cheap to clone.
#[derive(Clone)]
pub struct CoreHandle {
    tx: mpsc::UnboundedSender<Command>,
}

impl CoreHandle {
    /// Send a command. Returns `false` if the core has stopped.
    pub fn send(&self, command: Command) -> bool {
        self.tx.send(command).is_ok()
    }
}

/// Files the core owns.
#[derive(Debug, Clone)]
pub struct CorePaths {
    pub settings_file: PathBuf,
    /// The library index (`AppDirs::library_db`).
    pub library_db: PathBuf,
    /// Cover thumbnails (`AppDirs::thumbs_dir`).
    pub thumbs: PathBuf,
}

/// Start the core on the given runtime. Sound goes to `output` (the sound
/// device in the app, a stand-in in tests); CDs are read with `cd.ripper`
/// from the drives `cd.sensor` finds.
#[allow(clippy::too_many_arguments)] // one per external edge
pub fn spawn<R, T, S, U, K>(
    runtime: &tokio::runtime::Handle,
    settings: Settings,
    paths: CorePaths,
    output: impl AudioOutput,
    cd: CdDeps<R, T, S>,
    send: SendDeps<U, K>,
    sink: impl EventSink,
) -> (CoreHandle, JoinHandle<()>)
where
    R: sloppy_rip::Ripper + 'static,
    T: sloppy_net::Transport,
    S: sloppy_rip::DiscSensor,
    U: sloppy_sync::Uploader,
    K: sloppy_sync::Secrets,
{
    let (tx, rx) = mpsc::unbounded_channel();
    let (itx, irx) = mpsc::unbounded_channel();
    let sink: Arc<dyn EventSink> = Arc::new(sink);
    let player_tx = itx.clone();
    let player = match Player::start(output, move |e| {
        let _ = player_tx.send(Internal::Player(e));
    }) {
        Ok(p) => Some(p),
        Err(e) => {
            tracing::warn!(error = %e, "no sound output");
            None
        }
    };
    if settings.general.check_for_updates {
        runtime.spawn(update::check(cd.client.clone(), Arc::clone(&sink)));
    }
    let editor = edit::spawn(
        runtime,
        cd.client.clone(),
        settings.clone(),
        paths.thumbs.join("choices"),
        Arc::clone(&sink),
        itx.clone(),
    );
    // Its own folder: the library deletes pictures in `thumbs` that no
    // album uses, and a CD being ripped is not an album yet. Its pictures
    // only serve the discs shown in one run: clear them at start.
    let cd_thumbs = paths.thumbs.join("cd");
    cd::clear_thumbnails(&cd_thumbs);
    let (cd_tx, _cd_join) = cd::spawn(
        runtime,
        cd,
        settings.clone(),
        cd_thumbs,
        paths.library_db.clone(),
        Arc::clone(&sink),
        itx.clone(),
    );
    let (send, send_changed) = send::spawn(
        runtime,
        send,
        &settings,
        paths.library_db.with_file_name("last-send.json"),
        Arc::clone(&sink),
        itx.clone(),
    );
    let lyrics_later_file = paths.library_db.with_file_name("lyrics-later.json");
    let lyrics_later = load_lyrics_later(&lyrics_later_file);
    let core = Core {
        settings,
        paths,
        lyrics_later,
        lyrics_later_file,
        lyrics_later_running: false,
        sink,
        music: Music::new(player, itx),
        cd: cd_tx,
        send,
        send_changed,
        editor,
    };
    let join = runtime.spawn(core.run(rx, irx));
    (CoreHandle { tx }, join)
}

struct Core {
    settings: Settings,
    paths: CorePaths,
    sink: Arc<dyn EventSink>,
    music: Music,
    /// The CD task (stops when this is dropped).
    cd: mpsc::UnboundedSender<Command>,
    /// The send task (stops when this is dropped).
    send: mpsc::UnboundedSender<Command>,
    /// Tells the send task the music folder changed.
    send_changed: mpsc::UnboundedSender<()>,
    /// Album-view fixes (lyrics, names, release).
    editor: mpsc::UnboundedSender<edit::EditJob>,
    /// Songs filed while offline, whose lyrics are downloaded once online
    /// (kept in `lyrics_later_file` between runs).
    lyrics_later: Vec<PathBuf>,
    lyrics_later_file: PathBuf,
    /// A try is with the editor now.
    lyrics_later_running: bool,
}

/// How often lyrics for albums ripped offline are tried again.
const LYRICS_LATER_EVERY: std::time::Duration = std::time::Duration::from_secs(120);

fn load_lyrics_later(file: &Path) -> Vec<PathBuf> {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

impl Core {
    async fn run(
        mut self,
        mut rx: mpsc::UnboundedReceiver<Command>,
        mut irx: mpsc::UnboundedReceiver<Internal>,
    ) {
        tracing::info!("core started");
        self.music.set_volume(self.settings.playback.volume);
        self.send_settings();
        self.open_library().await;
        let mut later = tokio::time::interval(LYRICS_LATER_EVERY);
        later.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = later.tick() => self.try_lyrics_later().await,
                command = rx.recv() => {
                    let Some(command) = command else { break };
                    tracing::debug!(?command, "command");
                    if command == Command::Shutdown {
                        break;
                    }
                    self.handle(command).await;
                }
                Some(internal) = irx.recv() => self.internal(internal).await,
            }
        }
        // Stop the sound before the runtime goes away.
        self.music.shutdown();
        tracing::info!("core stopped");
    }

    async fn handle(&mut self, command: Command) {
        match command {
            Command::SetTheme(mode) => {
                self.settings.appearance.theme = mode;
                self.sink.send(Event::ThemeChanged(mode));
                self.save_settings().await;
            }
            Command::SetVolume(v) => {
                let v = v.min(100);
                self.music.set_volume(v);
                if self.settings.playback.volume != v {
                    self.settings.playback.volume = v;
                    self.save_settings().await;
                }
            }
            Command::Shutdown => {}
            c @ (Command::RefreshCd
            | Command::ReadCd { .. }
            | Command::SelectCdTrack { .. }
            | Command::RipCd
            | Command::StopRip
            | Command::ChooseRelease(_)
            | Command::UseOwnNames { .. }
            | Command::Answer(_)
            | Command::DismissCdResult
            | Command::EjectCd
            | Command::CloseTray
            | Command::FindCdCovers
            | Command::SearchCdCovers(_)
            | Command::UseCdCover { .. }
            | Command::RetryWaiting
            | Command::OpenWaiting(_)
            | Command::RemoveWaiting(_)
            | Command::SkipCdJoin) => {
                let _ = self.cd.send(c);
            }
            c @ (Command::RefreshSend
            | Command::SaveServer { .. }
            | Command::ForgetServer
            | Command::PreviewSend
            | Command::StartSend
            | Command::SendAnyway
            | Command::EmptyTrash
            | Command::StopSend
            | Command::PreviewFetch
            | Command::StartFetch
            | Command::DismissFetch) => {
                let _ = self.send.send(c);
            }
            Command::SetSetting(change) => {
                match options::apply(&mut self.settings, &change) {
                    Ok(()) => {
                        let _ = self.cd.send(Command::SetSetting(change.clone()));
                        let _ = self.send.send(Command::SetSetting(change.clone()));
                        let _ = self.editor.send(edit::EditJob {
                            command: Command::SetSetting(change.clone()),
                            songs: Vec::new(),
                            album: None,
                            later: false,
                        });
                        self.save_settings().await;
                        if matches!(change, Setting::MusicFolder(_)) {
                            self.change_music_folder().await;
                        }
                    }
                    Err(message) => self.sink.send(Event::Notice(message)),
                }
                // Also after a refusal, so the screen shows what is in use.
                self.send_settings();
            }
            c @ (Command::FindLyrics(_)
            | Command::SearchLyrics { .. }
            | Command::UseLyrics { .. }
            | Command::EditSong { .. }) => {
                let id = match &c {
                    Command::FindLyrics(id) | Command::SearchLyrics { song_id: id, .. } => *id,
                    Command::UseLyrics { song_id, .. } | Command::EditSong { song_id, .. } => {
                        *song_id
                    }
                    _ => return,
                };
                let songs = self
                    .music
                    .with_library(&self.sink, move |l| l.songs_by_id(&[id]))
                    .await
                    .unwrap_or_default();
                let _ = self.editor.send(edit::EditJob {
                    command: c,
                    songs,
                    album: None,
                    later: false,
                });
            }
            c @ (Command::EditAlbum { .. }
            | Command::AlbumReleases(_)
            | Command::UseAlbumRelease { .. }
            | Command::JoinCdSet { .. }
            | Command::FindCovers(_)
            | Command::SearchCovers { .. }
            | Command::UseCover { .. }) => {
                if matches!(c, Command::JoinCdSet { .. }) {
                    // The CD screen's offer goes away.
                    let _ = self.cd.send(c.clone());
                }
                let id = match &c {
                    Command::EditAlbum { album_id, .. }
                    | Command::AlbumReleases(album_id)
                    | Command::UseAlbumRelease { album_id, .. }
                    | Command::JoinCdSet { album_id, .. }
                    | Command::FindCovers(album_id)
                    | Command::SearchCovers { album_id, .. }
                    | Command::UseCover { album_id, .. } => *album_id,
                    _ => return,
                };
                let found = self
                    .music
                    .with_library(&self.sink, move |l| l.album(id))
                    .await
                    .flatten();
                let (album, songs) = match found {
                    Some((a, s)) => (Some(a), s),
                    None => (None, Vec::new()),
                };
                let _ = self.editor.send(edit::EditJob {
                    command: c,
                    songs,
                    album,
                    later: false,
                });
            }
            Command::DownloadLyrics(ids) => {
                let songs = self
                    .music
                    .with_library(&self.sink, move |l| l.songs_by_id(&ids))
                    .await
                    .unwrap_or_default();
                let _ = self.editor.send(edit::EditJob {
                    command: Command::DownloadLyrics(songs.iter().map(|s| s.id).collect()),
                    songs,
                    album: None,
                    later: false,
                });
            }
            Command::RebuildLibrary => {
                self.sink
                    .send(Event::Notice("Reading your music folder again...".into()));
                self.change_music_folder().await;
            }
            Command::RescanLibrary => {
                if self.music.rescan(&self.sink).await {
                    let _ = self.send_changed.send(());
                }
                self.try_lyrics_later().await;
            }
            other => self.music.handle(other, &self.sink).await,
        }
    }

    async fn internal(&mut self, msg: Internal) {
        match msg {
            Internal::FolderChanged => {
                // A rip filed (or any change): the send screen compares again.
                if self.music.rescan(&self.sink).await {
                    let _ = self.send_changed.send(());
                }
                // New songs are now in the index (and after a lyrics file
                // was saved, the next album's turn).
                self.try_lyrics_later().await;
            }
            Internal::OffsetMeasured {
                model,
                measurements,
                settled,
            } => {
                if let Some(o) = settled {
                    tracing::info!(%model, offset = o, "drive offset settled");
                    self.settings.ripping.drive_offsets.insert(model.clone(), o);
                }
                self.settings
                    .ripping
                    .offset_measurements
                    .insert(model, measurements);
                self.save_settings().await;
            }
            Internal::ServerSaved(server) => {
                self.settings.server = server;
                self.save_settings().await;
            }
            Internal::LyricsLater(paths) => {
                for p in paths {
                    if !self.lyrics_later.contains(&p) {
                        self.lyrics_later.push(p);
                    }
                }
                self.save_lyrics_later().await;
            }
            Internal::LyricsLaterDone { paths, offline } => {
                self.lyrics_later_running = false;
                if !offline {
                    self.lyrics_later.retain(|p| !paths.contains(p));
                    self.save_lyrics_later().await;
                }
            }
            other => self.music.internal(other, &self.sink).await,
        }
    }

    /// Albums filed while offline: download their lyrics, one album at a
    /// time (the editor reports back; nothing is lost if still offline).
    async fn try_lyrics_later(&mut self) {
        if self.lyrics_later.is_empty() || self.lyrics_later_running {
            return;
        }
        let paths = self.lyrics_later.clone();
        let songs = self
            .music
            .with_library(&self.sink, move |l| l.songs_by_path(&paths))
            .await
            .unwrap_or_default();
        // Songs gone from the music folder (moved, deleted) are dropped.
        let before = self.lyrics_later.len();
        self.lyrics_later.retain(|p| p.exists());
        if self.lyrics_later.len() != before {
            self.save_lyrics_later().await;
        }
        // One album per try.
        let Some(album_id) = songs.first().map(|s| s.album_id) else {
            return;
        };
        let songs: Vec<_> = songs
            .into_iter()
            .filter(|s| s.album_id == album_id)
            .collect();
        self.lyrics_later_running = true;
        let _ = self.editor.send(edit::EditJob {
            command: Command::DownloadLyrics(songs.iter().map(|s| s.id).collect()),
            songs,
            album: None,
            later: true,
        });
    }

    async fn save_lyrics_later(&self) {
        let file = self.lyrics_later_file.clone();
        let list = self.lyrics_later.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if list.is_empty() {
                let _ = std::fs::remove_file(&file);
                return;
            }
            let Ok(text) = serde_json::to_string_pretty(&list) else {
                return;
            };
            let tmp = file.with_extension("json.tmp");
            if let Err(e) = std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, &file)) {
                tracing::warn!(error = %e, "saving the lyrics-later list");
            }
        })
        .await;
    }

    /// Open the index for the music folder, bring it up to date and watch the
    /// folder. Problems are reported; playback of what is indexed still works.
    async fn open_library(&mut self) {
        let Some(root) = self.settings.general.music_folder() else {
            self.sink.send(Event::Problem {
                message: "No music folder is set, so your music cannot be shown.".into(),
                action: Action::OpenSettings,
            });
            return;
        };
        if !root.is_dir() {
            self.sink.send(Event::Problem {
                message: format!(
                    "The music folder {} cannot be found. Choose your music folder in Settings.",
                    root.display()
                ),
                action: Action::OpenSettings,
            });
            return;
        }
        let paths = self.paths.clone();
        let r = root.clone();
        let opened = tokio::task::spawn_blocking(move || {
            Library::open(&paths.library_db, &r, &paths.thumbs)
        })
        .await;
        match opened {
            Ok(Ok(lib)) => self.music.set_library(lib, &root, &self.sink).await,
            Ok(Err(e)) => {
                tracing::error!(error = %e, "library could not be opened");
                self.sink.send(Event::Problem {
                    message: "Your music list could not be opened.".into(),
                    action: Action::CopyDiagnostics,
                });
            }
            Err(e) => tracing::error!(error = %e, "library task failed"),
        }
    }

    fn send_settings(&self) {
        self.sink
            .send(Event::Settings(Box::new(options::view(&self.settings))));
    }

    /// A new music folder: a fresh index (it holds paths inside the old
    /// folder), then scan and watch the new one. No music is touched.
    async fn change_music_folder(&mut self) {
        self.sink.send(Event::LibraryCleared);
        self.music.drop_library();
        let db = self.paths.library_db.clone();
        let _ = tokio::task::spawn_blocking(move || {
            for ext in ["", "-wal", "-shm"] {
                let mut p = db.clone().into_os_string();
                p.push(ext);
                let p = PathBuf::from(p);
                if p.is_file()
                    && let Err(e) = std::fs::remove_file(&p)
                {
                    tracing::warn!(error = %e, file = %p.display(), "old index not removed");
                }
            }
        })
        .await;
        self.open_library().await;
    }

    async fn save_settings(&self) {
        let settings = self.settings.clone();
        let path = self.paths.settings_file.clone();
        let result = tokio::task::spawn_blocking(move || settings.save(&path)).await;
        let failed = match result {
            Ok(Ok(())) => return,
            Ok(Err(e)) => e.to_string(),
            Err(e) => e.to_string(),
        };
        tracing::error!("saving settings failed: {failed}");
        self.sink.send(Event::Problem {
            message: "Your settings could not be saved. They will reset next time the app starts."
                .into(),
            action: Action::CopyDiagnostics,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sloppy_core_api::ThemeMode;

    /// Paths in `dir`, with a music folder that does not exist (the library
    /// part reports a problem and the rest works).
    fn test_paths(dir: &std::path::Path, settings_file: PathBuf) -> CorePaths {
        CorePaths {
            settings_file,
            library_db: dir.join("data/library.db"),
            thumbs: dir.join("data/thumbs"),
        }
    }

    /// No drives, no cyanrip, no network: the CD task stays idle.
    struct NoDrives;
    impl sloppy_rip::DiscSensor for NoDrives {
        fn drives(&self) -> Vec<sloppy_rip::Drive> {
            Vec::new()
        }
        fn media_key(&self, _: &str) -> Option<u64> {
            None
        }
        fn eject(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
    }

    struct NoNet;
    impl sloppy_net::Transport for NoNet {
        async fn get(
            &self,
            _: sloppy_net::Request,
        ) -> Result<sloppy_net::Response, sloppy_net::TransportError> {
            Err(sloppy_net::TransportError::Connect("test".into()))
        }
    }

    fn no_send() -> SendDeps<sloppy_sync::Rclone, sloppy_sync::MemorySecrets> {
        SendDeps {
            uploader: sloppy_sync::Rclone::new("/nonexistent/rclone"),
            secrets: sloppy_sync::MemorySecrets::default(),
        }
    }

    fn no_cd() -> CdDeps<sloppy_rip::cyanrip::Cyanrip, NoNet, NoDrives> {
        CdDeps {
            ripper: sloppy_rip::cyanrip::Cyanrip::new("/nonexistent/cyanrip"),
            client: sloppy_net::Client::new(NoNet),
            sensor: NoDrives,
            stuck_after: STUCK_AFTER,
        }
    }

    /// The next event that is neither about playback nor the CD screen.
    async fn next_not_playback(rx: &mut mpsc::UnboundedReceiver<Event>) -> Option<Event> {
        loop {
            match rx.recv().await? {
                Event::NowPlaying(_)
                | Event::Lyrics { .. }
                | Event::Cd(_)
                | Event::Send(_)
                | Event::Settings { .. } => continue,
                e => return Some(e),
            }
        }
    }

    fn no_music() -> Settings {
        let mut s = Settings::default();
        s.general.music_folder = Some(PathBuf::from("/nonexistent/music"));
        s
    }

    #[tokio::test]
    async fn set_theme_emits_event_and_saves() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let (etx, mut erx) = mpsc::unbounded_channel();
        let (core, join) = spawn(
            &tokio::runtime::Handle::current(),
            no_music(),
            test_paths(dir.path(), path.clone()),
            ManualOutput::default(),
            no_cd(),
            no_send(),
            move |e| {
                let _ = etx.send(e);
            },
        );
        assert!(matches!(
            next_not_playback(&mut erx).await,
            Some(Event::Problem {
                action: Action::OpenSettings,
                ..
            })
        ));
        assert!(core.send(Command::SetTheme(ThemeMode::Dark)));
        assert_eq!(
            next_not_playback(&mut erx).await,
            Some(Event::ThemeChanged(ThemeMode::Dark))
        );
        core.send(Command::Shutdown);
        join.await.unwrap();
        let saved = Settings::load(&path).unwrap();
        assert_eq!(saved.appearance.theme, ThemeMode::Dark);
    }

    #[tokio::test]
    async fn unsaveable_settings_report_a_problem() {
        let dir = tempfile::tempdir().unwrap();
        // A file where the config folder should be makes saving fail.
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, "").unwrap();
        let (etx, mut erx) = mpsc::unbounded_channel();
        let (core, _join) = spawn(
            &tokio::runtime::Handle::current(),
            no_music(),
            test_paths(dir.path(), blocker.join("settings.toml")),
            ManualOutput::default(),
            no_cd(),
            no_send(),
            move |e| {
                let _ = etx.send(e);
            },
        );
        assert!(matches!(
            next_not_playback(&mut erx).await,
            Some(Event::Problem {
                action: Action::OpenSettings,
                ..
            })
        ));
        core.send(Command::SetTheme(ThemeMode::Light));
        assert_eq!(
            next_not_playback(&mut erx).await,
            Some(Event::ThemeChanged(ThemeMode::Light))
        );
        assert!(matches!(
            next_not_playback(&mut erx).await,
            Some(Event::Problem { .. })
        ));
    }
}
