//! The core's library and player side, end to end with a stand-in sound
//! output: scan, list, play an album, follow its synced lyrics.
#![allow(clippy::unwrap_used)] // test code

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use sloppy_core::{CorePaths, ManualOutput};
use sloppy_core_api::{AlbumSort, Command, Event, PlaybackState};
use sloppy_settings::Settings;
use tokio::sync::mpsc;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../player/tests/fixtures")
        .join(name)
}

fn tags(title: &str, n: &str) -> Vec<(String, String)> {
    [
        ("ALBUMARTIST", "Test Band"),
        ("ARTIST", "Test Band"),
        ("ALBUM", "Gapless Test"),
        ("TITLE", title),
        ("TRACKNUMBER", n),
        ("DATE", "2024"),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect()
}

async fn wait_for(rx: &mut mpsc::UnboundedReceiver<Event>, want: impl Fn(&Event) -> bool) -> Event {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let e = rx.recv().await.unwrap();
            if want(&e) {
                return e;
            }
        }
    })
    .await
    .expect("event never came")
}

#[tokio::test(flavor = "multi_thread")]
async fn scan_list_play_and_lyrics() {
    let dir = tempfile::tempdir().unwrap();
    let album = dir.path().join("Music/Test Band/Gapless Test");
    std::fs::create_dir_all(&album).unwrap();
    for (i, (file, title)) in [("gapless-1.flac", "First"), ("gapless-2.flac", "Second")]
        .iter()
        .enumerate()
    {
        let p = album.join(format!("0{} - {title}.flac", i + 1));
        std::fs::copy(fixture(file), &p).unwrap();
        sloppy_tags::retag_flac(&p, &tags(title, &(i + 1).to_string()), "SLCDORG").unwrap();
    }
    std::fs::write(
        album.join("01 - First.lrc"),
        "[00:00.00]one\n[00:00.10]two\n",
    )
    .unwrap();

    let mut settings = Settings::default();
    settings.general.music_folder = Some(dir.path().join("Music"));
    let paths = CorePaths {
        settings_file: dir.path().join("config/settings.toml"),
        library_db: dir.path().join("data/library.db"),
        thumbs: dir.path().join("data/thumbs"),
    };
    let (etx, mut erx) = mpsc::unbounded_channel();
    let output = ManualOutput::default();
    let (core, join) = sloppy_core::spawn(
        &tokio::runtime::Handle::current(),
        settings,
        paths,
        output.clone(),
        common::no_cd(),
        common::no_send(),
        move |e| {
            let _ = etx.send(e);
        },
    );

    let ready = wait_for(&mut erx, |e| matches!(e, Event::LibraryReady { .. })).await;
    assert_eq!(
        ready,
        Event::LibraryReady {
            albums: 1,
            tracks: 2
        }
    );

    core.send(Command::ListAlbums {
        sort: AlbumSort::Artist,
        search: String::new(),
    });
    let Event::Albums(albums) = wait_for(&mut erx, |e| matches!(e, Event::Albums(_))).await else {
        unreachable!()
    };
    assert_eq!(albums.len(), 1);
    assert_eq!(albums[0].track_count, 2);

    core.send(Command::PlayAlbum {
        album_id: albums[0].id,
        start: 0,
        shuffle: false,
    });
    // "Playing" and the lyrics come in either order.
    let (mut now, mut lyrics) = (None, None);
    while now.is_none() || lyrics.is_none() {
        match wait_for(&mut erx, |_| true).await {
            Event::NowPlaying(n) if n.state == PlaybackState::Playing => now = Some(n),
            Event::Lyrics { lines, synced } if !lines.is_empty() => lyrics = Some((lines, synced)),
            _ => {}
        }
    }
    let now = now.unwrap();
    assert_eq!(now.song.unwrap().title, "First");
    assert_eq!(now.queue_len, 2);
    assert_eq!(now.volume, 80);
    assert_eq!(
        lyrics,
        Some((vec!["one".to_string(), "two".to_string()], true))
    );

    // Let the "sound card" take audio; the lyric line follows the position.
    let pull = output.clone();
    let puller = std::thread::spawn(move || {
        for _ in 0..40 {
            if let Some(src) = pull.source.lock().unwrap().as_mut() {
                for _ in 0..1024 {
                    src.next();
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    });
    wait_for(&mut erx, |e| *e == Event::LyricLine(Some(1))).await;
    let second = wait_for(&mut erx, |e| {
        matches!(e, Event::NowPlaying(n) if n.song.as_ref().is_some_and(|s| s.title == "Second"))
    })
    .await;
    assert!(matches!(second, Event::NowPlaying(n) if n.queue_index == Some(1)));
    puller.join().unwrap();

    core.send(Command::Shutdown);
    join.await.unwrap();
}
