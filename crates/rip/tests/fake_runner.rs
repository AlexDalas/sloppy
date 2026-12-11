//! The cyanrip runner against the fake cyanrip binary.
#![allow(clippy::unwrap_used)] // test code

use std::path::{Path, PathBuf};

use sloppy_rip::cyanrip::Cyanrip;
use sloppy_rip::{CancellationToken, Problem, ProgressLine, RipError, RipRequest, Ripper};
use tokio::sync::mpsc;

fn fixture(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(rel)
}

fn fake(mode: &str, fixture_rel: &str) -> Cyanrip {
    Cyanrip::new(env!("CARGO_BIN_EXE_fake-cyanrip"))
        .with_env("FAKE_CYANRIP_MODE", mode)
        .with_env("FAKE_CYANRIP_FIXTURE", fixture(fixture_rel))
}

fn request(staging: &Path) -> RipRequest {
    RipRequest {
        drive: "/dev/fake".into(),
        offset: 6,
        staging_dir: staging.to_path_buf(),
        tracks: vec![],
        paranoia: 3,
        retries: 10,
        eject_when_done: false,
    }
}

fn channel() -> (
    mpsc::UnboundedSender<ProgressLine>,
    mpsc::UnboundedReceiver<ProgressLine>,
) {
    mpsc::unbounded_channel()
}

fn drain(rx: &mut mpsc::UnboundedReceiver<ProgressLine>) -> Vec<ProgressLine> {
    let mut v = Vec::new();
    while let Ok(p) = rx.try_recv() {
        v.push(p);
    }
    v
}

#[tokio::test]
async fn version_is_read() {
    let v = fake("ok", "info/linux-sr0-info.txt")
        .version()
        .await
        .unwrap();
    assert_eq!(v, "cyanrip 0.9.3 (fake)");
}

#[tokio::test]
async fn disc_info_from_recorded_output() {
    let disc = fake("ok", "info/linux-sr4-info.txt")
        .disc_info("/dev/fake", CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        disc.disc_id.as_deref(),
        Some("N_3JuF9ZgfDvHLUUyiPosRsG7VM-")
    );
    assert_eq!(disc.tracks.len(), 15);
}

#[tokio::test]
async fn disc_info_reports_unopenable_drive_despite_exit_code_zero() {
    let err = fake("no-device", "info/linux-sr4-info.txt")
        .disc_info("/dev/fake", CancellationToken::new())
        .await
        .unwrap_err();
    assert!(
        matches!(err, RipError::Problem(Problem::CannotOpenDrive(_))),
        "{err:?}"
    );
}

#[tokio::test]
async fn full_rip_produces_files_log_and_progress() {
    let dir = tempfile::tempdir().unwrap();
    let staging = dir.path().join("job");
    let (tx, mut rx) = channel();
    let out = fake("ok", "log/synthetic-verified-and-mismatch.log")
        .rip(&request(&staging), tx, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(out.files.len(), 3);
    for (n, f) in &out.files {
        assert!(f.is_file());
        assert_eq!(f, &staging.join(format!("disc/{n:02}.flac")));
    }
    assert!(out.log_file.is_file());
    assert!(out.cue_file.is_some());
    assert_eq!(out.log.summary.accurate, Some((1, 3)));

    let progress = drain(&mut rx);
    assert!(
        progress
            .iter()
            .any(|p| matches!(p, ProgressLine::TrackProgress { track: 2, .. }))
    );
    assert!(progress.contains(&ProgressLine::TrackDone { track: 3 }));
    assert!(progress.iter().any(|p| matches!(
        p,
        ProgressLine::TrackProgress { track: 1, percent, .. } if (*percent - 50.0).abs() < 0.01
    )));
}

#[tokio::test]
async fn missing_track_is_incomplete_not_success() {
    let dir = tempfile::tempdir().unwrap();
    let (tx, _rx) = channel();
    let err = fake("skip-track:2", "log/synthetic-verified-and-mismatch.log")
        .rip(&request(dir.path()), tx, CancellationToken::new())
        .await
        .unwrap_err();
    match err {
        RipError::Incomplete { missing, .. } => assert_eq!(missing, vec![2]),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn offset_unset_is_an_error_even_though_cyanrip_exits_zero() {
    let dir = tempfile::tempdir().unwrap();
    let (tx, _rx) = channel();
    let err = fake("offset-unset", "log/synthetic-not-in-database.log")
        .rip(&request(dir.path()), tx, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(
        matches!(err, RipError::Problem(Problem::OffsetUnset)),
        "{err:?}"
    );
}

#[tokio::test]
async fn cancel_stops_the_rip() {
    let dir = tempfile::tempdir().unwrap();
    let (tx, _rx) = channel();
    let cancel = CancellationToken::new();
    let c = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        c.cancel();
    });
    let err = fake("hang", "log/synthetic-not-in-database.log")
        .rip(&request(dir.path()), tx, cancel)
        .await
        .unwrap_err();
    assert!(matches!(err, RipError::Cancelled), "{err:?}");
    // The half-written output is removed; the staging folder itself stays.
    assert!(!dir.path().join("disc").exists());
    assert!(dir.path().exists());
}

#[tokio::test]
async fn refuses_a_used_staging_folder() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("disc")).unwrap();
    let (tx, _rx) = channel();
    let err = fake("ok", "log/synthetic-not-in-database.log")
        .rip(&request(dir.path()), tx, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(err, RipError::InvalidRequest(_)), "{err:?}");
}

#[tokio::test]
async fn find_offset_reads_result_line() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("offset.txt");
    std::fs::write(
        &f,
        "Searching for drive offset, enabling AccuRip and disabling MusicBrainz and Cover art fetching...\n\
         Loading data for track 1...\nData loaded, searching for offsets...\n\
         Offset of +6 found in track 1, trying to confirm with another track\n\
         Offset of +6 confirmed (confidence: 2) in track 2, trying to confirm with another track\n\
         Drive offset of +6 found (confidence: 2)!\n",
    )
    .unwrap();
    let (tx, mut rx) = channel();
    let m = Cyanrip::new(env!("CARGO_BIN_EXE_fake-cyanrip"))
        .with_env("FAKE_CYANRIP_FIXTURE", &f)
        .find_offset("/dev/fake", tx, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!((m.offset, m.confidence), (6, 2));
    assert!(drain(&mut rx).contains(&ProgressLine::OffsetCandidate { offset: 6 }));
}

#[tokio::test]
async fn find_offset_on_unknown_disc_explains_why() {
    let (tx, _rx) = channel();
    let err = fake("ok", "info/linux-sr0-info.txt")
        .find_offset("/dev/fake", tx, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(
        matches!(err, RipError::Problem(Problem::OffsetNotFound(_))),
        "{err:?}"
    );
}

#[tokio::test]
async fn real_verified_rip_log_end_to_end() {
    // Real log: MCR disc on sr0 (BP60NB10), offset +6, 7 Dec 2026.
    let dir = tempfile::tempdir().unwrap();
    let (tx, _rx) = channel();
    let out = fake("ok", "log/linux-sr0-bp60nb10-verified.log")
        .rip(&request(dir.path()), tx, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(out.files.len(), 13);
    assert_eq!(out.files[12].0, 13);
    assert!(out.files[12].1.ends_with("disc/13.flac"));
    assert_eq!(out.log.summary.accurate, Some((13, 13)));
}
