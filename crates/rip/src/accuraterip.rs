//! Checking a rip against AccurateRip without cyanrip's own lookup.
//!
//! The pinned Windows cyanrip (0.9.3.1) parses the CDDB ID with `strtol`,
//! which saturates at `0x7fffffff` where `long` is 32 bits, so it asks
//! AccurateRip for the wrong file for every disc whose CDDB ID is at or
//! above `0x80000000` (about half of all discs; decision 0006). cyanrip
//! still logs each track's checksums, so the app fetches the record itself
//! and compares, using cyanrip's own rules.
//!
//! This module is pure: the caller fetches [`ArIds::url`] (through the
//! app's shared HTTP client) and hands the bytes to [`Record::parse`].

use std::fmt;

use crate::model::{
    ArVersion, DiscAccurateRip, DiscInfo, RipLog, RipSummary, TrackInfo, Verification,
};

/// Frames before LSN 0, included in CDDB track start times.
const LEAD_IN_FRAMES: i64 = 150;
const FRAMES_PER_SECOND: i64 = 75;

/// The three IDs that name a disc's AccurateRip record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ArIds {
    pub tracks: u8,
    pub id1: u32,
    pub id2: u32,
    pub cddb: u32,
}

impl ArIds {
    /// Computed from the disc's table of contents. `None` when the TOC is
    /// incomplete (a log of a re-read of some tracks) or the disc has data
    /// tracks (their IDs follow other rules; cyanrip master handles them).
    pub fn from_disc(disc: &DiscInfo) -> Option<Self> {
        let tracks = &disc.tracks;
        if tracks.is_empty() || tracks.iter().any(|t| t.is_data) {
            return None;
        }
        let complete = tracks
            .iter()
            .enumerate()
            .all(|(i, t)| usize::try_from(t.number).ok() == Some(i + 1))
            && disc
                .disc_tracks
                .is_none_or(|n| usize::try_from(n).ok() == Some(tracks.len()));
        if !complete {
            return None;
        }
        let starts: Vec<i64> = tracks.iter().map(|t| t.start_lsn).collect::<Option<_>>()?;
        let leadout = tracks.last()?.end_lsn? + 1;
        Self::from_toc(&starts, leadout)
    }

    /// From track start LSNs (lead-in not included) and the lead-out LSN.
    pub fn from_toc(starts: &[i64], leadout: i64) -> Option<Self> {
        let n = u8::try_from(starts.len()).ok().filter(|n| *n > 0)?;
        if starts.iter().any(|s| *s < 0) || leadout <= *starts.last()? {
            return None;
        }
        // Sums wrap at 32 bits, as in every AccurateRip implementation.
        let mut id1: u64 = 0;
        let mut id2: u64 = 0;
        for (i, s) in (1u64..).zip(starts) {
            let s = u64::try_from(*s).ok()?;
            id1 += s;
            id2 += s.max(1) * i;
        }
        let lo = u64::try_from(leadout).ok()?;
        id1 += lo;
        id2 += lo * (u64::from(n) + 1);

        // FreeDB/CDDB disc ID: digit sum of each track's start second,
        // the disc length in seconds, and the track count.
        let digit_sum = |mut x: i64| {
            let mut s = 0;
            while x > 0 {
                s += x % 10;
                x /= 10;
            }
            s
        };
        let sum: i64 = starts
            .iter()
            .map(|s| digit_sum((s + LEAD_IN_FRAMES) / FRAMES_PER_SECOND))
            .sum();
        let length = (leadout + LEAD_IN_FRAMES) / FRAMES_PER_SECOND
            - (starts[0] + LEAD_IN_FRAMES) / FRAMES_PER_SECOND;
        let cddb = (u32::try_from(sum % 0xff).ok()? << 24)
            | (u32::try_from(length).ok()? << 8)
            | u32::from(n);

        Some(Self {
            tracks: n,
            id1: (id1 & 0xffff_ffff) as u32,
            id2: (id2 & 0xffff_ffff) as u32,
            cddb,
        })
    }

    /// Where the record lives (plain HTTP: AccurateRip has no HTTPS).
    pub fn url(&self) -> String {
        format!(
            "http://www.accuraterip.com/accuraterip/{:x}/{:x}/{:x}/{self}.bin",
            self.id1 & 0xf,
            (self.id1 >> 4) & 0xf,
            (self.id1 >> 8) & 0xf,
        )
    }
}

impl fmt::Display for ArIds {
    /// `dBAR-013-0012956f-00ba1ed6-b1094e0d`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "dBAR-{:03}-{:08x}-{:08x}-{:08x}",
            self.tracks, self.id1, self.id2, self.cddb
        )
    }
}

/// One submission set's values for a track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    pub confidence: u8,
    pub checksum: u32,
    pub checksum_450: u32,
}

/// A disc's AccurateRip record: per track, the entries of every pressing.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Record {
    /// `tracks[0]` is track 1.
    pub tracks: Vec<Vec<Entry>>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RecordError {
    #[error("the AccurateRip record is {len} bytes, not a whole number of {chunk}-byte entries")]
    BadLength { len: usize, chunk: usize },
    #[error("the AccurateRip record is for another disc")]
    OtherDisc,
}

impl Record {
    /// Parse a `dBAR` file: repeated `[tracks:u8][id1][id2][cddb]` headers
    /// (little-endian u32s), each followed by `tracks` ×
    /// `[confidence:u8][checksum:u32][checksum_450:u32]`. Sets whose header
    /// is not `ids` are skipped, as cyanrip does.
    pub fn parse(bytes: &[u8], ids: &ArIds) -> Result<Self, RecordError> {
        let n = usize::from(ids.tracks);
        let chunk = 13 + 9 * n;
        if bytes.is_empty() || !bytes.len().is_multiple_of(chunk) {
            return Err(RecordError::BadLength {
                len: bytes.len(),
                chunk,
            });
        }
        let le = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        let mut tracks = vec![Vec::new(); n];
        let mut any = false;
        for set in bytes.chunks_exact(chunk) {
            let header = (set[0], le(&set[1..5]), le(&set[5..9]), le(&set[9..13]));
            if header != (ids.tracks, ids.id1, ids.id2, ids.cddb) {
                continue;
            }
            any = true;
            let (entries, _) = set[13..].as_chunks::<9>();
            for (t, e) in tracks.iter_mut().zip(entries) {
                t.push(Entry {
                    confidence: e[0],
                    checksum: le(&e[1..5]),
                    checksum_450: le(&e[5..9]),
                });
            }
        }
        if !any {
            return Err(RecordError::OtherDisc);
        }
        Ok(Self { tracks })
    }

    /// The entries for a track (1-based); empty when the record has none.
    pub fn entries_of(&self, track: u32) -> &[Entry] {
        usize::try_from(track)
            .ok()
            .and_then(|i| i.checked_sub(1))
            .and_then(|i| self.tracks.get(i))
            .map_or(&[], Vec::as_slice)
    }

    /// cyanrip's `crip_find_ar`: the first entry with this checksum.
    fn find(&self, track: u32, checksum: u32, is_450: bool) -> Option<u32> {
        self.entries_of(track)
            .iter()
            .find(|e| {
                if is_450 {
                    e.checksum_450 == checksum
                } else {
                    e.checksum == checksum
                }
            })
            .map(|e| u32::from(e.confidence))
    }

    fn max_confidence(&self, track: u32) -> u32 {
        self.entries_of(track)
            .iter()
            .map(|e| u32::from(e.confidence))
            .max()
            .unwrap_or(0)
    }

    /// The verdict for a ripped track, by cyanrip's rules (`cyanrip_log.c`).
    pub fn verify(&self, t: &TrackInfo) -> Verification {
        let c = t.ar_checksums;
        let v1 = c.v1.and_then(|x| self.find(t.number, x, false));
        let v2 = c.v2.and_then(|x| self.find(t.number, x, false));
        match (v1, v2) {
            (Some(a), Some(b)) if a >= b => {
                return Verification::Verified {
                    confidence: a,
                    version: ArVersion::V1,
                };
            }
            (_, Some(b)) => {
                return Verification::Verified {
                    confidence: b,
                    version: ArVersion::V2,
                };
            }
            (Some(a), None) => {
                return Verification::Verified {
                    confidence: a,
                    version: ArVersion::V1,
                };
            }
            (None, None) => {}
        }
        // Most of the track matches: first and last 5 frames left out. A
        // checksum of 0 means nothing (cyanrip's rule).
        let max = self.max_confidence(t.number);
        if let Some(x) = c.v1_450.filter(|x| *x != 0)
            && let Some(conf) = self.find(t.number, x, true)
            && conf > 3 * (max + 1) / 4
        {
            return Verification::PartlyVerified { confidence: conf };
        }
        Verification::NotMatched
    }

    /// Put this record's verdicts into a rip log: every ripped track is
    /// judged again and the summary recounted.
    pub fn apply_to_log(&self, log: &mut RipLog) {
        log.disc.accuraterip = DiscAccurateRip::Found;
        let mut verified = 0;
        let mut partly = 0;
        let mut ripped = 0;
        for t in &mut log.disc.tracks {
            if t.is_data || t.eac_crc.is_none() {
                continue;
            }
            ripped += 1;
            t.verification = self.verify(t);
            match t.verification {
                Verification::Verified { .. } => verified += 1,
                Verification::PartlyVerified { .. } => partly += 1,
                _ => {}
            }
        }
        let RipSummary {
            accurate,
            partly_accurate,
            ..
        } = &mut log.summary;
        *accurate = Some((verified, ripped));
        *partly_accurate = (partly > 0).then_some((partly, ripped - verified));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// My Chemical Romance, Three Cheers for Sweet Revenge (13 tracks).
    const MCR_STARTS: [i64; 13] = [
        0, 15212, 25625, 39202, 52232, 66370, 81627, 97957, 102245, 118827, 131392, 147207, 161312,
    ];
    const MCR_LEADOUT: i64 = 178_695;

    #[test]
    fn ids_and_url_for_a_disc_with_a_high_cddb_id() {
        let ids = ArIds::from_toc(&MCR_STARTS, MCR_LEADOUT).unwrap();
        // CDDB ID as cyanrip prints it; its Windows build sends 7fffffff.
        assert_eq!(ids.cddb, 0xB109_4E0D);
        assert_eq!(
            ids.url(),
            "http://www.accuraterip.com/accuraterip/f/6/5/dBAR-013-0012956f-00ba1ed6-b1094e0d.bin"
        );
    }

    #[test]
    fn ids_need_a_complete_audio_toc() {
        let track = |n: u32, start: i64, end: i64| TrackInfo {
            number: n,
            start_lsn: Some(start),
            end_lsn: Some(end),
            ..TrackInfo::default()
        };
        let mut disc = DiscInfo {
            disc_tracks: Some(2),
            tracks: vec![track(1, 0, 99), track(2, 100, 199)],
            ..DiscInfo::default()
        };
        assert_eq!(ArIds::from_disc(&disc), ArIds::from_toc(&[0, 100], 200));
        // A re-read of track 2 only.
        disc.tracks.remove(0);
        assert_eq!(ArIds::from_disc(&disc), None);
        // Enhanced CD.
        disc.tracks = vec![track(1, 0, 99), track(2, 100, 199)];
        disc.tracks[1].is_data = true;
        assert_eq!(ArIds::from_disc(&disc), None);
    }

    fn record_bytes(ids: &ArIds, sets: &[Vec<(u8, u32, u32)>]) -> Vec<u8> {
        let mut b = Vec::new();
        for set in sets {
            b.push(ids.tracks);
            for x in [ids.id1, ids.id2, ids.cddb] {
                b.extend(x.to_le_bytes());
            }
            for (conf, crc, crc450) in set {
                b.push(*conf);
                b.extend(crc.to_le_bytes());
                b.extend(crc450.to_le_bytes());
            }
        }
        b
    }

    #[test]
    fn verdicts_follow_cyanrips_rules() {
        let ids = ArIds::from_toc(&[0, 100, 200, 300], 400).unwrap();
        let bytes = record_bytes(
            &ids,
            &[
                vec![(5, 0xA1, 1), (9, 0xB2, 2), (20, 0xC3, 0x33), (8, 0xD4, 0)],
                vec![(100, 0xA2, 1), (3, 0xBB, 2), (1, 0xCC, 3), (8, 0xDD, 0)],
            ],
        )
        .into_iter()
        .chain(record_bytes(
            &ArIds { cddb: 1, ..ids },
            &[vec![(1, 0, 0); 4]],
        ))
        .collect::<Vec<u8>>();
        let rec = Record::parse(&bytes, &ids).unwrap();
        assert_eq!(rec.tracks[0].len(), 2, "the other disc's set is skipped");

        let t = |n, v1, v2, v450| TrackInfo {
            number: n,
            eac_crc: Some(0),
            ar_checksums: crate::model::ArChecksums {
                v1: Some(v1),
                v2: Some(v2),
                v1_450: Some(v450),
            },
            ..TrackInfo::default()
        };
        // v1 and v2 both match: the stronger wins.
        assert_eq!(
            rec.verify(&t(1, 0xA1, 0xA2, 0)),
            Verification::Verified {
                confidence: 100,
                version: ArVersion::V2
            }
        );
        assert_eq!(
            rec.verify(&t(2, 0xB2, 0xFF, 0)),
            Verification::Verified {
                confidence: 9,
                version: ArVersion::V1
            }
        );
        // Only the 450 checksum matches, with most of the confidence.
        assert_eq!(
            rec.verify(&t(3, 0xFF, 0xFF, 0x33)),
            Verification::PartlyVerified { confidence: 20 }
        );
        // A 450 checksum of 0 means nothing.
        assert_eq!(rec.verify(&t(4, 0xFF, 0xFF, 0)), Verification::NotMatched);

        let mut log = RipLog::default();
        log.disc.tracks = vec![
            t(1, 0xA1, 0xA2, 0),
            t(2, 0xB2, 0xFF, 0),
            t(3, 0xFF, 0xFF, 0x33),
            t(4, 0xFF, 0xFF, 0),
        ];
        rec.apply_to_log(&mut log);
        assert_eq!(log.disc.accuraterip, DiscAccurateRip::Found);
        assert_eq!(log.summary.accurate, Some((2, 4)));
        assert_eq!(log.summary.partly_accurate, Some((1, 2)));
    }

    #[test]
    fn bad_records_are_refused() {
        let ids = ArIds::from_toc(&[0, 100], 200).unwrap();
        assert!(matches!(
            Record::parse(&[0; 10], &ids),
            Err(RecordError::BadLength { .. })
        ));
        assert!(matches!(
            Record::parse(&[], &ids),
            Err(RecordError::BadLength { .. })
        ));
        let other = record_bytes(&ArIds { id1: 7, ..ids }, &[vec![(1, 0, 0); 2]]);
        assert_eq!(Record::parse(&other, &ids), Err(RecordError::OtherDisc));
    }
}
