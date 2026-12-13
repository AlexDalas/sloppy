//! The CD screen end to end, with a fake drive, fake cyanrip and recorded
//! MusicBrainz, Apple and LRCLIB answers.
#![allow(clippy::unwrap_used)] // test code

mod common;

use common::{FakeRipper, MCR_RELEASE, Net, Running, start, start_drives, start_stuck};
use sloppy_core_api::{CdAnswer, CdQuestion, CdStage, Command, CoverPick, Event, TrackState};
use sloppy_rip::{Tray, Verification};

const ALBUM: &str = "My Chemical Romance/Three Cheers for Sweet Revenge";

#[tokio::test(flavor = "multi_thread")]
async fn best_fit_is_chosen_without_asking() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = start(dir.path(), Net::mcr(), FakeRipper::mcr(), None);
    let v = r
        .wait_cd("the album", |v| {
            v.stage == CdStage::Ready && v.chosen_release.is_some()
        })
        .await;
    assert_eq!(v.choices.len(), 5, "the others stay available");
    assert_eq!(
        v.chosen_release.as_deref(),
        Some(v.choices[0].release_id.as_str())
    );
    assert_eq!(v.tracks[0].title, "Helena");
    assert_eq!(v.already, None, "nothing of it in the music folder");
}

/// Wait for the disc, choose the US release in the picker.
async fn choose_mcr(r: &mut Running) {
    let v = r
        .wait_cd("the release picker", |v| {
            v.stage == CdStage::Ready && !v.choices.is_empty()
        })
        .await;
    assert_eq!(v.drives.len(), 1);
    assert_eq!(v.tracks.len(), 13);
    assert!(v.tracks.iter().all(|t| t.selected));
    assert!(v.can_rip());
    assert!(v.choices.iter().any(|c| c.release_id == MCR_RELEASE));
    let us = v
        .choices
        .iter()
        .find(|c| c.release_id == MCR_RELEASE)
        .unwrap();
    assert_eq!(us.track_count, 13);
    assert_eq!(us.year, Some(2004));
    r.core.send(Command::ChooseRelease(MCR_RELEASE.into()));
    let v = r
        .wait_cd("the chosen album", |v| {
            v.chosen_release.as_deref() == Some(MCR_RELEASE)
                && v.album
                    .as_ref()
                    .is_some_and(|a| a.title == "Three Cheers for Sweet Revenge")
        })
        .await;
    assert_eq!(v.tracks[0].title, "Helena");
}

fn no_staging_left(r: &Running) {
    let staging = r.music.join(".sloppy-staging");
    let left: Vec<_> = std::fs::read_dir(&staging)
        .map(|d| d.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    assert!(left.is_empty(), "left in staging: {left:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn rip_a_cd_into_the_library() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = start(dir.path(), Net::mcr(), FakeRipper::mcr(), None);
    choose_mcr(&mut r).await;

    // One track unticked is not ripped.
    r.core.send(Command::SelectCdTrack {
        track: 13,
        selected: false,
    });
    r.core.send(Command::RipCd);
    r.wait_cd("progress", |v| {
        v.stage == CdStage::Ripping
            && v.tracks
                .iter()
                .any(|t| matches!(t.state, TrackState::Ripping(_)))
    })
    .await;
    let v = r.wait_cd("the summary", |v| v.stage == CdStage::Done).await;
    let summary = v.summary.unwrap();
    assert!(
        summary.starts_with("12 tracks ripped, 12 verified, lyrics for 1."),
        "{summary}"
    );
    assert_eq!(v.tracks[0].state, TrackState::Verified);
    assert_eq!(v.tracks[12].state, TrackState::Idle);
    assert_eq!(
        r.ripper.state.lock().unwrap().rips,
        [(1..=12).collect::<Vec<u32>>()]
    );

    let album = r.music.join(ALBUM);
    assert!(album.join("01 - Helena.flac").is_file());
    assert!(album.join("01 - Helena.lrc").is_file());
    assert!(album.join("cover.jpg").is_file());
    assert!(album.join("rip.log").is_file());
    assert!(
        !album
            .join("13 - Vampires Will Never Hurt You.flac")
            .exists()
    );
    no_staging_left(&r);
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_a_rip_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let ripper = FakeRipper::mcr();
    ripper.state.lock().unwrap().hold = true;
    let mut r = start(dir.path(), Net::mcr(), ripper, None);
    choose_mcr(&mut r).await;
    r.core.send(Command::RipCd);
    r.wait_cd("ripping", |v| v.stage == CdStage::Ripping).await;
    r.core.send(Command::StopRip);
    let v = r
        .wait_cd("stopped", |v| {
            v.stage == CdStage::Ready && v.status.contains("stopped")
        })
        .await;
    assert!(v.tracks.iter().all(|t| t.state == TrackState::Idle));
    no_staging_left(&r);
    assert!(!r.music.join("My Chemical Romance").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn offline_rip_waits_and_is_filed_after_reconnect() {
    let dir = tempfile::tempdir().unwrap();
    let net = Net::mcr();
    net.set_offline(true);
    let mut r = start(dir.path(), net, FakeRipper::mcr(), None);
    let v = r
        .wait_cd("ready offline", |v| {
            v.stage == CdStage::Ready && v.status.contains("No internet")
        })
        .await;
    assert!(v.can_rip());
    // Not "Unknown Album": it is looked up again by itself.
    assert_eq!(v.album.unwrap().title, "Looking up the album...");
    assert!(!v.ask_names);
    r.core.send(Command::RipCd);
    let v = r.wait_cd("kept safe", |v| v.stage == CdStage::Done).await;
    assert!(v.summary.unwrap().contains("kept safe"));
    assert_eq!(v.waiting.len(), 1);
    assert_eq!(v.waiting[0].tracks, 13);
    let id = v.waiting[0].id.clone();
    // The FLACs are there and playable; nothing is in the library yet.
    let kept = r.music.join(".sloppy-staging").join(&id);
    assert!(kept.join("waiting").is_file());
    assert!(kept.join("disc/01.flac").is_file());
    assert!(sloppy_tags::duration_ms(&kept.join("disc/01.flac")).is_ok());
    assert!(!r.music.join("My Chemical Romance").exists());

    // Network back: the best fit is filed without asking.
    r.net.set_offline(false);
    r.core.send(Command::RetryWaiting);
    r.wait_cd("filed", |v| v.waiting.is_empty()).await;
    let _ = id;
    // Tagged as fully as a rip that knew its album from the start.
    let album = r.music.join(ALBUM);
    let f = album.join("01 - Helena.flac");
    let tags = sloppy_tags::read_vorbis(&f).unwrap();
    let has = |k: &str, v: &str| tags.iter().any(|(tk, tv)| tk == k && tv == v);
    assert!(has("TITLE", "Helena"), "{tags:?}");
    assert!(has("ALBUM", "Three Cheers for Sweet Revenge"), "{tags:?}");
    assert!(has("ARTIST", "My Chemical Romance"), "{tags:?}");
    assert!(has("MUSICBRAINZ_ALBUMID", MCR_RELEASE), "{tags:?}");
    assert!(
        tags.iter().any(|(k, _)| k == "REPLAYGAIN_ALBUM_GAIN"),
        "{tags:?}"
    );
    assert!(album.join("01 - Helena.lrc").is_file());
    assert!(album.join("cover.jpg").is_file());
    no_staging_left(&r);
}

/// MusicBrainz answering 503 is "busy", not "no internet" or "unknown".
#[tokio::test(flavor = "multi_thread")]
async fn busy_musicbrainz_is_not_an_unknown_album() {
    let dir = tempfile::tempdir().unwrap();
    let net = Net::mcr();
    net.set_busy(true);
    let mut r = start(dir.path(), net, FakeRipper::mcr(), None);
    let v = r
        .wait_cd("ready while busy", |v| {
            v.stage == CdStage::Ready && v.status.contains("MusicBrainz is busy")
        })
        .await;
    assert!(v.can_rip());
    assert!(!v.ask_names);
    assert_eq!(v.album.unwrap().title, "Looking up the album...");
    assert_eq!(v.drives[0].album, "Looking up the album...");
}

/// A kept rip with a damaged track (an older version could leave an empty
/// file) says so, is not tried again, and goes when the user removes it.
#[tokio::test(flavor = "multi_thread")]
async fn damaged_waiting_rip_is_explained_and_can_be_removed() {
    let dir = tempfile::tempdir().unwrap();
    let net = Net::mcr();
    net.set_offline(true);
    let mut r = start(dir.path(), net, FakeRipper::mcr(), None);
    r.wait_cd("ready offline", |v| {
        v.stage == CdStage::Ready && v.status.contains("No internet")
    })
    .await;
    r.core.send(Command::RipCd);
    let v = r.wait_cd("kept safe", |v| v.waiting.len() == 1).await;
    let id = v.waiting[0].id.clone();
    let kept = r.music.join(".sloppy-staging").join(&id);
    std::fs::write(kept.join("disc/01.flac"), b"").unwrap();

    r.net.set_offline(false);
    r.core.send(Command::RetryWaiting);
    let v = r
        .wait_cd("explained", |v| {
            v.waiting
                .first()
                .is_some_and(|w| w.status.contains("damaged"))
        })
        .await;
    assert_eq!(
        v.waiting[0].status,
        "Track 1 of this rip is damaged, so it can't be added to your music. Put the CD in and rip it again, then remove this rip."
    );
    assert!(!r.music.join(ALBUM).exists());

    r.core.send(Command::RemoveWaiting(id));
    r.wait_cd("removed", |v| v.waiting.is_empty()).await;
    assert!(!kept.exists());
    assert!(!r.music.join(ALBUM).exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn waiting_album_with_a_clear_match_files_itself() {
    let dir = tempfile::tempdir().unwrap();
    let net = Net::mcr();
    net.set_offline(true);
    let mut r = start(dir.path(), net, FakeRipper::mcr(), None);
    r.wait_cd("ready offline", |v| {
        v.stage == CdStage::Ready && v.status.contains("No internet")
    })
    .await;
    r.core.send(Command::RipCd);
    r.wait_cd("kept safe", |v| v.waiting.len() == 1).await;
    // Only the US release is on the "network" now: one clear match.
    r.net.clear();
    for (prefix, file) in [
        (
            "https://musicbrainz.org/ws/2/discid/",
            "core/tests/fixtures/discid-mcr-us-only.json",
        ),
        (
            "https://musicbrainz.org/ws/2/release/",
            "meta/tests/fixtures/musicbrainz/release-9108adbb-b065-408b-9f59-c1af1f4a241a.json",
        ),
    ] {
        r.net.add(prefix, common::read(file));
    }
    r.net.set_offline(false);
    r.core.send(Command::RetryWaiting);
    r.wait_cd("filed on its own", |v| v.waiting.is_empty())
        .await;
    assert!(r.music.join(ALBUM).join("01 - Helena.flac").is_file());
    no_staging_left(&r);
}

#[tokio::test(flavor = "multi_thread")]
async fn possible_errors_can_be_ripped_again() {
    let dir = tempfile::tempdir().unwrap();
    let ripper = FakeRipper::mcr();
    ripper
        .state
        .lock()
        .unwrap()
        .first_verdicts
        .insert(2, Verification::NotMatched);
    // The setting reads without paranoia; "read again" is the most careful.
    let mut settings = sloppy_settings::Settings::default();
    settings.ripping.paranoia = 0;
    settings.ripping.fast_first = false;
    let mut r = start(dir.path(), Net::mcr(), ripper, Some(settings));
    choose_mcr(&mut r).await;
    r.core.send(Command::RipCd);
    let v = r.wait_cd("the question", |v| v.question.is_some()).await;
    assert_eq!(
        v.question,
        Some(CdQuestion::PossibleErrors {
            tracks: vec![2],
            same_twice: Vec::new()
        })
    );
    assert_eq!(v.tracks[1].state, TrackState::PossibleErrors);
    r.core.send(Command::Answer(CdAnswer::RipAgain));
    let v = r.wait_cd("done", |v| v.stage == CdStage::Done).await;
    assert_eq!(v.tracks[1].state, TrackState::Verified);
    assert_eq!(r.ripper.state.lock().unwrap().rips, [vec![], vec![2]]);
    let paranoia: Vec<u8> = r
        .ripper
        .state
        .lock()
        .unwrap()
        .modes
        .iter()
        .map(|m| m.0)
        .collect();
    assert_eq!(paranoia, [0, 3]);
    assert!(v.summary.unwrap().contains("13 verified"));
    assert!(
        r.music
            .join(ALBUM)
            .join("02 - Give ’Em Hell, Kid.flac")
            .is_file()
    );
    no_staging_left(&r);
}

/// A path as the app shows it: with `\\` between folders on Windows.
fn native(path: &str) -> String {
    path.replace('/', std::path::MAIN_SEPARATOR_STR)
}

#[tokio::test(flavor = "multi_thread")]
async fn album_already_there_skip_keeps_the_old_one() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = start(dir.path(), Net::mcr(), FakeRipper::mcr(), None);
    let old = r.music.join(ALBUM).join("01 - Helena.flac");
    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    std::fs::write(&old, b"old rip").unwrap();
    choose_mcr(&mut r).await;
    // Said before ripping (the window asks when Rip is pressed).
    let v = r.wait_cd("the warning", |v| v.already.is_some()).await;
    assert_eq!(
        v.already.unwrap().text,
        format!(
            "1 of these 13 songs is already in your music ({}). If you rip it anyway, \
             you will be asked at the end whether to replace what is there or keep it.",
            native(ALBUM)
        )
    );
    // Untick that song: nothing of what is ripped is there, but its
    // folder is.
    r.core.send(Command::SelectCdTrack {
        track: 1,
        selected: false,
    });
    let v = r
        .wait_cd("the folder warning", |v| {
            v.already
                .as_ref()
                .is_some_and(|a| a.text.starts_with("A folder for this album"))
        })
        .await;
    assert!(
        v.already
            .unwrap()
            .text
            .contains("nothing in it is replaced")
    );
    r.core.send(Command::SelectCdTrack {
        track: 1,
        selected: true,
    });
    r.core.send(Command::RipCd);
    let v = r.wait_cd("the question", |v| v.question.is_some()).await;
    assert_eq!(v.already, None, "the question takes over");
    assert_eq!(
        v.question,
        Some(CdQuestion::AlreadyInLibrary {
            folder: ALBUM.into()
        })
    );
    r.core.send(Command::Answer(CdAnswer::Skip));
    let v = r.wait_cd("done", |v| v.stage == CdStage::Done).await;
    assert!(v.summary.unwrap().starts_with("Not added"));
    assert_eq!(std::fs::read(&old).unwrap(), b"old rip");
    no_staging_left(&r);
}

/// The same CD again after it was filed: found by its disc ID in the
/// library, so the warning can open the album.
#[tokio::test(flavor = "multi_thread")]
async fn the_same_cd_again_is_found_in_the_library() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = start(dir.path(), Net::mcr(), FakeRipper::mcr(), None);
    r.wait_cd("the album", |v| {
        v.stage == CdStage::Ready && v.chosen_release.is_some()
    })
    .await;
    r.core.send(Command::RipCd);
    r.wait_cd("filed", |v| v.stage == CdStage::Done).await;
    // The library has noticed it.
    loop {
        r.core.send(Command::ListSongs {
            sort: Default::default(),
            search: String::new(),
        });
        let songs = loop {
            if let Some(Event::Songs(s)) = r.events.recv().await {
                break s;
            }
        };
        if songs.len() == 13 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    r.core.send(Command::EjectCd);
    while r.drives.ejected.lock().unwrap().is_empty() {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    // Put back in.
    *r.drives.key.lock().unwrap() = Some(7);
    let v = r
        .wait_cd("the warning", |v| {
            v.stage == CdStage::Ready
                && v.chosen_release.is_some()
                && v.already.as_ref().is_some_and(|a| a.album_id.is_some())
        })
        .await;
    assert!(
        v.already
            .unwrap()
            .text
            .starts_with("This album is already in your music"),
        "the songs' names come first"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn album_already_there_replace_puts_the_new_one_in() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = start(dir.path(), Net::mcr(), FakeRipper::mcr(), None);
    let album = r.music.join(ALBUM);
    std::fs::create_dir_all(&album).unwrap();
    std::fs::write(album.join("01 - Helena.flac"), b"old rip").unwrap();
    std::fs::write(album.join("cover.jpg"), b"old cover").unwrap();
    choose_mcr(&mut r).await;
    r.core.send(Command::RipCd);
    r.wait_cd("the question", |v| v.question.is_some()).await;
    r.core.send(Command::Answer(CdAnswer::Replace));
    let v = r.wait_cd("done", |v| v.stage == CdStage::Done).await;
    assert!(v.summary.unwrap().starts_with("13 tracks ripped"));
    assert_ne!(
        std::fs::read(album.join("01 - Helena.flac")).unwrap(),
        b"old rip"
    );
    assert_ne!(
        std::fs::read(album.join("cover.jpg")).unwrap(),
        b"old cover"
    );
    no_staging_left(&r);
}

#[tokio::test(flavor = "multi_thread")]
async fn unknown_cd_gets_the_names_typed_in() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = start(dir.path(), Net::default(), FakeRipper::mcr(), None);
    let v = r.wait_cd("asked for names", |v| v.ask_names).await;
    assert_eq!(v.tracks[0].title, "Track 01");
    r.core.send(Command::UseOwnNames {
        artist: "Sam".into(),
        album: "Home Recordings".into(),
    });
    r.core.send(Command::RipCd);
    let v = r.wait_cd("done", |v| v.stage == CdStage::Done).await;
    assert!(v.summary.unwrap().starts_with("13 tracks ripped"));
    let f = r.music.join("Sam/Home Recordings/01 - Track 01.flac");
    let tags = sloppy_tags::read_vorbis(&f).unwrap();
    assert!(tags.contains(&("ALBUM".into(), "Home Recordings".into())));
    no_staging_left(&r);
}

/// While the lookup runs the album is "being looked up", not "unknown";
/// it only becomes "Unknown Album" once the user has to type its names.
#[tokio::test(flavor = "multi_thread")]
async fn album_is_looked_up_before_it_is_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = start(dir.path(), Net::default(), FakeRipper::mcr(), None);
    let seen = std::sync::Mutex::new(Vec::new());
    let v = r
        .wait_cd("asked for names", |v| {
            if !v.ask_names
                && let Some(a) = &v.album
            {
                seen.lock().unwrap().push(a.title.clone());
            }
            v.ask_names
        })
        .await;
    let seen = seen.into_inner().unwrap();
    assert!(
        seen.iter().any(|t| t == "Looking up the album..."),
        "{seen:?}"
    );
    assert!(!seen.iter().any(|t| t == "Unknown Album"), "{seen:?}");
    assert_eq!(v.album.unwrap().title, "Unknown Album");
    assert_eq!(v.drives[0].album, "Unknown Album");
}

#[tokio::test(flavor = "multi_thread")]
async fn unknown_drive_is_measured_first() {
    let dir = tempfile::tempdir().unwrap();
    let ripper = FakeRipper::mcr();
    ripper.state.lock().unwrap().model = Some("ACME CD-1 1.00".into());
    let mut r = start(dir.path(), Net::mcr(), ripper, None);
    choose_mcr(&mut r).await;
    r.core.send(Command::RipCd);
    r.wait_cd("done", |v| v.stage == CdStage::Done).await;
    let s = r.ripper.state.lock().unwrap();
    assert_eq!(s.measured, 1);
    // One disc is not enough to trust (decision 0002), but it is the best
    // guess for this rip.
    assert_eq!(s.offsets, [6]);
    drop(s);
    let saved = std::fs::read_to_string(dir.path().join("config/settings.toml")).unwrap();
    assert!(saved.contains("ACME CD-1"), "{saved}");
}

#[tokio::test(flavor = "multi_thread")]
async fn known_drive_uses_accuraterips_listed_offset() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = start(dir.path(), Net::mcr(), FakeRipper::mcr(), None);
    choose_mcr(&mut r).await;
    r.core.send(Command::RipCd);
    r.wait_cd("done", |v| v.stage == CdStage::Done).await;
    let s = r.ripper.state.lock().unwrap();
    assert_eq!((s.measured, s.offsets.as_slice()), (0, &[6][..]));
    drop(s);
    // The list is kept for the next start.
    let kept = std::fs::read_to_string(dir.path().join("data/drive-offsets.txt")).unwrap();
    assert!(kept.contains("DVDRAM GP65NB60"), "{kept}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_kept_drive_list_is_used_without_the_internet() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("data")).unwrap();
    std::fs::write(
        dir.path().join("data/drive-offsets.txt"),
        "6\t277\tLG Electronics\tBD-RE BP60NB10\n",
    )
    .unwrap();
    let net = Net::mcr();
    let mut r = start(dir.path(), net.clone(), FakeRipper::mcr(), None);
    choose_mcr(&mut r).await;
    // Only the drive list is missing.
    net.clear();
    let mut lookups = Net::mcr().take_routes();
    lookups.retain(|(p, _)| !p.contains("accuraterip"));
    for (p, b) in lookups {
        net.add(&p, b);
    }
    r.core.send(Command::RipCd);
    r.wait_cd("done", |v| v.stage == CdStage::Done).await;
    let s = r.ripper.state.lock().unwrap();
    assert_eq!((s.measured, s.offsets.as_slice()), (0, &[6][..]));
}

#[tokio::test(flavor = "multi_thread")]
async fn without_the_list_a_drive_is_measured() {
    let dir = tempfile::tempdir().unwrap();
    let net = Net::mcr();
    let mut lookups = net.take_routes();
    lookups.retain(|(p, _)| !p.contains("accuraterip"));
    for (p, b) in lookups {
        net.add(&p, b);
    }
    let mut r = start(dir.path(), net, FakeRipper::mcr(), None);
    choose_mcr(&mut r).await;
    r.core.send(Command::RipCd);
    r.wait_cd("done", |v| v.stage == CdStage::Done).await;
    let s = r.ripper.state.lock().unwrap();
    assert_eq!((s.measured, s.offsets.as_slice()), (1, &[6][..]));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_purged_drive_is_measured() {
    let dir = tempfile::tempdir().unwrap();
    let ripper = FakeRipper::mcr();
    ripper.state.lock().unwrap().model = Some("ACME CD-9 PURGED 1.00".into());
    let mut r = start(dir.path(), Net::mcr(), ripper, None);
    choose_mcr(&mut r).await;
    r.core.send(Command::RipCd);
    r.wait_cd("done", |v| v.stage == CdStage::Done).await;
    assert_eq!(r.ripper.state.lock().unwrap().measured, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn cd_stub_names_a_cd_musicbrainz_has_no_release_for() {
    let dir = tempfile::tempdir().unwrap();
    let net = Net::default();
    net.add(
        "https://musicbrainz.org/ws/2/discid/CcIn7Q4pv122cwPiqQxlcmga9.s-?cdstubs=yes",
        common::read("meta/tests/fixtures/musicbrainz/cdstub-T4smLXF4s9TZwbkhZzFSh0WLEqI-.json"),
    );
    let mut r = start(dir.path(), net, FakeRipper::mcr(), None);
    let v = r
        .wait_cd("names from the stub", |v| {
            v.album.as_ref().is_some_and(|a| a.title == "Greatest")
        })
        .await;
    assert!(!v.ask_names);
    assert!(v.status.contains("MusicBrainz CD stub"), "{}", v.status);
    assert_eq!(v.tracks[0].title, "Monkey Thing");
    assert_eq!(v.tracks[0].artist, "The Nonfiction");
    r.core.send(Command::RipCd);
    r.wait_cd("done", |v| v.stage == CdStage::Done).await;
    assert!(
        r.music
            .join("The Nonfiction/Greatest/01 - Monkey Thing.flac")
            .is_file()
    );
}

/// Like Windows Media Player: every drive is read at start, each keeps its
/// own screen, and two drives rip at the same time.
#[tokio::test(flavor = "multi_thread")]
async fn two_drives_rip_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = start_drives(dir.path(), Net::mcr(), FakeRipper::mcr(), None, 2);
    let v = r
        .wait_cd("both drives read", |v| {
            v.drives.len() == 2
                && v.drives.iter().all(|d| {
                    d.state == "Ready to rip" && d.album == "Three Cheers for Sweet Revenge"
                })
        })
        .await;
    assert_eq!(v.drive.as_deref(), Some("/dev/sr0"));

    r.core.send(Command::RipCd);
    r.wait_cd("sr0 ripping", |v| v.drives[0].state.starts_with("Ripping"))
        .await;
    r.core.send(Command::ReadCd {
        drive: Some("/dev/sr1".into()),
    });
    let v = r
        .wait_cd("sr1 shown", |v| v.drive.as_deref() == Some("/dev/sr1"))
        .await;
    assert_eq!(v.stage, CdStage::Ready, "sr1 has its own screen");
    r.core.send(Command::RipCd);
    r.wait_cd("both ripping", |v| {
        v.drives
            .iter()
            .all(|d| d.state.starts_with("Ripping") || d.state == "Finishing" || d.state == "Done")
            && v.drives[1].state.starts_with("Ripping")
    })
    .await;
    // The first is filed; the same album from the second drive asks.
    let v = r
        .wait_cd("both finished", |v| {
            v.drives.iter().any(|d| d.state == "Done") && v.drives.iter().any(|d| d.needs_you)
        })
        .await;
    assert_eq!(r.ripper.state.lock().unwrap().rips.len(), 2);
    assert!(r.music.join(ALBUM).is_dir());
    assert!(
        v.drives
            .iter()
            .all(|d| d.album == "Three Cheers for Sweet Revenge")
    );
}

// ---- double CDs ----------------------------------------------------------

const DELUXE: &str = "dddddddd-0000-4000-8000-000000000002";
const DELUXE_TITLE: &str = "Three Cheers for Sweet Revenge (Deluxe)";
const MCR_DISC: &str = "CcIn7Q4pv122cwPiqQxlcmga9.s-";
const DISC_2: &str = "Disc2Disc2Disc2Disc2Disc2Di-";

/// The MCR answers, plus a made-up two-CD edition: its disc 1 is the MCR
/// disc (so disc 1 alone also fits the single CD, which wins on the
/// barcode), its disc 2 a disc only it has.
fn net_with_deluxe() -> Net {
    use serde_json::{Value, json};
    let json = |rel: &str| -> Value { serde_json::from_slice(&common::read(rel)).unwrap() };
    let two_discs = |mut r: Value| -> Value {
        r["id"] = json!(DELUXE);
        r["title"] = json!(DELUXE_TITLE);
        r["barcode"] = json!("");
        let mut second = r["media"][0].clone();
        second["position"] = json!(2);
        second["discs"] =
            json!([{ "id": DISC_2, "sectors": 100_000, "offset-count": 13, "offsets": [] }]);
        r["media"].as_array_mut().unwrap().push(second);
        r
    };
    let net = Net::mcr();
    let mut disc1 = json(&format!(
        "meta/tests/fixtures/musicbrainz/discid-{MCR_DISC}.json"
    ));
    let deluxe_entry = two_discs(disc1["releases"][0].clone());
    disc1["releases"]
        .as_array_mut()
        .unwrap()
        .push(deluxe_entry.clone());
    let mut disc2 = disc1.clone();
    disc2["id"] = json!(DISC_2);
    disc2["releases"] = json!([deluxe_entry]);
    let release = two_discs(json(&format!(
        "meta/tests/fixtures/musicbrainz/release-{MCR_RELEASE}.json"
    )));
    // Routes are tried in order: these come before the MCR ones.
    let mut routes = vec![
        (
            format!("https://musicbrainz.org/ws/2/discid/{MCR_DISC}?"),
            serde_json::to_vec(&disc1).unwrap(),
        ),
        (
            format!("https://musicbrainz.org/ws/2/discid/{DISC_2}?"),
            serde_json::to_vec(&disc2).unwrap(),
        ),
        (
            format!("https://musicbrainz.org/ws/2/release/{DELUXE}?"),
            serde_json::to_vec(&release).unwrap(),
        ),
    ];
    let others = net.take_routes();
    routes.extend(others);
    for (p, b) in routes {
        net.add(&p, b);
    }
    net
}

fn album_gain(f: &std::path::Path) -> Option<String> {
    sloppy_tags::read_vorbis(f)
        .unwrap()
        .into_iter()
        .find(|(k, _)| k == "REPLAYGAIN_ALBUM_GAIN")
        .map(|(_, v)| v)
}

/// After both discs are filed: one album gain over both, which neither
/// disc's own measurement gives (they are a loud and a quiet tone).
fn one_gain_over_both(r: &Running) {
    let d1 = deluxe_dir(r, 1).join("01 - Helena.flac");
    let d2 = deluxe_dir(r, 2).join("01 - Helena.flac");
    let both = sloppy_tags::replaygain::measure_album(&[d1.clone(), d2.clone()])
        .unwrap()
        .gain;
    let want = Some(format!("{both:.2} dB"));
    assert_eq!(album_gain(&d1), want);
    assert_eq!(album_gain(&d2), want);
}

fn deluxe_dir(r: &Running, disc: u32) -> std::path::PathBuf {
    r.music
        .join("My Chemical Romance")
        .join(DELUXE_TITLE)
        .join(format!("Disc {disc:02}"))
}

/// Both CDs of a double album in two drives end up in one album, even when
/// disc 1 on its own would have gone to the single-CD release.
#[tokio::test(flavor = "multi_thread")]
async fn double_cd_in_two_drives_is_one_album() {
    let dir = tempfile::tempdir().unwrap();
    let ripper = FakeRipper::mcr();
    ripper
        .state
        .lock()
        .unwrap()
        .disc_ids
        .insert("/dev/sr1".into(), DISC_2.into());
    {
        let mut st = ripper.state.lock().unwrap();
        st.audio_per_drive.insert(
            "/dev/sr0".into(),
            "core/tests/fixtures/tone-loud.flac".into(),
        );
        st.audio_per_drive.insert(
            "/dev/sr1".into(),
            "core/tests/fixtures/tone-quiet.flac".into(),
        );
    }
    let mut r = start_drives(dir.path(), net_with_deluxe(), ripper, None, 2);
    r.wait_cd("both on the two-CD edition", |v| {
        v.drives.len() == 2
            && v.drives
                .iter()
                .all(|d| d.state == "Ready to rip" && d.album == DELUXE_TITLE)
    })
    .await;
    r.core.send(Command::RipCd);
    r.core.send(Command::ReadCd {
        drive: Some("/dev/sr1".into()),
    });
    r.wait_cd("sr1 shown", |v| v.drive.as_deref() == Some("/dev/sr1"))
        .await;
    r.core.send(Command::RipCd);
    r.wait_cd("both filed", |v| v.drives.iter().all(|d| d.state == "Done"))
        .await;
    for disc in [1, 2] {
        let f = deluxe_dir(&r, disc).join("01 - Helena.flac");
        let tags = sloppy_tags::read_vorbis(&f).unwrap();
        let has = |k: &str, v: &str| tags.iter().any(|(tk, tv)| tk == k && tv == v);
        assert!(has("MUSICBRAINZ_ALBUMID", DELUXE), "{tags:?}");
        assert!(has("DISCNUMBER", &disc.to_string()), "{tags:?}");
        assert!(has("TOTALDISCS", "2"), "{tags:?}");
    }
    assert!(
        !r.music.join(ALBUM).exists(),
        "nothing went to the single CD"
    );
    one_gain_over_both(&r);
}

/// Disc 2 first, disc 1 later in the same drive: disc 1 joins it.
#[tokio::test(flavor = "multi_thread")]
async fn double_cd_one_after_the_other_is_one_album() {
    let dir = tempfile::tempdir().unwrap();
    let ripper = FakeRipper::mcr();
    ripper
        .state
        .lock()
        .unwrap()
        .disc_ids
        .insert("/dev/sr0".into(), DISC_2.into());
    ripper.state.lock().unwrap().audio = Some("core/tests/fixtures/tone-quiet.flac".into());
    let mut r = start(dir.path(), net_with_deluxe(), ripper, None);
    r.wait_cd("disc 2", |v| {
        v.stage == CdStage::Ready && v.drives[0].album == DELUXE_TITLE
    })
    .await;
    r.core.send(Command::RipCd);
    r.wait_cd("disc 2 filed", |v| v.stage == CdStage::Done)
        .await;
    assert!(deluxe_dir(&r, 2).join("01 - Helena.flac").is_file());

    // Out with disc 2, in with disc 1.
    r.core.send(Command::EjectCd);
    while r.drives.ejected.lock().unwrap().is_empty() {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    r.ripper.state.lock().unwrap().disc_ids.clear();
    r.ripper.state.lock().unwrap().audio = Some("core/tests/fixtures/tone-loud.flac".into());
    *r.drives.key.lock().unwrap() = Some(1);
    let v = r
        .wait_cd("disc 1", |v| {
            v.stage == CdStage::Ready && v.chosen_release.is_some()
        })
        .await;
    assert_eq!(v.chosen_release.as_deref(), Some(DELUXE));
    r.core.send(Command::RipCd);
    r.wait_cd("disc 1 filed", |v| v.stage == CdStage::Done)
        .await;
    assert!(deluxe_dir(&r, 1).join("01 - Helena.flac").is_file());
    assert!(!r.music.join(ALBUM).exists());
    one_gain_over_both(&r);
}

/// Disc 1 ripped alone earlier went to the single CD. When disc 2 comes,
/// the CD screen offers to move it into the two-CD album; yes retags and
/// moves it (lyrics, cover and rip log too) and measures the album's
/// volume over both discs.
#[tokio::test(flavor = "multi_thread")]
async fn disc_1_filed_as_the_single_cd_can_join_its_set() {
    let dir = tempfile::tempdir().unwrap();
    let ripper = FakeRipper::mcr();
    // Long enough to measure the album's volume on.
    ripper.state.lock().unwrap().audio = Some("core/tests/fixtures/tone-loud.flac".into());
    let mut r = start(dir.path(), net_with_deluxe(), ripper, None);
    r.wait_cd("disc 1", |v| {
        v.stage == CdStage::Ready && v.chosen_release.as_deref() == Some(MCR_RELEASE)
    })
    .await;
    r.core.send(Command::RipCd);
    r.wait_cd("disc 1 filed", |v| v.stage == CdStage::Done)
        .await;
    let single = r.music.join(ALBUM);
    assert!(single.join("01 - Helena.flac").is_file());
    // (The 1 s test audio does not fit LRCLIB's song: lyrics of its own.)
    std::fs::write(single.join("01 - Helena.lrc"), "[00:00.50] First test line").unwrap();
    // The library has noticed it (the offer is found in its index).
    loop {
        r.core.send(Command::ListSongs {
            sort: Default::default(),
            search: String::new(),
        });
        let songs = loop {
            if let Some(Event::Songs(s)) = r.events.recv().await {
                break s;
            }
        };
        if songs.len() == 13 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    r.core.send(Command::EjectCd);
    while r.drives.ejected.lock().unwrap().is_empty() {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    r.ripper
        .state
        .lock()
        .unwrap()
        .disc_ids
        .insert("/dev/sr0".into(), DISC_2.into());
    r.ripper.state.lock().unwrap().audio = Some("core/tests/fixtures/tone-quiet.flac".into());
    *r.drives.key.lock().unwrap() = Some(2);
    let v = r
        .wait_cd("the offer", |v| {
            v.stage == CdStage::Ready && v.join_offer.is_some()
        })
        .await;
    let offer = v.join_offer.unwrap();
    assert_eq!(offer.album, "Three Cheers for Sweet Revenge");
    assert_eq!(offer.disc, 1);
    assert_eq!(offer.release_id, DELUXE);
    r.core.send(Command::RipCd);
    r.wait_cd("disc 2 filed", |v| v.stage == CdStage::Done)
        .await;

    r.core.send(Command::JoinCdSet {
        album_id: offer.album_id,
        release_id: offer.release_id,
    });
    let notice = loop {
        match r.events.recv().await {
            Some(Event::Notice(n)) if n.contains("disc 1") => break n,
            Some(Event::Notice(n)) => panic!("{n}"),
            Some(Event::Cd(v)) => assert!(v.join_offer.is_none(), "the offer goes away"),
            Some(_) => {}
            None => panic!("core stopped"),
        }
    };
    assert!(notice.contains("measured over every disc"), "{notice}");
    let d1 = deluxe_dir(&r, 1);
    let d2 = deluxe_dir(&r, 2);
    let helena = d1.join("01 - Helena.flac");
    let tags = sloppy_tags::read_vorbis(&helena).unwrap();
    let get = |tags: &[(String, String)], k: &str| {
        tags.iter().find(|(tk, _)| tk == k).map(|(_, v)| v.clone())
    };
    assert_eq!(get(&tags, "MUSICBRAINZ_ALBUMID").as_deref(), Some(DELUXE));
    assert_eq!(get(&tags, "DISCNUMBER").as_deref(), Some("1"));
    assert_eq!(get(&tags, "TOTALDISCS").as_deref(), Some("2"));
    assert!(d1.join("01 - Helena.lrc").is_file(), "lyrics moved along");
    assert!(d1.join("cover.jpg").is_file(), "cover moved along");
    assert!(d1.join("rip.log").is_file(), "rip log moved along");
    assert!(!single.exists(), "the single-CD folder is gone");
    // One album gain over both discs.
    let gain = |f: &std::path::Path| {
        get(
            &sloppy_tags::read_vorbis(f).unwrap(),
            "REPLAYGAIN_ALBUM_GAIN",
        )
    };
    assert!(gain(&helena).is_some());
    assert_eq!(gain(&helena), gain(&d2.join("01 - Helena.flac")));
}

/// A drive pulled out while it rips stays listed (marked unplugged) until
/// its rip ends; plugged back in, it is read again like a new drive.
#[tokio::test(flavor = "multi_thread")]
async fn unplugging_and_replugging_a_drive() {
    let dir = tempfile::tempdir().unwrap();
    let ripper = FakeRipper::mcr();
    ripper.state.lock().unwrap().vanish_after = Some(1);
    let mut r = start_drives(dir.path(), Net::mcr(), ripper.clone(), None, 2);
    r.wait_cd("both drives read", |v| {
        v.drives.len() == 2 && v.drives.iter().all(|d| d.state == "Ready to rip")
    })
    .await;
    r.core.send(Command::ReadCd {
        drive: Some("/dev/sr1".into()),
    });
    r.wait_cd("sr1 shown", |v| v.drive.as_deref() == Some("/dev/sr1"))
        .await;
    r.core.send(Command::RipCd);
    let v = r
        .wait_cd("sr1 ripping", |v| {
            v.drives[1].progress.is_some() && v.drives[1].state.starts_with("Ripping")
        })
        .await;
    assert_eq!(v.drives[0].progress, None);

    // Pulled out mid-rip: still listed, with its name, until the rip ends.
    r.drives.unplugged.lock().unwrap().push("/dev/sr1".into());
    let v = r
        .wait_cd("sr1 unplugged", |v| v.drives.iter().any(|d| d.unplugged))
        .await;
    assert_eq!(v.drives.len(), 2);
    let gone = v.drives.iter().find(|d| d.unplugged).unwrap();
    assert_eq!(gone.path, "/dev/sr1");
    assert_eq!(gone.name, v.drives[0].name);
    assert_eq!(v.drive.as_deref(), Some("/dev/sr1"), "still shown");

    // cyanrip ends (the drive disconnected): the entry stays, saying so,
    // until the drive is back.
    ripper.state.lock().unwrap().vanished = true;
    let v = r
        .wait_cd("sr1 waiting", |v| {
            v.stage == CdStage::NoDisc && v.warning.is_some()
        })
        .await;
    assert_eq!(v.drives.len(), 2);
    assert!(v.drives[1].unplugged);
    assert!(v.drives[1].needs_you);
    assert_eq!(v.drive.as_deref(), Some("/dev/sr1"), "still shown");

    // Plugged back in: read again.
    r.drives.unplugged.lock().unwrap().clear();
    r.wait_cd("sr1 back", |v| {
        v.drives.len() == 2
            && v.drives
                .iter()
                .all(|d| !d.unplugged && d.state == "Ready to rip")
    })
    .await;
}

/// Found in testing: a CD that could not be read stayed on screen after it was taken
/// out, and empty drives said "could not be read".
#[tokio::test(flavor = "multi_thread")]
async fn unreadable_disc_is_forgotten_when_taken_out() {
    let dir = tempfile::tempdir().unwrap();
    let ripper = FakeRipper::mcr();
    // Both tries fail (the read is tried once more after a pause).
    ripper.state.lock().unwrap().read_failures = 2;
    let mut r = start(dir.path(), Net::mcr(), ripper, None);
    let v = r.wait_cd("the read problem", |v| v.problem.is_some()).await;
    assert_eq!(v.drives[0].state, "Problem");
    assert!(!v.looking_up);

    *r.drives.key.lock().unwrap() = None;
    let v = r
        .wait_cd("an empty drive", |v| {
            v.problem.is_none() && v.stage == CdStage::NoDisc
        })
        .await;
    assert_eq!(
        v.status,
        "Put a CD in the drive. After the tray closes, it takes a few seconds to show up here."
    );
    assert_eq!(v.drives[0].state, "Empty");

    // A good disc: one failed try is retried on its own.
    r.ripper.state.lock().unwrap().read_failures = 1;
    *r.drives.key.lock().unwrap() = Some(1);
    let v = r
        .wait_cd("the disc read", |v| v.stage == CdStage::Ready)
        .await;
    assert!(v.problem.is_none());
    assert_eq!(v.tracks.len(), 13);
}

/// Fast first read; only the tracks AccurateRip does not confirm are read
/// again, carefully, without asking.
#[tokio::test(flavor = "multi_thread")]
async fn fast_read_then_careful_reread_of_unconfirmed_tracks() {
    let dir = tempfile::tempdir().unwrap();
    let ripper = FakeRipper::mcr();
    ripper.state.lock().unwrap().first_verdicts.extend([
        (3, Verification::NotMatched),
        (7, Verification::NotInDatabase),
    ]);
    let mut settings = sloppy_settings::Settings::default();
    settings.ripping.eject_when_done = true;
    let mut r = start(dir.path(), Net::mcr(), ripper, Some(settings));
    r.wait_cd("the album", |v| {
        v.stage == CdStage::Ready && v.chosen_release.is_some()
    })
    .await;
    r.core.send(Command::RipCd);
    let v = r.wait_cd("done", |v| v.stage == CdStage::Done).await;
    assert!(v.problem.is_none(), "{:?}", v.problem);
    let s = r.ripper.state.lock().unwrap();
    assert_eq!(s.rips, vec![vec![], vec![3, 7]], "all fast, then 3 and 7");
    assert_eq!(
        s.modes,
        vec![(0, false), (3, true)],
        "fast without eject, then careful with cyanrip's eject"
    );
    assert!(r.drives.ejected.lock().unwrap().is_empty());
}

/// A track AccurateRip disagrees with on both reads: the same audio twice
/// is most likely a pressing it does not have, so the app does not ask;
/// different audio still asks.
#[tokio::test(flavor = "multi_thread")]
async fn a_track_read_the_same_twice_is_not_called_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let ripper = FakeRipper::mcr();
    {
        let mut s = ripper.state.lock().unwrap();
        s.verdicts
            .extend([(3, Verification::NotMatched), (7, Verification::NotMatched)]);
        s.crc_changes.push(7);
    }
    let settings = sloppy_settings::Settings::default();
    assert!(settings.ripping.fast_first);
    let mut r = start(dir.path(), Net::mcr(), ripper, Some(settings));
    r.wait_cd("the album", |v| {
        v.stage == CdStage::Ready && v.chosen_release.is_some()
    })
    .await;
    r.core.send(Command::RipCd);
    let v = r.wait_cd("asked", |v| v.stage == CdStage::Asking).await;
    let state = |n: u32| v.tracks.iter().find(|t| t.number == n).map(|t| t.state);
    assert_eq!(state(3), Some(TrackState::SameTwice));
    assert_eq!(state(7), Some(TrackState::PossibleErrors));
    assert_eq!(state(1), Some(TrackState::Verified));
    // The other tracks matched AccurateRip, so the pressing is known:
    // track 3 is asked about too, saying it read the same twice.
    assert_eq!(
        v.question,
        Some(CdQuestion::PossibleErrors {
            tracks: vec![3, 7],
            same_twice: vec![3],
        })
    );
}

/// No track matches AccurateRip (a pressing it doesn't have) and every
/// track reads the same twice without errors: nothing to ask, the album
/// is added. A track with read errors is still asked about. The careful
/// read checks the audio (paranoia at least 1) even when the setting is 0.
#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_pressing_read_the_same_twice_is_not_asked_about() {
    let dir = tempfile::tempdir().unwrap();
    let ripper = FakeRipper::mcr();
    {
        let mut s = ripper.state.lock().unwrap();
        s.verdicts
            .extend((1..=13).map(|n| (n, Verification::NotMatched)));
        s.reread_errors.push(5);
    }
    let mut settings = sloppy_settings::Settings::default();
    settings.ripping.paranoia = 0;
    let mut r = start(dir.path(), Net::mcr(), ripper, Some(settings));
    r.wait_cd("the album", |v| {
        v.stage == CdStage::Ready && v.chosen_release.is_some()
    })
    .await;
    r.core.send(Command::RipCd);
    let v = r.wait_cd("asked", |v| v.stage == CdStage::Asking).await;
    assert_eq!(
        v.question,
        Some(CdQuestion::PossibleErrors {
            tracks: vec![5],
            same_twice: Vec::new(),
        })
    );
    let state = |n: u32| v.tracks.iter().find(|t| t.number == n).map(|t| t.state);
    assert_eq!(state(1), Some(TrackState::SameTwice));
    assert_eq!(state(5), Some(TrackState::PossibleErrors));
    let modes = r.ripper.state.lock().unwrap().modes.clone();
    assert_eq!(modes.iter().map(|m| m.0).collect::<Vec<_>>(), [0, 1]);
}

/// The CUETools database knows the pressing AccurateRip doesn't: the
/// track it confirms is verified, without reading it again.
#[tokio::test(flavor = "multi_thread")]
async fn the_cuetools_database_can_confirm_a_track() {
    let dir = tempfile::tempdir().unwrap();
    let ripper = FakeRipper::mcr();
    ripper
        .state
        .lock()
        .unwrap()
        .verdicts
        .insert(2, Verification::NotMatched);
    // Every fake track is the same short FLAC: its CRC-32 as a 16-bit
    // little-endian stereo stream is each middle track's CTDB CRC.
    let frames =
        sloppy_tags::pcm::cd_frames(&common::repo("tags/tests/fixtures/cyanrip-like.flac"))
            .unwrap();
    let mut crc = 0xFFFF_FFFFu32;
    for b in frames.iter().flat_map(|f| f.to_le_bytes()) {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                0xEDB8_8320 ^ (crc >> 1)
            } else {
                crc >> 1
            };
        }
    }
    let crc = !crc;
    let log = String::from_utf8(common::read(common::MCR_LOG)).unwrap();
    let disc = sloppy_rip::parse::parse_report(&log).disc;
    let toc = sloppy_rip::ctdb::toc(&disc).unwrap();
    let crcs: Vec<String> = (0..13).map(|_| format!("{crc:08x}")).collect();
    let net = Net::mcr();
    net.add(
        "http://db.cuetools.net/lookup2.php",
        format!(
            r#"<ctdb><entry confidence="5" crc32="0" id="1" toc="{toc}" trackcrcs="{}" /></ctdb>"#,
            crcs.join(" ")
        )
        .into_bytes(),
    );
    let mut r = start(dir.path(), net, ripper, None);
    r.wait_cd("the album", |v| {
        v.stage == CdStage::Ready && v.chosen_release.is_some()
    })
    .await;
    r.core.send(Command::RipCd);
    let v = r.wait_cd("done", |v| v.stage == CdStage::Done).await;
    assert!(v.problem.is_none(), "{:?}", v.problem);
    let state = |n: u32| v.tracks.iter().find(|t| t.number == n).map(|t| t.state);
    assert_eq!(state(2), Some(TrackState::VerifiedElsewhere));
    assert_eq!(r.ripper.state.lock().unwrap().rips.len(), 1);
    assert!(
        v.summary.as_deref().unwrap_or("").contains("13 verified"),
        "{:?}",
        v.summary
    );
}

/// A fast read AccurateRip confirms in full: one rip, then the app ejects.
#[tokio::test(flavor = "multi_thread")]
async fn confirmed_fast_read_is_ejected_by_the_app() {
    let dir = tempfile::tempdir().unwrap();
    let mut settings = sloppy_settings::Settings::default();
    settings.ripping.eject_when_done = true;
    let mut r = start(dir.path(), Net::mcr(), FakeRipper::mcr(), Some(settings));
    r.wait_cd("the album", |v| {
        v.stage == CdStage::Ready && v.chosen_release.is_some()
    })
    .await;
    r.core.send(Command::RipCd);
    let v = r.wait_cd("done", |v| v.stage == CdStage::Done).await;
    assert!(v.problem.is_none(), "{:?}", v.problem);
    assert_eq!(r.ripper.state.lock().unwrap().modes, vec![(0, false)]);
    // Taken out by the app (the drives are looked at straight after the
    // eject, so no later screen is due); the summary stays until OK.
    for _ in 0..50 {
        if !r.drives.ejected.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    r.core.send(Command::RefreshCd);
    let v = r
        .wait_cd("still done after the eject", |v| {
            v.stage == CdStage::Done && v.drives[0].state == "Done"
        })
        .await;
    assert!(v.problem.is_none());
    assert_eq!(
        *r.drives.ejected.lock().unwrap(),
        vec!["/dev/sr0".to_string()]
    );
}

/// The Eject button: refused while ripping, works otherwise.
#[tokio::test(flavor = "multi_thread")]
async fn eject_button() {
    let dir = tempfile::tempdir().unwrap();
    let ripper = FakeRipper::mcr();
    ripper.state.lock().unwrap().hold = true;
    let mut r = start(dir.path(), Net::mcr(), ripper, None);
    r.wait_cd("ready", |v| v.stage == CdStage::Ready).await;
    r.core.send(Command::RipCd);
    r.wait_cd("ripping", |v| v.stage == CdStage::Ripping).await;
    r.core.send(Command::EjectCd);
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(
        r.drives.ejected.lock().unwrap().is_empty(),
        "refused while ripping"
    );
    r.core.send(Command::StopRip);
    r.wait_cd("stopped", |v| v.stage == CdStage::Ready).await;
    r.core.send(Command::EjectCd);
    let v = r
        .wait_cd("an empty drive", |v| v.stage == CdStage::NoDisc)
        .await;
    assert_eq!(
        v.status,
        "Put a CD in the drive. After the tray closes, it takes a few seconds to show up here."
    );
    assert_eq!(
        *r.drives.ejected.lock().unwrap(),
        vec!["/dev/sr0".to_string()]
    );
    // This drive cannot be asked about its tray (as on Windows): the app
    // remembers that it opened it.
    assert!(v.drives[0].tray_open);
    assert_eq!(v.drives[0].state, "Tray open");
    r.core.send(Command::CloseTray);
    let v = r
        .wait_cd("the tray closed", |v| !v.drives[0].tray_open)
        .await;
    // It cannot say whether a CD went in: "Checking" for a little while.
    assert_eq!(v.drives[0].state, "Checking");
    assert!(v.drives[0].checking);
    // The tray is closed off the actor, a moment later.
    for _ in 0..50 {
        if !r.drives.closed.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(
        *r.drives.closed.lock().unwrap(),
        vec!["/dev/sr0".to_string()]
    );
}

/// A drive that can be asked (Linux): an open tray is shown whoever opened
/// it, and goes away when it is pushed in by hand.
#[tokio::test(flavor = "multi_thread")]
async fn an_open_tray_is_asked_of_the_drive() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = start(dir.path(), Net::mcr(), FakeRipper::mcr(), None);
    *r.drives.key.lock().unwrap() = None;
    *r.drives.tray.lock().unwrap() = Some(Tray::Open);
    let v = r
        .wait_cd("the open tray", |v| {
            v.stage == CdStage::NoDisc && v.drives[0].tray_open
        })
        .await;
    assert_eq!(v.drives[0].state, "Tray open");
    // Pushed in by hand.
    *r.drives.tray.lock().unwrap() = Some(Tray::Closed);
    r.wait_cd("closed", |v| !v.drives[0].tray_open).await;
    assert!(r.drives.closed.lock().unwrap().is_empty());
    // A drive with a disc is not asked: its tray is closed.
    *r.drives.tray.lock().unwrap() = Some(Tray::Open);
    *r.drives.key.lock().unwrap() = Some(794_952);
    let v = r.wait_cd("the disc", |v| v.stage == CdStage::Ready).await;
    assert!(!v.drives[0].tray_open);
}

/// Offline (or nothing found online), "Change cover" still opens the
/// picker: its "picture of my own" button is the only other way.
#[tokio::test(flavor = "multi_thread")]
async fn the_cover_picker_opens_with_nothing_found() {
    let dir = tempfile::tempdir().unwrap();
    let net = Net::mcr();
    let mut r = start(dir.path(), net.clone(), FakeRipper::mcr(), None);
    r.wait_cd("the album", |v| {
        v.stage == CdStage::Ready && v.album.as_ref().is_some_and(|a| a.thumb.is_some())
    })
    .await;
    net.set_offline(true);
    r.core.send(Command::FindCdCovers);
    let choices = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        while let Some(e) = r.events.recv().await {
            if let Event::CdCoverChoices { choices, .. } = e {
                return choices;
            }
        }
        panic!("core stopped")
    })
    .await
    .expect("the picker opens");
    assert!(choices.is_empty());
}

/// "Change cover" on the CD screen: covers are listed, and a picture of
/// the user's own is used when the album is filed, even though the
/// automatic cover was found first.
#[tokio::test(flavor = "multi_thread")]
async fn change_the_cover_before_ripping() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = start(dir.path(), Net::mcr(), FakeRipper::mcr(), None);
    let v = r
        .wait_cd("the album and its cover", |v| {
            v.stage == CdStage::Ready && v.album.as_ref().is_some_and(|a| a.thumb.is_some())
        })
        .await;
    let auto_thumb = v.album.unwrap().thumb;

    r.core.send(Command::FindCdCovers);
    let (session, choices) = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        while let Some(e) = r.events.recv().await {
            match e {
                Event::CdCoverChoices {
                    session, choices, ..
                } => return (session, choices),
                Event::Notice(n) => panic!("no covers listed: {n}"),
                _ => {}
            }
        }
        panic!("core stopped")
    })
    .await
    .expect("covers listed");
    assert_eq!(choices[0].source, "Apple Music");
    assert!(choices.iter().all(|c| c.thumb.is_file()));

    // A picture of the user's own (small JPEG: kept byte for byte).
    let own = dir.path().join("mine.jpg");
    let img = image::RgbImage::from_pixel(300, 300, image::Rgb([200, 30, 30]));
    img.save(&own).unwrap();
    let own_bytes = std::fs::read(&own).unwrap();
    // A pick made for another disc's session is not used on this one.
    r.core.send(Command::UseCdCover {
        session: session + 1000,
        cover: CoverPick::File(own.clone()),
    });
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        while let Some(e) = r.events.recv().await {
            if let Event::Notice(n) = e {
                assert!(n.contains("was not used"), "{n}");
                return;
            }
        }
        panic!("core stopped")
    })
    .await
    .expect("the stray pick is refused");
    r.core.send(Command::UseCdCover {
        session,
        cover: CoverPick::File(own),
    });
    r.wait_cd("the new cover", |v| {
        v.album
            .as_ref()
            .is_some_and(|a| a.thumb.is_some() && a.thumb != auto_thumb)
    })
    .await;

    r.core.send(Command::RipCd);
    let v = r.wait_cd("done", |v| v.stage == CdStage::Done).await;
    assert!(v.problem.is_none(), "{:?}", v.problem);
    let album = r.music.join(ALBUM);
    assert_eq!(std::fs::read(album.join("cover.jpg")).unwrap(), own_bytes);
}

/// The CD screen's pictures from an earlier run are cleared at start;
/// other files in that folder are left alone.
#[tokio::test(flavor = "multi_thread")]
async fn old_cd_thumbnails_are_cleared_at_start() {
    let dir = tempfile::tempdir().unwrap();
    let cd_thumbs = dir.path().join("data/thumbs/cd");
    std::fs::create_dir_all(&cd_thumbs).unwrap();
    std::fs::write(cd_thumbs.join("0123abcd.jpg"), b"old").unwrap();
    std::fs::write(cd_thumbs.join("notes.txt"), b"keep").unwrap();
    let mut r = start(dir.path(), Net::mcr(), FakeRipper::mcr(), None);
    r.wait_cd("the album", |v| v.stage == CdStage::Ready).await;
    assert!(!cd_thumbs.join("0123abcd.jpg").exists());
    assert!(cd_thumbs.join("notes.txt").exists());
}

/// A rip that stops moving (a scratched disc) is shown as stuck, with what
/// the user can do; stopping it clears the warning.
#[tokio::test(flavor = "multi_thread")]
async fn a_rip_that_stops_moving_is_shown_as_stuck() {
    let dir = tempfile::tempdir().unwrap();
    let ripper = FakeRipper::mcr();
    ripper.state.lock().unwrap().hold = true;
    let mut r = start_stuck(dir.path(), ripper, std::time::Duration::from_secs(1));
    r.wait_cd("ready", |v| v.stage == CdStage::Ready).await;
    r.core.send(Command::RipCd);
    let v = r.wait_cd("ripping", |v| v.stage == CdStage::Ripping).await;
    assert_eq!(v.warning, None, "not straight away");
    let v = r.wait_cd("stuck", |v| v.warning.is_some()).await;
    let text = v.warning.unwrap();
    assert!(text.starts_with("Track 1 has not moved"), "{text}");
    assert!(text.contains("press Stop"), "{text}");
    assert!(v.drives[0].needs_you);
    assert!(
        v.drives[0].state.starts_with("Stuck at "),
        "{}",
        v.drives[0].state
    );
    r.core.send(Command::StopRip);
    let v = r.wait_cd("stopped", |v| v.stage == CdStage::Ready).await;
    assert_eq!(v.warning, None);
    assert!(!v.drives[0].needs_you);
}

/// A drive that drops off USB mid-rip (seen on a Blu-ray drive sharing a
/// hub): the screen says so, not "dirty disc", keeps the drive listed, and
/// reads the CD again when the drive is back.
#[tokio::test(flavor = "multi_thread")]
async fn a_drive_that_disconnects_mid_rip_is_explained() {
    let dir = tempfile::tempdir().unwrap();
    let ripper = FakeRipper::mcr();
    ripper.state.lock().unwrap().vanish_after = Some(0);
    let mut r = start(dir.path(), Net::mcr(), ripper.clone(), None);
    r.wait_cd("ready", |v| v.stage == CdStage::Ready).await;
    r.core.send(Command::RipCd);
    r.wait_cd("ripping", |v| v.stage == CdStage::Ripping).await;
    r.drives.unplugged.lock().unwrap().push("/dev/sr0".into());
    // cyanrip notices a little later.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    ripper.state.lock().unwrap().vanished = true;
    let v = r
        .wait_cd("the drive gone", |v| {
            v.stage == CdStage::NoDisc && v.warning.is_some()
        })
        .await;
    assert!(
        v.warning
            .as_deref()
            .unwrap()
            .starts_with("The drive disconnected"),
        "{:?}",
        v.warning
    );
    assert_eq!(v.problem, None, "not blamed on the disc");
    assert_eq!(v.status, "Waiting for the drive to come back...");
    assert!(v.drives[0].unplugged, "still listed");
    // Nothing reached the music folder.
    assert!(
        !std::fs::read_dir(&r.music)
            .unwrap()
            .flatten()
            .any(|e| e.file_name() != ".sloppy-staging")
    );
    // Back: read again, with a word about the USB power.
    r.drives.unplugged.lock().unwrap().clear();
    let v = r
        .wait_cd("the drive back", |v| {
            v.stage == CdStage::Ready && !v.drives[0].unplugged
        })
        .await;
    assert!(
        v.warning
            .as_deref()
            .is_some_and(|w| w.starts_with("This drive disconnected during the last rip")),
        "{:?}",
        v.warning
    );
    r.core.send(Command::RipCd);
    let v = r
        .wait_cd("ripping again", |v| v.stage == CdStage::Ripping)
        .await;
    assert_eq!(v.warning, None);
}

/// Found in testing: after "Tray open" the drive went straight to "No CD" while it was
/// still finding the CD. It says "Checking" until the drive answers.
#[tokio::test(flavor = "multi_thread")]
async fn a_closing_tray_is_checked_before_saying_no_cd() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = start(dir.path(), Net::mcr(), FakeRipper::mcr(), None);
    *r.drives.key.lock().unwrap() = None;
    *r.drives.tray.lock().unwrap() = Some(Tray::Open);
    r.wait_cd("open", |v| v.drives[0].tray_open).await;
    // Pushed in with a CD: the drive is getting it ready.
    *r.drives.tray.lock().unwrap() = Some(Tray::Loading);
    let v = r.wait_cd("checking", |v| v.drives[0].checking).await;
    assert_eq!(v.drives[0].state, "Checking");
    assert!(!v.drives[0].tray_open);
    // The CD shows up: read as usual.
    *r.drives.key.lock().unwrap() = Some(794_952);
    let v = r.wait_cd("the disc", |v| v.stage == CdStage::Ready).await;
    assert!(!v.drives[0].checking);
    // Taken out and closed empty: "checking", then the drive says no disc.
    *r.drives.key.lock().unwrap() = None;
    *r.drives.tray.lock().unwrap() = Some(Tray::Loading);
    r.wait_cd("checking again", |v| v.drives[0].checking).await;
    *r.drives.tray.lock().unwrap() = Some(Tray::Closed);
    let v = r
        .wait_cd("no disc", |v| {
            v.stage == CdStage::NoDisc && !v.drives[0].checking
        })
        .await;
    assert_eq!(v.drives[0].state, "Empty");
}

/// Found in the Windows tray test (10 Dec 2026): a CD pushed in by hand
/// left "Tray open" on screen for 20 s, because asking the drive waited
/// while it got the disc ready and the screen waited with it. The screen
/// now shows "Checking the drive" while the drive is slow to answer.
#[tokio::test(flavor = "multi_thread")]
async fn a_drive_slow_to_answer_shows_checking() {
    use std::sync::atomic::Ordering;
    let dir = tempfile::tempdir().unwrap();
    let mut r = start(dir.path(), Net::mcr(), FakeRipper::mcr(), None);
    *r.drives.key.lock().unwrap() = None;
    *r.drives.tray.lock().unwrap() = Some(Tray::Open);
    r.wait_cd("open", |v| v.drives[0].tray_open).await;
    // Pushed in with a CD: the drive does not answer for a while.
    r.drives.stalled.store(true, Ordering::SeqCst);
    *r.drives.key.lock().unwrap() = Some(794_952);
    *r.drives.tray.lock().unwrap() = Some(Tray::Loading);
    let v = r
        .wait_cd("checking while stalled", |v| v.drives[0].checking)
        .await;
    assert_eq!(v.drives[0].state, "Checking");
    assert!(!v.drives[0].tray_open);
    // It answers: the CD is read as usual.
    r.drives.stalled.store(false, Ordering::SeqCst);
    let v = r.wait_cd("the disc", |v| v.stage == CdStage::Ready).await;
    assert!(!v.drives[0].checking);
}

/// Found in testing: the network went away mid-rip; the album was filed without lyrics
/// and nothing said so. The summary says so now, and the lyrics are
/// downloaded by themselves once online (kept in a list between runs).
#[tokio::test(flavor = "multi_thread")]
async fn lyrics_missed_offline_are_downloaded_later() {
    let dir = tempfile::tempdir().unwrap();
    let net = Net::mcr();
    let mut r = start(dir.path(), net.clone(), FakeRipper::mcr(), None);
    choose_mcr(&mut r).await;
    r.wait_cd("the cover", |v| {
        v.album.as_ref().is_some_and(|a| a.thumb.is_some())
    })
    .await;
    net.set_offline(true);
    r.core.send(Command::RipCd);
    let v = r.wait_cd("the summary", |v| v.stage == CdStage::Done).await;
    let summary = v.summary.unwrap();
    assert!(
        summary.contains("There was no internet for the lyrics"),
        "{summary}"
    );
    let album = r.music.join(ALBUM);
    assert!(album.join("01 - Helena.flac").is_file());
    assert!(!album.join("01 - Helena.lrc").exists());
    let later = dir.path().join("data/lyrics-later.json");
    for _ in 0..50 {
        if later.is_file() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(later.is_file(), "remembered between runs");

    // Online again: the next look at the music folder downloads them.
    net.set_offline(false);
    r.core.send(Command::RescanLibrary);
    let notice = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        while let Some(e) = r.events.recv().await {
            if let Event::Notice(n) = e
                && n.starts_with("Lyrics downloaded for")
            {
                return n;
            }
        }
        panic!("core stopped")
    })
    .await
    .expect("the lyrics notice");
    assert_eq!(
        notice,
        "Lyrics downloaded for “Three Cheers for Sweet Revenge”: 1 of 13 songs."
    );
    assert!(album.join("01 - Helena.lrc").is_file());
    for _ in 0..50 {
        if !later.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(!later.exists(), "nothing left to do");
}

/// Found in testing: the Blu-ray drive dropped off USB near the end of a rip and the
/// whole rip was lost. The tracks cyanrip finished are kept; once the drive
/// is back, Rip reads only the rest. Here cyanrip fails first and the drive
/// vanishes a moment later (they arrive in either order).
#[tokio::test(flavor = "multi_thread")]
async fn a_rip_cut_off_by_the_drive_carries_on_where_it_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let ripper = FakeRipper::mcr();
    {
        let mut st = ripper.state.lock().unwrap();
        st.vanish_after = Some(8);
        st.vanished = true;
    }
    let mut r = start(dir.path(), Net::mcr(), ripper.clone(), None);
    choose_mcr(&mut r).await;
    r.core.send(Command::RipCd);
    r.wait_cd("the rip failing", |v| {
        v.stage == CdStage::Ready && v.problem.is_some()
    })
    .await;
    r.drives.unplugged.lock().unwrap().push("/dev/sr0".into());
    let v = r
        .wait_cd("the drive gone", |v| {
            v.stage == CdStage::NoDisc && v.warning.is_some()
        })
        .await;
    let warning = v.warning.unwrap();
    assert!(
        warning.contains("The 8 tracks it finished are kept"),
        "{warning}"
    );
    assert_eq!(v.problem, None, "not blamed on the disc");
    assert!(
        v.tracks[..8]
            .iter()
            .all(|t| t.state == TrackState::Verified),
        "{:?}",
        v.tracks
    );
    assert_eq!(v.tracks[8].state, TrackState::Idle);
    let staged: Vec<_> = walk(&r.music.join(".sloppy-staging"))
        .into_iter()
        .filter(|p| p.extension().is_some_and(|x| x == "flac"))
        .collect();
    assert_eq!(
        staged.len(),
        8,
        "the half-written track is gone: {staged:?}"
    );

    // Back: the same CD, so the kept tracks count.
    r.drives.unplugged.lock().unwrap().clear();
    let v = r
        .wait_cd("the drive back", |v| {
            v.stage == CdStage::Ready && !v.drives[0].unplugged
        })
        .await;
    let warning = v.warning.unwrap_or_default();
    assert!(
        warning.starts_with(
            "This drive disconnected during the last rip. The 8 tracks ripped before that are kept"
        ),
        "{warning}"
    );
    assert_eq!(v.tracks[0].state, TrackState::Verified);
    r.core.send(Command::RipCd);
    let v = r.wait_cd("the summary", |v| v.stage == CdStage::Done).await;
    let summary = v.summary.unwrap();
    assert!(summary.starts_with("13 tracks ripped"), "{summary}");
    assert_eq!(
        r.ripper.state.lock().unwrap().rips,
        [vec![], (9..=13).collect::<Vec<u32>>()],
        "only the missing tracks were read again"
    );
    let album = r.music.join(ALBUM);
    for name in [
        "01 - Helena.flac",
        "13 - I Never Told You What I Do for a Living.flac",
    ] {
        assert!(
            album.join(name).is_file(),
            "{name}: {:?}",
            std::fs::read_dir(&album)
                .unwrap()
                .flatten()
                .map(|e| e.file_name())
                .collect::<Vec<_>>()
        );
    }
    let flacs = std::fs::read_dir(&album)
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "flac"))
        .count();
    assert_eq!(flacs, 13);
    no_staging_left(&r);
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}
