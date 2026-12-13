//! The CD screen's engine. One task owns the drives, the disc being read, the
//! rip and the albums waiting for their info. It takes the CD commands, and
//! after every change sends the whole screen as an [`Event::Cd`].
//!
//! A rip goes: disc in → read its layout → look it up (MusicBrainz, while
//! ripping) → rip into `<music>/.sloppy-staging/<name>/` → answer questions
//! (possible errors, already in the library) → tag, cover, lyrics → move into
//! the library. Without internet the ripped files stay in staging marked
//! "waiting" and are filed once the album can be looked up (decided 7 Dec 2026).
//! Nothing half-finished ever reaches the library.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sloppy_art::Cover;
use sloppy_core_api::{
    Action, AlreadyInMusic, CdAlbum, CdAnswer, CdDrive, CdQuestion, CdStage, CdTrack, CdView,
    Command, CoverPick, Event, ISSUES_URL, JoinOffer, ReleaseChoice, TrackState, WaitingAlbum,
};
use sloppy_meta::MusicBrainz;
use sloppy_meta::fallback::{self, FoundNames};
use sloppy_net::{Client, NetError, Transport};
use sloppy_rip::offsets::{self, DriveList, OffsetChoice};
use sloppy_rip::{
    CancellationToken, DiscAccurateRip, DiscInfo, DiscSensor, MeasuredOffset, Problem,
    ProgressLine, RipError, RipOutcome, RipRequest, Ripper, Tray, Verification,
};
use sloppy_settings::{OffsetMeasurement, Settings};
use tokio::sync::mpsc;

use crate::music::Internal;
use crate::pipeline::{self, AlbumPlan, Identified, PipelineError, RipFiles};
use crate::second_opinion::{self, Lookups, TrackOpinion};
use crate::{EventSink, options};

/// Staging area inside the music folder (the library scanner skips it).
pub const STAGING_DIR: &str = ".sloppy-staging";
/// Marker file of a rip that waits for its album info.
const WAITING_MARK: &str = "waiting";
/// Screen updates while ripping are sent at most this often.
const TICK: Duration = Duration::from_millis(250);
/// Drives are checked every this many ticks (2 s).
const POLL_TICKS: u32 = 8;
/// Ticks of checking the drives every tick after an eject (2 s).
const QUICK_POLLS: u32 = 8;
/// Windows cannot ask a drive about its tray: one the app opened is shown
/// open for this long, unless a disc shows up first.
const OPENED_SHOWN_FOR: Duration = Duration::from_secs(120);
/// "Checking the drive" is shown at most this long after the tray closed
/// (a drive that never says "disc" or "no disc" is shown as empty).
const CHECKING_FOR: Duration = Duration::from_secs(30);
/// A look at the drives still unanswered after this means a drive is busy
/// getting a disc ready (on Windows the tray query waited 20 s while a CD
/// went in): an open tray is shown as "Checking the drive" meanwhile.
const SLOW_POLL: Duration = Duration::from_secs(1);
/// A rip whose progress has not moved for this long is shown as stuck
/// (a bad disc can keep the drive re-reading one spot for days).
pub const STUCK_AFTER: Duration = Duration::from_secs(180);
/// A drive that vanishes this soon after its rip failed took the rip with
/// it (the error and the USB disconnect arrive in either order).
const DROPPED_WINDOW: Duration = Duration::from_secs(15);
/// cyanrip ends by itself when its drive vanishes; one still running this
/// long after is stopped (its unfinished tracks are lost).
const DROP_GRACE: Duration = Duration::from_secs(30);
/// Shown while a drive that disconnected during its rip is gone.
const DROPPED_TEXT: &str = "The drive disconnected from the computer during the rip, so the rip stopped and nothing was added to your music. This is almost always USB power: the drive shares a hub with other drives, or the hub has no power supply of its own. Plug the drive into its own USB port or a powered hub. When it is back, the CD is read again and you can rip it.";
/// The same, when some tracks were finished (`{kept}`: "8 tracks").
const DROPPED_KEPT_TEXT: &str = "The drive disconnected from the computer during the rip, so the rip stopped. The {kept} it finished are kept. This is almost always USB power: the drive shares a hub with other drives, or the hub has no power supply of its own. Plug the drive into its own USB port or a powered hub. When it is back, the CD is read again and Rip reads only the tracks that are missing.";
/// Shown once the drive is back, until the next rip starts (`{kept}`:
/// "8 tracks").
const DROPPED_BEFORE_KEPT_TEXT: &str = "This drive disconnected during the last rip. The {kept} ripped before that are kept: Rip reads only the others. The cause is almost always USB power: it shares a hub with other drives, or the hub has no power supply of its own. Plug it into its own USB port or a powered hub, or it may happen again.";
/// Shown once the drive is back, until the next rip starts.
const DROPPED_BEFORE_TEXT: &str = "This drive disconnected during the last rip. That is almost always USB power: it shares a hub with other drives, or the hub has no power supply of its own. Plug it into its own USB port or a powered hub before ripping, or it may happen again.";
/// A failed album lookup of a disc in a drive is tried again this often.
const LOOKUP_RETRY: Duration = Duration::from_secs(30);
/// A failed disc read is tried once more after this.
const READ_RETRY: Duration = Duration::from_secs(3);
/// Waiting albums are looked up again this often.
const RETRY_WAITING: Duration = Duration::from_secs(60);

/// The outside world of the CD screen; fakes in tests.
pub struct CdDeps<R, T: Transport, S> {
    pub ripper: R,
    pub client: Client<T>,
    pub sensor: S,
    /// How long a rip may make no progress before it is shown as stuck
    /// (`STUCK_AFTER`; tests use less).
    pub stuck_after: Duration,
}

/// Start the CD task. Commands for it come through the returned sender.
pub(crate) fn spawn<R, T, S>(
    runtime: &tokio::runtime::Handle,
    deps: CdDeps<R, T, S>,
    settings: Settings,
    thumbs: PathBuf,
    library_db: PathBuf,
    sink: Arc<dyn EventSink>,
    core: mpsc::UnboundedSender<Internal>,
) -> (mpsc::UnboundedSender<Command>, tokio::task::JoinHandle<()>)
where
    R: Ripper + 'static,
    T: Transport,
    S: DiscSensor,
{
    let (tx, rx) = mpsc::unbounded_channel();
    let (mtx, mrx) = mpsc::unbounded_channel();
    let drive_list_path = library_db.with_file_name("drive-offsets.txt");
    let drive_list = crate::drive_list::load(&drive_list_path).map(Arc::new);
    let cd = Cd {
        ripper: Arc::new(deps.ripper),
        client: deps.client,
        sensor: Arc::new(deps.sensor),
        stuck_after: deps.stuck_after,
        settings,
        thumbs,
        library_db,
        filed_releases: BTreeSet::new(),
        sink,
        core,
        tx: mtx,
        view: CdView::default(),
        dirty: false,
        keys: HashMap::new(),
        drive: None,
        next_sid: 0,
        s: None,
        cur: None,
        sessions: BTreeMap::new(),
        waiting: BTreeMap::new(),
        retry_running: false,
        last_retry: None,
        quick_polls: 0,
        drive_names: HashMap::new(),
        trays_open: HashSet::new(),
        opened: HashMap::new(),
        checking: HashMap::new(),
        polling: None,
        poll_again: false,
        polled_once: false,
        drive_list,
        drive_list_path,
        drive_list_fetched: false,
    };
    let join = runtime.spawn(cd.run(rx, mrx));
    (tx, join)
}

/// Where a drive's offset came from when it had to be found first.
#[derive(Debug)]
enum OffsetFound {
    /// AccurateRip's drive list.
    Listed(i32),
    /// Measured on the disc in the drive.
    Measured(MeasuredOffset),
}

/// Results of work the CD task started.
enum Msg {
    DiscRead {
        sid: u64,
        result: Result<DiscInfo, RipError>,
    },
    Lookup {
        sid: u64,
        result: Box<Result<Identified, PipelineError>>,
    },
    /// Another disc of the set found in the music folder (or none).
    JoinOffer {
        sid: u64,
        offer: Option<JoinOffer>,
    },
    /// An album in the music folder made from this very CD (or none).
    AlreadyHere {
        sid: u64,
        album: Option<sloppy_library::index::AlbumWithDisc>,
    },
    Cover {
        sid: u64,
        cover: Option<Cover>,
        thumb: Option<PathBuf>,
        /// Chosen by the user ("Change cover"): later automatic finds
        /// do not replace it.
        picked: bool,
    },
    /// Covers listed for "Change cover".
    CoverChoices {
        sid: u64,
        title: String,
        choices: Vec<sloppy_core_api::CoverChoice>,
        listed: Vec<sloppy_art::Choice>,
    },
    Progress {
        sid: u64,
        line: ProgressLine,
    },
    Offset {
        sid: u64,
        /// The drive list, when it was fetched for this.
        list: Option<DriveList>,
        /// It was to be fetched but could not be.
        list_failed: bool,
        result: Result<OffsetFound, RipError>,
    },
    Ripped {
        sid: u64,
        again: bool,
        result: Result<RipOutcome, RipError>,
    },
    /// The second opinion on the rip's unconfirmed tracks.
    Checked {
        sid: u64,
        lookups: Option<Arc<Lookups>>,
        opinions: BTreeMap<u32, TrackOpinion>,
        /// Passed on to `after_rip`.
        regain: bool,
    },
    /// Album gain measured again after some tracks were ripped again.
    Regained {
        sid: u64,
        result: Result<(), String>,
    },
    Finished {
        sid: u64,
        result: Result<pipeline::Finished, String>,
    },
    Fallback {
        sid: u64,
        names: Option<FoundNames>,
    },
    Waiting {
        id: String,
        update: WaitingUpdate,
    },
    RetryDone,
    /// An eject or a tray close finished (or failed): look at the drives
    /// now. Holds the drive whose tray the app opened.
    Ejected(Option<String>),
    /// What the drives answered (asked off the actor, see `poll_drives`).
    Polled(Box<DriveSnapshot>),
}

/// One look at the drives: their list, the disc in each (`None`: empty),
/// and the tray of each empty drive with nothing running.
struct DriveSnapshot {
    drives: Vec<sloppy_rip::Drive>,
    keys: HashMap<String, Option<u64>>,
    trays: HashMap<String, Tray>,
}

enum WaitingUpdate {
    /// Filed into the music folder (as this release, if MusicBrainz knew
    /// it), with the songs whose lyrics need downloading later (offline).
    Filed(Option<String>, Vec<PathBuf>),
    Still {
        status: String,
        needs_you: bool,
    },
}

/// The album's name while it is being looked up.
const LOOKING_UP_ALBUM: &str = "Looking up the album...";
/// The album's name when no database knows it.
const UNKNOWN_ALBUM: &str = "Unknown Album";

enum Lookup {
    Pending,
    /// The best fit (or the user's choice); other candidates are kept for
    /// "Change release".
    Found(Box<Identified>),
    /// MusicBrainz does not know the CD.
    NotFound,
    /// No internet (or MusicBrainz unreachable): the rip waits.
    Offline,
    /// MusicBrainz kept answering "busy": looked up again shortly.
    Busy,
    Failed,
}

#[derive(Default)]
enum Run {
    #[default]
    Idle,
    Reading,
    Measuring(CancellationToken),
    Ripping(CancellationToken),
    /// Album gain being measured again.
    Measuring2,
    /// The rip being checked against other pressings and the CUETools
    /// database (`second_opinion`).
    Checking,
    Finishing,
}

/// Files of a finished cyanrip run, in staging.
struct Ripped {
    disc_dir: PathBuf,
    files: Vec<(u32, PathBuf)>,
    log: Option<PathBuf>,
    cue: Option<PathBuf>,
}

/// Tracks a rip finished before it ended early, kept in the session's
/// `root` for the next rip of the same CD.
struct Partial {
    ripped: Ripped,
    verdicts: BTreeMap<u32, TrackState>,
    disc_id: Option<String>,
    /// The drive did disconnect: kept (else dropped once `DROPPED_WINDOW`
    /// passes, as a failed rip always was).
    kept: bool,
}

struct Session {
    sid: u64,
    /// The drive the disc is in (`None` for a waiting album opened later).
    drive: Option<String>,
    /// Set when this session is a waiting album.
    waiting_id: Option<String>,
    /// The user asked for the tracks to be read again: the next rip uses
    /// the most careful reading, whatever the setting.
    most_careful: bool,
    disc: DiscInfo,
    selected: BTreeSet<u32>,
    lookup: Lookup,
    /// Names typed by the user, or found in a CD stub or GnuDB.
    own_names: Option<FoundNames>,
    /// Looking in the other CD databases (MusicBrainz knows no release).
    fallback_pending: bool,
    cover: Option<Cover>,
    thumb: Option<PathBuf>,
    /// The cover was chosen by the user.
    cover_picked: bool,
    /// What "Change cover" last listed (`CoverPick::Listed` ids).
    cover_choices: Vec<sloppy_art::Choice>,
    states: BTreeMap<u32, TrackState>,
    /// `<music>/.sloppy-staging/<name>`.
    root: Option<PathBuf>,
    run: Run,
    ripped: Option<Ripped>,
    /// "Keep anyway" was chosen for possible errors.
    keep_errors: bool,
    /// A rip that starts once the drive's offset is measured.
    pending_rip: Option<(RipRequest, bool)>,
    /// Waits for another drive's album to be filed first (albums are
    /// filed one at a time, so "already in your music" stays true).
    queued_finish: bool,
    /// Answer to "already in the library": replace (true) or skip.
    replace: Option<bool>,
    /// The rip running is the fast first read (`-P 0`); tracks AccurateRip
    /// does not confirm are read again carefully on their own.
    fast_pass: bool,
    /// Read errors cyanrip counted for each track of the rip running (or
    /// last run).
    read_errors: BTreeMap<u32, u32>,
    /// The rip's present files had their second opinion.
    checked: bool,
    /// The databases' entries for this CD, once looked up.
    lookups: Option<Arc<Lookups>>,
    /// When the album was last looked up (a failed lookup is tried again).
    looked_up_at: Option<Instant>,
    /// The user picked the release ("Change release"): another disc of a
    /// set never changes it.
    user_chose: bool,
    /// Another disc of the set is in the music folder as another album.
    join_offer: Option<JoinOffer>,
    /// The offer was answered (yes or no): not shown again for this disc.
    join_answered: bool,
    /// An album in the music folder made from this very CD (by disc ID).
    already: Option<sloppy_library::index::AlbumWithDisc>,
    /// When the rip's progress last changed.
    moved_at: Option<Instant>,
    /// No progress for `stuck_after`.
    stuck: bool,
    /// When the last rip failed (a drive vanishing just after is the cause).
    failed_at: Option<Instant>,
    /// The drive disconnected during the rip; the session waits for it.
    dropped: bool,
    /// The drive disconnected during the last rip and is back.
    dropped_before: bool,
    /// When the drive disconnected during the rip still running.
    dropped_at: Option<Instant>,
    /// Tracks finished before the drive disconnected.
    partial: Option<Partial>,
    /// The folder the rip running writes to (`root`, or one inside it).
    rip_dir: Option<PathBuf>,
    stage: CdStage,
    status: String,
    problem: Option<String>,
    summary: Option<String>,
}

impl Session {
    fn new(sid: u64, drive: Option<String>) -> Self {
        Self {
            sid,
            drive,
            waiting_id: None,
            most_careful: false,
            disc: DiscInfo::default(),
            selected: BTreeSet::new(),
            lookup: Lookup::Pending,
            own_names: None,
            fallback_pending: false,
            cover: None,
            thumb: None,
            cover_picked: false,
            cover_choices: Vec::new(),
            states: BTreeMap::new(),
            root: None,
            run: Run::Idle,
            ripped: None,
            keep_errors: false,
            pending_rip: None,
            queued_finish: false,
            replace: None,
            fast_pass: false,
            read_errors: BTreeMap::new(),
            checked: false,
            lookups: None,
            looked_up_at: None,
            user_chose: false,
            join_offer: None,
            join_answered: false,
            already: None,
            moved_at: None,
            stuck: false,
            failed_at: None,
            dropped: false,
            dropped_before: false,
            dropped_at: None,
            partial: None,
            rip_dir: None,
            stage: CdStage::Reading,
            status: String::new(),
            problem: None,
            summary: None,
        }
    }

    /// The drive disconnected: nothing to rip until it is back.
    fn waiting_for_drive(&mut self) {
        if matches!(self.run, Run::Measuring(_) | Run::Ripping(_)) {
            return;
        }
        self.problem = None;
        if self.stage != CdStage::Asking {
            self.stage = CdStage::NoDisc;
            self.status = "Waiting for the drive to come back...".into();
        }
    }

    /// Kept tracks show how they were ripped; the others are to do.
    fn show_kept(&mut self) {
        let Some(p) = self.partial.as_ref().filter(|p| p.kept) else {
            return;
        };
        for (n, st) in &p.verdicts {
            if self.states.contains_key(n) {
                self.states.insert(*n, *st);
            }
        }
    }

    /// Work is under way or ripped files wait for an answer: a new disc
    /// must not replace this session.
    fn busy(&self) -> bool {
        !matches!(self.run, Run::Idle | Run::Reading) || self.ripped.is_some()
    }

    fn cancel(&self) {
        if let Run::Measuring(c) | Run::Ripping(c) = &self.run {
            c.cancel();
        }
    }

    /// The tracks to ask about: those AccurateRip disagrees with, and
    /// those that read the same twice when other tracks of the CD did
    /// match (the pressing is known, so a scratch that reads the same each
    /// time is as likely as an unknown pressing).
    fn possible_errors(&self) -> Vec<u32> {
        let known = self.pressing_known();
        self.states
            .iter()
            .filter(|(_, s)| {
                **s == TrackState::PossibleErrors || (known && **s == TrackState::SameTwice)
            })
            .map(|(n, _)| *n)
            .collect()
    }

    /// Some track of the CD matched other people's rips.
    fn pressing_known(&self) -> bool {
        self.states
            .values()
            .any(|s| matches!(s, TrackState::Verified | TrackState::VerifiedElsewhere))
    }

    /// The asked-about tracks that read the same twice.
    fn same_twice_asked(&self) -> Vec<u32> {
        if !self.pressing_known() {
            return Vec::new();
        }
        self.states
            .iter()
            .filter(|(_, s)| **s == TrackState::SameTwice)
            .map(|(n, _)| *n)
            .collect()
    }

    fn identified(&self) -> Option<&Identified> {
        match &self.lookup {
            Lookup::Found(i) => Some(i),
            _ => None,
        }
    }

    /// Where the session lives in `Cd::sessions`.
    fn key(&self) -> String {
        match (&self.drive, &self.waiting_id) {
            (_, Some(id)) => waiting_key(id),
            (Some(d), None) => d.clone(),
            (None, None) => String::new(),
        }
    }

    /// Kept when its disc is taken out: the user still has to read it.
    /// A disc that could not be read is forgotten with the disc.
    fn keep_when_empty(&self) -> bool {
        self.busy()
            || self.stage == CdStage::Done
            || (self.problem.is_some() && self.stage != CdStage::NoDisc)
    }

    /// The album is not known to be unknown: the lookup is running, or it
    /// failed (offline, MusicBrainz busy) and is tried again by itself.
    fn album_pending(&self) -> bool {
        matches!(
            self.lookup,
            Lookup::Pending | Lookup::Offline | Lookup::Busy | Lookup::Failed
        ) || self.fallback_pending
    }

    fn album_name(&self) -> String {
        match (&self.own_names, self.identified()) {
            (Some(n), _) => n.album.clone(),
            (None, Some(i)) => i.release.title.clone(),
            (None, None) if self.stage == CdStage::Reading => "Reading...".into(),
            (None, None) if self.album_pending() => LOOKING_UP_ALBUM.into(),
            (None, None) => UNKNOWN_ALBUM.into(),
        }
    }

    /// The short state shown on the drive's tab.
    /// How much of the chosen tracks is ripped, 0 to 100.
    fn rip_percent(&self) -> u8 {
        let total = self
            .states
            .values()
            .filter(|st| **st != TrackState::Idle)
            .count()
            .max(1);
        let done: f32 = self
            .states
            .values()
            .map(|st| match st {
                TrackState::Ripping(p) => p / 100.0,
                TrackState::Idle | TrackState::Queued => 0.0,
                _ => 1.0,
            })
            .sum();
        #[allow(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss
        )]
        let percent = (done / total as f32 * 100.0).round().clamp(0.0, 100.0) as u8;
        percent
    }

    /// The red card: a disconnected drive, or a rip that stopped moving.
    fn warning(&self) -> Option<String> {
        let kept = self
            .partial
            .as_ref()
            .filter(|p| p.kept)
            .map(|p| match p.ripped.files.len() {
                1 => "1 track".to_string(),
                n => format!("{n} tracks"),
            });
        if self.dropped {
            Some(kept.map_or_else(
                || DROPPED_TEXT.into(),
                |k| DROPPED_KEPT_TEXT.replace("{kept}", &k),
            ))
        } else if self.dropped_before && self.stage == CdStage::Ready {
            Some(kept.map_or_else(
                || DROPPED_BEFORE_TEXT.into(),
                |k| DROPPED_BEFORE_KEPT_TEXT.replace("{kept}", &k),
            ))
        } else {
            self.stuck_text()
        }
    }

    /// The warning for a rip that has stopped moving.
    fn stuck_text(&self) -> Option<String> {
        if !self.stuck || !matches!(self.run, Run::Ripping(_)) {
            return None;
        }
        let track = self
            .states
            .iter()
            .find(|(_, st)| matches!(st, TrackState::Ripping(p) if *p < 100.0))
            .map_or_else(|| "The rip".to_string(), |(n, _)| format!("Track {n}"));
        Some(format!(
            "{track} has not moved for a few minutes. The disc may be scratched \
             or dirty: the drive keeps reading the bad spot again, which can take \
             a very long time (sometimes it gets through). You can let it keep \
             trying, or press Stop, wipe the disc from the middle outwards and \
             rip it again."
        ))
    }

    fn short_state(&self) -> String {
        match self.stage {
            CdStage::Reading => "Reading".into(),
            CdStage::Ready => "Ready to rip".into(),
            CdStage::Measuring => "Measuring the drive".into(),
            CdStage::Ripping if self.stuck => format!("Stuck at {}%", self.rip_percent()),
            CdStage::Ripping => format!("Ripping {}%", self.rip_percent()),
            CdStage::Asking => "Needs you".into(),
            CdStage::Finishing => "Finishing".into(),
            CdStage::Done if self.problem.is_some() => "Problem".into(),
            CdStage::Done => "Done".into(),
            CdStage::NoDisc if self.problem.is_some() => "Problem".into(),
            CdStage::NoDisc | CdStage::NoDrive => "Empty".into(),
        }
    }
}

fn waiting_key(id: &str) -> String {
    format!("waiting:{id}")
}

struct WaitingEntry {
    dir: PathBuf,
    ripped: String,
    status: String,
    needs_you: bool,
    /// Some ripped file is unusable: never tried again; the user rips the
    /// CD again and removes this rip.
    damaged: bool,
}

struct Cd<R, T: Transport, S> {
    ripper: Arc<R>,
    client: Client<T>,
    sensor: Arc<S>,
    stuck_after: Duration,
    settings: Settings,
    thumbs: PathBuf,
    /// The library index, read for the releases already in the music folder.
    library_db: PathBuf,
    /// Releases filed since the app started (the index may not have them
    /// yet).
    filed_releases: BTreeSet<String>,
    sink: Arc<dyn EventSink>,
    core: mpsc::UnboundedSender<Internal>,
    tx: mpsc::UnboundedSender<Msg>,
    view: CdView,
    /// Progress changed since the last screen update.
    dirty: bool,
    /// Last media key per drive (`None`: empty).
    keys: HashMap<String, Option<u64>>,
    /// The session shown: a drive path or `waiting:<id>`.
    drive: Option<String>,
    next_sid: u64,
    /// The session being worked on (taken out of `sessions` by `enter`).
    s: Option<Session>,
    /// Key of the session in `s`.
    cur: Option<String>,
    /// One session per drive with a disc, and per waiting album opened.
    sessions: BTreeMap<String, Session>,
    waiting: BTreeMap<String, WaitingEntry>,
    retry_running: bool,
    last_retry: Option<Instant>,
    /// Ticks left of looking at the drives every tick (after an eject).
    quick_polls: u32,
    /// Each drive's name as last seen (an unplugged drive keeps its name
    /// while its album is finished).
    drive_names: HashMap<String, String>,
    /// Empty drives whose tray is open.
    trays_open: HashSet<String>,
    /// Trays the app opened, and when (for drives that cannot be asked).
    opened: HashMap<String, Instant>,
    /// Drives whose tray just closed, still finding out whether a CD is
    /// in (since when).
    checking: HashMap<String, Instant>,
    /// A look at the drives is under way (since when).
    polling: Option<Instant>,
    /// Look again as soon as the one under way answers.
    poll_again: bool,
    /// The drives have answered at least once (the first screen waits).
    polled_once: bool,
    /// AccurateRip's drive offset list, if fetched now or before.
    drive_list: Option<Arc<DriveList>>,
    /// Where the list is kept.
    drive_list_path: PathBuf,
    /// The list was fetched (or is being fetched) in this run.
    drive_list_fetched: bool,
}

/// Remove the CD screen's thumbnails left by an earlier run (only the JPEGs
/// the app makes in its own `thumbs/cd` folder; nothing else is touched).
pub(crate) fn clear_thumbnails(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let path = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        let ours = name.ends_with(".jpg") || name.ends_with(".jpg.tmp");
        if ours
            && e.file_type().is_ok_and(|t| t.is_file())
            && let Err(err) = std::fs::remove_file(&path)
        {
            tracing::debug!(error = %err, path = %path.display(), "old CD thumbnail");
        }
    }
}

fn year_of(date: Option<&str>) -> Option<i32> {
    date.and_then(|d| d.get(..4)).and_then(|y| y.parse().ok())
}

/// Each ripped track's verdict, from the rip's log.
fn verdicts_of(outcome: &RipOutcome) -> BTreeMap<u32, TrackState> {
    outcome
        .files
        .iter()
        .map(|(n, _)| {
            let st = outcome
                .log
                .disc
                .tracks
                .iter()
                .find(|t| t.number == *n)
                .map_or(TrackState::Ripped, |t| track_state(t.verification));
            (*n, st)
        })
        .collect()
}

/// Only the tracks of a salvaged rip whose FLAC opens and is as long as the
/// log says (a file cut short by the crash is read again).
fn complete_tracks(mut outcome: RipOutcome) -> RipOutcome {
    let tracks = outcome.log.disc.tracks.clone();
    outcome.files.retain(|(n, f)| {
        let Ok(ms) = sloppy_tags::duration_ms(f) else {
            return false;
        };
        let want = tracks
            .iter()
            .find(|t| t.number == *n)
            .and_then(|t| t.samples)
            .map(|samples| samples * 1000 / 44_100);
        want.is_none_or(|w| ms.abs_diff(w) <= 1000)
    });
    outcome
}

/// FLACs in `disc_dir` that are not `keep` (the track cut off).
fn remove_unfinished(disc_dir: &Path, keep: &[(u32, PathBuf)]) {
    let Ok(entries) = std::fs::read_dir(disc_dir) else {
        return;
    };
    for e in entries.flatten() {
        let path = e.path();
        let flac = path
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case("flac"));
        if flac && !keep.iter().any(|(_, k)| k == &path) {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Tracks of a later cyanrip run join those kept: moved into the kept
/// folder (a waiting album is read back from one folder), log appended.
fn absorb(p: &mut Partial, outcome: RipOutcome) {
    let verdicts = verdicts_of(&outcome);
    for (n, f) in outcome.files {
        let Some(name) = f.file_name() else { continue };
        let target = p.ripped.disc_dir.join(name);
        if let Err(e) = std::fs::rename(&f, &target) {
            tracing::warn!(error = %e, "a ripped track could not be moved to the others");
            continue;
        }
        p.ripped.files.retain(|(m, _)| *m != n);
        p.ripped.files.push((n, target));
        p.verdicts
            .insert(n, verdicts.get(&n).copied().unwrap_or(TrackState::Ripped));
    }
    p.ripped.files.sort_by_key(|(n, _)| *n);
    if let (Some(log), Ok(text)) = (&p.ripped.log, std::fs::read(&outcome.log_file)) {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(log) {
            let _ = f.write_all(b"\n\n");
            let _ = f.write_all(&text);
        }
    }
}

fn track_state(v: Verification) -> TrackState {
    match v {
        Verification::Verified { .. } | Verification::PartlyVerified { .. } => TrackState::Verified,
        Verification::NotMatched => TrackState::PossibleErrors,
        Verification::NotInDatabase => TrackState::NotInDatabase,
        Verification::Disabled | Verification::Unknown => TrackState::Ripped,
    }
}

/// Plain words for a failed read or rip.
fn rip_problem(e: &RipError) -> String {
    match e {
        RipError::Tool(_) => format!(
            "The CD reader (cyanrip) could not be started. Copy the diagnostics and report the problem at {ISSUES_URL}."
        ),
        RipError::Problem(Problem::CannotOpenDrive(_)) => {
            "The drive could not be opened. Check the CD is in properly and no other program is using the drive."
                .into()
        }
        RipError::Problem(Problem::MediaChanged) => {
            "The CD was taken out or changed while it was being read.".into()
        }
        RipError::Incomplete { missing, .. } => format!(
            "{} could not be read. The CD may be dirty or scratched: clean it and try again.",
            tracks_text(missing)
        ),
        RipError::Staging { .. } => {
            "There is no room for the rip in the music folder, or it cannot be written to.".into()
        }
        _ => "The CD could not be read. Take it out, put it back and try again.".into(),
    }
}

fn tracks_text(tracks: &[u32]) -> String {
    let list: Vec<String> = tracks.iter().map(u32::to_string).collect();
    match list.len() {
        0 => "No track".into(),
        1 => format!("Track {}", list[0]),
        _ => format!("Tracks {}", list.join(", ")),
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// "7 Dec, 14:05"-style text for a waiting album (from its folder time).
fn ripped_text(dir: &Path) -> String {
    let secs = std::fs::metadata(dir)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs());
    match secs {
        Some(s) => {
            let days_ago = (now_secs().saturating_sub(s)) / 86_400;
            match days_ago {
                0 => "ripped today".into(),
                1 => "ripped yesterday".into(),
                n => format!("ripped {n} days ago"),
            }
        }
        None => String::new(),
    }
}

/// The finished cyanrip folder inside a staging root (`disc/` or the root).
fn disc_dir_of(root: &Path) -> Option<PathBuf> {
    [root.join("disc"), root.to_path_buf()]
        .into_iter()
        .find(|d| d.join("rip.log").is_file())
}

/// Read a waiting rip back from its staging root.
fn load_ripped(root: &Path) -> Option<(DiscInfo, Ripped, BTreeMap<u32, TrackState>)> {
    let disc_dir = disc_dir_of(root)?;
    let log_text = std::fs::read(disc_dir.join("rip.log")).ok()?;
    let log = sloppy_rip::parse::parse_report(&String::from_utf8_lossy(&log_text));
    let files = pipeline::staged_tracks(&disc_dir).ok()?;
    if files.is_empty() {
        return None;
    }
    let elsewhere = second_opinion::confirmed_in_log(&String::from_utf8_lossy(&log_text));
    let states = log
        .disc
        .tracks
        .iter()
        .filter(|t| files.iter().any(|(n, _)| *n == t.number))
        .map(|t| {
            let st = track_state(t.verification);
            if st != TrackState::Verified && elsewhere.contains(&t.number) {
                (t.number, TrackState::VerifiedElsewhere)
            } else {
                (t.number, st)
            }
        })
        .collect();
    let cue = Some(disc_dir.join("rip.cue")).filter(|p| p.is_file());
    Some((
        log.disc,
        Ripped {
            log: Some(disc_dir.join("rip.log")),
            cue,
            files,
            disc_dir,
        },
        states,
    ))
}

impl<R, T, S> Cd<R, T, S>
where
    R: Ripper + 'static,
    T: Transport,
    S: DiscSensor,
{
    async fn run(
        mut self,
        mut rx: mpsc::UnboundedReceiver<Command>,
        mut mrx: mpsc::UnboundedReceiver<Msg>,
    ) {
        self.load_waiting();
        // The first screen goes out once the drives have answered
        // (`polled`), so it never shows "no drive" for a moment.
        self.poll_drives();
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut ticks = 0u32;
        loop {
            tokio::select! {
                command = rx.recv() => {
                    let Some(command) = command else { break };
                    if command == Command::Shutdown {
                        break;
                    }
                    self.dispatch(command);
                    self.publish();
                }
                Some(msg) = mrx.recv() => {
                    let progress = matches!(msg, Msg::Progress { .. });
                    let polled = matches!(msg, Msg::Polled(_));
                    self.route(msg);
                    if progress {
                        self.dirty = true;
                    } else if !polled || self.dirty {
                        // A poll sets `dirty` only when something changed.
                        self.publish();
                    }
                }
                _ = tick.tick() => {
                    ticks = ticks.wrapping_add(1);
                    let quick = self.quick_polls > 0;
                    self.quick_polls = self.quick_polls.saturating_sub(1);
                    let slow = ticks.is_multiple_of(POLL_TICKS);
                    if quick || slow {
                        self.poll_drives();
                        if slow {
                            let before = self.view_key();
                            self.maybe_retry();
                            self.retry_lookups();
                            if before != self.view_key() {
                                self.dirty = true;
                            }
                        }
                    }
                    if self.check_slow_poll() {
                        self.dirty = true;
                    }
                    if self.check_stuck() {
                        self.dirty = true;
                    }
                    if self.dirty {
                        self.publish();
                    }
                }
            }
        }
        for s in self.sessions.values() {
            s.cancel();
        }
    }

    /// A drive that vanished while ripping (or just after its rip failed)
    /// disconnected: say so, instead of blaming the disc, and wait for it.
    fn check_dropped(&mut self, drives: &[sloppy_rip::Drive]) {
        self.leave();
        let mut discard = Vec::new();
        for (k, s) in &mut self.sessions {
            // A failed rip's tracks wait `DROPPED_WINDOW` for a disconnect.
            let expired = s.partial.as_ref().is_some_and(|p| !p.kept)
                && !s.failed_at.is_some_and(|t| t.elapsed() < DROPPED_WINDOW)
                && matches!(s.run, Run::Idle);
            if expired && !s.dropped {
                s.partial = None;
                discard.extend(s.root.take());
            }
            if s.dropped
                && let Run::Ripping(c) = &s.run
                && s.dropped_at.is_some_and(|t| t.elapsed() >= DROP_GRACE)
            {
                tracing::warn!(drive = %k, "the rip did not end after the drive disconnected; stopping it");
                c.cancel();
            }
            let gone = s.drive.is_some() && !drives.iter().any(|d| &d.path == k);
            let ripping = matches!(s.run, Run::Measuring(_) | Run::Ripping(_));
            let just_failed = s.failed_at.is_some_and(|t| t.elapsed() < DROPPED_WINDOW);
            if !gone && s.dropped && !ripping {
                // Back: its disc is read again (see `read_disc`).
                s.dropped = false;
                s.dropped_before = true;
                continue;
            }
            if gone && !s.dropped && (ripping || just_failed) {
                tracing::warn!(drive = %k, "the drive disconnected during the rip");
                s.dropped = true;
                s.dropped_at = Some(Instant::now());
                // cyanrip ends by itself (its finished tracks are kept, see
                // `ripped`); it is stopped only if it does not
                // (`DROP_GRACE`). An offset measurement has nothing to keep.
                if matches!(s.run, Run::Measuring(_)) {
                    s.cancel();
                }
                if !ripping {
                    if let Some(p) = s.partial.as_mut() {
                        p.kept = true;
                    }
                    s.show_kept();
                    s.problem = None;
                    s.waiting_for_drive();
                }
            }
        }
        for d in discard {
            self.discard_dir(&d);
        }
    }

    /// Mark rips whose progress has not moved for `stuck_after`. True when
    /// one became stuck.
    fn check_stuck(&mut self) -> bool {
        self.leave();
        let mut changed = false;
        for s in self.sessions.values_mut() {
            let late = matches!(s.run, Run::Ripping(_))
                && s.moved_at
                    .is_some_and(|at| at.elapsed() >= self.stuck_after);
            if late && !s.stuck {
                s.stuck = true;
                changed = true;
                tracing::warn!(drive = ?s.drive, "the rip has not moved for a while");
            }
        }
        changed
    }

    /// Cheap summary of what polling may change.
    fn view_key(&self) -> (Option<String>, Vec<Option<u64>>, Vec<u64>, Vec<String>) {
        let mut trays: Vec<String> = self
            .trays_open
            .iter()
            .cloned()
            .chain(self.checking.keys().map(|k| format!("checking:{k}")))
            .collect();
        trays.sort();
        (
            self.drive.clone(),
            self.keys.values().copied().collect(),
            self.sessions.values().map(|s| s.sid).collect(),
            trays,
        )
    }

    // ---- sessions -----------------------------------------------------

    /// Work on the session under `key` (it may not exist yet). Every
    /// method below works on `self.s`; `leave` puts it back.
    fn enter(&mut self, key: &str) {
        self.leave();
        self.s = self.sessions.remove(key);
        self.cur = Some(key.to_string());
    }

    fn leave(&mut self) {
        let key = self.cur.take();
        if let Some(s) = self.s.take() {
            let key = key.filter(|k| !k.is_empty()).unwrap_or_else(|| s.key());
            self.sessions.insert(key, s);
        }
    }

    fn session_of(&self, sid: u64) -> Option<String> {
        self.sessions
            .iter()
            .find(|(_, s)| s.sid == sid)
            .map(|(k, _)| k.clone())
    }

    /// A command: for the screen, or for the session shown.
    fn dispatch(&mut self, command: Command) {
        match command {
            Command::ReadCd { drive } => {
                if let Some(d) = drive {
                    self.drive = Some(d);
                }
                let Some(d) = self.drive.clone() else { return };
                if !self.sessions.contains_key(&d) && self.has_disc(&d) {
                    self.enter(&d);
                    self.read_disc(d);
                    self.leave();
                }
            }
            Command::RetryWaiting => {
                self.last_retry = None;
                self.maybe_retry();
            }
            Command::OpenWaiting(id) => self.open_waiting(&id),
            Command::RemoveWaiting(id) => self.remove_waiting(&id),
            Command::UseCdCover { session, cover } => match self.session_of(session) {
                Some(key) => {
                    self.enter(&key);
                    self.use_cover(cover);
                    self.leave();
                }
                None => self.sink.send(Event::Notice(
                    "That CD is no longer here, so the cover you picked was not used.".into(),
                )),
            },
            Command::SetSetting(change) => {
                if options::apply(&mut self.settings, &change).is_ok()
                    && matches!(change, sloppy_core_api::Setting::MusicFolder(_))
                {
                    // Albums waiting in the old folder's staging stay there.
                    self.waiting.clear();
                    self.load_waiting();
                }
            }
            other => {
                let Some(key) = self.drive.clone() else {
                    return;
                };
                self.enter(&key);
                self.command(other);
                self.leave();
            }
        }
    }

    /// A result: for the session that started the work.
    fn route(&mut self, msg: Msg) {
        let sid = match &msg {
            Msg::DiscRead { sid, .. }
            | Msg::Lookup { sid, .. }
            | Msg::JoinOffer { sid, .. }
            | Msg::AlreadyHere { sid, .. }
            | Msg::Cover { sid, .. }
            | Msg::CoverChoices { sid, .. }
            | Msg::Progress { sid, .. }
            | Msg::Offset { sid, .. }
            | Msg::Ripped { sid, .. }
            | Msg::Regained { sid, .. }
            | Msg::Checked { sid, .. }
            | Msg::Finished { sid, .. }
            | Msg::Fallback { sid, .. } => Some(*sid),
            Msg::Waiting { .. } | Msg::RetryDone | Msg::Ejected(_) | Msg::Polled(_) => None,
        };
        let finished = matches!(msg, Msg::Finished { .. });
        let lookup = matches!(msg, Msg::Lookup { .. });
        match sid.and_then(|sid| self.session_of(sid)) {
            Some(key) => {
                self.enter(&key);
                self.message(msg);
                self.leave();
                if lookup {
                    self.align_siblings();
                }
            }
            None => self.message(msg),
        }
        if finished {
            let queued: Vec<String> = self
                .sessions
                .iter()
                .filter(|(_, s)| s.queued_finish)
                .map(|(k, _)| k.clone())
                .collect();
            for key in queued {
                self.enter(&key);
                self.try_finish();
                self.leave();
            }
        }
    }

    /// A disc was in `drive` at the last look (the drives are never asked
    /// on the actor: see `poll_drives`).
    fn has_disc(&self, drive: &str) -> bool {
        self.keys.get(drive).copied().flatten().is_some()
    }

    fn music_folder(&self) -> Option<PathBuf> {
        self.settings.general.music_folder().filter(|p| p.is_dir())
    }

    fn staging(&self) -> Option<PathBuf> {
        self.music_folder().map(|m| m.join(STAGING_DIR))
    }

    // ---- drives -------------------------------------------------------

    /// Ask the drives, off the actor: a drive getting a disc ready can take
    /// many seconds to answer (20 s on Windows, found in testing), and the
    /// screen must keep moving meanwhile. One look at a time; the answer
    /// comes back as `Msg::Polled`.
    fn poll_drives(&mut self) {
        if self.polling.is_some() {
            self.poll_again = true;
            return;
        }
        self.polling = Some(Instant::now());
        // Only drives with no disc and nothing running are asked about
        // their tray (the query opens the drive).
        let busy: HashSet<String> = self
            .sessions
            .iter()
            .filter(|(_, s)| s.busy())
            .map(|(k, _)| k.clone())
            .chain(self.s.as_ref().filter(|s| s.busy()).map(Session::key))
            .collect();
        let sensor = Arc::clone(&self.sensor);
        let tx = self.tx.clone();
        tokio::task::spawn_blocking(move || {
            let drives = sensor.drives();
            let mut keys = HashMap::new();
            let mut trays = HashMap::new();
            for d in &drives {
                let key = sensor.media_key(&d.path);
                if key.is_none() && !busy.contains(&d.path) {
                    trays.insert(d.path.clone(), sensor.tray(&d.path));
                }
                keys.insert(d.path.clone(), key);
            }
            let snapshot = DriveSnapshot {
                drives,
                keys,
                trays,
            };
            let _ = tx.send(Msg::Polled(Box::new(snapshot)));
        });
    }

    /// The look at the drives is taking long: a drive is getting a disc
    /// ready, so an open tray shown has closed. True when the screen changed.
    fn check_slow_poll(&mut self) -> bool {
        let slow = self.polling.is_some_and(|at| at.elapsed() >= SLOW_POLL);
        if !slow || self.trays_open.is_empty() {
            return false;
        }
        let now = Instant::now();
        for d in self.trays_open.drain() {
            self.opened.remove(&d);
            self.checking.entry(d).or_insert(now);
        }
        true
    }

    /// The drives answered (`poll_drives`).
    fn polled(&mut self, snapshot: DriveSnapshot) {
        self.polling = None;
        let before = self.view_key();
        self.apply_poll(snapshot);
        let first = !std::mem::replace(&mut self.polled_once, true);
        if first || before != self.view_key() {
            self.dirty = true;
        }
        if std::mem::take(&mut self.poll_again) {
            self.poll_drives();
        }
    }

    fn apply_poll(&mut self, snapshot: DriveSnapshot) {
        let DriveSnapshot {
            drives,
            keys,
            trays,
        } = snapshot;
        let mut inserted = Vec::new();
        for d in &drives {
            let key = keys.get(&d.path).copied().flatten();
            if key.is_some() && self.keys.get(&d.path) != Some(&key) {
                inserted.push(d.path.clone());
            }
        }
        self.keys = keys;
        for d in &drives {
            self.drive_names.insert(d.path.clone(), d.describe());
        }
        self.check_dropped(&drives);
        self.check_trays(&drives, &trays);
        self.view.drives = drives
            .iter()
            .map(|d| CdDrive {
                path: d.path.clone(),
                name: d.describe(),
                ..CdDrive::default()
            })
            .collect();

        // Every drive is read as soon as a disc is in it (also at start),
        // so switching drives shows the disc straight away.
        for d in &drives {
            let has_disc = self.keys.get(&d.path).copied().flatten().is_some();
            let session = self.sessions.get(&d.path);
            if inserted.contains(&d.path) && !session.is_some_and(Session::busy) {
                self.enter(&d.path);
                self.read_disc(d.path.clone());
                self.leave();
            } else if !has_disc && session.is_some_and(|s| !s.keep_when_empty()) {
                let s = self.sessions.remove(&d.path);
                self.retire(s);
            }
        }
        // Sessions of drives that were unplugged, unless still working
        // (a ripped album is still filed) or showing how it went.
        let gone: Vec<String> = self
            .sessions
            .iter()
            .filter(|(k, s)| {
                s.drive.is_some()
                    && !drives.iter().any(|d| &d.path == *k)
                    && !s.busy()
                    && !s.dropped
                    && s.stage != CdStage::Done
            })
            .map(|(k, _)| k.clone())
            .collect();
        for k in gone {
            let s = self.sessions.remove(&k);
            self.retire(s);
        }

        let shown_ok = self
            .drive
            .as_ref()
            .is_some_and(|p| drives.iter().any(|d| &d.path == p) || self.sessions.contains_key(p));
        let shown_empty = self
            .drive
            .as_ref()
            .is_none_or(|p| !self.sessions.contains_key(p));
        if !shown_ok || (shown_empty && !inserted.is_empty()) {
            // Show a drive with a disc (a newly inserted one first).
            self.drive = inserted
                .first()
                .cloned()
                .or_else(|| {
                    self.sessions
                        .keys()
                        .find(|k| !k.starts_with("waiting:"))
                        .cloned()
                })
                .or_else(|| drives.first().map(|d| d.path.clone()))
                .or_else(|| self.sessions.keys().next().cloned());
        }
    }

    /// Which empty drives have their tray open. Only drives with no disc
    /// and nothing running are asked (the query opens the drive).
    fn check_trays(&mut self, drives: &[sloppy_rip::Drive], trays: &HashMap<String, Tray>) {
        let mut open = HashSet::new();
        for d in drives {
            let has_disc = self.keys.get(&d.path).copied().flatten().is_some();
            if has_disc {
                self.opened.remove(&d.path);
                self.checking.remove(&d.path);
                continue;
            }
            if self.sessions.get(&d.path).is_some_and(Session::busy) {
                continue;
            }
            // Not asked (it was busy when the look started).
            let Some(&tray) = trays.get(&d.path) else {
                continue;
            };
            let was_open = self.trays_open.contains(&d.path);
            let is_open = match tray {
                Tray::Open => {
                    self.checking.remove(&d.path);
                    true
                }
                Tray::Closed => {
                    // The drive says: no disc.
                    self.opened.remove(&d.path);
                    self.checking.remove(&d.path);
                    false
                }
                Tray::Loading => {
                    self.opened.remove(&d.path);
                    self.checking
                        .entry(d.path.clone())
                        .or_insert_with(Instant::now);
                    false
                }
                Tray::Unknown => {
                    let shown = self
                        .opened
                        .get(&d.path)
                        .is_some_and(|at| at.elapsed() < OPENED_SHOWN_FOR);
                    if was_open && !shown {
                        // Remembered open, now not: the drive cannot say
                        // whether a CD went in, so wait a little.
                        self.checking
                            .entry(d.path.clone())
                            .or_insert_with(Instant::now);
                    }
                    shown
                }
            };
            if is_open {
                open.insert(d.path.clone());
            }
        }
        self.opened
            .retain(|p, at| at.elapsed() < OPENED_SHOWN_FOR && drives.iter().any(|d| &d.path == p));
        self.checking
            .retain(|p, at| at.elapsed() < CHECKING_FOR && drives.iter().any(|d| &d.path == p));
        self.trays_open = open;
    }

    /// Close the tray of `drive` (blocking call, off the actor).
    fn close_tray(&mut self, drive: String) {
        self.opened.remove(&drive);
        self.trays_open.remove(&drive);
        self.checking.insert(drive.clone(), Instant::now());
        let sensor = Arc::clone(&self.sensor);
        let sink = Arc::clone(&self.sink);
        let tx = self.tx.clone();
        tokio::task::spawn_blocking(move || {
            if let Err(e) = sensor.close_tray(&drive) {
                tracing::warn!(error = %e, "close tray");
                sink.send(Event::Notice(
                    "The tray did not close by itself. Push it in gently.".into(),
                ));
            }
            let _ = tx.send(Msg::Ejected(None));
        });
    }

    /// Start reading the disc in `drive` (the session entered is replaced).
    fn read_disc(&mut self, drive: String) {
        // A drive back after disconnecting mid-rip keeps the warning.
        let dropped_before = self
            .s
            .as_ref()
            .is_some_and(|s| s.dropped || s.dropped_before);
        if let Some(s) = &self.s {
            s.cancel();
        }
        // Tracks kept from the rip the disconnect interrupted: checked
        // against the disc once it is read (`disc_read`).
        let carried = self.s.as_mut().and_then(|s| {
            let p = s.partial.take().filter(|p| p.kept)?;
            Some((p, s.root.take()?))
        });
        let old = self.s.take();
        self.retire(old);
        self.next_sid += 1;
        let sid = self.next_sid;
        let mut s = Session::new(sid, Some(drive.clone()));
        s.dropped_before = dropped_before;
        if let Some((p, root)) = carried {
            s.partial = Some(p);
            s.root = Some(root);
        }
        s.run = Run::Reading;
        s.status = "Reading the CD...".into();
        self.s = Some(s);
        let ripper = Arc::clone(&self.ripper);
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let mut result = ripper.disc_info(&drive, CancellationToken::new()).await;
            if result.is_err() {
                // A disc just put in may still be spinning up: once more.
                tokio::time::sleep(READ_RETRY).await;
                result = ripper.disc_info(&drive, CancellationToken::new()).await;
            }
            let _ = tx.send(Msg::DiscRead { sid, result });
        });
    }

    // ---- commands -----------------------------------------------------

    fn command(&mut self, command: Command) {
        match command {
            Command::SelectCdTrack { track, selected } => {
                if let Some(s) = self.s.as_mut().filter(|s| s.stage == CdStage::Ready) {
                    if selected {
                        s.selected.insert(track);
                    } else {
                        s.selected.remove(&track);
                    }
                }
            }
            Command::RipCd => {
                let tracks = match &self.s {
                    Some(s) if s.stage == CdStage::Ready && !s.selected.is_empty() => {
                        if s.selected.len() == s.disc.audio_track_count() {
                            Vec::new() // all: no `-l`
                        } else {
                            s.selected.iter().copied().collect()
                        }
                    }
                    _ => return,
                };
                self.start_rip(tracks, false);
            }
            Command::StopRip => {
                if let Some(s) = &mut self.s {
                    s.cancel();
                    s.status = "Stopping...".into();
                }
            }
            Command::ChooseRelease(id) => {
                let Some(s) = self.s.as_mut() else { return };
                s.user_chose = true;
                s.own_names = None;
                s.lookup = Lookup::Pending;
                // A cover the user chose stays.
                if !s.cover_picked {
                    s.cover = None;
                    s.thumb = None;
                }
                if s.stage == CdStage::Ready {
                    s.status = "Looking up the album...".into();
                }
                self.start_lookup(Some(id));
            }
            Command::UseOwnNames { artist, album } => {
                let (artist, album) = (artist.trim().to_string(), album.trim().to_string());
                if artist.is_empty() || album.is_empty() {
                    return;
                }
                if let Some(s) = self.s.as_mut() {
                    s.own_names = Some(FoundNames {
                        artist,
                        album,
                        source: "you",
                        ..FoundNames::default()
                    });
                }
                self.try_finish();
            }
            Command::Answer(answer) => self.answer(answer),
            Command::EjectCd => {
                let Some(s) = self.s.as_mut() else {
                    if let Some(d) = self.drive.clone().filter(|d| !d.starts_with("waiting:")) {
                        self.eject(d);
                    }
                    return;
                };
                if matches!(s.run, Run::Ripping(_) | Run::Measuring(_)) {
                    self.sink.send(Event::Notice(
                        "The CD is being ripped: stop the rip first, then eject it.".into(),
                    ));
                    return;
                }
                if let Some(d) = s.drive.clone() {
                    self.eject(d);
                }
            }
            Command::CloseTray => {
                if let Some(d) = self
                    .drive
                    .clone()
                    .filter(|d| !d.starts_with("waiting:") && self.trays_open.contains(d))
                {
                    self.close_tray(d);
                }
            }
            Command::FindCdCovers => self.find_covers(None),
            Command::SearchCdCovers(text) => self.find_covers(Some(text)),
            // Routed by session in `dispatch`, never to the disc shown.
            Command::UseCdCover { .. } => {}
            // The album itself is moved by the editor (the core sends it
            // there too); here the offer only goes away.
            Command::JoinCdSet { .. } | Command::SkipCdJoin => {
                if let Some(s) = self.s.as_mut() {
                    s.join_offer = None;
                    s.join_answered = true;
                }
            }
            Command::DismissCdResult => {
                let done = self
                    .s
                    .as_ref()
                    .is_some_and(|s| s.stage == CdStage::Done || s.problem.is_some());
                if !done {
                    return;
                }
                let drive = self.s.as_ref().and_then(|s| s.drive.clone());
                let s = self.s.take();
                self.retire(s);
                if let Some(d) = drive.filter(|d| self.has_disc(d)) {
                    self.read_disc(d);
                }
            }
            _ => {}
        }
    }

    /// Open the drive's tray (blocking call, off the actor).
    fn eject(&self, drive: String) {
        let sensor = Arc::clone(&self.sensor);
        let sink = Arc::clone(&self.sink);
        let tx = self.tx.clone();
        tokio::task::spawn_blocking(move || {
            let opened = match sensor.eject(&drive) {
                Ok(()) => Some(drive),
                Err(e) => {
                    tracing::warn!(error = %e, "eject");
                    sink.send(Event::Notice(
                        "The drive did not open. Press the button on the drive.".into(),
                    ));
                    None
                }
            };
            let _ = tx.send(Msg::Ejected(opened));
        });
    }

    fn answer(&mut self, answer: CdAnswer) {
        let Some(s) = self.s.as_mut().filter(|s| s.stage == CdStage::Asking) else {
            return;
        };
        match answer {
            CdAnswer::KeepAnyway => {
                s.keep_errors = true;
                if let Some(root) = &s.root {
                    // Remembered if the album has to wait.
                    let _ = std::fs::write(root.join("keep-errors"), "");
                }
            }
            CdAnswer::RipAgain => {
                let bad = s.possible_errors();
                if s.drive.is_none() {
                    s.status =
                        "Put the CD in a drive and open it from the drive to rip tracks again."
                            .into();
                    return;
                }
                s.most_careful = true;
                self.start_rip(bad, true);
                return;
            }
            CdAnswer::Replace => s.replace = Some(true),
            CdAnswer::Skip => s.replace = Some(false),
        }
        self.try_finish();
    }

    // ---- lookup and cover ---------------------------------------------

    fn start_lookup(&mut self, forced: Option<String>) {
        let Some(s) = self.s.as_mut() else { return };
        s.lookup = Lookup::Pending;
        s.join_offer = None;
        s.looked_up_at = Some(Instant::now());
        let sid = s.sid;
        let disc = s.disc.clone();
        let mb = MusicBrainz::new(self.client.clone());
        let mut prefs = options::preferences(&self.settings);
        prefs.prefer_releases = self.sibling_releases();
        let db = self.library_db.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            prefs.prefer_releases.extend(library_releases(db).await);
            let result = Box::new(pipeline::identify(&mb, &disc, &prefs, forced.as_deref()).await);
            let _ = tx.send(Msg::Lookup { sid, result });
        });
    }

    /// Releases the other discs went to: those chosen in the other drives
    /// (and waiting albums opened), and those filed since the app started.
    /// The music folder's are added by [`library_releases`].
    fn sibling_releases(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .sessions
            .values()
            .filter_map(|s| s.identified().map(|i| i.release.id.clone()))
            .chain(self.filed_releases.iter().cloned())
            .collect();
        ids.sort();
        ids.dedup();
        ids
    }

    /// Discs of one set in different drives go to one release: a disc
    /// whose candidates include a multi-CD release another drive chose
    /// follows it. It never replaces the user's choice or an album being
    /// filed. A disc on a multi-CD release itself only moves to one that
    /// sorts first, so two drives settle on one release, never swap.
    fn align_siblings(&mut self) {
        let leaders: BTreeMap<String, String> = self
            .sessions
            .iter()
            .filter_map(|(k, s)| {
                let i = s.identified()?;
                (pipeline::cd_count(&i.release) > 1).then(|| (i.release.id.clone(), k.clone()))
            })
            .collect();
        if leaders.is_empty() {
            return;
        }
        let moves: Vec<(String, String)> = self
            .sessions
            .iter()
            .filter(|(_, s)| {
                !s.user_chose
                    && s.own_names.is_none()
                    && matches!(
                        s.stage,
                        CdStage::Ready | CdStage::Measuring | CdStage::Ripping
                    )
            })
            .filter_map(|(k, s)| {
                let i = s.identified()?;
                let mine = &i.release.id;
                let on_set = pipeline::cd_count(&i.release) > 1;
                leaders
                    .iter()
                    .filter(|(id, leader)| *leader != k && *id != mine)
                    .filter(|(id, _)| !on_set || id.as_str() < mine.as_str())
                    .find(|(id, _)| i.candidates.iter().any(|c| &c.release_id == *id))
                    .map(|(id, _)| (k.clone(), id.clone()))
            })
            .collect();
        for (k, id) in moves {
            tracing::info!(drive = %k, release = %id, "following the other disc of the set");
            self.enter(&k);
            if let Some(s) = self.s.as_mut() {
                s.lookup = Lookup::Pending;
                if !s.cover_picked {
                    s.cover = None;
                    s.thumb = None;
                }
                if s.stage == CdStage::Ready {
                    s.status = "Looking up the album...".into();
                }
            }
            self.start_lookup(Some(id));
            self.leave();
        }
    }

    fn start_cover(&mut self) {
        let Some(s) = self.s.as_ref() else { return };
        let Some(id) = s.identified() else { return };
        let query = pipeline::art_query(id);
        let sid = s.sid;
        let key = format!("cd-{}", id.release.id);
        let client = self.client.clone();
        let art = options::extras(&self.settings).art;
        let thumbs = self.thumbs.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let cover = sloppy_art::find_cover(&client, &query, &art)
                .await
                .ok()
                .flatten();
            let thumb = match &cover {
                Some(c) => {
                    let bytes = c.bytes.clone();
                    tokio::task::spawn_blocking(move || {
                        let _ = std::fs::create_dir_all(&thumbs);
                        sloppy_library::covers::thumbnail_from_bytes(&bytes, &thumbs, &key)
                    })
                    .await
                    .ok()
                    .flatten()
                }
                None => None,
            };
            let _ = tx.send(Msg::Cover {
                sid,
                cover,
                thumb,
                picked: false,
            });
        });
    }

    /// What the cover services need: the release found, or the names
    /// typed (or found in another CD database).
    fn cover_query(&self) -> Option<sloppy_art::AlbumQuery> {
        let s = self.s.as_ref()?;
        if let Some(id) = s.identified() {
            return Some(pipeline::art_query(id));
        }
        let n = s.own_names.as_ref()?;
        Some(sloppy_art::AlbumQuery {
            artist: n.artist.clone(),
            album: n.album.clone(),
            track_count: u32::try_from(s.disc.audio_track_count()).unwrap_or(0),
            ..sloppy_art::AlbumQuery::default()
        })
    }

    /// "Change cover": list covers for the album on the CD (`search`: for
    /// words the user typed).
    fn find_covers(&mut self, search: Option<String>) {
        let Some(s) = self.s.as_ref() else { return };
        if matches!(s.stage, CdStage::Finishing | CdStage::Done) {
            return;
        }
        let Some(query) = self.cover_query() else {
            self.sink.send(Event::Notice(
                "Choose the album first; then its covers can be found.".into(),
            ));
            return;
        };
        let sid = s.sid;
        let title = s.album_name();
        let client = self.client.clone();
        let art = options::extras(&self.settings).art;
        let dir = self.thumbs.join("choices");
        let sink = Arc::clone(&self.sink);
        let tx = self.tx.clone();
        tokio::spawn(async move {
            sink.send(Event::Working(Some("Looking for covers...".into())));
            // The picker opens even with nothing found: its "picture of
            // my own" button is the only other way to give the CD a cover.
            let found = match &search {
                Some(text) => sloppy_art::search_choices(&client, text, &art).await,
                None => sloppy_art::choices(&client, &query, &art).await,
            };
            let (choices, listed) = match found {
                Err(sloppy_art::ArtError::Offline(_)) => {
                    sink.send(Event::Notice(
                        "No internet: no covers could be looked up. You can use a picture of your own."
                            .into(),
                    ));
                    (Vec::new(), Vec::new())
                }
                Ok(found) => {
                    let (choices, listed) =
                        crate::edit::list_covers(&client, found, &dir, format!("cd{sid}")).await;
                    if choices.is_empty() && search.is_none() {
                        sink.send(Event::Notice(format!(
                            "No covers were found for “{title}”. You can use a picture of your own."
                        )));
                    }
                    (choices, listed)
                }
            };
            let _ = tx.send(Msg::CoverChoices {
                sid,
                title,
                choices,
                listed,
            });
            sink.send(Event::Working(None));
        });
    }

    /// The cover picked for the CD: fetched now, used when it is filed.
    fn use_cover(&mut self, pick: CoverPick) {
        let Some(s) = self.s.as_ref() else { return };
        if matches!(s.stage, CdStage::Finishing | CdStage::Done) {
            return;
        }
        let sid = s.sid;
        let listed = s.cover_choices.clone();
        let client = self.client.clone();
        let max = self.settings.cover_art.size;
        let thumbs = self.thumbs.clone();
        let sink = Arc::clone(&self.sink);
        let tx = self.tx.clone();
        tokio::spawn(async move {
            sink.send(Event::Working(Some("Getting the cover...".into())));
            match crate::edit::picked_cover(&client, Some(&listed), pick, max).await {
                Ok(cover) => {
                    let bytes = cover.bytes.clone();
                    let key = format!("cd-pick-{}", cover.url);
                    let thumb = tokio::task::spawn_blocking(move || {
                        let _ = std::fs::create_dir_all(&thumbs);
                        sloppy_library::covers::thumbnail_from_bytes(&bytes, &thumbs, &key)
                    })
                    .await
                    .ok()
                    .flatten();
                    let _ = tx.send(Msg::Cover {
                        sid,
                        cover: Some(cover),
                        thumb,
                        picked: true,
                    });
                }
                Err(e) => sink.send(Event::Notice(e)),
            }
            sink.send(Event::Working(None));
        });
    }

    // ---- ripping ------------------------------------------------------

    /// AccurateRip's listed offset for a drive (`None`: not listed, purged,
    /// or no list yet).
    fn published(&self, model: &str) -> Option<i32> {
        self.drive_list.as_ref()?.offset(model)
    }

    /// The measurements kept for a drive.
    fn measurements(&self, model: &str) -> Vec<offsets::Measurement> {
        self.settings
            .ripping
            .offset_measurements
            .get(&offsets::normalise(model))
            .map(|v| {
                v.iter()
                    .map(|m| offsets::Measurement {
                        disc_id: m.disc_id.clone(),
                        offsets: m.offsets(),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The offset to rip with, or `Err` when the drive must be looked up
    /// in AccurateRip's list or measured.
    fn offset_for(&self, disc: &DiscInfo) -> Result<i32, ()> {
        let raw = disc.device_model.as_deref().unwrap_or_default();
        let model = offsets::normalise(raw);
        if let Some(o) = self.settings.ripping.drive_offsets.get(&model) {
            return Ok(*o);
        }
        let measured = self.measurements(raw);
        let this_disc_measured = disc
            .disc_id
            .as_ref()
            .is_some_and(|id| measured.iter().any(|m| &m.disc_id == id));
        match offsets::decide(self.published(raw), &measured) {
            OffsetChoice::Confirmed(o) | OffsetChoice::Published(o) => Ok(o),
            OffsetChoice::Measured { offset, .. } => Ok(offset),
            OffsetChoice::Provisional { offset, .. } if this_disc_measured => Ok(offset),
            OffsetChoice::Provisional { .. } | OffsetChoice::Unknown => Err(()),
        }
    }

    fn start_rip(&mut self, tracks: Vec<u32>, again: bool) {
        let Some(staging) = self.staging() else {
            self.sink.send(Event::Problem {
                message: "The music folder cannot be found, so there is nowhere to put the rip. Choose your music folder in Settings.".into(),
                action: Action::OpenSettings,
            });
            return;
        };
        let offset = match &self.s {
            Some(s) => self.offset_for(&s.disc),
            None => return,
        };
        let Some(s) = self.s.as_mut() else { return };
        let Some(drive) = s.drive.clone() else { return };
        s.problem = None;
        // Tracks kept from an interrupted rip of this CD are not read again.
        let resume = !again
            && s.partial
                .as_ref()
                .is_some_and(|p| p.kept && p.disc_id.is_some() && p.disc_id == s.disc.disc_id);
        if !again && !resume && s.partial.take().is_some() {
            let old = s.root.take();
            if let Some(r) = old {
                self.discard_dir(&r);
            }
        }
        let Some(s) = self.s.as_mut() else { return };
        let mut tracks = tracks;
        if resume && let Some(p) = &s.partial {
            let wanted: Vec<u32> = if tracks.is_empty() {
                s.selected.iter().copied().collect()
            } else {
                tracks
            };
            tracks = wanted
                .into_iter()
                .filter(|n| !p.verdicts.contains_key(n))
                .collect();
            if tracks.is_empty() {
                // All there already: on to the album.
                self.resumed(None);
                return;
            }
        }
        let Some(s) = self.s.as_mut() else { return };
        let root = match (&s.root, again) {
            (Some(r), true) => r.join(format!("again-{}", now_secs())),
            (Some(r), false) if resume => r.join(format!("more-{}", now_secs())),
            _ => {
                // The session number keeps two drives with the same CD apart.
                let name = format!(
                    "{}-{}-{}",
                    s.disc
                        .disc_id
                        .as_deref()
                        .unwrap_or("disc")
                        .replace(['/', '\\', '.'], "_"),
                    now_secs(),
                    s.sid
                );
                let r = staging.join(name);
                s.root = Some(r.clone());
                r
            }
        };
        let queued: Vec<u32> = if tracks.is_empty() {
            s.selected.iter().copied().collect()
        } else {
            tracks.clone()
        };
        for t in queued {
            s.states.insert(t, TrackState::Queued);
        }
        s.rip_dir = Some(root.clone());
        // Discs AccurateRip knows are read fast; every track is then
        // checked against it, and those it does not confirm are read again
        // carefully. Unknown discs cannot be checked: careful from the start.
        let fast = !again
            && self.settings.ripping.fast_first
            && s.disc.accuraterip == DiscAccurateRip::Found;
        s.fast_pass = fast;
        let sid = s.sid;
        let tx = self.tx.clone();
        let ripper = Arc::clone(&self.ripper);
        let cancel = CancellationToken::new();
        let req = RipRequest {
            drive: drive.clone(),
            offset: offset.unwrap_or(0),
            staging_dir: root,
            tracks,
            paranoia: if fast {
                0
            } else if std::mem::take(&mut s.most_careful) {
                MOST_CAREFUL
            } else if again {
                // At least some checking, so the second read is the disc's
                // and not the drive's cache of the first.
                self.settings.ripping.paranoia.max(1)
            } else {
                self.settings.ripping.paranoia
            },
            retries: self.settings.ripping.max_retries,
            // A careful re-read may still need the disc.
            eject_when_done: self.settings.ripping.eject_when_done && !fast,
        };
        if offset.is_err() {
            s.run = Run::Measuring(cancel.clone());
            s.stage = CdStage::Measuring;
            s.status = "Looking up your drive's read offset. A drive AccurateRip does not list is measured on its first few CDs, which takes a minute or two...".into();
            let model = s.disc.device_model.clone().unwrap_or_default();
            let fetch = !self.drive_list_fetched;
            self.drive_list_fetched = true;
            let known = self.drive_list.clone();
            let client = self.client.clone();
            let path = self.drive_list_path.clone();
            tokio::spawn(async move {
                let list = if fetch {
                    crate::drive_list::fetch(&client, &path).await
                } else {
                    None
                };
                let list_failed = fetch && list.is_none();
                let listed = list
                    .as_ref()
                    .or(known.as_deref())
                    .and_then(|l| l.offset(&model));
                let result = match listed {
                    Some(o) => Ok(OffsetFound::Listed(o)),
                    None => {
                        let (ptx, mut prx) = mpsc::unbounded_channel();
                        let drain =
                            tokio::spawn(async move { while prx.recv().await.is_some() {} });
                        let r = ripper.find_offset(&drive, ptx, cancel.clone()).await;
                        let _ = drain.await;
                        r.map(OffsetFound::Measured)
                    }
                };
                let _ = tx.send(Msg::Offset {
                    sid,
                    list,
                    list_failed,
                    result,
                });
            });
            // The rip starts when the measurement arrives (`Msg::Offset`).
            s.pending_rip = Some((req, again));
            return;
        }
        self.launch_rip(req, again, cancel);
    }

    fn launch_rip(&mut self, req: RipRequest, again: bool, cancel: CancellationToken) {
        let Some(s) = self.s.as_mut() else { return };
        let sid = s.sid;
        s.run = Run::Ripping(cancel.clone());
        s.stage = CdStage::Ripping;
        s.read_errors.clear();
        s.checked = false;
        s.moved_at = Some(Instant::now());
        s.stuck = false;
        s.dropped_before = false;
        s.failed_at = None;
        s.status = if again {
            "Reading the tracks again, carefully...".into()
        } else {
            "Ripping. Looking up the album at the same time...".into()
        };
        let tx = self.tx.clone();
        let ripper = Arc::clone(&self.ripper);
        tokio::spawn(async move {
            let (ptx, mut prx) = mpsc::unbounded_channel();
            let ftx = tx.clone();
            let forward = tokio::spawn(async move {
                while let Some(line) = prx.recv().await {
                    let _ = ftx.send(Msg::Progress { sid, line });
                }
            });
            let result = ripper.rip(&req, ptx, cancel).await;
            let _ = forward.await;
            let _ = tx.send(Msg::Ripped { sid, again, result });
        });
    }

    fn record_offset(&mut self, disc_id: Option<String>, raw_model: &str, m: &MeasuredOffset) {
        let model = offsets::normalise(raw_model);
        let list = self
            .settings
            .ripping
            .offset_measurements
            .entry(model.clone())
            .or_default();
        list.push(OffsetMeasurement {
            disc_id: disc_id.unwrap_or_default(),
            offset: m.offset,
            matches: m.matches.clone(),
        });
        let measurements = list.clone();
        let settled =
            match offsets::decide(self.published(raw_model), &self.measurements(raw_model)) {
                OffsetChoice::Confirmed(o) | OffsetChoice::Measured { offset: o, .. } => Some(o),
                _ => None,
            };
        let _ = self.core.send(Internal::OffsetMeasured {
            model,
            measurements,
            settled,
        });
    }

    // ---- results ------------------------------------------------------

    fn message(&mut self, msg: Msg) {
        if let Msg::Waiting { id, update } = msg {
            self.waiting_update(id, update);
            return;
        }
        if let Msg::RetryDone = msg {
            self.retry_running = false;
            return;
        }
        if let Msg::Ejected(opened) = msg {
            if let Some(d) = opened {
                self.opened.insert(d, Instant::now());
            }
            // The drive may report the empty tray a moment later: look
            // again every tick for a little while.
            self.poll_drives();
            self.quick_polls = QUICK_POLLS;
            return;
        }
        if let Msg::Polled(snapshot) = msg {
            self.polled(*snapshot);
            return;
        }
        let sid = match &msg {
            Msg::DiscRead { sid, .. }
            | Msg::Lookup { sid, .. }
            | Msg::JoinOffer { sid, .. }
            | Msg::AlreadyHere { sid, .. }
            | Msg::Cover { sid, .. }
            | Msg::CoverChoices { sid, .. }
            | Msg::Progress { sid, .. }
            | Msg::Offset { sid, .. }
            | Msg::Ripped { sid, .. }
            | Msg::Regained { sid, .. }
            | Msg::Checked { sid, .. }
            | Msg::Finished { sid, .. }
            | Msg::Fallback { sid, .. } => *sid,
            Msg::Waiting { .. } | Msg::RetryDone | Msg::Ejected(_) | Msg::Polled(_) => return,
        };
        if self.s.as_ref().map(|s| s.sid) != Some(sid) {
            // `route` found no session with this sid.
            // From a session that was replaced: drop it, but never leave a
            // rip behind in staging.
            if let Msg::Ripped {
                result: Ok(outcome),
                ..
            } = &msg
                && let Some(dir) = outcome.log_file.parent()
            {
                self.discard_dir(dir);
            }
            return;
        }
        match msg {
            Msg::DiscRead { result, .. } => self.disc_read(result),
            Msg::Lookup { result, .. } => self.looked_up(*result),
            Msg::JoinOffer { offer, .. } => {
                if let Some(s) = self.s.as_mut() {
                    s.join_offer = offer;
                }
            }
            Msg::AlreadyHere { album, .. } => {
                if let Some(s) = self.s.as_mut() {
                    s.already = album;
                }
            }
            Msg::Cover {
                cover,
                thumb,
                picked,
                ..
            } => {
                let Some(s) = self.s.as_mut() else { return };
                // The cover was taken when filing started: one picked
                // after that would be silently lost.
                let too_late = matches!(s.run, Run::Finishing) || s.stage == CdStage::Done;
                if picked && too_late {
                    self.sink.send(Event::Notice(
                        "The album was already being added to your music, so the cover you picked was not used. Change it from the album in Music.".into(),
                    ));
                } else if picked || !s.cover_picked {
                    s.cover = cover;
                    s.thumb = thumb;
                    s.cover_picked = picked;
                }
            }
            Msg::CoverChoices {
                sid,
                title,
                choices,
                listed,
            } => {
                if let Some(s) = self.s.as_mut()
                    && s.sid == sid
                    && !matches!(s.stage, CdStage::Finishing | CdStage::Done)
                {
                    s.cover_choices = listed;
                    self.sink.send(Event::CdCoverChoices {
                        session: sid,
                        title,
                        choices,
                    });
                }
            }
            Msg::Progress { line, .. } => self.progress(line),
            Msg::Offset {
                result,
                list,
                list_failed,
                ..
            } => {
                if let Some(l) = list {
                    self.drive_list = Some(Arc::new(l));
                }
                if list_failed {
                    // Try again next time a drive needs it.
                    self.drive_list_fetched = false;
                }
                self.offset_measured(result);
            }
            Msg::Ripped { again, result, .. } => self.ripped(again, result),
            Msg::Checked {
                lookups,
                opinions,
                regain,
                ..
            } => self.checked(lookups, opinions, regain),
            Msg::Regained { result, .. } => {
                if let Some(s) = self.s.as_mut() {
                    s.run = Run::Idle;
                    if let Err(e) = result {
                        tracing::warn!(error = %e, "album gain could not be measured again");
                    }
                }
                self.try_finish();
            }
            Msg::Finished { result, .. } => self.finished(result),
            Msg::Fallback { names, .. } => {
                if let Some(s) = self.s.as_mut() {
                    s.fallback_pending = false;
                    match names {
                        Some(n) if s.own_names.is_none() => {
                            if s.stage == CdStage::Ready {
                                s.status = format!("Found in {}. Ready to rip.", n.source);
                            }
                            s.own_names = Some(n);
                        }
                        _ => {
                            if s.stage == CdStage::Ready {
                                s.status = "This CD is not in any CD database yet. Type its name and rip it anyway.".into();
                            }
                        }
                    }
                }
                self.try_finish();
            }
            Msg::Waiting { .. } | Msg::RetryDone | Msg::Ejected(_) | Msg::Polled(_) => {}
        }
    }

    fn disc_read(&mut self, result: Result<DiscInfo, RipError>) {
        let auto_rip = self.settings.ripping.auto_rip_on_insert;
        let Some(s) = self.s.as_mut() else { return };
        s.run = Run::Idle;
        match result {
            Ok(info) if info.audio_track_count() > 0 => {
                s.selected = info
                    .tracks
                    .iter()
                    .filter(|t| !t.is_data)
                    .map(|t| t.number)
                    .collect();
                s.states = s.selected.iter().map(|n| (*n, TrackState::Idle)).collect();
                let same = s
                    .partial
                    .as_ref()
                    .is_some_and(|p| p.disc_id.is_some() && p.disc_id == info.disc_id);
                s.disc = info;
                if same {
                    s.show_kept();
                } else if s.partial.take().is_some()
                    && let Some(root) = s.root.take()
                {
                    // Another CD: the kept tracks are of no use.
                    self.discard_dir(&root);
                }
                let Some(s) = self.s.as_mut() else { return };
                s.stage = CdStage::Ready;
                s.status = "Looking up this CD...".into();
                self.start_already_search();
                self.start_lookup(None);
                if auto_rip {
                    self.command(Command::RipCd);
                }
            }
            Ok(_) => {
                s.stage = CdStage::NoDisc;
                s.status = "This disc has no music on it.".into();
            }
            Err(e) => {
                tracing::warn!(error = %e, "reading the disc failed");
                s.stage = CdStage::NoDisc;
                s.problem = Some(rip_problem(&e));
            }
        }
    }

    fn looked_up(&mut self, result: Result<Identified, PipelineError>) {
        let Some(s) = self.s.as_mut() else { return };
        let mut cover = false;
        s.lookup = match result {
            Ok(id) => {
                cover = true;
                Lookup::Found(Box::new(id))
            }
            Err(PipelineError::NotFound { .. } | PipelineError::NoDiscId) => Lookup::NotFound,
            Err(PipelineError::Net(NetError::Offline { .. })) => Lookup::Offline,
            Err(PipelineError::Net(NetError::Busy { .. })) => Lookup::Busy,
            Err(e) => {
                tracing::warn!(error = %e, "album lookup failed");
                Lookup::Failed
            }
        };
        if s.stage == CdStage::Ready {
            s.status = match &s.lookup {
                Lookup::Found(_) => "Ready to rip.".into(),
                Lookup::NotFound => {
                    "This CD is not in MusicBrainz yet. Type its name and rip it anyway.".into()
                }
                Lookup::Offline => "No internet: the CD can be ripped now and named later.".into(),
                Lookup::Busy => {
                    "MusicBrainz is busy; trying again shortly. You can rip the CD now.".into()
                }
                Lookup::Failed => {
                    "The album lookup failed; trying again shortly. You can rip the CD now.".into()
                }
                Lookup::Pending => String::new(),
            };
        }
        if matches!(s.lookup, Lookup::NotFound) && s.own_names.is_none() {
            s.fallback_pending = true;
            s.status = "Not in MusicBrainz; looking in other CD databases...".into();
            let sid = s.sid;
            let disc = s.disc.clone();
            let client = self.client.clone();
            let contact = self.settings.metadata.gnudb_contact.clone();
            let tx = self.tx.clone();
            tokio::spawn(async move {
                let names = find_names(&client, &disc, contact.as_deref()).await;
                let _ = tx.send(Msg::Fallback { sid, names });
            });
        }
        if cover {
            self.start_cover();
            self.start_join_search();
        }
        self.try_finish();
    }

    /// Is this very CD (its disc ID) already in the music folder, under
    /// any name? Asked once the disc is read, before any lookup.
    fn start_already_search(&mut self) {
        let Some(s) = self.s.as_ref() else { return };
        let Some(disc_id) = s.disc.disc_id.clone() else {
            return;
        };
        let sid = s.sid;
        let db = self.library_db.clone();
        let tx = self.tx.clone();
        tokio::task::spawn_blocking(move || {
            let album = sloppy_library::index::albums_with_discs(&db, &[disc_id])
                .unwrap_or_else(|e| {
                    tracing::info!(error = %e, "could not look for this CD in the library");
                    Vec::new()
                })
                .into_iter()
                .next();
            let _ = tx.send(Msg::AlreadyHere { sid, album });
        });
    }

    /// Before and while ripping: what of this album is already in the
    /// music folder, in plain words (`None`: nothing).
    fn already_in_music(&self) -> Option<AlreadyInMusic> {
        let s = self.s.as_ref()?;
        if !matches!(
            s.stage,
            CdStage::Ready | CdStage::Measuring | CdStage::Ripping
        ) || s.ripped.is_some()
        {
            return None;
        }
        let music = self.music_folder()?;
        let album_id = s.already.as_ref().map(|a| a.album_id);
        // Where the songs would go (the files do not exist yet: only their
        // numbers matter for the names).
        let files: Vec<(u32, PathBuf)> = s
            .selected
            .iter()
            .map(|n| (*n, PathBuf::from(format!("{n:02}.flac"))))
            .collect();
        let naming = options::naming(&self.settings);
        let plan = match (&s.own_names, s.identified()) {
            _ if files.is_empty() => None,
            (Some(n), _) => pipeline::plan_own_names(&s.disc, &files, n, &naming).ok(),
            (None, Some(id)) => {
                pipeline::plan_album(id, &files, &options::tags(&self.settings), &naming).ok()
            }
            _ => None,
        };
        let ask_later = "If you rip it anyway, you will be asked at the end whether to \
                         replace what is there or keep it.";
        if let Some(plan) = &plan {
            let there = plan.conflicts(&music).len();
            let folder = plan.album_dir.display().to_string();
            if there > 0 && there == files.len() {
                return Some(AlreadyInMusic {
                    text: format!("This album is already in your music ({folder}). {ask_later}"),
                    album_id,
                });
            }
            if there > 0 {
                return Some(AlreadyInMusic {
                    text: format!(
                        "{there} of these {} songs {} already in your music ({folder}). \
                         {ask_later}",
                        files.len(),
                        if there == 1 { "is" } else { "are" }
                    ),
                    album_id,
                });
            }
        }
        if let Some(a) = &s.already {
            return Some(AlreadyInMusic {
                text: format!(
                    "This CD is already in your music as \"{}\" by {}. Ripping it again adds \
                     a second copy.",
                    a.title, a.artist
                ),
                album_id,
            });
        }
        let folder = plan.as_ref()?.album_dir.clone();
        (!folder.as_os_str().is_empty() && music.join(&folder).is_dir()).then(|| AlreadyInMusic {
            text: format!(
                "A folder for this album is already in your music ({}). The songs will be \
                 added to it; nothing in it is replaced.",
                folder.display()
            ),
            album_id,
        })
    }

    /// For a CD of a multi-CD release: is another disc of the set already
    /// in the music folder as a different album (disc 1 ripped alone earlier
    /// and filed as the single-CD release)? Then offer to move it in.
    fn start_join_search(&mut self) {
        let Some(s) = self.s.as_ref() else { return };
        let Some(id) = s.identified() else { return };
        if s.join_answered || pipeline::cd_count(&id.release) < 2 {
            return;
        }
        let others = pipeline::other_disc_ids(&id.release, id.medium_position);
        if others.is_empty() {
            return;
        }
        let release_id = id.release.id.clone();
        let sid = s.sid;
        let db = self.library_db.clone();
        let tx = self.tx.clone();
        tokio::task::spawn_blocking(move || {
            let ids: Vec<String> = others.iter().map(|(_, d)| d.clone()).collect();
            let found = sloppy_library::index::albums_with_discs(&db, &ids).unwrap_or_else(|e| {
                tracing::info!(error = %e, "could not look for the set's other discs");
                Vec::new()
            });
            let offer = found
                .into_iter()
                .find(|a| a.mb_album_id.as_deref() != Some(release_id.as_str()))
                .and_then(|a| {
                    let disc = others.iter().find(|(_, d)| *d == a.disc_id)?.0;
                    Some(JoinOffer {
                        album_id: a.album_id,
                        album: a.title,
                        disc,
                        release_id: release_id.clone(),
                    })
                });
            let _ = tx.send(Msg::JoinOffer { sid, offer });
        });
    }

    fn progress(&mut self, line: ProgressLine) {
        let Some(s) = self.s.as_mut() else { return };
        let total = s
            .states
            .values()
            .filter(|st| **st != TrackState::Idle)
            .count();
        let (track, percent) = match line {
            ProgressLine::TrackStarting { track } => (track, 0.0),
            ProgressLine::TrackProgress {
                track,
                percent,
                errors,
                ..
            } => {
                if errors > 0 {
                    let e = s.read_errors.entry(track).or_default();
                    *e = (*e).max(errors);
                }
                (track, percent)
            }
            ProgressLine::TrackDone { track } => (track, 100.0),
            ProgressLine::Problem(p) => {
                tracing::info!(?p, "cyanrip");
                return;
            }
            _ => return,
        };
        let state = TrackState::Ripping(percent.clamp(0.0, 100.0));
        if s.states.insert(track, state) != Some(state) {
            s.moved_at = Some(Instant::now());
            s.stuck = false;
        }
        let pos = s
            .states
            .iter()
            .filter(|(_, st)| **st != TrackState::Idle)
            .position(|(n, _)| *n == track)
            .map_or(1, |i| i + 1);
        if matches!(s.run, Run::Ripping(_)) {
            s.status = format!("Ripping track {pos} of {total}...");
        }
    }

    fn offset_measured(&mut self, result: Result<OffsetFound, RipError>) {
        let Some((req, again)) = self.s.as_mut().and_then(|s| s.pending_rip.take()) else {
            return;
        };
        let Some(s) = self.s.as_ref() else { return };
        let disc_id = s.disc.disc_id.clone();
        let model = s.disc.device_model.clone().unwrap_or_default();
        let mut req = req;
        match result {
            Ok(OffsetFound::Listed(o)) => {
                tracing::info!(%model, offset = o, "drive offset from AccurateRip's list");
                req.offset = o;
            }
            Ok(OffsetFound::Measured(m)) => {
                tracing::info!(%model, best = m.offset, matches = ?m.matches, "drive offset measured on this disc");
                self.record_offset(disc_id, &model, &m);
                req.offset = self
                    .s
                    .as_ref()
                    .and_then(|s| self.offset_for(&s.disc).ok())
                    .unwrap_or(m.offset);
            }
            Err(RipError::Cancelled) => {
                self.rip_stopped();
                return;
            }
            Err(e) => {
                // Not in AccurateRip: rip anyway; verification starts
                // working on a well-known CD.
                tracing::info!(error = %e, "offset could not be measured on this disc");
                let fallback = self
                    .settings
                    .ripping
                    .offset_measurements
                    .get(&offsets::normalise(&model))
                    .and_then(|v| v.last())
                    .map_or(0, |m| m.offset);
                req.offset = fallback;
            }
        }
        self.launch_rip(req, again, CancellationToken::new());
    }

    fn rip_stopped(&mut self) {
        // Tracks kept from it (see `Partial`) stay in `root`.
        let keep = self.s.as_ref().is_some_and(|s| s.partial.is_some());
        let root = self.s.as_ref().and_then(|s| s.root.clone());
        if let Some(r) = root.filter(|_| !keep) {
            self.discard_dir(&r);
        }
        if let Some(s) = self.s.as_mut() {
            s.run = Run::Idle;
            if !keep {
                s.root = None;
            }
            s.rip_dir = None;
            s.stage = CdStage::Ready;
            s.status = "The rip was stopped. Nothing was added to your music.".into();
            for st in s.states.values_mut() {
                *st = TrackState::Idle;
            }
            s.show_kept();
        }
    }

    fn ripped(&mut self, again: bool, result: Result<RipOutcome, RipError>) {
        if self.s.as_ref().is_some_and(|s| s.dropped) {
            // The drive went away mid-rip: whatever cyanrip said, the rip
            // is lost (a re-read keeps the first rip and its question).
            if result.is_err() {
                if again {
                    if let Some(s) = self.s.as_mut() {
                        s.run = Run::Idle;
                    }
                } else {
                    tracing::warn!("rip ended: the drive disconnected");
                    // What it finished is kept for when the drive is back.
                    self.keep_finished();
                    if let Some(p) = self.s.as_mut().and_then(|s| s.partial.as_mut()) {
                        p.kept = true;
                    }
                    self.rip_stopped();
                }
                if let Some(s) = self.s.as_mut() {
                    s.waiting_for_drive();
                }
                return;
            }
        }
        let outcome = match result {
            Ok(o) => o,
            Err(RipError::Cancelled) if !again => {
                // Stopped by the user: nothing is kept.
                if let Some(s) = self.s.as_mut() {
                    s.partial = None;
                }
                return self.rip_stopped();
            }
            Err(e) => {
                let Some(s) = self.s.as_mut() else { return };
                s.run = Run::Idle;
                if again {
                    // The first rip is still there; ask again.
                    s.problem = Some(rip_problem(&e));
                    for n in s.possible_errors() {
                        if s.states.get(&n) != Some(&TrackState::SameTwice) {
                            s.states.insert(n, TrackState::PossibleErrors);
                        }
                    }
                    for st in s.states.values_mut() {
                        if matches!(st, TrackState::Queued | TrackState::Ripping(_)) {
                            *st = TrackState::PossibleErrors;
                        }
                    }
                    s.stage = CdStage::Asking;
                    return;
                }
                let problem = rip_problem(&e);
                tracing::warn!(error = %e, "rip failed");
                // Kept while the drive may still turn out to have vanished
                // (`check_dropped`).
                self.keep_finished();
                self.rip_stopped();
                if let Some(s) = self.s.as_mut() {
                    s.problem = Some(problem);
                    s.status = String::new();
                    s.failed_at = Some(Instant::now());
                }
                return;
            }
        };
        let Some(s) = self.s.as_mut() else { return };
        s.run = Run::Idle;
        let verdicts: BTreeMap<u32, TrackState> = outcome
            .log
            .disc
            .tracks
            .iter()
            .map(|t| (t.number, track_state(t.verification)))
            .collect();
        let new_dir = outcome
            .log_file
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        if again {
            let same_disc = outcome.log.disc.disc_id == s.disc.disc_id;
            let Some(ripped) = s.ripped.as_mut().filter(|_| same_disc) else {
                s.problem = Some("That is a different CD. Put the first CD back in.".into());
                s.stage = CdStage::Asking;
                self.discard_dir(&new_dir);
                return;
            };
            // The first read's checksums: a track AccurateRip disagrees
            // with that reads exactly the same again is most likely a
            // pressing it does not have, not a bad read.
            let first: BTreeMap<u32, u32> = ripped
                .log
                .as_ref()
                .and_then(|l| std::fs::read_to_string(l).ok())
                .map(|text| first_crcs(&text))
                .unwrap_or_default();
            let again_crcs: BTreeMap<u32, u32> = outcome
                .log
                .disc
                .tracks
                .iter()
                .filter_map(|t| Some((t.number, t.eac_crc?)))
                .collect();
            // Put the new reads in place of the old ones (staging only). A
            // read that left no usable file keeps the first one.
            for (n, new) in &outcome.files {
                if !is_flac(new) {
                    tracing::warn!(track = n, file = %new.display(), "careful read left no usable file; keeping the first read");
                    s.states.insert(*n, TrackState::PossibleErrors);
                    continue;
                }
                if let Some((_, old)) = ripped.files.iter().find(|(m, _)| m == n)
                    && std::fs::rename(new, old).is_ok()
                {
                    let mut state = verdicts.get(n).copied().unwrap_or(TrackState::Ripped);
                    // Only a read cyanrip found no errors in counts: a
                    // damaged spot can read the same wrong way twice.
                    if state == TrackState::PossibleErrors
                        && first.get(n).is_some_and(|c| again_crcs.get(n) == Some(c))
                        && s.read_errors.get(n).copied().unwrap_or(0) == 0
                    {
                        state = TrackState::SameTwice;
                    }
                    s.states.insert(*n, state);
                }
            }
            if let (Some(log), Ok(text)) = (&ripped.log, std::fs::read(&outcome.log_file)) {
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(log) {
                    let _ = f.write_all(b"\n\n");
                    let _ = f.write_all(&text);
                }
            }
            let root = new_dir
                .ancestors()
                .find(|p| {
                    p.file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with("again-"))
                })
                .map(Path::to_path_buf);
            if let Some(r) = root {
                self.discard_dir(&r);
            }
            // Checked again (the new reads may match another pressing);
            // cyanrip measured album gain over the re-read tracks only, so
            // it is measured again over the whole album.
            self.after_rip(true);
            return;
        }
        if s.partial.as_ref().is_some_and(|p| p.kept) {
            return self.resumed(Some(outcome));
        }
        for t in s.states.values_mut() {
            if matches!(t, TrackState::Queued | TrackState::Ripping(_)) {
                *t = TrackState::Failed;
            }
        }
        for (n, _) in &outcome.files {
            s.states
                .insert(*n, verdicts.get(n).copied().unwrap_or(TrackState::Ripped));
        }
        s.ripped = Some(Ripped {
            disc_dir: new_dir,
            files: outcome.files,
            log: Some(outcome.log_file),
            cue: outcome.cue_file,
        });
        self.after_rip(false);
    }

    /// The fast read's unconfirmed tracks are read again carefully; else
    /// on to the album (`regain`: album gain measured over all tracks
    /// first, as they came from more than one cyanrip run).
    fn after_rip(&mut self, regain: bool) {
        if self.start_second_opinion(regain) {
            return;
        }
        let Some(s) = self.s.as_mut() else { return };
        if std::mem::take(&mut s.fast_pass) {
            let unconfirmed: Vec<u32> = s
                .states
                .iter()
                .filter(|(_, st)| {
                    matches!(
                        st,
                        TrackState::PossibleErrors | TrackState::NotInDatabase | TrackState::Ripped
                    )
                })
                .map(|(n, _)| *n)
                .collect();
            if !unconfirmed.is_empty() {
                tracing::info!(tracks = ?unconfirmed, "fast read not confirmed; reading carefully");
                self.start_rip(unconfirmed, true);
                return;
            }
            // All confirmed: the fast read did not eject, so eject now.
            if self.settings.ripping.eject_when_done
                && let Some(d) = s.drive.clone()
            {
                self.eject(d);
            }
        }
        if regain {
            self.regain();
        } else {
            self.try_finish();
        }
    }

    /// Check a complete rip's unconfirmed tracks against every pressing
    /// AccurateRip has and against the CUETools database (decision 0010),
    /// once per set of reads. True when the check started (`checked`
    /// carries on).
    fn start_second_opinion(&mut self, regain: bool) -> bool {
        let Some(s) = self.s.as_mut() else {
            return false;
        };
        let Some(ripped) = &s.ripped else {
            return false;
        };
        if std::mem::replace(&mut s.checked, true) {
            return false;
        }
        let unconfirmed = s.states.values().any(|st| {
            matches!(
                st,
                TrackState::PossibleErrors
                    | TrackState::SameTwice
                    | TrackState::NotInDatabase
                    | TrackState::Ripped
            )
        });
        // Each track is checked with its neighbours: the whole CD is needed.
        let audio: Vec<u32> = s
            .disc
            .tracks
            .iter()
            .filter(|t| !t.is_data)
            .map(|t| t.number)
            .collect();
        let mut files = ripped.files.clone();
        files.sort();
        let whole = !audio.is_empty()
            && audio.len() == s.disc.tracks.len()
            && files.iter().map(|(n, _)| *n).eq(audio.iter().copied());
        if !unconfirmed || !whole {
            return false;
        }
        s.run = Run::Checking;
        s.status = "Comparing the rip with other people's rips...".into();
        let sid = s.sid;
        let disc = s.disc.clone();
        let known = s.lookups.clone();
        let client = self.client.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let lookups = match known {
                Some(l) => Some(l),
                None => second_opinion::look_up(&client, &disc).await.map(Arc::new),
            };
            let opinions = match &lookups {
                Some(l) => {
                    let l = Arc::clone(l);
                    tokio::task::spawn_blocking(move || second_opinion::check(&l, &files))
                        .await
                        .unwrap_or_default()
                }
                None => BTreeMap::new(),
            };
            let _ = tx.send(Msg::Checked {
                sid,
                lookups,
                opinions,
                regain,
            });
        });
        true
    }

    /// The second opinion arrived: tracks it confirms are verified.
    fn checked(
        &mut self,
        lookups: Option<Arc<Lookups>>,
        opinions: BTreeMap<u32, TrackOpinion>,
        regain: bool,
    ) {
        let Some(s) = self.s.as_mut() else { return };
        s.run = Run::Idle;
        if lookups.is_some() {
            s.lookups = lookups;
        }
        let mut confirmed = Vec::new();
        for (n, o) in &opinions {
            let Some(st) = s.states.get_mut(n) else {
                continue;
            };
            if o.confirmed() && !matches!(st, TrackState::Verified | TrackState::VerifiedElsewhere)
            {
                *st = TrackState::VerifiedElsewhere;
                confirmed.push(*n);
            }
        }
        tracing::info!(tracks = ?confirmed, "confirmed by the second opinion");
        if s.lookups.is_some()
            && let Some(log) = s.ripped.as_ref().and_then(|r| r.log.as_ref())
        {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(log) {
                let _ = write!(f, "\n\n{}", second_opinion::log_text(&opinions));
            }
        }
        self.after_rip(regain);
    }

    /// Album gain measured again over every ripped track.
    fn regain(&mut self) {
        let Some(s) = self.s.as_mut() else { return };
        let Some(ripped) = &s.ripped else { return };
        let files: Vec<PathBuf> = ripped.files.iter().map(|(_, p)| p.clone()).collect();
        s.run = Run::Measuring2;
        s.status = "Checking the album's volume...".into();
        let sid = s.sid;
        let tx = self.tx.clone();
        tokio::task::spawn_blocking(move || {
            let result = sloppy_tags::replaygain::remeasure_album(&files)
                .map(|_| ())
                .map_err(|e| e.to_string());
            let _ = tx.send(Msg::Regained { sid, result });
        });
    }

    /// Keep the tracks the rip that just ended early finished (see
    /// [`Partial`]): added to those kept before, or kept for
    /// `DROPPED_WINDOW` in case the drive turns out to have vanished.
    fn keep_finished(&mut self) {
        let Some(s) = self.s.as_mut() else { return };
        let Some(dir) = s.rip_dir.clone() else { return };
        let more = s.root.as_ref() != Some(&dir);
        let found = self.ripper.salvage(&dir).map(complete_tracks);
        let Some(s) = self.s.as_mut() else { return };
        match (found, s.partial.as_mut()) {
            (Some(outcome), Some(p)) => absorb(p, outcome),
            (Some(outcome), None) if !outcome.files.is_empty() && !more => {
                let disc_dir = outcome
                    .log_file
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_default();
                remove_unfinished(&disc_dir, &outcome.files);
                s.partial = Some(Partial {
                    verdicts: verdicts_of(&outcome),
                    ripped: Ripped {
                        disc_dir,
                        files: outcome.files,
                        log: Some(outcome.log_file),
                        cue: None,
                    },
                    disc_id: s.disc.disc_id.clone(),
                    kept: false,
                });
            }
            _ => {}
        }
        if let Some(n) = s.partial.as_ref().map(|p| p.ripped.files.len()) {
            tracing::info!(tracks = n, "tracks finished before the rip ended are kept");
        }
        if more {
            self.discard_dir(&dir);
        }
    }

    /// The rest of an interrupted rip is in (`outcome`; `None`: nothing
    /// was missing): every track together, then on to the album.
    fn resumed(&mut self, outcome: Option<RipOutcome>) {
        let Some(s) = self.s.as_mut() else { return };
        s.run = Run::Idle;
        let Some(mut p) = s.partial.take() else {
            return;
        };
        let more = s.rip_dir.take().filter(|d| s.root.as_ref() != Some(d));
        let ran = outcome.is_some();
        if let Some(o) = outcome {
            absorb(&mut p, o);
        }
        for (n, st) in &p.verdicts {
            if s.states.contains_key(n) {
                s.states.insert(*n, *st);
            }
        }
        for t in s.states.values_mut() {
            if matches!(t, TrackState::Queued | TrackState::Ripping(_)) {
                *t = TrackState::Failed;
            }
        }
        s.ripped = Some(p.ripped);
        if ran && let Some(d) = more {
            self.discard_dir(&d);
        }
        self.after_rip(true);
    }

    /// Move on after the rip as far as the answers so far allow.
    fn try_finish(&mut self) {
        let music = self.music_folder();
        let Some(s) = self.s.as_mut() else { return };
        let Some(ripped) = &s.ripped else { return };
        if !matches!(s.run, Run::Idle) {
            return;
        }
        let bad = s.possible_errors();
        if !bad.is_empty() && !s.keep_errors {
            s.stage = CdStage::Asking;
            s.status = format!(
                "{}: AccurateRip has a different result. Choose below.",
                tracks_text(&bad)
            );
            return;
        }
        if self
            .sessions
            .values()
            .any(|o| matches!(o.run, Run::Finishing))
        {
            s.queued_finish = true;
            s.stage = CdStage::Finishing;
            s.status = "Waiting for the other drive's album to be added...".into();
            return;
        }
        s.queued_finish = false;
        let naming = options::naming(&self.settings);
        let plan = if let Some(names) = &s.own_names {
            pipeline::plan_own_names(&s.disc, &ripped.files, names, &naming)
        } else {
            match &s.lookup {
                Lookup::Pending => {
                    s.stage = CdStage::Finishing;
                    s.status = "Looking up the album...".into();
                    return;
                }
                Lookup::NotFound if s.fallback_pending => {
                    s.stage = CdStage::Finishing;
                    s.status = "Looking in other CD databases...".into();
                    return;
                }
                Lookup::NotFound => {
                    s.stage = CdStage::Asking;
                    s.status = "Type the artist and album name.".into();
                    return;
                }
                Lookup::Busy => {
                    self.park("Waiting for MusicBrainz, which is busy, to look up the album.");
                    return;
                }
                Lookup::Offline | Lookup::Failed => {
                    self.park("Waiting for the internet to look up the album.");
                    return;
                }
                Lookup::Found(id) => {
                    pipeline::plan_album(id, &ripped.files, &options::tags(&self.settings), &naming)
                }
            }
        };
        let plan = match plan {
            Ok(p) => p,
            Err(e) => {
                tracing::error!(error = %e, "album could not be planned");
                s.problem = Some(
                    "The album's file names could not be made. Check the naming pattern in Settings."
                        .into(),
                );
                self.park("Kept until the naming pattern is fixed.");
                return;
            }
        };
        let Some(music) = music else {
            self.park("Waiting for the music folder.");
            return;
        };
        let conflicts = plan.conflicts(&music);
        if !conflicts.is_empty() {
            match s.replace {
                None => {
                    s.stage = CdStage::Asking;
                    s.status = "This album is already in your music.".into();
                    return;
                }
                Some(false) => {
                    let root = s.root.clone();
                    let waiting_id = s.waiting_id.clone();
                    s.stage = CdStage::Done;
                    s.summary = Some("Not added: the album was already in your music.".into());
                    s.ripped = None;
                    if let Some(r) = root {
                        self.discard_dir(&r);
                    }
                    if let Some(id) = waiting_id {
                        self.waiting.remove(&id);
                    }
                    return;
                }
                Some(true) => {}
            }
        }
        let replace = s.replace == Some(true) && !conflicts.is_empty();
        self.start_finish(plan, music, replace);
    }

    fn start_finish(&mut self, plan: AlbumPlan, music: PathBuf, replace: bool) {
        let Some(s) = self.s.as_mut() else { return };
        let Some(ripped) = &s.ripped else { return };
        s.run = Run::Finishing;
        s.stage = CdStage::Finishing;
        s.status = "Adding the cover and lyrics, then putting the album in your music...".into();
        let sid = s.sid;
        let rip = RipFiles {
            log: ripped.log.clone(),
            cue: ripped.cue.clone(),
            staging_dir: Some(ripped.disc_dir.clone()),
        };
        let root = s.root.clone();
        let cover = s.cover.clone();
        let client = self.client.clone();
        let mut eopts = options::extras(&self.settings);
        let fopts = options::finish(&self.settings);
        let tx = self.tx.clone();
        tokio::spawn(async move {
            if cover.is_some() {
                eopts.cover = false;
            }
            let mut extras = pipeline::fetch_extras(&client, &plan, &eopts).await;
            if extras.cover.is_none() {
                extras.cover = cover;
            }
            let result = tokio::task::spawn_blocking(move || {
                file_album(
                    &music,
                    &plan,
                    &extras,
                    &rip,
                    &fopts,
                    replace,
                    root.as_deref(),
                )
            })
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r);
            let _ = tx.send(Msg::Finished { sid, result });
        });
    }

    fn finished(&mut self, result: Result<pipeline::Finished, String>) {
        let Some(s) = self.s.as_mut() else { return };
        s.run = Run::Idle;
        match result {
            Ok(f) => {
                if let Some(i) = s.identified() {
                    self.filed_releases.insert(i.release.id.clone());
                }
                let n = f.moved.tracks.len();
                let verified = s
                    .states
                    .values()
                    .filter(|t| matches!(t, TrackState::Verified | TrackState::VerifiedElsewhere))
                    .count();
                let lyrics = f.lyrics_synced + f.lyrics_plain;
                let mut text = format!(
                    "{n} {} ripped, {verified} verified, lyrics for {lyrics}.",
                    if n == 1 { "track" } else { "tracks" }
                );
                let same_twice = s
                    .states
                    .values()
                    .filter(|t| **t == TrackState::SameTwice)
                    .count();
                if same_twice > 0 && s.pressing_known() {
                    text.push_str(&format!(
                        " {same_twice} read the same twice but differ from other people's rips, which the other tracks matched."
                    ));
                } else if same_twice > 0 {
                    text.push_str(&format!(
                        " {same_twice} read the same twice but differ from AccurateRip: your CD is most likely a pressing it doesn't know."
                    ));
                }
                if !f.cover {
                    text.push_str(" No cover was found.");
                }
                if f.lyrics_offline {
                    text.push_str(
                        " There was no internet for the lyrics: they are downloaded by themselves once you are online.",
                    );
                    let _ = self
                        .core
                        .send(Internal::LyricsLater(f.moved.tracks.clone()));
                }
                s.summary = Some(text);
                s.stage = CdStage::Done;
                s.status = "Added to your music.".into();
                s.ripped = None;
                s.root = None;
                if let Some(id) = s.waiting_id.take() {
                    self.waiting.remove(&id);
                }
            }
            Err(e) => {
                tracing::error!(error = %e, "album could not be filed");
                let damaged = s.root.as_deref().and_then(damage_text);
                s.problem = Some(damaged.unwrap_or_else(|| {
                    "The album could not be put in your music folder. The ripped files are kept safe and will be tried again."
                        .into()
                }));
                self.park("Kept after a problem; it will be tried again.");
            }
        }
    }

    /// Keep the rip in staging until it can be filed.
    fn park(&mut self, why: &str) {
        let Some(s) = self.s.as_mut() else { return };
        let Some(root) = s.root.clone() else { return };
        if let Err(e) = std::fs::write(root.join(WAITING_MARK), "") {
            tracing::error!(error = %e, "could not mark the rip as waiting");
        }
        let id = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let n = s.ripped.as_ref().map_or(0, |r| r.files.len());
        s.stage = CdStage::Done;
        s.summary = Some(format!(
            "{n} {} ripped and kept safe. The album's name, cover and lyrics will be added once they can be looked up.",
            if n == 1 { "track" } else { "tracks" }
        ));
        s.ripped = None;
        s.waiting_id = None;
        let damaged = damage_text(&root);
        self.waiting.insert(
            id,
            WaitingEntry {
                ripped: ripped_text(&root),
                status: damaged.clone().unwrap_or_else(|| why.into()),
                dir: root,
                needs_you: false,
                damaged: damaged.is_some(),
            },
        );
    }

    /// Remove a folder in our staging area (never anything else).
    /// A session is let go: tracks it kept from an interrupted rip go too.
    fn retire(&self, s: Option<Session>) {
        if let Some(s) = s
            && s.partial.is_some()
            && let Some(root) = &s.root
        {
            self.discard_dir(root);
        }
    }

    fn discard_dir(&self, dir: &Path) {
        let Some(staging) = self.staging() else {
            return;
        };
        if dir.starts_with(&staging) && dir != staging {
            if let Err(e) = std::fs::remove_dir_all(dir) {
                tracing::warn!(error = %e, dir = %dir.display(), "could not remove staging folder");
            }
        } else {
            tracing::error!(dir = %dir.display(), "refusing to remove a folder outside staging");
        }
    }

    // ---- waiting albums -----------------------------------------------

    fn load_waiting(&mut self) {
        let Some(staging) = self.staging() else {
            return;
        };
        let Ok(entries) = std::fs::read_dir(&staging) else {
            return;
        };
        for e in entries.flatten() {
            let dir = e.path();
            if !dir.join(WAITING_MARK).is_file() {
                continue;
            }
            let id = e.file_name().to_string_lossy().into_owned();
            let damaged = damage_text(&dir);
            self.waiting.insert(
                id,
                WaitingEntry {
                    ripped: ripped_text(&dir),
                    status: damaged
                        .clone()
                        .unwrap_or_else(|| "Waiting for the internet to look up the album.".into()),
                    dir,
                    needs_you: false,
                    damaged: damaged.is_some(),
                },
            );
        }
    }

    /// The user's answer: this rip goes (its staging folder is deleted).
    fn remove_waiting(&mut self, id: &str) {
        let key = waiting_key(id);
        if self.sessions.remove(&key).is_some() && self.drive.as_deref() == Some(key.as_str()) {
            self.drive = self.view.drives.first().map(|d| d.path.clone());
        }
        if let Some(entry) = self.waiting.remove(id) {
            tracing::info!(id, "waiting rip removed by the user");
            self.discard_dir(&entry.dir);
        }
        self.dirty = true;
    }

    fn open_waiting(&mut self, id: &str) {
        let key = waiting_key(id);
        if self.sessions.contains_key(&key) {
            self.drive = Some(key);
            return;
        }
        let Some(entry) = self.waiting.get(id) else {
            return;
        };
        if entry.damaged {
            return;
        }
        let Some((disc, ripped, states)) = load_ripped(&entry.dir) else {
            return;
        };
        self.next_sid += 1;
        let mut s = Session::new(self.next_sid, None);
        s.keep_errors = entry.dir.join("keep-errors").is_file();
        s.root = Some(entry.dir.clone());
        s.waiting_id = Some(id.to_string());
        s.selected = states.keys().copied().collect();
        s.states = states;
        s.disc = disc;
        s.ripped = Some(ripped);
        s.stage = CdStage::Finishing;
        s.status = "Looking up the album...".into();
        self.enter(&key);
        self.s = Some(s);
        self.start_lookup(None);
        self.leave();
        self.drive = Some(key);
    }

    /// A disc whose lookup failed (no internet, a dropped request) is looked
    /// up again every [`LOOKUP_RETRY`] until it is known.
    fn retry_lookups(&mut self) {
        let due: Vec<String> = self
            .sessions
            .iter()
            .filter(|(_, s)| {
                matches!(s.lookup, Lookup::Offline | Lookup::Busy | Lookup::Failed)
                    && s.own_names.is_none()
                    && s.waiting_id.is_none()
                    && s.disc.disc_id.is_some()
                    && matches!(
                        s.stage,
                        CdStage::Ready | CdStage::Ripping | CdStage::Measuring
                    )
                    && s.looked_up_at.is_none_or(|t| t.elapsed() >= LOOKUP_RETRY)
            })
            .map(|(k, _)| k.clone())
            .collect();
        for key in due {
            self.enter(&key);
            if let Some(s) = self.s.as_mut()
                && s.stage == CdStage::Ready
            {
                s.status = "Looking up this CD again...".into();
            }
            self.start_lookup(None);
            self.leave();
        }
    }

    fn maybe_retry(&mut self) {
        if self.retry_running || self.last_retry.is_some_and(|t| t.elapsed() < RETRY_WAITING) {
            return;
        }
        let jobs: Vec<(String, PathBuf)> = self
            .waiting
            .iter()
            .filter(|(id, w)| {
                !w.needs_you && !w.damaged && !self.sessions.contains_key(&waiting_key(id))
            })
            .map(|(id, w)| (id.clone(), w.dir.clone()))
            .collect();
        if jobs.is_empty() {
            return;
        }
        let Some(music) = self.music_folder() else {
            return;
        };
        self.retry_running = true;
        self.last_retry = Some(Instant::now());
        let client = self.client.clone();
        let settings = self.settings.clone();
        let mut prefer = self.sibling_releases();
        let db = self.library_db.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            prefer.extend(library_releases(db).await);
            for (id, dir) in jobs {
                let update = file_waiting(&client, &settings, &prefer, &music, &dir).await;
                // The next waiting disc may be the other CD of this one.
                if let WaitingUpdate::Filed(Some(r), _) = &update {
                    prefer.push(r.clone());
                }
                let offline = matches!(
                    &update,
                    WaitingUpdate::Still {
                        needs_you: false,
                        ..
                    }
                );
                let _ = tx.send(Msg::Waiting { id, update });
                if offline {
                    break;
                }
            }
            let _ = tx.send(Msg::RetryDone);
        });
    }

    fn waiting_update(&mut self, id: String, update: WaitingUpdate) {
        match update {
            WaitingUpdate::Filed(release, later) => {
                self.waiting.remove(&id);
                self.filed_releases.extend(release);
                if !later.is_empty() {
                    let _ = self.core.send(Internal::LyricsLater(later));
                }
            }
            WaitingUpdate::Still { status, needs_you } => {
                if let Some(w) = self.waiting.get_mut(&id) {
                    w.status = status;
                    w.needs_you = needs_you;
                    // Not tried again until removed (rip the CD again).
                    w.damaged = damage_text(&w.dir).is_some();
                }
            }
        }
    }

    // ---- the screen ---------------------------------------------------

    fn publish(&mut self) {
        if !self.polled_once {
            // Until the drives answer the screen would show none: wait
            // (`polled` publishes the first screen).
            return;
        }
        self.dirty = false;
        self.leave();
        // A finished waiting album that was closed: show a drive again.
        if self
            .drive
            .as_ref()
            .is_some_and(|k| k.starts_with("waiting:") && !self.sessions.contains_key(k))
        {
            self.drive = self.view.drives.first().map(|d| d.path.clone());
        }
        // Drives unplugged while their album is still being finished stay
        // listed (else the album could not be seen or answered for).
        self.view.drives.retain(|d| !d.unplugged);
        let present: HashSet<String> = self.view.drives.iter().map(|d| d.path.clone()).collect();
        for (key, s) in &self.sessions {
            if s.drive.is_some() && !present.contains(key) {
                self.view.drives.push(CdDrive {
                    path: key.clone(),
                    name: self
                        .drive_names
                        .get(key)
                        .cloned()
                        .unwrap_or_else(|| key.clone()),
                    unplugged: true,
                    ..CdDrive::default()
                });
            }
        }
        for d in &mut self.view.drives {
            match self.sessions.get(&d.path) {
                Some(s) => {
                    d.album = s.album_name();
                    d.state = s.short_state();
                    d.needs_you = s.stage == CdStage::Asking || s.warning().is_some();
                    d.progress = (s.stage == CdStage::Ripping).then(|| s.rip_percent());
                    d.busy = matches!(
                        s.stage,
                        CdStage::Measuring | CdStage::Ripping | CdStage::Finishing
                    );
                }
                None => {
                    let has_disc = self.keys.get(&d.path).copied().flatten().is_some();
                    d.album = String::new();
                    d.tray_open = !has_disc && self.trays_open.contains(&d.path);
                    d.checking = !has_disc && !d.tray_open && self.checking.contains_key(&d.path);
                    d.state = if has_disc {
                        "Reading"
                    } else if d.tray_open {
                        "Tray open"
                    } else if d.checking {
                        "Checking"
                    } else {
                        "Empty"
                    }
                    .into();
                    d.needs_you = false;
                    d.busy = false;
                    d.progress = None;
                }
            }
        }
        if let Some(key) = self.drive.clone() {
            self.enter(&key);
        }
        self.render();
        self.leave();
        self.sink.send(Event::Cd(Box::new(self.view.clone())));
    }

    fn render(&mut self) {
        let asking = self
            .s
            .as_ref()
            .is_some_and(|s| s.stage == CdStage::Asking && s.replace.is_none());
        let hint = if asking {
            self.album_folder_hint()
        } else {
            PathBuf::new()
        };
        let already = self.already_in_music();
        let v = &mut self.view;
        v.already = already;
        v.drive = self.drive.clone();
        v.waiting = self
            .waiting
            .iter()
            .map(|(id, w)| WaitingAlbum {
                id: id.clone(),
                tracks: pipeline::staged_tracks(&w.dir.join("disc"))
                    .map(|t| t.len())
                    .unwrap_or(0),
                ripped: w.ripped.clone(),
                status: w.status.clone(),
                needs_you: w.needs_you,
            })
            .collect();
        let Some(s) = &self.s else {
            let has_disc = self
                .drive
                .as_ref()
                .is_some_and(|d| self.keys.get(d).copied().flatten().is_some());
            v.stage = if v.drives.is_empty() {
                CdStage::NoDrive
            } else {
                CdStage::NoDisc
            };
            v.status = match (v.drives.is_empty(), has_disc) {
                (true, _) => "No CD drive was found. Plug in the drive and wait a moment.".into(),
                (false, false) => "Put a CD in the drive. After the tray closes, it takes a few seconds to show up here.".into(),
                (false, true) => "Reading the CD...".into(),
            };
            v.looking_up = has_disc && !v.drives.is_empty();
            v.album = None;
            v.tracks.clear();
            v.choices.clear();
            v.ask_names = false;
            v.question = None;
            v.summary = None;
            v.problem = None;
            v.warning = None;
            return;
        };
        v.warning = s.warning();
        v.stage = s.stage;
        v.status = s.status.clone();
        v.looking_up = s.stage == CdStage::Reading
            || s.fallback_pending
            || (matches!(s.lookup, Lookup::Pending)
                && s.own_names.is_none()
                && matches!(s.stage, CdStage::Ready | CdStage::Asking));
        v.problem = s.problem.clone();
        v.summary = s.summary.clone();
        let rel_artist = s
            .identified()
            .map(|i| pipeline::release_artist(&i.release))
            .unwrap_or_default();
        let titles: BTreeMap<u32, (String, String)> = s
            .identified()
            .and_then(|id| {
                id.release
                    .media
                    .iter()
                    .find(|m| m.position == id.medium_position)
            })
            .map(|m| {
                m.tracks
                    .iter()
                    .map(|t| {
                        let artist = if t.artist_credit.is_empty() {
                            rel_artist.clone()
                        } else {
                            pipeline::credit_text(&t.artist_credit)
                        };
                        (t.position, (t.title.clone(), artist))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let titles: BTreeMap<u32, (String, String)> = match &s.own_names {
            Some(n) => n
                .tracks
                .iter()
                .map(|(k, (t, a))| {
                    (
                        *k,
                        (t.clone(), a.clone().unwrap_or_else(|| n.artist.clone())),
                    )
                })
                .collect(),
            None => titles,
        };
        v.album = match (&s.own_names, s.identified()) {
            (Some(n), _) => Some(CdAlbum {
                title: n.album.clone(),
                artist: n.artist.clone(),
                year: n.year,
                thumb: None,
            }),
            (None, Some(id)) => Some(CdAlbum {
                title: id.release.title.clone(),
                artist: pipeline::release_artist(&id.release),
                year: year_of(id.release.date.as_deref()),
                thumb: s.thumb.clone(),
            }),
            (None, None) => (s.stage != CdStage::Reading).then(|| CdAlbum {
                title: if s.album_pending() {
                    LOOKING_UP_ALBUM
                } else {
                    UNKNOWN_ALBUM
                }
                .into(),
                artist: String::new(),
                year: None,
                thumb: None,
            }),
        };
        v.tracks = s
            .disc
            .tracks
            .iter()
            .filter(|t| !t.is_data)
            .filter(|t| s.waiting_id.is_none() || s.states.contains_key(&t.number))
            .map(|t| CdTrack {
                number: t.number,
                title: titles
                    .get(&t.number)
                    .map(|(t, _)| t.clone())
                    .unwrap_or_else(|| format!("Track {:02}", t.number)),
                artist: titles
                    .get(&t.number)
                    .map(|(_, a)| a.clone())
                    .unwrap_or_default(),
                duration_ms: t.duration_ms().unwrap_or(0),
                selected: s.selected.contains(&t.number),
                state: s.states.get(&t.number).copied().unwrap_or_default(),
            })
            .collect();
        v.choices = match (&s.lookup, &s.own_names) {
            (Lookup::Found(id), None) if id.candidates.len() > 1 => id
                .candidates
                .iter()
                .map(|c| ReleaseChoice {
                    release_id: c.release_id.clone(),
                    title: c.title.clone(),
                    artist: c.artist.clone(),
                    year: year_of(c.date.as_deref()),
                    country: c.country.clone(),
                    label: c.label.clone(),
                    formats: c.formats.clone(),
                    track_count: c.track_count,
                })
                .collect(),
            _ => Vec::new(),
        };
        v.chosen_release = s.identified().map(|i| i.release.id.clone());
        v.join_offer = s.join_offer.clone().filter(|_| !s.join_answered);
        v.ask_names =
            matches!(s.lookup, Lookup::NotFound) && s.own_names.is_none() && !s.fallback_pending;
        v.question = if s.stage != CdStage::Asking {
            None
        } else if !s.possible_errors().is_empty() && !s.keep_errors {
            Some(CdQuestion::PossibleErrors {
                tracks: s.possible_errors(),
                same_twice: s.same_twice_asked(),
            })
        } else if s.replace.is_none() && s.ripped.is_some() && !v.ask_names {
            Some(CdQuestion::AlreadyInLibrary { folder: hint })
        } else {
            None
        };
    }

    /// The album's folder for the "already in your music" question.
    fn album_folder_hint(&self) -> PathBuf {
        let Some(s) = &self.s else {
            return PathBuf::new();
        };
        let Some(r) = &s.ripped else {
            return PathBuf::new();
        };
        let naming = options::naming(&self.settings);
        let plan = match (&s.own_names, s.identified()) {
            (Some(n), _) => pipeline::plan_own_names(&s.disc, &r.files, n, &naming),
            (None, Some(id)) => {
                pipeline::plan_album(id, &r.files, &options::tags(&self.settings), &naming)
            }
            _ => return PathBuf::new(),
        };
        plan.map(|p| p.album_dir).unwrap_or_default()
    }
}

/// Tag and move the album; with `replace`, the old album's files are moved
/// aside first and removed only after the new ones are in place.
fn file_album(
    music: &Path,
    plan: &AlbumPlan,
    extras: &pipeline::Extras,
    rip: &RipFiles,
    opts: &pipeline::FinishOptions,
    replace: bool,
    root: Option<&Path>,
) -> Result<pipeline::Finished, String> {
    let mut aside = Vec::new();
    let aside_dir = root.map(|r| {
        let name = r
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        music.join(STAGING_DIR).join(format!("replaced-{name}"))
    });
    if replace && let Some(dir) = &aside_dir {
        let album_dir = music.join(&plan.album_dir);
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let entries = std::fs::read_dir(&album_dir).map_err(|e| e.to_string())?;
        for e in entries.flatten() {
            let p = e.path();
            if !p.is_file() {
                continue;
            }
            let to = dir.join(e.file_name());
            if let Err(err) = std::fs::rename(&p, &to) {
                put_back(&aside);
                return Err(err.to_string());
            }
            aside.push((p, to));
        }
    }
    match pipeline::finish(music, plan, extras, rip, opts) {
        Ok(done) => {
            regain_set(music, plan);
            if let Some(dir) = aside_dir.filter(|_| !aside.is_empty()) {
                let _ = std::fs::remove_dir_all(dir);
            }
            if let Some(r) = root {
                // Our own leftovers (markers); the move removed the rest.
                for f in [WAITING_MARK, "keep-errors"] {
                    let _ = std::fs::remove_file(r.join(f));
                }
                let _ = std::fs::remove_dir(r);
                let _ = std::fs::remove_dir(music.join(STAGING_DIR));
            }
            Ok(done)
        }
        Err(e) => {
            put_back(&aside);
            if let Some(dir) = aside_dir {
                let _ = std::fs::remove_dir(dir);
            }
            Err(e.to_string())
        }
    }
}

/// Another disc of this album is already in the music folder: measure the
/// album's volume again over all of its discs (decided 8 Dec 2026). The album
/// is filed either way.
fn regain_set(music: &Path, plan: &AlbumPlan) {
    if plan.album_root == plan.album_dir {
        return;
    }
    let Some(release) = plan
        .tracks
        .first()
        .and_then(|t| t.tags.first("MUSICBRAINZ_ALBUMID"))
    else {
        return;
    };
    match pipeline::regain_set(music, &plan.album_root, release) {
        Ok(0) => {}
        Ok(n) => tracing::info!(files = n, "album volume measured over every disc"),
        Err(e) => tracing::warn!(error = %e, "album volume over every disc failed"),
    }
}

fn put_back(aside: &[(PathBuf, PathBuf)]) {
    for (orig, moved) in aside {
        if let Err(e) = std::fs::rename(moved, orig) {
            tracing::error!(error = %e, file = %orig.display(), "could not put a file back");
        }
    }
}

/// Try to file a waiting album without asking anything.
async fn file_waiting<T: Transport>(
    client: &Client<T>,
    settings: &Settings,
    prefer: &[String],
    music: &Path,
    root: &Path,
) -> WaitingUpdate {
    let still = |status: &str, needs_you| WaitingUpdate::Still {
        status: status.into(),
        needs_you,
    };
    if let Some(text) = damage_text(root) {
        return still(&text, false);
    }
    let Some((disc, ripped, _)) = load_ripped(root) else {
        return still(
            "The ripped files could not be read. Rip the CD again, then remove this rip.",
            false,
        );
    };
    let mb = MusicBrainz::new(client.clone());
    let mut prefs = options::preferences(settings);
    prefs.prefer_releases = prefer.to_vec();
    let album = match pipeline::identify(&mb, &disc, &prefs, None).await {
        // The best fit, as for a CD in the drive.
        Ok(a) => a,
        Err(PipelineError::NotFound { .. } | PipelineError::NoDiscId) => {
            return match find_names(client, &disc, settings.metadata.gnudb_contact.as_deref()).await
            {
                Some(names) => {
                    match pipeline::plan_own_names(
                        &disc,
                        &ripped.files,
                        &names,
                        &options::naming(settings),
                    ) {
                        Ok(plan) => file_plan(client, settings, music, root, &ripped, plan).await,
                        Err(_) => still("Open it to finish adding it.", true),
                    }
                }
                None => still("Not in any CD database: open it to type its name.", true),
            };
        }
        Err(PipelineError::Net(NetError::Offline { .. })) => {
            return still("Waiting for the internet to look up the album.", false);
        }
        Err(PipelineError::Net(NetError::Busy { .. })) => {
            return still(
                "Waiting for MusicBrainz, which is busy, to look up the album.",
                false,
            );
        }
        Err(e) => {
            tracing::warn!(error = %e, "waiting album lookup failed");
            return still("The album could not be looked up yet.", false);
        }
    };
    let plan = match pipeline::plan_album(
        &album,
        &ripped.files,
        &options::tags(settings),
        &options::naming(settings),
    ) {
        Ok(p) => p,
        Err(e) => {
            tracing::error!(error = %e, "waiting album could not be planned");
            return still("Open it to finish adding it.", true);
        }
    };
    match file_plan(client, settings, music, root, &ripped, plan).await {
        WaitingUpdate::Filed(_, later) => {
            WaitingUpdate::Filed(Some(album.release.id.clone()), later)
        }
        other => other,
    }
}

/// Tag and file a planned waiting album (no questions asked).
async fn file_plan<T: Transport>(
    client: &Client<T>,
    settings: &Settings,
    music: &Path,
    root: &Path,
    ripped: &Ripped,
    plan: AlbumPlan,
) -> WaitingUpdate {
    let still = |status: &str, needs_you| WaitingUpdate::Still {
        status: status.into(),
        needs_you,
    };
    if !plan.conflicts(music).is_empty() {
        return still("Already in your music: open it to choose.", true);
    }
    let extras = pipeline::fetch_extras(client, &plan, &options::extras(settings)).await;
    let rip = RipFiles {
        log: ripped.log.clone(),
        cue: ripped.cue.clone(),
        staging_dir: Some(ripped.disc_dir.clone()),
    };
    let fopts = options::finish(settings);
    let music = music.to_path_buf();
    let root = root.to_path_buf();
    let result = tokio::task::spawn_blocking(move || {
        file_album(&music, &plan, &extras, &rip, &fopts, false, Some(&root))
    })
    .await;
    match result {
        Ok(Ok(f)) => WaitingUpdate::Filed(
            None,
            if f.lyrics_offline {
                f.moved.tracks
            } else {
                Vec::new()
            },
        ),
        Ok(Err(e)) => {
            tracing::error!(error = %e, "waiting album could not be filed");
            still("Open it to finish adding it.", true)
        }
        Err(e) => {
            tracing::error!(error = %e, "filing task failed");
            still("The album could not be looked up yet.", false)
        }
    }
}

/// cyanrip's most careful reading (`-P 3`), for "Read again carefully".
const MOST_CAREFUL: u8 = 3;

/// Plain words for a waiting rip with an unusable track file (an older
/// version could leave an empty one), or `None` when every file is fine.
fn damage_text(root: &Path) -> Option<String> {
    let files = pipeline::staged_tracks(&disc_dir_of(root)?).ok()?;
    let bad: Vec<u32> = files
        .iter()
        .filter(|(_, f)| !is_flac(f))
        .map(|(n, _)| *n)
        .collect();
    if bad.is_empty() {
        return None;
    }
    Some(format!(
        "{} of this rip {} damaged, so it can't be added to your music. Put the CD in and rip it again, then remove this rip.",
        tracks_text(&bad),
        if bad.len() == 1 { "is" } else { "are" }
    ))
}

/// Track → EAC CRC of the first rip in a log (re-reads are appended after
/// it, and their own checksums come from their own log).
fn first_crcs(log_text: &str) -> BTreeMap<u32, u32> {
    let first = log_text
        .match_indices("\ncyanrip ")
        .map(|(i, _)| i)
        .next()
        .map_or(log_text, |end| &log_text[..end]);
    sloppy_rip::parse::parse_report(first)
        .disc
        .tracks
        .iter()
        .filter_map(|t| Some((t.number, t.eac_crc?)))
        .collect()
}

/// Whether `path` starts like a FLAC file (a read that failed can leave an
/// empty one behind).
fn is_flac(path: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0u8; 4];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .is_ok()
        && &magic == b"fLaC"
}

/// Releases already in the music folder (from the library index; none if
/// it cannot be read).
async fn library_releases(db: PathBuf) -> Vec<String> {
    tokio::task::spawn_blocking(move || {
        sloppy_library::index::release_ids(&db).unwrap_or_else(|e| {
            tracing::info!(error = %e, "could not read the library's releases");
            Vec::new()
        })
    })
    .await
    .unwrap_or_default()
}

/// MusicBrainz CD stub, then GnuDB (only with a contact email).
async fn find_names<T: Transport>(
    client: &Client<T>,
    disc: &DiscInfo,
    gnudb_contact: Option<&str>,
) -> Option<FoundNames> {
    let disc_id = disc.disc_id.as_deref()?;
    match fallback::cd_stub(client, disc_id).await {
        Ok(Some(n)) => return Some(n),
        Ok(None) => {}
        Err(e) => tracing::info!(error = %e, "CD stub lookup failed"),
    }
    let contact = gnudb_contact.filter(|c| !c.trim().is_empty())?;
    let toc =
        fallback::CddbToc::from_musicbrainz(disc.cddb_id.as_deref()?, &disc.musicbrainz_toc()?)?;
    match fallback::gnudb(client, &toc, contact).await {
        Ok(n) => n,
        Err(e) => {
            tracing::info!(error = %e, "GnuDB lookup failed");
            None
        }
    }
}
