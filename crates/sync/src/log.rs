//! rclone's output, read line by line (`docs/apis.md`, rclone):
//! `--combined -` on stdout for the preview, `--use-json-log` on stderr for
//! sizes, copied files, progress and errors.

use serde::Deserialize;

/// What a copy would do to one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// Not on the server yet.
    New,
    /// On the server, but different (it is replaced).
    Changed,
    /// The same on both sides (skipped).
    Same,
    /// Only where the copy goes (the server when sending, this computer
    /// when downloading): moved to the trash there, as the two folders are
    /// made the same.
    Removed,
}

/// One line of `--combined -`: `+ path`, `* path`, `= path`, `- path`.
pub fn parse_combined(line: &str) -> Option<(Change, String)> {
    let (mark, path) = line.split_at_checked(2)?;
    let change = match mark {
        "+ " => Change::New,
        "* " => Change::Changed,
        "= " => Change::Same,
        "- " => Change::Removed,
        _ => return None,
    };
    Some((change, path.to_string()))
}

/// A file being copied right now.
#[derive(Debug, Clone, PartialEq)]
pub struct InFlight {
    pub path: String,
    pub bytes: u64,
    pub size: u64,
}

/// rclone's running totals.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stats {
    pub bytes: u64,
    pub total_bytes: u64,
    pub files: u64,
    pub total_files: u64,
    pub errors: u64,
    /// Bytes per second.
    pub speed: f64,
    /// Seconds left, if rclone can tell.
    pub eta: Option<u64>,
    pub in_flight: Vec<InFlight>,
    /// Files that arrived since the previous update (from the log lines
    /// between two stats lines; not part of rclone's stats).
    pub copied: Vec<String>,
}

/// One JSON log line, as far as the app cares.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Copied: `replaced` when a different file was there.
    Copied {
        path: String,
        size: u64,
        replaced: bool,
    },
    /// `--dry-run`: this file would be copied.
    WouldCopy {
        path: String,
        size: u64,
    },
    Stats(Stats),
    NothingToDo,
    /// Any other notice (`level` notice), e.g. a pinned host key.
    Notice(String),
    /// Something went wrong (`level` error or critical).
    Error {
        message: String,
        path: Option<String>,
    },
}

#[derive(Deserialize)]
struct Line {
    level: String,
    #[serde(default)]
    msg: String,
    #[serde(default)]
    object: Option<String>,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    skipped: Option<String>,
    #[serde(default)]
    stats: Option<RawStats>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawStats {
    #[serde(default)]
    bytes: u64,
    #[serde(default)]
    total_bytes: u64,
    #[serde(default)]
    transfers: u64,
    #[serde(default)]
    total_transfers: u64,
    #[serde(default)]
    errors: u64,
    #[serde(default)]
    speed: f64,
    #[serde(default)]
    eta: Option<f64>,
    #[serde(default)]
    transferring: Vec<RawInFlight>,
}

#[derive(Deserialize)]
struct RawInFlight {
    #[serde(default)]
    name: String,
    #[serde(default)]
    bytes: u64,
    #[serde(default)]
    size: u64,
}

/// One stderr line of `--use-json-log`; anything else (plain text, other
/// messages) is `None`.
pub fn parse_json_line(line: &str) -> Option<Event> {
    let l: Line = serde_json::from_str(line.trim()).ok()?;
    if let Some(s) = l.stats {
        return Some(Event::Stats(Stats {
            bytes: s.bytes,
            total_bytes: s.total_bytes,
            files: s.transfers,
            total_files: s.total_transfers,
            errors: s.errors,
            speed: s.speed,
            eta: s
                .eta
                .filter(|e| e.is_finite() && *e >= 0.0)
                .map(|e| e as u64),
            in_flight: s
                .transferring
                .into_iter()
                .map(|t| InFlight {
                    path: t.name,
                    bytes: t.bytes,
                    size: t.size,
                })
                .collect(),
            copied: Vec::new(),
        }));
    }
    if matches!(l.level.as_str(), "error" | "critical") {
        return Some(Event::Error {
            message: l.msg,
            path: l.object.filter(|o| !o.is_empty()),
        });
    }
    if l.skipped.as_deref() == Some("copy") {
        return Some(Event::WouldCopy {
            path: l.object?,
            size: l.size.unwrap_or(0),
        });
    }
    if l.msg.starts_with("Copied (") {
        return Some(Event::Copied {
            path: l.object?,
            size: l.size.unwrap_or(0),
            replaced: l.msg.contains("replaced"),
        });
    }
    if l.msg == "There was nothing to transfer" {
        return Some(Event::NothingToDo);
    }
    (l.level == "notice").then_some(Event::Notice(l.msg))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Recorded from rclone 1.76.0 (local to local), 8 Dec 2026.
    const DRY: &str = r#"{"time":"2026-12-08T01:17:57.697523725+11:00","level":"notice","msg":"Skipped copy as --dry-run is set (size 2.861Mi)","skipped":"copy","size":3000000,"object":"Band/Album/Disc 01/01 - Song.flac","objectType":"*local.Object","source":"operations/operations.go:2729"}"#;
    const DIR: &str = r#"{"time":"2026-12-08T01:17:57.697662658+11:00","level":"notice","msg":"Skipped set directory modification time as --dry-run is set","skipped":"set directory modification time","object":"Band/Album/Disc 01","objectType":"string","source":"operations/operations.go:2731"}"#;
    const NEW: &str = r#"{"time":"2026-12-08T01:17:57.726758206+11:00","level":"info","msg":"Copied (new)","size":14,"object":"Band/Album/Disc 01/01 - Song.lrc","objectType":"*local.Object","source":"operations/copy.go:387"}"#;
    const REPLACED: &str = r#"{"time":"2026-12-08T01:20:00+11:00","level":"info","msg":"Copied (replaced existing)","size":3100000,"object":"Band/Album/Disc 01/01 - Song.flac","objectType":"*local.Object","source":"operations/copy.go:387"}"#;
    const STATS: &str = r#"{"time":"2026-12-08T01:20:00+11:00","level":"notice","msg":"\nTransferred: ...","stats":{"bytes":1044480,"checks":0,"deletedDirs":0,"deletes":0,"elapsedTime":0.5,"errors":0,"eta":null,"fatalError":false,"listed":6,"renames":0,"retryError":false,"speed":0,"totalBytes":3100000,"totalChecks":0,"totalTransfers":1,"transferTime":0.4,"transfers":0,"updatedDirs":0,"transferring":[{"bytes":1044480,"dstFs":"dst","eta":null,"group":"global_stats","name":"Band/Album/Disc 01/01 - Song.flac","percentage":33,"size":3100000,"speed":4178370.8,"speedAvg":0,"srcFs":"src"}]},"source":"accounting/stats.go:554"}"#;
    const NOTHING: &str = r#"{"time":"2026-12-08T01:17:57.75927334+11:00","level":"info","msg":"There was nothing to transfer","source":"sync/sync.go:890"}"#;
    const REFUSED: &str = r#"{"time":"2026-12-08T01:27:21.799164487+11:00","level":"critical","msg":"Failed to create file system for \":smb:share/x\": couldn't connect SMB: dial tcp 127.0.0.1:1: connect: connection refused","source":"cmd/cmd.go:102"}"#;
    const NOT_FOUND: &str = r#"{"time":"2026-12-08T01:27:21.827412905+11:00","level":"error","msg":"error listing: directory not found","object":"","objectType":"string","source":"walk/walk.go:175"}"#;

    #[test]
    fn combined_lines() {
        assert_eq!(
            parse_combined("+ Band/New Album/01 - A.flac"),
            Some((Change::New, "Band/New Album/01 - A.flac".into()))
        );
        assert_eq!(parse_combined("* a b.flac").unwrap().0, Change::Changed);
        assert_eq!(parse_combined("= x").unwrap().0, Change::Same);
        assert_eq!(parse_combined("- x").unwrap().0, Change::Removed);
        assert_eq!(parse_combined("! x"), None);
        assert_eq!(parse_combined(""), None);
    }

    #[test]
    fn json_lines() {
        assert_eq!(
            parse_json_line(DRY),
            Some(Event::WouldCopy {
                path: "Band/Album/Disc 01/01 - Song.flac".into(),
                size: 3_000_000
            })
        );
        assert!(
            matches!(parse_json_line(DIR), Some(Event::Notice(_))),
            "folders are not files"
        );
        assert_eq!(
            parse_json_line(NEW),
            Some(Event::Copied {
                path: "Band/Album/Disc 01/01 - Song.lrc".into(),
                size: 14,
                replaced: false
            })
        );
        assert!(matches!(
            parse_json_line(REPLACED),
            Some(Event::Copied { replaced: true, .. })
        ));
        let Some(Event::Stats(s)) = parse_json_line(STATS) else {
            panic!()
        };
        assert_eq!(
            (s.bytes, s.total_bytes, s.total_files),
            (1_044_480, 3_100_000, 1)
        );
        assert_eq!(s.eta, None);
        assert_eq!(s.in_flight[0].path, "Band/Album/Disc 01/01 - Song.flac");
        assert_eq!(parse_json_line(NOTHING), Some(Event::NothingToDo));
        assert!(matches!(
            parse_json_line(REFUSED),
            Some(Event::Error { message, path: None }) if message.contains("connection refused")
        ));
        assert!(matches!(
            parse_json_line(NOT_FOUND),
            Some(Event::Error { path: None, .. })
        ));
        assert_eq!(parse_json_line("2026/12/08 plain text"), None);
    }
}
