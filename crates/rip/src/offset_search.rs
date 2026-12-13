//! Measuring a drive's read offset from audio ripped with offset 0.
//!
//! Used for drives that are not in AccurateRip's published offset list
//! (decision 0006, update of 11 Dec 2026). The app rips a track from the
//! middle of a disc AccurateRip knows, together with its neighbours, with
//! no offset correction. A drive whose correction offset is `o` returns the
//! track's samples `o` samples early, so the track as the pressing's
//! submitters heard it starts `o` samples into the raw read. This module
//! tries every `o` in a range and keeps the one whose whole-track checksum
//! AccurateRip knows best.
//!
//! - The v1 checksum (`Σ (i + 1) · sample[i]`, 32-bit wrap) slides by one
//!   sample in constant time, so every offset costs about one pass over the
//!   track.
//! - The v2 checksum does not slide. It is computed at the few offsets
//!   where the v1 checksum, or the checksum of the track's 450th frame
//!   (the one AccurateRip keeps for finding offsets), already matched.
//! - A match of the whole track is proof: offsets are never guessed from a
//!   partial match.
//!
//! One disc measures drive offset plus pressing offset (decision 0002), so
//! the caller still needs several discs to agree.
//!
//! Samples are stereo frames as AccurateRip reads them: the little-endian
//! 32-bit word of a left and a right 16-bit sample (left in the low half).

use crate::accuraterip::Entry;

/// Samples per CD frame (sector).
pub const SECTOR_SAMPLES: usize = 588;

/// How far either way offsets are tried: five sectors. Every drive in
/// AccurateRip's list is well inside it.
pub const SEARCH_RANGE: usize = 5 * SECTOR_SAMPLES;

/// The frame whose checksum AccurateRip keeps for finding offsets.
const FRAME_450: usize = 450;

/// A whole-track match at one offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hit {
    /// The correction offset in samples (the value cyanrip's `-s` takes).
    pub offset: i32,
    /// Confidence of the AccurateRip entries the track matched.
    pub confidence: u32,
}

/// The stereo frame of a left and a right sample, as AccurateRip sums it.
pub fn frame(left: i16, right: i16) -> u32 {
    u32::from(left.cast_unsigned()) | (u32::from(right.cast_unsigned()) << 16)
}

/// AccurateRip v1 and v2 checksums of a whole track that is neither the
/// first nor the last (no samples are skipped).
pub fn checksums(track: &[u32]) -> (u32, u32) {
    let mut v1: u32 = 0;
    let mut v2: u32 = 0;
    for (k, x) in (1u64..).zip(track) {
        let p = u64::from(*x) * k;
        let lo = (p & 0xffff_ffff) as u32;
        let hi = (p >> 32) as u32;
        v1 = v1.wrapping_add(lo);
        v2 = v2.wrapping_add(lo).wrapping_add(hi);
    }
    (v1, v2)
}

/// The v1 checksum of every `len`-sample window of `audio`, starting at
/// `first`, `first + 1`, ... `first + count - 1`. `None` when the windows
/// run past the audio.
fn sliding_v1(audio: &[u32], first: usize, len: usize, count: usize) -> Option<Vec<u32>> {
    let end = first.checked_add(len)?.checked_add(count)?.checked_sub(1)?;
    if len == 0 || count == 0 || end > audio.len() {
        return None;
    }
    let n = u32::try_from(len).ok()?;
    let window = audio.get(first..first + len)?;
    let (mut c, _) = checksums(window);
    let mut s = window.iter().fold(0u32, |a, x| a.wrapping_add(*x));
    let mut out = Vec::with_capacity(count);
    out.push(c);
    for p in first..first + count - 1 {
        let (gone, new) = (audio[p], audio[p + len]);
        // Σ (i + 1) x[p + 1 + i] = Σ (i + 1) x[p + i] - Σ x[p + i] + n x[p + n]
        c = c.wrapping_sub(s).wrapping_add(n.wrapping_mul(new));
        s = s.wrapping_sub(gone).wrapping_add(new);
        out.push(c);
    }
    Some(out)
}

/// Every offset at which the track starting at `start` (in samples, read
/// with offset 0) and `len` samples long matches AccurateRip as a whole,
/// most confident first (ties: closest to zero). `audio` holds the track
/// with at least `range` samples of its neighbours on either side.
/// `entries` are the record's entries for this track. Empty when no offset
/// in `-range..=range` matches.
///
/// Each pressing sharing the disc's table of contents matches at its own
/// offset, so the most confident hit is the most common pressing, not
/// necessarily the one in the drive: the drive's offset is the one every
/// disc has a hit at (see [`agreed`]).
pub fn search(
    entries: &[Entry],
    audio: &[u32],
    start: usize,
    len: usize,
    range: usize,
) -> Vec<Hit> {
    search_inner(entries, audio, start, len, range).unwrap_or_default()
}

fn search_inner(
    entries: &[Entry],
    audio: &[u32],
    start: usize,
    len: usize,
    range: usize,
) -> Option<Vec<Hit>> {
    let first = start.checked_sub(range)?;
    let count = 2 * range + 1;
    let whole = sliding_v1(audio, first, len, count)?;
    let mut candidates: Vec<usize> = whole
        .iter()
        .enumerate()
        .filter(|(_, c)| entries.iter().any(|e| e.checksum == **c))
        .map(|(k, _)| k)
        .collect();
    // The 450th frame's checksum finds offsets for pressings whose entries
    // are all v2 (it is a v1-style sum over that one frame).
    if len >= (FRAME_450 + 1) * SECTOR_SAMPLES
        && let Some(f450) = sliding_v1(
            audio,
            first + FRAME_450 * SECTOR_SAMPLES,
            SECTOR_SAMPLES,
            count,
        )
    {
        candidates.extend(
            f450.iter()
                .enumerate()
                .filter(|(_, c)| **c != 0 && entries.iter().any(|e| e.checksum_450 == **c))
                .map(|(k, _)| k),
        );
    }
    candidates.sort_unstable();
    candidates.dedup();
    let mut hits = Vec::new();
    for k in candidates {
        let Some(track) = audio.get(first + k..first + k + len) else {
            continue;
        };
        let (v1, v2) = checksums(track);
        let confidence: u32 = entries
            .iter()
            .filter(|e| e.checksum == v1 || e.checksum == v2)
            .map(|e| u32::from(e.confidence))
            .sum();
        let (Ok(k), Ok(r)) = (i32::try_from(k), i32::try_from(range)) else {
            continue;
        };
        if confidence > 0 {
            hits.push(Hit {
                offset: k - r,
                confidence,
            });
        }
    }
    hits.sort_by_key(|h| (std::cmp::Reverse(h.confidence), h.offset.unsigned_abs()));
    Some(hits)
}

/// Samples AccurateRip leaves out at the start of the first track and at
/// the end of the last (`5 * 588 - 1` and `5 * 588`).
const SKIP_FIRST: usize = 5 * SECTOR_SAMPLES - 1;
const SKIP_LAST: usize = 5 * SECTOR_SAMPLES;

/// The shift of the pressing a rip is: the one most middle tracks matched
/// at (one pressing is one shift for the whole disc), given each middle
/// track's [`search`] hits. Ties: more confidence, then closest to zero.
pub fn best_shift(hits: &[Vec<Hit>]) -> Option<i32> {
    let mut tally: std::collections::BTreeMap<i32, (usize, u32)> = Default::default();
    for track in hits {
        for h in track {
            let t = tally.entry(h.offset).or_default();
            t.0 += 1;
            t.1 += h.confidence;
        }
    }
    tally
        .into_iter()
        .max_by_key(|(o, (tracks, conf))| (*tracks, *conf, std::cmp::Reverse(o.unsigned_abs())))
        .map(|(o, _)| o)
}

/// The first or last track checked at one shift, with AccurateRip's
/// skips (`5 * 588 - 1` samples at the start of the first track, `5 * 588`
/// at the end of the last). `audio` holds the track from `start`, `len`
/// samples, with up to [`SEARCH_RANGE`] samples of its neighbour.
pub fn edge_track_hit(
    entries: &[Entry],
    audio: &[u32],
    start: usize,
    len: usize,
    shift: i32,
    first: bool,
) -> Option<Hit> {
    let (head, tail) = if first {
        (SKIP_FIRST, 0)
    } else {
        (0, SKIP_LAST)
    };
    let (v1, v2) = shifted_checksums(audio, start, len, shift, head, tail);
    let confidence: u32 = entries
        .iter()
        .filter(|e| e.checksum == v1 || e.checksum == v2)
        .map(|e| u32::from(e.confidence))
        .sum();
    (confidence > 0).then_some(Hit {
        offset: shift,
        confidence,
    })
}

/// A whole rip checked against every pressing in an AccurateRip record,
/// not only the one its drive offset lines up with: [`best_shift`] of the
/// middle tracks, then every track at that shift. `audio` is the whole
/// disc, `starts` each track's first sample, `entries[i]` the record's
/// entries for track `i + 1`. `None` for a track that does not match (all
/// of them when no shift matches or the disc has fewer than three tracks).
pub fn pressing_check(entries: &[Vec<Entry>], audio: &[u32], starts: &[usize]) -> Vec<Option<Hit>> {
    let n = starts.len();
    if n < 3 || entries.len() != n {
        return vec![None; n];
    }
    let end = |i: usize| starts.get(i + 1).copied().unwrap_or(audio.len());
    let middle: Vec<Vec<Hit>> = (1..n - 1)
        .map(|i| {
            search(
                &entries[i],
                audio,
                starts[i],
                end(i) - starts[i],
                SEARCH_RANGE,
            )
        })
        .collect();
    let Some(shift) = best_shift(&middle) else {
        return vec![None; n];
    };
    (0..n)
        .map(|i| {
            let len = end(i) - starts[i];
            if i == 0 || i + 1 == n {
                edge_track_hit(&entries[i], audio, starts[i], len, shift, i == 0)
            } else {
                middle[i - 1].iter().find(|h| h.offset == shift).copied()
            }
        })
        .collect()
}

/// v1 and v2 of the `len` samples from `start + shift`, leaving out `head`
/// samples at the start and `tail` at the end (positions still count from
/// the track's start). Samples outside `audio` count as silence: they only
/// fall in the parts left out.
fn shifted_checksums(
    audio: &[u32],
    start: usize,
    len: usize,
    shift: i32,
    head: usize,
    tail: usize,
) -> (u32, u32) {
    let mut v1: u32 = 0;
    let mut v2: u32 = 0;
    let base = i64::try_from(start).unwrap_or(i64::MAX) + i64::from(shift);
    for k in head..len.saturating_sub(tail) {
        let at = base + i64::try_from(k).unwrap_or(i64::MAX);
        let x = usize::try_from(at)
            .ok()
            .and_then(|i| audio.get(i))
            .copied()
            .unwrap_or(0);
        let p = u64::from(x) * (k as u64 + 1);
        let lo = (p & 0xffff_ffff) as u32;
        let hi = (p >> 32) as u32;
        v1 = v1.wrapping_add(lo);
        v2 = v2.wrapping_add(lo).wrapping_add(hi);
    }
    (v1, v2)
}

/// The offsets every one of `discs` matched at (each disc: the offsets its
/// tracks matched at), closest to zero first.
pub fn agreed(discs: &[Vec<i32>]) -> Vec<i32> {
    let Some((head, rest)) = discs.split_first() else {
        return Vec::new();
    };
    let mut out: Vec<i32> = head
        .iter()
        .copied()
        .filter(|o| rest.iter().all(|d| d.contains(o)))
        .collect();
    out.sort_by_key(|o| (o.unsigned_abs(), *o));
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic noise.
    fn audio(n: usize) -> Vec<u32> {
        let mut x: u32 = 0x1234_5678;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x
            })
            .collect()
    }

    fn naive_v1(t: &[u32]) -> u32 {
        t.iter().enumerate().fold(0u32, |a, (i, x)| {
            a.wrapping_add(x.wrapping_mul(i as u32 + 1))
        })
    }

    #[test]
    fn sliding_matches_the_direct_sum() {
        let a = audio(5000);
        let s = sliding_v1(&a, 100, 1000, 300).unwrap();
        for (k, c) in s.iter().enumerate() {
            assert_eq!(*c, naive_v1(&a[100 + k..1100 + k]), "window {k}");
        }
        assert!(sliding_v1(&a, 4000, 1000, 2).is_none());
    }

    /// A disc of four tracks whose pressing in the record starts 700
    /// samples later than our rip: every track matches at that shift, the
    /// first and last with AccurateRip's skips.
    #[test]
    fn another_pressing_is_found_for_every_track() {
        let a = audio(60_000);
        let starts = [0, 15_000, 30_000, 45_000];
        let shift = 700i32;
        let entry = |i: usize| {
            let len = starts.get(i + 1).copied().unwrap_or(a.len()) - starts[i];
            let head = if i == 0 { SKIP_FIRST } else { 0 };
            let tail = if i == 3 { SKIP_LAST } else { 0 };
            let (v1, _) = shifted_checksums(&a, starts[i], len, shift, head, tail);
            vec![Entry {
                confidence: 20,
                checksum: v1,
                checksum_450: 0,
            }]
        };
        let entries: Vec<Vec<Entry>> = (0..4).map(entry).collect();
        let got = pressing_check(&entries, &a, &starts);
        assert!(
            got.iter().all(|h| *h
                == Some(Hit {
                    offset: 700,
                    confidence: 20
                })),
            "{got:?}"
        );
        // The middle-track sums agree with the plain ones.
        let (v1, _) = shifted_checksums(&a, 15_000, 15_000, 0, 0, 0);
        assert_eq!(v1, naive_v1(&a[15_000..30_000]));

        // Nothing matches: nothing is claimed.
        let other: Vec<Vec<Entry>> = (0..4)
            .map(|_| {
                vec![Entry {
                    confidence: 5,
                    checksum: 1,
                    checksum_450: 0,
                }]
            })
            .collect();
        assert!(
            pressing_check(&other, &a, &starts)
                .iter()
                .all(Option::is_none)
        );
    }

    #[test]
    fn agreed_keeps_offsets_every_disc_has() {
        assert_eq!(agreed(&[vec![12, 6, 0], vec![6, 42], vec![-62, 6]]), [6]);
        assert!(agreed(&[vec![12], vec![6]]).is_empty());
        assert!(agreed(&[]).is_empty());
    }

    #[test]
    fn frame_puts_left_low() {
        assert_eq!(frame(1, -1), 0xffff_0001);
    }

    #[test]
    fn finds_the_offset_by_v1_and_by_the_450_frame() {
        let range = 100;
        let len = 451 * SECTOR_SAMPLES + 50;
        let a = audio(len + 4 * range);
        // The pressing as submitted starts 37 samples into the raw read.
        let start = 2 * range;
        let true_start = start + 37;
        let (v1, v2) = checksums(&a[true_start..true_start + len]);
        let f450 =
            naive_v1(&a[true_start + 450 * SECTOR_SAMPLES..true_start + 451 * SECTOR_SAMPLES]);
        let v1_entry = Entry {
            confidence: 4,
            checksum: v1,
            checksum_450: 0,
        };
        let v2_entry = Entry {
            confidence: 9,
            checksum: v2,
            checksum_450: f450,
        };
        let other = Entry {
            confidence: 50,
            checksum: 1,
            checksum_450: 2,
        };
        let hits = search(&[other, v1_entry], &a, start, len, range);
        assert_eq!(
            hits,
            [Hit {
                offset: 37,
                confidence: 4
            }]
        );
        // Only a v2 entry: found through its 450 checksum.
        let hits = search(&[other, v2_entry], &a, start, len, range);
        assert_eq!(
            hits,
            [Hit {
                offset: 37,
                confidence: 9
            }]
        );
        assert!(search(&[other], &a, start, len, range).is_empty());
    }
}
