//! The real rclone (when installed) copying into a local folder: preview,
//! copy, nothing to do, staging left out, the trash, check, obscure.
#![allow(clippy::unwrap_used)] // test code

use std::path::Path;

use sloppy_sync::{
    CHECK_FILE, Change, Job, Rclone, Remote, Secret, SyncError, Target, Uploader, music_filters,
};
use sloppy_tools::CancellationToken;
use tokio::sync::mpsc;

fn rclone() -> Option<Rclone> {
    match sloppy_tools::locate("rclone", None) {
        Ok(t) => Some(Rclone::new(t.path)),
        Err(_) => {
            eprintln!("rclone not installed: skipped");
            None
        }
    }
}

fn file(root: &Path, rel: &str, bytes: usize) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, vec![7u8; bytes]).unwrap();
}

fn job(src: &Path, dst: &Path) -> Job {
    Job {
        source: src.to_path_buf(),
        remote: Remote::new(
            &Target::Folder {
                path: dst.to_path_buf(),
            },
            None,
        ),
        filters: music_filters(),
        direction: Default::default(),
        bwlimit: None,
        trash: "2026-12-11 10.00.00".into(),
    }
}

const TRASH: &str = ".sloppy-trash/2026-12-11 10.00.00";

#[tokio::test]
async fn preview_then_copy_then_nothing_to_do() {
    let Some(r) = rclone() else { return };
    let dir = tempfile::tempdir().unwrap();
    let (src, dst) = (dir.path().join("Music"), dir.path().join("Server"));
    file(&src, "Band/Album/Disc 01/01 - Song.flac", 30_000);
    file(&src, "Band/Album/cover.jpg", 2_000);
    file(&src, "Band/Old/01 - Same.flac", 1_000);
    file(&src, "Band/Old/02 - Changed.flac", 1_000);
    file(&src, ".sloppy-staging/7/disc/01.flac", 5_000);
    file(&src, "Band/Album/Thumbs.db", 50);
    file(&src, "Band/Album/notes.pdf", 50);
    // Music from elsewhere, in other formats and upper case (decision 0008).
    file(&src, "Foxes/Youth/01 - Youth.mp3", 4_000);
    file(&src, "Foxes/Youth/02 - Loud.OPUS", 500);
    file(&dst, "Band/Old/01 - Same.flac", 1_000);
    file(&dst, "Band/Old/02 - Changed.flac", 999);
    file(&dst, "Only/On server.flac", 10);
    // Same size and time: rclone skips it as the same file.
    let t = std::fs::metadata(src.join("Band/Old/01 - Same.flac"))
        .unwrap()
        .modified()
        .unwrap();
    std::fs::File::options()
        .write(true)
        .open(dst.join("Band/Old/01 - Same.flac"))
        .unwrap()
        .set_modified(t)
        .unwrap();
    let job = job(&src, &dst);

    let p = r.preview(&job, CancellationToken::new()).await.unwrap();
    let change = |path: &str| p.files.iter().find(|f| f.path == path).map(|f| f.change);
    assert_eq!(
        change("Band/Album/Disc 01/01 - Song.flac"),
        Some(Change::New)
    );
    assert_eq!(change("Band/Album/cover.jpg"), Some(Change::New));
    assert_eq!(change("Band/Old/01 - Same.flac"), Some(Change::Same));
    assert_eq!(change("Band/Old/02 - Changed.flac"), Some(Change::Changed));
    assert_eq!(change("Only/On server.flac"), Some(Change::Removed));
    assert_eq!(change(".sloppy-staging/7/disc/01.flac"), None, "never sent");
    assert_eq!(change("Band/Album/Thumbs.db"), None, "only music files");
    assert_eq!(change("Band/Album/notes.pdf"), None);
    assert_eq!(change("Foxes/Youth/01 - Youth.mp3"), Some(Change::New));
    assert_eq!(change("Foxes/Youth/02 - Loud.OPUS"), Some(Change::New));
    assert_eq!(p.bytes(), 30_000 + 2_000 + 1_000 + 4_000 + 500);
    assert!(!dst.join("Band/Album").exists(), "a preview copies nothing");

    let (tx, mut rx) = mpsc::unbounded_channel();
    let sent = r.send(&job, tx, CancellationToken::new()).await.unwrap();
    assert_eq!(sent.new_files + sent.replaced_files, 5);
    assert_eq!(sent.bytes, 37_500);
    assert!(sent.failed.is_empty());
    let mut last = None;
    while let Ok(s) = rx.try_recv() {
        last = Some(s);
    }
    assert_eq!(last.unwrap().total_bytes, 37_500, "progress was reported");
    assert!(dst.join("Foxes/Youth/01 - Youth.mp3").is_file());
    assert!(dst.join("Band/Album/Disc 01/01 - Song.flac").is_file());
    // The server now matches; what was only there, and the old version of
    // the changed file, are in its trash.
    assert!(!dst.join("Only/On server.flac").exists());
    assert!(dst.join(TRASH).join("Only/On server.flac").is_file());
    assert_eq!(
        std::fs::read(dst.join(TRASH).join("Band/Old/02 - Changed.flac"))
            .unwrap()
            .len(),
        999
    );
    assert!(!dst.join(".sloppy-staging").exists());
    assert_eq!(
        r.trash_size(&job.remote, CancellationToken::new())
            .await
            .unwrap(),
        1_009
    );

    let again = r.preview(&job, CancellationToken::new()).await.unwrap();
    assert_eq!(again.bytes(), 0);
    let (tx, _rx) = mpsc::unbounded_channel();
    let sent = r.send(&job, tx, CancellationToken::new()).await.unwrap();
    assert_eq!((sent.new_files, sent.replaced_files, sent.bytes), (0, 0, 0));
}

#[tokio::test]
async fn check_writes_and_removes_its_test_file() {
    let Some(r) = rclone() else { return };
    let dir = tempfile::tempdir().unwrap();
    let remote = Remote::new(
        &Target::Folder {
            path: dir.path().to_path_buf(),
        },
        None,
    );
    r.check(&remote, CancellationToken::new()).await.unwrap();
    assert!(!dir.path().join(CHECK_FILE).exists());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

    let missing = Remote::new(
        &Target::Folder {
            path: dir.path().join("not here"),
        },
        None,
    );
    let e = r
        .check(&missing, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(e, SyncError::NoFolder(_)), "{e:?}");
}

#[tokio::test]
async fn obscure_reads_the_password_from_stdin() {
    let Some(r) = rclone() else { return };
    let o = r.obscure(&Secret::new("hunter2")).await.unwrap();
    assert!(!o.is_empty());
    assert!(!o.contains("hunter2"));
    // Random each time (a new IV), never the password.
    let o2 = r.obscure(&Secret::new("hunter2")).await.unwrap();
    assert_ne!(o, o2);
}

/// One folder on the server the user may not write to (like a folder
/// owned by root): everything else is sent, and that file is listed.
#[cfg(unix)]
#[tokio::test]
async fn a_locked_folder_fails_only_its_files() {
    use std::os::unix::fs::PermissionsExt;
    let Some(r) = rclone() else { return };
    let dir = tempfile::tempdir().unwrap();
    let (src, dst) = (dir.path().join("Music"), dir.path().join("Server"));
    file(&src, "Band/Open/01 - A.flac", 1_000);
    file(&src, "Band/Locked/01 - B.lrc", 20);
    file(&dst, "Band/Locked/01 - B.lrc", 10);
    let locked = dst.join("Band/Locked");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    if std::fs::write(locked.join("probe"), "").is_ok() {
        eprintln!("running as root: permissions not enforced, skipped");
        return;
    }
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut job = job(&src, &dst);
    job.remote.env.push(("RCLONE_RETRIES".into(), "1".into()));
    let sent = r.send(&job, tx, CancellationToken::new()).await;
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    let sent = sent.unwrap();
    assert_eq!(sent.new_files, 1);
    assert_eq!(sent.failed.len(), 1, "{:?}", sent.failed);
    assert_eq!(sent.failed[0].0.as_deref(), Some("Band/Locked/01 - B.lrc"));
    assert!(dst.join("Band/Open/01 - A.flac").is_file());
}

/// Downloading makes the music folder match the server; what it replaces
/// or removes here goes into the music folder's trash.
#[tokio::test]
async fn fetch_makes_the_music_folder_match() {
    let Some(r) = rclone() else { return };
    let dir = tempfile::tempdir().unwrap();
    let (music, server) = (dir.path().join("Music"), dir.path().join("Server"));
    file(&server, "Band/Theirs/01 - A.flac", 3_000);
    file(&server, "Band/Theirs/cover.jpg", 300);
    file(&server, "Band/Both/01 - B.flac", 500);
    file(&server, "Band/Theirs/notes.pdf", 50);
    file(&music, "Band/Both/01 - B.flac", 400);
    file(&music, "Band/Mine/01 - C.flac", 100);
    let mut job = job(&music, &server);
    job.direction = sloppy_sync::Direction::Fetch;

    let p = r.preview(&job, CancellationToken::new()).await.unwrap();
    let change = |path: &str| p.files.iter().find(|f| f.path == path).map(|f| f.change);
    assert_eq!(change("Band/Theirs/01 - A.flac"), Some(Change::New));
    assert_eq!(change("Band/Both/01 - B.flac"), Some(Change::Changed));
    assert_eq!(change("Band/Mine/01 - C.flac"), Some(Change::Removed));
    assert_eq!(change("Band/Theirs/notes.pdf"), None, "only music files");
    assert_eq!(p.bytes(), 3_800);
    assert!(
        !music.join("Band/Theirs").exists(),
        "a preview copies nothing"
    );

    let (tx, _rx) = mpsc::unbounded_channel();
    let got = r.send(&job, tx, CancellationToken::new()).await.unwrap();
    assert_eq!((got.new_files + got.replaced_files, got.bytes), (3, 3_800));
    let len = |p: &Path| std::fs::read(p).unwrap().len();
    assert_eq!(len(&music.join("Band/Both/01 - B.flac")), 500);
    assert_eq!(len(&music.join(TRASH).join("Band/Both/01 - B.flac")), 400);
    assert!(music.join("Band/Theirs/01 - A.flac").is_file());
    assert!(!music.join("Band/Mine/01 - C.flac").exists());
    assert!(music.join(TRASH).join("Band/Mine/01 - C.flac").is_file());
    assert!(!music.join("Band/Theirs/notes.pdf").exists());

    // The trash is left out of the next comparison both ways.
    let p = r.preview(&job, CancellationToken::new()).await.unwrap();
    assert!(p.files.iter().all(|f| f.change == Change::Same), "{p:?}");
    job.direction = sloppy_sync::Direction::Send;
    let p = r.preview(&job, CancellationToken::new()).await.unwrap();
    assert!(p.files.iter().all(|f| f.change == Change::Same), "{p:?}");
}

#[tokio::test]
async fn small_files_and_the_trash_on_the_server() {
    let Some(r) = rclone() else { return };
    let dir = tempfile::tempdir().unwrap();
    let remote = Remote::new(
        &Target::Folder {
            path: dir.path().to_path_buf(),
        },
        None,
    );
    let c = CancellationToken::new;
    assert_eq!(
        r.read_file(&remote, ".sloppy-sync.json", c())
            .await
            .unwrap(),
        None
    );
    r.write_file(
        &remote,
        ".sloppy-sync.json",
        b"{\"id\":\"x\"}".to_vec(),
        c(),
    )
    .await
    .unwrap();
    assert_eq!(
        r.read_file(&remote, ".sloppy-sync.json", c())
            .await
            .unwrap(),
        Some(b"{\"id\":\"x\"}".to_vec())
    );
    assert_eq!(r.trash_size(&remote, c()).await.unwrap(), 0);
    r.empty_trash(&remote, c()).await.unwrap();
    file(dir.path(), ".sloppy-trash/a/Band/x.flac", 700);
    assert_eq!(r.trash_size(&remote, c()).await.unwrap(), 700);
    r.empty_trash(&remote, c()).await.unwrap();
    assert!(!dir.path().join(".sloppy-trash").exists());
    assert!(dir.path().join(".sloppy-sync.json").is_file());
}
