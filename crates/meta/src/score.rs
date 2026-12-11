//! Choosing the release that matches the disc in the drive.
//!
//! Points (higher wins): the disc ID is on one of the release's media; the
//! release barcode equals the disc's MCN; the medium has the same number of
//! audio tracks; format CD; status Official; released in the preferred
//! country. Ties go to the earliest full date. Only a strict lead is a clear
//! winner; otherwise the caller shows a picker (M5) or the CLI lists them.

use crate::mb::{Medium, Release};

/// What we know about the disc in the drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscFacts {
    pub disc_id: String,
    /// Media catalogue number (the barcode the disc reports), if any.
    pub mcn: Option<String>,
    pub audio_tracks: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Preferences {
    /// ISO 3166-1 code, e.g. `AU`.
    pub country: Option<String>,
    /// Releases another disc of the same set already went to (a drive
    /// beside this one, or the music folder). A match among them wins, so
    /// both CDs of a double album end up in one album.
    pub prefer_releases: Vec<String>,
}

pub const DISC_ID_POINTS: u32 = 100;
pub const BARCODE_POINTS: u32 = 40;
pub const TRACK_COUNT_POINTS: u32 = 30;
pub const COUNTRY_POINTS: u32 = 15;
pub const OTHER_EVENT_COUNTRY_POINTS: u32 = 10;
pub const FORMAT_CD_POINTS: u32 = 10;
pub const OFFICIAL_POINTS: u32 = 10;
/// More than everything else together: the other disc's choice decides.
pub const SIBLING_POINTS: u32 = 300;

#[derive(Debug, Clone, PartialEq)]
pub struct Scored<'a> {
    pub release: &'a Release,
    pub score: u32,
    /// Why, in words, for logs and the CLI.
    pub reasons: Vec<&'static str>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Choice<'a> {
    /// No releases at all.
    None,
    /// One release scored strictly higher than the rest.
    Clear(Scored<'a>),
    /// Several share the top score; best first.
    Ambiguous(Vec<Scored<'a>>),
}

impl<'a> Choice<'a> {
    /// The best candidate, clear or not.
    pub fn best(&self) -> Option<&Scored<'a>> {
        match self {
            Choice::None => None,
            Choice::Clear(s) => Some(s),
            Choice::Ambiguous(v) => v.first(),
        }
    }
}

/// Barcodes compare without leading zeros: the disc's 13-digit MCN
/// `0093624861522` is the 12-digit UPC `093624861522`.
pub fn same_barcode(a: &str, b: &str) -> bool {
    let norm = |s: &str| {
        s.trim()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .trim_start_matches('0')
            .to_string()
    };
    let (a, b) = (norm(a), norm(b));
    !a.is_empty() && a == b
}

/// The medium of `r` that best fits the disc: the one with the disc ID, else
/// the first CD with the same track count.
pub fn matching_medium<'r>(r: &'r Release, disc: &DiscFacts) -> Option<&'r Medium> {
    r.medium_with_disc(&disc.disc_id).or_else(|| {
        r.media
            .iter()
            .find(|m| m.track_count == disc.audio_tracks && is_cd(m))
    })
}

fn is_cd(m: &Medium) -> bool {
    m.format.as_deref().is_some_and(|f| f.contains("CD"))
}

pub fn score<'a>(r: &'a Release, disc: &DiscFacts, prefs: &Preferences) -> Scored<'a> {
    let mut score = 0;
    let mut reasons = Vec::new();
    let mut add = |points, why| {
        score += points;
        reasons.push(why);
    };
    if r.medium_with_disc(&disc.disc_id).is_some() {
        add(DISC_ID_POINTS, "disc ID matches");
    }
    if prefs.prefer_releases.contains(&r.id) {
        add(SIBLING_POINTS, "another disc of it is already chosen");
    }
    if let (Some(mcn), Some(barcode)) = (&disc.mcn, &r.barcode)
        && same_barcode(mcn, barcode)
    {
        add(BARCODE_POINTS, "barcode matches the disc");
    }
    let medium = matching_medium(r, disc);
    if medium.is_some_and(|m| m.track_count == disc.audio_tracks) {
        add(TRACK_COUNT_POINTS, "same number of tracks");
    }
    if medium.is_some_and(is_cd) {
        add(FORMAT_CD_POINTS, "CD");
    }
    if r.status.as_deref() == Some("Official") {
        add(OFFICIAL_POINTS, "official release");
    }
    if let Some(want) = prefs.country.as_deref() {
        if r.country.as_deref() == Some(want) {
            add(COUNTRY_POINTS, "released in your country");
        } else if r.countries().contains(&want) {
            add(OTHER_EVENT_COUNTRY_POINTS, "also released in your country");
        }
    }
    Scored {
        release: r,
        score,
        reasons,
    }
}

/// Sort key for dates: precise dates first within a year, unknown last.
fn date_key(d: Option<&str>) -> String {
    match d {
        Some(d) if !d.is_empty() => {
            let mut parts = d.splitn(3, '-');
            let y = parts.next().unwrap_or("9999");
            let m = parts.next().unwrap_or("99");
            let day = parts.next().unwrap_or("99");
            format!("{y:0>4}-{m:0>2}-{day:0>2}")
        }
        _ => "9999-99-99".into(),
    }
}

pub fn choose<'a>(releases: &'a [Release], disc: &DiscFacts, prefs: &Preferences) -> Choice<'a> {
    let mut scored: Vec<Scored<'a>> = releases.iter().map(|r| score(r, disc, prefs)).collect();
    scored.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| {
                date_key(a.release.date.as_deref()).cmp(&date_key(b.release.date.as_deref()))
            })
            .then_with(|| a.release.id.cmp(&b.release.id))
    });
    match scored.as_slice() {
        [] => Choice::None,
        [one] => Choice::Clear(one.clone()),
        [first, second, ..] if first.score > second.score => Choice::Clear(first.clone()),
        _ => {
            let top = scored[0].score;
            Choice::Ambiguous(scored.into_iter().filter(|s| s.score == top).collect())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn barcodes_ignore_leading_zeros() {
        assert!(same_barcode("0093624861522", "093624861522"));
        assert!(!same_barcode("0093624861522", "9325583027871"));
        assert!(!same_barcode("0000000000000", "000"));
        assert!(!same_barcode("", ""));
    }

    #[test]
    fn date_keys_prefer_precise_dates() {
        assert!(date_key(Some("2004-06-08")) < date_key(Some("2004")));
        assert!(date_key(Some("2004")) < date_key(Some("2005-01-01")));
        assert!(date_key(Some("2004")) < date_key(None));
    }
}
