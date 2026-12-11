//! Fixing an album from the album view: lyrics for one song, a song's and
//! the album's names, another MusicBrainz release.
#![allow(clippy::unwrap_used)] // test code

mod common;

use std::time::Duration;

use common::{FakeRipper, MCR_RELEASE, Net, NoDrives, client, repo};
use sloppy_core::{CdDeps, CorePaths, ManualOutput};
use sloppy_core_api::{Command, CoverPick, Event};
use sloppy_settings::Settings;
use tokio::sync::mpsc;

async fn wait(rx: &mut mpsc::UnboundedReceiver<Event>, pred: impl Fn(&Event) -> bool) -> Event {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let e = rx.recv().await.unwrap();
            if pred(&e) {
                return e;
            }
        }
    })
    .await
    .expect("timed out")
}

fn tag(path: &std::path::Path, key: &str) -> Option<String> {
    sloppy_tags::read_vorbis(path)
        .unwrap()
        .into_iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
}

struct Album {
    _dir: tempfile::TempDir,
    core: sloppy_core::CoreHandle,
    rx: mpsc::UnboundedReceiver<Event>,
    song: std::path::PathBuf,
    song_id: i64,
    album_id: i64,
    net: Net,
}

/// One MCR song in a library; `disc_id`: tagged like this app's rips
/// (else like Picard's "Lookup", without a disc ID).
async fn album(disc_id: bool) -> Album {
    let dir = tempfile::tempdir().unwrap();
    let music = dir.path().join("Music");
    let album_dir = music.join("MCR/Album");
    std::fs::create_dir_all(&album_dir).unwrap();
    let song = album_dir.join("01 - Helena.flac");
    std::fs::copy(repo("tags/tests/fixtures/cyanrip-like.flac"), &song).unwrap();
    let t = |k: &str, v: &str| (k.to_string(), v.to_string());
    let mut tags = vec![
        t("TITLE", "Helena"),
        t("ARTIST", "My Chemical Romance"),
        t("ALBUMARTIST", "My Chemical Romance"),
        t("ALBUM", "Three Cheers for Sweet Revenge"),
        t("TRACKNUMBER", "1"),
    ];
    if disc_id {
        tags.push(t("MUSICBRAINZ_DISCID", "CcIn7Q4pv122cwPiqQxlcmga9.s-"));
    }
    sloppy_tags::retag_flac(&song, &tags, "SLCDORG").unwrap();

    let mut settings = Settings::default();
    settings.general.music_folder = Some(music.clone());
    settings.metadata.preferred_country = Some("DE".into());
    let net = Net::mcr();
    let net_kept = net.clone();
    // Cover Art Archive: the images first (same prefix as the listing).
    net.add(
        &format!("https://coverartarchive.org/release/{MCR_RELEASE}/1"),
        common::jpeg(),
    );
    net.add(
        &format!("https://coverartarchive.org/release/{MCR_RELEASE}/"),
        std::fs::read(repo("art/tests/fixtures/caa-release-9108adbb.json")).unwrap(),
    );
    net.add(
        "https://musicbrainz.org/ws/2/release?query=",
        std::fs::read(repo(
            "meta/tests/fixtures/musicbrainz/search-three-cheers.json",
        ))
        .unwrap(),
    );
    let (etx, mut rx) = mpsc::unbounded_channel();
    let (core, _join) = sloppy_core::spawn(
        &tokio::runtime::Handle::current(),
        settings,
        CorePaths {
            settings_file: dir.path().join("config/settings.toml"),
            library_db: dir.path().join("data/library.db"),
            thumbs: dir.path().join("data/thumbs"),
        },
        ManualOutput::default(),
        CdDeps {
            ripper: FakeRipper::mcr(),
            client: client(net),
            sensor: NoDrives,
            stuck_after: sloppy_core::STUCK_AFTER,
        },
        common::no_send(),
        move |e| {
            let _ = etx.send(e);
        },
    );
    wait(&mut rx, |e| matches!(e, Event::LibraryReady { .. })).await;
    core.send(Command::ListSongs {
        sort: Default::default(),
        search: String::new(),
    });
    let Event::Songs(songs) = wait(&mut rx, |e| matches!(e, Event::Songs(_))).await else {
        unreachable!()
    };
    Album {
        _dir: dir,
        core,
        rx,
        song,
        song_id: songs[0].id,
        album_id: songs[0].album_id,
        net: net_kept,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn fix_an_album_from_the_album_view() {
    let Album {
        _dir,
        core,
        mut rx,
        song,
        song_id,
        album_id,
        ..
    } = album(true).await;
    let notice = |e: &Event| matches!(e, Event::Notice(_));

    // Lyrics: LRCLIB's records are listed; the user picks one.
    core.send(Command::FindLyrics(song_id));
    let Event::LyricsChoices { choices, title, .. } =
        wait(&mut rx, |e| matches!(e, Event::LyricsChoices { .. })).await
    else {
        unreachable!()
    };
    assert_eq!(title, "Helena");
    let got = choices.iter().find(|c| c.id == 563_164).unwrap();
    assert!(got.synced && !got.in_use);
    assert!(got.preview.starts_with("First test line"), "{got:?}");
    core.send(Command::UseLyrics {
        song_id,
        lyrics_id: 563_164,
    });
    let Event::Notice(n) = wait(&mut rx, notice).await else {
        unreachable!()
    };
    assert_eq!(n, "Synced lyrics added to “Helena”.");
    assert!(song.with_extension("lrc").is_file());
    assert_eq!(
        tag(&song, "LYRICS"),
        None,
        "lyrics go beside the song by default, not inside it"
    );
    // Listed again: now marked as the one in use.
    core.send(Command::FindLyrics(song_id));
    let Event::LyricsChoices { choices, .. } =
        wait(&mut rx, |e| matches!(e, Event::LyricsChoices { .. })).await
    else {
        unreachable!()
    };
    assert!(choices.iter().any(|c| c.id == 563_164 && c.in_use));

    core.send(Command::EditSong {
        song_id,
        title: "Helena (So Long)".into(),
        artist: "MCR".into(),
        genre: "Emo".into(),
    });
    wait(&mut rx, notice).await;
    assert_eq!(tag(&song, "TITLE").as_deref(), Some("Helena (So Long)"));
    assert_eq!(tag(&song, "ARTIST").as_deref(), Some("MCR"));
    assert_eq!(tag(&song, "GENRE").as_deref(), Some("Emo"));

    core.send(Command::EditAlbum {
        album_id,
        title: "Three Cheers".into(),
        artist: "My Chemical Romance".into(),
        year: Some(2004),
        genre: "Rock".into(),
    });
    let Event::Notice(n) = wait(&mut rx, notice).await else {
        unreachable!()
    };
    assert_eq!(n, "The album's 1 songs were updated.");
    assert_eq!(tag(&song, "ALBUM").as_deref(), Some("Three Cheers"));
    assert_eq!(tag(&song, "DATE").as_deref(), Some("2004"));

    core.send(Command::AlbumReleases(album_id));
    let Event::AlbumReleases { choices, .. } =
        wait(&mut rx, |e| matches!(e, Event::AlbumReleases { .. })).await
    else {
        unreachable!()
    };
    assert_eq!(choices.len(), 5);
    core.send(Command::UseAlbumRelease {
        album_id,
        release_id: MCR_RELEASE.into(),
    });
    let Event::Notice(n) = wait(
        &mut rx,
        |e| matches!(e, Event::Notice(n) if n.contains("release")),
    )
    .await
    else {
        unreachable!()
    };
    assert!(n.starts_with("1 song now uses"), "{n}");
    assert_eq!(tag(&song, "TITLE").as_deref(), Some("Helena"));
    assert_eq!(
        tag(&song, "ALBUM").as_deref(),
        Some("Three Cheers for Sweet Revenge")
    );
    assert_eq!(
        tag(&song, "MUSICBRAINZ_ALBUMID").as_deref(),
        Some(MCR_RELEASE)
    );
    assert!(song.with_extension("lrc").is_file(), "lyrics are kept");
}

/// Picard's "Lookup" writes no disc ID: the releases are found by name.
#[tokio::test(flavor = "multi_thread")]
async fn change_release_without_a_disc_id() {
    let Album {
        _dir,
        core,
        mut rx,
        song,
        album_id,
        ..
    } = album(false).await;
    core.send(Command::AlbumReleases(album_id));
    let got = wait(&mut rx, |e| {
        matches!(e, Event::AlbumReleases { .. } | Event::Notice(_))
    })
    .await;
    let Event::AlbumReleases { choices, .. } = got else {
        panic!("no releases listed: {got:?}")
    };
    assert_eq!(choices.len(), 19, "every release MusicBrainz found");
    assert!(choices.iter().any(|c| c.release_id == MCR_RELEASE));
    core.send(Command::UseAlbumRelease {
        album_id,
        release_id: MCR_RELEASE.into(),
    });
    let Event::Notice(n) = wait(&mut rx, |e| matches!(e, Event::Notice(_))).await else {
        unreachable!()
    };
    assert!(n.starts_with("1 song now uses"), "{n}");
    assert_eq!(
        tag(&song, "MUSICBRAINZ_ALBUMID").as_deref(),
        Some(MCR_RELEASE)
    );
    assert_eq!(
        tag(&song, "MUSICBRAINZ_DISCID"),
        None,
        "no disc ID is made up"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn change_the_cover_from_the_album_view() {
    let Album {
        _dir,
        core,
        mut rx,
        song,
        album_id,
        ..
    } = album(true).await;
    // Tagged like a rip: the barcode for Apple, the release for the CAA.
    sloppy_tags::set_tags(
        &song,
        &[
            ("BARCODE".into(), "093624861522".into()),
            ("MUSICBRAINZ_ALBUMID".into(), MCR_RELEASE.into()),
        ],
    )
    .unwrap();
    wait(&mut rx, |e| matches!(e, Event::LibraryReady { .. })).await;

    core.send(Command::FindCovers(album_id));
    wait(&mut rx, |e| matches!(e, Event::Working(Some(_)))).await;
    let got = wait(&mut rx, |e| {
        matches!(e, Event::CoverChoices { .. } | Event::Notice(_))
    })
    .await;
    let Event::CoverChoices { choices, title, .. } = got else {
        panic!("no covers listed: {got:?}")
    };
    assert_eq!(title, "Three Cheers for Sweet Revenge");
    let sources: Vec<(&str, bool)> = choices
        .iter()
        .map(|c| (c.source.as_str(), c.best))
        .collect();
    assert_eq!(
        sources,
        [("Apple Music", true), ("Cover Art Archive", false)],
        "Apple's barcode match first (Apple first by default), then the CAA front"
    );
    assert!(choices.iter().all(|c| c.thumb.is_file()));
    wait(&mut rx, |e| matches!(e, Event::Working(None))).await;

    // Pick the Cover Art Archive's front.
    core.send(Command::UseCover {
        album_id,
        cover: CoverPick::Listed(choices[1].id),
    });
    let Event::Notice(n) = wait(&mut rx, |e| matches!(e, Event::Notice(_))).await else {
        unreachable!()
    };
    assert!(n.starts_with("The cover of"), "{n}");
    let dir = song.parent().unwrap().to_path_buf();
    let file = std::fs::read(dir.join("cover.jpg")).unwrap();
    assert_eq!(file, common::jpeg());
    assert_eq!(sloppy_tags::front_cover(&song).unwrap(), Some(file));
    wait(&mut rx, |e| matches!(e, Event::LibraryReady { .. })).await;

    // A picture of the user's own (PNG): replaces cover.jpg.
    let own = _dir.path().join("mine.png");
    image::RgbImage::from_pixel(40, 40, image::Rgb([200, 0, 0]))
        .save(&own)
        .unwrap();
    core.send(Command::UseCover {
        album_id,
        cover: CoverPick::File(own.clone()),
    });
    let Event::Notice(n) = wait(&mut rx, |e| matches!(e, Event::Notice(_))).await else {
        unreachable!()
    };
    assert!(n.starts_with("The cover of"), "{n}");
    let png = std::fs::read(&own).unwrap();
    assert_eq!(std::fs::read(dir.join("cover.png")).unwrap(), png);
    assert!(!dir.join("cover.jpg").exists(), "the old cover cannot win");
    assert_eq!(sloppy_tags::front_cover(&song).unwrap(), Some(png));

    // Not a picture: refused, nothing changed.
    let text = _dir.path().join("notes.png");
    std::fs::write(&text, "hello").unwrap();
    core.send(Command::UseCover {
        album_id,
        cover: CoverPick::File(text),
    });
    let Event::Notice(n) = wait(&mut rx, |e| matches!(e, Event::Notice(_))).await else {
        unreachable!()
    };
    assert!(n.contains("not a picture"), "{n}");
    assert!(dir.join("cover.png").is_file());
}

/// The album view's download button: the best-fitting lyrics are saved
/// without a picker, as a rip saves them.
#[tokio::test(flavor = "multi_thread")]
async fn download_lyrics_from_the_album_view() {
    let Album {
        _dir,
        core,
        mut rx,
        song,
        song_id,
        ..
    } = album(true).await;
    core.send(Command::DownloadLyrics(vec![song_id]));
    let Event::Notice(n) = wait(&mut rx, |e| matches!(e, Event::Notice(_))).await else {
        unreachable!()
    };
    let lrc = song.with_extension("lrc");
    let txt = song.with_extension("txt");
    assert!(
        n == "Lyrics added to “Helena”." && (lrc.is_file() || txt.is_file()),
        "{n}"
    );
}

/// The lyrics and cover windows' own search (found in testing: the lists did not
/// always have the right one).
#[tokio::test(flavor = "multi_thread")]
async fn search_lyrics_and_covers_with_own_words() {
    let Album {
        _dir,
        core,
        mut rx,
        song_id,
        album_id,
        net,
        ..
    } = album(true).await;
    net.add(
        "https://lrclib.net/api/search?q=helena",
        std::fs::read(repo("lyrics/tests/fixtures/search-helena.json")).unwrap(),
    );
    core.send(Command::SearchLyrics {
        song_id,
        query: "helena mcr".into(),
    });
    let Event::LyricsChoices { choices, .. } =
        wait(&mut rx, |e| matches!(e, Event::LyricsChoices { .. })).await
    else {
        unreachable!()
    };
    assert!(!choices.is_empty());
    let first = choices[0].id;
    core.send(Command::UseLyrics {
        song_id,
        lyrics_id: first,
    });
    let Event::Notice(n) = wait(&mut rx, |e| matches!(e, Event::Notice(_))).await else {
        unreachable!()
    };
    assert!(n.contains("added to “Helena”"), "{n}");

    // Nothing found: the window still gets an (empty) answer.
    core.send(Command::SearchLyrics {
        song_id,
        query: "zzzz nothing".into(),
    });
    let Event::LyricsChoices { choices, .. } =
        wait(&mut rx, |e| matches!(e, Event::LyricsChoices { .. })).await
    else {
        unreachable!()
    };
    assert!(choices.is_empty());

    net.add(
        "https://itunes.apple.com/search?term=sempiternal",
        std::fs::read(repo("art/tests/fixtures/itunes-search-bmth.json")).unwrap(),
    );
    net.add("https://is1-ssl.mzstatic.com/", common::jpeg());
    core.send(Command::SearchCovers {
        album_id,
        query: "sempiternal".into(),
    });
    let Event::CoverChoices { choices, .. } =
        wait(&mut rx, |e| matches!(e, Event::CoverChoices { .. })).await
    else {
        unreachable!()
    };
    assert!(!choices.is_empty());
    assert!(choices.iter().all(|c| c.source == "Apple Music" && !c.best));
}
