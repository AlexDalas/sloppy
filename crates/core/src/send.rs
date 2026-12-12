//! "Send to server": the send task. It owns the send screen's state,
//! checks and saves the server, previews and runs copies with an
//! [`Uploader`] (rclone in the app), and keeps passwords in [`Secrets`]
//! (the OS keychain in the app).
//!
//! Sending makes the server the same as the music folder; downloading
//! makes the music folder the same as the server (decision 0007, option
//! A). What either replaces or removes goes into a trash folder on that
//! side, emptied only when the user asks. A note on the server (the
//! stamp) says which computer sent last, so a computer that has not
//! downloaded another's changes is asked to download first.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sloppy_core_api::{
    Command, Event, ISSUES_URL, LastSent, Password, SendAlbum, SendAlbumState, SendPreview,
    SendProgress, SendStage, SendView, ServerForm, ServerKind, Setting, TrashView,
};
use sloppy_settings::{Server, Settings};
use sloppy_sync::{
    Change, Direction, Job, Preview, Remote, STAMP_FILE, Secret, SecretError, Secrets, SftpAuth,
    SftpTarget, SmbTarget, Stats, SyncError, TRASH_DIR, Target, Uploader, music_filters,
};
use sloppy_tools::CancellationToken;
use tokio::sync::mpsc;

use crate::EventSink;
use crate::music::Internal;

/// What the send task works with: the copying tool and the password store.
pub struct SendDeps<U, K> {
    pub uploader: U,
    pub secrets: K,
}

/// rclone reports progress every second (`--stats 1s`). This many reports
/// in a row with no new bytes, once bytes were moving, is a lost
/// connection (rclone keeps retrying; it carries on when it is back).
const STALLED_REPORTS: u32 = 20;

/// Results of work done off the task's loop.
enum Msg {
    Tested(Result<Tested, String>),
    Previewed(Direction, Result<Compared, SyncError>),
    Progress(Stats),
    Sent(Direction, Result<Copied, SyncError>),
    TrashEmptied(Result<(), String>),
}

/// A comparison, with what the server says about itself.
struct Compared {
    preview: Preview,
    /// The server's stamp (`None`: none yet, or it could not be read).
    stamp: Option<Stamp>,
    /// Bytes in the server's trash.
    trash: u64,
}

/// A finished copy.
struct Copied {
    sent: sloppy_sync::Sent,
    /// Bytes in the server's trash afterwards.
    trash: u64,
}

/// The note a send leaves on the server ([`STAMP_FILE`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Stamp {
    /// New for every send.
    id: String,
    /// The computer that sent, as its owner named it.
    computer: String,
    at_unix: u64,
}

struct Tested {
    target: Target,
    form: ServerForm,
    /// `SHA256:...` of an SFTP server pinned now.
    fingerprint: String,
    /// The keychain refused the password: it is kept until the app closes.
    kept_for_now: bool,
}

/// The last send, kept between runs in the app's data folder.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SavedLast {
    server: String,
    at_unix: u64,
    files: u64,
    bytes: u64,
    complete: bool,
}

pub(crate) fn spawn<U: Uploader, K: Secrets>(
    runtime: &tokio::runtime::Handle,
    deps: SendDeps<U, K>,
    settings: &Settings,
    state_file: PathBuf,
    sink: Arc<dyn EventSink>,
    itx: mpsc::UnboundedSender<Internal>,
) -> (mpsc::UnboundedSender<Command>, mpsc::UnboundedSender<()>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let (ctx, crx) = mpsc::unbounded_channel();
    let (mtx, mrx) = mpsc::unbounded_channel();
    let state_file_for_seen = state_file.clone();
    let mut task = SendTask {
        deps: Arc::new(deps),
        server: settings.server.clone(),
        music: settings.general.music_folder(),
        state_file,
        view: SendView::default(),
        sink,
        itx,
        mtx,
        cancel: None,
        job: 0,
        last: None,
        files: HashMap::new(),
        copied_bytes: Vec::new(),
        still: (0, 0),
        ssh_dir: directories::BaseDirs::new().map(|b| b.home_dir().join(".ssh")),
        seen: None,
        seen_file: state_file_seen(&state_file_for_seen),
        stamp: None,
        server_trash: 0,
        to_trash: 0,
        moved_now: 0,
        new_stamp: None,
    };
    task.seen = std::fs::read_to_string(&task.seen_file)
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());
    task.last = task.load_last();
    task.reset_view();
    runtime.spawn(task.run(rx, mrx, crx));
    (tx, ctx)
}

struct SendTask<U, K> {
    deps: Arc<SendDeps<U, K>>,
    server: Server,
    music: Option<PathBuf>,
    state_file: PathBuf,
    view: SendView,
    sink: Arc<dyn EventSink>,
    itx: mpsc::UnboundedSender<Internal>,
    mtx: mpsc::UnboundedSender<(u64, Msg)>,
    /// The check, preview or send running now.
    cancel: Option<CancellationToken>,
    /// Number of the job running now; results of older (cancelled) jobs
    /// are dropped.
    job: u64,
    last: Option<SavedLast>,
    /// The files the last comparison found to copy: album (index in
    /// `view.albums`) and size, by path. Files done are removed.
    files: HashMap<String, (usize, u64)>,
    /// Bytes of whole files copied, per album.
    copied_bytes: Vec<u64>,
    /// Bytes at the last progress report, and how many reports in a row
    /// had no new bytes (see `STALLED_REPORTS`).
    still: (u64, u32),
    ssh_dir: Option<PathBuf>,
    /// The stamp this computer last sent or downloaded.
    seen: Option<String>,
    seen_file: PathBuf,
    /// The server's stamp at the last comparison.
    stamp: Option<Stamp>,
    server_trash: u64,
    /// Files the copy on offer would move into a trash.
    to_trash: usize,
    /// Files the last copy moved into a trash (shown until the next one).
    moved_now: usize,
    /// The stamp the send under way leaves on the server.
    new_stamp: Option<Stamp>,
}

/// Where the last stamp seen is kept, next to the last send.
fn state_file_seen(state_file: &Path) -> PathBuf {
    state_file.with_file_name("sync-seen.txt")
}

impl<U: Uploader, K: Secrets> SendTask<U, K> {
    async fn run(
        mut self,
        mut rx: mpsc::UnboundedReceiver<Command>,
        mut mrx: mpsc::UnboundedReceiver<(u64, Msg)>,
        mut changed: mpsc::UnboundedReceiver<()>,
    ) {
        // The saved server, for the settings screen.
        self.emit();
        loop {
            tokio::select! {
                c = rx.recv() => match c {
                    Some(c) => self.command(c).await,
                    None => break,
                },
                Some((job, m)) = mrx.recv() => {
                    if job == self.job {
                        self.message(m);
                    }
                }
                Some(()) = changed.recv() => {
                    // Several changes at once are one comparison.
                    while changed.try_recv().is_ok() {}
                    self.music_changed();
                }
            }
        }
        if let Some(c) = self.cancel.take() {
            c.cancel();
        }
    }

    /// Start a new job: the old one (if any) is stopped and its result
    /// will be ignored.
    fn new_job(&mut self) -> (u64, CancellationToken) {
        if let Some(c) = self.cancel.take() {
            c.cancel();
        }
        self.job += 1;
        let cancel = CancellationToken::new();
        self.cancel = Some(cancel.clone());
        (self.job, cancel)
    }

    /// The music folder changed (a rip was filed): a comparison already on
    /// screen is done again, so a new album shows up as one to send. A send,
    /// a check, a problem or a fetch question is left alone.
    fn music_changed(&mut self) {
        let shown = match self.view.stage {
            SendStage::Previewed => !self.view.bringing,
            SendStage::Sent | SendStage::Ready => true,
            _ => false,
        };
        if shown && self.server.target.is_some() && !self.busy() {
            self.start_preview();
            self.emit();
        }
    }

    fn busy(&self) -> bool {
        matches!(
            self.view.stage,
            SendStage::Testing | SendStage::Previewing | SendStage::Sending | SendStage::Fetching
        )
    }

    fn emit(&self) {
        self.sink.send(Event::Send(Box::new(self.view.clone())));
    }

    /// The view for the saved server, with nothing running.
    fn reset_view(&mut self) {
        let target = self.server.target.clone();
        self.view.server = target.as_ref().map(form_of);
        self.view.server_text = target.as_ref().map(Target::describe).unwrap_or_default();
        // Saved when the server was checked (not read here: the keychain
        // can block or ask to be unlocked).
        self.view.has_password = target.as_ref().is_some_and(Target::wants_password);
        self.view.default_key_file = self
            .ssh_dir
            .as_deref()
            .map(SftpAuth::usual)
            .and_then(|a| match a {
                SftpAuth::Key { file } => Some(file.display().to_string()),
                _ => None,
            })
            .unwrap_or_default();
        self.view.stage = if target.is_some() {
            SendStage::Ready
        } else {
            SendStage::NotSetUp
        };
        self.view.status = match &target {
            Some(_) => String::new(),
            None => "Set up the server your music goes to.".into(),
        };
        self.view.detail.clear();
        self.view.notice.clear();
        self.view.bringing = false;
        self.view.preview = None;
        self.view.progress = None;
        self.view.warning.clear();
        self.view.problems.clear();
        self.view.fetch_offer = None;
        self.view.nothing_to_fetch = false;
        self.view.newer_on_server.clear();
        self.view.removing.clear();
        self.set_albums(Vec::new(), HashMap::new());
        self.refresh_trash();
        self.view.last_sent = self
            .last
            .as_ref()
            .filter(|l| l.server == self.view.server_text)
            .map(|l| LastSent {
                at_unix: l.at_unix,
                files: l.files,
                bytes: l.bytes,
                complete: l.complete,
            });
    }

    async fn command(&mut self, c: Command) {
        match c {
            Command::RefreshSend => {
                if self.view.stage == SendStage::Ready {
                    self.start_preview();
                }
                self.emit();
            }
            Command::SaveServer { server, password } => {
                // A comparison is dropped; a send or a check is not.
                if matches!(self.view.stage, SendStage::Testing | SendStage::Sending) {
                    return;
                }
                self.start_test(server, password);
                self.emit();
            }
            Command::ForgetServer => {
                if let Some(c) = self.cancel.take() {
                    c.cancel();
                }
                self.job += 1;
                if let Some(k) = self.server.target.as_ref().and_then(Target::secret_key) {
                    let secrets = Arc::clone(&self.deps);
                    let _ = tokio::task::spawn_blocking(move || secrets.secrets.delete(&k)).await;
                }
                self.server.target = None;
                let _ = self.itx.send(Internal::ServerSaved(self.server.clone()));
                self.reset_view();
                self.view.setup_problem.clear();
                self.emit();
            }
            Command::PreviewSend => {
                if !self.busy() {
                    self.start_preview();
                    self.emit();
                }
            }
            Command::StartSend => {
                // Only a send on offer (an empty music folder has none).
                if !self.busy()
                    && self.view.newer_on_server.is_empty()
                    && self.view.preview.is_some()
                {
                    self.start_send();
                    self.emit();
                }
            }
            Command::SendAnyway => {
                if !self.busy()
                    && self.view.stage == SendStage::Previewed
                    && !self.view.bringing
                    && self.view.preview.is_some()
                {
                    self.view.newer_on_server.clear();
                    self.start_send();
                    self.emit();
                }
            }
            Command::EmptyTrash => {
                if !self.busy() {
                    self.empty_trash();
                    self.emit();
                }
            }
            Command::PreviewFetch => {
                if !self.busy() {
                    self.view.notice.clear();
                    self.compare(Direction::Fetch);
                    self.emit();
                }
            }
            Command::StartFetch => {
                if !self.busy()
                    && let Some(offer) = self.view.fetch_offer.take()
                {
                    self.copy(Direction::Fetch, offer.bytes);
                    self.emit();
                }
            }
            Command::DismissFetch => {
                let looking = self.view.bringing && self.view.stage == SendStage::Previewing;
                if self.view.bringing && (looking || !self.busy()) {
                    if let Some(c) = self.cancel.take() {
                        c.cancel();
                    }
                    self.job += 1;
                    self.view.bringing = false;
                    self.view.fetch_offer = None;
                    self.start_preview();
                    self.emit();
                }
            }
            Command::StopSend => {
                if let Some(c) = &self.cancel {
                    c.cancel();
                }
            }
            Command::SetSetting(Setting::BandwidthLimit(limit)) => {
                self.server.bandwidth_limit = limit;
            }
            Command::SetSetting(Setting::MusicFolder(p)) => {
                self.music = Some(p);
                if !self.busy() {
                    self.reset_view();
                    self.emit();
                }
            }
            _ => {}
        }
    }

    fn message(&mut self, m: Msg) {
        match m {
            Msg::Tested(r) => {
                self.cancel = None;
                match r {
                    Ok(t) => {
                        self.server.target = Some(t.target);
                        let _ = self.itx.send(Internal::ServerSaved(self.server.clone()));
                        self.reset_view();
                        self.view.server = Some(t.form);
                        self.view.setup_problem.clear();
                        self.view.notice = if t.fingerprint.is_empty() {
                            format!(
                                "Connected to {}. Your music will be sent there.",
                                self.view.server_text
                            )
                        } else {
                            format!(
                                "Connected to {}. Your music will be sent there. The \
                                 server's identity ({}) is remembered; the app will refuse \
                                 to send if it ever changes.",
                                self.view.server_text, t.fingerprint
                            )
                        };
                        if t.kept_for_now {
                            self.view.notice.push_str(
                                " The password could not be saved in this computer's \
                                 password store (keychain), so the app will ask for it \
                                 again after it is closed.",
                            );
                        }
                        // What happens next: the comparison starts at once.
                        self.start_preview();
                    }
                    Err(problem) => {
                        self.reset_view();
                        self.view.setup_problem = problem;
                    }
                }
            }
            Msg::Previewed(Direction::Fetch, r) => {
                self.cancel = None;
                match r {
                    Ok(c) => {
                        let p = c.preview;
                        self.stamp = c.stamp;
                        self.server_trash = c.trash;
                        let summary = summarise(&p);
                        self.to_trash = summary.replaced_files + summary.removed_files;
                        self.view.removing = removing_words(&summary, Direction::Fetch);
                        self.refresh_trash();
                        let (albums, files) = albums_of(&p);
                        self.set_albums(albums, files);
                        self.view.stage = SendStage::Previewed;
                        if summary.files == 0 && summary.removed_files == 0 {
                            self.view.nothing_to_fetch = true;
                            self.view.status = "Nothing to bring".into();
                            self.view.detail =
                                "This computer already has all the music on the server.".into();
                        } else {
                            let albums = summary.new_albums + summary.changed_albums;
                            self.view.status = if albums > 0 {
                                format!("{} to download", count(albums, "album"))
                            } else {
                                "This computer has music the server does not".into()
                            };
                            self.view.detail = if summary.files > 0 {
                                format!(
                                    "{} ({}) that this computer does not have, or has \
                                     differently.",
                                    bytes_text(summary.bytes),
                                    count(summary.files, "file"),
                                )
                            } else {
                                String::new()
                            };
                            self.view.fetch_offer = Some(summary);
                        }
                    }
                    Err(e) => self.failed(&e),
                }
            }
            Msg::Previewed(Direction::Send, r) => {
                self.cancel = None;
                match r {
                    Ok(c) => {
                        let p = c.preview;
                        self.server_trash = c.trash;
                        self.view.newer_on_server = match &c.stamp {
                            Some(st) if self.seen.as_deref() != Some(st.id.as_str()) => {
                                newer_words(st)
                            }
                            _ => String::new(),
                        };
                        self.stamp = c.stamp;
                        self.view.warning = match self.server.target {
                            Some(Target::Smb(_)) => share_warning(&p),
                            _ => String::new(),
                        };
                        let summary = summarise(&p);
                        self.to_trash = summary.replaced_files + summary.removed_files;
                        self.view.removing = removing_words(&summary, Direction::Send);
                        self.refresh_trash();
                        let (albums, files) = albums_of(&p);
                        self.set_albums(albums, files);
                        (self.view.status, self.view.detail) = preview_words(&summary);
                        let empty_here = summary.files == 0
                            && summary.same_albums == 0
                            && summary.removed_files > 0;
                        if empty_here {
                            // An empty (or missing, unmounted) music folder
                            // must not empty the server: no Send button.
                            self.view.removing = "Your music folder has no music in it, so \
                                sending would move everything on the server into its trash. \
                                Check the music folder in Settings, or download the music \
                                from the server instead."
                                .into();
                            self.view.preview = None;
                        } else {
                            self.view.preview = Some(summary);
                        }
                        self.view.stage = SendStage::Previewed;
                    }
                    Err(e) => self.failed(&e),
                }
            }
            Msg::TrashEmptied(r) => {
                self.cancel = None;
                match r {
                    Ok(()) => {
                        self.server_trash = 0;
                        self.moved_now = 0;
                        self.view.notice = "The trash is empty.".into();
                    }
                    Err(e) => {
                        self.view.notice.clear();
                        self.view.warning = e;
                    }
                }
                self.refresh_trash();
            }
            Msg::Progress(s) => {
                if matches!(self.view.stage, SendStage::Sending | SendStage::Fetching) {
                    self.album_progress(&s);
                    let mut p = progress_of(&s);
                    if self.stalled(s.bytes) {
                        // rclone's speed and time left only drift while it
                        // waits: say what is going on instead.
                        p.speed.clear();
                        p.left = "Waiting for the connection...".into();
                        self.view.warning = if self.view.stage == SendStage::Sending {
                            "The connection to the server was lost. The send carries on by itself when it is back; nothing needs to be done. Press Stop to send later instead."
                        } else {
                            "The connection to the server was lost. The copy carries on by itself when it is back; nothing needs to be done. Press Stop to copy later instead."
                        }
                        .into();
                    } else {
                        self.view.warning.clear();
                    }
                    self.view.progress = Some(p);
                }
            }
            Msg::Sent(Direction::Fetch, r) => {
                self.cancel = None;
                self.view.progress = None;
                self.view.removing.clear();
                match r {
                    Ok(Copied { sent: got, trash }) => {
                        self.server_trash = trash;
                        if got.failed.is_empty()
                            && let Some(id) = self.stamp.as_ref().map(|s| s.id.clone())
                        {
                            self.save_seen(id);
                        }
                        self.moved_now = self.to_trash;
                        let files = got.new_files + got.replaced_files;
                        self.view.stage = SendStage::Sent;
                        self.albums_finished(Some(&got.failed));
                        self.view.problems = problems(&got.failed);
                        let albums = self.albums_copied();
                        self.view.status = if !got.failed.is_empty() {
                            format!(
                                "Downloaded, but {} could not be copied",
                                count(got.failed.len(), "file")
                            )
                        } else if albums > 0 {
                            format!("Downloaded {}", count(albums, "album"))
                        } else {
                            "This computer matches the server".into()
                        };
                        self.view.detail = if files > 0 {
                            format!(
                                "{} ({}), now in your music folder.",
                                bytes_text(got.bytes),
                                count(files as usize, "file")
                            )
                        } else {
                            String::new()
                        };
                        self.refresh_trash();
                    }
                    Err(e) => {
                        self.albums_finished(None);
                        self.failed(&e);
                    }
                }
            }
            Msg::Sent(Direction::Send, r) => {
                self.cancel = None;
                self.view.removing.clear();
                match r {
                    Ok(Copied { sent, trash }) => {
                        self.server_trash = trash;
                        if let Some(st) = self.new_stamp.take() {
                            self.save_seen(st.id.clone());
                            self.stamp = Some(st);
                        }
                        self.view.newer_on_server.clear();
                        self.moved_now = self.to_trash;
                        self.refresh_trash();
                        let files = sent.new_files + sent.replaced_files;
                        self.view.stage = SendStage::Sent;
                        self.view.progress = None;
                        self.view.preview = None;
                        self.albums_finished(Some(&sent.failed));
                        self.view.problems = problems(&sent.failed);
                        let albums = self.albums_copied();
                        (self.view.status, self.view.detail) = if !sent.failed.is_empty() {
                            (
                                format!(
                                    "Sent, but {} could not be sent",
                                    count(sent.failed.len(), "file")
                                ),
                                format!(
                                    "The rest ({}, {}) is on the server.",
                                    bytes_text(sent.bytes),
                                    count(files as usize, "file"),
                                ),
                            )
                        } else if files == 0 && self.moved_now > 0 {
                            (
                                "The server matches this computer".into(),
                                "Nothing needed sending.".into(),
                            )
                        } else if files == 0 {
                            (
                                "Everything is on the server".into(),
                                "Nothing needed sending.".into(),
                            )
                        } else {
                            (
                                format!("Sent {}", count(albums, "album")),
                                format!(
                                    "{} ({}). Media servers pick new music up on their own.",
                                    bytes_text(sent.bytes),
                                    count(files as usize, "file")
                                ),
                            )
                        };
                        if files > 0 {
                            self.save_last(files, sent.bytes, sent.failed.is_empty());
                        }
                    }
                    Err(e) => {
                        let progress = self.view.progress.take();
                        if let Some(p) = progress.filter(|p| p.files > 0) {
                            self.save_last(p.files, p.bytes, false);
                        }
                        self.albums_finished(None);
                        self.failed(&e);
                    }
                }
            }
        }
        self.emit();
    }

    /// Remember the stamp this computer is now up to date with.
    fn save_seen(&mut self, id: String) {
        let tmp = self.seen_file.with_extension("txt.tmp");
        let written = self
            .seen_file
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&tmp, &id))
            .and_then(|()| std::fs::rename(&tmp, &self.seen_file));
        if let Err(e) = written {
            tracing::warn!(error = %e, "last sync stamp not saved");
        }
        self.seen = Some(id);
    }

    /// The trash sizes, for the screen.
    fn refresh_trash(&mut self) {
        let local = self
            .music
            .as_ref()
            .map_or(0, |m| dir_size(&m.join(TRASH_DIR)));
        self.view.trash = (local > 0 || self.server_trash > 0).then_some(TrashView {
            server_bytes: self.server_trash,
            local_bytes: local,
            moved_now: self.moved_now,
        });
    }

    /// Empty both trash folders (the user asked, and confirmed).
    fn empty_trash(&mut self) {
        let Some((target, music, _)) = self.job_parts() else {
            return;
        };
        let (id, cancel) = self.new_job();
        let deps = Arc::clone(&self.deps);
        let tx = self.mtx.clone();
        self.view.notice = "Emptying the trash...".into();
        tokio::spawn(async move {
            let r = async {
                if music.join(TRASH_DIR).is_dir() {
                    // Only the app's own trash folder in the music folder.
                    tokio::fs::remove_dir_all(music.join(TRASH_DIR))
                        .await
                        .map_err(|e| {
                            format!("The trash in your music folder could not be emptied: {e}")
                        })?;
                }
                let remote = Self::remote(&deps, &target)
                    .await
                    .map_err(|e| words(&e, Some(&target)))?;
                deps.uploader
                    .empty_trash(&remote, cancel)
                    .await
                    .map_err(|e| words(&e, Some(&target)))
            }
            .await;
            let _ = tx.send((id, Msg::TrashEmptied(r)));
        });
    }

    fn failed(&mut self, e: &SyncError) {
        let was = self.view.stage;
        self.view.stage = SendStage::Failed;
        self.view.progress = None;
        let stopped = matches!(e, SyncError::Cancelled);
        let bringing = self.view.bringing;
        self.view.status = match (was, bringing, stopped) {
            (SendStage::Previewing, false, _) => "Could not compare with the server",
            (SendStage::Previewing, true, _) => "Could not look on the server",
            (_, false, true) => "Sending stopped",
            (_, true, true) => "Bringing music stopped",
            (_, false, false) => "Sending did not finish",
            (_, true, false) => "Bringing music did not finish",
        }
        .into();
        self.view.detail = if stopped && bringing {
            "What was copied stays in your music folder.".into()
        } else {
            words(e, self.server.target.as_ref())
        };
        tracing::warn!(error = %e, "send to server");
    }

    /// The albums a comparison found, and their files.
    fn set_albums(&mut self, albums: Vec<SendAlbum>, files: HashMap<String, (usize, u64)>) {
        self.copied_bytes = vec![0; albums.len()];
        self.view.albums = albums;
        self.files = files;
    }

    /// Files that arrived, and files part-way through.
    fn album_progress(&mut self, s: &Stats) {
        for path in &s.copied {
            if let Some((i, size)) = self.files.remove(path)
                && let Some(a) = self.view.albums.get_mut(i)
            {
                a.done_files += 1;
                self.copied_bytes[i] += size;
            }
        }
        let mut moving = vec![0u64; self.view.albums.len()];
        let mut busy = vec![false; self.view.albums.len()];
        for f in &s.in_flight {
            if let Some((i, _)) = self.files.get(&f.path) {
                moving[*i] += f.bytes;
                busy[*i] = true;
            }
        }
        for (i, a) in self.view.albums.iter_mut().enumerate() {
            a.done_bytes = (self.copied_bytes[i] + moving[i]).min(a.bytes);
            a.state = if a.done_files >= a.files {
                SendAlbumState::Copied
            } else if busy[i] || a.done_files > 0 {
                SendAlbumState::Copying
            } else {
                SendAlbumState::ToCopy
            };
        }
    }

    /// A copy ended: with the files that failed (it ran to the end), or
    /// stopped or failed as a whole (`None`).
    fn albums_finished(&mut self, failed: Option<&[(Option<String>, String)]>) {
        let Some(failed) = failed else {
            for (i, a) in self.view.albums.iter_mut().enumerate() {
                a.done_bytes = self.copied_bytes[i].min(a.bytes);
                a.state = if a.done_files >= a.files {
                    SendAlbumState::Copied
                } else {
                    SendAlbumState::Stopped
                };
            }
            return;
        };
        for (path, _) in failed {
            if let Some((i, _)) = path.as_ref().and_then(|p| self.files.remove(p))
                && let Some(a) = self.view.albums.get_mut(i)
            {
                a.failed_files += 1;
            }
        }
        for a in &mut self.view.albums {
            if a.failed_files > 0 {
                a.state = SendAlbumState::Failed;
                a.done_files = a.files - a.failed_files.min(a.files);
            } else {
                a.state = SendAlbumState::Copied;
                a.done_files = a.files;
                a.done_bytes = a.bytes;
            }
        }
        self.files.clear();
    }

    fn albums_copied(&self) -> usize {
        self.view
            .albums
            .iter()
            .filter(|a| a.state == SendAlbumState::Copied)
            .count()
    }

    fn start_test(&mut self, form: ServerForm, password: Option<Password>) {
        self.view.setup_problem.clear();
        let mut target = match target_of(&form, self.music.as_deref()) {
            Ok(t) => t,
            Err(problem) => {
                self.view.setup_problem = problem;
                return;
            }
        };
        // Same SFTP server as saved: keep its pinned identity.
        if let (Target::Sftp(new), Some(Target::Sftp(old))) = (&mut target, &self.server.target)
            && new.host == old.host
            && new.port == old.port
        {
            new.host_keys = old.host_keys.clone();
        }
        let old_key = self.server.target.as_ref().and_then(Target::secret_key);
        self.view.stage = SendStage::Testing;
        self.view.status = "Checking the server...".into();
        let (id, cancel) = self.new_job();
        let deps = Arc::clone(&self.deps);
        let tx = self.mtx.clone();
        tokio::spawn(async move {
            let r = test_server(&deps, target, form, password, old_key, cancel).await;
            let _ = tx.send((id, Msg::Tested(r)));
        });
    }

    /// The remote for the saved server, with its password from the
    /// keychain.
    async fn remote(deps: &Arc<SendDeps<U, K>>, target: &Target) -> Result<Remote, SyncError> {
        let obscured = match target.secret_key().filter(|_| target.wants_password()) {
            Some(key) => {
                let d = Arc::clone(deps);
                let got = tokio::task::spawn_blocking(move || d.secrets.get(&key))
                    .await
                    .map_err(|e| SyncError::Failed {
                        code: None,
                        message: e.to_string(),
                    })?;
                match got {
                    Ok(Some(p)) => Some(deps.uploader.obscure(&p).await?),
                    Ok(None) => return Err(SyncError::Login("no saved password".into())),
                    Err(e) => {
                        return Err(SyncError::Failed {
                            code: None,
                            message: e.to_string(),
                        });
                    }
                }
            }
            None => None,
        };
        Ok(Remote::new(target, obscured.as_deref()))
    }

    fn job_parts(&mut self) -> Option<(Target, PathBuf, Option<String>)> {
        let Some(target) = self.server.target.clone() else {
            self.view.stage = SendStage::NotSetUp;
            return None;
        };
        let Some(music) = self.music.clone().filter(|m| m.is_dir()) else {
            self.view.stage = SendStage::Failed;
            self.view.status = "Your music folder cannot be found. Choose it in Settings.".into();
            return None;
        };
        Some((target, music, self.server.bandwidth_limit.clone()))
    }

    fn start_preview(&mut self) {
        self.compare(Direction::Send);
    }

    fn compare(&mut self, direction: Direction) {
        let Some((target, music, bwlimit)) = self.job_parts() else {
            return;
        };
        self.view.stage = SendStage::Previewing;
        self.view.bringing = direction == Direction::Fetch;
        let (status, detail) = match direction {
            Direction::Send => (
                "Comparing with the server",
                "Looking for music that is not on the server yet...",
            ),
            Direction::Fetch => (
                "Looking on the server",
                "Finding music that is on the server but not on this computer...",
            ),
        };
        self.view.status = status.into();
        self.view.detail = detail.into();
        self.set_albums(Vec::new(), HashMap::new());
        self.view.preview = None;
        self.view.fetch_offer = None;
        self.view.warning.clear();
        self.view.problems.clear();
        self.view.nothing_to_fetch = false;
        self.view.newer_on_server.clear();
        self.view.removing.clear();
        self.moved_now = 0;
        let (id, cancel) = self.new_job();
        let deps = Arc::clone(&self.deps);
        let tx = self.mtx.clone();
        tokio::spawn(async move {
            let r = async {
                let remote = Self::remote(&deps, &target).await?;
                let job = job(music, remote.clone(), bwlimit, direction, String::new());
                let preview = deps.uploader.preview(&job, cancel.clone()).await?;
                let stamp = match deps
                    .uploader
                    .read_file(&remote, STAMP_FILE, cancel.clone())
                    .await
                {
                    Ok(b) => b.and_then(|b| serde_json::from_slice::<Stamp>(&b).ok()),
                    Err(e) => {
                        tracing::warn!(error = %e, "server stamp not read");
                        None
                    }
                };
                let trash = deps
                    .uploader
                    .trash_size(&remote, cancel)
                    .await
                    .inspect_err(|e| tracing::warn!(error = %e, "server trash not measured"))
                    .unwrap_or(0);
                Ok(Compared {
                    preview,
                    stamp,
                    trash,
                })
            }
            .await;
            let _ = tx.send((id, Msg::Previewed(direction, r)));
        });
    }

    /// Count reports with no new bytes; true once the connection looks lost.
    fn stalled(&mut self, bytes: u64) -> bool {
        let (last, still) = self.still;
        self.still = if bytes > last {
            (bytes, 0)
        } else if bytes > 0 {
            (last, still.saturating_add(1))
        } else {
            (0, 0)
        };
        self.still.1 >= STALLED_REPORTS
    }

    fn start_send(&mut self) {
        let total = self.view.preview.as_ref().map_or(0, |p| p.bytes);
        self.copy(Direction::Send, total);
    }

    fn copy(&mut self, direction: Direction, total: u64) {
        let Some((target, music, bwlimit)) = self.job_parts() else {
            return;
        };
        let albums = count(self.view.albums.len(), "album");
        (self.view.stage, self.view.status) = match direction {
            Direction::Send => (SendStage::Sending, format!("Sending {albums}")),
            Direction::Fetch => (
                SendStage::Fetching,
                format!("Bringing {albums} to this computer"),
            ),
        };
        self.view.detail.clear();
        self.view.notice.clear();
        self.view.warning.clear();
        self.view.problems.clear();
        self.still = (0, 0);
        self.view.fetch_offer = None;
        self.view.nothing_to_fetch = false;
        self.view.progress = Some(SendProgress {
            total_bytes: total,
            ..SendProgress::default()
        });
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let trash = trash_name(now);
        let stamp = (direction == Direction::Send).then(|| Stamp {
            id: format!("{now:x}-{:x}", std::process::id()),
            computer: computer_name(),
            at_unix: now,
        });
        self.new_stamp = stamp.clone();
        let moves = self.to_trash > 0;
        let (id, cancel) = self.new_job();
        let deps = Arc::clone(&self.deps);
        let tx = self.mtx.clone();
        tokio::spawn(async move {
            let (ptx, mut prx) = mpsc::unbounded_channel();
            let fwd = tx.clone();
            let forward = tokio::spawn(async move {
                while let Some(s) = prx.recv().await {
                    let _ = fwd.send((id, Msg::Progress(s)));
                }
            });
            let r = async {
                let remote = Self::remote(&deps, &target).await?;
                let job = job(music, remote.clone(), bwlimit, direction, trash);
                let sent = deps.uploader.send(&job, ptx, cancel.clone()).await?;
                if let Some(st) = stamp.filter(|_| sent.failed.is_empty())
                    && let Ok(bytes) = serde_json::to_vec(&st)
                    && let Err(e) = deps
                        .uploader
                        .write_file(&remote, STAMP_FILE, bytes, cancel.clone())
                        .await
                {
                    tracing::warn!(error = %e, "server stamp not written");
                }
                if moves && direction == Direction::Send {
                    // Navidrome leaves folders with this file out.
                    let ignore = format!("{TRASH_DIR}/.ndignore");
                    if let Err(e) = deps
                        .uploader
                        .write_file(&remote, &ignore, Vec::new(), cancel.clone())
                        .await
                    {
                        tracing::warn!(error = %e, "server trash not hidden from Navidrome");
                    }
                }
                let trash = deps.uploader.trash_size(&remote, cancel).await.unwrap_or(0);
                Ok(Copied { sent, trash })
            }
            .await;
            let _ = forward.await;
            let _ = tx.send((id, Msg::Sent(direction, r)));
        });
    }

    fn load_last(&self) -> Option<SavedLast> {
        let text = std::fs::read_to_string(&self.state_file).ok()?;
        serde_json::from_str(&text).ok()
    }

    fn save_last(&mut self, files: u64, bytes: u64, complete: bool) {
        let last = SavedLast {
            server: self.view.server_text.clone(),
            at_unix: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
            files,
            bytes,
            complete,
        };
        self.view.last_sent = Some(LastSent {
            at_unix: last.at_unix,
            files,
            bytes,
            complete,
        });
        if let Ok(text) = serde_json::to_string(&last) {
            let tmp = self.state_file.with_extension("json.tmp");
            let written = self
                .state_file
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::write(&tmp, text))
                .and_then(|()| std::fs::rename(&tmp, &self.state_file));
            if let Err(e) = written {
                tracing::warn!(error = %e, "last send not saved");
            }
        }
        self.last = Some(last);
    }
}

fn job(
    music: PathBuf,
    remote: Remote,
    bwlimit: Option<String>,
    direction: Direction,
    trash: String,
) -> Job {
    Job {
        source: music,
        remote,
        direction,
        filters: music_filters(),
        bwlimit,
        trash,
    }
}

/// Bytes in a folder and everything under it (0 when it is not there).
fn dir_size(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_size(&e.path()),
            Ok(t) if t.is_file() => e.metadata().map_or(0, |m| m.len()),
            _ => 0,
        })
        .sum()
}

/// This computer's name, for the stamp.
fn computer_name() -> String {
    std::env::var("COMPUTERNAME")
        .ok()
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "another computer".into())
}

/// (year, month 1-12, day) of a Unix time (UTC).
fn civil(unix: u64) -> (i64, u32, u32) {
    // Howard Hinnant's days_from_civil, inverted.
    let z = i64::try_from(unix / 86_400).unwrap_or(0) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = u32::try_from(doy - (153 * mp + 2) / 5 + 1).unwrap_or(1);
    let m = u32::try_from(if mp < 10 { mp + 3 } else { mp - 9 }).unwrap_or(1);
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// The trash folder for a copy: its date and time (UTC), so folders sort
/// by age and say when they were made.
fn trash_name(unix: u64) -> String {
    let (y, m, d) = civil(unix);
    let s = unix % 86_400;
    format!(
        "{y}-{m:02}-{d:02} {:02}.{:02}.{:02}",
        s / 3600,
        s % 3600 / 60,
        s % 60
    )
}

/// "11 Dec 2026".
fn day_text(unix: u64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (y, m, d) = civil(unix);
    let month = MONTHS
        .get(usize::try_from(m).unwrap_or(1).saturating_sub(1))
        .copied()
        .unwrap_or("");
    format!("{d} {month} {y}")
}

/// Why sending now is not a good idea.
fn newer_words(st: &Stamp) -> String {
    format!(
        "{} sent music to the server on {}, after this computer last downloaded. Download \
         it first: sending now would replace those changes with what is here (the old \
         files would go into the server's trash).",
        st.computer,
        day_text(st.at_unix)
    )
}

/// What a copy would move into a trash, in plain words (empty: nothing).
fn removing_words(p: &SendPreview, direction: Direction) -> String {
    if p.removed_files == 0 {
        return String::new();
    }
    const SHOWN: usize = 3;
    let mut albums: Vec<String> = p
        .removed_albums
        .iter()
        .take(SHOWN)
        .map(|a| format!("\"{a}\""))
        .collect();
    if p.removed_albums.len() > SHOWN {
        albums.push(format!("{} more", p.removed_albums.len() - SHOWN));
    }
    let one = p.removed_files == 1;
    let (place, other, verb, trash) = match direction {
        Direction::Send => (
            "on the server",
            "in your music folder",
            "Sending",
            "the server's trash",
        ),
        Direction::Fetch => (
            "in your music folder",
            "on the server",
            "Downloading",
            "the trash in your music folder",
        ),
    };
    format!(
        "{} {place} {} not {other} (in {}). {verb} moves {} into {trash}, where you can \
         still get {} back until you empty it.",
        count(p.removed_files, "file"),
        if one { "is" } else { "are" },
        albums.join(", "),
        if one { "it" } else { "them" },
        if one { "it" } else { "them" },
    )
}

/// Check a server: its password (typed now or saved), its identity (SFTP,
/// pinned on first connect), reach, list and write. The password is saved
/// only when everything works.
async fn test_server<U: Uploader, K: Secrets>(
    deps: &Arc<SendDeps<U, K>>,
    mut target: Target,
    form: ServerForm,
    password: Option<Password>,
    old_key: Option<String>,
    cancel: CancellationToken,
) -> Result<Tested, String> {
    let key = target.secret_key();
    let typed = password
        .filter(|p| !p.0.is_empty())
        .map(|p| Secret::new(p.0));
    let password = match (&typed, target.wants_password(), &key) {
        (Some(p), true, _) => Some(p.clone()),
        (None, true, Some(k)) => {
            let d = Arc::clone(deps);
            let k = k.clone();
            match tokio::task::spawn_blocking(move || d.secrets.get(&k)).await {
                Ok(Ok(Some(p))) => Some(p),
                Ok(Err(e)) => {
                    tracing::warn!(error = %e, "keychain");
                    return Err(KEYCHAIN.into());
                }
                _ => return Err("Type the password for this user.".into()),
            }
        }
        _ => None,
    };
    let obscured = match &password {
        Some(p) => Some(
            deps.uploader
                .obscure(p)
                .await
                .map_err(|e| words(&e, Some(&target)))?,
        ),
        None => None,
    };
    let mut fingerprint = String::new();
    if let Target::Sftp(t) = &mut target
        && t.host_keys.is_empty()
    {
        let remote = Remote::new(&Target::Sftp(t.clone()), obscured.as_deref());
        let pinned = deps
            .uploader
            .pin_host(&remote, cancel.clone())
            .await
            .map_err(|e| words(&e, Some(&Target::Sftp(t.clone()))))?;
        t.host_keys = pinned.keys;
        fingerprint = pinned.fingerprint;
    }
    let remote = Remote::new(&target, obscured.as_deref());
    deps.uploader
        .check(&remote, cancel)
        .await
        .map_err(|e| words(&e, Some(&target)))?;
    let mut kept_for_now = false;
    if let (Some(p), Some(k)) = (password.filter(|_| typed.is_some()), key.clone()) {
        let d = Arc::clone(deps);
        match tokio::task::spawn_blocking(move || d.secrets.set(&k, &p)).await {
            Ok(Ok(())) => {}
            Ok(Err(SecretError::KeptForNow(_))) => kept_for_now = true,
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "keychain");
                return Err(KEYCHAIN.into());
            }
            Err(e) => {
                tracing::warn!(error = %e, "keychain");
                return Err(KEYCHAIN.into());
            }
        }
    }
    // A password no longer used (another user or server) is removed.
    if let Some(old) = old_key.filter(|o| Some(o) != key.as_ref() || !target.wants_password()) {
        let d = Arc::clone(deps);
        let _ = tokio::task::spawn_blocking(move || d.secrets.delete(&old)).await;
    }
    Ok(Tested {
        target,
        form,
        fingerprint,
        kept_for_now,
    })
}

const KEYCHAIN: &str = "The password could not be kept in this computer's password store \
     (keychain). Check that it is unlocked, then try again.";

/// The form for a saved server.
fn form_of(t: &Target) -> ServerForm {
    match t {
        Target::Smb(s) => ServerForm {
            kind: ServerKind::Smb,
            host: s.host.clone(),
            port: s.port,
            user: s.user.clone(),
            share: s.share.clone(),
            path: s.path.clone(),
            key_file: String::new(),
        },
        Target::Sftp(s) => ServerForm {
            kind: ServerKind::Sftp,
            host: s.host.clone(),
            port: s.port,
            user: s.user.clone(),
            share: String::new(),
            path: s.path.clone(),
            key_file: match &s.auth {
                SftpAuth::Key { file } => file.display().to_string(),
                _ => String::new(),
            },
        },
        Target::Folder { path } => ServerForm {
            kind: ServerKind::Folder,
            path: path.display().to_string(),
            ..ServerForm::default()
        },
    }
}

/// The server a form describes, or what is wrong with it in plain words.
fn target_of(f: &ServerForm, music: Option<&Path>) -> Result<Target, String> {
    let host = f.host.trim().to_string();
    let user = f.user.trim().to_string();
    let path = f.path.trim().to_string();
    let need_host = || {
        if host.is_empty() {
            Err("Type the server's name or address, like 192.168.1.20.".to_string())
        } else if user.is_empty() {
            Err("Type the user name to log in with.".to_string())
        } else {
            Ok(())
        }
    };
    match f.kind {
        ServerKind::Smb => {
            need_host()?;
            let share = f.share.trim().trim_matches(['/', '\\']).to_string();
            if share.is_empty() {
                return Err("Type the share's name (the shared folder, like Music).".into());
            }
            Ok(Target::Smb(SmbTarget {
                host,
                port: if f.port == 0 { 445 } else { f.port },
                user,
                share,
                path: path.replace('\\', "/").trim_matches('/').to_string(),
            }))
        }
        ServerKind::Sftp => {
            need_host()?;
            if !path.starts_with('/') {
                return Err(
                    "Type the music folder's full path on the server, starting with /.".into(),
                );
            }
            let key = f.key_file.trim();
            let auth = if key.is_empty() {
                SftpAuth::Password
            } else if Path::new(key).is_file() {
                SftpAuth::Key {
                    file: PathBuf::from(key),
                }
            } else {
                return Err(format!("The key file {key} cannot be found."));
            };
            Ok(Target::Sftp(SftpTarget {
                host,
                port: if f.port == 0 { 22 } else { f.port },
                user,
                path: path.trim_end_matches('/').to_string(),
                auth,
                host_keys: Vec::new(),
            }))
        }
        ServerKind::Folder => {
            let p = PathBuf::from(&path);
            if path.is_empty() || !p.is_dir() {
                return Err("That folder cannot be found.".into());
            }
            if let Some(m) = music {
                let (a, b) = (
                    p.canonicalize().unwrap_or(p.clone()),
                    m.canonicalize().unwrap_or(m.to_path_buf()),
                );
                if a.starts_with(&b) || b.starts_with(&a) {
                    return Err(
                        "Choose a folder outside your music folder (and not one that holds it)."
                            .into(),
                    );
                }
            }
            Ok(Target::Folder { path: p })
        }
    }
}

/// A send error in plain words.
fn words(e: &SyncError, target: Option<&Target>) -> String {
    let host = match target {
        Some(Target::Smb(t)) => t.host.as_str(),
        Some(Target::Sftp(t)) => t.host.as_str(),
        _ => "",
    };
    match e {
        SyncError::Tool(sloppy_tools::ToolError::NotFound { .. }) => {
            "The copying tool (rclone) is missing. Reinstall the app, or set its path in \
             Settings."
                .into()
        }
        SyncError::Unreachable(_) => format!(
            "The server {host} could not be reached. Check that it is switched on and that \
             this computer is on the same network."
        ),
        SyncError::Login(_) => match target {
            Some(Target::Sftp(SftpTarget {
                auth: SftpAuth::Key { file },
                ..
            })) => format!(
                "The server refused the login with the key {}. Check the user name and key.",
                file.display()
            ),
            _ => "The server refused the user name or password.".into(),
        },
        SyncError::HostKey(_) => "The server's identity is not the one remembered. If the \
             server was reinstalled, press Forget server and set it up again; otherwise do \
             not send to it."
            .into(),
        SyncError::NoFolder(_) => match target {
            Some(Target::Smb(_)) => {
                "The share or folder was not found on the server. Check their names.".into()
            }
            _ => "That folder was not found on the server. Check the path.".into(),
        },
        SyncError::NoWrite(_) => {
            "This user may not save files in that folder on the server.".into()
        }
        SyncError::Cancelled => {
            "What was sent stays on the server; the next send carries on from there.".into()
        }
        SyncError::Tool(_) | SyncError::Failed { .. } => {
            format!(
                "Sending did not work. Try again; if it keeps failing, copy the diagnostics and \
                 report the problem at {ISSUES_URL}."
            )
        }
    }
}

/// Files that could not be copied, in plain words.
fn problems(failed: &[(Option<String>, String)]) -> Vec<String> {
    failed
        .iter()
        .map(|(path, why)| match path {
            Some(p) => format!("{p}: {}", plain_reason(why)),
            None => plain_reason(why),
        })
        .collect()
}

/// One file's failure in plain words.
fn plain_reason(why: &str) -> String {
    let e = sloppy_sync::classify(why);
    match e {
        SyncError::NoWrite(_) => "no permission to save it there".into(),
        SyncError::Unreachable(_) => "the connection dropped".into(),
        _ => "could not be copied".into(),
    }
}

/// Whether a file name has characters a Windows share cannot hold (rclone
/// sends them as full-width look-alikes, e.g. `：` for `:`).
fn unsafe_on_a_share(path: &str) -> bool {
    path.split('/').any(|c| {
        c.contains([':', '?', '*', '|', '"', '<', '>']) || c.ends_with('.') || c.ends_with(' ')
    })
}

/// New files for a share whose names it cannot hold: if those albums are
/// already on the server under their real names (copied there another
/// way), a send makes a second copy. Empty when there are none.
fn share_warning(p: &Preview) -> String {
    let albums: std::collections::BTreeSet<&str> = p
        .files
        .iter()
        .filter(|f| f.change == Change::New && unsafe_on_a_share(&f.path))
        .map(|f| {
            let folder = f.path.rsplit_once('/').map_or("", |(d, _)| d);
            sloppy_library::index::album_folder(folder)
        })
        .collect();
    let Some(example) = albums.iter().next() else {
        return String::new();
    };
    let n = albums.len();
    let one = n == 1;
    format!(
        "{} {} names with characters a Windows share cannot hold (: ? * | \" < > or a \
         dot at the end), such as \"{example}\". {} sent with look-alike characters \
         instead. If {} already on the server under {} real {} (copied there another way), \
         sending makes a second copy, and your music app shows {} twice.",
        count(n, "album"),
        if one { "has" } else { "have" },
        if one { "It is" } else { "They are" },
        if one { "it is" } else { "they are" },
        if one { "its" } else { "their" },
        if one { "name" } else { "names" },
        if one { "it" } else { "them" },
    )
}

/// Count albums in a preview (an album is a folder, with its disc
/// folders).
fn summarise(p: &Preview) -> SendPreview {
    #[derive(Default)]
    struct Album {
        to_send: bool,
        on_server: bool,
    }
    let mut albums: BTreeMap<String, Album> = BTreeMap::new();
    let mut out = SendPreview::default();
    let mut removed: std::collections::BTreeSet<String> = Default::default();
    for f in &p.files {
        if f.change == Change::Removed {
            out.removed_files += 1;
            let folder = f.path.rsplit_once('/').map_or("", |(d, _)| d);
            removed.insert(sloppy_library::index::album_folder(folder).to_string());
            continue;
        }
        if f.change == Change::Changed {
            out.replaced_files += 1;
        }
        let folder = f.path.rsplit_once('/').map_or("", |(d, _)| d);
        let a = albums
            .entry(sloppy_library::index::album_folder(folder).to_string())
            .or_default();
        match f.change {
            Change::New => a.to_send = true,
            Change::Changed => {
                a.to_send = true;
                a.on_server = true;
            }
            Change::Same => a.on_server = true,
            Change::Removed => {}
        }
        if matches!(f.change, Change::New | Change::Changed) {
            out.files += 1;
            out.bytes += f.size;
        }
    }
    for a in albums.values() {
        match (a.to_send, a.on_server) {
            (true, false) => out.new_albums += 1,
            (true, true) => out.changed_albums += 1,
            (false, _) => out.same_albums += 1,
        }
    }
    out.removed_albums = removed.into_iter().collect();
    out
}

/// The albums to copy in a preview (by folder, as `summarise` counts
/// them), and each file to copy with its album and size.
fn albums_of(p: &Preview) -> (Vec<SendAlbum>, HashMap<String, (usize, u64)>) {
    let mut by_folder: BTreeMap<&str, SendAlbum> = BTreeMap::new();
    let mut there: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for f in &p.files {
        let folder = f.path.rsplit_once('/').map_or("", |(d, _)| d);
        let album = sloppy_library::index::album_folder(folder);
        match f.change {
            Change::New | Change::Changed => {
                let a = by_folder.entry(album).or_insert_with(|| SendAlbum {
                    folder: album.to_string(),
                    ..SendAlbum::default()
                });
                a.files += 1;
                a.bytes += f.size;
                if f.change == Change::Changed {
                    there.insert(album);
                }
            }
            Change::Same => {
                there.insert(album);
            }
            Change::Removed => {}
        }
    }
    let index: HashMap<&str, usize> = by_folder.keys().enumerate().map(|(i, k)| (*k, i)).collect();
    let files = p
        .files
        .iter()
        .filter(|f| matches!(f.change, Change::New | Change::Changed))
        .filter_map(|f| {
            let folder = f.path.rsplit_once('/').map_or("", |(d, _)| d);
            let i = *index.get(sloppy_library::index::album_folder(folder))?;
            Some((f.path.clone(), (i, f.size)))
        })
        .collect();
    let albums = by_folder
        .into_iter()
        .map(|(k, mut a)| {
            a.partly_there = there.contains(k);
            a
        })
        .collect();
    (albums, files)
}

/// The headline and the line under it for a comparison.
fn preview_words(p: &SendPreview) -> (String, String) {
    if p.files == 0 && p.removed_files > 0 {
        return (
            "The server has music this computer does not".into(),
            format!("{} already on the server", count(p.same_albums, "album")),
        );
    }
    if p.files == 0 {
        let detail = if p.same_albums > 0 {
            format!("{}, all up to date.", count(p.same_albums, "album"))
        } else {
            "There is no music in your music folder to send yet.".into()
        };
        return ("Everything is on the server".into(), detail);
    }
    let mut kinds = Vec::new();
    if p.new_albums > 0 {
        kinds.push(format!("{} new", p.new_albums));
    }
    if p.changed_albums > 0 {
        kinds.push(format!("{} changed", p.changed_albums));
    }
    let mut detail = format!(
        "{} ({}, {})",
        bytes_text(p.bytes),
        count(p.files, "file"),
        kinds.join(", ")
    );
    if p.same_albums > 0 {
        detail.push_str(&format!(
            " · {} already on the server",
            count(p.same_albums, "album")
        ));
    }
    (
        format!(
            "{} to send",
            count(p.new_albums + p.changed_albums, "album")
        ),
        detail,
    )
}

fn progress_of(s: &Stats) -> SendProgress {
    SendProgress {
        bytes: s.bytes,
        total_bytes: s.total_bytes,
        files: s.files,
        total_files: s.total_files,
        speed: if s.speed > 0.0 {
            format!("{}/s", bytes_text(s.speed as u64))
        } else {
            String::new()
        },
        left: match s.eta {
            None => String::new(),
            Some(e) if e < 60 => "Less than a minute left".into(),
            Some(e) if e < 90 * 60 => {
                format!("About {} left", count(e.div_ceil(60) as usize, "minute"))
            }
            Some(e) => format!("About {} left", count((e + 1800) as usize / 3600, "hour")),
        },
        current: s.in_flight.iter().map(|f| f.path.clone()).collect(),
    }
}

fn count(n: usize, what: &str) -> String {
    if n == 1 {
        format!("1 {what}")
    } else {
        format!("{n} {what}s")
    }
}

/// "312 MB", "3.4 GB" (decimal units, as file managers show them).
fn bytes_text(b: u64) -> String {
    const K: u64 = 1000;
    if b < K * K {
        format!("{} KB", b.div_ceil(K))
    } else if b < K * K * K {
        format!("{} MB", (b + K * K / 2) / (K * K))
    } else {
        let tenths = (b + K * K * K / 20) / (K * K * K / 10);
        format!("{}.{} GB", tenths / 10, tenths % 10)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sloppy_sync::PreviewFile;

    fn file(path: &str, change: Change, size: u64) -> PreviewFile {
        PreviewFile {
            path: path.into(),
            change,
            size,
        }
    }

    #[test]
    fn preview_counts_albums_with_their_discs() {
        let p = Preview {
            files: vec![
                file("A/New (2020)/01 - x.flac", Change::New, 30_000_000),
                file("A/New (2020)/cover.jpg", Change::New, 200_000),
                file("A/Double/Disc 01/01 - x.flac", Change::Same, 1),
                file("A/Double/Disc 02/01 - x.flac", Change::New, 20_000_000),
                file("B/Same/01 - x.flac", Change::Same, 1),
                file("C/Gone/01 - x.flac", Change::Removed, 1),
            ],
        };
        let s = summarise(&p);
        assert_eq!(
            (
                s.new_albums,
                s.changed_albums,
                s.same_albums,
                s.files,
                s.bytes
            ),
            (1, 1, 1, 3, 50_200_000)
        );
        assert_eq!(
            preview_words(&s),
            (
                "2 albums to send".to_string(),
                "50 MB (3 files, 1 new, 1 changed) · 1 album already on the server".to_string()
            )
        );
        assert_eq!(
            preview_words(&SendPreview::default()).0,
            "Everything is on the server"
        );
        let (albums, files) = albums_of(&p);
        let folders: Vec<_> = albums
            .iter()
            .map(|a| (a.folder.as_str(), a.files, a.bytes, a.partly_there))
            .collect();
        assert_eq!(
            folders,
            [
                ("A/Double", 1, 20_000_000, true),
                ("A/New (2020)", 2, 30_200_000, false)
            ]
        );
        assert_eq!(files["A/New (2020)/cover.jpg"], (1, 200_000));
    }

    #[test]
    fn names_a_share_cannot_hold_are_warned_about() {
        let p = Preview {
            files: vec![
                file(
                    "Eminem/Curtain Call: The Hits/01 - Intro.flac",
                    Change::New,
                    1,
                ),
                file(
                    "Eminem/Curtain Call: The Hits/02 - FACK.flac",
                    Change::New,
                    1,
                ),
                file("Metallica/Garage Inc./Disc 1/01 - x.flac", Change::New, 1),
                file(
                    "FM Static/What Are You Waiting For?/01.flac",
                    Change::Same,
                    1,
                ),
                file("Band/Album/01 - Safe.flac", Change::New, 1),
            ],
        };
        let w = share_warning(&p);
        assert!(w.starts_with("2 albums have names"), "{w}");
        assert!(w.contains("\"Eminem/Curtain Call: The Hits\""), "{w}");
        assert!(w.contains("they are already on the server under their real names"));
        let safe = Preview {
            files: vec![file("Band/Album/01 - Safe.flac", Change::New, 1)],
        };
        assert_eq!(share_warning(&safe), "");
    }

    #[test]
    fn form_checks_in_plain_words() {
        let mut f = ServerForm {
            kind: ServerKind::Smb,
            host: " 192.168.1.20 ".into(),
            user: "music".into(),
            share: "/Media/".into(),
            path: "\\Music\\Library\\".into(),
            ..ServerForm::default()
        };
        let Target::Smb(t) = target_of(&f, None).unwrap() else {
            panic!()
        };
        assert_eq!(
            (t.host.as_str(), t.port, t.share.as_str(), t.path.as_str()),
            ("192.168.1.20", 445, "Media", "Music/Library")
        );
        f.share.clear();
        assert!(target_of(&f, None).unwrap_err().contains("share"));
        f.kind = ServerKind::Sftp;
        f.path = "mnt/user".into();
        assert!(target_of(&f, None).unwrap_err().contains("starting with /"));
        f.path = "/mnt/user/Media/Music/Library/".into();
        let Target::Sftp(t) = target_of(&f, None).unwrap() else {
            panic!()
        };
        assert_eq!((t.port, t.auth), (22, SftpAuth::Password));
        assert_eq!(t.path, "/mnt/user/Media/Music/Library");
        f.host.clear();
        assert!(target_of(&f, None).unwrap_err().contains("address"));
    }

    #[test]
    fn a_folder_target_is_never_the_music_folder() {
        let dir = tempfile::tempdir().unwrap();
        let music = dir.path().join("Music");
        std::fs::create_dir_all(music.join("Inside")).unwrap();
        let f = |p: &Path| ServerForm {
            kind: ServerKind::Folder,
            path: p.display().to_string(),
            ..ServerForm::default()
        };
        assert!(target_of(&f(&music.join("Inside")), Some(&music)).is_err());
        assert!(target_of(&f(dir.path()), Some(&music)).is_err());
        assert!(target_of(&f(&music), Some(&music)).is_err());
        let other = dir.path().join("Backup");
        std::fs::create_dir(&other).unwrap();
        assert!(target_of(&f(&other), Some(&music)).is_ok());
    }

    #[test]
    fn sizes_and_time_left() {
        assert_eq!(bytes_text(3_400_000_000), "3.4 GB");
        assert_eq!(bytes_text(12_400_000), "12 MB");
        let mut s = Stats {
            speed: 12_400_000.0,
            eta: Some(30),
            ..Stats::default()
        };
        assert_eq!(progress_of(&s).speed, "12 MB/s");
        assert_eq!(progress_of(&s).left, "Less than a minute left");
        s.eta = Some(250);
        assert_eq!(progress_of(&s).left, "About 5 minutes left");
        s.eta = Some(3 * 3600 + 100);
        assert_eq!(progress_of(&s).left, "About 3 hours left");
    }
}
