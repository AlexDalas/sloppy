//! Moving albums into a music folder (temporary folders only).
#![allow(clippy::unwrap_used)] // test code

use std::path::{Path, PathBuf};

use sloppy_library::cue::CueNames;
use sloppy_library::{AlbumMove, MoveError, PlannedFile, move_album};

/// A staging folder like cyanrip leaves it: `<music>/.staging/x/disc/…`.
fn staging(music: &Path, tracks: u32) -> (PathBuf, AlbumMove) {
    let disc = music.join(".staging/rip-1/disc");
    std::fs::create_dir_all(&disc).unwrap();
    let mut plan = AlbumMove::default();
    let mut cue = String::from("TITLE \"Unknown disc\"\n");
    for n in 1..=tracks {
        let f = disc.join(format!("{n:02}.flac"));
        std::fs::write(&f, format!("audio {n}")).unwrap();
        plan.tracks.push(PlannedFile {
            from: f,
            to: PathBuf::from(format!("Artist/Album/{n:02} - Song {n}.flac")),
        });
        cue.push_str(&format!(
            "FILE \"{n:02}.flac\" WAVE\n  TRACK {n:02} AUDIO\n    TITLE \"Unknown track\"\n    INDEX 01 00:00:00\n"
        ));
    }
    std::fs::write(disc.join("cover.jpg"), "jpeg").unwrap();
    plan.extras.push(PlannedFile {
        from: disc.join("cover.jpg"),
        to: PathBuf::from("Artist/Album/cover.jpg"),
    });
    std::fs::write(disc.join("01.lrc"), "[00:01.00] hi").unwrap();
    plan.extras.push(PlannedFile {
        from: disc.join("01.lrc"),
        to: PathBuf::from("Artist/Album/01 - Song 1.lrc"),
    });
    std::fs::write(disc.join("rip.log"), "log").unwrap();
    std::fs::write(disc.join("rip.cue"), cue).unwrap();
    plan.log = Some(disc.join("rip.log"));
    let mut names = CueNames {
        album: Some("Album".into()),
        ..CueNames::default()
    };
    for n in 1..=tracks {
        names
            .files
            .insert(format!("{n:02}.flac"), format!("{n:02} - Song {n}.flac"));
        names
            .tracks
            .insert(n, (format!("Song {n}"), "Artist".into()));
    }
    plan.cue = Some((disc.join("rip.cue"), names));
    plan.staging_dir = Some(disc.clone());
    (disc, plan)
}

fn files_under(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push(
                    p.strip_prefix(dir)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
    }
    out.sort();
    out
}

#[test]
fn moves_tracks_log_and_cue_into_the_album_folder() {
    let music = tempfile::tempdir().unwrap();
    let (disc, plan) = staging(music.path(), 3);
    let moved = move_album(music.path(), &plan).unwrap();

    assert_eq!(
        files_under(&music.path().join("Artist")),
        [
            "Album/01 - Song 1.flac",
            "Album/01 - Song 1.lrc",
            "Album/02 - Song 2.flac",
            "Album/03 - Song 3.flac",
            "Album/cover.jpg",
            "Album/rip.cue",
            "Album/rip.log",
        ]
    );
    assert_eq!(moved.tracks.len(), 3);
    assert_eq!(
        std::fs::read_to_string(&moved.tracks[1]).unwrap(),
        "audio 2"
    );
    let cue = std::fs::read_to_string(moved.cue.unwrap()).unwrap();
    assert!(cue.contains("FILE \"02 - Song 2.flac\" WAVE"), "{cue}");
    assert!(cue.contains("TITLE \"Song 2\""), "{cue}");
    assert!(cue.starts_with("TITLE \"Album\""), "{cue}");
    // The emptied staging folder is gone.
    assert!(!disc.exists());
}

#[test]
fn an_existing_album_is_never_overwritten() {
    let music = tempfile::tempdir().unwrap();
    let (disc, plan) = staging(music.path(), 3);
    let existing = music.path().join("Artist/Album/02 - Song 2.flac");
    std::fs::create_dir_all(existing.parent().unwrap()).unwrap();
    std::fs::write(&existing, "the user's own file").unwrap();

    let err = move_album(music.path(), &plan).unwrap_err();
    assert!(
        matches!(err, MoveError::AlreadyExists(ref p) if p == &existing),
        "{err:?}"
    );
    // Nothing moved, nothing changed.
    assert_eq!(
        std::fs::read_to_string(&existing).unwrap(),
        "the user's own file"
    );
    assert_eq!(
        files_under(&music.path().join("Artist")),
        ["Album/02 - Song 2.flac"]
    );
    assert_eq!(files_under(&disc).len(), 7);
}

#[test]
fn names_that_clash_are_refused() {
    let music = tempfile::tempdir().unwrap();
    let (_, mut plan) = staging(music.path(), 2);
    plan.tracks[1].to = PathBuf::from("Artist/Album/01 - SONG 1.flac");
    assert!(matches!(
        move_album(music.path(), &plan),
        Err(MoveError::SameName(_))
    ));
}

#[test]
fn paths_cannot_leave_the_music_folder() {
    let music = tempfile::tempdir().unwrap();
    let (_, mut plan) = staging(music.path(), 1);
    for bad in ["../escape.flac", "/etc/x.flac", ""] {
        plan.tracks[0].to = PathBuf::from(bad);
        assert!(
            matches!(
                move_album(music.path(), &plan),
                Err(MoveError::OutsideLibrary(_))
            ),
            "{bad}"
        );
    }
}

#[test]
fn a_failure_halfway_puts_everything_back() {
    let music = tempfile::tempdir().unwrap();
    let (disc, mut plan) = staging(music.path(), 3);
    // Track 3's source is missing, so the third move fails after two succeed.
    std::fs::remove_file(&plan.tracks[2].from).unwrap();
    plan.tracks[2].from = disc.join("03.flac");

    let err = move_album(music.path(), &plan).unwrap_err();
    assert!(matches!(err, MoveError::Io { .. }), "{err:?}");
    // Tracks 1 and 2 are back in staging; no album folder was left behind.
    assert!(disc.join("01.flac").exists());
    assert!(disc.join("02.flac").exists());
    assert!(!music.path().join("Artist").exists());
}
