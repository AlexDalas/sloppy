//! Lyrics from LRCLIB (`docs/apis.md`).
//!
//! Every record LRCLIB has for the song is gathered (`/api/get`, which uses
//! the album and length, and `/api/search` by title and artist) and ranked
//! by how well it fits the song (decided 7 Dec 2026: "the result that syncs
//! best, using the time of the song and the time given from LRCLIB"):
//!
//! 1. it fits: its length is within ±2 s of the song's (LRCLIB's own
//!    tolerance) and its synced lines do not run past the song's end;
//! 2. synced (or instrumental) before plain;
//! 3. the same title before a different one;
//! 4. the closest length.
//!
//! When the song's length is unknown, `/api/get`'s record is taken as
//! fitting (LRCLIB matched it by title, artist and album).
//!
//! The best one that fits is used automatically; the album view lists them
//! all so the user can pick another. `instrumental: true` means "write
//! nothing".
//!
//! Requests go one at a time through the shared client, which spaces them
//! (LRCLIB asks for sequential requests with a short pause) and honours
//! `Retry-After`.

use sloppy_net::{Client, NetError, Transport, query_escape};

pub const LRCLIB_BASE: &str = "https://lrclib.net";
/// LRCLIB's own matching tolerance.
pub const DURATION_TOLERANCE_SECS: f64 = 2.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LyricsQuery {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_secs: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lyrics {
    /// LRC text with `[mm:ss.xx]` line timestamps.
    Synced(String),
    Plain(String),
    /// LRCLIB says the track has no words: write nothing.
    Instrumental,
    NotFound,
}

impl Lyrics {
    /// Text for the `LYRICS` tag (synced LRC or plain), if any.
    pub fn text(&self) -> Option<&str> {
        match self {
            Lyrics::Synced(t) | Lyrics::Plain(t) => Some(t),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    #[serde(default)]
    id: i64,
    #[serde(default)]
    track_name: String,
    #[serde(default)]
    artist_name: String,
    #[serde(default)]
    album_name: String,
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default)]
    instrumental: bool,
    #[serde(default)]
    plain_lyrics: Option<String>,
    #[serde(default)]
    synced_lyrics: Option<String>,
    /// Came from `/api/get` (LRCLIB's own match by title, album, length).
    #[serde(skip)]
    from_get: bool,
}

impl Record {
    fn synced(&self) -> Option<&str> {
        self.synced_lyrics
            .as_deref()
            .filter(|s| !s.trim().is_empty())
    }
    fn plain(&self) -> Option<&str> {
        self.plain_lyrics
            .as_deref()
            .filter(|s| !s.trim().is_empty())
    }
    fn into_lyrics(self) -> Lyrics {
        if self.instrumental {
            return Lyrics::Instrumental;
        }
        if let Some(s) = self.synced() {
            return Lyrics::Synced(s.to_string());
        }
        match self.plain() {
            Some(p) => Lyrics::Plain(p.to_string()),
            None => Lyrics::NotFound,
        }
    }
}

/// One LRCLIB record for a song, ranked against it.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    /// LRCLIB's record id.
    pub id: i64,
    pub title: String,
    pub artist: String,
    pub album: String,
    /// The record's length in seconds.
    pub duration_secs: Option<f64>,
    pub lyrics: Lyrics,
    /// Seconds between the record's length and the song's.
    pub off_by: Option<f64>,
    /// Within ±2 s, and synced lines end before the song does.
    pub fits: bool,
}

impl Candidate {
    pub fn is_synced(&self) -> bool {
        matches!(self.lyrics, Lyrics::Synced(_))
    }
}

/// Every LRCLIB record for the song, best first (see the module docs).
pub async fn candidates<T: Transport>(
    client: &Client<T>,
    q: &LyricsQuery,
) -> Result<Vec<Candidate>, NetError> {
    if q.title.trim().is_empty() || q.artist.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut url = format!(
        "{LRCLIB_BASE}/api/get?track_name={}&artist_name={}",
        query_escape(&q.title),
        query_escape(&q.artist)
    );
    if !q.album.is_empty() {
        url.push_str(&format!("&album_name={}", query_escape(&q.album)));
    }
    if (1..=3600).contains(&q.duration_secs) {
        url.push_str(&format!("&duration={}", q.duration_secs));
    }
    let mut records: Vec<Record> = client
        .get_json::<Record>(&url, &[])
        .await?
        .into_iter()
        .map(|r| Record {
            from_get: true,
            ..r
        })
        .collect();
    let url = format!(
        "{LRCLIB_BASE}/api/search?track_name={}&artist_name={}",
        query_escape(&q.title),
        query_escape(&q.artist)
    );
    let found: Option<Vec<Record>> = client.get_json(&url, &[]).await?;
    for r in found.unwrap_or_default() {
        if r.id == 0 || !records.iter().any(|o| o.id == r.id) {
            records.push(r);
        }
    }
    Ok(rank(records, q))
}

/// LRCLIB's records for words the user typed (`/api/search?q=`), ranked
/// against the song `q` as [`candidates`] are (so the fit still shows).
pub async fn search<T: Transport>(
    client: &Client<T>,
    text: &str,
    q: &LyricsQuery,
) -> Result<Vec<Candidate>, NetError> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let url = format!("{LRCLIB_BASE}/api/search?q={}", query_escape(text));
    let found: Option<Vec<Record>> = client.get_json(&url, &[]).await?;
    Ok(rank(found.unwrap_or_default(), q))
}

/// The best lyrics that fit the song, or `NotFound`.
pub async fn find_lyrics<T: Transport>(
    client: &Client<T>,
    q: &LyricsQuery,
) -> Result<Lyrics, NetError> {
    Ok(candidates(client, q)
        .await?
        .into_iter()
        .find(|c| c.fits)
        .map_or(Lyrics::NotFound, |c| c.lyrics))
}

/// Letters and digits only, lower case: "Helena (So Long)" ~ "helenasolong".
fn simple(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Time of the last `[mm:ss.xx]` line, in seconds.
fn last_line_secs(text: &str) -> Option<f64> {
    text.lines()
        .filter_map(|l| {
            let l = l.trim_start().strip_prefix('[')?;
            let (stamp, _) = l.split_once(']')?;
            let (m, s) = stamp.split_once(':')?;
            Some(m.parse::<f64>().ok()? * 60.0 + s.parse::<f64>().ok()?)
        })
        .reduce(f64::max)
}

fn rank(records: Vec<Record>, q: &LyricsQuery) -> Vec<Candidate> {
    let target = f64::from(q.duration_secs);
    let title = simple(&q.title);
    let mut out: Vec<(Candidate, bool)> = records
        .into_iter()
        .filter(|r| r.instrumental || r.synced().is_some() || r.plain().is_some())
        .map(|r| {
            let off_by = r
                .duration
                .map(|d| (d - target).abs())
                .filter(|_| target > 0.0);
            let ends_in_time = r
                .synced()
                .and_then(last_line_secs)
                .is_none_or(|end| target <= 0.0 || end <= target + DURATION_TOLERANCE_SECS);
            // Song length unknown: LRCLIB's own match is the best guess.
            let fits = if target > 0.0 {
                off_by.is_some_and(|d| d <= DURATION_TOLERANCE_SECS) && ends_in_time
            } else {
                r.from_get
            };
            let same_title = simple(&r.track_name) == title;
            let c = Candidate {
                id: r.id,
                title: r.track_name.clone(),
                artist: r.artist_name.clone(),
                album: r.album_name.clone(),
                duration_secs: r.duration,
                off_by,
                fits,
                lyrics: r.into_lyrics(),
            };
            (c, same_title)
        })
        .collect();
    out.sort_by(|(a, at), (b, bt)| {
        let kind = |c: &Candidate| u8::from(matches!(c.lyrics, Lyrics::Plain(_)));
        b.fits
            .cmp(&a.fits)
            .then(kind(a).cmp(&kind(b)))
            .then(bt.cmp(at))
            .then(
                a.off_by
                    .unwrap_or(f64::MAX)
                    .total_cmp(&b.off_by.unwrap_or(f64::MAX)),
            )
    });
    out.into_iter().map(|(c, _)| c).collect()
}

/// True when `text` has at least one `[mm:ss.xx]` line.
pub fn is_synced(text: &str) -> bool {
    text.lines().any(|l| {
        let l = l.trim_start();
        l.starts_with('[')
            && l.get(1..3)
                .is_some_and(|m| m.bytes().all(|b| b.is_ascii_digit()))
            && l.get(3..4) == Some(":")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(duration: f64, synced: Option<&str>, plain: Option<&str>, instrumental: bool) -> Record {
        Record {
            id: duration as i64,
            track_name: "Helena".into(),
            duration: Some(duration),
            instrumental,
            plain_lyrics: plain.map(String::from),
            synced_lyrics: synced.map(String::from),
            ..Record::default()
        }
    }

    fn q(duration_secs: u32) -> LyricsQuery {
        LyricsQuery {
            title: "Helena".into(),
            artist: "My Chemical Romance".into(),
            album: String::new(),
            duration_secs,
        }
    }

    fn best(recs: Vec<Record>, secs: u32) -> Lyrics {
        rank(recs, &q(secs))
            .into_iter()
            .find(|c| c.fits)
            .map_or(Lyrics::NotFound, |c| c.lyrics)
    }

    #[test]
    fn records_are_ranked_by_fit_kind_title_then_length() {
        let recs = vec![
            rec(200.0, None, Some("plain near"), false),
            rec(201.5, Some("[00:01.00] synced"), Some("p"), false),
            rec(200.5, Some("[00:01.00] closer"), Some("p"), false),
            rec(230.0, Some("[00:01.00] too long"), None, false),
        ];
        let ranked = rank(recs.clone(), &q(200));
        assert_eq!(ranked[0].lyrics, Lyrics::Synced("[00:01.00] closer".into()));
        assert_eq!(ranked[1].lyrics, Lyrics::Synced("[00:01.00] synced".into()));
        assert_eq!(ranked[2].lyrics, Lyrics::Plain("plain near".into()));
        assert!(!ranked[3].fits, "30 s off is listed last, not used");

        let only_far = vec![rec(250.0, Some("[00:01.00] x"), None, false)];
        assert_eq!(best(only_far, 200), Lyrics::NotFound);
        let instrumental = vec![rec(199.0, None, None, true)];
        assert_eq!(best(instrumental, 200), Lyrics::Instrumental);

        // Lines after the song's end: another song's lyrics.
        let runs_over = vec![rec(200.0, Some("[00:01.00] a\n[03:40.00] b"), None, false)];
        assert_eq!(best(runs_over, 200), Lyrics::NotFound);

        // Same length: the same title wins.
        let mut other = rec(200.0, Some("[00:01.00] other"), None, false);
        other.track_name = "Helena Helena".into();
        other.id = 1;
        let same = rec(201.0, Some("[00:01.00] same"), None, false);
        assert_eq!(
            best(vec![other, same], 200),
            Lyrics::Synced("[00:01.00] same".into())
        );
    }

    #[test]
    fn synced_detection() {
        assert!(is_synced(
            "[00:02.05] First test line\n[00:04.98] Second test line"
        ));
        assert!(!is_synced("First test line\nSecond test line"));
        assert!(!is_synced("[Chorus]\nla la"));
    }
}
