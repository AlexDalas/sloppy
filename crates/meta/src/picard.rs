//! Picard-compatible tags from a MusicBrainz release.
//!
//! Reproduces what MusicBrainz Picard 3.0.6 writes to FLAC (Vorbis comments)
//! with its default settings, so Navidrome, Picard and other players read our
//! files the same way. Behaviour was read from Picard's source (`mbjson.py`,
//! `album.py`, `track.py`, `formats/vorbis.py`, `options.py`) and written
//! afresh here; see `docs/apis.md` for the rules and the agreed deviations.
//!
//! Work happens in two steps, like Picard: first Picard's internal names
//! (`musicbrainz_recordingid`, `performer:organ`, `~internal`...), then the
//! conversion to Vorbis keys in [`to_vorbis`].

use std::collections::BTreeMap;

use crate::mb::{Artist, ArtistCredit, Genre, Medium, Relation, Release, Track};

/// MusicBrainz ID of the special "Various Artists" artist.
pub const VARIOUS_ARTISTS_ID: &str = "89ad4ac3-39f7-470e-963a-56509c546377";
/// MusicBrainz alias type "Artist name".
const ALIAS_TYPE_ARTIST_NAME_ID: &str = "894afba6-2816-3c24-8072-eadb66bd04bc";

/// Settings that change the tags. Defaults: Picard's, except genres (on, max
/// 3, artist fallback), as decided on 7 Dec 2026.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagOptions {
    pub genres: bool,
    pub max_genres: usize,
    /// Keep genres with at least this share (percent) of the top genre's votes.
    pub min_genre_usage: u32,
    /// Use the artists' genres when the recording, release and release group
    /// have none (Picard: off).
    pub artist_genre_fallback: bool,
    /// Genre names never written (Picard's default filter).
    pub excluded_genres: Vec<String>,
    pub various_artists_name: String,
}

impl Default for TagOptions {
    fn default() -> Self {
        Self {
            genres: true,
            max_genres: 3,
            min_genre_usage: 90,
            artist_genre_fallback: true,
            excluded_genres: ["seen live", "favorites", "fixme", "owned"]
                .map(String::from)
                .to_vec(),
            various_artists_name: "Various Artists".into(),
        }
    }
}

/// Ordered Vorbis comments: `(KEY, value)`, one entry per value.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Tags(pub Vec<(String, String)>);

impl Tags {
    /// All values of `key` (case-insensitive), in order.
    pub fn get(&self, key: &str) -> Vec<&str> {
        self.0
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
            .collect()
    }

    /// The first value of `key`.
    pub fn first(&self, key: &str) -> Option<&str> {
        self.get(key).into_iter().next()
    }

    pub fn push(&mut self, key: &str, value: impl Into<String>) {
        self.0.push((key.to_ascii_uppercase(), value.into()));
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }
}

/// Tags for one track of the ripped medium.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackTags {
    /// Position on the medium (1-based) = cyanrip's track number.
    pub position: u32,
    pub tags: Tags,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MapError {
    #[error("the release has no medium {0}")]
    NoSuchMedium(u32),
}

/// Picard's internal metadata: ordered keys, each with a list of values.
#[derive(Debug, Clone, Default)]
struct Meta(Vec<(String, Vec<String>)>);

impl Meta {
    fn slot(&mut self, key: &str) -> &mut Vec<String> {
        let i = match self.0.iter().position(|(k, _)| k == key) {
            Some(i) => i,
            None => {
                self.0.push((key.to_string(), Vec::new()));
                self.0.len() - 1
            }
        };
        &mut self.0[i].1
    }
    /// Replace all values. Empty values are dropped, as Picard skips them.
    fn set<I, S>(&mut self, key: &str, values: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let v: Vec<String> = values
            .into_iter()
            .map(Into::into)
            .filter(|s| !s.is_empty())
            .collect();
        *self.slot(key) = v;
    }
    fn set1(&mut self, key: &str, value: impl Into<String>) {
        self.set(key, [value.into()]);
    }
    fn add(&mut self, key: &str, value: impl Into<String>) {
        let value = value.into();
        if !value.is_empty() {
            self.slot(key).push(value);
        }
    }
    fn add_unique(&mut self, key: &str, value: impl Into<String>) {
        let value = value.into();
        let slot = self.slot(key);
        if !value.is_empty() && !slot.contains(&value) {
            slot.push(value);
        }
    }
    fn get(&self, key: &str) -> &[String] {
        self.0
            .iter()
            .find(|(k, _)| k == key)
            .map_or(&[], |(_, v)| v.as_slice())
    }
    fn has(&self, key: &str) -> bool {
        !self.get(key).is_empty()
    }
}

/// Tags for every track of the medium at `medium_position`.
///
/// `disc_ids` are the IDs the release was found by (`MUSICBRAINZ_DISCID` is
/// written only for those, as Picard does after "Lookup CD").
pub fn album_tags(
    release: &Release,
    medium_position: u32,
    disc_ids: &[&str],
    opts: &TagOptions,
) -> Result<Vec<TrackTags>, MapError> {
    let medium = release
        .media
        .iter()
        .find(|m| m.position == medium_position)
        .ok_or(MapError::NoSuchMedium(medium_position))?;
    let artists = ArtistIndex::new(release);

    // Release group first, then the release on top (Picard copies the
    // release group's metadata into the album before the release's).
    let mut album = Meta::default();
    let mut genre_votes: BTreeMap<String, u32> = BTreeMap::new();
    let mut djmixers: Vec<String> = Vec::new();
    if let Some(rg) = &release.release_group {
        album.add_unique("musicbrainz_releasegroupid", &rg.id);
        let mut types: Vec<String> = Vec::new();
        if let Some(p) = rg.primary_type.as_deref().filter(|p| !p.is_empty()) {
            types.push(p.to_lowercase());
        }
        for s in &rg.secondary_types {
            let s = s.to_lowercase();
            if !types.contains(&s) {
                types.push(s);
            }
        }
        if let Some(d) = rg.first_release_date.as_deref().filter(|d| !d.is_empty()) {
            album.set1("originaldate", d);
            album.set1("originalyear", d.chars().take(4).collect::<String>());
        }
        album.set("releasetype", types);
        relations(
            &rg.relations,
            &mut album,
            &artists,
            medium_position,
            &mut djmixers,
        );
        add_votes(&mut genre_votes, &rg.genres);
    }

    album.add_unique("musicbrainz_albumid", &release.id);
    let opt = |o: &Option<String>| o.clone().unwrap_or_default();
    album.set1("asin", opt(&release.asin));
    album.set1("barcode", opt(&release.barcode));
    album.set1("releasecountry", opt(&release.country));
    album.set1("date", opt(&release.date));
    album.set1("album", &release.title);
    if let Some(status) = release.status.as_deref() {
        album.set1("releasestatus", status.to_lowercase());
    }
    if !release.artist_credit.is_empty() {
        let c = credit(&release.artist_credit, &artists);
        album.set("musicbrainz_albumartistid", c.ids);
        album.set1("albumartist", c.name);
        album.set("albumartists", c.names);
        album.set1("albumartistsort", c.sort_name);
    }
    relations(
        &release.relations,
        &mut album,
        &artists,
        medium_position,
        &mut djmixers,
    );
    let (labels, catalog_numbers) = labels(release);
    album.set("label", labels);
    album.set("catalognumber", catalog_numbers);
    if let Some(script) = release
        .text_representation
        .as_ref()
        .and_then(|t| t.script.clone())
    {
        album.set1("script", script);
    }
    add_votes(&mut genre_votes, &release.genres);

    let va = album.get("musicbrainz_albumartistid") == [VARIOUS_ARTISTS_ID];
    if va {
        album.set1("albumartist", &opts.various_artists_name);
        album.set1("albumartistsort", &opts.various_artists_name);
    }
    album.set1("totaldiscs", release.media.len().to_string());

    // The medium.
    let mut disc = album;
    medium_meta(medium, &mut disc);
    for d in djmixers {
        disc.add_unique("djmixer", d);
    }
    if va {
        disc.set1("compilation", "1");
    }
    let ids: Vec<&str> = medium
        .discs
        .iter()
        .map(|d| d.id.as_str())
        .filter(|id| disc_ids.contains(id))
        .collect();
    disc.set("musicbrainz_discid", ids);

    let tracks = medium
        .tracks
        .iter()
        .map(|t| {
            let mut m = disc.clone();
            track_meta(t, &mut m, &artists, opts);
            if opts.genres {
                let genres = genres_for(t, &genre_votes, &artists, release, opts);
                m.set("genre", genres);
            }
            TrackTags {
                position: t.position,
                tags: to_vorbis(&m),
            }
        })
        .collect();
    Ok(tracks)
}

fn medium_meta(medium: &Medium, m: &mut Meta) {
    if let Some(f) = medium.format.as_deref() {
        m.set1("media", f);
    }
    m.set1("discnumber", medium.position.to_string());
    if let Some(t) = medium.title.as_deref() {
        m.set1("discsubtitle", t);
    }
    let total = medium.track_count + u32::from(medium.pregap.is_some());
    if total > 0 {
        m.set1("totaltracks", total.to_string());
    }
}

fn track_meta(t: &Track, m: &mut Meta, artists: &ArtistIndex, opts: &TagOptions) {
    let rec = &t.recording;
    m.add_unique("musicbrainz_recordingid", &rec.id);
    for isrc in &rec.isrcs {
        m.add("isrc", isrc);
    }
    let title = if t.title.is_empty() {
        &rec.title
    } else {
        &t.title
    };
    m.set1("title", title);
    m.add_unique("musicbrainz_trackid", &t.id);
    m.set1("tracknumber", t.position.to_string());
    // The track's credit wins over the recording's.
    let ac = if t.artist_credit.is_empty() {
        &rec.artist_credit
    } else {
        &t.artist_credit
    };
    if !ac.is_empty() {
        let c = credit(ac, artists);
        m.set("musicbrainz_artistid", c.ids);
        m.set1("artist", c.name);
        m.set1("artistsort", c.sort_name);
        m.set("artists", c.names);
    }
    if m.get("musicbrainz_artistid") == [VARIOUS_ARTISTS_ID] {
        m.set1("artist", &opts.various_artists_name);
        m.set1("artistsort", &opts.various_artists_name);
    }
}

/// Artist nodes by ID, so credits that lack aliases can use the release's
/// richer copy (Picard copies artist nodes across the same way).
struct ArtistIndex<'r> {
    by_id: BTreeMap<&'r str, &'r Artist>,
}

impl<'r> ArtistIndex<'r> {
    fn new(release: &'r Release) -> Self {
        let mut by_id: BTreeMap<&str, &Artist> = BTreeMap::new();
        let mut add = |credits: &'r [ArtistCredit]| {
            for c in credits {
                let e = by_id.entry(c.artist.id.as_str()).or_insert(&c.artist);
                if e.aliases.is_empty() && !c.artist.aliases.is_empty() {
                    *e = &c.artist;
                }
            }
        };
        add(&release.artist_credit);
        for m in &release.media {
            for t in &m.tracks {
                add(&t.artist_credit);
                add(&t.recording.artist_credit);
            }
        }
        Self { by_id }
    }

    /// The fullest node we have for this artist.
    fn best<'a>(&'a self, a: &'a Artist) -> &'a Artist {
        self.by_id.get(a.id.as_str()).copied().unwrap_or(a)
    }
}

struct Credit {
    name: String,
    sort_name: String,
    names: Vec<String>,
    ids: Vec<String>,
}

/// Picard's default "standardize artist names: variations only": use the
/// artist's own name, unless the credited name is an ended "artist name"
/// alias (a real name change), which keeps the name as credited.
fn standardized(credited: &str, artist: &Artist) -> bool {
    !artist.aliases.iter().any(|a| {
        a.type_id
            .as_deref()
            .is_none_or(|t| t == ALIAS_TYPE_ARTIST_NAME_ID)
            && a.ended
            && (credited == a.name || Some(credited) == a.sort_name.as_deref())
    })
}

fn sort_name_for(artist: &Artist, name: &str) -> String {
    let own_sort = artist.sort_name.clone().unwrap_or_default();
    if name == artist.name && !own_sort.is_empty() {
        return own_sort;
    }
    if let Some(sort) = artist
        .aliases
        .iter()
        .find(|a| a.name == name)
        .and_then(|a| a.sort_name.clone())
        .filter(|s| !s.is_empty())
    {
        return sort;
    }
    if own_sort.is_empty() {
        name.to_string()
    } else {
        own_sort
    }
}

fn credit(credits: &[ArtistCredit], artists: &ArtistIndex) -> Credit {
    let mut c = Credit {
        name: String::new(),
        sort_name: String::new(),
        names: Vec::new(),
        ids: Vec::new(),
    };
    for ac in credits {
        let artist = artists.best(&ac.artist);
        let (name, sort) = if standardized(&ac.name, artist) {
            (
                artist.name.clone(),
                artist.sort_name.clone().unwrap_or_default(),
            )
        } else {
            (ac.name.clone(), sort_name_for(artist, &ac.name))
        };
        let join = ac.joinphrase.as_deref().unwrap_or("");
        c.name.push_str(&name);
        c.name.push_str(join);
        c.sort_name.push_str(&sort);
        c.sort_name.push_str(join);
        c.names.push(name);
        c.ids.push(ac.artist.id.clone());
    }
    c
}

/// Relationship types that become tags (Picard's `_ARTIST_REL_TYPES`;
/// "mastering" and "recording" are deliberately absent there too).
fn artist_rel_tag(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "arranger" | "instrument arranger" | "orchestrator" | "vocal arranger" => "arranger",
        "audio" | "engineer" | "live sound" | "sound" => "engineer",
        "chorus master" => "performer:chorus master",
        "composer" => "composer",
        "concertmaster" => "performer:concertmaster",
        "conductor" => "conductor",
        "librettist" | "lyricist" => "lyricist",
        "mix-DJ" => "djmixer",
        "mix" => "mixer",
        "performing orchestra" => "performer:orchestra",
        "producer" => "producer",
        "remixer" => "remixer",
        "audio director" | "video director" => "director",
        "writer" => "writer",
        _ => return None,
    })
}

const PREFIX_ATTRS: [&str; 4] = ["guest", "additional", "minor", "solo"];

/// `performer:<this>` for vocal/instrument/performer credits, e.g.
/// "guest Hammond organ", "piano and drums", "vocals".
fn performer_role(kind: &str, attributes: &[String]) -> String {
    let (prefixes, nouns): (Vec<&str>, Vec<&str>) = attributes
        .iter()
        .map(String::as_str)
        .partition(|a| PREFIX_ATTRS.contains(a));
    let noun = match nouns.as_slice() {
        [] => match kind {
            "instrument" => "instruments".to_string(),
            "vocal" => "vocals".to_string(),
            _ => String::new(),
        },
        [one] => one.to_string(),
        [init @ .., last] => format!("{} and {last}", init.join(", ")),
    };
    format!("{} {noun}", prefixes.join(" ")).trim().to_string()
}

fn relations(
    rels: &[Relation],
    m: &mut Meta,
    artists: &ArtistIndex,
    medium_position: u32,
    djmixers: &mut Vec<String>,
) {
    for r in rels {
        match r.target_type.as_deref() {
            Some("artist") => {
                let Some(node) = &r.artist else { continue };
                let artist = artists.best(node);
                let mut name = artist.name.clone();
                let mut sort = artist.sort_name.clone().unwrap_or_default();
                if let Some(credited) = r.target_credit.as_deref().filter(|c| !c.is_empty())
                    && credited != artist.name
                    && !standardized(credited, artist)
                {
                    name = credited.to_string();
                    sort = sort_name_for(artist, credited);
                }
                let key = match r.kind.as_str() {
                    "vocal" | "instrument" | "performer" => {
                        format!("performer:{}", performer_role(&r.kind, &r.attributes))
                    }
                    "mix-DJ" if !r.attributes.is_empty() => {
                        // "medium 2": credited only on that disc.
                        for a in &r.attributes {
                            if let Some(n) = a.strip_prefix("medium ")
                                && n.trim().parse::<u32>() == Ok(medium_position)
                                && !djmixers.contains(&name)
                            {
                                djmixers.push(name.clone());
                            }
                        }
                        continue;
                    }
                    kind => match artist_rel_tag(kind) {
                        Some(k) => k.to_string(),
                        None => continue,
                    },
                };
                m.add_unique(&key, name);
                if key == "composer" {
                    m.add_unique("composersort", sort);
                    m.add_unique("musicbrainz_composerid", &artist.id);
                }
            }
            Some("url") => {
                let Some(url) = &r.url else { continue };
                match r.kind.as_str() {
                    "amazon asin" if !m.has("asin") => {
                        if let Some(asin) = asin_from_url(&url.resource) {
                            m.set1("asin", asin);
                        }
                    }
                    "license" => m.add("license", &url.resource),
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

/// The ASIN in an Amazon product URL (`/dp/X` or `/gp/product/X`).
fn asin_from_url(url: &str) -> Option<String> {
    let after = url
        .split_once("/dp/")
        .or_else(|| url.split_once("/gp/product/"))?
        .1;
    let asin: String = after
        .chars()
        .take_while(char::is_ascii_alphanumeric)
        .collect();
    (asin.len() == 10).then_some(asin)
}

fn labels(release: &Release) -> (Vec<String>, Vec<String>) {
    let mut labels = Vec::new();
    let mut numbers = Vec::new();
    for li in &release.label_info {
        if let Some(name) = li.label.as_ref().map(|l| l.name.clone())
            && !name.is_empty()
            && !labels.contains(&name)
        {
            labels.push(name);
        }
        if let Some(n) = li.catalog_number.clone()
            && !n.is_empty()
            && !numbers.contains(&n)
        {
            numbers.push(n);
        }
    }
    (labels, numbers)
}

fn add_votes(votes: &mut BTreeMap<String, u32>, genres: &[Genre]) {
    for g in genres {
        if g.count > 0 {
            *votes.entry(g.name.clone()).or_default() += g.count;
        }
    }
}

/// Picard's genre rule: votes from the recording, release and release group
/// added up; drop excluded names and those under `min_genre_usage` percent of
/// the top count; keep the `max_genres` most voted; title case; sort.
fn genres_for(
    t: &Track,
    album_votes: &BTreeMap<String, u32>,
    artists: &ArtistIndex,
    release: &Release,
    opts: &TagOptions,
) -> Vec<String> {
    let mut votes = album_votes.clone();
    add_votes(&mut votes, &t.recording.genres);
    if votes.is_empty() && opts.artist_genre_fallback {
        // Album artists; for Various Artists, the track's own artists.
        let credits = if release
            .artist_credit
            .iter()
            .any(|c| c.artist.id == VARIOUS_ARTISTS_ID)
        {
            &t.artist_credit
        } else {
            &release.artist_credit
        };
        for c in credits {
            add_votes(&mut votes, &artists.best(&c.artist).genres);
        }
    }
    pick_genres(&votes, opts)
}

fn pick_genres(votes: &BTreeMap<String, u32>, opts: &TagOptions) -> Vec<String> {
    if opts.max_genres == 0 {
        return Vec::new();
    }
    let kept: Vec<(&String, u32)> = votes
        .iter()
        .filter(|(name, _)| {
            !opts
                .excluded_genres
                .iter()
                .any(|x| x.eq_ignore_ascii_case(name))
        })
        .map(|(n, c)| (n, *c))
        .collect();
    let Some(top) = kept.iter().map(|(_, c)| *c).max().filter(|t| *t > 0) else {
        return Vec::new();
    };
    let mut kept: Vec<(&String, u32)> = kept
        .into_iter()
        .filter(|(_, c)| 100 * c / top >= opts.min_genre_usage)
        .collect();
    kept.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    let mut out: Vec<String> = kept
        .into_iter()
        .take(opts.max_genres)
        .map(|(n, _)| titlecase(n))
        .collect();
    out.sort();
    out
}

/// Capitalise the first letter of each word, keeping the rest as is. Word
/// boundaries are spaces and punctuation; a letter after an apostrophe that
/// follows a letter stays lower case ("children's music" → "Children's Music").
pub fn titlecase(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return out;
    };
    out.extend(first.to_uppercase());
    let mut prev = first;
    let mut capital = false;
    for c in chars {
        if (c == '\'' || c == '’') && prev.is_alphabetic() {
            capital = false;
            out.push(c);
        } else if is_word_boundary(c) {
            capital = true;
            out.push(c);
        } else if capital && c.is_alphabetic() {
            capital = false;
            out.extend(c.to_uppercase());
        } else {
            capital = false;
            out.push(c);
        }
        prev = c;
    }
    out
}

/// Space separators, modifier symbols (`^`, `` ` ``) and punctuation.
fn is_word_boundary(c: char) -> bool {
    if c.is_ascii() {
        return c == ' ' || (c.is_ascii_punctuation() && !"+<=>|~$".contains(c));
    }
    c.is_whitespace()
        || matches!(c, '\u{2010}'..='\u{2027}' | '\u{2030}'..='\u{205E}' | '\u{3000}'..='\u{303F}')
        || matches!(
            c,
            '¡' | '§' | '«' | '¶' | '·' | '»' | '¿' | '´' | '¨' | '¯' | '¸'
        )
}

/// Picard's date clean-up: trailing zero parts go (`1980-00-00` → `1980`).
pub fn sanitize_date(date: &str) -> String {
    let mut parts: Vec<u32> = Vec::new();
    for p in date.split('-').rev() {
        let p = p.trim();
        let n = if p.is_empty() {
            0
        } else {
            match p.parse::<u32>() {
                Ok(n) => n,
                Err(_) => break,
            }
        };
        if n != 0 || !parts.is_empty() {
            parts.push(n);
        }
    }
    parts.reverse();
    match parts.as_slice() {
        [y] => format!("{y:04}"),
        [y, m] => format!("{y:04}-{m:02}"),
        [y, m, d] => format!("{y:04}-{m:02}-{d:02}"),
        _ => String::new(),
    }
}

/// Picard's internal names → Vorbis keys (`formats/vorbis.py`).
fn to_vorbis(m: &Meta) -> Tags {
    let mut tags = Tags::default();
    for (name, values) in &m.0 {
        if name.starts_with('~') {
            continue;
        }
        for value in values {
            let (key, value) = if let Some(role) = name.strip_prefix("performer:") {
                let v = if role.is_empty() {
                    value.clone()
                } else {
                    format!("{value} ({role})")
                };
                ("performer".to_string(), v)
            } else if matches!(name.as_str(), "date" | "originaldate" | "releasedate") {
                (name.clone(), sanitize_date(value))
            } else {
                let key = match name.as_str() {
                    "musicbrainz_recordingid" => "musicbrainz_trackid",
                    "musicbrainz_trackid" => "musicbrainz_releasetrackid",
                    other => other,
                };
                (key.to_string(), value.clone())
            };
            if !value.is_empty() {
                tags.push(&key, value);
            }
        }
    }
    for (from, to) in [("totaltracks", "TRACKTOTAL"), ("totaldiscs", "DISCTOTAL")] {
        for v in m.get(from) {
            tags.push(to, v.clone());
        }
    }
    tags
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titlecase_like_picard() {
        assert_eq!(titlecase("pop punk"), "Pop Punk");
        assert_eq!(titlecase("post-hardcore"), "Post-Hardcore");
        assert_eq!(titlecase("children's music"), "Children's Music");
        assert_eq!(titlecase("hip hop"), "Hip Hop");
        assert_eq!(titlecase("r&b"), "R&B");
        assert_eq!(titlecase("drum and bass"), "Drum And Bass");
        assert_eq!(titlecase("synth-pop"), "Synth-Pop");
        assert_eq!(titlecase(""), "");
    }

    #[test]
    fn dates_like_picard() {
        assert_eq!(sanitize_date("2004-06-08"), "2004-06-08");
        assert_eq!(sanitize_date("1980-00-00"), "1980");
        assert_eq!(sanitize_date("1980-  -  "), "1980");
        assert_eq!(sanitize_date("1980-00-23"), "1980-00-23");
        assert_eq!(sanitize_date("2004"), "2004");
        assert_eq!(sanitize_date("2004-06"), "2004-06");
    }

    #[test]
    fn performer_roles_like_picard() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            performer_role("instrument", &a(&["Hammond organ"])),
            "Hammond organ"
        );
        assert_eq!(
            performer_role("instrument", &a(&["guest", "piano", "drums", "bass"])),
            "guest piano, drums and bass"
        );
        assert_eq!(performer_role("vocal", &a(&[])), "vocals");
        assert_eq!(
            performer_role("instrument", &a(&["additional"])),
            "additional instruments"
        );
        assert_eq!(performer_role("performer", &a(&[])), "");
    }

    #[test]
    fn genre_votes_like_picard() {
        let votes: BTreeMap<String, u32> = [("pop punk", 6), ("emo", 5), ("rock", 4)]
            .map(|(n, c)| (n.to_string(), c))
            .into();
        let opts = TagOptions::default();
        // 5/6 = 83% < 90%: only the top genre survives.
        assert_eq!(pick_genres(&votes, &opts), vec!["Pop Punk"]);
        let loose = TagOptions {
            min_genre_usage: 50,
            ..TagOptions::default()
        };
        assert_eq!(pick_genres(&votes, &loose), vec!["Emo", "Pop Punk", "Rock"]);
        let two = TagOptions {
            max_genres: 2,
            ..loose
        };
        assert_eq!(pick_genres(&votes, &two), vec!["Emo", "Pop Punk"]);
    }

    #[test]
    fn asin_from_amazon_urls() {
        assert_eq!(
            asin_from_url("https://www.amazon.com/gp/product/B00025ETIW").as_deref(),
            Some("B00025ETIW")
        );
        assert_eq!(
            asin_from_url("https://www.amazon.de/dp/B000002L8E/ref=x").as_deref(),
            Some("B000002L8E")
        );
        assert_eq!(asin_from_url("https://example.com/"), None);
    }
}
