//! Fixing albums already in the library, from the album view: lyrics for
//! one song, a song's or album's names, or another MusicBrainz release.
//!
//! Only files the user picked are changed, and only by the user's action.
//! Tags are written with `sloppy_tags` (copy, check, rename); `.lrc` files
//! via a temporary file and a rename. File names stay as they are.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sloppy_art::{AlbumQuery, ArtError, Choice as CoverCandidate, Source};
use sloppy_core_api::{Command, CoverChoice, CoverPick, Event, LyricsChoice, ReleaseChoice};
use sloppy_library::{AlbumRow, SongRow};
use sloppy_lyrics::{Candidate as LyricsCandidate, Lyrics, LyricsQuery};
use sloppy_meta::MusicBrainz;
use sloppy_meta::mb::Release;
use sloppy_meta::naming::{NamingOptions, Template};
use sloppy_meta::picard::Tags;
use sloppy_net::{Client, NetError, Transport};
use sloppy_rip::{DiscInfo, TrackInfo};
use sloppy_settings::Settings;
use tokio::sync::mpsc;

use crate::pipeline::{self, PipelineError};
use crate::{EventSink, options};

/// A command from the album view with the songs it is about.
pub(crate) struct EditJob {
    pub command: Command,
    /// `DownloadLyrics` for an album ripped offline, tried again by the
    /// core: quiet unless lyrics were found; the outcome goes back as
    /// `Internal::LyricsLaterDone`.
    pub later: bool,
    pub songs: Vec<SongRow>,
    /// The album, for album commands.
    pub album: Option<AlbumRow>,
}

/// What was last listed, for the "use this one" commands.
#[derive(Default)]
struct Listed {
    lyrics: HashMap<i64, Vec<LyricsCandidate>>,
    covers: HashMap<i64, Vec<CoverCandidate>>,
}

/// The spinner's words while `command` runs.
fn working_text(command: &Command) -> Option<&'static str> {
    Some(match command {
        Command::FindLyrics(_) | Command::SearchLyrics { .. } => "Looking up lyrics on LRCLIB...",
        Command::DownloadLyrics(_) => "Downloading lyrics from LRCLIB...",
        Command::UseLyrics { .. } => "Saving the lyrics...",
        Command::EditSong { .. } => "Saving the song...",
        Command::EditAlbum { .. } => "Saving the album...",
        Command::AlbumReleases(_) => "Looking up the album's releases on MusicBrainz...",
        Command::UseAlbumRelease { .. } => "Retagging the album from the release...",
        Command::JoinCdSet { .. } => "Moving the disc into its album...",
        Command::FindCovers(_) | Command::SearchCovers { .. } => "Looking for covers...",
        Command::UseCover { .. } => "Saving the cover...",
        _ => return None,
    })
}

/// `choices_dir`: where the cover picker's small pictures are kept (emptied
/// for each album).
pub(crate) fn spawn<T: Transport>(
    runtime: &tokio::runtime::Handle,
    client: Client<T>,
    mut settings: Settings,
    choices_dir: PathBuf,
    sink: Arc<dyn EventSink>,
    itx: mpsc::UnboundedSender<crate::music::Internal>,
) -> mpsc::UnboundedSender<EditJob> {
    let (tx, mut rx) = mpsc::unbounded_channel::<EditJob>();
    runtime.spawn(async move {
        let mut listed = Listed::default();
        while let Some(job) = rx.recv().await {
            if let Command::SetSetting(change) = &job.command {
                let _ = options::apply(&mut settings, change);
                continue;
            }
            if job.later {
                if let Command::DownloadLyrics(_) = &job.command {
                    let paths: Vec<PathBuf> = job.songs.iter().map(|s| s.path.clone()).collect();
                    let got = download_lyrics(&client, &settings, &job.songs).await;
                    if got.saved > 0
                        && let Some(first) = job.songs.first()
                    {
                        sink.send(Event::Notice(format!(
                            "Lyrics downloaded for “{}”: {} of {}.",
                            first.album,
                            got.saved,
                            count(job.songs.len(), "song")
                        )));
                    }
                    let _ = itx.send(crate::music::Internal::LyricsLaterDone {
                        paths,
                        offline: got.offline,
                    });
                }
                continue;
            }
            let working = working_text(&job.command);
            if let Some(w) = working {
                sink.send(Event::Working(Some(w.into())));
            }
            let notice = run(&client, &settings, &choices_dir, &sink, &mut listed, job).await;
            if working.is_some() {
                sink.send(Event::Working(None));
            }
            if !notice.is_empty() {
                sink.send(Event::Notice(notice));
            }
        }
    });
    tx
}

fn tag(path: &Path, tags: &[(&str, String)]) -> Result<(), String> {
    let tags: Vec<(String, String)> = tags
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect();
    sloppy_tags::set_tags(path, &tags).map_err(|e| {
        tracing::error!(error = %e, "writing tags");
        format!("{} could not be changed.", path.display())
    })
}

async fn blocking<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> Option<R> {
    tokio::task::spawn_blocking(f).await.ok()
}

async fn run<T: Transport>(
    client: &Client<T>,
    settings: &Settings,
    choices_dir: &Path,
    sink: &Arc<dyn EventSink>,
    listed: &mut Listed,
    job: EditJob,
) -> String {
    let EditJob {
        command,
        songs,
        album,
        later: _,
    } = job;
    let Some(first) = songs.first().cloned() else {
        return "That song or album is no longer in your music.".into();
    };
    match command {
        Command::FindLyrics(song_id) => {
            let found = match lyrics_candidates(client, &first).await {
                Ok(f) => f,
                Err(e) => return e,
            };
            if found.is_empty() {
                return format!("LRCLIB has no lyrics for “{}”.", first.title);
            }
            let path = first.path.clone();
            let current = blocking(move || current_lyrics(&path)).await.flatten();
            let choices = found
                .iter()
                .map(|c| lyrics_choice(c, current.as_deref()))
                .collect();
            listed.lyrics.insert(song_id, found);
            sink.send(Event::LyricsChoices {
                song_id,
                title: first.title.clone(),
                choices,
            });
            String::new()
        }
        Command::SearchLyrics { song_id, query } => {
            let found = match sloppy_lyrics::search(client, &query, &lyrics_query(&first)).await {
                Ok(f) => f,
                Err(NetError::Offline { .. }) => return "No internet: try again later.".into(),
                Err(e) => {
                    tracing::info!(error = %e, "lyrics search");
                    return "The lyrics could not be looked up.".into();
                }
            };
            let path = first.path.clone();
            let current = blocking(move || current_lyrics(&path)).await.flatten();
            let choices = found
                .iter()
                .map(|c| lyrics_choice(c, current.as_deref()))
                .collect();
            // Kept with those listed before: both lists' picks still work.
            let listed_now = listed.lyrics.entry(song_id).or_default();
            for c in found {
                if !listed_now.iter().any(|o| o.id == c.id) {
                    listed_now.push(c);
                }
            }
            // Sent when empty too: the picker says nothing was found.
            sink.send(Event::LyricsChoices {
                song_id,
                title: first.title.clone(),
                choices,
            });
            String::new()
        }
        Command::DownloadLyrics(_) => {
            let lyr = &settings.lyrics;
            if !lyr.save_lrc && !lyr.embed {
                return "Nothing was saved: lyrics are set to “Not saved”. Turn on a lyrics option in Settings first.".into();
            }
            let got = download_lyrics(client, settings, &songs).await;
            download_notice(&songs, &got)
        }
        Command::UseLyrics { song_id, lyrics_id } => {
            let Some(found) = listed
                .lyrics
                .get(&song_id)
                .and_then(|l| l.iter().find(|c| c.id == lyrics_id))
                .cloned()
            else {
                return "Those lyrics are no longer listed: click Lyrics again.".into();
            };
            save_lyrics(settings, first, found.lyrics).await
        }
        Command::EditSong {
            title,
            artist,
            genre,
            ..
        } => {
            let (title, artist) = (title.trim().to_string(), artist.trim().to_string());
            if title.is_empty() {
                return "A song needs a title.".into();
            }
            let path = first.path.clone();
            let mut tags = vec![("TITLE", title.clone())];
            if !artist.is_empty() {
                tags.push(("ARTIST", artist));
            }
            // Empty genre: removed (Picard writes one GENRE per genre;
            // "Rock; Pop" is kept as typed).
            tags.push(("GENRE", genre.trim().to_string()));
            match blocking(move || tag(&path, &tags)).await {
                Some(Ok(())) => format!("“{title}” was updated."),
                Some(Err(e)) => e,
                None => "The song could not be changed.".into(),
            }
        }
        Command::EditAlbum {
            title,
            artist,
            year,
            genre,
            ..
        } => {
            let mut tags = Vec::new();
            for (k, v) in [
                ("ALBUM", title.trim()),
                ("ALBUMARTIST", artist.trim()),
                ("GENRE", genre.trim()),
            ] {
                if !v.is_empty() {
                    tags.push((k, v.to_string()));
                }
            }
            if let Some(y) = year {
                tags.push(("DATE", y.to_string()));
            }
            if tags.is_empty() {
                return "Nothing to change.".into();
            }
            let n = songs.len();
            let r = blocking(move || songs.iter().try_for_each(|s| tag(&s.path, &tags))).await;
            match r {
                Some(Ok(())) => format!("The album's {n} songs were updated."),
                Some(Err(e)) => e,
                None => "The album could not be changed.".into(),
            }
        }
        Command::AlbumReleases(album_id) => match releases(client, settings, &songs, None).await {
            Ok(found) => {
                let choices = found
                    .candidates()
                    .iter()
                    .map(|c| ReleaseChoice {
                        release_id: c.release_id.clone(),
                        title: c.title.clone(),
                        artist: c.artist.clone(),
                        year: c
                            .date
                            .as_deref()
                            .and_then(|d| d.get(..4))
                            .and_then(|y| y.parse().ok()),
                        country: c.country.clone(),
                        label: c.label.clone(),
                        formats: c.formats.clone(),
                        track_count: c.track_count,
                    })
                    .collect();
                let chosen = song_tag(&first.path, "MUSICBRAINZ_ALBUMID");
                sink.send(Event::AlbumReleases {
                    album_id,
                    choices,
                    chosen,
                });
                String::new()
            }
            Err(e) => e,
        },
        Command::UseAlbumRelease { release_id, .. } => {
            let planned = match plan_release(client, settings, songs, &release_id).await {
                Ok(p) => p,
                Err(e) => return e,
            };
            let title = planned.title.clone();
            match blocking(move || write_release_tags(&planned)).await {
                Some(Ok(1)) => format!("1 song now uses the release “{title}”."),
                Some(Ok(n)) => format!("{n} songs now use the release “{title}”."),
                Some(Err(e)) => e,
                None => "The album could not be changed.".into(),
            }
        }
        Command::JoinCdSet { release_id, .. } => {
            let Some(music) = settings.general.music_folder() else {
                return "Choose your music folder in Settings first.".into();
            };
            let planned = match plan_release(client, settings, songs, &release_id).await {
                Ok(p) => p,
                Err(e) => return e,
            };
            if !planned.by_disc_id {
                return format!(
                    "“{}” is not a disc of “{}”: nothing was changed.",
                    first.album, planned.title
                );
            }
            let naming = options::naming(settings);
            let from = first.album.clone();
            match blocking(move || join_set(&music, &planned, &naming)).await {
                Some(Ok(j)) => format!(
                    "“{from}” is now disc {} of “{}”{}.",
                    j.disc,
                    j.title,
                    if j.regained {
                        ", and the album’s volume was measured over every disc"
                    } else {
                        ""
                    }
                ),
                Some(Err(e)) => e,
                None => "The album could not be moved.".into(),
            }
        }
        Command::FindCovers(album_id) => {
            let q = album_query(&songs).await;
            let found = match sloppy_art::choices(client, &q, &options::extras(settings).art).await
            {
                Ok(f) => f,
                Err(ArtError::Offline(_)) => return "No internet: try again later.".into(),
            };
            let (choices, kept) = list_covers(client, found, choices_dir, album_id).await;
            if choices.is_empty() {
                return format!(
                    "No covers were found for “{}”. Use a picture of your own instead.",
                    first.album
                );
            }
            listed.covers.insert(album_id, kept);
            sink.send(Event::CoverChoices {
                album_id,
                title: first.album.clone(),
                choices,
            });
            String::new()
        }
        Command::SearchCovers { album_id, query } => {
            let found =
                match sloppy_art::search_choices(client, &query, &options::extras(settings).art)
                    .await
                {
                    Ok(f) => f,
                    Err(ArtError::Offline(_)) => return "No internet: try again later.".into(),
                };
            let (choices, kept) = list_covers(client, found, choices_dir, album_id).await;
            listed.covers.insert(album_id, kept);
            sink.send(Event::CoverChoices {
                album_id,
                title: first.album.clone(),
                choices,
            });
            String::new()
        }
        Command::UseCover { album_id, cover } => {
            let max = settings.cover_art.size;
            let (bytes, mime) =
                match picked_cover(client, listed.covers.get(&album_id), cover, max).await {
                    Ok(c) => (c.bytes, c.mime),
                    Err(e) => return e,
                };
            let current = album.and_then(|a| a.cover_file);
            let save_file = settings.cover_art.save_file;
            let embed = settings.cover_art.embed;
            let title = first.album.clone();
            match blocking(move || save_cover(&songs, current, &bytes, mime, save_file, embed))
                .await
            {
                Some(Ok(())) => format!("The cover of “{title}” was changed."),
                Some(Err(e)) => e,
                None => "The cover could not be saved.".into(),
            }
        }
        _ => String::new(),
    }
}

fn source_name(s: Source) -> &'static str {
    match s {
        Source::Apple => "Apple Music",
        Source::CoverArtArchive => "Cover Art Archive",
        Source::OwnPicture => "your own pictures",
    }
}

/// Download the small pictures of `found` into `dir` (emptied first: they
/// are only for this picker), all at once. Covers whose picture fails are
/// left out; the second list is what the ids of the first point into.
pub(crate) async fn list_covers<T: Transport>(
    client: &Client<T>,
    found: Vec<CoverCandidate>,
    dir: &Path,
    prefix: impl std::fmt::Display,
) -> (Vec<CoverChoice>, Vec<CoverCandidate>) {
    let d = dir.to_path_buf();
    blocking(move || {
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d)
    })
    .await;
    // Different hosts download side by side; the client still spaces
    // requests to the same service.
    let mut downloads = tokio::task::JoinSet::new();
    for (i, c) in found.iter().enumerate() {
        let client = client.clone();
        let (url, source) = (c.thumb_url.clone(), c.source);
        downloads.spawn(async move { (i, sloppy_art::download(&client, &url, source).await) });
    }
    let mut thumbs: Vec<Option<sloppy_art::Cover>> = vec![None; found.len()];
    while let Some(done) = downloads.join_next().await {
        match done {
            Ok((i, Ok(t))) => {
                if let Some(slot) = thumbs.get_mut(i) {
                    *slot = t;
                }
            }
            Ok((_, Err(e))) => tracing::info!(error = %e, "cover thumbnail"),
            Err(e) => tracing::warn!(error = %e, "cover thumbnail task"),
        }
    }
    let mut choices = Vec::new();
    let mut kept = Vec::new();
    for (c, thumb) in found.into_iter().zip(thumbs) {
        let Some(thumb) = thumb else { continue };
        let id = u32::try_from(kept.len()).unwrap_or(u32::MAX);
        let path = dir.join(format!("{prefix}-{id}.{}", thumb.extension()));
        let p = path.clone();
        if !matches!(
            blocking(move || std::fs::write(&p, &thumb.bytes)).await,
            Some(Ok(()))
        ) {
            continue;
        }
        choices.push(CoverChoice {
            id,
            source: source_name(c.source).into(),
            label: c.label.clone(),
            thumb: path,
            best: c.best,
        });
        kept.push(c);
    }
    (choices, kept)
}

/// The picture the user picked, downloaded or read, as a cover no larger
/// than `max` pixels. `Err`: plain words for the user.
pub(crate) async fn picked_cover<T: Transport>(
    client: &Client<T>,
    listed: Option<&Vec<CoverCandidate>>,
    pick: CoverPick,
    max: u32,
) -> Result<sloppy_art::Cover, String> {
    let (bytes, source, url) = match pick {
        CoverPick::Listed(id) => {
            let Some(c) = listed
                .and_then(|l| l.get(usize::try_from(id).unwrap_or(usize::MAX)))
                .cloned()
            else {
                return Err("That cover is no longer listed: open the covers again.".into());
            };
            match sloppy_art::download(client, &c.full_url, c.source).await {
                Ok(Some(img)) => (img.bytes, c.source, c.full_url),
                Ok(None) => {
                    return Err(format!(
                        "That cover could not be downloaded from {}.",
                        source_name(c.source)
                    ));
                }
                Err(NetError::Offline { .. }) => {
                    return Err("No internet: try again later.".into());
                }
                Err(e) => {
                    tracing::warn!(error = %e, "cover download");
                    return Err("That cover could not be downloaded.".into());
                }
            }
        }
        CoverPick::File(path) => {
            let url = path.to_string_lossy().into_owned();
            match blocking(move || std::fs::read(&path)).await {
                Some(Ok(b)) => (b, Source::OwnPicture, url),
                _ => return Err("That picture could not be opened.".into()),
            }
        }
    };
    blocking(move || {
        let (bytes, _) = sloppy_art::prepare_cover(bytes, max)?;
        sloppy_art::check_image(bytes, source, url)
    })
    .await
    .flatten()
    .ok_or_else(|| "That file is not a picture the app can use (JPEG, PNG or WebP).".into())
}

/// What the cover services need, from the first song's tags.
async fn album_query(songs: &[SongRow]) -> AlbumQuery {
    let Some(first) = songs.first() else {
        return AlbumQuery::default();
    };
    let path = first.path.clone();
    let fallback_album = first.album.clone();
    let fallback_artist = first.artist.clone();
    let count = u32::try_from(songs.len()).unwrap_or(u32::MAX);
    blocking(move || {
        let tags = sloppy_tags::read_vorbis(&path).unwrap_or_default();
        let get = |k: &str| {
            tags.iter()
                .find(|(t, v)| t.eq_ignore_ascii_case(k) && !v.trim().is_empty())
                .map(|(_, v)| v.trim().to_string())
        };
        AlbumQuery {
            barcode: get("BARCODE"),
            artist: get("ALBUMARTIST")
                .or_else(|| get("ARTIST"))
                .unwrap_or(fallback_artist),
            album: get("ALBUM").unwrap_or(fallback_album),
            track_count: count,
            release_id: get("MUSICBRAINZ_ALBUMID"),
            release_group_id: get("MUSICBRAINZ_RELEASEGROUPID"),
        }
    })
    .await
    .unwrap_or_default()
}

/// Write the new cover where the album keeps it. The file: in place of the
/// cover file the library shows (named after the new picture's type; an old
/// file of another type is removed so it cannot win), or `cover.<ext>` when
/// the settings save one. Embedded: in every song when the settings embed
/// covers or the songs already had one. With neither, a file is written so
/// the change shows.
fn save_cover(
    songs: &[SongRow],
    current: Option<PathBuf>,
    bytes: &[u8],
    mime: &str,
    save_file: bool,
    embed: bool,
) -> Result<(), String> {
    let Some(first) = songs.first() else {
        return Err("The album has no songs.".into());
    };
    let ext = if mime == "image/png" { "png" } else { "jpg" };
    let had_embedded = sloppy_tags::front_cover(&first.path)
        .ok()
        .flatten()
        .is_some();
    let embed = embed || had_embedded;
    let write_file = save_file || current.is_some() || !embed;
    if write_file {
        let (dir, stem) = match &current {
            Some(c) => (
                c.parent().map(Path::to_path_buf).unwrap_or_default(),
                c.file_stem()
                    .map_or_else(|| "cover".into(), |s| s.to_string_lossy().into_owned()),
            ),
            None => (
                first
                    .path
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_default(),
                "cover".to_string(),
            ),
        };
        let target = dir.join(format!("{stem}.{ext}"));
        let tmp = dir.join(format!(".{stem}.{ext}.sloppy-tmp"));
        std::fs::write(&tmp, bytes)
            .and_then(|()| std::fs::rename(&tmp, &target))
            .map_err(|e| {
                let _ = std::fs::remove_file(&tmp);
                tracing::error!(error = %e, "writing cover");
                format!("{} could not be written.", target.display())
            })?;
        if let Some(old) = current.filter(|c| *c != target)
            && let Err(e) = std::fs::remove_file(&old)
        {
            tracing::warn!(error = %e, "old cover file not removed");
        }
    }
    if embed {
        for s in songs {
            sloppy_tags::set_front_cover(&s.path, bytes).map_err(|e| {
                tracing::error!(error = %e, "embedding cover");
                format!("{} could not be changed.", s.path.display())
            })?;
        }
    }
    Ok(())
}

/// New tags for an album's songs from a release, worked out but not
/// written yet.
struct PlannedRelease {
    title: String,
    release: Release,
    /// The album's CD found the release by its disc ID (the songs are that
    /// disc of it), not a name search or a layout guess.
    by_disc_id: bool,
    medium: u32,
    /// Each song and its new tags.
    songs: Vec<(SongRow, Vec<(String, String)>)>,
}

/// Match the album's songs to a release's tracks ("Change release", and
/// moving a disc into its set).
async fn plan_release<T: Transport>(
    client: &Client<T>,
    settings: &Settings,
    songs: Vec<SongRow>,
    release_id: &str,
) -> Result<PlannedRelease, String> {
    let album = match releases(client, settings, &songs, Some(release_id)).await {
        Ok(Found::Release(a)) => *a,
        Ok(Found::List(_)) => return Err("That release could not be used.".into()),
        Err(e) => return Err(e),
    };
    // Tags for every medium: the songs may be spread over the
    // release's discs differently from before (2 LPs → 1 CD).
    let mut targets: Vec<Target> = Vec::new();
    // `album.disc_id` is only set when the disc ID itself found the
    // release and the medium matched it (`pipeline::identify`); a
    // release found by name search has none, so a layout fallback
    // never carries the CD's disc ID onto another medium.
    for m in &album.release.media {
        let disc_ids: Vec<&str> = [album.disc_id.as_str()]
            .into_iter()
            .filter(|d| !d.is_empty() && m.position == album.medium_position)
            .collect();
        match sloppy_meta::picard::album_tags(
            &album.release,
            m.position,
            &disc_ids,
            &options::tags(settings),
        ) {
            Ok(t) => targets.extend(t.into_iter().map(|t| {
                Target {
                    medium: m.position,
                    disc_ids: m.discs.iter().map(|d| d.id.clone()).collect(),
                    recording: t
                        .tags
                        .get("MUSICBRAINZ_TRACKID")
                        .first()
                        .map(|s| s.to_string()),
                    title: t
                        .tags
                        .get("TITLE")
                        .first()
                        .map(|s| s.to_string())
                        .unwrap_or_default(),
                    tags: t.tags.0,
                }
            })),
            Err(e) => {
                tracing::error!(error = %e, "release tags");
                return Err("That release could not be used.".into());
            }
        }
    }
    let by_disc_id = !album.disc_id.is_empty()
        && album.release.media.iter().any(|m| {
            m.position == album.medium_position && m.discs.iter().any(|d| d.id == album.disc_id)
        });
    let title = album.release.title.clone();
    let total = targets.len();
    let medium = album.medium_position;
    let t = title.clone();
    let paired = blocking(move || {
        let mut songs = songs;
        songs.sort_by_key(|s| (s.disc_no, s.track_no));
        let facts: Vec<SongFacts> = songs.iter().map(SongFacts::read).collect();
        let Some(pairs) = match_to_release(&facts, &targets, medium) else {
            return Err(format!(
                "The songs could not be matched to “{t}” ({} songs here, {total} on that release): nothing was changed.",
                songs.len()
            ));
        };
        let mut out = Vec::new();
        for (s, t) in songs.into_iter().zip(pairs) {
            let target = &targets[t];
            let mut new = target.tags.clone();
            let has_disc_id = new
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("MUSICBRAINZ_DISCID"));
            // Lyrics are not part of the release; keep them. So is
            // the song's disc ID when MusicBrainz lists it for the
            // disc the song is now on (disc 2 of a 2-CD album, when
            // disc 1's ID found the release).
            if let Ok(old) = sloppy_tags::read_vorbis(&s.path) {
                new.extend(old.into_iter().filter(|(k, v)| {
                    k.eq_ignore_ascii_case("LYRICS")
                        || (!has_disc_id
                            && k.eq_ignore_ascii_case("MUSICBRAINZ_DISCID")
                            && target.disc_ids.iter().any(|d| d == v))
                }));
            }
            out.push((s, new));
        }
        Ok(out)
    })
    .await
    .unwrap_or_else(|| Err("The album could not be changed.".into()))?;
    Ok(PlannedRelease {
        title,
        release: album.release,
        by_disc_id,
        medium,
        songs: paired,
    })
}

/// Write the planned tags (copy, check, rename per file).
fn write_release_tags(planned: &PlannedRelease) -> Result<usize, String> {
    for (s, new) in &planned.songs {
        sloppy_tags::retag_flac(&s.path, new, sloppy_core_api::ENCODED_BY).map_err(|e| {
            tracing::error!(error = %e, "retag");
            format!("{} could not be changed.", s.path.display())
        })?;
    }
    Ok(planned.songs.len())
}

struct Joined {
    title: String,
    disc: u32,
    regained: bool,
}

/// Move an album that is one disc of a multi-CD release into the release's
/// album (decided 8 Dec 2026: offered on the CD screen, done only when the user
/// says yes). Every destination is checked first and nothing is ever
/// overwritten; then the songs are retagged, moved with their lyrics files,
/// the folder's cover and rip log follow when the folder is left without
/// songs, and the album's volume is measured again over every disc.
fn join_set(
    music: &Path,
    planned: &PlannedRelease,
    naming: &NamingOptions,
) -> Result<Joined, String> {
    let template = Template::parse(&naming.template).map_err(|e| {
        tracing::error!(error = %e, "naming pattern");
        "The naming pattern in Settings is not valid: nothing was changed.".to_string()
    })?;
    let cd_count = pipeline::cd_count(&planned.release);
    let inside = |p: &Path| p.starts_with(music) && p != music;
    let mut moves: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (s, tags) in &planned.songs {
        let to = music.join(pipeline::dest_path(
            &template,
            &Tags(tags.clone()),
            cd_count,
            naming,
        ));
        // Lyrics beside the song, also when the library has not seen them.
        for ext in ["lrc", "txt"] {
            let l = s.path.with_extension(ext);
            if l.is_file() {
                moves.push((l, to.with_extension(ext)));
            }
        }
        moves.push((s.path.clone(), to));
    }
    moves.retain(|(from, to)| from != to);
    let mut seen = std::collections::HashSet::new();
    for (from, to) in &moves {
        if !inside(from) || !inside(to) {
            return Err("The album is outside your music folder: nothing was changed.".into());
        }
        if to.exists() || !seen.insert(to.clone()) {
            return Err(format!(
                "{} is already there: nothing was changed.",
                to.strip_prefix(music).unwrap_or(to).display()
            ));
        }
    }

    write_release_tags(planned)?;

    let mut done: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (from, to) in &moves {
        let r = to
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::rename(from, to));
        if let Err(e) = r {
            tracing::error!(error = %e, from = %from.display(), "moving into the set");
            for (f, t) in done.iter().rev() {
                if let Err(e) = std::fs::rename(t, f) {
                    tracing::error!(error = %e, file = %f.display(), "could not put a file back");
                }
            }
            return Err(format!(
                "{} could not be moved; the songs were retagged but stay where they were.",
                from.strip_prefix(music).unwrap_or(from).display()
            ));
        }
        done.push((from.clone(), to.clone()));
    }

    // The old folder's cover and rip log go with the songs once no song
    // is left in it; the empty folder is removed.
    let new_dir = moves
        .iter()
        .find(|(f, _)| {
            f.extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("flac"))
        })
        .and_then(|(_, t)| t.parent().map(Path::to_path_buf));
    let old_dirs: std::collections::BTreeSet<PathBuf> = moves
        .iter()
        .filter_map(|(f, _)| f.parent().map(Path::to_path_buf))
        .collect();
    for old in old_dirs {
        let Ok(entries) = std::fs::read_dir(&old) else {
            continue;
        };
        let files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        // Songs still here (another album shares the folder): all stays.
        // A disc folder below (the set's `Disc 02`) does not count.
        if files.iter().any(|f| {
            f.is_file()
                && f.extension()
                    .is_some_and(|x| x.eq_ignore_ascii_case("flac"))
        }) {
            continue;
        }
        if let Some(new_dir) = &new_dir {
            for f in &files {
                let name = f.file_name().map(|n| n.to_string_lossy().to_lowercase());
                let follows = name.as_deref().is_some_and(|n| {
                    n.starts_with("cover.")
                        || n.starts_with("folder.")
                        || n == "rip.log"
                        || n.ends_with(".cue")
                });
                let to = new_dir.join(f.file_name().unwrap_or_default());
                if follows
                    && !to.exists()
                    && inside(&old)
                    && let Err(e) = std::fs::rename(f, &to)
                {
                    tracing::warn!(error = %e, file = %f.display(), "left in the old folder");
                }
            }
        }
        // Only an empty folder goes.
        let _ = std::fs::remove_dir(&old);
    }

    let first_tags = planned
        .songs
        .first()
        .map(|(_, t)| Tags(t.clone()))
        .unwrap_or_default();
    let root = pipeline::album_root(&template, &first_tags, cd_count, naming);
    let regained = match pipeline::regain_set(music, &root, &planned.release.id) {
        Ok(n) => n > 0,
        Err(e) => {
            tracing::warn!(error = %e, "album volume over every disc failed");
            false
        }
    };
    Ok(Joined {
        title: planned.title.clone(),
        disc: planned.medium,
        regained,
    })
}

/// A track of the release chosen in "Change release".
struct Target {
    /// The release's disc (medium position) the track is on.
    medium: u32,
    /// The disc IDs MusicBrainz lists for that disc.
    disc_ids: Vec<String>,
    recording: Option<String>,
    title: String,
    tags: Vec<(String, String)>,
}

/// What identifies a song file, read before retagging.
#[derive(Debug, Default)]
struct SongFacts {
    recording: Option<String>,
    title: String,
    /// The title in the file name ("07 Live-In Skin.flac" → "Live-In Skin").
    file_title: String,
}

impl SongFacts {
    fn read(s: &SongRow) -> Self {
        let stem = s
            .path
            .file_stem()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let file_title = without_track_number(&stem).to_string();
        Self {
            recording: song_tag(&s.path, "MUSICBRAINZ_TRACKID"),
            title: s.title.clone(),
            file_title,
        }
    }
}

/// A file name without its leading track number ("07 Live-In Skin",
/// "03 - 7 Seconds", "1-03. Title"); digits that are part of the title stay
/// ("1979", "01 99 Problems" → "99 Problems").
fn without_track_number(stem: &str) -> &str {
    let is_sep = |c: char| " -._".contains(c);
    let digits = |s: &str| s.len() - s.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let n = digits(stem);
    if n == 0 {
        return stem;
    }
    let mut rest = &stem[n..];
    // A disc number before the track number: "1-03 Title".
    if let Some(r) = rest.strip_prefix('-') {
        let m = digits(r);
        if m > 0 && r[m..].starts_with(is_sep) {
            rest = &r[m..];
        }
    }
    let title = rest.trim_start_matches(is_sep);
    if title.len() == rest.len() || title.is_empty() {
        stem
    } else {
        title
    }
}

/// Letters and digits only, lower case: "Ain’t It the Life" and
/// "Ain't It The Life" are the same title.
fn plain_title(t: &str) -> String {
    t.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Which target each song (in disc and track order) becomes; `None` when
/// any song cannot be matched for sure. Each target is used at most once.
///
/// Tried in turn, each only where it is unambiguous on both sides: the
/// MusicBrainz recording, the title tag, the title in the file name, and
/// last their order: only when as many songs as targets are left and none
/// matched by key (or one song and one track are left). Old disc and
/// track numbers are not used: a release can split its songs over its
/// discs differently (two LPs, one CD).
fn match_songs(songs: &[SongFacts], targets: &[Target]) -> Option<Vec<usize>> {
    let targets: Vec<&Target> = targets.iter().collect();
    match_songs_by(songs, &targets)
}

fn match_songs_by(songs: &[SongFacts], targets: &[&Target]) -> Option<Vec<usize>> {
    let mut chosen: Vec<Option<usize>> = vec![None; songs.len()];
    let mut used = vec![false; targets.len()];
    type SongKey = fn(&SongFacts) -> Option<String>;
    type TargetKey = fn(&Target) -> Option<String>;
    let keys: [(SongKey, TargetKey); 3] = [
        (|s| s.recording.clone(), |t| t.recording.clone()),
        (
            |s| Some(plain_title(&s.title)),
            |t| Some(plain_title(&t.title)),
        ),
        (
            |s| Some(plain_title(&s.file_title)),
            |t| Some(plain_title(&t.title)),
        ),
    ];
    for (song_key, target_key) in keys {
        let song_keys: Vec<Option<String>> = songs
            .iter()
            .map(|s| song_key(s).filter(|k| !k.is_empty()))
            .collect();
        let target_keys: Vec<Option<String>> = targets
            .iter()
            .map(|t| target_key(t).filter(|k| !k.is_empty()))
            .collect();
        for (i, key) in song_keys.iter().enumerate() {
            let Some(key) = key else { continue };
            if chosen[i].is_some()
                || song_keys.iter().filter(|k| k.as_ref() == Some(key)).count() != 1
            {
                continue;
            }
            let mut hits = target_keys
                .iter()
                .enumerate()
                .filter(|(j, k)| !used[*j] && k.as_ref() == Some(key));
            if let (Some((j, _)), None) = (hits.next(), hits.next()) {
                chosen[i] = Some(j);
                used[j] = true;
            }
        }
    }
    let left: Vec<usize> = (0..songs.len()).filter(|i| chosen[*i].is_none()).collect();
    let free: Vec<usize> = (0..targets.len()).filter(|j| !used[*j]).collect();
    // Pair by order only when nothing matched by key (the files carry no
    // usable names), or when one song and one track are left. If some
    // songs matched by name, leftovers in a different order could swap.
    let none_matched = left.len() == songs.len();
    if !left.is_empty() && left.len() == free.len() && (none_matched || left.len() == 1) {
        for (i, j) in left.into_iter().zip(free) {
            chosen[i] = Some(j);
        }
    }
    chosen.into_iter().collect()
}

/// [`match_songs`] over all the release's discs (the songs may be laid out
/// differently: 2 LPs → 1 CD); if that is unsure, over the disc that matched
/// the album (`medium`) alone: a 12-song album on a 12+12 deluxe release, or
/// titles that repeat on another disc. Indexes are into `targets`.
fn match_to_release(songs: &[SongFacts], targets: &[Target], medium: u32) -> Option<Vec<usize>> {
    if let Some(pairs) = match_songs(songs, targets) {
        return Some(pairs);
    }
    let on_medium: Vec<usize> = (0..targets.len())
        .filter(|&j| targets[j].medium == medium)
        .collect();
    if on_medium.is_empty() || on_medium.len() == targets.len() {
        return None;
    }
    let subset: Vec<&Target> = on_medium.iter().map(|&j| &targets[j]).collect();
    let pairs = match_songs_by(songs, &subset)?;
    Some(pairs.into_iter().map(|j| on_medium[j]).collect())
}

fn song_tag(path: &Path, key: &str) -> Option<String> {
    sloppy_tags::read_vorbis(path)
        .ok()?
        .into_iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v)
}

/// The album's releases: the list, or (with `forced`) the one chosen.
enum Found {
    Release(Box<pipeline::Identified>),
    List(Vec<pipeline::Candidate>),
}

impl Found {
    fn candidates(&self) -> &[pipeline::Candidate] {
        match self {
            Found::Release(r) => &r.candidates,
            Found::List(l) => l,
        }
    }
}

/// The album's releases: by the disc ID in its tags (ripped by this app
/// or Picard's CD lookup), else by a MusicBrainz search for its name and
/// artist (Picard's "Scan"/"Lookup" also tag files without a disc ID).
async fn releases<T: Transport>(
    client: &Client<T>,
    settings: &Settings,
    songs: &[SongRow],
    forced: Option<&str>,
) -> Result<Found, String> {
    let Some(first) = songs.first() else {
        return Err("The album has no songs.".into());
    };
    let disc_no = first.disc_no;
    let on_disc = songs.iter().filter(|s| s.disc_no == disc_no).count();
    // Searched releases are ranked by all the album's songs (its discs may
    // be laid out differently on other releases).
    let all_songs = songs.len();
    let mb = MusicBrainz::new(client.clone());
    let net_problem = |e: NetError| -> String {
        match e {
            NetError::Offline { .. } => "No internet: try again later.".into(),
            e => {
                tracing::warn!(error = %e, "album releases");
                "The album's releases could not be looked up.".into()
            }
        }
    };
    if let Some(disc_id) = song_tag(&first.path, "MUSICBRAINZ_DISCID") {
        let tracks = songs
            .iter()
            .filter(|s| s.disc_no == disc_no)
            .map(|s| TrackInfo {
                number: s.track_no,
                ..TrackInfo::default()
            })
            .collect();
        let disc = DiscInfo {
            disc_id: Some(disc_id),
            tracks,
            ..DiscInfo::default()
        };
        match pipeline::identify(&mb, &disc, &options::preferences(settings), forced).await {
            Ok(found) => return Ok(Found::Release(Box::new(found))),
            Err(PipelineError::Net(e)) => return Err(net_problem(e)),
            // Not known by its disc ID: search by name below.
            Err(e) => tracing::info!(error = %e, "album releases by disc ID"),
        }
    }

    let path = first.path.clone();
    let names = blocking(move || {
        let album = song_tag(&path, "ALBUM").unwrap_or_default();
        let artist = song_tag(&path, "ALBUMARTIST")
            .or_else(|| song_tag(&path, "ARTIST"))
            .unwrap_or_default();
        (album, artist)
    })
    .await;
    let (album, artist) = names.unwrap_or_default();
    let album = if album.is_empty() {
        first.album.clone()
    } else {
        album
    };
    let artist = if artist.is_empty() {
        first.artist.clone()
    } else {
        artist
    };
    if album.trim().is_empty() {
        return Err(
            "This album has no name to look it up by: give it one with Edit album info.".into(),
        );
    }
    let found = mb
        .search_releases(&album, &artist)
        .await
        .map_err(net_problem)?;
    let ranked = rank_found(
        found,
        on_disc,
        all_songs,
        options::preferences(settings).country.as_deref(),
    );
    if ranked.is_empty() {
        return Err(format!(
            "MusicBrainz has no release called “{album}” by {artist}."
        ));
    }
    let candidates: Vec<pipeline::Candidate> = ranked
        .iter()
        .map(|r| search_candidate(r, on_disc))
        .collect();
    let Some(id) = forced else {
        return Ok(Found::List(candidates));
    };
    let release = mb
        .release(id)
        .await
        .map_err(net_problem)?
        .ok_or_else(|| "That release is no longer in MusicBrainz.".to_string())?;
    let count = u32::try_from(on_disc).unwrap_or(u32::MAX);
    let medium = release
        .media
        .iter()
        .find(|m| m.position == disc_no && m.track_count == count)
        .or_else(|| release.media.iter().find(|m| m.track_count == count))
        .or_else(|| {
            release
                .media
                .iter()
                .find(|m| m.position == disc_no && m.track_count >= count)
        })
        .map(|m| m.position)
        // Laid out differently (two LPs → one CD): the songs are matched
        // over all its discs when retagging.
        .or_else(|| release.media.first().map(|m| m.position))
        .ok_or_else(|| "That release has no tracks.".to_string())?;
    Ok(Found::Release(Box::new(pipeline::Identified {
        release,
        medium_position: medium,
        disc_id: String::new(),
        candidates,
        clear: true,
    })))
}

/// Search results with a disc of the album's length (or as many songs in
/// all) first, then official releases, then the preferred country;
/// otherwise MusicBrainz's order.
fn rank_found(
    found: Vec<Release>,
    on_disc: usize,
    all_songs: usize,
    country: Option<&str>,
) -> Vec<Release> {
    let count = u32::try_from(on_disc).unwrap_or(u32::MAX);
    let all = u32::try_from(all_songs).unwrap_or(u32::MAX);
    let mut found = found;
    found.sort_by_key(|r| {
        (
            !(r.media.iter().any(|m| m.track_count == count)
                || r.media.iter().map(|m| m.track_count).sum::<u32>() == all),
            r.status.as_deref() != Some("Official"),
            country.is_none_or(|c| r.country.as_deref() != Some(c)),
        )
    });
    found
}

fn search_candidate(r: &Release, on_disc: usize) -> pipeline::Candidate {
    let count = u32::try_from(on_disc).unwrap_or(u32::MAX);
    let formats: Vec<String> = r
        .media
        .iter()
        .map(|m| m.format.clone().unwrap_or_else(|| "?".into()))
        .collect();
    pipeline::Candidate {
        release_id: r.id.clone(),
        artist: pipeline::credit_text(&r.artist_credit),
        title: r.title.clone(),
        date: r.date.clone(),
        country: r.country.clone(),
        barcode: r.barcode.clone(),
        formats: formats.join(" + "),
        label: r
            .label_info
            .iter()
            .find_map(|l| l.label.as_ref().map(|l| l.name.clone())),
        track_count: r.media.iter().find(|m| m.track_count == count).map_or_else(
            || r.media.iter().map(|m| m.track_count).sum(),
            |m| m.track_count,
        ),
        score: 0,
        reasons: Vec::new(),
    }
}

fn lyrics_query(song: &SongRow) -> LyricsQuery {
    LyricsQuery {
        title: song.title.clone(),
        artist: song.artist.clone(),
        album: song.album.clone(),
        duration_secs: u32::try_from((song.duration_ms + 500) / 1000).unwrap_or(0),
    }
}

async fn lyrics_candidates<T: Transport>(
    client: &Client<T>,
    song: &SongRow,
) -> Result<Vec<LyricsCandidate>, String> {
    sloppy_lyrics::candidates(client, &lyrics_query(song))
        .await
        .map_err(|e| match e {
            NetError::Offline { .. } => "No internet: try again later.".into(),
            e => {
                tracing::info!(error = %e, "lyrics lookup");
                "The lyrics could not be looked up.".into()
            }
        })
}

/// The song's lyrics now: the `.lrc` next to it, else the `.txt`, else its
/// LYRICS tag (the same order the library index uses).
fn current_lyrics(path: &Path) -> Option<String> {
    std::fs::read_to_string(path.with_extension("lrc"))
        .ok()
        .or_else(|| std::fs::read_to_string(path.with_extension("txt")).ok())
        .or_else(|| song_tag(path, "LYRICS"))
}

fn lyrics_choice(c: &LyricsCandidate, current: Option<&str>) -> LyricsChoice {
    let text = c.lyrics.text().unwrap_or_default();
    // Lines without their `[mm:ss.xx]` times.
    let lines: Vec<String> = text
        .lines()
        .map(|l| {
            let l = l.trim();
            match l.strip_prefix('[').and_then(|r| r.split_once(']')) {
                Some((_, rest)) => rest.trim().to_string(),
                None => l.to_string(),
            }
        })
        .collect();
    let preview: Vec<&str> = lines
        .iter()
        .map(String::as_str)
        .filter(|l| !l.is_empty())
        .take(2)
        .collect();
    // One empty line between verses at most, none at the ends.
    let mut words = String::new();
    let mut gap = false;
    for l in &lines {
        if l.is_empty() {
            gap = !words.is_empty();
        } else {
            if gap {
                words.push('\n');
            }
            if !words.is_empty() {
                words.push('\n');
            }
            words.push_str(l);
            gap = false;
        }
    }
    LyricsChoice {
        id: c.id,
        title: c.title.clone(),
        artist: c.artist.clone(),
        album: c.album.clone(),
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        duration_ms: c
            .duration_secs
            .map(|d| (d * 1000.0).round().max(0.0) as u64),
        synced: c.is_synced(),
        instrumental: c.lyrics == Lyrics::Instrumental,
        fits: c.fits,
        preview: preview.join(" / "),
        words,
        in_use: current.is_some_and(|cur| !text.is_empty() && cur.trim() == text.trim()),
    }
}

/// What `download_lyrics` did.
#[derive(Debug, Default)]
struct Downloaded {
    saved: usize,
    instrumental: usize,
    /// LRCLIB has none (or the lookup failed for that song).
    none: usize,
    /// Stopped: no internet. Songs after the first offline one are not
    /// counted.
    offline: bool,
    /// A lyrics file or tag could not be written.
    problem: Option<String>,
}

/// The best-fitting lyrics for each song, saved as a rip saves them.
async fn download_lyrics<T: Transport>(
    client: &Client<T>,
    settings: &Settings,
    songs: &[SongRow],
) -> Downloaded {
    let mut got = Downloaded::default();
    let lyr = &settings.lyrics;
    if !lyr.save_lrc && !lyr.embed {
        return got;
    }
    for song in songs {
        let found = match sloppy_lyrics::find_lyrics(client, &lyrics_query(song)).await {
            Ok(l) => l,
            Err(e @ NetError::Offline { .. }) => {
                tracing::info!(error = %e, "lyrics download: offline");
                got.offline = true;
                break;
            }
            Err(e) => {
                tracing::info!(error = %e, song = %song.title, "lyrics download failed");
                got.none += 1;
                continue;
            }
        };
        let found = match found {
            Lyrics::Synced(t) if !lyr.prefer_synced => {
                Lyrics::Plain(pipeline::plain_from_synced(&t))
            }
            Lyrics::Instrumental => {
                got.instrumental += 1;
                continue;
            }
            Lyrics::NotFound => {
                got.none += 1;
                continue;
            }
            l => l,
        };
        match store_lyrics(settings, song.clone(), found).await {
            Ok(_) => got.saved += 1,
            Err(e) => {
                got.problem.get_or_insert(e);
            }
        }
    }
    got
}

/// The notice after the album view's download buttons.
fn download_notice(songs: &[SongRow], got: &Downloaded) -> String {
    if let Some(p) = &got.problem {
        return p.clone();
    }
    if got.offline && got.saved == 0 {
        return "No internet: the lyrics could not be downloaded. Try again when you are online."
            .into();
    }
    let mut text = match (songs, got.saved) {
        ([one], 1) => format!("Lyrics added to “{}”.", one.title),
        ([one], _) if got.instrumental == 1 => {
            format!(
                "LRCLIB lists “{}” as an instrumental: nothing was saved.",
                one.title
            )
        }
        ([one], _) => format!("LRCLIB has no lyrics for “{}”.", one.title),
        (_, 0) => "LRCLIB has no lyrics for these songs.".into(),
        (_, n) => format!("Lyrics added to {n} of {}.", count(songs.len(), "song")),
    };
    if songs.len() > 1 && got.saved > 0 && got.instrumental > 0 {
        text.push_str(&format!(
            " {} listed as instrumental.",
            if got.instrumental == 1 {
                "1 is".to_string()
            } else {
                format!("{} are", got.instrumental)
            }
        ));
    }
    if got.offline {
        text.push_str(" The connection was lost before the rest: try again later.");
    }
    text
}

fn count(n: usize, what: &str) -> String {
    if n == 1 {
        format!("1 {what}")
    } else {
        format!("{n} {what}s")
    }
}

async fn save_lyrics(settings: &Settings, song: SongRow, found: Lyrics) -> String {
    let title = song.title.clone();
    match store_lyrics(settings, song, found).await {
        Ok(synced) => format!(
            "{} lyrics added to “{title}”.",
            if synced { "Synced" } else { "Plain" }
        ),
        Err(e) => e,
    }
}

/// Save lyrics beside and/or in the song; `Ok(synced)` when saved. An
/// instrumental or "not found" is an `Err` with words for the user.
async fn store_lyrics(settings: &Settings, song: SongRow, found: Lyrics) -> Result<bool, String> {
    let title = song.title.clone();
    let (text, synced) = match found {
        Lyrics::Synced(t) => (t, true),
        Lyrics::Plain(t) => (t, false),
        Lyrics::Instrumental => {
            return Err(format!(
                "LRCLIB lists “{title}” as an instrumental: nothing was saved."
            ));
        }
        Lyrics::NotFound => return Err(format!("No lyrics were found for “{title}”.")),
    };
    let lyr = settings.lyrics.clone();
    if !lyr.save_lrc && !lyr.embed {
        return Err("Nothing was saved: lyrics are set to “Not saved”. Turn on a lyrics option in Settings first.".into());
    }
    let path = song.path.clone();
    let r = blocking(move || {
        if lyr.save_lrc {
            // Synced lyrics beside the song are a `.lrc`, plain ones a `.txt`.
            let ext = if synced { "lrc" } else { "txt" };
            let file = path.with_extension(ext);
            let tmp = path.with_extension(format!("{ext}.sloppy-tmp"));
            std::fs::write(&tmp, &text)
                .and_then(|()| std::fs::rename(&tmp, &file))
                .map_err(|e| {
                    let _ = std::fs::remove_file(&tmp);
                    tracing::error!(error = %e, "writing lyrics file");
                    format!("{} could not be written.", file.display())
                })?;
        }
        if lyr.embed {
            tag(&path, &[("LYRICS", text)])?;
        }
        // Only now that the new lyrics are saved, remove old files that
        // would hide or contradict them: the other kind's (an old `.lrc`
        // wins over new plain lyrics; an old `.txt` would sit beside new
        // synced ones), and with lyrics kept in the file only, the same
        // kind's too (a sidecar is read before the LYRICS tag).
        let mut stale = vec![if synced { "txt" } else { "lrc" }];
        if !lyr.save_lrc {
            stale.push(if synced { "lrc" } else { "txt" });
        }
        for ext in stale {
            let old = path.with_extension(ext);
            if old.is_file()
                && let Err(e) = std::fs::remove_file(&old)
            {
                tracing::warn!(error = %e, "removing old lyrics file");
            }
        }
        Ok::<_, String>(())
    })
    .await;
    match r {
        Some(Ok(())) => Ok(synced),
        Some(Err(e)) => Err(e),
        None => Err("The lyrics could not be saved.".into()),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // test code
mod tests {
    use super::*;

    #[test]
    fn lyrics_words_for_the_preview() {
        let c = LyricsCandidate {
            id: 1,
            title: "Song".into(),
            artist: "Band".into(),
            album: String::new(),
            duration_secs: Some(200.0),
            lyrics: Lyrics::Synced(
                "[00:01.00] \n[00:02.00] First line\n[00:03.00] Second line\n[00:04.00]\n[00:05.00]\n[00:06.00] Next verse\n[00:07.00]".into(),
            ),
            off_by: Some(0.0),
            fits: true,
        };
        let choice = lyrics_choice(&c, None);
        assert_eq!(choice.words, "First line\nSecond line\n\nNext verse");
        assert_eq!(choice.preview, "First line / Second line");
    }

    fn target(rec: &str, title: &str) -> Target {
        Target {
            medium: 1,
            disc_ids: Vec::new(),
            recording: Some(rec.into()),
            title: title.into(),
            tags: Vec::new(),
        }
    }

    fn song(rec: &str, title: &str, file: &str) -> SongFacts {
        SongFacts {
            recording: (!rec.is_empty()).then(|| rec.into()),
            title: title.into(),
            file_title: file.into(),
        }
    }

    /// The CD release: 12 tracks.
    fn cd() -> Vec<Target> {
        [
            "Stacked Actors",
            "Breakout",
            "Learn to Fly",
            "Gimme Stitches",
            "Generator",
            "Aurora",
            "Live‐In Skin",
            "Next Year",
            "Headwires",
            "Ain’t It the Life",
            "M.I.A.",
            "Fat Mac",
        ]
        .iter()
        .enumerate()
        .map(|(i, t)| target(&format!("rec{i}"), t))
        .collect()
    }

    #[test]
    fn two_lps_become_one_cd_by_recording() {
        // Disc 2 track 1 is the CD's track 7, not its track 1.
        let songs: Vec<SongFacts> = (0..11)
            .map(|i| song(&format!("rec{i}"), &format!("song {i}"), ""))
            .collect();
        assert_eq!(
            match_songs(&songs, &cd()).unwrap(),
            (0..11).collect::<Vec<_>>()
        );
    }

    /// An album after the old bug: songs 7–11 carry the tags of 1–5,
    /// so only their file names say what they are.
    #[test]
    fn mixed_up_tags_are_repaired_from_file_names() {
        let files = [
            "Stacked Actors",
            "Breakout",
            "Learn To Fly",
            "Gimme Stitches",
            "Generator",
            "Aurora",
            "Live-In Skin",
            "Next Year",
            "Headwires",
            "Ain't It The Life",
            "M.I.A.",
        ];
        let songs: Vec<SongFacts> = files
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let wrong = if i >= 6 { i - 6 } else { i };
                let t = cd();
                song(t[wrong].recording.as_deref().unwrap(), &t[wrong].title, f)
            })
            .collect();
        assert_eq!(
            match_songs(&songs, &cd()).unwrap(),
            (0..11).collect::<Vec<_>>()
        );
    }

    #[test]
    fn same_count_falls_back_to_order() {
        let songs: Vec<SongFacts> = (0..3)
            .map(|i| song("", "", &format!("Track {i}")))
            .collect();
        let targets = vec![target("a", "One"), target("b", "Two"), target("c", "Three")];
        assert_eq!(match_songs(&songs, &targets).unwrap(), vec![0, 1, 2]);
    }

    #[test]
    fn unsure_matches_change_nothing() {
        let songs = vec![song("", "Unknown", "Unknown"), song("", "Other", "Other")];
        let targets = vec![target("a", "One"), target("b", "Two"), target("c", "Three")];
        assert!(match_songs(&songs, &targets).is_none());
    }

    #[test]
    fn leftovers_are_not_paired_by_order_after_key_matches() {
        // Two songs matched by title; the two "(Live)" ones could be swapped.
        let songs = vec![
            song("", "One", ""),
            song("", "Three (Live)", ""),
            song("", "Two (Live)", ""),
            song("", "Four", ""),
        ];
        let targets = vec![
            target("a", "One"),
            target("b", "Two"),
            target("c", "Three"),
            target("d", "Four"),
        ];
        assert!(match_songs(&songs, &targets).is_none());
        // One song and one track left: no doubt which is which.
        let songs = vec![song("", "One", ""), song("", "Two (Live)", "")];
        let targets = vec![target("a", "One"), target("b", "Two")];
        assert_eq!(match_songs(&songs, &targets).unwrap(), vec![0, 1]);
    }

    /// A 12-song album, no recording IDs, titles that differ a little,
    /// pointed at a 12+12 deluxe release: paired by order on its disc 1.
    #[test]
    fn a_deluxe_release_pairs_by_order_on_the_matched_disc() {
        let mut targets = cd();
        targets.extend(cd().into_iter().enumerate().map(|(i, mut t)| {
            t.medium = 2;
            t.recording = Some(format!("demo{i}"));
            t
        }));
        let songs: Vec<SongFacts> = cd()
            .iter()
            .map(|t| song("", &format!("{} (Remastered)", t.title), ""))
            .collect();
        assert!(match_songs(&songs, &targets).is_none());
        assert_eq!(
            match_to_release(&songs, &targets, 1).unwrap(),
            (0..12).collect::<Vec<_>>()
        );
        // Titles that repeat on disc 2 (same songs, demo versions) are
        // matched on the album's disc.
        let songs: Vec<SongFacts> = cd().iter().map(|t| song("", &t.title, "")).collect();
        assert_eq!(
            match_to_release(&songs, &targets, 1).unwrap(),
            (0..12).collect::<Vec<_>>()
        );
        assert_eq!(
            match_to_release(&songs, &targets, 2).unwrap(),
            (12..24).collect::<Vec<_>>()
        );
    }

    #[test]
    fn only_the_track_number_is_taken_off_file_names() {
        assert_eq!(without_track_number("07 Live-In Skin"), "Live-In Skin");
        assert_eq!(without_track_number("03 - 7 Seconds"), "7 Seconds");
        assert_eq!(without_track_number("01 99 Problems"), "99 Problems");
        assert_eq!(without_track_number("01. Title"), "Title");
        assert_eq!(without_track_number("1-03 Title"), "Title");
        assert_eq!(without_track_number("1979"), "1979");
        assert_eq!(without_track_number("Aurora"), "Aurora");
    }

    /// A song file (not a real FLAC: only the files beside it matter here).
    fn lyrics_song(dir: &Path) -> SongRow {
        let path = dir.join("01 Helena.flac");
        std::fs::write(&path, b"not audio").unwrap();
        SongRow {
            id: 1,
            album_id: 1,
            path,
            title: "Helena".into(),
            artist: "My Chemical Romance".into(),
            album: "Three Cheers".into(),
            disc_no: 1,
            track_no: 1,
            duration_ms: 206_000,
            lyrics_file: None,
            has_lyrics_tag: false,
            genre: String::new(),
            size: 0,
            sample_rate: 0,
            bits: 0,
        }
    }

    #[tokio::test]
    async fn plain_lyrics_replace_synced_ones_only_once_saved() {
        let dir = tempfile::tempdir().unwrap();
        let song = lyrics_song(dir.path());
        let lrc = song.path.with_extension("lrc");
        let txt = song.path.with_extension("txt");
        std::fs::write(&lrc, "[00:01.00]First test line").unwrap();

        // Lyrics set to "Not saved": the synced file stays.
        let mut settings = Settings::default();
        settings.lyrics.save_lrc = false;
        settings.lyrics.embed = false;
        let n = save_lyrics(
            &settings,
            song.clone(),
            Lyrics::Plain("First test line".into()),
        )
        .await;
        assert!(n.starts_with("Nothing was saved"), "{n}");
        assert!(lrc.is_file());
        assert!(!txt.exists());

        // Saved as a `.txt`: the old `.lrc` goes, and the `.txt` is in use.
        settings.lyrics.save_lrc = true;
        let n = save_lyrics(
            &settings,
            song.clone(),
            Lyrics::Plain("First test line".into()),
        )
        .await;
        assert_eq!(n, "Plain lyrics added to “Helena”.");
        assert!(!lrc.exists());
        assert_eq!(std::fs::read_to_string(&txt).unwrap(), "First test line");
        assert_eq!(
            current_lyrics(&song.path).as_deref(),
            Some("First test line")
        );

        // Synced again: the plain `.txt` goes.
        let n = save_lyrics(
            &settings,
            song.clone(),
            Lyrics::Synced("[00:01.00]First test line".into()),
        )
        .await;
        assert_eq!(n, "Synced lyrics added to “Helena”.");
        assert!(lrc.is_file());
        assert!(!txt.exists());
    }

    /// Lyrics kept in the file only: an old sidecar of the same kind would
    /// still be read before the new tag, so it goes too.
    #[tokio::test]
    async fn lyrics_in_the_file_only_remove_old_sidecars() {
        let dir = tempfile::tempdir().unwrap();
        let mut song = lyrics_song(dir.path());
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../tags/tests/fixtures/cyanrip-like.flac"),
            &song.path,
        )
        .unwrap();
        song.size = 1;
        let txt = song.path.with_extension("txt");
        std::fs::write(&txt, "Old words").unwrap();
        let mut settings = Settings::default();
        settings.lyrics.save_lrc = false;
        settings.lyrics.embed = true;
        let n = save_lyrics(&settings, song.clone(), Lyrics::Plain("New words".into())).await;
        assert_eq!(n, "Plain lyrics added to “Helena”.");
        assert!(!txt.exists());
        assert_eq!(current_lyrics(&song.path).as_deref(), Some("New words"));
    }
}
