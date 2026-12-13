//! Developer tool: render the app's screens to PNG files without opening a
//! window or making a sound. Runs the real core on a music folder (read
//! only); the index and thumbnails go to the data folder given.
//!
//! cargo run --release -p sloppy-app --example screens -- <music> <data> <out>
//!
//! `SHOT_SIZE=900x600` sets the window size (default 1280x800);
//! `SHOT_ALBUM=POST` opens the first album whose title contains the text.
//!
//! The screenshots in `docs/images` are taken from a made-up library
//! (`python3 scripts/demo-library.py <folder>`, then `SHOT_ALBUM=Night`),
//! so they show no real album art or lyrics.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use sloppy_core_api::{Command, Event, PlaybackState, ThemeMode};
use sloppy_ui::{AppWindow, ComponentHandle, EventApplier, MusicView, Page};

/// Window size: `SHOT_SIZE=WxH`, else 1280 x 800.
fn size() -> (u32, u32) {
    std::env::var("SHOT_SIZE")
        .ok()
        .and_then(|s| {
            let (w, h) = s.split_once('x')?;
            Some((w.parse().ok()?, h.parse().ok()?))
        })
        .unwrap_or((1280, 800))
}

struct Headless(Rc<MinimalSoftwareWindow>);

/// No optical drives: screenshots never touch a real drive.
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

/// CD screens from made-up states (no drive, no cyanrip).
fn cd_states() -> Vec<(&'static str, sloppy_core_api::CdView)> {
    use sloppy_core_api::{
        CdAlbum, CdDrive, CdQuestion, CdStage, CdTrack, CdView, ReleaseChoice, TrackState,
    };
    let titles = [
        "Last Stop Lullaby",
        "Window Seat",
        "Sodium Lights",
        "Fare Dodger Waltz (Live from the Back of the Last Bus Home)",
        "Ring Road",
        "Driver, Don’t Wait",
        "Terminus",
    ];
    let drive = |path: &str, name: &str, album: &str, state: &str, needs_you: bool| CdDrive {
        path: path.into(),
        name: name.into(),
        album: album.into(),
        state: state.into(),
        needs_you,
        progress: state
            .strip_prefix("Ripping ")
            .and_then(|p| p.trim_end_matches('%').parse().ok()),
        unplugged: false,
        tray_open: false,
        checking: false,
        busy: state.starts_with("Ripping"),
    };
    let base = CdView {
        drives: vec![
            drive(
                "/dev/sr0",
                "HL-DT-ST BD-RE BP60NB10",
                "Night Bus Hymns",
                "Ready to rip",
                false,
            ),
            drive(
                "/dev/sr1",
                "HL-DT-ST DVDRAM GP65NB60",
                "Afterglow Parade",
                "Ripping 63%",
                false,
            ),
            drive(
                "/dev/sr2",
                "HL-DT-ST DVDRAM GP65NB60",
                "Slow Weather",
                "Needs you",
                true,
            ),
            drive("/dev/sr3", "HL-DT-ST DVDRAM GP57EB40", "", "Empty", false),
        ],
        drive: Some("/dev/sr0".into()),
        stage: CdStage::Ready,
        status: "Ready to rip.".into(),
        album: Some(CdAlbum {
            title: "Night Bus Hymns".into(),
            artist: "The Copper Owls".into(),
            year: Some(2019),
            thumb: None,
        }),
        tracks: titles
            .iter()
            .zip(1u32..)
            .map(|(t, n)| CdTrack {
                number: n,
                title: (*t).into(),
                artist: "The Copper Owls".into(),
                duration_ms: 150_000 + u64::from(n) * 9_000,
                selected: true,
                state: TrackState::Idle,
            })
            .collect(),
        ..CdView::default()
    };
    let mut picker = base.clone();
    picker.status = "Several albums match this CD: choose yours.".into();
    picker.choices = [("US", "2019"), ("GB", "2019"), ("XE", "2019")]
        .iter()
        .map(|(c, _)| ReleaseChoice {
            release_id: (*c).into(),
            title: "Night Bus Hymns".into(),
            artist: "The Copper Owls".into(),
            year: Some(2019),
            country: Some((*c).into()),
            label: Some("Reprise Records".into()),
            formats: "CD".into(),
            track_count: 13,
        })
        .collect();
    let mut ripping = base.clone();
    ripping.stage = CdStage::Ripping;
    ripping.status = "Ripping track 4 of 7...".into();
    for (i, t) in ripping.tracks.iter_mut().enumerate() {
        t.state = match i {
            0 | 1 => TrackState::Verified,
            2 => TrackState::NotInDatabase,
            3 => TrackState::Ripping(42.0),
            _ => TrackState::Queued,
        };
    }
    let mut asking = ripping.clone();
    asking.stage = CdStage::Asking;
    asking.status = "Track 4: AccurateRip has a different result. Choose below.".into();
    for t in &mut asking.tracks {
        if t.state != TrackState::NotInDatabase {
            t.state = TrackState::Verified;
        }
    }
    asking.tracks[3].state = TrackState::PossibleErrors;
    asking.question = Some(CdQuestion::PossibleErrors {
        tracks: vec![4],
        same_twice: Vec::new(),
    });
    let mut done = asking.clone();
    done.stage = CdStage::Done;
    done.status = "Added to your music.".into();
    done.question = None;
    done.tracks[3].state = TrackState::Verified;
    done.summary = Some("7 tracks ripped, 6 verified, lyrics for 6.".into());
    done.waiting = vec![sloppy_core_api::WaitingAlbum {
        id: "x".into(),
        tracks: 12,
        ripped: "ripped yesterday".into(),
        status: "Several albums match: open it to choose yours.".into(),
        needs_you: true,
    }];
    let mut unknown = base.clone();
    unknown.album = Some(CdAlbum {
        title: "Unknown Album".into(),
        ..CdAlbum::default()
    });
    unknown.ask_names = true;
    unknown.status = "This CD is not in MusicBrainz yet. Type its name and rip it anyway.".into();
    for (i, t) in unknown.tracks.iter_mut().enumerate() {
        t.title = format!("Track {:02}", i + 1);
    }
    // Disc 2 of a set whose disc 1 is in the library as the single CD.
    let mut join = base.clone();
    join.join_offer = Some(sloppy_core_api::JoinOffer {
        album_id: 1,
        album: "Night Bus Hymns".into(),
        disc: 1,
        release_id: "deluxe".into(),
    });
    // MusicBrainz has not answered yet.
    let mut looking = unknown.clone();
    looking.album = Some(CdAlbum {
        title: "Looking up the album...".into(),
        ..CdAlbum::default()
    });
    looking.ask_names = false;
    looking.looking_up = true;
    looking.status = String::new();
    let mut empty = CdView {
        drives: base.drives.clone(),
        drive: base.drive.clone(),
        stage: CdStage::NoDisc,
        status:
            "Put a CD in the drive. After the tray closes, it takes a few seconds to show up here."
                .into(),
        ..CdView::default()
    };
    empty.waiting = done.waiting.clone();
    // One drive: no list of drives, just its name.
    let mut one = ripping.clone();
    one.drives.truncate(1);
    one.drives[0].state = "Ripping 40%".into();
    one.drives[0].progress = Some(40);
    let mut one_empty = empty.clone();
    one_empty.drives.truncate(1);
    one_empty.waiting.clear();
    let mut tray_open = one_empty.clone();
    tray_open.drives[0].tray_open = true;
    tray_open.drives[0].state = "Tray open".into();
    let none = CdView {
        stage: CdStage::NoDrive,
        status: "No CD drive was found. Plug in the drive and wait a moment.".into(),
        ..CdView::default()
    };
    // Eight drives (the list scrolls), one of them unplugged mid-finish.
    let mut many = ripping.clone();
    many.drives[0].state = "Ripping 40%".into();
    many.drives[0].progress = Some(40);
    for i in 4..8 {
        many.drives.push(drive(
            &format!("/dev/sr{i}"),
            "HL-DT-ST DVDRAM GP65NB60",
            ["Glass Coast", "Second Bloom", "", "Orbit Songs"][i - 4],
            ["Ready to rip", "Ripping 12%", "Empty", "Finishing"][i - 4],
            false,
        ));
    }
    many.drives[7].unplugged = true;
    vec![
        ("8k-cd-ready", base.clone()),
        ("8l-cd-looking-up", looking),
        ("8m-cd-join", join),
        (
            "8n-cd-already-warning",
            CdView {
                already: Some(sloppy_core_api::AlreadyInMusic {
                    text: "This album is already in your music (The Copper Owls/Night Bus Hymns (2019)). If you rip it anyway, you will be asked at the end whether to replace what is there or keep it.".into(),
                    album_id: Some(1),
                }),
                ..base.clone()
            },
        ),
        ("8g-cd-one-drive", one),
        ("8h-cd-one-drive-empty", one_empty),
        ("8o-cd-tray-open", tray_open.clone()),
        ("8q-cd-checking", {
            let mut v = tray_open.clone();
            v.drives[0].tray_open = false;
            v.drives[0].checking = true;
            v.drives[0].state = "Checking".into();
            v
        }),
        ("8r-cd-drive-disconnected", {
            let mut v = tray_open;
            v.drives[0].tray_open = false;
            v.drives[0].unplugged = true;
            v.drives[0].needs_you = true;
            v.drives[0].state = "Unplugged".into();
            v.status = "Waiting for the drive to come back...".into();
            v.warning = Some("The drive disconnected from the computer during the rip, so the rip stopped and nothing was added to your music. This is almost always USB power: the drive shares a hub with other drives, or the hub has no power supply of its own. Plug the drive into its own USB port or a powered hub. When it is back, the CD is read again and you can rip it.".into());
            v
        }),
        ("8i-cd-no-drive", none),
        ("8j-cd-eight-drives", many),
        ("8a-cd-empty", empty),
        ("8b-cd-picker", picker),
        ("8c-cd-ripping", ripping.clone()),
        ("8p-cd-stuck", {
            let mut v = ripping;
            v.warning = Some(
                "Track 4 has not moved for a few minutes. The disc may be scratched or dirty: the drive keeps reading the bad spot again, which can take a very long time (sometimes it gets through). You can let it keep trying, or press Stop, wipe the disc from the middle outwards and rip it again."
                    .into(),
            );
            if let Some(d) = v.drives.first_mut() {
                d.state = "Stuck at 46%".into();
                d.needs_you = true;
            }
            v
        }),
        ("8d-cd-possible-errors", asking),
        ("8e-cd-done", done),
        ("8f-cd-unknown", unknown),
    ]
}

/// Send screens from made-up states (no server, no rclone).
fn send_states() -> Vec<(&'static str, sloppy_core_api::SendView)> {
    use sloppy_core_api::{
        LastSent, SendAlbum, SendAlbumState, SendPreview, SendProgress, SendStage, SendView,
        ServerForm, ServerKind,
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let setup = SendView {
        status: "Set up the server your music goes to.".into(),
        default_key_file: "/home/user/.ssh/id_ed25519".into(),
        ..SendView::default()
    };
    let refused = SendView {
        setup_problem: "The server refused the user name or password.".into(),
        ..setup.clone()
    };
    let server = ServerForm {
        kind: ServerKind::Smb,
        host: "192.168.1.20".into(),
        port: 445,
        user: "music".into(),
        share: "Media".into(),
        path: "Music/Library".into(),
        key_file: String::new(),
    };
    let folders = [
        ("Ada Fern/Letters Unsent (2022)", 12, 310),
        ("Juniper Vale/Slow Weather (2017)", 12, 420),
        ("Kites Over Kelso/Small Hours (2018)", 11, 260),
        ("Lumen & Grey/Glass Coast (2020)", 26, 690),
        ("Marigold Signal/Tidal Arcade (2021)", 15, 380),
        ("Mossback/Low Country (2009)", 14, 290),
        ("Neon Harbour/Afterglow Parade (2023)", 15, 330),
        ("Static Orchard/Second Bloom (2015)", 18, 410),
        ("The Copper Owls/Night Bus Hymns (2019)", 13, 300),
        ("The Paper Comets/Orbit Songs (2012)", 14, 350),
        ("The Quiet Engines/Signal Fires (2016)", 16, 450),
        ("Willow & Wire/Harbour Lights (2014)", 16, 330),
    ];
    let albums: Vec<SendAlbum> = folders
        .iter()
        .enumerate()
        .map(|(i, (f, files, mb))| SendAlbum {
            folder: (*f).into(),
            files: *files,
            bytes: mb * 1_000_000,
            partly_there: i % 5 == 4,
            ..SendAlbum::default()
        })
        .collect();
    let with = |f: &dyn Fn(usize, &mut SendAlbum)| -> Vec<SendAlbum> {
        let mut out = albums.clone();
        for (i, a) in out.iter_mut().enumerate() {
            f(i, a);
        }
        out
    };
    let ready = SendView {
        stage: SendStage::Previewed,
        server: Some(server),
        server_text: "music@192.168.1.20 › Media/Music/Library".into(),
        has_password: true,
        status: "12 albums to send".into(),
        detail: "4.5 GB (182 files, 10 new, 2 changed) · 412 albums already on the server".into(),
        preview: Some(SendPreview {
            new_albums: 10,
            changed_albums: 2,
            files: 182,
            bytes: 4_520_000_000,
            same_albums: 412,
            ..SendPreview::default()
        }),
        albums: albums.clone(),
        last_sent: Some(LastSent {
            at_unix: now - 3 * 86_400,
            files: 120,
            bytes: 1_900_000_000,
            complete: true,
        }),
        ..SendView::default()
    };
    let connected = SendView {
        stage: SendStage::Previewing,
        status: "Comparing with the server".into(),
        detail: "Looking for music that is not on the server yet...".into(),
        notice:
            "Connected to music@192.168.1.20 › Media/Music/Library. Your music will be sent there."
                .into(),
        preview: None,
        albums: Vec::new(),
        last_sent: None,
        ..ready.clone()
    };
    let sending = SendView {
        stage: SendStage::Sending,
        status: "Sending 12 albums".into(),
        detail: String::new(),
        progress: Some(SendProgress {
            bytes: 1_250_000_000,
            total_bytes: 4_520_000_000,
            files: 52,
            total_files: 182,
            speed: "38 MB/s".into(),
            left: "About 2 minutes left".into(),
            current: Vec::new(),
        }),
        albums: with(&|i, a| match i {
            0..=2 => {
                a.state = SendAlbumState::Copied;
                a.done_files = a.files;
                a.done_bytes = a.bytes;
            }
            3 => {
                a.state = SendAlbumState::Copying;
                a.done_files = 10;
                a.done_bytes = a.bytes * 2 / 5;
            }
            _ => {}
        }),
        ..ready.clone()
    };
    let sent = SendView {
        stage: SendStage::Sent,
        status: "Sent, but 1 file could not be sent".into(),
        detail: "The rest (4.5 GB, 181 files) is on the server.".into(),
        preview: None,
        problems: vec![
            "Ada Fern/Letters Unsent (2022)/cover.jpg: no permission to save it there".into(),
        ],
        albums: with(&|i, a| {
            if i == 0 {
                a.state = SendAlbumState::Failed;
                a.failed_files = 1;
            } else {
                a.state = SendAlbumState::Copied;
            }
        }),
        last_sent: Some(LastSent {
            at_unix: now - 20,
            files: 181,
            bytes: 4_500_000_000,
            complete: false,
        }),
        ..ready.clone()
    };
    let sent_ok = SendView {
        status: "Sent 12 albums".into(),
        detail: "4.5 GB (182 files). Media servers pick new music up on their own.".into(),
        problems: Vec::new(),
        albums: with(&|_, a| a.state = SendAlbumState::Copied),
        ..sent.clone()
    };
    let sent_ok_for_trash = sent_ok.clone();
    let stopped = SendView {
        stage: SendStage::Failed,
        status: "Sending stopped".into(),
        detail: "What was sent stays on the server; the next send carries on from there.".into(),
        progress: None,
        albums: with(&|i, a| {
            a.state = if i < 3 {
                SendAlbumState::Copied
            } else {
                SendAlbumState::Stopped
            };
            if i == 3 {
                a.done_files = 10;
            }
        }),
        ..sending.clone()
    };
    let failed = SendView {
        stage: SendStage::Failed,
        status: "Could not compare with the server".into(),
        detail: "The server 192.168.1.20 could not be reached. Check that it is switched on and that this computer is on the same network.".into(),
        preview: None,
        albums: Vec::new(),
        ..ready.clone()
    };
    let all_there = SendView {
        status: "Everything is on the server".into(),
        detail: "424 albums, all up to date.".into(),
        preview: Some(SendPreview {
            same_albums: 424,
            ..SendPreview::default()
        }),
        albums: Vec::new(),
        ..ready.clone()
    };
    let offer = SendPreview {
        new_albums: 10,
        changed_albums: 2,
        files: 182,
        bytes: 4_520_000_000,
        same_albums: 0,
        replaced_files: 3,
        removed_files: 0,
        removed_albums: Vec::new(),
    };
    let fetch_offer = SendView {
        bringing: true,
        status: "12 albums to download".into(),
        detail: "4.5 GB (182 files) that this computer does not have, or has differently.".into(),
        preview: None,
        fetch_offer: Some(offer),
        ..ready.clone()
    };
    let fetching = SendView {
        bringing: true,
        status: "Bringing 12 albums to this computer".into(),
        fetch_offer: None,
        ..sending.clone()
    };
    let fetched = SendView {
        bringing: true,
        stage: SendStage::Sent,
        status: "Downloaded 12 albums".into(),
        detail: "4.5 GB (182 files), now in your music folder.".into(),
        progress: None,
        albums: with(&|_, a| a.state = SendAlbumState::Copied),
        ..fetching.clone()
    };
    let nothing = SendView {
        bringing: true,
        nothing_to_fetch: true,
        status: "Nothing to bring".into(),
        detail: "This computer already has all the music on the server.".into(),
        preview: None,
        albums: Vec::new(),
        ..ready.clone()
    };
    vec![
        ("10a-send-setup", setup),
        ("10b-send-refused", refused),
        ("10c-send-connected", connected),
        ("10c-send-ready", ready.clone()),
        ("10d-send-sending", sending.clone()),
        ("10n-send-connection-lost", {
            let mut v = sending;
            v.warning = "The connection to the server was lost. The send carries on by itself when it is back; nothing needs to be done. Press Stop to send later instead.".into();
            if let Some(p) = v.progress.as_mut() {
                p.speed.clear();
                p.left = "Waiting for the connection...".into();
            }
            v
        }),
        ("10e-send-sent-problem", sent),
        ("10e-send-sent", sent_ok),
        ("10f-send-stopped", stopped),
        ("10f-send-failed", failed),
        ("10g-send-all-there", all_there),
        (
            "10h-send-share-warning",
            SendView {
                warning: "59 albums have names with characters a Windows share cannot hold (: ? * | \" < > or a dot at the end), such as \"Ada Fern/Letters Unsent: The Early Demos\". They are sent with look-alike characters instead. If they are already on the server under their real names (copied there another way), sending makes a second copy, and your music app shows them twice.".into(),
                ..ready.clone()
            },
        ),
        ("10i-bring-offer", fetch_offer.clone()),
        ("10j-bring-confirm", fetch_offer),
        ("10k-bring-copying", fetching),
        ("10l-bring-done", fetched),
        ("10m-bring-nothing", nothing),
        (
            "10n-send-download-first",
            SendView {
                newer_on_server: "LIVING-ROOM sent music to the server on 11 Dec 2026, after this computer last downloaded. Download it first: sending now would replace those changes with what is here (the old files would go into the server's trash).".into(),
                ..ready.clone()
            },
        ),
        (
            "10o-send-removes",
            SendView {
                removing: "14 files on the server are not in your music folder (in \"Juniper Vale/Slow Weather (old name)\"). Sending moves them into the server's trash, where you can still get them back until you empty it.".into(),
                ..ready.clone()
            },
        ),
        (
            "10p-send-trash",
            SendView {
                trash: Some(sloppy_core_api::TrashView {
                    server_bytes: 412_000_000,
                    local_bytes: 0,
                    moved_now: 14,
                }),
                ..sent_ok_for_trash.clone()
            },
        ),
        (
            "10q-send-trash-confirm",
            SendView {
                trash: Some(sloppy_core_api::TrashView {
                    server_bytes: 412_000_000,
                    local_bytes: 0,
                    moved_now: 14,
                }),
                ..sent_ok_for_trash
            },
        ),
    ]
}

/// LRCLIB's answer for a song, as the lyrics picker shows it.
fn lyrics_choices() -> Event {
    use sloppy_core_api::LyricsChoice;
    let c = |id, album: &str, secs: u64, synced, fits, in_use| {
        LyricsChoice {
        id,
        title: "Window Seat".into(),
        artist: "The Copper Owls".into(),
        album: album.into(),
        duration_ms: Some(secs * 1000),
        synced,
        instrumental: false,
        fits,
        preview: "Breath on the glass and a town going by / Count every streetlight, one for each sigh".into(),
        words:
            "Breath on the glass and a town going by\nCount every streetlight, one for each sigh\nTicket gone soft in the warmth of my hand\n\nShopfronts asleep in their shutters of grey\nA fox on the corner looks the other way"
                .into(),
        in_use,
    }
    };
    Event::LyricsChoices {
        song_id: 1,
        title: "Window Seat".into(),
        choices: vec![
            c(7_847_770, "Night Bus Hymns", 203, true, true, false),
            c(563_164, "Night Bus Hymns", 206, true, false, true),
            c(1_196_695, "Depot Sessions", 202, false, true, false),
            c(3_998_890, "Live at the Terminus", 216, true, false, false),
        ],
    }
}

/// The cover picker, with the library's own thumbnails as pictures.
fn cover_choices(data: &std::path::Path) -> Event {
    use sloppy_core_api::CoverChoice;
    let thumbs: Vec<PathBuf> = std::fs::read_dir(data.join("thumbs"))
        .map(|d| {
            d.flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file())
                .take(4)
                .collect()
        })
        .unwrap_or_default();
    let labels = [
        (
            "Apple Music",
            "Afterglow Parade · Neon Harbour · 9 songs",
            true,
        ),
        (
            "Apple Music",
            "Afterglow Parade (Deluxe) · Neon Harbour · 12 songs",
            false,
        ),
        ("Cover Art Archive", "Front", false),
        ("Cover Art Archive", "Front (release group)", false),
    ];
    Event::CoverChoices {
        album_id: 1,
        title: "Afterglow Parade".into(),
        choices: labels
            .iter()
            .zip(thumbs)
            .enumerate()
            .map(|(i, ((source, label, best), thumb))| CoverChoice {
                id: u32::try_from(i).unwrap_or(0),
                source: (*source).into(),
                label: (*label).into(),
                thumb,
                best: *best,
            })
            .collect(),
    }
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

struct Shot {
    window: Rc<MinimalSoftwareWindow>,
    ui: AppWindow,
    applier: EventApplier,
    rx: mpsc::Receiver<Event>,
    out: PathBuf,
}

impl Shot {
    /// Apply events until one matches `until` (or a few seconds pass).
    fn pump(&self, until: impl Fn(&Event) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            let Ok(e) = self.rx.recv_timeout(Duration::from_millis(100)) else {
                continue;
            };
            let done = until(&e);
            self.applier.apply(&self.ui, e);
            if done {
                break;
            }
        }
        // Whatever else arrives in the next moment (position ticks never
        // stop while playing, so this is time-boxed).
        let settle = Instant::now() + Duration::from_millis(400);
        while let Some(left) = settle.checked_duration_since(Instant::now()) {
            if let Ok(e) = self.rx.recv_timeout(left) {
                self.applier.apply(&self.ui, e);
            }
        }
    }

    /// One left click at (x, y).
    fn click(&self, x: f32, y: f32) {
        use slint::platform::{PointerEventButton, WindowEvent};
        let position = slint::LogicalPosition::new(x, y);
        self.window
            .dispatch_event(WindowEvent::PointerMoved { position });
        self.window.dispatch_event(WindowEvent::PointerPressed {
            position,
            button: PointerEventButton::Left,
        });
        self.window.dispatch_event(WindowEvent::PointerReleased {
            position,
            button: PointerEventButton::Left,
        });
    }

    /// Rest the pointer at (x, y) long enough for a tooltip to show.
    fn hover(&self, x: f32, y: f32) {
        self.window
            .dispatch_event(slint::platform::WindowEvent::PointerMoved {
                position: slint::LogicalPosition::new(x, y),
            });
        let end = Instant::now() + Duration::from_millis(1500);
        while Instant::now() < end {
            slint::platform::update_timers_and_animations();
            self.window.draw_if_needed(|_| {});
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn save(&self, name: &str) -> anyhow::Result<()> {
        // Let animations (the lyrics scroll) finish.
        let end = Instant::now() + Duration::from_millis(500);
        while Instant::now() < end {
            slint::platform::update_timers_and_animations();
            self.window.draw_if_needed(|_| {});
            std::thread::sleep(Duration::from_millis(20));
        }
        slint::platform::update_timers_and_animations();
        self.window.request_redraw();
        let (w, h) = size();
        let mut buf = vec![slint::Rgb8Pixel::default(); (w * h) as usize];
        self.window.draw_if_needed(|r| {
            r.render(&mut buf, w as usize);
        });
        let bytes: Vec<u8> = buf.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
        let img =
            image::RgbImage::from_raw(w, h, bytes).ok_or_else(|| anyhow::anyhow!("buffer size"))?;
        let path = self.out.join(format!("{name}.png"));
        img.save(&path)?;
        println!("{}", path.display());
        Ok(())
    }
}

fn main() -> anyhow::Result<()> {
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let [music, data, out] = args.as_slice() else {
        anyhow::bail!("usage: screens <music folder> <data folder> <output folder>");
    };
    std::fs::create_dir_all(out)?;

    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone())))
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    let (w, h) = size();
    window.set_size(slint::PhysicalSize::new(w, h));

    let runtime = tokio::runtime::Runtime::new()?;
    let (etx, rx) = mpsc::channel();
    let mut settings = sloppy_settings::Settings::default();
    settings.general.music_folder = Some(music.clone());
    // Shots stay the same whatever GitHub says.
    settings.general.check_for_updates = false;
    // A speed of its own: "Custom" with its box.
    settings.server.bandwidth_limit = Some("3.5M".into());
    let paths = sloppy_core::CorePaths {
        settings_file: data.join("settings.toml"),
        library_db: data.join("library.db"),
        thumbs: data.join("thumbs"),
    };
    let (core, join) = sloppy_core::spawn(
        runtime.handle(),
        settings,
        paths,
        sloppy_core::ManualOutput::default(),
        sloppy_core::CdDeps {
            ripper: sloppy_rip::cyanrip::Cyanrip::new("/nonexistent/cyanrip"),
            client: sloppy_net::Client::new(sloppy_net::ReqwestTransport::new()?),
            sensor: NoDrives,
            stuck_after: sloppy_core::STUCK_AFTER,
        },
        no_send(),
        move |e| {
            let _ = etx.send(e);
        },
    );

    let ui = sloppy_ui::create_window(ThemeMode::Light)?;
    let c = core.clone();
    let applier = sloppy_ui::wire(
        &ui,
        move |cmd| {
            c.send(cmd);
        },
        |_| {},
    );
    ui.show()?;
    let shot = Shot {
        window,
        ui,
        applier,
        rx,
        out: out.clone(),
    };

    shot.pump(|e| matches!(e, Event::Albums(_)));
    shot.save("1-albums")?;
    // The sidebar folded to its icons, the pointer on "Rip a CD".
    shot.ui.set_sidebar_collapsed(true);
    shot.hover(32.0, 154.0);
    shot.save("1b-sidebar-folded")?;
    shot.hover(600.0, 400.0);
    shot.ui.set_sidebar_collapsed(false);

    // `SHOT_ALBUM`, else the eighth album (or the last, in a small library).
    let albums = shot.ui.get_albums();
    let n = slint::Model::row_count(&albums);
    let wanted = std::env::var("SHOT_ALBUM").ok();
    let chosen = match &wanted {
        Some(w) => (0..n)
            .filter_map(|i| slint::Model::row_data(&albums, i))
            .find(|a| a.title.contains(w.as_str()))
            .map(|a| a.id),
        None => n
            .checked_sub(1)
            .and_then(|last| slint::Model::row_data(&albums, last.min(7)))
            .map(|a| a.id),
    };
    if let Some(id) = chosen {
        core.send(Command::OpenAlbum(i64::from(id)));
        shot.pump(|e| matches!(e, Event::AlbumOpened { .. }));
    }
    shot.ui.set_music_view(MusicView::Album);
    shot.save("2-album")?;
    // The bottom bar's repeat button with its tooltip (the bar's controls
    // are centred; repeat is the last of them).
    shot.hover(size().0 as f32 / 2.0 + 116.0, size().1 as f32 - 56.0);
    shot.save("2a-tooltip")?;
    shot.hover(1.0, 1.0);
    shot.ui.set_editing_song(0);
    shot.save("2b-edit-song")?;
    shot.ui.set_editing_song(-1);
    shot.applier.apply(&shot.ui, lyrics_choices());
    shot.save("2c-lyrics-choices")?;
    // The best fit clicked: all its words, before using it.
    shot.click(640.0, 300.0);
    shot.save("2c2-lyrics-preview")?;
    shot.ui.set_lyrics_open(false);
    shot.applier.apply(
        &shot.ui,
        Event::Working(Some(
            "Looking up the album's releases on MusicBrainz...".into(),
        )),
    );
    shot.save("2d-working")?;
    shot.applier.apply(&shot.ui, Event::Working(None));
    shot.applier.apply(&shot.ui, cover_choices(data));
    shot.save("2e-cover-choices")?;
    shot.ui.set_loading("search".into());
    shot.ui.set_searched("sempiternal".into());
    shot.save("2h-cover-search")?;
    shot.ui.set_loading("".into());
    shot.ui.set_searched("".into());
    shot.ui.set_covers_open(false);
    // Loading: over the cover, and in place of a song's lyrics button.
    let album_id = shot.ui.get_album().id;
    shot.ui.set_loading(format!("covers:{album_id}").into());
    shot.save("2f-cover-loading")?;
    let song_id = slint::Model::row_data(&shot.ui.get_album_songs(), 1).map_or(0, |s| s.id);
    shot.ui.set_loading(format!("lyrics:{song_id}").into());
    shot.save("2g-lyrics-loading")?;
    shot.ui.set_loading("".into());

    shot.ui.set_music_view(MusicView::Songs);
    shot.ui.invoke_music_view_opened(MusicView::Songs);
    shot.pump(|e| matches!(e, Event::Songs(_)));
    shot.save("3-songs")?;

    shot.ui.set_music_view(MusicView::Artists);
    shot.ui.invoke_music_view_opened(MusicView::Artists);
    shot.pump(|e| matches!(e, Event::Artists(_)));
    let artist = slint::Model::row_data(&shot.ui.get_artists(), 3).map(|a| a.name.to_string());
    if let Some(a) = artist {
        shot.ui.invoke_open_artist(a.into());
        shot.pump(|e| matches!(e, Event::ArtistAlbums { .. }));
    }
    shot.save("4-artists")?;

    if let Some(id) = chosen {
        core.send(Command::PlayAlbum {
            album_id: i64::from(id),
            start: 1,
            shuffle: false,
        });
        shot.pump(|e| matches!(e, Event::Lyrics { lines, .. } if !lines.is_empty()));
        shot.pump(|e| matches!(e, Event::NowPlaying(n) if n.state == PlaybackState::Playing));
        // Pretend we are 40% in, on line 6.
        shot.applier.apply(
            &shot.ui,
            Event::Position {
                position_ms: 80_000,
                duration_ms: 200_000,
            },
        );
        shot.applier.apply(&shot.ui, Event::LyricLine(Some(14)));
        shot.ui.set_page(Page::NowPlaying);
        shot.save("5a-now-playing-opened")?;
        shot.applier.apply(&shot.ui, Event::LyricLine(Some(15)));
        shot.applier.apply(&shot.ui, Event::LyricLine(Some(16)));
        shot.save("5-now-playing")?;
        shot.ui.invoke_set_theme(sloppy_ui::ThemeMode::Dark);
        shot.save("6-now-playing-dark")?;
        shot.ui.set_page(Page::Library);
        shot.ui.set_music_view(MusicView::Albums);
        shot.save("7-albums-dark")?;
        shot.ui.invoke_set_theme(sloppy_ui::ThemeMode::Light);
    }

    // The first-run welcome, its three steps.
    shot.ui.set_welcome_open(true);
    for step in 0..3 {
        shot.ui.set_welcome_step(step);
        shot.save(&format!("0{}-welcome", step + 1))?;
    }
    shot.ui.set_welcome_open(false);

    shot.ui.set_page(Page::Settings);
    shot.save("9-settings")?;
    // Keyboard focus on a settings part's title (Tab from the start).
    for _ in 0..7 {
        let tab: slint::SharedString = slint::platform::Key::Tab.into();
        shot.window
            .dispatch_event(slint::platform::WindowEvent::KeyPressed { text: tab.clone() });
        shot.window
            .dispatch_event(slint::platform::WindowEvent::KeyReleased { text: tab });
    }
    shot.save("9e-keyboard-focus")?;
    // Open "Ripping" (the third part; at 1280 x 800 its title is here).
    shot.click(700.0, 248.0);
    shot.save("9b-settings-ripping")?;
    let scroll_down = || {
        shot.window
            .dispatch_event(slint::platform::WindowEvent::PointerScrolled {
                position: slint::LogicalPosition::new(700.0, 400.0),
                delta_x: 0.0,
                delta_y: -3000.0,
            });
    };
    // Server and Advanced, open, at the bottom of the page.
    scroll_down();
    shot.click(700.0, 550.0);
    shot.click(700.0, 474.0);
    scroll_down();
    shot.save("9c-settings-server")?;
    scroll_down();
    shot.save("9d-settings-advanced")?;

    // A newer version, and a problem that asks for the diagnostics.
    shot.ui.set_page(Page::Library);
    shot.applier
        .apply(&shot.ui, Event::UpdateAvailable("0.2.0".into()));
    shot.save("1u-update-available")?;
    shot.ui.set_update_version("".into());
    shot.ui.set_page(Page::Cd);
    shot.applier.apply(
        &shot.ui,
        Event::Cd(Box::new(sloppy_core_api::CdView {
            problem: Some(format!(
                "The CD reader (cyanrip) could not be started. Copy the diagnostics and report the problem at {}.",
                sloppy_core_api::ISSUES_URL
            )),
            ..Default::default()
        })),
    );
    shot.save("8z-cd-diagnostics")?;

    shot.ui.set_page(Page::Cd);
    for (name, view) in cd_states() {
        let picker = name.contains("picker");
        shot.applier.apply(&shot.ui, Event::Cd(Box::new(view)));
        shot.ui.set_cd_picking(picker);
        shot.ui.set_cd_rip_warning(name.contains("already-warning"));
        shot.save(name)?;
    }
    // The largest text size: the ripping screen, and Settings.
    if let Some((name, view)) = cd_states().into_iter().find(|(n, _)| n.contains("ripping")) {
        shot.ui.set_cd_picking(false);
        shot.ui.set_cd_rip_warning(false);
        shot.applier.apply(&shot.ui, Event::Cd(Box::new(view)));
        sloppy_ui::set_text_size(&shot.ui, 150);
        shot.save(&format!("{name}-text-150"))?;
        shot.ui.set_page(Page::Settings);
        shot.save("9-settings-text-150")?;
        shot.ui.set_page(Page::Library);
        shot.save("1-albums-text-150")?;
        sloppy_ui::set_text_size(&shot.ui, 100);
        shot.ui.set_page(Page::Cd);
    }
    shot.ui.set_cd_picking(false);
    shot.ui.set_cd_rip_warning(false);
    // "Change cover" on the CD screen with nothing found online: the
    // picker still opens for a picture of the user's own.
    shot.applier.apply(
        &shot.ui,
        Event::CdCoverChoices {
            session: 0,
            title: "Night Bus Hymns".into(),
            choices: Vec::new(),
        },
    );
    shot.save("6z-cd-cover-none-found")?;
    shot.ui.set_covers_open(false);

    shot.ui.set_page(Page::Send);
    for (name, view) in send_states() {
        shot.applier.apply(&shot.ui, Event::Send(Box::new(view)));
        shot.ui
            .set_send_fetch_asking(name.ends_with("bring-confirm"));
        shot.ui
            .set_send_trash_asking(name.ends_with("trash-confirm"));
        shot.save(name)?;
    }
    shot.ui.set_send_fetch_asking(false);
    shot.ui.set_send_trash_asking(false);

    core.send(Command::Shutdown);
    runtime.block_on(join)?;
    Ok(())
}

/// No server: the send screen asks for one.
fn no_send() -> sloppy_core::SendDeps<sloppy_sync::Rclone, sloppy_sync::MemorySecrets> {
    sloppy_core::SendDeps {
        uploader: sloppy_sync::Rclone::new("/nonexistent/rclone"),
        secrets: sloppy_sync::MemorySecrets::default(),
    }
}
