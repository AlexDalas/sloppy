//! What we learn from cyanrip: disc layout, per-track verification, progress.

use std::path::PathBuf;

/// Samples per second on an audio CD.
pub const CD_SAMPLE_RATE: u64 = 44_100;

/// A disc as reported by cyanrip's info mode or the header of its rip log.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DiscInfo {
    /// `cyanrip 0.9.3 (523e132)`.
    pub cyanrip_version: Option<String>,
    pub device_path: Option<String>,
    /// Drive vendor and model as cyanrip reports it, e.g.
    /// `HL-DT-ST BD-RE BP60NB10   1.00 SCSI CD-ROM`.
    pub device_model: Option<String>,
    /// Offset in samples the run used.
    pub offset: Option<i32>,
    /// MusicBrainz disc ID.
    pub disc_id: Option<String>,
    pub cddb_id: Option<String>,
    /// Media catalogue number (barcode) if the disc carries one.
    pub mcn: Option<String>,
    /// MusicBrainz TOC submission URL (info mode only).
    pub musicbrainz_url: Option<String>,
    pub accuraterip: DiscAccurateRip,
    /// Number of tracks on the disc.
    pub disc_tracks: Option<u32>,
    pub tracks: Vec<TrackInfo>,
}

/// Disc-level AccurateRip lookup result (`AccurateRip:` header line).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiscAccurateRip {
    Found,
    NotFound,
    /// Database has the disc ID, but its track count disagrees.
    Mismatch,
    Error,
    Disabled,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrackInfo {
    pub number: u32,
    pub is_data: bool,
    /// Exact length from the sample count.
    pub samples: Option<u64>,
    pub frames: Option<u32>,
    pub pregap_lsn: Option<i64>,
    pub start_lsn: Option<i64>,
    pub end_lsn: Option<i64>,
    pub preemphasis: bool,
    pub isrc: Option<String>,
    /// EAC-compatible CRC32 (rip logs only).
    pub eac_crc: Option<u32>,
    /// How many times the track was read to get a stable checksum (`-Z`).
    pub rip_repeats: Option<u32>,
    /// AccurateRip checksums of what was read (`Accurip v1:`, `v2:`,
    /// `450:`; rip logs only). Kept so the app can check AccurateRip itself
    /// when cyanrip's own lookup failed (decision 0006).
    pub ar_checksums: ArChecksums,
    pub verification: Verification,
    /// Output files cyanrip wrote (or would write) for this track.
    pub files: Vec<PathBuf>,
}

/// Frames before LSN 0 (the 2-second lead-in), added to every MusicBrainz TOC offset.
const LEAD_IN_FRAMES: i64 = 150;
/// Gap between the last audio session and a data session on enhanced CDs.
const DATA_SESSION_GAP_FRAMES: i64 = 11_400;

impl DiscInfo {
    /// The MusicBrainz TOC string (`first+last+leadout+offset1+…`) for the
    /// fuzzy `?toc=` lookup. Only the leading audio tracks count; a trailing
    /// data track (enhanced CD) ends the audio session 11 400 frames before
    /// it starts, as in libdiscid.
    pub fn musicbrainz_toc(&self) -> Option<String> {
        let audio: Vec<&TrackInfo> = self.tracks.iter().take_while(|t| !t.is_data).collect();
        let first = audio.first()?;
        let last = audio.last()?;
        let next_data = self.tracks.get(audio.len()).filter(|t| t.is_data);
        let leadout = match next_data {
            Some(d) => {
                Some(d.start_lsn? + LEAD_IN_FRAMES - DATA_SESSION_GAP_FRAMES).filter(|l| *l > 0)?
            }
            None => last.end_lsn? + 1 + LEAD_IN_FRAMES,
        };
        let mut toc = format!("{}+{}+{leadout}", first.number, last.number);
        for t in &audio {
            toc.push_str(&format!("+{}", t.start_lsn? + LEAD_IN_FRAMES));
        }
        Some(toc)
    }

    /// Number of audio tracks.
    pub fn audio_track_count(&self) -> usize {
        self.tracks.iter().filter(|t| !t.is_data).count()
    }
}

impl TrackInfo {
    pub fn duration_ms(&self) -> Option<u64> {
        self.samples.map(|s| s * 1000 / CD_SAMPLE_RATE)
    }
}

/// Per-track AccurateRip result, mapped to what the user is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Verification {
    /// Matches the database. `confidence` is how many other rips agree.
    Verified { confidence: u32, version: ArVersion },
    /// Matches only when the first and last 5 frames are ignored ("450"
    /// checksum): most of the track is right.
    PartlyVerified { confidence: u32 },
    /// The disc is in the database but this track's checksum is not: a bad
    /// read or a different pressing. Shown as "Possible errors".
    NotMatched,
    /// The disc is not in the database, so there is nothing to compare with.
    NotInDatabase,
    /// AccurateRip was switched off.
    Disabled,
    /// Info mode, or the log did not say.
    #[default]
    Unknown,
}

/// A track's AccurateRip checksums as cyanrip logged them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ArChecksums {
    pub v1: Option<u32>,
    pub v2: Option<u32>,
    /// v1 over frame 450 only (for "partly verified"); cyanrip logs it
    /// only when no v1/v2 match was found.
    pub v1_450: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArVersion {
    V1,
    V2,
}

/// The finish report at the end of a rip log.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RipSummary {
    /// `Tracks ripped accurately: a/b`.
    pub accurate: Option<(u32, u32)>,
    pub partly_accurate: Option<(u32, u32)>,
    /// `Ripping errors: N` (frames that could not be read cleanly).
    pub ripping_errors: Option<u32>,
    pub finished_at: Option<String>,
    /// Tracks that printed `Track N ripped and encoded successfully!`.
    pub tracks_succeeded: Vec<u32>,
}

/// A parsed cyanrip log file (or the stdout of a rip).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RipLog {
    pub disc: DiscInfo,
    pub summary: RipSummary,
    /// Lines that say something went wrong, in order.
    pub problems: Vec<Problem>,
}

/// Something cyanrip said went wrong, recognised from its output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// `-s` missing; cyanrip refuses to rip.
    OffsetUnset,
    /// The drive could not be opened (busy, no permission, no disc).
    CannotOpenDrive(String),
    /// The disc was taken out or changed during the rip.
    MediaChanged,
    /// Stopped on request before finishing.
    Stopped,
    /// A frame could not be read (`cdio error`, `Frame read failed!`).
    ReadError(String),
    /// Encoding or file writing failed.
    EncodeError(String),
    /// Could not create the output files.
    CannotWrite(String),
    /// Offset search could not run or found nothing.
    OffsetNotFound(String),
}

/// A live update while cyanrip runs, parsed from one output line.
#[derive(Debug, Clone, PartialEq)]
pub enum ProgressLine {
    /// A track is about to be read (`Track N info:` in rip mode).
    TrackStarting {
        track: u32,
    },
    /// `Ripping and encoding track N, progress - P%, ETA - …, errors - E`.
    TrackProgress {
        track: u32,
        percent: f32,
        eta_secs: Option<u32>,
        errors: u32,
    },
    /// Re-reading a track to confirm its checksum (`-Z`).
    Repeating {
        track: Option<u32>,
        detail: String,
    },
    TrackDone {
        track: u32,
    },
    /// `-f`: an offset candidate or the final result.
    OffsetCandidate {
        offset: i32,
    },
    OffsetFound {
        offset: i32,
        confidence: u32,
    },
    Problem(Problem),
}
