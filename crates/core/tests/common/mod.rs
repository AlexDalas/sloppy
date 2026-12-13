//! Fakes for the core's outside world: drives, cyanrip and the network.
#![allow(clippy::unwrap_used, dead_code)] // test code

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sloppy_core::{CdDeps, CoreHandle, CorePaths, ManualOutput};
use sloppy_core_api::{CdView, Event};
use sloppy_net::{Client, Request, Response, RetryPolicy, Transport, TransportError};
use sloppy_rip::{
    CancellationToken, DiscInfo, DiscSensor, Drive, MeasuredOffset, ProgressLine, RipError,
    RipOutcome, RipRequest, Ripper, Tray, Verification,
};
use sloppy_settings::Settings;
use tokio::sync::mpsc;

pub fn repo(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(rel)
}

pub fn read(rel: &str) -> Vec<u8> {
    std::fs::read(repo(rel)).unwrap()
}

/// The MCR disc (13 tracks, all AccurateRip-verified on the real drive).
pub const MCR_LOG: &str = "rip/tests/fixtures/log/linux-sr0-bp60nb10-verified.log";
pub const MCR_RELEASE: &str = "9108adbb-b065-408b-9f59-c1af1f4a241a";

// ---- network ------------------------------------------------------------

/// (URL prefix, body) pairs.
type Routes = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

#[derive(Clone, Default)]
pub struct Net {
    routes: Routes,
    pub offline: Arc<AtomicBool>,
    /// Every answer is 503 (MusicBrainz overloaded).
    pub busy: Arc<AtomicBool>,
}

impl Net {
    pub fn add(&self, prefix: &str, body: Vec<u8>) {
        self.routes.lock().unwrap().push((prefix.to_string(), body));
    }

    /// All routes, leaving none.
    pub fn take_routes(&self) -> Vec<(String, Vec<u8>)> {
        std::mem::take(&mut *self.routes.lock().unwrap())
    }

    pub fn clear(&self) {
        self.routes.lock().unwrap().clear();
    }

    pub fn set_busy(&self, busy: bool) {
        self.busy.store(busy, Ordering::SeqCst);
    }

    pub fn set_offline(&self, off: bool) {
        self.offline.store(off, Ordering::SeqCst);
    }

    /// MusicBrainz, Apple and LRCLIB answers for the MCR disc.
    pub fn mcr() -> Self {
        let net = Self::default();
        net.add(
            "https://musicbrainz.org/ws/2/discid/CcIn7Q4pv122cwPiqQxlcmga9.s-?",
            read("meta/tests/fixtures/musicbrainz/discid-CcIn7Q4pv122cwPiqQxlcmga9.s-.json"),
        );
        net.add(
            &format!("https://musicbrainz.org/ws/2/release/{MCR_RELEASE}?"),
            read(&format!(
                "meta/tests/fixtures/musicbrainz/release-{MCR_RELEASE}.json"
            )),
        );
        net.add(
            "https://itunes.apple.com/lookup?upc=093624861522",
            read("art/tests/fixtures/itunes-upc-093624861522.json"),
        );
        net.add("https://is1-ssl.mzstatic.com/", jpeg());
        net.add(
            sloppy_rip::offsets::DRIVE_LIST_URL,
            read("core/tests/fixtures/driveoffsets.htm"),
        );
        // /api/get's record is 206 s; the 203 s Helena from the search is
        // the one that fits the 203 s track.
        net.add(
            "https://lrclib.net/api/get?track_name=Helena&",
            read("lyrics/tests/fixtures/get-helena.json"),
        );
        net.add(
            "https://lrclib.net/api/search?track_name=Helena&",
            read("lyrics/tests/fixtures/search-helena.json"),
        );
        net
    }
}

pub fn jpeg() -> Vec<u8> {
    let img = image::RgbImage::from_pixel(600, 600, image::Rgb([10, 10, 10]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
    out.into_inner()
}

impl Transport for Net {
    async fn get(&self, req: Request) -> Result<Response, TransportError> {
        if self.offline.load(Ordering::SeqCst) {
            return Err(TransportError::Connect("cable pulled".into()));
        }
        if self.busy.load(Ordering::SeqCst) {
            return Ok(Response {
                status: 503,
                headers: vec![],
                body: Vec::new(),
            });
        }
        let routes = self.routes.lock().unwrap();
        let (status, body) = routes
            .iter()
            .find(|(p, _)| req.url.starts_with(p.as_str()))
            .map(|(_, b)| (200, b.clone()))
            .unwrap_or((404, Vec::new()));
        Ok(Response {
            status,
            headers: vec![],
            body,
        })
    }
}

/// A client that never waits (no spacing, one attempt).
pub fn client(net: Net) -> Client<Net> {
    Client::with(
        net,
        "test".into(),
        Vec::new(),
        RetryPolicy {
            max_attempts: 1,
            base_backoff: Duration::ZERO,
            max_backoff: Duration::ZERO,
            max_retry_after: Duration::ZERO,
        },
    )
}

// ---- drives -------------------------------------------------------------

/// One drive, `/dev/sr0`; `key` is the disc in it (`None`: empty).
#[derive(Clone)]
pub struct FakeDrives {
    pub key: Arc<Mutex<Option<u64>>>,
    /// `/dev/sr0`, `/dev/sr1`, ... all holding the same disc.
    pub count: usize,
    /// Drives ejected (the disc is then out).
    pub ejected: Arc<Mutex<Vec<String>>>,
    /// Drives pulled out (`/dev/sr1`); they are back once removed again.
    pub unplugged: Arc<Mutex<Vec<String>>>,
    /// What the drives say about their tray (`None`: they cannot be asked,
    /// as on Windows). Ejecting opens it, closing closes it.
    pub tray: Arc<Mutex<Option<Tray>>>,
    /// Drives whose tray was closed by the app.
    pub closed: Arc<Mutex<Vec<String>>>,
    /// While set, asking a drive does not return (a drive getting a disc
    /// ready, which took 20 s on Windows).
    pub stalled: Arc<std::sync::atomic::AtomicBool>,
}

impl FakeDrives {
    pub fn with_disc() -> Self {
        Self {
            key: Arc::new(Mutex::new(Some(794_952))),
            count: 1,
            ejected: Arc::default(),
            unplugged: Arc::default(),
            tray: Arc::default(),
            closed: Arc::default(),
            stalled: Arc::default(),
        }
    }

    fn wait_while_stalled(&self) {
        while self.stalled.load(std::sync::atomic::Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl DiscSensor for FakeDrives {
    fn drives(&self) -> Vec<Drive> {
        let gone = self.unplugged.lock().unwrap();
        (0..self.count)
            .map(|i| Drive {
                path: format!("/dev/sr{i}"),
                vendor: Some("HL-DT-ST".into()),
                model: Some("BD-RE BP60NB10".into()),
            })
            .filter(|d| !gone.contains(&d.path))
            .collect()
    }
    fn media_key(&self, drive: &str) -> Option<u64> {
        self.wait_while_stalled();
        if self.unplugged.lock().unwrap().iter().any(|d| d == drive) {
            return None;
        }
        *self.key.lock().unwrap()
    }
    fn eject(&self, drive: &str) -> Result<(), String> {
        self.ejected.lock().unwrap().push(drive.to_string());
        *self.key.lock().unwrap() = None;
        let mut tray = self.tray.lock().unwrap();
        if tray.is_some() {
            *tray = Some(Tray::Open);
        }
        Ok(())
    }
    fn tray(&self, _drive: &str) -> Tray {
        self.tray.lock().unwrap().unwrap_or(Tray::Unknown)
    }
    fn close_tray(&self, drive: &str) -> Result<(), String> {
        self.closed.lock().unwrap().push(drive.to_string());
        let mut tray = self.tray.lock().unwrap();
        if tray.is_some() {
            *tray = Some(Tray::Closed);
        }
        Ok(())
    }
}

// ---- cyanrip --------------------------------------------------------------

#[derive(Default)]
pub struct RipperState {
    /// Track lists of every rip asked for (empty = all).
    pub rips: Vec<Vec<u32>>,
    /// Verdicts of the first rip that differ from the log's.
    pub first_verdicts: BTreeMap<u32, Verification>,
    /// Verdicts of every rip that differ from the log's (after
    /// `first_verdicts` for the first).
    pub verdicts: BTreeMap<u32, Verification>,
    /// Tracks whose audio (EAC CRC) differs on every read after the first.
    pub crc_changes: Vec<u32>,
    /// Tracks cyanrip reports read errors for on every read after the
    /// first.
    pub reread_errors: Vec<u32>,
    /// Rips wait here until stopped.
    pub hold: bool,
    /// The drive model the disc reports (default: the real BP60NB10).
    pub model: Option<String>,
    /// Offset of every rip asked for.
    pub offsets: Vec<i32>,
    /// (paranoia, eject) of every rip asked for.
    pub modes: Vec<(u8, bool)>,
    /// `find_offset` calls.
    pub measured: usize,
    /// This many disc reads fail first (a scratched or not-ready disc).
    pub read_failures: u32,
    /// Another disc in this drive: its MusicBrainz disc ID (same tracks).
    pub disc_ids: BTreeMap<String, String>,
    /// The audio every ripped track gets (repo-relative; default: a 0.1 s
    /// cyanrip FLAC, too short to measure loudness on).
    pub audio: Option<String>,
    /// The same, per drive (before `audio`).
    pub audio_per_drive: BTreeMap<String, String>,
    /// The next rip's drive disconnects after this many tracks: the rip
    /// waits there for `vanished`, then ends as cyanrip does (log cut off,
    /// half a file, "media changed").
    pub vanish_after: Option<usize>,
    pub vanished: bool,
}

/// Stands in for cyanrip: the disc is the MCR one; a rip copies a small
/// FLAC per track into staging and writes the real log.
#[derive(Clone)]
pub struct FakeRipper {
    pub state: Arc<Mutex<RipperState>>,
    log_text: String,
}

impl FakeRipper {
    pub fn mcr() -> Self {
        Self {
            state: Arc::default(),
            log_text: String::from_utf8(read(MCR_LOG)).unwrap(),
        }
    }

    fn disc(&self, drive: &str) -> DiscInfo {
        let mut d = sloppy_rip::parse::parse_report(&self.log_text).disc;
        let s = self.state.lock().unwrap();
        if let Some(m) = &s.model {
            d.device_model = Some(m.clone());
        }
        if let Some(id) = s.disc_ids.get(drive) {
            d.disc_id = Some(id.clone());
        }
        d
    }
}

impl Ripper for FakeRipper {
    async fn disc_info(&self, drive: &str, _: CancellationToken) -> Result<DiscInfo, RipError> {
        {
            let mut s = self.state.lock().unwrap();
            if s.read_failures > 0 {
                s.read_failures -= 1;
                return Err(RipError::NoOutput { code: Some(1) });
            }
        }
        let mut d = self.disc(drive);
        for t in &mut d.tracks {
            t.verification = Verification::Unknown;
        }
        Ok(d)
    }

    async fn rip(
        &self,
        req: &RipRequest,
        progress: mpsc::UnboundedSender<ProgressLine>,
        cancel: CancellationToken,
    ) -> Result<RipOutcome, RipError> {
        let disc = self.disc(&req.drive);
        let tracks: Vec<u32> = if req.tracks.is_empty() {
            disc.tracks
                .iter()
                .filter(|t| !t.is_data)
                .map(|t| t.number)
                .collect()
        } else {
            req.tracks.clone()
        };
        let (first, hold, reread_errors) = {
            let mut s = self.state.lock().unwrap();
            s.rips.push(req.tracks.clone());
            s.offsets.push(req.offset);
            s.modes.push((req.paranoia, req.eject_when_done));
            (s.rips.len() == 1, s.hold, s.reread_errors.clone())
        };
        let dir = req.staging_dir.join("disc");
        std::fs::create_dir_all(&dir).unwrap();
        let mut files = Vec::new();
        let vanish_at = self.state.lock().unwrap().vanish_after.take();
        for (i, t) in tracks.iter().enumerate() {
            if vanish_at == Some(i) {
                loop {
                    if cancel.is_cancelled() {
                        let _ = std::fs::remove_dir_all(&dir);
                        return Err(RipError::Cancelled);
                    }
                    if self.state.lock().unwrap().vanished {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                // The log up to this track; the fake audio is shorter than
                // the log's tracks, so their lengths are left out.
                let cut = self
                    .log_text
                    .find(&format!("Track {t} ripped and encoded successfully!"))
                    .unwrap_or(self.log_text.len());
                let text: String = self.log_text[..cut]
                    .lines()
                    .filter(|l| !l.trim_start().starts_with("Samples:"))
                    .map(|l| format!("{l}\n"))
                    .collect();
                std::fs::write(dir.join("rip.log"), text).unwrap();
                std::fs::write(dir.join(format!("{t:02}.flac")), b"fLaC half").unwrap();
                return Err(RipError::Problem(sloppy_rip::Problem::MediaChanged));
            }
            let _ = progress.send(ProgressLine::TrackStarting { track: *t });
            let _ = progress.send(ProgressLine::TrackProgress {
                track: *t,
                percent: 50.0,
                eta_secs: None,
                errors: if !first && reread_errors.contains(t) {
                    2
                } else {
                    0
                },
            });
            // Long enough for the screen to show progress.
            tokio::time::sleep(Duration::from_millis(40)).await;
            if hold {
                cancel.cancelled().await;
                // cyanrip removes a stopped rip's files.
                let _ = std::fs::remove_dir_all(&dir);
                return Err(RipError::Cancelled);
            }
            let f = dir.join(format!("{t:02}.flac"));
            let audio = {
                let st = self.state.lock().unwrap();
                st.audio_per_drive
                    .get(&req.drive)
                    .cloned()
                    .or_else(|| st.audio.clone())
            };
            let audio = audio.unwrap_or_else(|| "tags/tests/fixtures/cyanrip-like.flac".into());
            std::fs::copy(repo(&audio), &f).unwrap();
            files.push((*t, f));
            let _ = progress.send(ProgressLine::TrackDone { track: *t });
        }
        let log_file = dir.join("rip.log");
        std::fs::write(&log_file, &self.log_text).unwrap();
        let mut log = sloppy_rip::parse::parse_report(&self.log_text);
        log.disc.disc_id = disc.disc_id.clone();
        {
            let s = self.state.lock().unwrap();
            for t in &mut log.disc.tracks {
                if let Some(v) = s.verdicts.get(&t.number) {
                    t.verification = *v;
                }
                if first {
                    if let Some(v) = s.first_verdicts.get(&t.number) {
                        t.verification = *v;
                    }
                } else if s.crc_changes.contains(&t.number) {
                    t.eac_crc = t.eac_crc.map(|c| c ^ 1);
                }
            }
        }
        Ok(RipOutcome {
            log,
            log_file,
            cue_file: None,
            files,
        })
    }

    async fn find_offset(
        &self,
        _drive: &str,
        _progress: mpsc::UnboundedSender<ProgressLine>,
        _: CancellationToken,
    ) -> Result<MeasuredOffset, RipError> {
        self.state.lock().unwrap().measured += 1;
        Ok(MeasuredOffset {
            offset: 6,
            confidence: 5,
            matches: vec![6],
        })
    }
}

// ---- the core -------------------------------------------------------------

pub struct Running {
    pub core: CoreHandle,
    pub events: mpsc::UnboundedReceiver<Event>,
    pub music: PathBuf,
    pub ripper: FakeRipper,
    pub net: Net,
    pub drives: FakeDrives,
    _join: tokio::task::JoinHandle<()>,
}

pub fn start(dir: &Path, net: Net, ripper: FakeRipper, settings: Option<Settings>) -> Running {
    start_drives(dir, net, ripper, settings, 1)
}

pub fn start_drives(
    dir: &Path,
    net: Net,
    ripper: FakeRipper,
    settings: Option<Settings>,
    count: usize,
) -> Running {
    start_with(dir, net, ripper, settings, count, sloppy_core::STUCK_AFTER)
}

/// Like `start`, with rips shown as stuck after `stuck_after`.
pub fn start_stuck(dir: &Path, ripper: FakeRipper, stuck_after: Duration) -> Running {
    start_with(dir, Net::mcr(), ripper, None, 1, stuck_after)
}

fn start_with(
    dir: &Path,
    net: Net,
    ripper: FakeRipper,
    settings: Option<Settings>,
    count: usize,
    stuck_after: Duration,
) -> Running {
    let music = dir.join("Music");
    std::fs::create_dir_all(&music).unwrap();
    // Tests that pass no settings rip carefully from the start (one rip per
    // disc, as before fast-first reading).
    let fast_first = settings.as_ref().is_some_and(|s| s.ripping.fast_first);
    let eject = settings.as_ref().is_some_and(|s| s.ripping.eject_when_done);
    let mut settings = settings.unwrap_or_default();
    settings.ripping.fast_first = fast_first;
    settings.general.music_folder = Some(music.clone());
    // Keep release choice the same on every machine (no locale country).
    if settings.metadata.preferred_country.is_none() {
        settings.metadata.preferred_country = Some("DE".into());
    }
    settings.ripping.eject_when_done = eject;
    let paths = CorePaths {
        settings_file: dir.join("config/settings.toml"),
        library_db: dir.join("data/library.db"),
        thumbs: dir.join("data/thumbs"),
    };
    let drives = FakeDrives {
        count,
        ..FakeDrives::with_disc()
    };
    let (etx, events) = mpsc::unbounded_channel();
    let (core, join) = sloppy_core::spawn(
        &tokio::runtime::Handle::current(),
        settings,
        paths,
        ManualOutput::default(),
        CdDeps {
            ripper: ripper.clone(),
            client: client(net.clone()),
            sensor: drives.clone(),
            stuck_after,
        },
        no_send(),
        move |e| {
            let _ = etx.send(e);
        },
    );
    Running {
        core,
        events,
        music,
        ripper,
        net,
        drives,
        _join: join,
    }
}

impl Running {
    /// The next CD screen that matches, failing after 20 s.
    pub async fn wait_cd(&mut self, what: &str, pred: impl Fn(&CdView) -> bool) -> CdView {
        let mut last = None;
        let found = tokio::time::timeout(Duration::from_secs(20), async {
            while let Some(e) = self.events.recv().await {
                if let Event::Cd(v) = e {
                    if pred(&v) {
                        return Some(*v);
                    }
                    last = Some(v);
                }
            }
            None
        })
        .await;
        match found {
            Ok(Some(v)) => v,
            _ => panic!("timed out waiting for {what}; last screen: {last:#?}"),
        }
    }
}

/// No drives at all (for tests about other parts of the core).
pub struct NoDrives;

impl DiscSensor for NoDrives {
    fn drives(&self) -> Vec<Drive> {
        Vec::new()
    }
    fn media_key(&self, _drive: &str) -> Option<u64> {
        None
    }
    fn eject(&self, _drive: &str) -> Result<(), String> {
        Err("no drives".into())
    }
}

/// No rclone, passwords in memory: the send task stays idle.
pub fn no_send() -> sloppy_core::SendDeps<sloppy_sync::Rclone, sloppy_sync::MemorySecrets> {
    sloppy_core::SendDeps {
        uploader: sloppy_sync::Rclone::new("/nonexistent/rclone"),
        secrets: sloppy_sync::MemorySecrets::default(),
    }
}

pub fn no_cd() -> CdDeps<FakeRipper, Net, NoDrives> {
    CdDeps {
        ripper: FakeRipper::mcr(),
        client: client(Net::default()),
        sensor: NoDrives,
        stuck_after: sloppy_core::STUCK_AFTER,
    }
}
