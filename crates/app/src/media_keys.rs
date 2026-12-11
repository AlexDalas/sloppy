//! Media keys and the desktop's media controls: MPRIS on Linux (the panel's
//! player widget, `playerctl`, keyboard media keys), the Windows media
//! overlay (SMTC) on Windows. Built on `souvlaki`.
//!
//! Buttons pressed there become [`Command`]s for the core; what the core
//! reports as playing is shown there. The OS side is the [`OsControls`]
//! trait, so the mapping is tested without a desktop.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use sloppy_core_api::{Command, Event, NowPlaying, PlaybackState};
use souvlaki::{MediaControlEvent, MediaPosition, SeekDirection};

/// How far "seek forward/back" without an amount jumps.
pub const SEEK_STEP: Duration = Duration::from_secs(10);

/// What the desktop asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Core(Command),
    /// Bring the window to the front.
    Raise,
    Quit,
}

/// Turn a desktop media event into a request. `position_ms` is the current
/// position, for relative seeks.
pub fn request_for(event: &MediaControlEvent, position_ms: u64) -> Option<Request> {
    let seek_by = |dir: SeekDirection, by: Duration| {
        let by = u64::try_from(by.as_millis()).unwrap_or(u64::MAX);
        let to = match dir {
            SeekDirection::Forward => position_ms.saturating_add(by),
            SeekDirection::Backward => position_ms.saturating_sub(by),
        };
        Some(Request::Core(Command::Seek(to)))
    };
    match event {
        MediaControlEvent::Play => Some(Request::Core(Command::Resume)),
        MediaControlEvent::Pause => Some(Request::Core(Command::Pause)),
        MediaControlEvent::Toggle => Some(Request::Core(Command::TogglePause)),
        MediaControlEvent::Next => Some(Request::Core(Command::Next)),
        MediaControlEvent::Previous => Some(Request::Core(Command::Previous)),
        MediaControlEvent::Stop => Some(Request::Core(Command::Stop)),
        MediaControlEvent::Seek(dir) => seek_by(*dir, SEEK_STEP),
        MediaControlEvent::SeekBy(dir, by) => seek_by(*dir, *by),
        MediaControlEvent::SetPosition(MediaPosition(at)) => Some(Request::Core(Command::Seek(
            u64::try_from(at.as_millis()).unwrap_or(u64::MAX),
        ))),
        MediaControlEvent::SetVolume(v) => Some(Request::Core(Command::SetVolume(
            (v.clamp(0.0, 1.0) * 100.0).round() as u8,
        ))),
        MediaControlEvent::Raise => Some(Request::Raise),
        MediaControlEvent::Quit => Some(Request::Quit),
        // Shuffle requests come only from macOS; opening URIs is not offered.
        _ => None,
    }
}

/// What the desktop shows about the song.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Metadata {
    pub title: String,
    pub artist: String,
    pub album: String,
    /// The cover thumbnail (each desktop wants its own form, see
    /// [`cover_url`]).
    pub cover: Option<std::path::PathBuf>,
    pub duration: Option<Duration>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Playback {
    Stopped,
    Paused(Duration),
    Playing(Duration),
}

/// The desktop's media controls.
pub trait OsControls {
    fn set_metadata(&mut self, m: &Metadata);
    fn set_playback(&mut self, p: Playback);
    fn set_volume(&mut self, v: f64);
}

/// The cover as souvlaki wants it. MPRIS: a proper `file://` URL. Windows:
/// souvlaki 0.9.3 strips `file://` and opens the rest as a path, so a URL
/// (`/C:/...`, `%20`) fails, and with it the whole update (no title or
/// artist either): `file://` and the plain Windows path.
pub fn cover_url(path: &std::path::Path) -> String {
    if cfg!(windows) {
        format!("file://{}", path.display())
    } else {
        file_url(path)
    }
}

/// `file://` URL for a local path.
#[cfg_attr(windows, allow(dead_code))] // Windows uses the plain path
pub fn file_url(path: &std::path::Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let mut out = String::from("file://");
    if !s.starts_with('/') {
        out.push('/'); // C:/… → file:///C:/…
    }
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~:".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Keeps the desktop's view in step with the core's events. Lives on the
/// UI thread (SMTC objects must stay there).
pub struct MediaKeys<C: OsControls> {
    controls: C,
    /// Shared with the event handler thread, for relative seeks.
    position_ms: Arc<AtomicU64>,
    now: Option<NowPlaying>,
    /// Last whole second sent, so the desktop hears about once a second.
    sent_second: Option<u64>,
}

impl<C: OsControls> MediaKeys<C> {
    pub fn new(controls: C, position_ms: Arc<AtomicU64>) -> Self {
        Self {
            controls,
            position_ms,
            now: None,
            sent_second: None,
        }
    }

    fn position(&self) -> Duration {
        Duration::from_millis(self.position_ms.load(Ordering::Relaxed))
    }

    fn send_playback(&mut self) {
        let pos = self.position();
        let p = match self.now.as_ref().map(|n| n.state) {
            Some(PlaybackState::Playing | PlaybackState::Loading) => Playback::Playing(pos),
            Some(PlaybackState::Paused) => Playback::Paused(pos),
            _ => Playback::Stopped,
        };
        self.sent_second = Some(pos.as_secs());
        self.controls.set_playback(p);
    }

    pub fn on_event(&mut self, event: &Event) {
        match event {
            Event::NowPlaying(n) => {
                let old = self.now.take();
                let song_changed = old.as_ref().and_then(|o| o.song.as_ref().map(|s| s.id))
                    != n.song.as_ref().map(|s| s.id);
                if song_changed {
                    self.position_ms.store(0, Ordering::Relaxed);
                    let m = n
                        .song
                        .as_ref()
                        .map(|s| Metadata {
                            title: s.title.clone(),
                            artist: s.artist.clone(),
                            album: s.album.clone(),
                            cover: n.thumb.clone(),
                            duration: Some(Duration::from_millis(s.duration_ms)),
                        })
                        .unwrap_or_default();
                    self.controls.set_metadata(&m);
                }
                if old.as_ref().is_none_or(|o| o.volume != n.volume) {
                    self.controls.set_volume(f64::from(n.volume) / 100.0);
                }
                let state_changed = old.as_ref().is_none_or(|o| o.state != n.state);
                self.now = Some(n.clone());
                if song_changed || state_changed {
                    self.send_playback();
                }
            }
            Event::Position { position_ms, .. } => {
                let before = self.position_ms.swap(*position_ms, Ordering::Relaxed);
                let second = position_ms / 1000;
                // A seek (a jump either way) is sent at once; otherwise
                // once a second is plenty: desktops count on themselves.
                let jumped = position_ms.abs_diff(before) > 1500;
                if jumped || self.sent_second != Some(second) {
                    self.send_playback();
                }
            }
            _ => {}
        }
    }
}

/// The real thing: souvlaki's controls.
pub struct Souvlaki(pub souvlaki::MediaControls);

impl OsControls for Souvlaki {
    fn set_metadata(&mut self, m: &Metadata) {
        let cover = m.cover.as_deref().map(cover_url);
        let r = self.0.set_metadata(souvlaki::MediaMetadata {
            title: Some(&m.title).filter(|s| !s.is_empty()).map(String::as_str),
            artist: Some(&m.artist)
                .filter(|s| !s.is_empty())
                .map(String::as_str),
            album: Some(&m.album).filter(|s| !s.is_empty()).map(String::as_str),
            cover_url: cover.as_deref(),
            duration: m.duration,
        });
        if let Err(e) = r {
            tracing::debug!(error = ?e, "media controls: metadata");
        }
    }

    fn set_playback(&mut self, p: Playback) {
        let p = match p {
            Playback::Stopped => souvlaki::MediaPlayback::Stopped,
            Playback::Paused(at) => souvlaki::MediaPlayback::Paused {
                progress: Some(MediaPosition(at)),
            },
            Playback::Playing(at) => souvlaki::MediaPlayback::Playing {
                progress: Some(MediaPosition(at)),
            },
        };
        if let Err(e) = self.0.set_playback(p) {
            tracing::debug!(error = ?e, "media controls: playback");
        }
    }

    fn set_volume(&mut self, v: f64) {
        // Only MPRIS has a volume; elsewhere this is not offered.
        #[cfg(all(unix, not(target_os = "macos")))]
        if let Err(e) = self.0.set_volume(v) {
            tracing::debug!(error = ?e, "media controls: volume");
        }
        #[cfg(not(all(unix, not(target_os = "macos"))))]
        let _ = v;
    }
}

/// Start the desktop media controls for `window`. `on_request` runs on a
/// background thread. `None` (logged) if the desktop offers none, e.g. no
/// session bus.
pub fn start(
    window: &slint::Window,
    on_request: impl Fn(Request) + Send + 'static,
    position_ms: Arc<AtomicU64>,
) -> Option<MediaKeys<Souvlaki>> {
    let hwnd = window_handle(window);
    #[cfg(windows)]
    if hwnd.is_none() {
        tracing::warn!("media controls: the window has no handle yet");
        return None;
    }
    let config = souvlaki::PlatformConfig {
        display_name: sloppy_core_api::APP_NAME,
        dbus_name: sloppy_core_api::APP_DIR_NAME_WINDOWS,
        hwnd,
    };
    let mut controls = match souvlaki::MediaControls::new(config) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = ?e, "media controls are not available");
            return None;
        }
    };
    let pos = position_ms.clone();
    if let Err(e) = controls.attach(move |event: MediaControlEvent| {
        if let Some(r) = request_for(&event, pos.load(Ordering::Relaxed)) {
            on_request(r);
        }
    }) {
        tracing::warn!(error = ?e, "media controls could not be attached");
        return None;
    }
    tracing::info!("media controls attached");
    Some(MediaKeys::new(Souvlaki(controls), position_ms))
}

/// The native window (HWND); also used by `window_size`.
#[cfg(windows)]
pub(crate) fn window_handle(window: &slint::Window) -> Option<*mut std::ffi::c_void> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = window.window_handle();
    match handle.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get() as *mut std::ffi::c_void),
        _ => None,
    }
}

#[cfg(not(windows))]
fn window_handle(_window: &slint::Window) -> Option<*mut std::ffi::c_void> {
    None
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)] // test code
    use super::*;
    use sloppy_core_api::{RepeatMode, SongSummary};

    #[derive(Default)]
    struct Fake {
        log: Vec<String>,
    }

    impl OsControls for Fake {
        fn set_metadata(&mut self, m: &Metadata) {
            self.log.push(format!(
                "meta {} / {} / {:?}",
                m.title,
                m.artist,
                m.cover.as_deref().map(file_url)
            ));
        }
        fn set_playback(&mut self, p: Playback) {
            self.log.push(format!("{p:?}"));
        }
        fn set_volume(&mut self, v: f64) {
            self.log.push(format!("volume {v}"));
        }
    }

    fn now(state: PlaybackState, id: Option<i64>, volume: u8) -> Event {
        Event::NowPlaying(NowPlaying {
            state,
            song: id.map(|id| SongSummary {
                id,
                album_id: 1,
                title: format!("Song {id}"),
                artist: "Band".into(),
                album: "Album".into(),
                disc_no: 1,
                track_no: 1,
                duration_ms: 200_000,
                has_lyrics: false,
                genre: String::new(),
                size_bytes: 0,
                sample_rate: 44_100,
                bits: 16,
            }),
            thumb: Some("/data/thumbs/ab 12.jpg".into()),
            queue_index: id.map(|_| 0),
            queue_len: 2,
            shuffle: false,
            repeat: RepeatMode::Off,
            volume,
        })
    }

    #[test]
    fn desktop_buttons_become_commands() {
        let r = |e| request_for(&e, 30_000);
        assert_eq!(
            r(MediaControlEvent::Toggle),
            Some(Request::Core(Command::TogglePause))
        );
        assert_eq!(
            r(MediaControlEvent::Play),
            Some(Request::Core(Command::Resume))
        );
        assert_eq!(
            r(MediaControlEvent::Pause),
            Some(Request::Core(Command::Pause))
        );
        assert_eq!(
            r(MediaControlEvent::Next),
            Some(Request::Core(Command::Next))
        );
        assert_eq!(
            r(MediaControlEvent::Previous),
            Some(Request::Core(Command::Previous))
        );
        assert_eq!(
            r(MediaControlEvent::Stop),
            Some(Request::Core(Command::Stop))
        );
        assert_eq!(
            r(MediaControlEvent::Seek(SeekDirection::Forward)),
            Some(Request::Core(Command::Seek(40_000)))
        );
        assert_eq!(
            r(MediaControlEvent::SeekBy(
                SeekDirection::Backward,
                Duration::from_secs(45)
            )),
            Some(Request::Core(Command::Seek(0)))
        );
        assert_eq!(
            r(MediaControlEvent::SetPosition(MediaPosition(
                Duration::from_millis(1234)
            ))),
            Some(Request::Core(Command::Seek(1234)))
        );
        assert_eq!(
            r(MediaControlEvent::SetVolume(1.7)),
            Some(Request::Core(Command::SetVolume(100)))
        );
        assert_eq!(
            r(MediaControlEvent::SetVolume(0.254)),
            Some(Request::Core(Command::SetVolume(25)))
        );
        assert_eq!(r(MediaControlEvent::Raise), Some(Request::Raise));
        assert_eq!(r(MediaControlEvent::Quit), Some(Request::Quit));
        assert_eq!(r(MediaControlEvent::OpenUri("x".into())), None);
    }

    #[test]
    fn the_desktop_follows_the_player() {
        let pos = Arc::new(AtomicU64::new(0));
        let mut keys = MediaKeys::new(Fake::default(), pos.clone());
        keys.on_event(&now(PlaybackState::Playing, Some(1), 80));
        // Ticks within the same second: nothing new.
        for ms in [50, 100, 950] {
            keys.on_event(&Event::Position {
                position_ms: ms,
                duration_ms: 200_000,
            });
        }
        keys.on_event(&Event::Position {
            position_ms: 1000,
            duration_ms: 200_000,
        });
        // A seek is sent at once.
        keys.on_event(&Event::Position {
            position_ms: 90_000,
            duration_ms: 200_000,
        });
        keys.on_event(&now(PlaybackState::Paused, Some(1), 80));
        keys.on_event(&now(PlaybackState::Paused, Some(1), 40));
        keys.on_event(&now(PlaybackState::Playing, Some(2), 40));
        keys.on_event(&now(PlaybackState::Stopped, None, 40));
        assert_eq!(
            keys.controls.log,
            [
                "meta Song 1 / Band / Some(\"file:///data/thumbs/ab%2012.jpg\")",
                "volume 0.8",
                "Playing(0ns)",
                "Playing(1s)",
                "Playing(90s)",
                "Paused(90s)",
                "volume 0.4",
                "meta Song 2 / Band / Some(\"file:///data/thumbs/ab%2012.jpg\")",
                "Playing(0ns)",
                "meta  /  / None",
                "Stopped",
            ]
        );
        assert_eq!(pos.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn windows_paths_become_file_urls() {
        assert_eq!(
            file_url(std::path::Path::new(
                "C:\\Users\\Me\\AppData\\thumbs\\a b.jpg"
            )),
            "file:///C:/Users/Me/AppData/thumbs/a%20b.jpg"
        );
    }

    /// What souvlaki 0.9.3 on Windows turns back into a path: everything
    /// after `file://`, as written.
    #[cfg(windows)]
    #[test]
    fn windows_cover_is_file_and_plain_path() {
        let path = std::path::Path::new("C:\\Users\\Me\\AppData\\thumbs\\a b.jpg");
        let url = cover_url(path);
        assert_eq!(url, "file://C:\\Users\\Me\\AppData\\thumbs\\a b.jpg");
        assert_eq!(url.trim_start_matches("file://"), path.to_string_lossy());
    }

    /// Real SMTC (the Windows media overlay) on a hidden window: a song with
    /// a cover in a folder with a space is accepted. No sound. Windows only:
    /// `cargo test -p sloppy-app -- --ignored live_smtc --nocapture`.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn live_smtc() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WS_OVERLAPPED,
        };
        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        // SAFETY: a system window class; no parent, menu or instance.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                std::ptr::null(),
                WS_OVERLAPPED,
                0,
                0,
                10,
                10,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        assert!(!hwnd.is_null());
        let dir = std::env::temp_dir().join("sloppy smtc test");
        std::fs::create_dir_all(&dir).unwrap();
        let cover = dir.join("a b.jpg");
        image::RgbImage::new(8, 8).save(&cover).unwrap();

        let config = souvlaki::PlatformConfig {
            display_name: sloppy_core_api::APP_NAME,
            dbus_name: sloppy_core_api::APP_DIR_NAME_WINDOWS,
            hwnd: Some(hwnd),
        };
        let mut controls = souvlaki::MediaControls::new(config).unwrap();
        controls.attach(|_: MediaControlEvent| {}).unwrap();
        fn song(cover: &str) -> souvlaki::MediaMetadata<'_> {
            souvlaki::MediaMetadata {
                title: Some("Song 7"),
                artist: Some("Band"),
                album: Some("Album"),
                cover_url: Some(cover),
                duration: Some(Duration::from_secs(200)),
            }
        }
        // Before the fix: a file URL, which souvlaki cannot open.
        let old = controls.set_metadata(song(&file_url(&cover)));
        println!("as a file URL: {old:?}");
        let new = controls.set_metadata(song(&cover_url(&cover)));
        println!("as file:// and a path: {new:?}");
        assert!(new.is_ok(), "{new:?}");

        drop(controls);
        // SAFETY: the window made above.
        unsafe { DestroyWindow(hwnd) };
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Real MPRIS on the session bus: registers for a few seconds, shows a
    /// song, and takes a PlayPause call. Linux desktop only:
    /// `cargo test -p sloppy-app -- --ignored live_mpris`.
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    #[ignore]
    fn live_mpris() {
        use std::process::Command as Proc;
        let (tx, rx) = std::sync::mpsc::channel();
        let config = souvlaki::PlatformConfig {
            display_name: sloppy_core_api::APP_NAME,
            dbus_name: sloppy_core_api::APP_DIR_NAME_WINDOWS,
            hwnd: None,
        };
        let mut controls = souvlaki::MediaControls::new(config).unwrap();
        controls
            .attach(move |e: MediaControlEvent| {
                let _ = tx.send(request_for(&e, 0));
            })
            .unwrap();
        let mut keys = MediaKeys::new(Souvlaki(controls), Arc::new(AtomicU64::new(0)));
        keys.on_event(&now(PlaybackState::Playing, Some(7), 80));
        std::thread::sleep(Duration::from_millis(500));

        let bus = format!(
            "org.mpris.MediaPlayer2.{}",
            sloppy_core_api::APP_DIR_NAME_WINDOWS
        );
        let busctl = |args: &[&str]| {
            let out = Proc::new("busctl")
                .arg("--user")
                .args(args)
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        let status = busctl(&[
            "get-property",
            &bus,
            "/org/mpris/MediaPlayer2",
            "org.mpris.MediaPlayer2.Player",
            "PlaybackStatus",
        ]);
        assert!(status.contains("Playing"), "{status}");
        let meta = busctl(&[
            "get-property",
            &bus,
            "/org/mpris/MediaPlayer2",
            "org.mpris.MediaPlayer2.Player",
            "Metadata",
        ]);
        assert!(meta.contains("Song 7"), "{meta}");
        let identity = busctl(&[
            "get-property",
            &bus,
            "/org/mpris/MediaPlayer2",
            "org.mpris.MediaPlayer2",
            "Identity",
        ]);
        assert!(identity.contains("Sloppy CD Organiser"), "{identity}");
        busctl(&[
            "call",
            &bus,
            "/org/mpris/MediaPlayer2",
            "org.mpris.MediaPlayer2.Player",
            "PlayPause",
        ]);
        let got = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(got, Some(Request::Core(Command::TogglePause)));
    }
}
