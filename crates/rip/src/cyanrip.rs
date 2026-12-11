//! The real [`Ripper`]: runs cyanrip as a child process.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use sloppy_tools::{CancellationToken, Invocation, Output, ToolPath};
use tokio::sync::mpsc;

use crate::parse::{parse_progress, parse_report};
use crate::{
    DiscInfo, MAX_PARANOIA, MeasuredOffset, Problem, ProgressLine, RipError, RipOutcome,
    RipRequest, Ripper,
};

pub const TOOL_NAME: &str = "cyanrip";

/// What `cyanrip -V` prints for the pinned release (v0.9.3.1 reports 0.9.3).
pub const PINNED_VERSION_PREFIX: &str = "cyanrip 0.9.3 ";

/// Folder (inside the staging dir) and file names we ask cyanrip to use.
pub const DISC_DIR: &str = "disc";
pub const LOG_NAME: &str = "rip";

#[derive(Debug, Clone)]
pub struct Cyanrip {
    program: PathBuf,
    env: Vec<(OsString, OsString)>,
}

impl Cyanrip {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            env: Vec::new(),
        }
    }

    /// Extra environment for every run (used by tests to drive the fake).
    pub fn with_env(mut self, key: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// Find cyanrip (configured path, bundled, then PATH).
    pub fn locate(configured: Option<&Path>) -> Result<(Self, ToolPath), RipError> {
        let found = sloppy_tools::locate(TOOL_NAME, configured)?;
        Ok((Self::new(found.path.clone()), found))
    }

    fn invocation(&self) -> Invocation {
        self.env
            .iter()
            .fold(Invocation::new(TOOL_NAME, &self.program), |inv, (k, v)| {
                inv.env(k, v)
            })
    }

    /// `cyanrip -V`, e.g. `cyanrip 0.9.3 (523e132)`.
    pub async fn version(&self) -> Result<String, RipError> {
        let (fin, out) =
            sloppy_tools::run_collect(self.invocation().arg("-V"), CancellationToken::new())
                .await?;
        out.iter()
            .map(Output::text)
            .find(|l| l.starts_with("cyanrip "))
            .map(str::to_string)
            .ok_or(RipError::NoOutput { code: fin.code })
    }

    /// The arguments for a rip, exposed for tests and diagnostics.
    pub fn rip_args(req: &RipRequest) -> Vec<OsString> {
        let mut a: Vec<OsString> = vec![
            "-N".into(), // no MusicBrainz: the app does metadata
            "-U".into(), // no cover art download: the app does covers
            "-G".into(), // no cover embedding
            "-d".into(),
            req.drive.clone().into(),
            "-s".into(),
            req.offset.to_string().into(),
            "-o".into(),
            "flac".into(),
            "-P".into(),
            req.paranoia.min(MAX_PARANOIA).to_string().into(),
            "-r".into(),
            req.retries.to_string().into(),
            "-D".into(),
            DISC_DIR.into(),
            "-F".into(),
            "{track}".into(),
            "-L".into(),
            LOG_NAME.into(),
            "-M".into(),
            LOG_NAME.into(),
        ];
        if !req.tracks.is_empty() {
            let list: Vec<String> = req.tracks.iter().map(u32::to_string).collect();
            a.push("-l".into());
            a.push(list.join(",").into());
        }
        if req.eject_when_done {
            a.push("-Q".into());
        }
        a
    }
}

/// Forward parsed progress while collecting the full stdout text.
async fn follow(
    mut rx: mpsc::UnboundedReceiver<Output>,
    progress: Option<mpsc::UnboundedSender<ProgressLine>>,
) -> String {
    let mut all = String::new();
    while let Some(line) = rx.recv().await {
        if let (Some(p), Some(parsed)) = (&progress, parse_progress(line.text())) {
            let _ = p.send(parsed);
        }
        all.push_str(line.text());
        all.push('\n');
    }
    all
}

/// Problems that mean the run failed outright.
fn fatal(problems: &[Problem]) -> Option<Problem> {
    problems
        .iter()
        .find(|p| {
            matches!(
                p,
                Problem::OffsetUnset
                    | Problem::CannotOpenDrive(_)
                    | Problem::MediaChanged
                    | Problem::EncodeError(_)
                    | Problem::CannotWrite(_)
            )
        })
        .cloned()
}

impl Ripper for Cyanrip {
    async fn disc_info(
        &self,
        drive: &str,
        cancel: CancellationToken,
    ) -> Result<DiscInfo, RipError> {
        // -A off would skip the AccurateRip lookup; keep it so the UI can say
        // early whether verification will be possible.
        let inv = self
            .invocation()
            .args(["-I", "-N", "-U", "-d", drive])
            .current_dir(std::env::temp_dir());
        let (tx, rx) = mpsc::unbounded_channel();
        let reader = tokio::spawn(follow(rx, None));
        let fin = sloppy_tools::run(inv, tx, cancel).await?;
        let text = reader.await.unwrap_or_default();
        if fin.cancelled {
            return Err(RipError::Cancelled);
        }
        let log = parse_report(&text);
        if let Some(p) = fatal(&log.problems) {
            return Err(RipError::Problem(p));
        }
        if log.disc.disc_id.is_none() || log.disc.tracks.is_empty() {
            return Err(RipError::NoOutput { code: fin.code });
        }
        Ok(log.disc)
    }

    async fn rip(
        &self,
        req: &RipRequest,
        progress: mpsc::UnboundedSender<ProgressLine>,
        cancel: CancellationToken,
    ) -> Result<RipOutcome, RipError> {
        if req.paranoia > MAX_PARANOIA {
            return Err(RipError::InvalidRequest(format!(
                "paranoia {} is above {MAX_PARANOIA}",
                req.paranoia
            )));
        }
        let staging = &req.staging_dir;
        std::fs::create_dir_all(staging).map_err(|source| RipError::Staging {
            path: staging.clone(),
            source,
        })?;
        let disc_dir = staging.join(DISC_DIR);
        if disc_dir.exists() {
            return Err(RipError::InvalidRequest(format!(
                "{} already exists; use an empty staging folder",
                disc_dir.display()
            )));
        }

        let inv = self
            .invocation()
            .args(Self::rip_args(req))
            .current_dir(staging);
        let (tx, rx) = mpsc::unbounded_channel();
        let reader = tokio::spawn(follow(rx, Some(progress)));
        let fin = sloppy_tools::run(inv, tx, cancel).await?;
        let stdout = reader.await.unwrap_or_default();
        if fin.cancelled {
            // Everything in `disc/` came from this run (we refused to start
            // if it existed), so a stopped rip leaves nothing half-finished.
            if let Err(e) = std::fs::remove_dir_all(&disc_dir)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(path = %disc_dir.display(), error = %e, "could not remove a stopped rip");
            }
            return Err(RipError::Cancelled);
        }

        // The log file is the record of truth; stdout is the fallback if
        // cyanrip stopped before creating it.
        let log_file = disc_dir.join(format!("{LOG_NAME}.log"));
        let log = match std::fs::read(&log_file) {
            Ok(bytes) => {
                let mut log = parse_report(&String::from_utf8_lossy(&bytes));
                // Problems printed before the log file opened only reach stdout.
                for p in parse_report(&stdout).problems {
                    if !log.problems.contains(&p) {
                        log.problems.push(p);
                    }
                }
                log
            }
            Err(_) => parse_report(&stdout),
        };
        if let Some(p) = fatal(&log.problems) {
            return Err(RipError::Problem(p));
        }
        if log.disc.tracks.is_empty() {
            return Err(RipError::NoOutput { code: fin.code });
        }

        let wanted: Vec<u32> = if req.tracks.is_empty() {
            // A track that failed has no section in the log, so count from the
            // header's "Disc tracks:" rather than from the sections present.
            let last = log
                .disc
                .disc_tracks
                .or_else(|| log.disc.tracks.iter().map(|t| t.number).max())
                .unwrap_or(0);
            let is_data = |n: u32| log.disc.tracks.iter().any(|t| t.number == n && t.is_data);
            (1..=last).filter(|n| !is_data(*n)).collect()
        } else {
            req.tracks.clone()
        };
        let mut files = Vec::new();
        let mut missing = Vec::new();
        for n in wanted {
            let file = log
                .disc
                .tracks
                .iter()
                .find(|t| t.number == n)
                .and_then(|t| t.files.first())
                .map(|f| staging.join(f));
            match file {
                Some(f) if log.summary.tracks_succeeded.contains(&n) && f.is_file() => {
                    files.push((n, f))
                }
                _ => missing.push(n),
            }
        }
        if !missing.is_empty() {
            return Err(RipError::Incomplete {
                missing,
                log: Box::new(log),
            });
        }
        let cue = disc_dir.join(format!("{LOG_NAME}.cue"));
        Ok(RipOutcome {
            log,
            log_file,
            cue_file: cue.is_file().then_some(cue),
            files,
        })
    }

    async fn find_offset(
        &self,
        drive: &str,
        progress: mpsc::UnboundedSender<ProgressLine>,
        cancel: CancellationToken,
    ) -> Result<MeasuredOffset, RipError> {
        // Run from the temp folder in case cyanrip creates its default folders.
        let inv = self
            .invocation()
            .args(["-f", "-d", drive])
            .current_dir(std::env::temp_dir());
        let (tx, rx) = mpsc::unbounded_channel();
        let reader = tokio::spawn(follow(rx, Some(progress)));
        let fin = sloppy_tools::run(inv, tx, cancel).await?;
        let text = reader.await.unwrap_or_default();
        if fin.cancelled {
            return Err(RipError::Cancelled);
        }
        let mut found = None;
        let mut problem = None;
        for line in text.lines() {
            match parse_progress(line) {
                Some(ProgressLine::OffsetFound { offset, confidence }) => {
                    found = Some(MeasuredOffset {
                        offset,
                        confidence,
                        matches: vec![offset],
                    })
                }
                Some(ProgressLine::Problem(p)) if problem.is_none() => problem = Some(p),
                _ => {}
            }
        }
        match (found, problem) {
            (Some(m), _) => Ok(m),
            (None, Some(p)) => Err(RipError::Problem(p)),
            // cyanrip prints nothing specific when the disc isn't in AccurateRip.
            (None, None) if text.contains("AccurateRip:    not found") => Err(RipError::Problem(
                Problem::OffsetNotFound("disc is not in the AccurateRip database".into()),
            )),
            (None, None) => Err(RipError::NoOutput { code: fin.code }),
        }
    }
}

/// The tracks a rip that ended early (the drive disconnected, cyanrip
/// crashed) finished, from its log in `staging_dir`: cyanrip writes "Track
/// N ripped and encoded successfully!" once a track's file is complete.
/// `None` when no track was finished (or there is no log). The outcome's
/// log has the finished tracks' checksums, as far as it was written.
pub fn salvage(staging_dir: &Path) -> Option<RipOutcome> {
    let log_file = staging_dir.join(DISC_DIR).join(format!("{LOG_NAME}.log"));
    let bytes = std::fs::read(&log_file).ok()?;
    let log = parse_report(&String::from_utf8_lossy(&bytes));
    let files: Vec<(u32, PathBuf)> = log
        .disc
        .tracks
        .iter()
        .filter(|t| log.summary.tracks_succeeded.contains(&t.number))
        .filter_map(|t| Some((t.number, staging_dir.join(t.files.first()?))))
        .filter(|(_, f)| f.is_file())
        .collect();
    if files.is_empty() {
        return None;
    }
    Some(RipOutcome {
        log,
        log_file,
        // Written for the whole rip: not for some of its tracks.
        cue_file: None,
        files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rip_args_follow_the_plan() {
        let req = RipRequest {
            drive: "/dev/sr0".into(),
            offset: 6,
            staging_dir: "/tmp/x".into(),
            tracks: vec![2, 5],
            paranoia: 3,
            retries: 10,
            eject_when_done: true,
        };
        let args: Vec<String> = Cyanrip::rip_args(&req)
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let joined = args.join(" ");
        assert_eq!(
            joined,
            "-N -U -G -d /dev/sr0 -s 6 -o flac -P 3 -r 10 -D disc -F {track} -L rip -M rip -l 2,5 -Q"
        );
    }
}
