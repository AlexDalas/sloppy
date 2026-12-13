//! Reading audio CDs through cyanrip.
//!
//! cyanrip does the reading, error correction, AccurateRip verification and
//! FLAC encoding. This crate runs it, follows its progress, and reads its log.
//! [`accuraterip`] can redo the AccurateRip check from the log when
//! cyanrip's own lookup failed (decision 0006).
//! Everything else talks to the [`Ripper`] trait so tests can use a fake.

pub mod accuraterip;
pub mod ctdb;
pub mod cyanrip;
pub mod drives;
pub mod model;
pub mod offset_search;
pub mod offsets;
pub mod parse;

use std::future::Future;
use std::path::{Path, PathBuf};

pub use drives::{DiscSensor, Drive, SystemDrives, Tray};
pub use model::*;
pub use sloppy_tools::CancellationToken;
use tokio::sync::mpsc;

/// Highest cyanrip paranoia level (`-P 3`, cyanrip's default).
pub const MAX_PARANOIA: u8 = 3;

#[derive(Debug, thiserror::Error)]
pub enum RipError {
    #[error(transparent)]
    Tool(#[from] sloppy_tools::ToolError),
    #[error("cyanrip reported a problem: {0:?}")]
    Problem(Problem),
    #[error("the rip was stopped")]
    Cancelled,
    #[error("tracks {missing:?} were not ripped")]
    Incomplete { missing: Vec<u32>, log: Box<RipLog> },
    #[error("cyanrip gave no usable output (exit code {code:?})")]
    NoOutput { code: Option<i32> },
    #[error("could not prepare {path}: {source}")]
    Staging {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("invalid request: {0}")]
    InvalidRequest(String),
}

/// What to rip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RipRequest {
    pub drive: String,
    /// Read offset in samples (`-s`). Always required by cyanrip for rips.
    pub offset: i32,
    /// Empty folder cyanrip writes into. Callers delete it on failure.
    pub staging_dir: PathBuf,
    /// Track numbers to rip; empty means all.
    pub tracks: Vec<u32>,
    /// 0 to 3 (`-P`).
    pub paranoia: u8,
    /// Frame retries (`-r`).
    pub retries: u32,
    pub eject_when_done: bool,
}

/// A finished rip, with files in the staging folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RipOutcome {
    pub log: RipLog,
    /// cyanrip's own log file (kept as `rip.log` in the album folder).
    pub log_file: PathBuf,
    pub cue_file: Option<PathBuf>,
    /// (track number, FLAC path) for each ripped track.
    pub files: Vec<(u32, PathBuf)>,
}

/// A drive offset measured on one disc.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeasuredOffset {
    /// The most confident match: the most common pressing's alignment,
    /// which is not always this disc's.
    pub offset: i32,
    /// AccurateRip confidence (or, from `cyanrip -f`, tracks that agreed).
    pub confidence: u32,
    /// Every offset the disc matched AccurateRip at (`offset` included);
    /// the drive's offset is one of them (see [`offsets::decide`]).
    pub matches: Vec<i32>,
}

/// The ripping backend. The real one is [`cyanrip::Cyanrip`].
pub trait Ripper: Send + Sync {
    /// Read the disc layout and IDs without ripping (`cyanrip -I`).
    fn disc_info(
        &self,
        drive: &str,
        cancel: CancellationToken,
    ) -> impl Future<Output = Result<DiscInfo, RipError>> + Send;

    /// Rip to FLAC in `req.staging_dir`, reporting progress as it goes.
    fn rip(
        &self,
        req: &RipRequest,
        progress: mpsc::UnboundedSender<ProgressLine>,
        cancel: CancellationToken,
    ) -> impl Future<Output = Result<RipOutcome, RipError>> + Send;

    /// Measure the drive's read offset (`cyanrip -f`). Needs a disc that is in
    /// the AccurateRip database.
    fn find_offset(
        &self,
        drive: &str,
        progress: mpsc::UnboundedSender<ProgressLine>,
        cancel: CancellationToken,
    ) -> impl Future<Output = Result<MeasuredOffset, RipError>> + Send;

    /// The tracks a rip in `staging_dir` finished before it ended early
    /// (see [`cyanrip::salvage`]).
    fn salvage(&self, staging_dir: &Path) -> Option<RipOutcome> {
        cyanrip::salvage(staging_dir)
    }
}
