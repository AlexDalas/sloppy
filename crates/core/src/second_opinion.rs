//! A second opinion on tracks AccurateRip did not confirm at the drive's
//! offset (decision 0010): the whole rip checked against
//!
//! - every pressing in the disc's AccurateRip record, at the shift where
//!   the middle tracks match ([`sloppy_rip::offset_search::best_shift`]),
//! - the CUETools database ([`sloppy_rip::ctdb`]), which has more pressings.
//!
//! The rip is read one track at a time, with [`MARGIN`] samples of each
//! neighbour, so a whole disc is never in memory. Only a complete rip of
//! an audio-only disc is checked (the shifts need every track's
//! neighbours). A failed lookup or an unreadable file means no opinion,
//! never an error for the rip.

use std::collections::BTreeMap;
use std::path::PathBuf;

use sloppy_net::{Client, Transport};
use sloppy_rip::DiscInfo;
use sloppy_rip::accuraterip::{ArIds, Entry, Record};
use sloppy_rip::ctdb::{self, CtdbEntry, CtdbMatch};
use sloppy_rip::offset_search::{self, Hit};

/// Samples of each neighbour read with a track: both checks shift by less.
const MARGIN: usize = offset_search::SEARCH_RANGE;

/// Agreement from fewer rips than this is not taken as proof.
pub const MIN_CONFIDENCE: u32 = 2;

/// What the other checks said about one track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TrackOpinion {
    /// It matches another pressing in AccurateRip.
    pub accuraterip: Option<Hit>,
    /// It matches the CUETools database.
    pub ctdb: Option<CtdbMatch>,
}

impl TrackOpinion {
    /// Confirmed by enough other rips.
    pub fn confirmed(&self) -> bool {
        self.accuraterip
            .is_some_and(|h| h.confidence >= MIN_CONFIDENCE)
            || self.ctdb.is_some_and(|m| m.confidence >= MIN_CONFIDENCE)
    }
}

/// The databases' entries for a disc.
pub struct Lookups {
    tracks: usize,
    accuraterip: Option<Record>,
    ctdb: Vec<CtdbEntry>,
}

/// Look the disc up in both databases. `None` when it cannot be checked
/// (a data track, missing table of contents) or neither knows it.
pub async fn look_up<T: Transport>(client: &Client<T>, disc: &DiscInfo) -> Option<Lookups> {
    let tracks = disc.tracks.len();
    let accuraterip = match ArIds::from_disc(disc) {
        Some(ids) => match client.get(&ids.url(), &[]).await {
            Ok(r) if r.is_success() => Record::parse(&r.body, &ids)
                .inspect_err(|e| tracing::info!(error = %e, "AccurateRip record not usable"))
                .ok(),
            Ok(_) => None,
            Err(e) => {
                tracing::info!(error = %e, "AccurateRip lookup for the second opinion failed");
                None
            }
        },
        None => None,
    };
    let ctdb = match ctdb::toc(disc) {
        Some(toc) => match client.get(&ctdb::lookup_url(&toc), &[]).await {
            Ok(r) if r.is_success() => ctdb::parse(&String::from_utf8_lossy(&r.body), &toc, tracks),
            Ok(r) => {
                tracing::info!(status = r.status, "CUETools database lookup failed");
                Vec::new()
            }
            Err(e) => {
                tracing::info!(error = %e, "CUETools database lookup failed");
                Vec::new()
            }
        },
        None => Vec::new(),
    };
    tracing::info!(
        accuraterip = accuraterip.is_some(),
        ctdb_entries = ctdb.len(),
        "second opinion lookups"
    );
    (accuraterip.is_some() || !ctdb.is_empty()).then_some(Lookups {
        tracks,
        accuraterip,
        ctdb,
    })
}

/// Check the ripped tracks (`files`, every track of `disc` in order)
/// against the lookups. Reads the files: run it off the async threads.
/// Tracks without a confirmation are left out.
pub fn check(lookups: &Lookups, files: &[(u32, PathBuf)]) -> BTreeMap<u32, TrackOpinion> {
    let n = files.len();
    let mut out: BTreeMap<u32, TrackOpinion> = BTreeMap::new();
    if n == 0
        || n != lookups.tracks
        || files
            .iter()
            .enumerate()
            .any(|(i, (t, _))| usize::try_from(*t).ok() != Some(i + 1))
    {
        return out;
    }
    let ar_entries = |i: usize| -> &[Entry] {
        lookups
            .accuraterip
            .as_ref()
            .map_or(&[], |r| r.entries_of(u32::try_from(i + 1).unwrap_or(0)))
    };
    let read = |i: usize| -> Option<Vec<u32>> {
        sloppy_tags::pcm::cd_frames(&files[i].1)
            .inspect_err(|e| tracing::warn!(error = %e, "second opinion could not read a track"))
            .ok()
    };
    let mut middle_hits: Vec<(usize, Vec<Hit>)> = Vec::new();
    let mut edges: Vec<(usize, Vec<u32>, usize, usize)> = Vec::new();
    let mut prev_tail: Vec<u32> = Vec::new();
    // Samples of the tracks before this one.
    let mut before = 0usize;
    let Some(mut this) = read(0) else { return out };
    for (i, (number, _)) in files.iter().enumerate() {
        let number = *number;
        let next = if i + 1 < n {
            match read(i + 1) {
                Some(t) => Some(t),
                None => return out,
            }
        } else {
            None
        };
        let head: &[u32] = next.as_deref().map_or(&[], |t| &t[..t.len().min(MARGIN)]);
        let start = prev_tail.len();
        let len = this.len();
        let mut audio = Vec::with_capacity(start + len + head.len());
        audio.extend_from_slice(&prev_tail);
        audio.extend_from_slice(&this);
        audio.extend_from_slice(head);

        if !lookups.ctdb.is_empty()
            && let Some(m) = ctdb::check_track(
                &lookups.ctdb,
                i,
                n,
                before + len,
                &audio,
                start,
                start + len,
            )
        {
            out.entry(number).or_default().ctdb = Some(m);
        }
        let entries = ar_entries(i);
        if !entries.is_empty() {
            if i == 0 || i + 1 == n {
                // Checked once the pressing's shift is known.
                edges.push((i, audio, start, len));
            } else {
                let hits =
                    offset_search::search(entries, &audio, start, len, offset_search::SEARCH_RANGE);
                middle_hits.push((i, hits));
            }
        }
        before += len;
        prev_tail = this[this.len().saturating_sub(MARGIN)..].to_vec();
        match next {
            Some(t) => this = t,
            None => break,
        }
    }
    let shift = (n >= 3)
        .then(|| {
            let hits: Vec<Vec<Hit>> = middle_hits.iter().map(|(_, h)| h.clone()).collect();
            offset_search::best_shift(&hits)
        })
        .flatten();
    if let Some(shift) = shift {
        for (i, hits) in &middle_hits {
            if let Some(h) = hits.iter().find(|h| h.offset == shift) {
                out.entry(files[*i].0).or_default().accuraterip = Some(*h);
            }
        }
        for (i, audio, start, len) in &edges {
            if let Some(h) =
                offset_search::edge_track_hit(ar_entries(*i), audio, *start, *len, shift, *i == 0)
            {
                out.entry(files[*i].0).or_default().accuraterip = Some(h);
            }
        }
    }
    out
}

const LOG_HEADER: &str = "Second opinion (Sloppy CD Organiser):";

/// Lines for the rip log: the tracks the checks confirmed
/// ([`TrackOpinion::confirmed`]); read back by [`confirmed_in_log`].
pub fn log_text(opinions: &BTreeMap<u32, TrackOpinion>) -> String {
    let mut s = format!("{LOG_HEADER}\n");
    let confirmed: Vec<_> = opinions.iter().filter(|(_, o)| o.confirmed()).collect();
    if confirmed.is_empty() {
        s.push_str("  No other pressing in AccurateRip or the CUETools database matched.\n");
    }
    for (n, o) in confirmed {
        let mut parts = Vec::new();
        if let Some(h) = o.accuraterip {
            parts.push(format!(
                "AccurateRip, another pressing (shift {:+} samples), confidence {}",
                h.offset, h.confidence
            ));
        }
        if let Some(m) = o.ctdb {
            parts.push(format!(
                "CUETools database (shift {:+} samples), confidence {}",
                m.offset, m.confidence
            ));
        }
        s.push_str(&format!("  Track {n}: {}\n", parts.join("; ")));
    }
    s
}

/// The tracks a rip log's second-opinion sections confirmed.
pub fn confirmed_in_log(log: &str) -> std::collections::BTreeSet<u32> {
    let mut out = std::collections::BTreeSet::new();
    for section in log.split(LOG_HEADER).skip(1) {
        for line in section.lines().skip(1) {
            let Some(rest) = line.strip_prefix("  Track ") else {
                break;
            };
            if let Some(n) = rest.split(':').next().and_then(|n| n.parse().ok()) {
                out.insert(n);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_lists_only_confirmed_tracks_and_reads_back() {
        let mut o = BTreeMap::new();
        o.insert(
            2,
            TrackOpinion {
                accuraterip: None,
                ctdb: Some(CtdbMatch {
                    confidence: 551,
                    offset: -30,
                }),
            },
        );
        o.insert(
            3,
            TrackOpinion {
                accuraterip: Some(Hit {
                    offset: 12,
                    confidence: 1,
                }),
                ctdb: None,
            },
        );
        let text = log_text(&o);
        assert!(text.contains("Track 2: CUETools database (shift -30 samples), confidence 551"));
        assert!(!text.contains("Track 3"));
        let log =
            format!("cyanrip 0.9.3\nTrack 2 ripped and encoded successfully!\n\n{text}\nmore\n");
        assert_eq!(confirmed_in_log(&log), [2].into());
        assert!(confirmed_in_log(&log_text(&BTreeMap::new())).is_empty());
    }
}
