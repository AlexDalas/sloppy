//! "Send to server" through the core with a stand-in rclone: set up a
//! server (refused, then accepted), pin an SFTP server, compare, send, and
//! never a password on disk.
#![allow(clippy::unwrap_used)] // test code

mod common;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sloppy_core::{CorePaths, ManualOutput, SendDeps};
use sloppy_core_api::{
    Command, Event, Password, SendAlbumState, SendStage, SendView, ServerForm, ServerKind,
};
use sloppy_settings::Settings;
use sloppy_sync::{
    Change, HostKey, Job, MemorySecrets, Preview, PreviewFile, Remote, Secret, Secrets, Sent,
    Stats, SyncError, Target, Uploader,
};
use sloppy_tools::CancellationToken;
use tokio::sync::mpsc;

const PASSWORD: &str = "correct horse battery";

/// What the fake rclone was asked, and what it answers.
#[derive(Default)]
struct Script {
    /// Remotes checked, with their environment.
    checked: Vec<Remote>,
    pinned: usize,
    /// The password the server accepts (obscured as `obscured:<p>`).
    accepts: Option<String>,
    preview: Preview,
    jobs: Vec<Job>,
    /// The send stops moving for a while (the network went away), then
    /// carries on.
    stall: bool,
    /// Small files at the top of the server folder.
    files: std::collections::HashMap<String, Vec<u8>>,
    /// Bytes in the server's trash.
    trash: u64,
    emptied: usize,
}

#[derive(Clone, Default)]
struct FakeRclone(Arc<Mutex<Script>>);

impl FakeRclone {
    fn logged_in(&self, remote: &Remote) -> Result<(), SyncError> {
        let s = self.0.lock().unwrap();
        let pass = remote
            .env
            .iter()
            .find(|(k, _)| k.ends_with("_PASS"))
            .map(|(_, v)| v.clone());
        match (&s.accepts, pass) {
            (None, _) => Ok(()),
            (Some(want), Some(got)) if got == format!("obscured:{want}") => Ok(()),
            _ => Err(SyncError::Login("STATUS_LOGON_FAILURE".into())),
        }
    }
}

impl Uploader for FakeRclone {
    async fn obscure(&self, password: &Secret) -> Result<String, SyncError> {
        Ok(format!("obscured:{}", password.expose()))
    }

    async fn check(&self, remote: &Remote, _: CancellationToken) -> Result<(), SyncError> {
        self.0.lock().unwrap().checked.push(remote.clone());
        self.logged_in(remote)
    }

    async fn pin_host(&self, remote: &Remote, _: CancellationToken) -> Result<HostKey, SyncError> {
        self.logged_in(remote)?;
        self.0.lock().unwrap().pinned += 1;
        Ok(HostKey {
            keys: vec!["ssh-ed25519 AAAAserver".into()],
            fingerprint: "SHA256:abc".into(),
        })
    }

    async fn preview(&self, job: &Job, _: CancellationToken) -> Result<Preview, SyncError> {
        self.logged_in(&job.remote)?;
        let mut s = self.0.lock().unwrap();
        s.jobs.push(job.clone());
        Ok(s.preview.clone())
    }

    async fn send(
        &self,
        job: &Job,
        progress: mpsc::UnboundedSender<Stats>,
        _: CancellationToken,
    ) -> Result<Sent, SyncError> {
        self.logged_in(&job.remote)?;
        let (p, stall) = {
            let mut s = self.0.lock().unwrap();
            s.jobs.push(job.clone());
            (s.preview.clone(), s.stall)
        };
        if stall {
            let stats = |bytes| Stats {
                bytes,
                total_bytes: 3_000,
                files: 0,
                total_files: 1,
                speed: 1_000.0,
                eta: Some(5),
                ..Stats::default()
            };
            for _ in 0..25 {
                let _ = progress.send(stats(1_000));
            }
            let _ = progress.send(stats(2_000));
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let total: u64 = p
            .files
            .iter()
            .filter(|f| f.change != Change::Same)
            .map(|f| f.size)
            .sum();
        let first = p
            .files
            .iter()
            .find(|f| f.change != Change::Same)
            .map(|f| f.path.clone());
        let _ = progress.send(Stats {
            copied: first.into_iter().collect(),
            bytes: total / 2,
            total_bytes: total,
            files: 1,
            total_files: 2,
            speed: 10_000_000.0,
            eta: Some(120),
            ..Stats::default()
        });
        // The big file of the first test cannot be written there.
        let failed = p
            .files
            .iter()
            .filter(|f| f.path.ends_with("03 - Big.flac"))
            .map(|f| (Some(f.path.clone()), "STATUS_ACCESS_DENIED".to_string()))
            .collect();
        Ok(Sent {
            new_files: 2,
            replaced_files: 0,
            bytes: total,
            failed,
        })
    }

    async fn read_file(
        &self,
        remote: &Remote,
        name: &str,
        _: CancellationToken,
    ) -> Result<Option<Vec<u8>>, SyncError> {
        self.logged_in(remote)?;
        Ok(self.0.lock().unwrap().files.get(name).cloned())
    }

    async fn write_file(
        &self,
        remote: &Remote,
        name: &str,
        bytes: Vec<u8>,
        _: CancellationToken,
    ) -> Result<(), SyncError> {
        self.logged_in(remote)?;
        self.0.lock().unwrap().files.insert(name.into(), bytes);
        Ok(())
    }

    async fn trash_size(&self, _: &Remote, _: CancellationToken) -> Result<u64, SyncError> {
        Ok(self.0.lock().unwrap().trash)
    }

    async fn empty_trash(&self, _: &Remote, _: CancellationToken) -> Result<(), SyncError> {
        let mut s = self.0.lock().unwrap();
        s.trash = 0;
        s.emptied += 1;
        Ok(())
    }
}

struct Running {
    core: sloppy_core::CoreHandle,
    events: mpsc::UnboundedReceiver<Event>,
    rclone: FakeRclone,
    secrets: Arc<MemorySecrets>,
    dir: tempfile::TempDir,
}

fn start(settings: Settings) -> Running {
    let dir = tempfile::tempdir().unwrap();
    let music = dir.path().join("Music");
    std::fs::create_dir_all(&music).unwrap();
    let mut settings = settings;
    settings.general.music_folder = Some(music);
    let rclone = FakeRclone::default();
    let secrets = Arc::new(MemorySecrets::default());
    let (etx, events) = mpsc::unbounded_channel();
    let (core, _join) = sloppy_core::spawn(
        &tokio::runtime::Handle::current(),
        settings,
        CorePaths {
            settings_file: dir.path().join("config/settings.toml"),
            library_db: dir.path().join("data/library.db"),
            thumbs: dir.path().join("data/thumbs"),
        },
        ManualOutput::default(),
        common::no_cd(),
        SendDeps {
            uploader: rclone.clone(),
            secrets: Arc::clone(&secrets),
        },
        move |e| {
            let _ = etx.send(e);
        },
    );
    Running {
        core,
        events,
        rclone,
        secrets,
        dir,
    }
}

impl Running {
    async fn wait(&mut self, what: &str, pred: impl Fn(&SendView) -> bool) -> SendView {
        let found = tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(e) = self.events.recv().await {
                if let Event::Send(v) = e
                    && pred(&v)
                {
                    return Some(*v);
                }
            }
            None
        })
        .await;
        match found {
            Ok(Some(v)) => v,
            _ => panic!("no send screen with {what}"),
        }
    }

    fn settings(&self) -> Settings {
        Settings::load(&self.dir.path().join("config/settings.toml")).unwrap()
    }
}

fn home_smb() -> ServerForm {
    ServerForm {
        kind: ServerKind::Smb,
        host: "192.168.1.20".into(),
        user: "music".into(),
        share: "Media".into(),
        path: "Music/Library".into(),
        ..ServerForm::default()
    }
}

/// Every file under `dir`, read as text where it can be.
fn all_text(dir: &Path) -> String {
    let mut out = String::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(bytes) = std::fs::read(&p) {
                out.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
    }
    out
}

#[tokio::test]
async fn a_refused_login_is_not_saved_then_the_right_one_is() {
    let mut r = start(Settings::default());
    r.rclone.0.lock().unwrap().accepts = Some(PASSWORD.into());
    r.core.send(Command::RefreshSend);
    r.wait("nothing set up", |v| v.stage == SendStage::NotSetUp)
        .await;

    r.core.send(Command::SaveServer {
        server: home_smb(),
        password: Some(Password("wrong".into())),
    });
    let v = r.wait("a refusal", |v| !v.setup_problem.is_empty()).await;
    assert_eq!(
        v.setup_problem,
        "The server refused the user name or password."
    );
    assert_eq!(v.stage, SendStage::NotSetUp);
    assert!(
        r.secrets
            .get("smb://music@192.168.1.20:445")
            .unwrap()
            .is_none()
    );

    // No password at all for a server that needs one.
    r.core.send(Command::SaveServer {
        server: home_smb(),
        password: None,
    });
    let v = r
        .wait("a missing password", |v| {
            v.setup_problem.contains("Type the password")
        })
        .await;
    assert!(v.server.is_none());

    r.core.send(Command::SaveServer {
        server: home_smb(),
        password: Some(Password(PASSWORD.into())),
    });
    let v = r.wait("saved", |v| v.notice.starts_with("Connected")).await;
    assert_eq!(v.server_text, "music@192.168.1.20 › Media/Music/Library");
    assert!(v.has_password);
    assert!(v.setup_problem.is_empty());
    let checked = r.rclone.0.lock().unwrap().checked.last().cloned().unwrap();
    assert_eq!(checked.arg, ":smb:Media/Music/Library");
    assert_eq!(
        r.secrets
            .get("smb://music@192.168.1.20:445")
            .unwrap()
            .unwrap()
            .expose(),
        PASSWORD
    );
    // Saved to the settings file a moment later (the core saves it).
    tokio::time::sleep(Duration::from_millis(200)).await;
    let Some(Target::Smb(t)) = r.settings().server.target else {
        panic!("not saved")
    };
    assert_eq!(
        (t.host.as_str(), t.share.as_str()),
        ("192.168.1.20", "Media")
    );

    // A later change keeps the saved password when none is typed.
    let mut form = home_smb();
    form.path = "Jellyfin/Music".into();
    r.core.send(Command::SaveServer {
        server: form,
        password: None,
    });
    let v = r
        .wait("changed", |v| v.server_text.ends_with("Jellyfin/Music"))
        .await;
    assert_eq!(v.stage, SendStage::Previewing, "compares at once");

    // Never in a file of ours, not even obscured.
    let text = all_text(r.dir.path());
    assert!(!text.contains(PASSWORD));
    assert!(!text.contains("obscured:"));

    r.core.send(Command::ForgetServer);
    r.wait("forgotten", |v| {
        v.stage == SendStage::NotSetUp && v.server.is_none()
    })
    .await;
    assert!(
        r.secrets
            .get("smb://music@192.168.1.20:445")
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn an_sftp_server_is_pinned_once() {
    let mut r = start(Settings::default());
    let key = r.dir.path().join("id_ed25519");
    std::fs::write(&key, "key").unwrap();
    let form = ServerForm {
        kind: ServerKind::Sftp,
        host: "192.168.1.20".into(),
        user: "root".into(),
        path: "/mnt/user/Media/Music/Library".into(),
        key_file: key.display().to_string(),
        ..ServerForm::default()
    };
    r.core.send(Command::SaveServer {
        server: form.clone(),
        password: None,
    });
    let v = r.wait("saved", |v| v.notice.starts_with("Connected")).await;
    assert!(v.notice.contains("SHA256:abc"), "{}", v.notice);
    // What happens next is clear: the comparison starts at once.
    assert_eq!(v.stage, SendStage::Previewing);
    assert!(!v.has_password, "a key needs none");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let Some(Target::Sftp(t)) = r.settings().server.target else {
        panic!("not saved")
    };
    assert_eq!(t.host_keys, vec!["ssh-ed25519 AAAAserver".to_string()]);
    let checked = r.rclone.0.lock().unwrap().checked.last().cloned().unwrap();
    assert!(
        checked.env.contains(&(
            "RCLONE_SFTP_HOST_KEYS".into(),
            "ssh-ed25519 AAAAserver".into()
        )),
        "checked with the pinned key"
    );

    // Saving it again keeps the pinned key (no second trust on first use).
    r.core.send(Command::SaveServer {
        server: form,
        password: None,
    });
    r.wait("testing", |v| v.stage == SendStage::Testing).await;
    r.wait("saved again", |v| v.notice.starts_with("Connected"))
        .await;
    assert_eq!(r.rclone.0.lock().unwrap().pinned, 1);
}

#[tokio::test]
async fn compare_then_send_with_progress_and_problems() {
    let mut settings = Settings::default();
    settings.server.target = Some(Target::Folder {
        path: "/srv/music".into(),
    });
    let mut r = start(settings);
    let file = |path: &str, change, size| PreviewFile {
        path: path.into(),
        change,
        size,
    };
    r.rclone.0.lock().unwrap().preview = Preview {
        files: vec![
            file("Band/Album/01 - A.flac", Change::New, 30_000_000),
            file("Band/Album/03 - Big.flac", Change::New, 40_000_000),
            file("Band/Old/01 - A.flac", Change::Same, 1),
        ],
    };

    // Opening the screen compares at once.
    r.core.send(Command::RefreshSend);
    let v = r
        .wait("compared", |v| v.stage == SendStage::Previewed)
        .await;
    assert_eq!(v.status, "1 album to send");
    assert_eq!(
        v.detail,
        "70 MB in 2 files (1 new) · 1 album already on the server"
    );
    assert_eq!(v.albums.len(), 1);
    assert_eq!(
        (v.albums[0].folder.as_str(), v.albums[0].files),
        ("Band/Album", 2)
    );
    let p = v.preview.unwrap();
    assert_eq!((p.new_albums, p.same_albums, p.files), (1, 1, 2));
    let job = r.rclone.0.lock().unwrap().jobs[0].clone();
    assert_eq!(job.remote.arg, "/srv/music");
    assert!(job.filters.contains(&"- /.sloppy-staging/**".to_string()));

    r.core.send(Command::StartSend);
    let v = r
        .wait("progress", |v| {
            v.progress.as_ref().is_some_and(|p| p.bytes > 0)
        })
        .await;
    let p = v.progress.unwrap();
    assert_eq!((p.bytes, p.total_bytes), (35_000_000, 70_000_000));
    assert_eq!(p.left, "About 2 minutes left");
    let a = &v.albums[0];
    assert_eq!(
        (a.state, a.done_files, a.done_bytes),
        (SendAlbumState::Copying, 1, 30_000_000),
        "the album shows the file that arrived"
    );
    let v = r.wait("sent", |v| v.stage == SendStage::Sent).await;
    assert_eq!(v.status, "Sent, but 1 file could not be sent");
    assert_eq!(v.detail, "The rest (70 MB in 2 files) is on the server.");
    let a = &v.albums[0];
    assert_eq!((a.state, a.failed_files), (SendAlbumState::Failed, 1));
    assert_eq!(
        v.problems,
        vec!["Band/Album/03 - Big.flac: no permission to save it there".to_string()]
    );
    let last = v.last_sent.unwrap();
    assert_eq!(
        (last.files, last.bytes, last.complete),
        (2, 70_000_000, false)
    );
    assert!(r.dir.path().join("data/last-send.json").is_file());
}

#[tokio::test]
async fn bringing_music_from_the_server_asks_first() {
    let mut settings = Settings::default();
    settings.server.target = Some(Target::Folder {
        path: "/srv/music".into(),
    });
    let mut r = start(settings);
    let file = |path: &str, change, size| PreviewFile {
        path: path.into(),
        change,
        size,
    };
    r.rclone.0.lock().unwrap().preview = Preview {
        files: vec![
            file("Band/Theirs/01 - A.flac", Change::New, 30_000_000),
            file("Band/Both/01 - B.flac", Change::Same, 1),
        ],
    };
    r.core.send(Command::PreviewFetch);
    let v = r.wait("an offer", |v| v.fetch_offer.is_some()).await;
    assert!(!v.nothing_to_fetch);
    assert!(v.bringing);
    assert_eq!(v.status, "1 album to download");
    assert_eq!(v.albums[0].folder, "Band/Theirs");
    let offer = v.fetch_offer.unwrap();
    assert_eq!(
        (offer.new_albums, offer.files, offer.bytes),
        (1, 1, 30_000_000)
    );
    let job = r.rclone.0.lock().unwrap().jobs.last().cloned().unwrap();
    assert_eq!(job.direction, sloppy_sync::Direction::Fetch);
    assert!(
        r.rclone.0.lock().unwrap().jobs.len() == 1,
        "nothing copied before a yes"
    );

    // No: back to sending, nothing copied.
    r.core.send(Command::DismissFetch);
    r.wait("compared for sending", |v| {
        v.stage == SendStage::Previewed && v.fetch_offer.is_none() && !v.bringing
    })
    .await;

    r.core.send(Command::PreviewFetch);
    r.wait("an offer again", |v| v.fetch_offer.is_some()).await;
    r.core.send(Command::StartFetch);
    r.wait("fetching", |v| v.stage == SendStage::Fetching).await;
    let v = r.wait("done", |v| v.stage == SendStage::Sent).await;
    assert!(v.bringing, "the result is shown as bringing music");
    assert_eq!(v.detail, "30 MB in 2 files, now in your music folder.");
    let job = r.rclone.0.lock().unwrap().jobs.last().cloned().unwrap();
    assert_eq!(job.direction, sloppy_sync::Direction::Fetch);
    assert!(v.last_sent.is_none(), "bringing music is not a send");
}

#[tokio::test]
async fn nothing_to_bring_says_so_and_offers_to_look_again() {
    let mut settings = Settings::default();
    settings.server.target = Some(Target::Folder {
        path: "/srv/music".into(),
    });
    let mut r = start(settings);
    r.core.send(Command::PreviewFetch);
    let v = r.wait("nothing found", |v| v.nothing_to_fetch).await;
    assert_eq!(v.status, "Nothing to bring");
    assert_eq!(
        v.detail,
        "This computer already has all the music on the server."
    );
    assert_eq!(v.stage, SendStage::Previewed);
    // Back to sending: compares for a send.
    r.core.send(Command::DismissFetch);
    r.wait("compared", |v| {
        v.stage == SendStage::Previewed && !v.nothing_to_fetch
    })
    .await;
}

/// Found in testing: after a rip, the send screen should show the new album to send by
/// itself. A change to the music folder compares again (only when a
/// comparison is on screen, never during a send).
#[tokio::test(flavor = "multi_thread")]
async fn a_new_rip_is_compared_again_by_itself() {
    let mut settings = Settings::default();
    settings.server.target = Some(Target::Folder {
        path: "/srv/music".into(),
    });
    let mut r = start(settings);
    r.core.send(Command::RefreshSend);
    let v = r
        .wait("compared", |v| v.stage == SendStage::Previewed)
        .await;
    assert_eq!(v.status, "Everything is on the server");
    let compared = r.rclone.0.lock().unwrap().jobs.len();

    // A rip is filed: a new album in the music folder.
    r.rclone.0.lock().unwrap().preview = Preview {
        files: vec![PreviewFile {
            path: "Test Band/Gapless Test/01 - First.flac".into(),
            change: Change::New,
            size: 1_000,
        }],
    };
    let album = r.dir.path().join("Music/Test Band/Gapless Test");
    std::fs::create_dir_all(&album).unwrap();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../player/tests/fixtures/gapless-1.flac"),
        album.join("01 - First.flac"),
    )
    .unwrap();
    r.core.send(Command::RescanLibrary);
    let v = r
        .wait("compared again", |v| {
            v.stage == SendStage::Previewed && v.status == "1 album to send"
        })
        .await;
    assert_eq!(v.albums.len(), 1);
    assert!(r.rclone.0.lock().unwrap().jobs.len() > compared);
}

/// Found in testing: with the network gone mid-send, the screen kept "Sending" with an
/// ever slower speed and longer time. It now says the connection was lost
/// and that the send carries on by itself; the note goes when bytes move.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_connection_mid_send_is_explained() {
    let mut settings = Settings::default();
    settings.server.target = Some(Target::Folder {
        path: "/srv/music".into(),
    });
    let mut r = start(settings);
    {
        let mut s = r.rclone.0.lock().unwrap();
        s.stall = true;
        s.preview = Preview {
            files: vec![PreviewFile {
                path: "Band/Album/01 - A.flac".into(),
                change: Change::New,
                size: 3_000,
            }],
        };
    }
    r.core.send(Command::RefreshSend);
    r.wait("compared", |v| v.stage == SendStage::Previewed)
        .await;
    r.core.send(Command::StartSend);
    let v = r
        .wait("the lost connection", |v| {
            v.stage == SendStage::Sending && !v.warning.is_empty()
        })
        .await;
    assert!(
        v.warning
            .starts_with("The connection to the server was lost")
    );
    let p = v.progress.unwrap();
    assert_eq!(
        (p.speed.as_str(), p.left.as_str()),
        ("", "Waiting for the connection...")
    );
    let v = r
        .wait("moving again", |v| {
            v.stage == SendStage::Sending && v.progress.as_ref().is_some_and(|p| p.bytes == 2_000)
        })
        .await;
    assert_eq!(v.warning, "");
}

fn folder_server() -> Settings {
    let mut settings = Settings::default();
    settings.server.target = Some(Target::Folder {
        path: "/srv/music".into(),
    });
    settings
}

fn pf(path: &str, change: Change, size: u64) -> PreviewFile {
    PreviewFile {
        path: path.into(),
        change,
        size,
    }
}

/// Decision 0007: another computer sent since this one last downloaded.
/// Sending is held back (Download first, or Send anyway); downloading,
/// then sending, needs no question.
#[tokio::test]
async fn another_computers_send_is_downloaded_first() {
    let mut r = start(folder_server());
    {
        let mut s = r.rclone.0.lock().unwrap();
        s.preview = Preview {
            files: vec![pf("Band/Album/01 - A.flac", Change::New, 1_000)],
        };
        s.files.insert(
            ".sloppy-sync.json".into(),
            br#"{"id":"other-1","computer":"LIVING-ROOM","at_unix":1765454400}"#.to_vec(),
        );
    }
    r.core.send(Command::RefreshSend);
    let v = r
        .wait("compared", |v| v.stage == SendStage::Previewed)
        .await;
    assert!(
        v.newer_on_server
            .starts_with("LIVING-ROOM sent music to the server on 11 Dec 2025"),
        "{}",
        v.newer_on_server
    );
    // A plain send is refused while the question is open.
    let jobs = r.rclone.0.lock().unwrap().jobs.len();
    r.core.send(Command::StartSend);
    r.core.send(Command::PreviewSend);
    r.wait("compared again", |v| v.stage == SendStage::Previewing)
        .await;
    r.wait("compared again", |v| v.stage == SendStage::Previewed)
        .await;
    assert_eq!(r.rclone.0.lock().unwrap().jobs.len(), jobs + 1, "no send");

    // Download first: afterwards this computer is up to date.
    r.core.send(Command::PreviewFetch);
    r.wait("an offer", |v| v.fetch_offer.is_some()).await;
    r.core.send(Command::StartFetch);
    r.wait("downloaded", |v| v.stage == SendStage::Sent).await;
    assert_eq!(
        std::fs::read_to_string(r.dir.path().join("data/sync-seen.txt")).unwrap(),
        "other-1"
    );
    r.core.send(Command::DismissFetch);
    let v = r
        .wait("compared", |v| {
            v.stage == SendStage::Previewed && !v.bringing
        })
        .await;
    assert_eq!(v.newer_on_server, "");
    r.core.send(Command::StartSend);
    r.wait("sent", |v| v.stage == SendStage::Sent).await;
    // The send leaves its own stamp, and this computer is up to date with it.
    let stamp = r.rclone.0.lock().unwrap().files[".sloppy-sync.json"].clone();
    let stamp: serde_json::Value = serde_json::from_slice(&stamp).unwrap();
    assert_ne!(stamp["id"], "other-1");
    assert_eq!(
        std::fs::read_to_string(r.dir.path().join("data/sync-seen.txt")).unwrap(),
        stamp["id"].as_str().unwrap()
    );
}

#[tokio::test]
async fn send_anyway_replaces_the_other_computers_changes() {
    let mut r = start(folder_server());
    {
        let mut s = r.rclone.0.lock().unwrap();
        s.preview = Preview {
            files: vec![pf("Band/Album/01 - A.flac", Change::Changed, 1_000)],
        };
        s.files.insert(
            ".sloppy-sync.json".into(),
            br#"{"id":"other-1","computer":"LIVING-ROOM","at_unix":1765454400}"#.to_vec(),
        );
    }
    r.core.send(Command::RefreshSend);
    r.wait("asks", |v| !v.newer_on_server.is_empty()).await;
    r.core.send(Command::SendAnyway);
    let v = r.wait("sent", |v| v.stage == SendStage::Sent).await;
    assert_eq!(v.newer_on_server, "");
    let job = r.rclone.0.lock().unwrap().jobs.last().cloned().unwrap();
    assert!(job.trash.starts_with("20"), "{}", job.trash);
}

/// What a copy would remove is said before, and the trash is offered after.
#[tokio::test]
async fn removals_are_listed_and_the_trash_can_be_emptied() {
    let mut r = start(folder_server());
    r.rclone.0.lock().unwrap().preview = Preview {
        files: vec![
            pf("Band/Kept/01 - A.flac", Change::Same, 1_000),
            pf("Band/Renamed Old/01 - A.flac", Change::Removed, 2_000),
            pf("Band/Renamed Old/02 - B.flac", Change::Removed, 2_000),
        ],
    };
    r.core.send(Command::RefreshSend);
    let v = r
        .wait("compared", |v| v.stage == SendStage::Previewed)
        .await;
    assert_eq!(
        v.removing,
        "2 files on the server are not in your music folder (in \"Band/Renamed Old\"). \
         Sending moves them into the server's trash, where you can still get them back \
         until you empty it."
    );
    let p = v.preview.unwrap();
    assert_eq!((p.removed_files, p.files), (2, 0));
    assert!(v.trash.is_none());

    r.rclone.0.lock().unwrap().trash = 4_000;
    r.core.send(Command::StartSend);
    let v = r.wait("sent", |v| v.stage == SendStage::Sent).await;
    let t = v.trash.unwrap();
    assert_eq!((t.server_bytes, t.local_bytes, t.moved_now), (4_000, 0, 2));
    assert!(
        r.rclone
            .0
            .lock()
            .unwrap()
            .files
            .contains_key(".sloppy-trash/.ndignore")
    );

    // The music folder's trash too.
    let local = r.dir.path().join("Music/.sloppy-trash/x/Band");
    std::fs::create_dir_all(&local).unwrap();
    std::fs::write(local.join("old.flac"), [0u8; 300]).unwrap();
    r.core.send(Command::EmptyTrash);
    let v = r
        .wait("emptied", |v| v.notice == "The trash is empty.")
        .await;
    assert!(v.trash.is_none());
    assert_eq!(r.rclone.0.lock().unwrap().emptied, 1);
    assert!(!r.dir.path().join("Music/.sloppy-trash").exists());
    assert!(r.dir.path().join("Music").is_dir());
}

/// An empty (or unmounted) music folder never empties the server.
#[tokio::test]
async fn an_empty_music_folder_cannot_send() {
    let mut r = start(folder_server());
    r.rclone.0.lock().unwrap().preview = Preview {
        files: vec![pf("Band/Album/01 - A.flac", Change::Removed, 2_000)],
    };
    r.core.send(Command::RefreshSend);
    let v = r
        .wait("compared", |v| v.stage == SendStage::Previewed)
        .await;
    assert!(v.preview.is_none(), "no Send button");
    assert!(
        v.removing
            .starts_with("Your music folder has no music in it")
    );
    let jobs = r.rclone.0.lock().unwrap().jobs.len();
    r.core.send(Command::StartSend);
    r.core.send(Command::PreviewSend);
    r.wait("compared again", |v| v.stage == SendStage::Previewing)
        .await;
    r.wait("compared again", |v| v.stage == SendStage::Previewed)
        .await;
    assert_eq!(r.rclone.0.lock().unwrap().jobs.len(), jobs + 1);
}
