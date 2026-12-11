//! The library index: an SQLite database of every FLAC in the music folder,
//! kept up to date by [`Library::scan`], and the queries the screens use.
//!
//! The database is a cache: deleting it only costs one full scan. Paths are
//! stored relative to the music folder with `/` separators.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};

use crate::covers;

/// Bump when the schema changes; an older database is rebuilt from scratch
/// (keeping when each song was first seen, see `carried_first_seen`).
/// 2: tracks have `sample_rate` and `bits`; 3: album keys include the
/// album's folder.
const SCHEMA_VERSION: i32 = 4;

/// Folders the scanner never enters (the rip pipeline's staging area).
pub const SKIPPED_DIRS: [&str; 1] = [".sloppy-staging"];
/// Cover file names, most preferred first (a real library uses `cover.png`).
pub const COVER_NAMES: [&str; 8] = [
    "cover.jpg",
    "cover.png",
    "cover.webp",
    "cover.jpeg",
    "folder.jpg",
    "folder.png",
    "front.jpg",
    "front.png",
];

#[derive(Debug, thiserror::Error)]
pub enum LibraryError {
    #[error("the music library database could not be used: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("could not read {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AlbumSort {
    #[default]
    Artist,
    Title,
    Year,
    RecentlyAdded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ArtistSort {
    #[default]
    Name,
    MostAlbums,
    MostSongs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SongSort {
    #[default]
    Artist,
    Title,
    Album,
    Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumRow {
    pub id: i64,
    pub title: String,
    pub artist: String,
    pub year: Option<i32>,
    pub genre: String,
    pub track_count: u32,
    pub duration_ms: u64,
    /// Cached small cover for grids (absolute path), if the album has art.
    pub thumb: Option<PathBuf>,
    /// Full-size cover: a cover file (absolute path) or `None` when the art
    /// is only embedded (then read it from the first track).
    pub cover_file: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SongRow {
    pub id: i64,
    pub album_id: i64,
    /// Absolute path.
    pub path: PathBuf,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub disc_no: u32,
    pub track_no: u32,
    pub duration_ms: u64,
    /// `.lrc` or `.txt` next to the track (absolute path).
    pub lyrics_file: Option<PathBuf>,
    pub has_lyrics_tag: bool,
    pub genre: String,
    /// File size in bytes.
    pub size: u64,
    /// Hz (0 if unknown).
    pub sample_rate: u32,
    /// Bits per sample (0 if unknown).
    pub bits: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistRow {
    pub name: String,
    pub album_count: u32,
    pub track_count: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScanReport {
    pub files: usize,
    pub read: usize,
    pub unchanged: usize,
    pub removed: usize,
    /// Files that could not be read (broken or not really FLAC).
    pub failed: usize,
    pub albums: usize,
    pub thumbnails_made: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanProgress {
    pub done: usize,
    pub total: usize,
}

pub struct Library {
    conn: Connection,
    root: PathBuf,
    thumbs: PathBuf,
}

/// One file found on disk.
#[derive(Debug, Clone)]
struct Found {
    rel: String,
    size: i64,
    mtime: i64,
}

/// What the scanner stores for one track.
#[derive(Debug, Clone, Default)]
struct TrackRecord {
    rel: String,
    size: i64,
    mtime: i64,
    album_key: String,
    title: String,
    artist: String,
    artist_sort: String,
    album: String,
    album_artist: String,
    album_artist_sort: String,
    disc_no: u32,
    track_no: u32,
    year: Option<i32>,
    genre: String,
    duration_ms: u64,
    sample_rate: u32,
    bits: u8,
    lyrics_file: Option<String>,
    has_lyrics_tag: bool,
    mb_album_id: Option<String>,
    mb_track_id: Option<String>,
    mb_disc_id: Option<String>,
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn mtime_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn rel_string(root: &Path, p: &Path) -> Option<String> {
    let rel = p.strip_prefix(root).ok()?;
    let parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    Some(parts.join("/"))
}

/// The leading number of `"3/12"` or `"03"`.
fn number(v: Option<&str>) -> u32 {
    v.and_then(|s| s.split('/').next())
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

fn year_of(tags: &HashMap<String, Vec<String>>) -> Option<i32> {
    ["ORIGINALYEAR", "ORIGINALDATE", "DATE", "YEAR"]
        .iter()
        .filter_map(|k| tags.get(*k).and_then(|v| v.first()))
        .find_map(|v| v.get(..4).and_then(|y| y.parse().ok()))
}

/// The folder an album lives in: `folder` without a last "Disc 2",
/// "CD 1", "CD2", "Disc 01 - Live" or "CD 2 (Bonus)" part.
pub fn album_folder(folder: &str) -> &str {
    let (parent, last) = folder.rsplit_once('/').unwrap_or(("", folder));
    if is_disc_folder(last) { parent } else { folder }
}

/// Whether a folder name is one disc of an album: "disc", "disk" or "cd",
/// a number, then nothing or a separator and a subtitle (our own naming
/// makes "Disc 01 - <subtitle>").
fn is_disc_folder(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let Some(rest) = lower
        .strip_prefix("disc")
        .or_else(|| lower.strip_prefix("disk"))
        .or_else(|| lower.strip_prefix("cd"))
    else {
        return false;
    };
    let rest = rest.trim_start_matches([' ', '_', '-', '.']);
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 {
        return false;
    }
    // "CD2k" is a name, "CD 2 - Live" / "Disc 1 (Bonus)" are discs.
    rest[digits..]
        .chars()
        .next()
        .is_none_or(|c| !c.is_alphanumeric())
}

fn record(found: &Found, info: sloppy_tags::FileInfo, all_files: &HashSet<String>) -> TrackRecord {
    let mut tags: HashMap<String, Vec<String>> = HashMap::new();
    for (k, v) in info.tags {
        tags.entry(k).or_default().push(v);
    }
    let first = |k: &str| tags.get(k).and_then(|v| v.first()).cloned();
    let joined = |k: &str| tags.get(k).map(|v| v.join("; ")).unwrap_or_default();

    let file_stem = found
        .rel
        .rsplit('/')
        .next()
        .and_then(|n| n.rsplit_once('.').map(|(s, _)| s.to_string()))
        .unwrap_or_default();
    let folder = found
        .rel
        .rsplit_once('/')
        .map(|(d, _)| d.to_string())
        .unwrap_or_default();
    let title = first("TITLE").unwrap_or_else(|| file_stem.clone());
    let artist = first("ARTIST").unwrap_or_default();
    let album_artist = first("ALBUMARTIST").unwrap_or_else(|| artist.clone());
    let album = first("ALBUM").unwrap_or_default();
    let mb_album_id = first("MUSICBRAINZ_ALBUMID");
    // Per folder too: two copies of a release in different folders are
    // two albums, not one with every song twice. The discs of one album
    // ("Album/Disc 2") share the album's folder.
    let album_folder = album_folder(&folder);
    let album_key = match &mb_album_id {
        Some(id) => format!("mb:{id}|{album_folder}"),
        None => format!(
            "tag:{}|{}|{album_folder}",
            album_artist.to_lowercase(),
            album.to_lowercase()
        ),
    };
    let base = found
        .rel
        .rsplit_once('.')
        .map(|(b, _)| b.to_string())
        .unwrap_or_else(|| found.rel.clone());
    let lyrics_file = ["lrc", "txt"]
        .iter()
        .map(|ext| format!("{base}.{ext}"))
        .find(|p| all_files.contains(p));
    TrackRecord {
        rel: found.rel.clone(),
        size: found.size,
        mtime: found.mtime,
        album_key,
        title,
        artist_sort: first("ARTISTSORT").unwrap_or_else(|| artist.clone()),
        artist,
        album_artist_sort: first("ALBUMARTISTSORT").unwrap_or_else(|| album_artist.clone()),
        album_artist,
        album,
        disc_no: number(first("DISCNUMBER").as_deref()).max(1),
        track_no: number(first("TRACKNUMBER").as_deref()),
        year: year_of(&tags),
        genre: joined("GENRE"),
        duration_ms: info.duration_ms,
        sample_rate: info.sample_rate,
        bits: info.bits,
        lyrics_file,
        has_lyrics_tag: tags.contains_key("LYRICS") || tags.contains_key("UNSYNCEDLYRICS"),
        mb_album_id,
        mb_track_id: first("MUSICBRAINZ_TRACKID"),
        mb_disc_id: first("MUSICBRAINZ_DISCID"),
    }
}

/// MusicBrainz release IDs of the albums in the index at `db`, read without
/// opening it for writing (the CD task asks while the library runs).
/// No index yet: none.
pub fn release_ids(db: &Path) -> Result<Vec<String>, LibraryError> {
    if !db.is_file() {
        return Ok(Vec::new());
    }
    let conn = Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut stmt = conn.prepare(
        "SELECT DISTINCT mb_album_id FROM tracks
         WHERE mb_album_id IS NOT NULL AND mb_album_id != ''",
    )?;
    let ids = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ids)
}

/// An album in the index that holds one of the asked-for CDs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumWithDisc {
    pub album_id: i64,
    pub title: String,
    pub artist: String,
    /// The MusicBrainz release its songs are tagged with, if any.
    pub mb_album_id: Option<String>,
    /// Which of the asked-for disc IDs it holds.
    pub disc_id: String,
}

/// Albums whose songs came from one of `disc_ids` (their
/// `MUSICBRAINZ_DISCID`), read without opening the index for writing.
pub fn albums_with_discs(
    db: &Path,
    disc_ids: &[String],
) -> Result<Vec<AlbumWithDisc>, LibraryError> {
    if !db.is_file() || disc_ids.is_empty() {
        return Ok(Vec::new());
    }
    let conn = Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let marks = vec!["?"; disc_ids.len()].join(",");
    let mut stmt = conn.prepare(&format!(
        "SELECT a.id, a.title, a.artist, MAX(t.mb_album_id), MIN(t.mb_disc_id)
         FROM tracks t JOIN albums a ON a.key = t.album_key
         WHERE t.mb_disc_id IN ({marks})
         GROUP BY a.id ORDER BY a.id"
    ))?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(disc_ids.iter()), |r| {
            Ok(AlbumWithDisc {
                album_id: r.get(0)?,
                title: r.get(1)?,
                artist: r.get(2)?,
                mb_album_id: r.get(3)?,
                disc_id: r.get(4)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

impl Library {
    /// Open (or create) the index at `db` for the music folder `root`.
    /// Thumbnails go to `thumbs`.
    pub fn open(db: &Path, root: &Path, thumbs: &Path) -> Result<Self, LibraryError> {
        if let Some(parent) = db.parent() {
            std::fs::create_dir_all(parent).map_err(|source| LibraryError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let conn = Connection::open(db)?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;",
        )?;
        let version: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version != SCHEMA_VERSION {
            // The index is rebuilt, but when each song was first seen is not
            // in the files: keep it (by path) for the next scan, so "Recently
            // added" survives an update.
            let has_first_seen: bool = conn
                .prepare("SELECT 1 FROM pragma_table_info('tracks') WHERE name = 'first_seen'")?
                .exists([])?;
            let tx = conn.unchecked_transaction()?;
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS carried_first_seen (
                    path TEXT PRIMARY KEY,
                    first_seen INTEGER NOT NULL
                );",
            )?;
            if has_first_seen {
                tx.execute_batch(
                    "INSERT OR IGNORE INTO carried_first_seen (path, first_seen)
                     SELECT path, first_seen FROM tracks;",
                )?;
            }
            tx.execute_batch(
                "DROP TABLE IF EXISTS tracks; DROP TABLE IF EXISTS albums; DROP TABLE IF EXISTS meta;",
            )?;
            tx.commit()?;
        }
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS albums (
                id INTEGER PRIMARY KEY,
                key TEXT NOT NULL UNIQUE,
                title TEXT NOT NULL,
                artist TEXT NOT NULL,
                artist_sort TEXT NOT NULL,
                year INTEGER,
                genre TEXT NOT NULL,
                folder TEXT NOT NULL,
                track_count INTEGER NOT NULL,
                duration_ms INTEGER NOT NULL,
                added_at INTEGER NOT NULL,
                cover_source TEXT,
                cover_sig TEXT,
                thumb TEXT
            );
            CREATE TABLE IF NOT EXISTS tracks (
                id INTEGER PRIMARY KEY,
                path TEXT NOT NULL UNIQUE,
                size INTEGER NOT NULL,
                mtime INTEGER NOT NULL,
                album_key TEXT NOT NULL,
                title TEXT NOT NULL,
                artist TEXT NOT NULL,
                artist_sort TEXT NOT NULL,
                album TEXT NOT NULL,
                album_artist TEXT NOT NULL,
                album_artist_sort TEXT NOT NULL,
                disc_no INTEGER NOT NULL,
                track_no INTEGER NOT NULL,
                year INTEGER,
                genre TEXT NOT NULL,
                duration_ms INTEGER NOT NULL,
                sample_rate INTEGER NOT NULL,
                bits INTEGER NOT NULL,
                lyrics_file TEXT,
                has_lyrics_tag INTEGER NOT NULL,
                mb_album_id TEXT,
                mb_track_id TEXT,
                mb_disc_id TEXT,
                first_seen INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS tracks_album ON tracks(album_key);
            CREATE TABLE IF NOT EXISTS carried_first_seen (
                path TEXT PRIMARY KEY,
                first_seen INTEGER NOT NULL
            );",
        )?;
        conn.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION};"))?;
        Ok(Self {
            conn,
            root: root.to_path_buf(),
            thumbs: thumbs.to_path_buf(),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Bring the index up to date with the music folder. Unchanged files
    /// (same size and modified time) are not read again.
    pub fn scan(
        &mut self,
        progress: &(dyn Fn(ScanProgress) + Sync),
    ) -> Result<ScanReport, LibraryError> {
        let started = Instant::now();
        let (found, all_files) = walk(&self.root)?;
        let mut report = ScanReport {
            files: found.len(),
            ..ScanReport::default()
        };

        let known: HashMap<String, (i64, i64)> = {
            let mut stmt = self.conn.prepare("SELECT path, size, mtime FROM tracks")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?;
            rows.collect::<Result<_, _>>()?
        };
        let to_read: Vec<&Found> = found
            .iter()
            .filter(|f| known.get(&f.rel) != Some(&(f.size, f.mtime)))
            .collect();
        report.unchanged = found.len() - to_read.len();

        let records = read_all(&self.root, &to_read, &all_files, progress);
        report.read = records.iter().filter(|r| r.is_some()).count();
        report.failed = records.len() - report.read;

        let present: HashSet<&str> = found.iter().map(|f| f.rel.as_str()).collect();
        let gone: Vec<&String> = known
            .keys()
            .filter(|p| !present.contains(p.as_str()))
            .collect();
        report.removed = gone.len();

        let now = now_secs();
        let tx = self.conn.transaction()?;
        {
            let mut upsert = tx.prepare(
                "INSERT INTO tracks (path, size, mtime, album_key, title, artist, artist_sort,
                    album, album_artist, album_artist_sort, disc_no, track_no, year, genre,
                    duration_ms, lyrics_file, has_lyrics_tag, mb_album_id, mb_track_id, first_seen,
                    sample_rate, bits, mb_disc_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19,
                    COALESCE((SELECT first_seen FROM carried_first_seen WHERE path = ?1), ?20),
                    ?21, ?22, ?23)
                 ON CONFLICT(path) DO UPDATE SET size=excluded.size, mtime=excluded.mtime,
                    album_key=excluded.album_key, title=excluded.title, artist=excluded.artist,
                    artist_sort=excluded.artist_sort, album=excluded.album,
                    album_artist=excluded.album_artist, album_artist_sort=excluded.album_artist_sort,
                    disc_no=excluded.disc_no, track_no=excluded.track_no, year=excluded.year,
                    genre=excluded.genre, duration_ms=excluded.duration_ms,
                    sample_rate=excluded.sample_rate, bits=excluded.bits,
                    lyrics_file=excluded.lyrics_file, has_lyrics_tag=excluded.has_lyrics_tag,
                    mb_album_id=excluded.mb_album_id, mb_track_id=excluded.mb_track_id,
                    mb_disc_id=excluded.mb_disc_id",
            )?;
            for r in records.iter().flatten() {
                upsert.execute(params![
                    r.rel,
                    r.size,
                    r.mtime,
                    r.album_key,
                    r.title,
                    r.artist,
                    r.artist_sort,
                    r.album,
                    r.album_artist,
                    r.album_artist_sort,
                    r.disc_no,
                    r.track_no,
                    r.year,
                    r.genre,
                    i64::try_from(r.duration_ms).unwrap_or(i64::MAX),
                    r.lyrics_file,
                    r.has_lyrics_tag,
                    r.mb_album_id,
                    r.mb_track_id,
                    now,
                    r.sample_rate,
                    r.bits,
                    r.mb_disc_id,
                ])?;
            }
            // Unreadable files stay out of the index (and out of the way).
            let mut del = tx.prepare("DELETE FROM tracks WHERE path = ?1")?;
            for p in &gone {
                del.execute([p])?;
            }
            // Sidecar lyrics may appear or vanish without the FLAC changing.
            let mut lyr = tx.prepare(
                "UPDATE tracks SET lyrics_file = ?2 WHERE path = ?1 AND lyrics_file IS NOT ?2",
            )?;
            for f in &found {
                let base = f.rel.rsplit_once('.').map_or(f.rel.as_str(), |(b, _)| b);
                let lf = ["lrc", "txt"]
                    .iter()
                    .map(|ext| format!("{base}.{ext}"))
                    .find(|p| all_files.contains(p));
                lyr.execute(params![f.rel, lf])?;
            }
        }
        rebuild_albums(&tx, &self.root, &all_files)?;
        // A song now in the index has its old first-seen time back. Keep
        // the others' (unreadable or not reachable right now, e.g. an
        // empty mount point) for a later scan.
        tx.execute(
            "DELETE FROM carried_first_seen WHERE path IN (SELECT path FROM tracks)",
            [],
        )?;
        tx.commit()?;

        report.albums = self
            .conn
            .query_row("SELECT COUNT(*) FROM albums", [], |r| r.get::<_, i64>(0))?
            .try_into()
            .unwrap_or(0);
        report.thumbnails_made = self.refresh_thumbnails()?;
        tracing::info!(?report, elapsed = ?started.elapsed(), "library scan finished");
        Ok(report)
    }

    /// Make missing or outdated grid thumbnails (several threads).
    fn refresh_thumbnails(&mut self) -> Result<usize, LibraryError> {
        let mut stmt = self.conn.prepare(
            "SELECT a.id, a.cover_source, a.cover_sig, a.thumb,
                    (SELECT t.path FROM tracks t WHERE t.album_key = a.key
                     ORDER BY t.disc_no, t.track_no LIMIT 1)
             FROM albums a",
        )?;
        type Job = (i64, Option<String>, String, Option<String>);
        let jobs: Vec<Job> = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                ))
            })?
            .filter_map(Result::ok)
            .filter(|(_, _, sig, thumb, _)| {
                thumb
                    .as_deref()
                    .is_none_or(|t| !Path::new(t).exists() || !t.contains(&covers::sig_hash(sig)))
            })
            .map(|(id, src, sig, _, first)| (id, src, sig, first))
            .collect();
        drop(stmt);
        if jobs.is_empty() {
            self.remove_unused_thumbnails()?;
            return Ok(0);
        }
        std::fs::create_dir_all(&self.thumbs).map_err(|source| LibraryError::Io {
            path: self.thumbs.clone(),
            source,
        })?;
        let results: Mutex<Vec<(i64, Option<String>)>> = Mutex::new(Vec::new());
        let next = AtomicUsize::new(0);
        let threads = std::thread::available_parallelism()
            .map_or(4, |n| n.get())
            .min(8);
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| {
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some((id, src, sig, first)) = jobs.get(i) else {
                            break;
                        };
                        let thumb = covers::make_thumbnail(
                            &self.root,
                            &self.thumbs,
                            src.as_deref(),
                            first.as_deref(),
                            sig,
                        );
                        if let Ok(mut r) = results.lock() {
                            r.push((*id, thumb.map(|p| p.to_string_lossy().into_owned())));
                        }
                    }
                });
            }
        });
        let results = results.into_inner().unwrap_or_default();
        let made = results.iter().filter(|(_, t)| t.is_some()).count();
        let tx = self.conn.transaction()?;
        {
            let mut upd = tx.prepare("UPDATE albums SET thumb = ?2 WHERE id = ?1")?;
            for (id, thumb) in &results {
                upd.execute(params![id, thumb])?;
            }
        }
        tx.commit()?;
        self.remove_unused_thumbnails()?;
        Ok(made)
    }

    /// Delete thumbnails no album uses any more (changed covers, removed
    /// albums). Only touches `*.jpg` files in the app's own thumbnail folder.
    fn remove_unused_thumbnails(&self) -> Result<(), LibraryError> {
        let Ok(entries) = std::fs::read_dir(&self.thumbs) else {
            return Ok(());
        };
        let mut stmt = self
            .conn
            .prepare("SELECT thumb FROM albums WHERE thumb IS NOT NULL")?;
        let used: HashSet<PathBuf> = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .filter_map(Result::ok)
            .map(PathBuf::from)
            .collect();
        for e in entries.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "jpg") && !used.contains(&p) {
                let _ = std::fs::remove_file(&p);
            }
        }
        Ok(())
    }

    fn abs(&self, rel: &str) -> PathBuf {
        let mut p = self.root.clone();
        for part in rel.split('/') {
            p.push(part);
        }
        p
    }

    fn album_from_row(&self, r: &rusqlite::Row<'_>) -> rusqlite::Result<AlbumRow> {
        let cover_source: Option<String> = r.get(8)?;
        Ok(AlbumRow {
            id: r.get(0)?,
            title: r.get(1)?,
            artist: r.get(2)?,
            year: r.get(3)?,
            genre: r.get(4)?,
            track_count: r.get(5)?,
            duration_ms: r.get::<_, i64>(6)?.try_into().unwrap_or(0),
            thumb: r.get::<_, Option<String>>(7)?.map(PathBuf::from),
            cover_file: cover_source
                .filter(|s| !s.ends_with(".flac"))
                .map(|s| self.abs(&s)),
        })
    }

    const ALBUM_COLUMNS: &'static str =
        "id, title, artist, year, genre, track_count, duration_ms, thumb, cover_source";

    /// Albums for the grid. `search` matches title or artist (any case).
    pub fn albums(&self, sort: AlbumSort, search: &str) -> Result<Vec<AlbumRow>, LibraryError> {
        let order = match sort {
            AlbumSort::Artist => "artist_sort COLLATE NOCASE, year, title COLLATE NOCASE",
            AlbumSort::Title => "title COLLATE NOCASE, artist_sort COLLATE NOCASE",
            AlbumSort::Year => "year IS NULL, year DESC, artist_sort COLLATE NOCASE",
            AlbumSort::RecentlyAdded => "added_at DESC, artist_sort COLLATE NOCASE",
        };
        let sql = format!(
            "SELECT {} FROM albums WHERE (?1 = '' OR title LIKE ?2 ESCAPE '\\' OR artist LIKE ?2 ESCAPE '\\') ORDER BY {order}",
            Self::ALBUM_COLUMNS
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![search, like(search)], |r| self.album_from_row(r))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// One album without its songs.
    pub fn album_row(&self, id: i64) -> Result<Option<AlbumRow>, LibraryError> {
        let sql = format!("SELECT {} FROM albums WHERE id = ?1", Self::ALBUM_COLUMNS);
        Ok(self
            .conn
            .query_row(&sql, [id], |r| self.album_from_row(r))
            .optional()?)
    }

    /// Songs by ID, in the order asked for; unknown IDs are left out.
    pub fn songs_by_id(&self, ids: &[i64]) -> Result<Vec<SongRow>, LibraryError> {
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            out.extend(self.songs_where("t.id = CAST(?1 AS INTEGER)", &id.to_string(), "t.id")?);
        }
        Ok(out)
    }

    /// Songs by file path, in the order asked for; files not in the index
    /// (or outside the music folder) are left out.
    pub fn songs_by_path(&self, paths: &[PathBuf]) -> Result<Vec<SongRow>, LibraryError> {
        let mut out = Vec::with_capacity(paths.len());
        for p in paths {
            if let Some(rel) = rel_string(&self.root, p) {
                out.extend(self.songs_where("t.path = ?1", &rel, "t.id")?);
            }
        }
        Ok(out)
    }

    pub fn album(&self, id: i64) -> Result<Option<(AlbumRow, Vec<SongRow>)>, LibraryError> {
        let sql = format!(
            "SELECT {}, key FROM albums WHERE id = ?1",
            Self::ALBUM_COLUMNS
        );
        let found = self
            .conn
            .query_row(&sql, [id], |r| {
                Ok((self.album_from_row(r)?, r.get::<_, String>(9)?))
            })
            .optional()?;
        let Some((album, key)) = found else {
            return Ok(None);
        };
        let songs = self.songs_where("t.album_key = ?1", &key, "t.disc_no, t.track_no, t.path")?;
        Ok(Some((album, songs)))
    }

    pub fn songs(&self, sort: SongSort, search: &str) -> Result<Vec<SongRow>, LibraryError> {
        let order = match sort {
            SongSort::Artist => {
                "t.artist_sort COLLATE NOCASE, t.album COLLATE NOCASE, t.disc_no, t.track_no"
            }
            SongSort::Title => "t.title COLLATE NOCASE, t.artist_sort COLLATE NOCASE",
            SongSort::Album => "t.album COLLATE NOCASE, t.disc_no, t.track_no",
            SongSort::Duration => "t.duration_ms, t.title COLLATE NOCASE",
        };
        let filter = if search.is_empty() {
            "?1 = ''"
        } else {
            "(t.title LIKE ?1 ESCAPE '\\' OR t.artist LIKE ?1 ESCAPE '\\' OR t.album LIKE ?1 ESCAPE '\\')"
        };
        let arg = if search.is_empty() {
            String::new()
        } else {
            like(search)
        };
        self.songs_where(filter, &arg, order)
    }

    fn songs_where(
        &self,
        filter: &str,
        arg: &str,
        order: &str,
    ) -> Result<Vec<SongRow>, LibraryError> {
        let sql = format!(
            "SELECT t.id, a.id, t.path, t.title, t.artist, t.album, t.disc_no, t.track_no,
                    t.duration_ms, t.lyrics_file, t.has_lyrics_tag, t.genre,
                    t.size, t.sample_rate, t.bits
             FROM tracks t JOIN albums a ON a.key = t.album_key
             WHERE {filter} ORDER BY {order}"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([arg], |r| {
            Ok(SongRow {
                id: r.get(0)?,
                album_id: r.get(1)?,
                path: self.abs(&r.get::<_, String>(2)?),
                title: r.get(3)?,
                artist: r.get(4)?,
                album: r.get(5)?,
                disc_no: r.get(6)?,
                track_no: r.get(7)?,
                duration_ms: r.get::<_, i64>(8)?.try_into().unwrap_or(0),
                lyrics_file: r.get::<_, Option<String>>(9)?.map(|p| self.abs(&p)),
                has_lyrics_tag: r.get(10)?,
                genre: r.get(11)?,
                size: r.get::<_, i64>(12)?.try_into().unwrap_or(0),
                sample_rate: r.get(13)?,
                bits: r.get(14)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Album artists with their album and track counts. `search` matches
    /// the name (any case).
    pub fn artists(&self, sort: ArtistSort, search: &str) -> Result<Vec<ArtistRow>, LibraryError> {
        let order = match sort {
            ArtistSort::Name => "MIN(artist_sort) COLLATE NOCASE",
            ArtistSort::MostAlbums => "COUNT(*) DESC, MIN(artist_sort) COLLATE NOCASE",
            ArtistSort::MostSongs => "SUM(track_count) DESC, MIN(artist_sort) COLLATE NOCASE",
        };
        let sql = format!(
            "SELECT artist, COUNT(*), SUM(track_count) FROM albums
             WHERE (?1 = '' OR artist LIKE ?2 ESCAPE '\\')
             GROUP BY artist COLLATE NOCASE ORDER BY {order}"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![search, like(search)], |r| {
            Ok(ArtistRow {
                name: r.get(0)?,
                album_count: r.get(1)?,
                track_count: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Albums by one album artist, oldest first.
    pub fn albums_by(&self, artist: &str) -> Result<Vec<AlbumRow>, LibraryError> {
        let sql = format!(
            "SELECT {} FROM albums WHERE artist = ?1 COLLATE NOCASE ORDER BY year, title COLLATE NOCASE",
            Self::ALBUM_COLUMNS
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([artist], |r| self.album_from_row(r))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn track_count(&self) -> Result<usize, LibraryError> {
        Ok(self
            .conn
            .query_row("SELECT COUNT(*) FROM tracks", [], |r| r.get::<_, i64>(0))?
            .try_into()
            .unwrap_or(0))
    }
}

/// `%term%` for LIKE, with `%`, `_` and `\` escaped.
fn like(term: &str) -> String {
    let mut s = String::from("%");
    for c in term.chars() {
        if matches!(c, '%' | '_' | '\\') {
            s.push('\\');
        }
        s.push(c);
    }
    s.push('%');
    s
}

/// All FLACs under `root` and the set of every file (relative paths).
fn walk(root: &Path) -> Result<(Vec<Found>, HashSet<String>), LibraryError> {
    let mut found = Vec::new();
    let mut all = HashSet::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(source) if dir == root => {
                return Err(LibraryError::Io { path: dir, source });
            }
            Err(e) => {
                tracing::warn!(dir = %dir.display(), error = %e, "skipping unreadable folder");
                continue;
            }
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Ok(ft) = entry.file_type() else { continue };
            let path = entry.path();
            if ft.is_dir() {
                // Hidden folders (and our staging area) are not music.
                if !name.starts_with('.') && !SKIPPED_DIRS.contains(&name.as_ref()) {
                    stack.push(path);
                }
                continue;
            }
            if !ft.is_file() || name.starts_with('.') {
                continue;
            }
            let Some(rel) = rel_string(root, &path) else {
                continue;
            };
            if name.to_ascii_lowercase().ends_with(".flac")
                && let Ok(meta) = entry.metadata()
            {
                found.push(Found {
                    rel: rel.clone(),
                    size: i64::try_from(meta.len()).unwrap_or(i64::MAX),
                    mtime: mtime_ms(&meta),
                });
            }
            all.insert(rel);
        }
    }
    found.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok((found, all))
}

/// Read tags of `files` on several threads; `None` for unreadable files.
fn read_all(
    root: &Path,
    files: &[&Found],
    all_files: &HashSet<String>,
    progress: &(dyn Fn(ScanProgress) + Sync),
) -> Vec<Option<TrackRecord>> {
    let total = files.len();
    let out: Vec<Mutex<Option<TrackRecord>>> = (0..total).map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(8);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(f) = files.get(i) else { break };
                    let mut path = root.to_path_buf();
                    for part in f.rel.split('/') {
                        path.push(part);
                    }
                    match sloppy_tags::read_file_info(&path) {
                        Ok(info) => {
                            if let Ok(mut slot) = out[i].lock() {
                                *slot = Some(record(f, info, all_files));
                            }
                        }
                        Err(e) => tracing::warn!(file = %path.display(), error = %e, "skipping unreadable file"),
                    }
                    let d = done.fetch_add(1, Ordering::Relaxed) + 1;
                    if d.is_multiple_of(100) || d == total {
                        progress(ScanProgress { done: d, total });
                    }
                }
            });
        }
    });
    out.into_iter()
        .map(|m| m.into_inner().unwrap_or(None))
        .collect()
}

/// Recompute album rows from tracks. Album IDs stay stable while the album's
/// key exists.
fn rebuild_albums(
    tx: &rusqlite::Transaction<'_>,
    root: &Path,
    all_files: &HashSet<String>,
) -> Result<(), LibraryError> {
    tx.execute(
        "DELETE FROM albums WHERE key NOT IN (SELECT DISTINCT album_key FROM tracks)",
        [],
    )?;
    let mut stmt = tx.prepare(
        "SELECT album_key,
                (SELECT album FROM tracks t2 WHERE t2.album_key = t.album_key ORDER BY disc_no, track_no LIMIT 1),
                (SELECT album_artist FROM tracks t2 WHERE t2.album_key = t.album_key ORDER BY disc_no, track_no LIMIT 1),
                (SELECT album_artist_sort FROM tracks t2 WHERE t2.album_key = t.album_key ORDER BY disc_no, track_no LIMIT 1),
                MIN(year),
                (SELECT genre FROM tracks t2 WHERE t2.album_key = t.album_key ORDER BY disc_no, track_no LIMIT 1),
                (SELECT path FROM tracks t2 WHERE t2.album_key = t.album_key ORDER BY disc_no, track_no LIMIT 1),
                COUNT(*), SUM(duration_ms), MIN(first_seen)
         FROM tracks t GROUP BY album_key",
    )?;
    type Row = (
        String,
        String,
        String,
        String,
        Option<i32>,
        String,
        String,
        i64,
        i64,
        i64,
    );
    let rows: Vec<Row> = stmt
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
            ))
        })?
        .collect::<Result<_, _>>()?;
    drop(stmt);

    // Which album keys live in each folder: a folder cover only belongs to
    // an album that has the folder to itself (loose singles share one).
    let mut keys_per_folder: HashMap<String, HashSet<String>> = HashMap::new();
    {
        let mut s = tx.prepare("SELECT path, album_key FROM tracks")?;
        let pairs = s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for p in pairs.flatten() {
            let folder =
                p.0.rsplit_once('/')
                    .map(|(d, _)| d.to_string())
                    .unwrap_or_default();
            keys_per_folder.entry(folder).or_default().insert(p.1);
        }
    }

    let mut upsert = tx.prepare(
        "INSERT INTO albums (key, title, artist, artist_sort, year, genre, folder, track_count,
             duration_ms, added_at, cover_source, cover_sig)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT(key) DO UPDATE SET title=excluded.title, artist=excluded.artist,
             artist_sort=excluded.artist_sort, year=excluded.year, genre=excluded.genre,
             folder=excluded.folder, track_count=excluded.track_count,
             duration_ms=excluded.duration_ms, added_at=MIN(albums.added_at, excluded.added_at),
             cover_source=excluded.cover_source, cover_sig=excluded.cover_sig",
    )?;
    let mut track_sig = tx.prepare("SELECT size, mtime FROM tracks WHERE path = ?1")?;
    for (key, title, artist, artist_sort, year, genre, first_path, count, duration, added) in rows {
        let folder = first_path
            .rsplit_once('/')
            .map(|(d, _)| d.to_string())
            .unwrap_or_default();
        let own_folder = keys_per_folder.get(&folder).is_some_and(|k| k.len() == 1);
        let cover_file = own_folder
            .then(|| {
                COVER_NAMES
                    .iter()
                    .map(|n| {
                        if folder.is_empty() {
                            n.to_string()
                        } else {
                            format!("{folder}/{n}")
                        }
                    })
                    .find(|p| all_files.contains(p))
            })
            .flatten();
        let (source, sig) = match cover_file {
            Some(c) => {
                let mut abs = root.to_path_buf();
                for part in c.split('/') {
                    abs.push(part);
                }
                let (size, mtime) = std::fs::metadata(&abs)
                    .map(|m| (m.len(), mtime_ms(&m)))
                    .unwrap_or((0, 0));
                (c.clone(), format!("file:{c}:{size}:{mtime}"))
            }
            None => {
                let (size, mtime): (i64, i64) =
                    track_sig.query_row([&first_path], |r| Ok((r.get(0)?, r.get(1)?)))?;
                (
                    first_path.clone(),
                    format!("embedded:{first_path}:{size}:{mtime}"),
                )
            }
        };
        upsert.execute(params![
            key,
            title,
            artist,
            artist_sort,
            year,
            genre,
            folder,
            count,
            duration,
            added,
            source,
            sig
        ])?;
    }
    Ok(())
}
