//! The CUETools database (CTDB): a second list of other people's rips, with
//! more pressings than AccurateRip (decision 0010).
//!
//! - [`lookup_url`]: `lookup2.php` for a disc's table of contents.
//! - [`parse`]: its XML answer, one [`CtdbEntry`] per pressing (or per
//!   submission that differs).
//! - [`check_tracks`]: each track's CRC-32 compared with the entries' track
//!   CRCs, at every sample offset within five sectors, the way CUETools'
//!   own client does it (`CTDBCRC`, `CUETools.AccurateRip/AccurateRip.cs`).
//!
//! The CRC is the standard CRC-32 (zlib's) of the track's samples as 16-bit
//! little-endian stereo (left first). The disc's first [`EDGE_SAMPLES`]
//! are left out of the first track, and the last [`EDGE_SAMPLES`] plus the
//! disc's length modulo [`EDGE_SAMPLES`] out of the last ([`end_skip`]),
//! as CUETools' `CDRepair` sizes its last stride. Entries keep each pressing at one alignment, which need not be
//! AccurateRip's: a rip of the main pressing can match at a few hundred
//! samples' shift, so offsets are searched (verified on a real rip).

use crate::model::DiscInfo;

/// The host CUETools' client uses (`CUEToolsDB.cs`, `defaultServer`).
pub const HOST: &str = "db.cuetools.net";

/// Samples left out at the start of the disc (10 sectors), and at least
/// as many at the end.
pub const EDGE_SAMPLES: usize = 10 * SECTOR_SAMPLES;

/// Offsets are searched this far either way (five sectors, less one, as
/// CUETools does).
pub const SEARCH_RANGE: usize = 5 * SECTOR_SAMPLES - 1;

const SECTOR_SAMPLES: usize = 588;

/// One entry of a CTDB answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CtdbEntry {
    /// How many rips agreed with it.
    pub confidence: u32,
    /// CRC-32 of each audio track, track 1 first.
    pub track_crcs: Vec<u32>,
}

/// A track CTDB confirmed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CtdbMatch {
    /// Confidence of every entry the track matched (at the best offset).
    pub confidence: u32,
    /// The shift at which it matched, in samples.
    pub offset: i32,
}

/// The table of contents as CTDB takes it: each track's start and the
/// lead-out, in sectors from the first track (no 150-sector lead-in),
/// joined with `:`. `None` for discs with a data track or gaps in the
/// track list (not checked).
pub fn toc(disc: &DiscInfo) -> Option<String> {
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
    let mut parts: Vec<String> = tracks
        .iter()
        .map(|t| t.start_lsn.map(|s| s.to_string()))
        .collect::<Option<_>>()?;
    parts.push((tracks.last()?.end_lsn? + 1).to_string());
    Some(parts.join(":"))
}

/// The lookup URL for a table of contents from [`toc`]: CTDB entries only,
/// no album details.
pub fn lookup_url(toc: &str) -> String {
    format!("http://{HOST}/lookup2.php?version=3&ctdb=1&fuzzy=1&metadata=none&toc={toc}")
}

/// The entries of a `lookup2.php` answer whose table of contents is
/// `toc` and that list a CRC for each of `tracks` tracks. Anything that
/// is not an entry is skipped.
pub fn parse(xml: &str, toc: &str, tracks: usize) -> Vec<CtdbEntry> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<entry ") {
        let after = &rest[start + "<entry ".len()..];
        let Some(end) = after.find('>') else { break };
        let tag = &after[..end];
        rest = &after[end..];
        if attr(tag, "toc") != Some(toc) {
            continue;
        }
        let Some(confidence) = attr(tag, "confidence").and_then(|c| c.parse().ok()) else {
            continue;
        };
        let Some(crcs) = attr(tag, "trackcrcs") else {
            continue;
        };
        let track_crcs: Option<Vec<u32>> = crcs
            .split_whitespace()
            .map(|h| u32::from_str_radix(h, 16).ok())
            .collect();
        match track_crcs {
            Some(c) if c.len() == tracks => out.push(CtdbEntry {
                confidence,
                track_crcs: c,
            }),
            _ => {}
        }
    }
    out
}

/// The value of `name="..."` in a tag's attributes.
fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let key = format!("{name}=\"");
    let mut from = 0;
    while let Some(i) = tag[from..].find(&key) {
        let at = from + i;
        // A whole attribute name, not the end of a longer one.
        if at == 0 || tag.as_bytes()[at - 1].is_ascii_whitespace() {
            let value = &tag[at + key.len()..];
            return value.find('"').map(|e| &value[..e]);
        }
        from = at + key.len();
    }
    None
}

/// Each track checked against `entries`. `audio` is the whole disc's
/// samples (every track, in order, as from
/// [`frame`](crate::offset_search::frame)); `starts` each track's first
/// sample in it. `None` for a track no entry confirms.
pub fn check_tracks(
    entries: &[CtdbEntry],
    audio: &[u32],
    starts: &[usize],
) -> Vec<Option<CtdbMatch>> {
    let n = starts.len();
    let disc = audio.len().saturating_sub(*starts.first().unwrap_or(&0));
    (0..n)
        .map(|i| {
            let end = starts.get(i + 1).copied().unwrap_or(audio.len());
            check_track(entries, i, n, disc, audio, starts[i], end)
        })
        .collect()
}

/// Samples left out at the end of a disc `disc_samples` long.
pub fn end_skip(disc_samples: usize) -> usize {
    EDGE_SAMPLES + disc_samples % EDGE_SAMPLES
}

/// Track `index` (0-based) of `tracks` on a disc of `disc_samples`
/// checked against `entries`: its samples are `audio[start..end]`, with up to [`SEARCH_RANGE`] samples of
/// each neighbour around them (none before the first track or after the
/// last).
pub fn check_track(
    entries: &[CtdbEntry],
    index: usize,
    tracks: usize,
    disc_samples: usize,
    audio: &[u32],
    start: usize,
    end: usize,
) -> Option<CtdbMatch> {
    let a = if index == 0 {
        start.checked_add(EDGE_SAMPLES)?
    } else {
        start
    };
    let b = if index + 1 == tracks {
        end.checked_sub(end_skip(disc_samples))?
    } else {
        end
    };
    let wanted: Vec<(u32, u32)> = entries
        .iter()
        .filter_map(|e| Some((*e.track_crcs.get(index)?, e.confidence)))
        .collect();
    check_window(audio, a, b, &wanted)
}

/// The best match of the window `a..b`, shifted by each offset in range,
/// against `wanted` (CRC, confidence) pairs.
fn check_window(audio: &[u32], a: usize, b: usize, wanted: &[(u32, u32)]) -> Option<CtdbMatch> {
    if b <= a || wanted.is_empty() {
        return None;
    }
    let range = SEARCH_RANGE;
    // Offsets whose window stays inside the disc.
    let lo = a.min(range);
    let hi = audio.len().checked_sub(b)?.min(range);
    let first = a - lo;
    let len = b - a;
    let count = lo + hi + 1;
    let shift = Shift::by_bytes(len * 4);
    let mut reg = raw_crc(0, &audio[first..first + len]);
    let mut best: Option<CtdbMatch> = None;
    for k in 0..count {
        let crc = reg ^ shift.zeros_crc;
        let confidence: u32 = wanted
            .iter()
            .filter(|(c, _)| *c == crc)
            .map(|(_, n)| n)
            .sum();
        if confidence > 0 {
            let offset = i32::try_from(k).ok()? - i32::try_from(lo).ok()?;
            let better = best.is_none_or(|m| {
                confidence > m.confidence
                    || (confidence == m.confidence
                        && offset.unsigned_abs() < m.offset.unsigned_abs())
            });
            if better {
                best = Some(CtdbMatch { confidence, offset });
            }
        }
        if k + 1 < count {
            let gone = audio[first + k];
            let new = audio[first + k + len];
            reg = raw_crc(reg, &[new]) ^ shift.apply(raw_crc(0, &[gone]));
        }
    }
    best
}

/// The standard reflected CRC-32 table (polynomial 0xEDB88320).
const TABLE: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
};

/// The CRC register after the samples' bytes, from `reg`, with no initial
/// value or final XOR (so it is linear in the bytes).
fn raw_crc(mut reg: u32, samples: &[u32]) -> u32 {
    for s in samples {
        for byte in s.to_le_bytes() {
            reg = TABLE[((reg ^ u32::from(byte)) & 0xff) as usize] ^ (reg >> 8);
        }
    }
    reg
}

/// Appending `n` zero bytes to the CRC register, as a 32×32 bit matrix
/// over GF(2) (zlib's `crc32_combine` method), and the standard CRC-32 of
/// `n` zero bytes.
struct Shift {
    /// Column `j`: the register `1 << j` after the zeros.
    columns: [u32; 32],
    zeros_crc: u32,
}

impl Shift {
    fn by_bytes(n: usize) -> Self {
        // One zero byte.
        let mut one = [0u32; 32];
        for (j, col) in one.iter_mut().enumerate() {
            let r = 1u32 << j;
            *col = TABLE[(r & 0xff) as usize] ^ (r >> 8);
        }
        let mut result = identity();
        let mut power = one;
        let mut k = n;
        while k > 0 {
            if k & 1 == 1 {
                result = compose(&power, &result);
            }
            power = compose(&power, &power);
            k >>= 1;
        }
        let shift = Self {
            columns: result,
            zeros_crc: 0,
        };
        let zeros_crc = !shift.apply(0xFFFF_FFFF);
        Self { zeros_crc, ..shift }
    }

    fn apply(&self, reg: u32) -> u32 {
        times(&self.columns, reg)
    }
}

fn identity() -> [u32; 32] {
    let mut m = [0u32; 32];
    for (j, col) in m.iter_mut().enumerate() {
        *col = 1 << j;
    }
    m
}

fn times(m: &[u32; 32], v: u32) -> u32 {
    let mut out = 0;
    for (j, col) in m.iter().enumerate() {
        if v >> j & 1 == 1 {
            out ^= col;
        }
    }
    out
}

/// `a` after `b`.
fn compose(a: &[u32; 32], b: &[u32; 32]) -> [u32; 32] {
    let mut m = [0u32; 32];
    for (j, col) in m.iter_mut().enumerate() {
        *col = times(a, b[j]);
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    /// zlib's CRC-32 of the samples' bytes (bit by bit, for checking).
    fn slow_crc(samples: &[u32]) -> u32 {
        let mut c = 0xFFFF_FFFFu32;
        for s in samples {
            for byte in s.to_le_bytes() {
                c ^= u32::from(byte);
                for _ in 0..8 {
                    c = if c & 1 != 0 {
                        0xEDB8_8320 ^ (c >> 1)
                    } else {
                        c >> 1
                    };
                }
            }
        }
        !c
    }

    fn noise(n: usize, seed: u32) -> Vec<u32> {
        let mut x = seed;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x
            })
            .collect()
    }

    #[test]
    fn crc_is_zlibs() {
        // The CRC-32 check value: "12345678" gives 0x9AE0DAAF.
        let b = *b"12345678";
        let s = [
            u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
        ];
        assert_eq!(slow_crc(&s), 0x9AE0_DAAF);
        let audio = noise(1000, 11);
        assert_eq!(
            slow_crc(&audio),
            raw_crc(0, &audio) ^ Shift::by_bytes(4000).zeros_crc
        );
    }

    #[test]
    fn a_shifted_pressing_is_found_at_its_offset() {
        let audio = noise(40_000, 7);
        let starts = [0, 12_000, 25_000];
        // Entry CRCs of a pressing whose middle track starts 300 samples
        // later than ours (and whose other tracks we do not match).
        let middle = slow_crc(&audio[12_300..25_300]);
        let entries = [
            CtdbEntry {
                confidence: 40,
                track_crcs: vec![1, middle, 2],
            },
            CtdbEntry {
                confidence: 2,
                track_crcs: vec![3, middle, 4],
            },
        ];
        let got = check_tracks(&entries, &audio, &starts);
        assert_eq!(got[0], None);
        assert_eq!(
            got[1],
            Some(CtdbMatch {
                confidence: 42,
                offset: 300
            })
        );
        assert_eq!(got[2], None);
    }

    #[test]
    fn first_and_last_tracks_leave_the_disc_edges_out() {
        let audio = noise(30_000, 3);
        let starts = [0, 10_000, 20_000];
        let first = slow_crc(&audio[EDGE_SAMPLES..10_000]);
        let last = slow_crc(&audio[20_000..30_000 - end_skip(30_000)]);
        assert_eq!(end_skip(30_000), 5880 + 600);
        let entries = [CtdbEntry {
            confidence: 9,
            track_crcs: vec![first, 0, last],
        }];
        let got = check_tracks(&entries, &audio, &starts);
        assert_eq!(got[0].map(|m| m.offset), Some(0));
        assert_eq!(got[1], None);
        assert_eq!(got[2].map(|m| (m.offset, m.confidence)), Some((0, 9)));
    }

    #[test]
    fn answer_is_parsed() {
        let xml = r#"<ctdb xmlns="http://db.cuetools.net/ns/mmd-1.0#">
 <entry confidence="551" crc32="f41174c4" id="11821801" npar="8" stride="5880" toc="0:10:20" trackcrcs="bb4c1d96 bf804dd2" />
 <entry confidence="1" crc32="56a7567b" id="2" toc="0:10:20" trackcrcs="00000001" />
 <entry confidence="3" crc32="1" id="3" toc="0:11:20" trackcrcs="00000001 00000002" />
</ctdb>"#;
        let got = parse(xml, "0:10:20", 2);
        assert_eq!(
            got,
            [CtdbEntry {
                confidence: 551,
                track_crcs: vec![0xbb4c_1d96, 0xbf80_4dd2]
            }]
        );
        assert_eq!(attr(r#"toc="1" xtoc="2""#, "xtoc"), Some("2"));
        assert_eq!(attr(r#"xtoc="2" toc="1""#, "toc"), Some("1"));
    }
}
