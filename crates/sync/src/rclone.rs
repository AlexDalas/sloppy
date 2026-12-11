//! The `Uploader` trait and its rclone implementation.

use std::future::Future;
use std::path::{Path, PathBuf};

use sloppy_tools::{CancellationToken, Invocation, Output, ToolError};
use tokio::sync::mpsc;

use crate::log::{self, Change, Event, Stats};
use crate::target::{Remote, Secret};

/// What went wrong, in the categories the app explains to the user.
#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    #[error(transparent)]
    Tool(#[from] ToolError),
    #[error("the server could not be reached: {0}")]
    Unreachable(String),
    #[error("the server refused the login: {0}")]
    Login(String),
    #[error("the server's identity key is not the one saved: {0}")]
    HostKey(String),
    #[error("the folder was not found on the server: {0}")]
    NoFolder(String),
    #[error("no permission to write there: {0}")]
    NoWrite(String),
    #[error("rclone failed (exit code {code:?}): {message}")]
    Failed { code: Option<i32>, message: String },
    #[error("stopped")]
    Cancelled,
}

/// Sort an rclone error message into a category.
pub fn classify(message: &str) -> SyncError {
    let m = message.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| m.contains(w));
    let msg = message.to_string();
    if has(&[
        "host key mismatch",
        "knownhosts: key mismatch",
        "host key is not",
        "doesn't match pinned",
        "does not match pinned",
    ]) {
        SyncError::HostKey(msg)
    } else if has(&[
        "logon_failure",
        "logon failure",
        "unable to authenticate",
        "authentication failed",
        "account_disabled",
        "password_expired",
        "wrong password",
        "ssh agent requested",
        "couldn't connect to ssh-agent",
        "no key found",
        "failed to read private key",
    ]) {
        SyncError::Login(msg)
    } else if has(&[
        "connection refused",
        "no route to host",
        "network is unreachable",
        "i/o timeout",
        "no such host",
        "connection timed out",
        "connection reset",
        "host is down",
    ]) {
        SyncError::Unreachable(msg)
    } else if has(&[
        "directory not found",
        "object not found",
        "object_name_not_found",
        "object_path_not_found",
        "bad_network_name",
        "no such file",
    ]) {
        SyncError::NoFolder(msg)
    } else if has(&[
        "access_denied",
        "access denied",
        "permission denied",
        "read-only",
    ]) {
        SyncError::NoWrite(msg)
    } else {
        SyncError::Failed {
            code: None,
            message: msg,
        }
    }
}

/// One file of a preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewFile {
    /// Relative to the music folder, `/`-separated.
    pub path: String,
    pub change: Change,
    /// Bytes (0 when unknown, and for files only on the server).
    pub size: u64,
}

/// What a copy would do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Preview {
    pub files: Vec<PreviewFile>,
}

impl Preview {
    /// Bytes that would be sent (new and changed files).
    pub fn bytes(&self) -> u64 {
        self.files
            .iter()
            .filter(|f| matches!(f.change, Change::New | Change::Changed))
            .map(|f| f.size)
            .sum()
    }

    pub fn count(&self, change: Change) -> usize {
        self.files.iter().filter(|f| f.change == change).count()
    }
}

/// What a copy did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sent {
    /// Files copied. With a trash folder rclone moves the old file away
    /// first, so a replaced file counts as new here (the preview says which
    /// were replaced).
    pub new_files: u64,
    pub replaced_files: u64,
    pub bytes: u64,
    /// Files that could not be sent, with rclone's reason.
    pub failed: Vec<(Option<String>, String)>,
}

/// Which way a copy goes. Either way the destination is made the same as
/// the source (decision 0007, option A): files it lacks are copied,
/// changed files replaced, and files only it has removed. Replaced and
/// removed files are moved into [`TRASH_DIR`] there, never deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Direction {
    /// The server is made the same as the music folder.
    #[default]
    Send,
    /// The music folder is made the same as the server.
    Fetch,
}

/// The folder, at the top of the music folder and of the server folder,
/// that replaced and removed files are moved into (one folder per copy,
/// named by its date). Hidden, so neither the app's library nor Navidrome
/// shows its music.
pub const TRASH_DIR: &str = ".sloppy-trash";

/// The note on the server saying which computer sent last (decision 0007).
pub const STAMP_FILE: &str = ".sloppy-sync.json";

/// A copy between the music folder and a server folder.
#[derive(Debug, Clone)]
pub struct Job {
    /// The music folder.
    pub source: PathBuf,
    pub remote: Remote,
    pub direction: Direction,
    /// rclone `--filter` rules, in order ([`music_filters`]).
    pub filters: Vec<String>,
    /// rclone `--bwlimit` value (`2M`), if any.
    pub bwlimit: Option<String>,
    /// The trash folder for this copy, inside [`TRASH_DIR`] (its date).
    pub trash: String,
}

/// Copying to a server. rclone in the app, a fake in tests.
pub trait Uploader: Send + Sync + 'static {
    /// The password in the form rclone reads (`rclone obscure`).
    fn obscure(&self, password: &Secret) -> impl Future<Output = Result<String, SyncError>> + Send;

    /// Can the folder be reached, listed and written to? Writes and removes
    /// one small test file of its own.
    fn check(
        &self,
        remote: &Remote,
        cancel: CancellationToken,
    ) -> impl Future<Output = Result<(), SyncError>> + Send;

    /// Log in to an SFTP server once, trusting the key it offers, and
    /// return that key to be pinned (the connection is then refused if the
    /// server's key ever changes).
    fn pin_host(
        &self,
        remote: &Remote,
        cancel: CancellationToken,
    ) -> impl Future<Output = Result<HostKey, SyncError>> + Send;

    /// What a copy would do, without copying.
    fn preview(
        &self,
        job: &Job,
        cancel: CancellationToken,
    ) -> impl Future<Output = Result<Preview, SyncError>> + Send;

    /// Copy, reporting progress. Nothing is deleted: replaced and removed
    /// files go into the job's trash folder.
    fn send(
        &self,
        job: &Job,
        progress: mpsc::UnboundedSender<Stats>,
        cancel: CancellationToken,
    ) -> impl Future<Output = Result<Sent, SyncError>> + Send;

    /// A small file at the top of the server folder (`None`: not there).
    fn read_file(
        &self,
        remote: &Remote,
        name: &str,
        cancel: CancellationToken,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, SyncError>> + Send;

    /// Write a small file at the top of the server folder.
    fn write_file(
        &self,
        remote: &Remote,
        name: &str,
        bytes: Vec<u8>,
        cancel: CancellationToken,
    ) -> impl Future<Output = Result<(), SyncError>> + Send;

    /// Bytes in the server's trash folder (0 when there is none).
    fn trash_size(
        &self,
        remote: &Remote,
        cancel: CancellationToken,
    ) -> impl Future<Output = Result<u64, SyncError>> + Send;

    /// Delete the server's trash folder and everything in it.
    fn empty_trash(
        &self,
        remote: &Remote,
        cancel: CancellationToken,
    ) -> impl Future<Output = Result<(), SyncError>> + Send;
}

/// An SFTP server's identity, as pinned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostKey {
    /// "algo base64" entries for `SftpTarget::host_keys`.
    pub keys: Vec<String>,
    /// `SHA256:...`, to show the user (it can be checked on the server).
    pub fingerprint: String,
}

/// Music files sent and downloaded, besides FLAC: the app rips FLAC only,
/// but a music folder often holds music from elsewhere too (decision 0008).
pub const MUSIC_EXTENSIONS: [&str; 15] = [
    "flac", "mp3", "m4a", "m4b", "aac", "alac", "ogg", "oga", "opus", "wav", "aif", "aiff", "wv",
    "ape", "wma",
];

/// What is sent from the music folder: music in any common format, lyrics,
/// covers, rip logs and cue sheets; never the staging area of rips still
/// waiting for album info, the trash, nor anything else. Matched without
/// regard to case (`--ignore-case`), so `SONG.MP3` counts too.
pub fn music_filters() -> Vec<String> {
    [
        "- /.sloppy-staging/**",
        "- /.sloppy-trash/**",
        &format!("+ *.{{{}}}", MUSIC_EXTENSIONS.join(",")),
        "+ *.lrc",
        "+ *.txt",
        "+ cover.{jpg,jpeg,png,webp}",
        "+ folder.{jpg,png}",
        "+ rip.log",
        "+ *.cue",
        "- *",
    ]
    .map(String::from)
    .to_vec()
}

/// The name of the test file [`Uploader::check`] writes.
pub const CHECK_FILE: &str = ".sloppy-cd-organiser-write-test";

/// rclone, run as a child process.
#[derive(Debug, Clone)]
pub struct Rclone {
    pub program: PathBuf,
}

impl Rclone {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
        }
    }

    fn invocation(&self, remote: Option<&Remote>) -> Invocation {
        let mut inv = Invocation::new("rclone", &self.program)
            // Never a config file of the user's (nor one written by us).
            .env("RCLONE_CONFIG", "")
            .arg("--ask-password=false");
        if let Some(r) = remote {
            for (k, v) in &r.env {
                inv = inv.env(k, v);
            }
        }
        inv
    }

    /// Run, collecting stdout lines and JSON events; the first error event
    /// decides the error when the exit code is not 0.
    async fn run(
        &self,
        inv: Invocation,
        progress: Option<&mpsc::UnboundedSender<Stats>>,
        cancel: CancellationToken,
    ) -> Result<(Vec<String>, Vec<Event>), SyncError> {
        let (stdout, events, code) = self.run_raw(inv, progress, cancel).await?;
        if code != Some(0) {
            return Err(failure(&events, code));
        }
        Ok((stdout, events))
    }

    /// Run, whatever the exit code (only a cancel is an error here).
    async fn run_raw(
        &self,
        inv: Invocation,
        progress: Option<&mpsc::UnboundedSender<Stats>>,
        cancel: CancellationToken,
    ) -> Result<(Vec<String>, Vec<Event>, Option<i32>), SyncError> {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let run = tokio::spawn(sloppy_tools::run(inv, tx, cancel));
        let mut stdout = Vec::new();
        let mut events = Vec::new();
        // Files copied since the last stats line, sent with the next one.
        let mut copied = Vec::new();
        let mut last = Stats::default();
        while let Some(line) = rx.recv().await {
            match line {
                Output::Stdout(l) => stdout.push(l),
                Output::Stderr(l) => match log::parse_json_line(&l) {
                    Some(Event::Stats(s)) => {
                        if let Some(p) = progress {
                            let _ = p.send(Stats {
                                copied: std::mem::take(&mut copied),
                                ..s.clone()
                            });
                        }
                        last = s.clone();
                        events.push(Event::Stats(s));
                    }
                    Some(e) => {
                        if let Event::Copied { path, .. } = &e {
                            copied.push(path.clone());
                        }
                        events.push(e);
                    }
                    None => {}
                },
            }
        }
        // Files copied after the last stats line.
        if let Some(p) = progress.filter(|_| !copied.is_empty()) {
            let _ = p.send(Stats { copied, ..last });
        }
        let finished = run.await.map_err(|e| SyncError::Failed {
            code: None,
            message: e.to_string(),
        })??;
        if finished.cancelled {
            return Err(SyncError::Cancelled);
        }
        Ok((stdout, events, finished.code))
    }

    fn copy_args(job: &Job) -> Vec<String> {
        let local = job.source.display().to_string();
        let trash = format!("{TRASH_DIR}/{}", job.trash);
        let (from, to, backup) = match job.direction {
            Direction::Send => (local, job.remote.arg.clone(), job.remote.child(&trash).arg),
            Direction::Fetch => (
                job.remote.arg.clone(),
                local,
                job.source
                    .join(TRASH_DIR)
                    .join(&job.trash)
                    .display()
                    .to_string(),
            ),
        };
        // The trash is inside the destination: allowed because the filters
        // leave it out of the copy.
        let mut args = vec![
            "sync".to_string(),
            from,
            to,
            "--backup-dir".into(),
            backup,
            "--use-json-log".into(),
            "-v".into(),
        ];
        if !job.filters.is_empty() {
            args.push("--ignore-case".into());
        }
        for f in &job.filters {
            args.push("--filter".into());
            args.push(f.clone());
        }
        if let Some(b) = &job.bwlimit {
            args.push("--bwlimit".into());
            args.push(b.clone());
        }
        args
    }
}

impl Uploader for Rclone {
    async fn obscure(&self, password: &Secret) -> Result<String, SyncError> {
        let inv = self
            .invocation(None)
            .args(["obscure", "-"])
            .stdin(password.expose().as_bytes().to_vec());
        let (out, _) = self.run(inv, None, CancellationToken::new()).await?;
        out.into_iter()
            .map(|l| l.trim().to_string())
            .find(|l| !l.is_empty())
            .ok_or_else(|| SyncError::Failed {
                code: Some(0),
                message: "rclone obscure printed nothing".into(),
            })
    }

    async fn check(&self, remote: &Remote, cancel: CancellationToken) -> Result<(), SyncError> {
        // Reach and list the folder (an error if it is not there).
        let inv = self.invocation(Some(remote)).args([
            "lsf",
            remote.arg.as_str(),
            "--max-depth",
            "1",
            "--dirs-only",
            "--use-json-log",
        ]);
        self.run(inv, None, cancel.clone()).await?;
        // Write a small file of our own, then remove it again.
        let test = remote.child(CHECK_FILE);
        let inv =
            self.invocation(Some(remote))
                .args(["touch", test.arg.as_str(), "--use-json-log"]);
        self.run(inv, None, cancel.clone()).await?;
        let inv =
            self.invocation(Some(remote))
                .args(["deletefile", test.arg.as_str(), "--use-json-log"]);
        self.run(inv, None, cancel).await?;
        Ok(())
    }

    async fn pin_host(
        &self,
        remote: &Remote,
        cancel: CancellationToken,
    ) -> Result<HostKey, SyncError> {
        // rclone records a pinned key only into a named remote's config
        // file: a throwaway one holding nothing but the remote's type (the
        // login stays in the environment). It is read, then deleted.
        let Some(path) = remote.arg.strip_prefix(":sftp:") else {
            return Err(SyncError::Failed {
                code: None,
                message: "only SFTP servers have a host key".into(),
            });
        };
        let io = |e: std::io::Error| SyncError::Failed {
            code: None,
            message: format!("temporary rclone config: {e}"),
        };
        let dir = tempfile::tempdir().map_err(io)?;
        let config = dir.path().join("pin.conf");
        std::fs::write(&config, "[pin]\ntype = sftp\n").map_err(io)?;
        let mut inv = self.invocation(Some(remote)).args([
            "lsf".to_string(),
            format!("pin:{path}"),
            "--max-depth".into(),
            "1".into(),
            "--dirs-only".into(),
            "--sftp-pin-host-key".into(),
            "--use-json-log".into(),
        ]);
        inv.env
            .retain(|(k, _)| k != "RCLONE_CONFIG" && k != "RCLONE_SFTP_HOST_KEYS");
        let inv = inv.env("RCLONE_CONFIG", &config);
        let (_, events) = self.run(inv, None, cancel).await?;
        let text = std::fs::read_to_string(&config).map_err(io)?;
        drop(dir);
        let keys: Vec<String> = text
            .lines()
            .filter_map(|l| l.trim().strip_prefix("host_keys"))
            .filter_map(|l| l.trim_start().strip_prefix('='))
            .flat_map(|v| v.split(','))
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty())
            .collect();
        if keys.is_empty() {
            return Err(SyncError::Failed {
                code: Some(0),
                message: "rclone did not record the server's key".into(),
            });
        }
        let fingerprint = events
            .iter()
            .find_map(|e| match e {
                Event::Notice(m) if m.starts_with("Pinned ") => m
                    .split_whitespace()
                    .find(|w| w.starts_with("SHA256:"))
                    .map(String::from),
                _ => None,
            })
            .unwrap_or_default();
        Ok(HostKey { keys, fingerprint })
    }

    async fn preview(&self, job: &Job, cancel: CancellationToken) -> Result<Preview, SyncError> {
        let mut args = Self::copy_args(job);
        args.extend(["--dry-run".into(), "--combined".into(), "-".into()]);
        let inv = self.invocation(Some(&job.remote)).args(args);
        let (out, events) = self.run(inv, None, cancel).await?;
        let sizes: std::collections::HashMap<String, u64> = events
            .into_iter()
            .filter_map(|e| match e {
                Event::WouldCopy { path, size } => Some((path, size)),
                _ => None,
            })
            .collect();
        let mut files: Vec<PreviewFile> = out
            .iter()
            .filter_map(|l| log::parse_combined(l))
            .map(|(change, path)| PreviewFile {
                size: sizes.get(&path).copied().unwrap_or(0),
                path,
                change,
            })
            .collect();
        // Same-size files the preview skips have no size line: fill from
        // the music folder (it is all local).
        for f in &mut files {
            if f.size == 0 {
                f.size = std::fs::metadata(job.source.join(&f.path)).map_or(0, |m| m.len());
            }
        }
        Ok(Preview { files })
    }

    async fn send(
        &self,
        job: &Job,
        progress: mpsc::UnboundedSender<Stats>,
        cancel: CancellationToken,
    ) -> Result<Sent, SyncError> {
        let mut args = Self::copy_args(job);
        args.extend([
            "--stats".into(),
            "1s".into(),
            "--stats-log-level".into(),
            "NOTICE".into(),
        ]);
        let inv = self.invocation(Some(&job.remote)).args(args);
        let (_, events, code) = self.run_raw(inv, Some(&progress), cancel).await?;
        sent_from(&events, code)
    }

    async fn read_file(
        &self,
        remote: &Remote,
        name: &str,
        cancel: CancellationToken,
    ) -> Result<Option<Vec<u8>>, SyncError> {
        self.read_file_impl(remote, name, cancel).await
    }

    async fn write_file(
        &self,
        remote: &Remote,
        name: &str,
        bytes: Vec<u8>,
        cancel: CancellationToken,
    ) -> Result<(), SyncError> {
        let file = remote.child(name);
        let inv = self
            .invocation(Some(remote))
            .args(["rcat", file.arg.as_str(), "--use-json-log"])
            .stdin(bytes);
        self.run(inv, None, cancel).await.map(|_| ())
    }

    async fn trash_size(
        &self,
        remote: &Remote,
        cancel: CancellationToken,
    ) -> Result<u64, SyncError> {
        #[derive(serde::Deserialize)]
        struct Size {
            bytes: u64,
        }
        let trash = remote.child(TRASH_DIR);
        let inv = self.invocation(Some(remote)).args([
            "size",
            trash.arg.as_str(),
            "--json",
            "--use-json-log",
        ]);
        let (out, events, code) = self.run_raw(inv, None, cancel).await?;
        if not_found(&events, code) {
            return Ok(0);
        }
        if code != Some(0) {
            return Err(failure(&events, code));
        }
        let size: Size =
            serde_json::from_str(out.join("").trim()).map_err(|e| SyncError::Failed {
                code,
                message: format!("rclone size: {e}"),
            })?;
        Ok(size.bytes)
    }

    async fn empty_trash(
        &self,
        remote: &Remote,
        cancel: CancellationToken,
    ) -> Result<(), SyncError> {
        let trash = remote.child(TRASH_DIR);
        let inv =
            self.invocation(Some(remote))
                .args(["purge", trash.arg.as_str(), "--use-json-log"]);
        let (_, events, code) = self.run_raw(inv, None, cancel).await?;
        if code == Some(0) || not_found(&events, code) {
            Ok(())
        } else {
            Err(failure(&events, code))
        }
    }
}

/// The file or folder asked about is not there: rclone's exit codes 3 and
/// 4, or (some backends exit with 1) its "not found" errors.
fn not_found(events: &[Event], code: Option<i32>) -> bool {
    matches!(code, Some(3 | 4))
        || (code != Some(0) && matches!(failure(events, code), SyncError::NoFolder(_)))
        || (code != Some(0)
            && events.iter().any(|e| {
                matches!(e, Event::Error { message, .. }
                    if message.contains("not found") || message.contains("doesn't exist"))
            }))
}

impl Rclone {
    async fn read_file_impl(
        &self,
        remote: &Remote,
        name: &str,
        cancel: CancellationToken,
    ) -> Result<Option<Vec<u8>>, SyncError> {
        let file = remote.child(name);
        let inv = self
            .invocation(Some(remote))
            .args(["cat", file.arg.as_str(), "--use-json-log"]);
        let (out, events, code) = self.run_raw(inv, None, cancel).await?;
        if not_found(&events, code) {
            return Ok(None);
        }
        if code != Some(0) {
            return Err(failure(&events, code));
        }
        Ok(Some(out.join("\n").into_bytes()))
    }
}

/// rclone's first error, sorted into a category.
fn failure(events: &[Event], code: Option<i32>) -> SyncError {
    let first = events.iter().find_map(|e| match e {
        Event::Error { message, .. } => Some(message.clone()),
        _ => None,
    });
    match first {
        Some(m) => match classify(&m) {
            SyncError::Failed { message, .. } => SyncError::Failed { code, message },
            other => other,
        },
        None => SyncError::Failed {
            code,
            message: "rclone gave no reason".into(),
        },
    }
}

/// What a copy did. Errors about single files (they carry the file's
/// path) leave the rest of the copy sent: rclone exits with an error code
/// then, but only those files are missing. Any other error fails the copy.
fn sent_from(events: &[Event], code: Option<i32>) -> Result<Sent, SyncError> {
    let mut sent = Sent::default();
    for e in events {
        match e {
            Event::Copied { size, replaced, .. } => {
                if *replaced {
                    sent.replaced_files += 1;
                } else {
                    sent.new_files += 1;
                }
                sent.bytes += size;
            }
            // A sync leaves removals undone after any failed file; the
            // failed files are listed already.
            Event::Error { message, .. } if message.contains("as there were IO errors") => {}
            // rclone tries a failed copy again: one entry per file.
            Event::Error {
                message,
                path: Some(path),
            } if !sent.failed.iter().any(|(p, _)| p.as_deref() == Some(path)) => {
                sent.failed.push((Some(path.clone()), message.clone()));
            }
            _ => {}
        }
    }
    if code != Some(0) && sent.failed.is_empty() {
        return Err(failure(events, code));
    }
    Ok(sent)
}

/// `path` as rclone shows it (`/`-separated, relative).
pub fn rel(path: &Path) -> String {
    path.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_fails_leaves_the_rest_sent() {
        let lines = [
            r#"{"level":"info","msg":"Copied (new)","size":100,"object":"A/01.flac"}"#,
            r#"{"level":"error","msg":"Failed to copy: failed to open: open A/02.lrc.1603b4a0.partial: permission denied","object":"A/02.lrc"}"#,
            r#"{"level":"error","msg":"Failed to copy: failed to open: open A/02.lrc.99.partial: permission denied","object":"A/02.lrc"}"#,
            r#"{"level":"error","msg":"Attempt 3/3 failed with 1 errors and: permission denied"}"#,
        ];
        let events: Vec<Event> = lines
            .iter()
            .filter_map(|l| log::parse_json_line(l))
            .collect();
        let sent = sent_from(&events, Some(1)).unwrap();
        assert_eq!((sent.new_files, sent.bytes), (1, 100));
        assert_eq!(sent.failed.len(), 1, "once per file");
        assert_eq!(sent.failed[0].0.as_deref(), Some("A/02.lrc"));

        // No file named: the copy as a whole failed.
        let refused: Vec<Event> =
            [r#"{"level":"critical","msg":"couldn't connect SMB: connection refused"}"#]
                .iter()
                .filter_map(|l| log::parse_json_line(l))
                .collect();
        assert!(matches!(
            sent_from(&refused, Some(1)),
            Err(SyncError::Unreachable(_))
        ));
    }

    #[test]
    fn errors_in_plain_categories() {
        assert!(matches!(
            classify("couldn't connect SMB: dial tcp 127.0.0.1:1: connect: connection refused"),
            SyncError::Unreachable(_)
        ));
        assert!(matches!(
            classify("error listing: directory not found"),
            SyncError::NoFolder(_)
        ));
        assert!(matches!(
            classify("couldn't connect SMB: Response Error: STATUS_LOGON_FAILURE"),
            SyncError::Login(_)
        ));
        assert!(matches!(
            classify("ssh: handshake failed: ssh: unable to authenticate"),
            SyncError::Login(_)
        ));
        assert!(matches!(
            classify(
                "couldn't connect to ssh-agent: SSH agent requested but SSH_AUTH_SOCK not-specified"
            ),
            SyncError::Login(_)
        ));
        assert!(matches!(
            classify("couldn't connect SMB: STATUS_BAD_NETWORK_NAME"),
            SyncError::NoFolder(_)
        ));
        assert!(matches!(
            classify("open: STATUS_ACCESS_DENIED"),
            SyncError::NoWrite(_)
        ));
        assert!(matches!(
            classify("something else"),
            SyncError::Failed { .. }
        ));
    }
}
