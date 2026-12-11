//! The library index on a small generated music folder.
#![allow(clippy::unwrap_used)] // test code

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sloppy_library::{AlbumSort, ArtistSort, Library, SongSort};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../tags/tests/fixtures")
        .join(name)
}

/// A FLAC at `music/rel` with the given tags.
fn track(music: &Path, rel: &str, tags: &[(&str, &str)]) -> PathBuf {
    let p = music.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::copy(fixture("cyanrip-like.flac"), &p).unwrap();
    let tags: Vec<(String, String)> = tags
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    sloppy_tags::retag_flac(&p, &tags, "SLCDORG").unwrap();
    p
}

fn album_tags<'a>(
    artist: &'a str,
    album: &'a str,
    title: &'a str,
    n: &'a str,
    date: &'a str,
) -> Vec<(&'a str, &'a str)> {
    vec![
        ("ALBUMARTIST", artist),
        ("ARTIST", artist),
        ("ALBUM", album),
        ("TITLE", title),
        ("TRACKNUMBER", n),
        ("DATE", date),
    ]
}

struct Setup {
    _dir: tempfile::TempDir,
    music: PathBuf,
    db: PathBuf,
    thumbs: PathBuf,
}

fn setup() -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let music = dir.path().join("Music");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&music).unwrap();
    Setup {
        db: data.join("library.db"),
        thumbs: data.join("thumbs"),
        music,
        _dir: dir,
    }
}

fn no_progress(_: sloppy_library::ScanProgress) {}

#[test]
fn scan_groups_sorts_and_finds() {
    let s = setup();
    let m = &s.music;
    track(
        m,
        "R.E.M/Out of Time/02 - Losing My Religion.flac",
        &album_tags(
            "R.E.M.",
            "Out of Time",
            "Losing My Religion",
            "2",
            "1991-03-12",
        ),
    );
    track(
        m,
        "R.E.M/Out of Time/01 - Radio Song.flac",
        &album_tags("R.E.M.", "Out of Time", "Radio Song", "1", "1991-03-12"),
    );
    std::fs::copy(fixture("tiny.png"), m.join("R.E.M/Out of Time/cover.png")).unwrap();
    std::fs::write(
        m.join("R.E.M/Out of Time/01 - Radio Song.lrc"),
        "[00:01.00] hi",
    )
    .unwrap();
    track(
        m,
        "ABBA/Arrival/01 - When I Kissed the Teacher.flac",
        &album_tags("ABBA", "Arrival", "When I Kissed the Teacher", "1", "1976"),
    );
    // Two loose singles in one artist folder: two albums, no shared cover.
    track(
        m,
        "Evanescence/Afterlife.flac",
        &album_tags("Evanescence", "Afterlife", "Afterlife", "1", "2025"),
    );
    track(
        m,
        "Evanescence/Bring Me to Life.flac",
        &album_tags(
            "Evanescence",
            "Bring Me to Life",
            "Bring Me to Life",
            "1",
            "2003",
        ),
    );
    std::fs::copy(fixture("tiny.png"), m.join("Evanescence/cover.png")).unwrap();
    // Not music, or not ours: ignored.
    std::fs::create_dir_all(m.join(".sloppy-staging/x/disc")).unwrap();
    std::fs::copy(
        fixture("cyanrip-like.flac"),
        m.join(".sloppy-staging/x/disc/1.flac"),
    )
    .unwrap();
    std::fs::write(m.join("ABBA/notes.flac"), b"not audio").unwrap();

    let mut lib = Library::open(&s.db, m, &s.thumbs).unwrap();
    let report = lib.scan(&no_progress).unwrap();
    assert_eq!(report.files, 6);
    assert_eq!(report.read, 5);
    assert_eq!(report.failed, 1);
    assert_eq!(report.albums, 4);

    let by_artist: Vec<String> = lib
        .albums(AlbumSort::Artist, "")
        .unwrap()
        .into_iter()
        .map(|a| a.title)
        .collect();
    assert_eq!(
        by_artist,
        ["Arrival", "Bring Me to Life", "Afterlife", "Out of Time"]
    );
    let by_year: Vec<Option<i32>> = lib
        .albums(AlbumSort::Year, "")
        .unwrap()
        .into_iter()
        .map(|a| a.year)
        .collect();
    assert_eq!(by_year, [Some(2025), Some(2003), Some(1991), Some(1976)]);
    let found = lib.albums(AlbumSort::Title, "r.e.m").unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(lib.albums(AlbumSort::Title, "100%").unwrap().len(), 0);

    let rem = &found[0];
    assert_eq!(rem.track_count, 2);
    assert!(rem.thumb.as_ref().unwrap().exists());
    assert!(rem.cover_file.as_ref().unwrap().ends_with("cover.png"));
    let (_, songs) = lib.album(rem.id).unwrap().unwrap();
    let titles: Vec<&str> = songs.iter().map(|s| s.title.as_str()).collect();
    assert_eq!(titles, ["Radio Song", "Losing My Religion"]);
    assert!(
        songs[0]
            .lyrics_file
            .as_ref()
            .unwrap()
            .ends_with("01 - Radio Song.lrc")
    );
    assert!(songs[1].lyrics_file.is_none());

    // The singles share a folder, so the folder cover is not theirs; they
    // have no embedded cover either.
    for a in lib.albums(AlbumSort::Title, "Evanescence").unwrap() {
        assert!(a.cover_file.is_none(), "{}", a.title);
        assert!(a.thumb.is_none(), "{}", a.title);
    }

    let artists = lib.artists(ArtistSort::Name, "").unwrap();
    let names: Vec<&str> = artists.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["ABBA", "Evanescence", "R.E.M."]);
    assert_eq!(artists[1].album_count, 2);
    let most: Vec<String> = lib
        .artists(ArtistSort::MostAlbums, "")
        .unwrap()
        .into_iter()
        .map(|a| a.name)
        .collect();
    assert_eq!(most[0], "Evanescence");
    let found = lib.artists(ArtistSort::Name, "r.e").unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].name, "R.E.M.");
    assert_eq!(lib.songs(SongSort::Title, "religion").unwrap().len(), 1);
}

#[test]
fn rescans_only_read_what_changed() {
    let s = setup();
    let m = &s.music;
    let a = track(m, "A/X/01.flac", &album_tags("A", "X", "One", "1", "2000"));
    track(m, "A/X/02.flac", &album_tags("A", "X", "Two", "2", "2000"));
    let mut lib = Library::open(&s.db, m, &s.thumbs).unwrap();
    lib.scan(&no_progress).unwrap();
    let id = lib.albums(AlbumSort::Artist, "").unwrap()[0].id;

    let r = lib.scan(&no_progress).unwrap();
    assert_eq!((r.read, r.unchanged, r.removed), (0, 2, 0));

    // Retag one file, remove the other, add a lyrics file.
    std::thread::sleep(Duration::from_millis(20));
    sloppy_tags::retag_flac(
        &a,
        &album_tags("A", "X", "One (Remastered)", "1", "2000")
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect::<Vec<_>>(),
        "SLCDORG",
    )
    .unwrap();
    std::fs::remove_file(m.join("A/X/02.flac")).unwrap();
    std::fs::write(m.join("A/X/01.txt"), "plain words").unwrap();
    let r = lib.scan(&no_progress).unwrap();
    assert_eq!((r.read, r.unchanged, r.removed), (1, 0, 1));
    let (album, songs) = lib.album(id).unwrap().unwrap();
    assert_eq!(album.id, id, "album IDs stay stable");
    assert_eq!(album.track_count, 1);
    assert_eq!(songs[0].title, "One (Remastered)");
    assert!(songs[0].lyrics_file.as_ref().unwrap().ends_with("01.txt"));

    // Everything gone: the album goes too.
    std::fs::remove_file(&a).unwrap();
    lib.scan(&no_progress).unwrap();
    assert!(lib.albums(AlbumSort::Artist, "").unwrap().is_empty());
}

/// M4 acceptance: 5,000 tracks scan in under 60 s and open in under 2 s.
/// Generates the library first (about a minute). Run with
/// `cargo test --release -p sloppy-library --test index -- --ignored --nocapture`.
/// A real library (6,093 tracks): `sloppy-cli scan` (see M4.md).
#[test]
#[ignore]
fn five_thousand_tracks() {
    let s = setup();
    let template = s.music.join("template.flac");
    std::fs::copy(fixture("cyanrip-like.flac"), &template).unwrap();
    for album in 0..400 {
        for t in 1..=13 {
            if album * 13 + t > 5000 {
                break;
            }
            let artist = format!("Artist {}", album / 3);
            let name = format!("Album {album}");
            let title = format!("Song {t}");
            let num = t.to_string();
            let rel = format!("{artist}/{name}/{t:02} - {title}.flac");
            let p = s.music.join(&rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::copy(&template, &p).unwrap();
            let tags: Vec<(String, String)> = album_tags(&artist, &name, &title, &num, "2001")
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            sloppy_tags::retag_flac(&p, &tags, "SLCDORG").unwrap();
        }
    }
    std::fs::remove_file(&template).unwrap();

    let t = Instant::now();
    let mut lib = Library::open(&s.db, &s.music, &s.thumbs).unwrap();
    let r = lib.scan(&no_progress).unwrap();
    let scan = t.elapsed();
    assert_eq!(r.read, 5000);
    drop(lib);

    let t = Instant::now();
    let lib = Library::open(&s.db, &s.music, &s.thumbs).unwrap();
    let albums = lib.albums(AlbumSort::Artist, "").unwrap();
    let songs = lib.songs(SongSort::Artist, "").unwrap();
    let open = t.elapsed();
    println!(
        "scan {scan:?}, open {open:?}, {} albums, {} songs",
        albums.len(),
        songs.len()
    );
    assert!(scan < Duration::from_secs(60));
    assert!(open < Duration::from_secs(2));
}

#[test]
fn the_watcher_calls_back_once_after_a_burst() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let s = setup();
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    let _w = sloppy_library::watch::watch_folder(&s.music, Duration::from_millis(300), move || {
        c.fetch_add(1, Ordering::SeqCst);
    })
    .unwrap();
    std::thread::sleep(Duration::from_millis(100));
    // Staging work alone: nothing.
    std::fs::create_dir_all(s.music.join(".sloppy-staging/x")).unwrap();
    std::fs::write(s.music.join(".sloppy-staging/x/1.flac"), b"x").unwrap();
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    // An album arriving: one call.
    for i in 0..5 {
        std::fs::create_dir_all(s.music.join("A/B")).unwrap();
        std::fs::write(s.music.join(format!("A/B/{i}.flac")), b"x").unwrap();
        std::thread::sleep(Duration::from_millis(50));
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while calls.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn unused_thumbnails_are_removed() {
    let s = setup();
    let m = &s.music;
    track(m, "A/X/01.flac", &album_tags("A", "X", "One", "1", "2000"));
    std::fs::copy(fixture("tiny.png"), m.join("A/X/cover.png")).unwrap();
    let mut lib = Library::open(&s.db, m, &s.thumbs).unwrap();
    lib.scan(&no_progress).unwrap();
    let first = lib.albums(AlbumSort::Artist, "").unwrap()[0]
        .thumb
        .clone()
        .unwrap();
    std::fs::write(s.thumbs.join("leftover.jpg"), b"old").unwrap();
    std::fs::write(s.thumbs.join("notes.txt"), b"not ours to judge").unwrap();
    // A new cover file: new thumbnail, the old one goes.
    std::thread::sleep(Duration::from_millis(20));
    std::fs::copy(fixture("tiny.png"), m.join("A/X/cover.jpg")).unwrap();
    lib.scan(&no_progress).unwrap();
    let second = lib.albums(AlbumSort::Artist, "").unwrap()[0]
        .thumb
        .clone()
        .unwrap();
    assert_ne!(first, second);
    assert!(second.exists());
    assert!(!first.exists());
    assert!(!s.thumbs.join("leftover.jpg").exists());
    assert!(s.thumbs.join("notes.txt").exists());
}

/// The CD screen asks which releases are already in the music folder.
#[test]
fn release_ids_of_the_albums_in_the_index() {
    let s = setup();
    assert!(
        sloppy_library::index::release_ids(&s.db)
            .unwrap()
            .is_empty()
    );
    let mut t = album_tags("Drowning Pool", "Sinner", "Bodies", "1", "2014");
    t.push(("MUSICBRAINZ_ALBUMID", "9fc8d4eb"));
    t.push(("MUSICBRAINZ_DISCID", "sl5gVw-"));
    t.push(("DISCNUMBER", "1"));
    track(
        &s.music,
        "Drowning Pool/Sinner/Disc 01/01 - Bodies.flac",
        &t,
    );
    track(
        &s.music,
        "Other/Album/01 - Song.flac",
        &album_tags("Other", "Album", "Song", "1", "2000"),
    );
    let mut lib = Library::open(&s.db, &s.music, &s.thumbs).unwrap();
    lib.scan(&no_progress).unwrap();
    assert_eq!(
        sloppy_library::index::release_ids(&s.db).unwrap(),
        vec!["9fc8d4eb".to_string()]
    );
    let found =
        sloppy_library::index::albums_with_discs(&s.db, &["other".into(), "sl5gVw-".into()])
            .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].title, "Sinner");
    assert_eq!(found[0].mb_album_id.as_deref(), Some("9fc8d4eb"));
    assert_eq!(found[0].disc_id, "sl5gVw-");
}

/// Two copies of one release in two folders are two albums; the "Disc 1"
/// and "Disc 2" folders of one album are one.
#[test]
fn copies_stay_apart_and_discs_stay_together() {
    let s = setup();
    let m = &s.music;
    let mb = |title: &'static str, n: &'static str, disc: &'static str| {
        let mut t = album_tags("My Chemical Romance", "Three Cheers", title, n, "2004");
        t.push(("MUSICBRAINZ_ALBUMID", "9108adbb"));
        t.push(("DISCNUMBER", disc));
        t
    };
    track(
        m,
        "ours/MCR/Three Cheers/01 - Helena.flac",
        &mb("Helena", "1", "1"),
    );
    track(
        m,
        "picard/MCR/Three Cheers/01 - Helena.flac",
        &mb("Helena", "1", "1"),
    );
    track(
        m,
        "Box/Big Album/Disc 1/01 - One.flac",
        &album_tags("A", "Big Album", "One", "1", "2000"),
    );
    track(
        m,
        "Box/Big Album/Disc 2/01 - Two.flac",
        &album_tags("A", "Big Album", "Two", "1", "2000"),
    );
    // Our own naming for discs with a subtitle: "Disc 01 - <subtitle>".
    let live = |title: &'static str, disc: &'static str| {
        let mut t = album_tags("B", "Live Album", title, "1", "2001");
        t.push(("MUSICBRAINZ_ALBUMID", "11112222"));
        t.push(("DISCNUMBER", disc));
        t
    };
    track(
        m,
        "B/Live Album/Disc 01/01 - Studio.flac",
        &live("Studio", "1"),
    );
    track(
        m,
        "B/Live Album/Disc 02 - Live/01 - Stage.flac",
        &live("Stage", "2"),
    );
    track(
        m,
        "B/Live Album/CD 3 (Bonus)/01 - Extra.flac",
        &live("Extra", "3"),
    );
    let mut lib = Library::open(&s.db, m, &s.thumbs).unwrap();
    lib.scan(&no_progress).unwrap();
    let albums = lib.albums(AlbumSort::Title, "").unwrap();
    let names: Vec<(&str, u32)> = albums
        .iter()
        .map(|a| (a.title.as_str(), a.track_count))
        .collect();
    assert_eq!(
        names,
        [
            ("Big Album", 2),
            ("Live Album", 3),
            ("Three Cheers", 1),
            ("Three Cheers", 1)
        ]
    );
}

/// A schema change rebuilds the index, but "Recently added" keeps each
/// song's first-seen time.
#[test]
fn rebuilding_keeps_when_songs_were_first_seen() {
    let s = setup();
    let m = &s.music;
    track(
        m,
        "A/Old/01.flac",
        &album_tags("A", "Old", "One", "1", "2000"),
    );
    track(
        m,
        "B/New/01.flac",
        &album_tags("B", "New", "Two", "1", "2000"),
    );
    {
        let mut lib = Library::open(&s.db, m, &s.thumbs).unwrap();
        lib.scan(&no_progress).unwrap();
    }
    // As if "Old" was added long ago and "New" later, by an older version.
    {
        let conn = rusqlite::Connection::open(&s.db).unwrap();
        conn.execute_batch(
            "UPDATE tracks SET first_seen = 1000 WHERE path LIKE 'A/%';
             UPDATE tracks SET first_seen = 2000 WHERE path LIKE 'B/%';
             PRAGMA user_version = 1;",
        )
        .unwrap();
    }
    let mut lib = Library::open(&s.db, m, &s.thumbs).unwrap();
    lib.scan(&no_progress).unwrap();
    let titles: Vec<String> = lib
        .albums(AlbumSort::RecentlyAdded, "")
        .unwrap()
        .into_iter()
        .map(|a| a.title)
        .collect();
    assert_eq!(titles, ["New", "Old"]);
    drop(lib);
    let conn = rusqlite::Connection::open(&s.db).unwrap();
    let seen: i64 = conn
        .query_row(
            "SELECT first_seen FROM tracks WHERE path = 'A/Old/01.flac'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(seen, 1000);
    let carried: i64 = conn
        .query_row("SELECT COUNT(*) FROM carried_first_seen", [], |r| r.get(0))
        .unwrap();
    assert_eq!(carried, 0);
}

/// A song that is away during the first scan after a rebuild (an unreadable
/// file, a mount that is not up yet) still gets its first-seen time back
/// when it returns.
#[test]
fn first_seen_survives_a_song_missing_from_the_first_scan() {
    let s = setup();
    let m = &s.music;
    track(
        m,
        "A/Old/01.flac",
        &album_tags("A", "Old", "One", "1", "2000"),
    );
    {
        let mut lib = Library::open(&s.db, m, &s.thumbs).unwrap();
        lib.scan(&no_progress).unwrap();
    }
    {
        let conn = rusqlite::Connection::open(&s.db).unwrap();
        conn.execute_batch("UPDATE tracks SET first_seen = 1000; PRAGMA user_version = 1;")
            .unwrap();
    }
    let away = s._dir.path().join("away");
    std::fs::rename(m.join("A"), &away).unwrap();
    let mut lib = Library::open(&s.db, m, &s.thumbs).unwrap();
    lib.scan(&no_progress).unwrap();
    std::fs::rename(&away, m.join("A")).unwrap();
    lib.scan(&no_progress).unwrap();
    drop(lib);
    let conn = rusqlite::Connection::open(&s.db).unwrap();
    let seen: i64 = conn
        .query_row(
            "SELECT first_seen FROM tracks WHERE path = 'A/Old/01.flac'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(seen, 1000);
}
