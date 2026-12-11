//! From ripped files in a staging folder to a finished album in the library.
//!
//! 1. [`identify`]: MusicBrainz disc lookup, release scoring, full release.
//!    Runs while cyanrip is still ripping.
//! 2. [`plan_album`]: Picard tags and destination names for every track.
//!    [`AlbumPlan::conflicts`] tells early if the album is already there.
//! 3. [`fetch_extras`]: cover (Apple, then Cover Art Archive) and lyrics
//!    (LRCLIB). Failures here never stop the album; they are only counted.
//! 4. [`finish`]: write tags, cover and lyrics into the staged files, then
//!    move everything into the library in one go (never overwriting).
//!
//! Network goes through `sloppy_net::Client` (rate limits, retries), disk
//! writes through `sloppy_tags` (copy, check, rename) and
//! `sloppy_library::move_album` (all or nothing).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use sloppy_art::{AlbumQuery, ArtError, ArtOptions, Cover};
use sloppy_library::cue::CueNames;
use sloppy_library::{AlbumMove, MoveError, Moved, PlannedFile, move_album};
use sloppy_lyrics::{Lyrics, LyricsQuery};
use sloppy_meta::naming::{self, NamingOptions, Template, TemplateError};
use sloppy_meta::picard::{self, MapError, TagOptions, Tags};
use sloppy_meta::score::{self, Choice, DiscFacts, Preferences};
use sloppy_meta::{MusicBrainz, Release};
use sloppy_net::{Client, NetError, Transport};
use sloppy_rip::DiscInfo;
use sloppy_tags::TagError;

#[derive(Debug, thiserror::Error)]
pub enum PipelineError {
    #[error("cyanrip did not report a disc ID")]
    NoDiscId,
    #[error("MusicBrainz does not know this CD (disc ID {disc_id})")]
    NotFound { disc_id: String },
    #[error("MusicBrainz has no release {0}")]
    NoSuchRelease(String),
    #[error("release {release} has no medium that matches this CD")]
    NoMatchingMedium { release: String },
    #[error(transparent)]
    Net(#[from] NetError),
    #[error(transparent)]
    Map(#[from] MapError),
    #[error("naming pattern: {0}")]
    Template(#[from] TemplateError),
    #[error("track {0} is not on this release")]
    UnknownTrack(u32),
    #[error("no ripped tracks found")]
    NoTracks,
    #[error("tagging track {track}: {source}")]
    Tag {
        track: u32,
        #[source]
        source: TagError,
    },
    #[error("could not write {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Move(#[from] MoveError),
}

/// A release candidate, for the CLI listing and (M5) the release picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub release_id: String,
    pub artist: String,
    pub title: String,
    pub date: Option<String>,
    pub country: Option<String>,
    pub barcode: Option<String>,
    pub formats: String,
    pub label: Option<String>,
    /// Tracks on the medium that matches the disc (else the whole release).
    pub track_count: u32,
    pub score: u32,
    pub reasons: Vec<&'static str>,
}

/// The release chosen for the disc.
#[derive(Debug, Clone, PartialEq)]
pub struct Identified {
    /// Full release (credits, genres).
    pub release: Release,
    pub medium_position: u32,
    pub disc_id: String,
    /// Best first.
    pub candidates: Vec<Candidate>,
    /// One candidate scored strictly highest (or the user chose it).
    pub clear: bool,
}

pub fn disc_facts(disc: &DiscInfo) -> Result<DiscFacts, PipelineError> {
    Ok(DiscFacts {
        disc_id: disc.disc_id.clone().ok_or(PipelineError::NoDiscId)?,
        mcn: disc.mcn.clone(),
        audio_tracks: u32::try_from(disc.audio_track_count()).unwrap_or(u32::MAX),
    })
}

pub fn credit_text(credits: &[sloppy_meta::mb::ArtistCredit]) -> String {
    credits
        .iter()
        .map(|c| format!("{}{}", c.name, c.joinphrase.as_deref().unwrap_or("")))
        .collect()
}

fn candidate(s: &score::Scored<'_>, facts: &DiscFacts) -> Candidate {
    let r = s.release;
    let track_count = score::matching_medium(r, facts)
        .map(|m| m.track_count)
        .unwrap_or_else(|| r.media.iter().map(|m| m.track_count).sum());
    let formats: Vec<String> = r
        .media
        .iter()
        .map(|m| m.format.clone().unwrap_or_else(|| "?".into()))
        .collect();
    Candidate {
        release_id: r.id.clone(),
        artist: credit_text(&r.artist_credit),
        title: r.title.clone(),
        date: r.date.clone(),
        country: r.country.clone(),
        barcode: r.barcode.clone(),
        formats: formats.join(" + "),
        label: r
            .label_info
            .iter()
            .find_map(|l| l.label.as_ref().map(|l| l.name.clone())),
        track_count,
        score: s.score,
        reasons: s.reasons.clone(),
    }
}

/// Look the disc up and pick a release. `forced`: a release ID the user
/// chose (CLI `--release`, M5 picker).
pub async fn identify<T: Transport>(
    mb: &MusicBrainz<T>,
    disc: &DiscInfo,
    prefs: &Preferences,
    forced: Option<&str>,
) -> Result<Identified, PipelineError> {
    let facts = disc_facts(disc)?;
    let toc = disc.musicbrainz_toc();
    let releases = mb.lookup_disc(&facts.disc_id, toc.as_deref()).await?;
    let choice = score::choose(&releases, &facts, prefs);
    let mut ranked: Vec<Candidate> = match &choice {
        Choice::None => Vec::new(),
        Choice::Clear(s) => vec![candidate(s, &facts)],
        Choice::Ambiguous(v) => v.iter().map(|s| candidate(s, &facts)).collect(),
    };
    // Also list the weaker candidates, best first.
    let mut rest: Vec<_> = releases
        .iter()
        .filter(|r| !ranked.iter().any(|c| c.release_id == r.id))
        .map(|r| score::score(r, &facts, prefs))
        .collect();
    rest.sort_by_key(|a| std::cmp::Reverse(a.score));
    ranked.extend(rest.iter().map(|s| candidate(s, &facts)));

    let (id, clear) = match forced {
        Some(id) => (id.to_string(), true),
        None => match &choice {
            Choice::None => {
                return Err(PipelineError::NotFound {
                    disc_id: facts.disc_id,
                });
            }
            Choice::Clear(s) => (s.release.id.clone(), true),
            Choice::Ambiguous(v) => (
                v.first()
                    .map(|s| s.release.id.clone())
                    .ok_or_else(|| PipelineError::NotFound {
                        disc_id: facts.disc_id.clone(),
                    })?,
                false,
            ),
        },
    };
    let release = mb
        .release(&id)
        .await?
        .ok_or_else(|| PipelineError::NoSuchRelease(id.clone()))?;
    // A release the user chose may hold the disc in another format
    // (e.g. a digital release with the same tracks): accept any medium with
    // the same number of tracks then.
    let medium_position = score::matching_medium(&release, &facts)
        .or_else(|| {
            forced.and_then(|_| {
                release
                    .media
                    .iter()
                    .find(|m| m.track_count == facts.audio_tracks)
            })
        })
        .map(|m| m.position)
        .ok_or_else(|| PipelineError::NoMatchingMedium {
            release: id.clone(),
        })?;
    Ok(Identified {
        release,
        medium_position,
        disc_id: facts.disc_id,
        candidates: ranked,
        clear,
    })
}

/// One track: where it is now, its tags and where it goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackPlan {
    pub number: u32,
    pub file: PathBuf,
    pub tags: Tags,
    /// Relative to the music folder, ending in `.flac`.
    pub dest: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumPlan {
    pub tracks: Vec<TrackPlan>,
    /// Relative to the music folder.
    pub album_dir: PathBuf,
    /// The folder above the disc folders of a multi-CD album (else
    /// `album_dir`), relative to the music folder.
    pub album_root: PathBuf,
    pub cue_names: CueNames,
    pub art_query: AlbumQuery,
}

impl AlbumPlan {
    /// Destinations that already exist in the library.
    pub fn conflicts(&self, library: &Path) -> Vec<PathBuf> {
        self.tracks
            .iter()
            .map(|t| library.join(&t.dest))
            .filter(|p| p.exists())
            .collect()
    }

    pub fn track(&self, number: u32) -> Option<&TrackPlan> {
        self.tracks.iter().find(|t| t.number == number)
    }
}

/// How many audio CDs the release has.
pub fn cd_count(release: &Release) -> usize {
    audio_media(release).len()
}

/// The disc IDs MusicBrainz knows for the release's other CDs (not
/// `medium`), with their disc number.
pub fn other_disc_ids(release: &Release, medium: u32) -> Vec<(u32, String)> {
    audio_media(release)
        .into_iter()
        .filter(|m| m.position != medium)
        .flat_map(|m| m.discs.iter().map(move |d| (m.position, d.id.clone())))
        .collect()
}

/// Media that hold audio CDs (a CD+DVD release is one disc for naming).
fn audio_media(release: &Release) -> Vec<&sloppy_meta::mb::Medium> {
    release
        .media
        .iter()
        .filter(|m| {
            m.format
                .as_deref()
                .is_none_or(|f| f.contains("CD") || f == "DualDisc")
        })
        .collect()
}

/// ISRCs cyanrip wrote into a freshly ripped file (none if unreadable).
fn disc_isrcs(file: &Path) -> Vec<String> {
    let mut out: Vec<String> = sloppy_tags::read_vorbis(file)
        .unwrap_or_default()
        .into_iter()
        .filter(|(k, v)| k.eq_ignore_ascii_case("ISRC") && !v.trim().is_empty())
        .map(|(_, v)| v.trim().to_string())
        .collect();
    out.dedup();
    out
}

/// Tags and file names for the ripped `files` (track number, path).
pub fn plan_album(
    album: &Identified,
    files: &[(u32, PathBuf)],
    tag_opts: &TagOptions,
    naming_opts: &NamingOptions,
) -> Result<AlbumPlan, PipelineError> {
    if files.is_empty() {
        return Err(PipelineError::NoTracks);
    }
    let all = picard::album_tags(
        &album.release,
        album.medium_position,
        &[album.disc_id.as_str()],
        tag_opts,
    )?;
    let template = Template::parse(&naming_opts.template)?;
    let audio = audio_media(&album.release);
    let cd_count = audio.len().max(1);

    let mut tracks = Vec::new();
    for (number, file) in files {
        let tt = all
            .iter()
            .find(|t| t.position == *number)
            .ok_or(PipelineError::UnknownTrack(*number))?;
        let dest = dest_path(&template, &tt.tags, cd_count, naming_opts);
        let mut tags = tt.tags.clone();
        if tags.first("ISRC").is_none() {
            // MusicBrainz has no ISRC for this recording: keep the one
            // cyanrip read from the disc, as Picard does (it never clears
            // existing tags).
            for isrc in disc_isrcs(file) {
                tags.push("ISRC", isrc);
            }
        }
        tracks.push(TrackPlan {
            number: *number,
            file: file.clone(),
            tags,
            dest,
        });
    }
    tracks.sort_by_key(|t| t.number);
    let first = &tracks[0];
    let album_dir = first
        .dest
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let album_root = album_root(&template, &first.tags, cd_count, naming_opts);

    let mut cue_names = CueNames {
        album: first.tags.first("ALBUM").map(String::from),
        album_artist: first.tags.first("ALBUMARTIST").map(String::from),
        ..CueNames::default()
    };
    for t in &tracks {
        if let (Some(old), Some(new)) = (t.file.file_name(), t.dest.file_name()) {
            cue_names.files.insert(
                old.to_string_lossy().into_owned(),
                new.to_string_lossy().into_owned(),
            );
        }
        cue_names.tracks.insert(
            t.number,
            (
                t.tags.first("TITLE").unwrap_or("").to_string(),
                t.tags.first("ARTIST").unwrap_or("").to_string(),
            ),
        );
    }

    let mut art_query = art_query(album);
    if let Some(a) = first.tags.first("ALBUMARTIST") {
        art_query.artist = a.to_string();
    }
    Ok(AlbumPlan {
        tracks,
        album_dir,
        album_root,
        cue_names,
        art_query,
    })
}

/// Where a track with these (Picard) tags goes, relative to the music
/// folder. Folder names count audio CDs only (`cd_count`), so a CD+DVD
/// release is not split into "Disc 1".
pub fn dest_path(
    template: &Template,
    tags: &Tags,
    cd_count: usize,
    opts: &NamingOptions,
) -> PathBuf {
    let mut for_name = tags.clone();
    for_name.0.retain(|(k, _)| k != "TOTALDISCS");
    for_name.push("TOTALDISCS", cd_count.to_string());
    naming::render(template, &for_name, opts)
}

/// The folder holding every disc of the album (`Album` above `Album/Disc
/// 01`): the part two discs' folders share. A one-CD album: its folder.
pub fn album_root(
    template: &Template,
    tags: &Tags,
    cd_count: usize,
    opts: &NamingOptions,
) -> PathBuf {
    let dir = |p: PathBuf| p.parent().map(Path::to_path_buf).unwrap_or_default();
    let here = dir(dest_path(template, tags, cd_count, opts));
    if cd_count < 2 {
        return here;
    }
    let disc = tags.first("DISCNUMBER").unwrap_or("1");
    let mut other = tags.clone();
    other.0.retain(|(k, _)| k != "DISCNUMBER");
    other.push("DISCNUMBER", if disc == "1" { "2" } else { "1" });
    let there = dir(dest_path(template, &other, cd_count, opts));
    here.components()
        .zip(there.components())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a)
        .collect()
}

/// Every FLAC under `library/album_root` (two folders deep) tagged with
/// `release_id`.
pub fn set_files(library: &Path, album_root: &Path, release_id: &str) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: u32, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                if depth > 0 {
                    walk(&p, depth - 1, out);
                }
            } else if p
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("flac"))
            {
                out.push(p);
            }
        }
    }
    // Never the whole music folder (an empty root would be).
    if album_root.as_os_str().is_empty() || album_root.is_absolute() {
        return Vec::new();
    }
    let mut files = Vec::new();
    walk(&library.join(album_root), 2, &mut files);
    files.retain(|f| {
        sloppy_tags::read_vorbis(f).is_ok_and(|tags| {
            tags.iter()
                .any(|(k, v)| k.eq_ignore_ascii_case("MUSICBRAINZ_ALBUMID") && v == release_id)
        })
    });
    files.sort();
    files
}

/// Album ReplayGain measured again over every disc of a multi-CD album in
/// the library (each disc was measured on its own when it was ripped).
/// Nothing is done while only one disc is there. Returns how many files
/// were updated.
pub fn regain_set(library: &Path, album_root: &Path, release_id: &str) -> Result<usize, TagError> {
    let files = set_files(library, album_root, release_id);
    let discs: std::collections::BTreeSet<String> = files
        .iter()
        .filter_map(|f| {
            sloppy_tags::read_vorbis(f)
                .ok()?
                .into_iter()
                .find_map(|(k, v)| {
                    k.eq_ignore_ascii_case("DISCNUMBER")
                        .then(|| v.trim().to_string())
                })
        })
        .collect();
    if discs.len() < 2 {
        return Ok(0);
    }
    sloppy_tags::replaygain::remeasure_album(&files)?;
    Ok(files.len())
}

/// What to look for when finding the cover of the chosen release.
pub fn art_query(album: &Identified) -> AlbumQuery {
    let r = &album.release;
    AlbumQuery {
        barcode: r.barcode.clone().filter(|b| !b.is_empty()),
        artist: credit_text(&r.artist_credit),
        album: r.title.clone(),
        track_count: audio_media(r).iter().map(|m| m.track_count).sum(),
        release_id: Some(r.id.clone()),
        release_group_id: r.release_group.as_ref().map(|g| g.id.clone()),
    }
}

/// The release's artist as written on the cover ("A feat. B").
pub fn release_artist(release: &Release) -> String {
    credit_text(&release.artist_credit)
}

/// Tags and file names for a CD MusicBrainz does not know (or the user's
/// "None of these"): the names the user typed, "Track 01" and so on.
pub fn plan_own_names(
    disc: &DiscInfo,
    files: &[(u32, PathBuf)],
    names: &sloppy_meta::fallback::FoundNames,
    naming_opts: &NamingOptions,
) -> Result<AlbumPlan, PipelineError> {
    let (artist, album) = (names.artist.as_str(), names.album.as_str());
    if files.is_empty() {
        return Err(PipelineError::NoTracks);
    }
    let template = Template::parse(&naming_opts.template)?;
    let total = disc.audio_track_count().max(files.len());
    let mut tracks = Vec::new();
    for (number, file) in files {
        let mut tags = Tags::default();
        let (title, track_artist) = names
            .tracks
            .get(number)
            .map(|(t, a)| (t.clone(), a.clone()))
            .unwrap_or_else(|| (format!("Track {number:02}"), None));
        tags.push("TITLE", title);
        tags.push("ARTIST", track_artist.unwrap_or_else(|| artist.to_string()));
        tags.push("ALBUM", album);
        tags.push("ALBUMARTIST", artist);
        tags.push("TRACKNUMBER", number.to_string());
        tags.push("TRACKTOTAL", total.to_string());
        tags.push("TOTALTRACKS", total.to_string());
        tags.push("DISCNUMBER", "1");
        tags.push("DISCTOTAL", "1");
        tags.push("TOTALDISCS", "1");
        tags.push("MEDIA", "CD");
        if let Some(y) = names.year {
            tags.push("DATE", y.to_string());
        }
        if let Some(g) = &names.genre {
            tags.push("GENRE", g.clone());
        }
        if let Some(id) = &disc.disc_id {
            tags.push("MUSICBRAINZ_DISCID", id.clone());
        }
        for isrc in disc_isrcs(file) {
            tags.push("ISRC", isrc);
        }
        let dest = naming::render(&template, &tags, naming_opts);
        tracks.push(TrackPlan {
            number: *number,
            file: file.clone(),
            tags,
            dest,
        });
    }
    tracks.sort_by_key(|t| t.number);
    let album_dir = tracks[0]
        .dest
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let mut cue_names = CueNames {
        album: Some(album.to_string()),
        album_artist: Some(artist.to_string()),
        ..CueNames::default()
    };
    for t in &tracks {
        if let (Some(old), Some(new)) = (t.file.file_name(), t.dest.file_name()) {
            cue_names.files.insert(
                old.to_string_lossy().into_owned(),
                new.to_string_lossy().into_owned(),
            );
        }
        cue_names.tracks.insert(
            t.number,
            (
                t.tags.first("TITLE").unwrap_or_default().to_string(),
                t.tags.first("ARTIST").unwrap_or_default().to_string(),
            ),
        );
    }
    let art_query = AlbumQuery {
        barcode: disc
            .mcn
            .clone()
            .filter(|b| !b.trim_start_matches('0').is_empty()),
        artist: artist.to_string(),
        album: album.to_string(),
        track_count: u32::try_from(total).unwrap_or(u32::MAX),
        release_id: None,
        release_group_id: None,
    };
    let album_root = album_dir.clone();
    Ok(AlbumPlan {
        tracks,
        album_dir,
        album_root,
        cue_names,
        art_query,
    })
}

/// Cover and lyrics found for an album.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Extras {
    pub cover: Option<Cover>,
    pub lyrics: BTreeMap<u32, Lyrics>,
    /// Something could not be reached; "Find missing lyrics/cover" later.
    pub offline: bool,
    /// The lyrics could not be looked up: no internet.
    pub lyrics_offline: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtrasOptions {
    pub cover: bool,
    pub art: ArtOptions,
    pub lyrics: bool,
}

/// Fetch cover and lyrics. Never fails: what could not be found is missing.
pub async fn fetch_extras<T: Transport>(
    client: &Client<T>,
    plan: &AlbumPlan,
    opts: &ExtrasOptions,
) -> Extras {
    let mut extras = Extras::default();
    if opts.cover {
        match sloppy_art::find_cover(client, &plan.art_query, &opts.art).await {
            Ok(c) => extras.cover = c,
            Err(ArtError::Offline(e)) => {
                tracing::info!(error = %e, "no cover: offline");
                extras.offline = true;
            }
        }
    }
    if opts.lyrics {
        for t in &plan.tracks {
            let duration_ms = match sloppy_tags::duration_ms(&t.file) {
                Ok(d) => d,
                Err(e) => {
                    tracing::warn!(error = %e, track = t.number, "no length; skipping lyrics");
                    continue;
                }
            };
            let q = LyricsQuery {
                title: t.tags.first("TITLE").unwrap_or_default().to_string(),
                artist: t.tags.first("ARTIST").unwrap_or_default().to_string(),
                album: t.tags.first("ALBUM").unwrap_or_default().to_string(),
                duration_secs: u32::try_from((duration_ms + 500) / 1000).unwrap_or(0),
            };
            match sloppy_lyrics::find_lyrics(client, &q).await {
                Ok(l) => {
                    extras.lyrics.insert(t.number, l);
                }
                Err(e @ NetError::Offline { .. }) => {
                    tracing::info!(error = %e, "lyrics: offline");
                    extras.offline = true;
                    extras.lyrics_offline = true;
                    break;
                }
                Err(e) => tracing::info!(error = %e, track = t.number, "lyrics lookup failed"),
            }
        }
    }
    extras
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinishOptions {
    /// `ENCODEDBY` value (`core_api::ENCODED_BY`).
    pub encoded_by: String,
    pub embed_cover: bool,
    pub save_cover_file: bool,
    pub embed_lyrics: bool,
    pub save_lrc: bool,
    /// Off: synced lyrics are written as plain text.
    pub prefer_synced: bool,
}

/// What the cyanrip run left besides the tracks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RipFiles {
    pub log: Option<PathBuf>,
    pub cue: Option<PathBuf>,
    /// cyanrip's `disc/` folder, removed (with its empty parents up to the
    /// music folder) once everything has moved out.
    pub staging_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finished {
    pub moved: Moved,
    pub album_dir: PathBuf,
    pub cover: bool,
    pub lyrics_synced: usize,
    pub lyrics_plain: usize,
    pub instrumental: usize,
    /// No internet for the lyrics: they are downloaded later.
    pub lyrics_offline: bool,
}

/// Remove `[mm:ss.xx]` stamps (for "prefer synced" off).
pub(crate) fn plain_from_synced(text: &str) -> String {
    text.lines()
        .map(|l| {
            let mut rest = l.trim_start();
            while rest.starts_with('[') {
                match rest.find(']') {
                    Some(i) => rest = rest[i + 1..].trim_start(),
                    None => break,
                }
            }
            rest
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

/// Write a sidecar into the app's own staging folder. A file left there by an
/// earlier, failed `finish` of the same album is replaced (temp, then rename),
/// so a retry can go through.
fn write_staged(path: &Path, bytes: &[u8]) -> Result<(), PipelineError> {
    use std::io::Write;
    let err = |source| PipelineError::Write {
        path: path.to_path_buf(),
        source,
    };
    let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(".part");
    let tmp = path.with_file_name(tmp_name);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&tmp)
        .map_err(err)?;
    f.write_all(bytes).map_err(err)?;
    f.sync_all().map_err(err)?;
    drop(f);
    std::fs::rename(&tmp, path).map_err(err)
}

/// Tag the staged files and move the album into `library`. Blocking (file
/// work); the app runs it on a blocking thread.
pub fn finish(
    library: &Path,
    plan: &AlbumPlan,
    extras: &Extras,
    rip: &RipFiles,
    opts: &FinishOptions,
) -> Result<Finished, PipelineError> {
    let mut lyrics_synced = 0;
    let mut lyrics_plain = 0;
    let mut instrumental = 0;
    let mut extra_files = Vec::new();
    let cover = extras.cover.as_ref();

    for t in &plan.tracks {
        let mut tags = t.tags.0.clone();
        match extras.lyrics.get(&t.number) {
            Some(Lyrics::Synced(text)) => {
                lyrics_synced += 1;
                let tag_text = if opts.prefer_synced {
                    text.clone()
                } else {
                    plain_from_synced(text)
                };
                if opts.embed_lyrics {
                    tags.push(("LYRICS".into(), tag_text.clone()));
                }
                if opts.save_lrc {
                    // Without "prefer synced" the sidecar holds the plain
                    // text, as a `.txt`, so the lyrics are not lost.
                    let (ext, body) = if opts.prefer_synced {
                        ("lrc", text.as_str())
                    } else {
                        ("txt", tag_text.as_str())
                    };
                    let staged = t.file.with_extension(ext);
                    write_staged(&staged, body.as_bytes())?;
                    extra_files.push(PlannedFile {
                        from: staged,
                        to: t.dest.with_extension(ext),
                    });
                }
            }
            Some(Lyrics::Plain(text)) => {
                lyrics_plain += 1;
                if opts.embed_lyrics {
                    tags.push(("LYRICS".into(), text.clone()));
                }
                // Unsynced lyrics beside the song are a `.txt`.
                if opts.save_lrc {
                    let staged = t.file.with_extension("txt");
                    write_staged(&staged, text.as_bytes())?;
                    extra_files.push(PlannedFile {
                        from: staged,
                        to: t.dest.with_extension("txt"),
                    });
                }
            }
            Some(Lyrics::Instrumental) => instrumental += 1,
            Some(Lyrics::NotFound) | None => {}
        }
        let embed = cover
            .filter(|_| opts.embed_cover)
            .map(|c| c.bytes.as_slice());
        sloppy_tags::retag_flac_with_cover(&t.file, &tags, &opts.encoded_by, embed).map_err(
            |source| PipelineError::Tag {
                track: t.number,
                source,
            },
        )?;
    }

    if let (Some(c), true) = (cover, opts.save_cover_file)
        && let Some(first) = plan.tracks.first()
    {
        let name = format!("cover.{}", c.extension());
        let staged = first.file.with_file_name(&name);
        write_staged(&staged, &c.bytes)?;
        extra_files.push(PlannedFile {
            from: staged,
            to: plan.album_dir.join(name),
        });
    }

    let mv = AlbumMove {
        tracks: plan
            .tracks
            .iter()
            .map(|t| PlannedFile {
                from: t.file.clone(),
                to: t.dest.clone(),
            })
            .collect(),
        extras: extra_files.clone(),
        log: rip.log.clone(),
        cue: rip.cue.clone().map(|c| (c, plan.cue_names.clone())),
        staging_dir: rip.staging_dir.clone(),
    };
    let moved = match move_album(library, &mv) {
        Ok(m) => m,
        Err(e) => {
            // Leave staging as it was before this call (tags stay written).
            for f in &extra_files {
                let _ = std::fs::remove_file(&f.from);
            }
            return Err(e.into());
        }
    };
    // Tidy empty staging parents (`.sloppy-staging/<n>/`), never above the library.
    if let Some(dir) = &rip.staging_dir {
        let mut d = dir.parent();
        while let Some(p) = d {
            if !p.starts_with(library) || p == library || std::fs::remove_dir(p).is_err() {
                break;
            }
            d = p.parent();
        }
    }
    Ok(Finished {
        moved,
        album_dir: library.join(&plan.album_dir),
        cover: cover.is_some(),
        lyrics_synced,
        lyrics_plain,
        instrumental,
        lyrics_offline: extras.lyrics_offline,
    })
}

/// Ripped tracks in a cyanrip folder: `1.flac`/`01.flac` → track number.
pub fn staged_tracks(dir: &Path) -> std::io::Result<Vec<(u32, PathBuf)>> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir)? {
        let p = e?.path();
        if p.extension().and_then(|x| x.to_str()) != Some("flac") {
            continue;
        }
        let n = p
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.parse::<u32>().ok());
        if let Some(n) = n {
            out.push((n, p));
        }
    }
    out.sort();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lrc_to_plain() {
        assert_eq!(
            plain_from_synced(
                "[00:02.05] First test line\n[00:04.98][01:00.00] Second test line\n[03:25.72] "
            ),
            "First test line\nSecond test line"
        );
    }
}
