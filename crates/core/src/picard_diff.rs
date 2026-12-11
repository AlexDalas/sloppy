//! Comparing our tags with Picard's (M2 acceptance check).
//!
//! Tracks are paired by `DISCNUMBER` + `TRACKNUMBER` (the file names differ).
//! Agreed exceptions (decided 7 Dec 2026) are not reported:
//! - `ENCODEDBY` (ours: `SLCDORG`), `REPLAYGAIN_*` (ours only), `LYRICS`
//!   (M3; Picard does not fetch lyrics by default);
//! - tags cyanrip wrote that Picard keeps because it does not clear existing
//!   tags (`DISCID`, `DISC_MCN`, `CDDB`, `MEDIA_TYPE`, `DESCRIPTION`,
//!   `CREATION_TIME`, `ENCODER`, `R128_*`), when only Picard's copy has them;
//! - `ACOUSTID_ID`, which Picard adds only when files are matched with Scan.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub const IGNORED: [&str; 2] = ["ENCODEDBY", "LYRICS"];
pub const IGNORED_PREFIXES: [&str; 2] = ["REPLAYGAIN_", "R128_"];
pub const CYANRIP_LEFTOVERS: [&str; 8] = [
    "ACOUSTID_ID",
    "DISCID",
    "DISC_MCN",
    "CDDB",
    "MEDIA_TYPE",
    "DESCRIPTION",
    "CREATION_TIME",
    "ENCODER",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Difference {
    /// Only one side has the track.
    MissingTrack {
        disc: String,
        track: String,
        ours: bool,
    },
    /// Same key, different values (in order).
    Values {
        key: String,
        ours: Vec<String>,
        picard: Vec<String>,
    },
    /// The same values in a different order.
    Order { key: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackDiff {
    pub disc: String,
    pub track: String,
    pub ours: Option<PathBuf>,
    pub differences: Vec<Difference>,
}

type TagMap = BTreeMap<String, Vec<String>>;

fn ignored(key: &str) -> bool {
    IGNORED.contains(&key) || IGNORED_PREFIXES.iter().any(|p| key.starts_with(p))
}

fn to_map(tags: &[(String, String)]) -> TagMap {
    let mut m = TagMap::new();
    for (k, v) in tags {
        m.entry(k.to_ascii_uppercase()).or_default().push(v.clone());
    }
    m
}

/// Differences between one track's tags, ours first.
pub fn compare_tags(ours: &[(String, String)], picard: &[(String, String)]) -> Vec<Difference> {
    let (a, b) = (to_map(ours), to_map(picard));
    let keys: BTreeSet<&String> = a.keys().chain(b.keys()).collect();
    let mut out = Vec::new();
    for key in keys {
        if ignored(key) {
            continue;
        }
        let empty = Vec::new();
        let (va, vb) = (a.get(key).unwrap_or(&empty), b.get(key).unwrap_or(&empty));
        if va.is_empty() && CYANRIP_LEFTOVERS.contains(&key.as_str()) {
            continue;
        }
        if va == vb {
            continue;
        }
        let (mut sa, mut sb) = (va.clone(), vb.clone());
        sa.sort();
        sb.sort();
        out.push(if sa == sb {
            Difference::Order { key: key.clone() }
        } else {
            Difference::Values {
                key: key.clone(),
                ours: va.clone(),
                picard: vb.clone(),
            }
        });
    }
    out
}

fn flacs(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d)? {
            let p = e?.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().and_then(|x| x.to_str()) == Some("flac") {
                out.push(p);
            }
        }
    }
    out.sort();
    Ok(out)
}

type Indexed = BTreeMap<(String, String), (PathBuf, Vec<(String, String)>)>;

fn index(dir: &Path) -> Result<Indexed, String> {
    let mut out = Indexed::new();
    for f in flacs(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let tags = sloppy_tags::read_vorbis(&f).map_err(|e| e.to_string())?;
        let first = |k: &str| {
            tags.iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(k))
                .map(|(_, v)| v.split('/').next().unwrap_or("").trim().to_string())
                .unwrap_or_default()
        };
        let disc = Some(first("DISCNUMBER"))
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| "1".into());
        out.insert((disc, first("TRACKNUMBER")), (f, tags));
    }
    Ok(out)
}

/// Compare every track under `ours` with the same track under `picard`.
pub fn compare_dirs(ours: &Path, picard: &Path) -> Result<Vec<TrackDiff>, String> {
    let (a, b) = (index(ours)?, index(picard)?);
    let keys: BTreeSet<&(String, String)> = a.keys().chain(b.keys()).collect();
    let mut out = Vec::new();
    for key in keys {
        let (disc, track) = key.clone();
        let differences = match (a.get(key), b.get(key)) {
            (Some((_, ta)), Some((_, tb))) => compare_tags(ta, tb),
            (Some(_), None) => vec![Difference::MissingTrack {
                disc: disc.clone(),
                track: track.clone(),
                ours: true,
            }],
            (None, _) => vec![Difference::MissingTrack {
                disc: disc.clone(),
                track: track.clone(),
                ours: false,
            }],
        };
        out.push(TrackDiff {
            ours: a.get(key).map(|(p, _)| p.clone()),
            disc,
            track,
            differences,
        });
    }
    // Numeric order for the report.
    out.sort_by_key(|t| {
        (
            t.disc.parse::<u32>().unwrap_or(0),
            t.track.parse::<u32>().unwrap_or(0),
        )
    });
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn agreed_exceptions_are_quiet() {
        let ours = t(&[
            ("TITLE", "Helena"),
            ("ENCODEDBY", "SLCDORG"),
            ("REPLAYGAIN_TRACK_GAIN", "-12.80 dB"),
            ("LYRICS", "[00:01.00] x"),
        ]);
        let picard = t(&[
            ("TITLE", "Helena"),
            ("discid", "CcIn7Q4pv122cwPiqQxlcmga9.s-"),
            ("R128_TRACK_GAIN", "-1998"),
            ("encoder", "Lavf63.16.100"),
            ("REPLAYGAIN_TRACK_GAIN", "-12.80 dB"),
        ]);
        assert_eq!(compare_tags(&ours, &picard), []);
    }

    #[test]
    fn real_differences_are_reported() {
        let ours = t(&[
            ("GENRE", "Rock"),
            ("ISRC", "A"),
            ("ISRC", "B"),
            ("DISCID", "x"),
        ]);
        let picard = t(&[("GENRE", "Pop Punk"), ("ISRC", "B"), ("ISRC", "A")]);
        assert_eq!(
            compare_tags(&ours, &picard),
            [
                // Ours has DISCID but Picard does not: a real difference.
                Difference::Values {
                    key: "DISCID".into(),
                    ours: vec!["x".into()],
                    picard: vec![],
                },
                Difference::Values {
                    key: "GENRE".into(),
                    ours: vec!["Rock".into()],
                    picard: vec!["Pop Punk".into()],
                },
                Difference::Order { key: "ISRC".into() },
            ]
        );
    }
}
