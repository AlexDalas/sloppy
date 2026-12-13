//! The Slint UI and the bridge between it and the core.
//!
//! UI code never calls network, disk or audio. User actions become
//! [`Command`]s; [`Event`]s from the core update the window.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use slint::{Image, Model, ModelNotify, ModelRc, ModelTracker, SharedString, VecModel};
use sloppy_core_api::{
    APP_NAME, APP_VERSION, Action, AlbumSort, AlbumSummary, ArtistSort, COVER_SIZES, CdAnswer,
    CdQuestion, CdStage, CdView, Command, CoverPick, CoverSource, Event, ISSUES_URL, LastSent,
    LyricsChoice, Password, PlaybackState, RETRY_CHOICES, RepeatMode, SPEED_LIMITS, SendAlbum,
    SendAlbumState, SendStage, SendView, ServerForm, ServerKind, Setting, SettingsView, SongSort,
    SongSummary, TEXT_SIZES, ThemeMode as ApiThemeMode, TrackState,
};

mod generated {
    // Slint's generated code uses unwrap internally; our own code may not.
    #![allow(clippy::unwrap_used)]
    slint::include_modules!();
}
pub use generated::*;

pub use slint::ComponentHandle;

/// Build the main window with static content filled in.
pub fn create_window(initial_theme: ApiThemeMode) -> Result<AppWindow, slint::PlatformError> {
    let ui = AppWindow::new()?;
    // Before the window is shown: Wayland and X11 read it when it opens.
    slint::set_xdg_app_id(sloppy_core_api::APP_ID)?;
    ui.set_app_name(APP_NAME.into());
    ui.set_app_version(APP_VERSION.into());
    ui.set_issues_url(ISSUES_URL.into());
    set_theme(&ui, initial_theme);
    Ok(ui)
}

/// Scale all text (Settings → Appearance → Text size), in percent.
pub fn set_text_size(ui: &AppWindow, percent: u16) {
    ui.global::<Theme>()
        .set_text_scale(f32::from(percent.clamp(50, 300)) / 100.0);
}

/// The app's theme, also for Slint's built-in widgets (see `set-theme`).
fn set_theme(ui: &AppWindow, mode: ApiThemeMode) {
    ui.invoke_set_theme(to_ui_mode(mode));
}

/// State shared by the callbacks and the event applier (UI thread only).
struct Bridge {
    send: Box<dyn Fn(Command)>,
    current_action: Cell<Option<Action>>,
    /// Song IDs of the Songs list, in screen order (for "play from here").
    song_ids: RefCell<Vec<i64>>,
    duration_ms: Cell<u64>,
    repeat: Cell<RepeatMode>,
    thumbs: Rc<ThumbCache>,
    /// Drive paths in the CD screen's drive list order.
    cd_drives: RefCell<Vec<String>>,
    /// The CD screen's "move the other disc in" offer (album, release).
    cd_join: RefCell<Option<(i64, String)>>,
    /// The CD screen's last stage (a new disc opens the screen).
    cd_stage: Cell<Option<CdStage>>,
    /// The settings screen's last view (its lists map indexes to values).
    settings: RefCell<SettingsView>,
    /// The first-run welcome was opened in this run.
    welcome_shown: Cell<bool>,
    /// The CD session the cover picker was opened for (picks go back to it).
    cd_cover_session: Cell<u64>,
    /// A CD is being ripped or finished (quitting asks first).
    cd_busy: Cell<bool>,
    /// Music is being sent to or brought from the server (quitting asks
    /// first): `Some(true)` sending, `Some(false)` bringing.
    send_busy: Cell<Option<bool>>,
    /// The thumbnail of the album playing now (what `LargeCover` matches).
    now_thumb: RefCell<Option<PathBuf>>,
    /// The large cover of the album playing now, by its thumbnail.
    large_cover: RefCell<Option<(PathBuf, Image)>>,
    /// The colour wash behind Now Playing, by the thumbnail it came from.
    wash: RefCell<Option<(PathBuf, Image)>>,
}

/// Connect the window's callbacks to the core. `send` delivers a command to the
/// core; `on_action` runs the action of the problem banner (e.g. copy
/// diagnostics), which the app owns.
pub fn wire(
    ui: &AppWindow,
    send: impl Fn(Command) + 'static,
    on_action: impl Fn(Action) + 'static,
) -> EventApplier {
    let b = Rc::new(Bridge {
        send: Box::new(send),
        current_action: Cell::new(None),
        song_ids: RefCell::default(),
        duration_ms: Cell::new(0),
        repeat: Cell::new(RepeatMode::Off),
        thumbs: Rc::default(),
        cd_drives: RefCell::default(),
        cd_join: RefCell::default(),
        cd_stage: Cell::new(None),
        cd_cover_session: Cell::new(0),
        cd_busy: Cell::new(false),
        send_busy: Cell::new(None),
        now_thumb: RefCell::new(None),
        large_cover: RefCell::new(None),
        wash: RefCell::new(None),
        settings: RefCell::default(),
        welcome_shown: Cell::new(false),
    });

    let c = b.clone();
    ui.on_theme_selected(move |mode| (c.send)(Command::SetTheme(to_api_mode(mode))));

    let on_action = Rc::new(on_action);
    let act = on_action.clone();
    ui.on_copy_diagnostics(move || act(Action::CopyDiagnostics));
    let act = on_action.clone();
    ui.on_open_download_page(move || act(Action::OpenDownloadPage));
    let act = on_action.clone();
    ui.on_open_log_folder(move || act(Action::OpenLogFolder));

    let weak = ui.as_weak();
    let c = b.clone();
    ui.on_problem_action_clicked(move || {
        if let Some(a) = c.current_action.get() {
            on_action(a);
        }
        if let Some(ui) = weak.upgrade() {
            clear_problem(&ui);
        }
    });

    let weak = ui.as_weak();
    ui.on_problem_dismissed(move || {
        if let Some(ui) = weak.upgrade() {
            clear_problem(&ui);
        }
    });

    // Library views: each change asks the core for the list it needs.
    let refresh = {
        let weak = ui.as_weak();
        let c = b.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                request_view(&ui, &c);
            }
        }
    };
    let r = refresh.clone();
    ui.on_music_view_opened(move |_| r());
    ui.on_list_changed(refresh);

    let c = b.clone();
    ui.on_open_album(move |id| (c.send)(Command::OpenAlbum(i64::from(id))));
    let c = b.clone();
    ui.on_open_artist(move |name| (c.send)(Command::OpenArtist(name.to_string())));
    let c = b.clone();
    ui.on_play_album(move |id, start, shuffle| {
        (c.send)(Command::PlayAlbum {
            album_id: i64::from(id),
            start: usize::try_from(start).unwrap_or(0),
            shuffle,
        })
    });
    let c = b.clone();
    ui.on_play_song(move |i| {
        (c.send)(Command::PlaySongs {
            song_ids: c.song_ids.borrow().clone(),
            start: usize::try_from(i).unwrap_or(0),
        })
    });
    let c = b.clone();
    ui.on_rescan(move || (c.send)(Command::RescanLibrary));

    // Playback.
    let c = b.clone();
    ui.on_toggle_pause(move || (c.send)(Command::TogglePause));
    let c = b.clone();
    ui.on_next(move || (c.send)(Command::Next));
    let c = b.clone();
    ui.on_previous(move || (c.send)(Command::Previous));
    let c = b.clone();
    ui.on_seek(move |f| {
        let at = (f64::from(f.clamp(0.0, 1.0)) * c.duration_ms.get() as f64) as u64;
        (c.send)(Command::Seek(at))
    });
    let c = b.clone();
    ui.on_volume(move |f| (c.send)(Command::SetVolume((f.clamp(0.0, 1.0) * 100.0).round() as u8)));
    let weak = ui.as_weak();
    let c = b.clone();
    ui.on_shuffle_clicked(move || {
        if let Some(ui) = weak.upgrade() {
            (c.send)(Command::SetShuffle(!ui.get_now().shuffle));
        }
    });
    let c = b.clone();
    ui.on_repeat_clicked(move || {
        let next = match c.repeat.get() {
            RepeatMode::Off => RepeatMode::All,
            RepeatMode::All => RepeatMode::One,
            RepeatMode::One => RepeatMode::Off,
        };
        (c.send)(Command::SetRepeat(next));
    });
    let c = b.clone();
    ui.on_lyric_clicked(move |i| {
        if let Ok(i) = usize::try_from(i) {
            (c.send)(Command::SeekToLyricLine(i));
        }
    });

    wire_cd(ui, &b);
    wire_album_fixes(ui, &b);
    wire_settings(ui, &b);
    wire_send(ui, &b);
    wire_quit(ui, &b);
    EventApplier { b }
}

/// Closing the window while a CD is ripped or music is sent asks first.
fn wire_quit(ui: &AppWindow, b: &Rc<Bridge>) {
    let weak = ui.as_weak();
    let c = b.clone();
    ui.window()
        .on_close_requested(move || match weak.upgrade() {
            Some(ui) if ask_before_quit(&ui, &c) => slint::CloseRequestResponse::KeepWindowShown,
            _ => slint::CloseRequestResponse::HideWindow,
        });
    ui.on_quit_anyway(|| {
        let _ = slint::quit_event_loop();
    });
}

/// If work would be lost, show "Quit anyway?" and return true.
fn ask_before_quit(ui: &AppWindow, b: &Bridge) -> bool {
    let text = match (b.cd_busy.get(), b.send_busy.get()) {
        (false, None) => return false,
        (true, None) => {
            "A CD is being ripped. If you quit now, the rip stops and the CD has to be \
             ripped again."
        }
        (false, Some(false)) => {
            "Music is being brought from the server. If you quit now, copying stops; \
             doing it again carries on where it stopped."
        }
        (false, Some(true)) => {
            "Your music is being sent to the server. If you quit now, sending stops; \
             the next send carries on where it stopped."
        }
        (true, Some(_)) => {
            "A CD is being ripped and music is being copied to or from the server. If you quit \
             now, both stop, and the CD has to be ripped again."
        }
    };
    ui.set_quit_text(text.into());
    ui.set_quit_asking(true);
    true
}

impl EventApplier {
    /// A request to quit from outside the window (the desktop's media
    /// controls). Returns true if the app may quit now; else "Quit
    /// anyway?" is showing.
    pub fn quit_requested(&self, ui: &AppWindow) -> bool {
        !ask_before_quit(ui, &self.b)
    }
}

fn wire_send(ui: &AppWindow, b: &Rc<Bridge>) {
    type SetCallback = fn(&AppWindow, Box<dyn Fn()>);
    let simple: [(SetCallback, Command); 10] = [
        (|ui, f| ui.on_send_opened(f), Command::RefreshSend),
        (|ui, f| ui.on_send_fetch(f), Command::PreviewFetch),
        (|ui, f| ui.on_send_fetch_yes(f), Command::StartFetch),
        (|ui, f| ui.on_send_fetch_no(f), Command::DismissFetch),
        (|ui, f| ui.on_send_forget_server(f), Command::ForgetServer),
        (|ui, f| ui.on_send_check_again(f), Command::PreviewSend),
        (|ui, f| ui.on_send_start(f), Command::StartSend),
        (|ui, f| ui.on_send_anyway(f), Command::SendAnyway),
        (|ui, f| ui.on_send_empty_trash(f), Command::EmptyTrash),
        (|ui, f| ui.on_send_stop(f), Command::StopSend),
    ];
    for (set, command) in simple {
        let c = b.clone();
        set(ui, Box::new(move || (c.send)(command.clone())));
    }
    let c = b.clone();
    ui.on_send_save_server(move |form, password| {
        let password = password.to_string();
        (c.send)(Command::SaveServer {
            server: server_form(&form),
            password: (!password.is_empty()).then_some(Password(password)),
        });
    });
}

fn server_form(f: &ServerFormData) -> ServerForm {
    ServerForm {
        kind: match f.kind {
            1 => ServerKind::Sftp,
            2 => ServerKind::Folder,
            _ => ServerKind::Smb,
        },
        host: f.host.trim().to_string(),
        port: f.port.trim().parse().unwrap_or(0),
        user: f.user.trim().to_string(),
        share: f.share.trim().to_string(),
        path: f.path.trim().to_string(),
        key_file: f.key_file.trim().to_string(),
    }
}

fn server_data(f: &ServerForm) -> ServerFormData {
    let usual = match f.kind {
        ServerKind::Smb => 445,
        ServerKind::Sftp => 22,
        ServerKind::Folder => 0,
    };
    ServerFormData {
        kind: match f.kind {
            ServerKind::Smb => 0,
            ServerKind::Sftp => 1,
            ServerKind::Folder => 2,
        },
        host: f.host.clone().into(),
        port: if f.port == 0 || f.port == usual {
            SharedString::new()
        } else {
            f.port.to_string().into()
        },
        user: f.user.clone().into(),
        share: f.share.clone().into(),
        path: f.path.clone().into(),
        key_file: f.key_file.clone().into(),
    }
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn apply_send(ui: &AppWindow, v: &SendView, now: u64) {
    ui.set_send_stage(match v.stage {
        SendStage::NotSetUp => SendStageUi::NotSetUp,
        SendStage::Testing => SendStageUi::Testing,
        SendStage::Ready => SendStageUi::Ready,
        SendStage::Previewing => SendStageUi::Previewing,
        SendStage::Previewed => SendStageUi::Previewed,
        SendStage::Sending => SendStageUi::Sending,
        SendStage::Fetching => SendStageUi::Fetching,
        SendStage::Sent => SendStageUi::Sent,
        SendStage::Failed => SendStageUi::Failed,
    });
    ui.set_send_has_server(v.server.is_some());
    ui.set_send_server(v.server.as_ref().map(server_data).unwrap_or_default());
    ui.set_send_server_text(v.server_text.clone().into());
    ui.set_send_has_password(v.has_password);
    ui.set_send_default_key_file(v.default_key_file.clone().into());
    ui.set_send_status(v.status.clone().into());
    ui.set_send_detail(v.detail.clone().into());
    ui.set_send_notice(v.notice.clone().into());
    ui.set_send_bringing(v.bringing);
    ui.set_send_setup_problem(v.setup_problem.clone().into());
    ui.set_send_setup_diagnostics(asks_for_diagnostics(&v.setup_problem));
    ui.set_send_detail_diagnostics(asks_for_diagnostics(&v.detail));
    ui.set_send_warning(v.warning.clone().into());
    let copy_label = if v.bringing {
        v.fetch_offer.as_ref().and_then(|p| {
            if p.files > 0 {
                Some(format!("Download {}", file_size(p.bytes)))
            } else {
                (p.removed_files > 0).then(|| "Update this computer".to_string())
            }
        })
    } else {
        v.preview.as_ref().and_then(|p| {
            if p.files > 0 {
                Some(format!("Send {}", file_size(p.bytes)))
            } else {
                (p.removed_files > 0).then(|| "Update the server".to_string())
            }
        })
    };
    ui.set_send_newer(v.newer_on_server.clone().into());
    ui.set_send_removing(v.removing.clone().into());
    ui.set_send_trash_text(v.trash.as_ref().map_or(String::new(), trash_text).into());
    ui.set_send_trash_confirm(
        v.trash
            .as_ref()
            .map_or(String::new(), trash_confirm_text)
            .into(),
    );
    ui.set_send_copy_label(copy_label.unwrap_or_default().into());
    let copying = matches!(v.stage, SendStage::Sending | SendStage::Fetching);
    let items: Vec<SendAlbumItem> = v
        .albums
        .iter()
        .map(|a| send_album_item(a, v.bringing, copying))
        .collect();
    set_rows(&ui.get_send_albums(), items, |m| ui.set_send_albums(m));
    ui.set_send_stopped(
        v.stage == SendStage::Failed && v.albums.iter().any(|a| a.state == SendAlbumState::Stopped),
    );
    let bytes: u64 = v.albums.iter().map(|a| a.bytes).sum();
    ui.set_send_list_title(
        format!(
            "{} · {}",
            plural(v.albums.len() as u64, "album"),
            file_size(bytes)
        )
        .into(),
    );
    match &v.progress {
        Some(p) => {
            let fraction = if p.total_bytes > 0 {
                (p.bytes as f64 / p.total_bytes as f64).clamp(0.0, 1.0) as f32
            } else {
                0.0
            };
            ui.set_send_progress(fraction);
            let mut parts = vec![format!(
                "{} of {}",
                file_size(p.bytes),
                file_size(p.total_bytes)
            )];
            if p.total_files > 0 {
                parts.push(format!("{} of {} files", p.files, p.total_files));
            }
            if !p.speed.is_empty() {
                parts.push(p.speed.clone());
            }
            if !p.left.is_empty() {
                parts.push(p.left.clone());
            }
            ui.set_send_progress_text(parts.join(" · ").into());
        }
        None => {
            ui.set_send_progress(-1.0);
            ui.set_send_progress_text(SharedString::new());
        }
    }
    ui.set_send_last_sent(
        v.last_sent
            .as_ref()
            .map_or(String::new(), |l| last_sent_text(l, now))
            .into(),
    );
    ui.set_send_fetch_text(
        v.fetch_offer
            .as_ref()
            .map_or(String::new(), fetch_text)
            .into(),
    );
    // A few lines; the album rows show which albums the others are in.
    const SHOWN: usize = 5;
    let mut problems: Vec<SharedString> = v.problems.iter().take(SHOWN).map(|p| p.into()).collect();
    if v.problems.len() > SHOWN {
        problems.push(
            format!(
                "...and {} more.",
                plural((v.problems.len() - SHOWN) as u64, "file")
            )
            .into(),
        );
    }
    ui.set_send_problems(ModelRc::new(VecModel::from(problems)));
}

/// Put `items` into a list model, changing only the rows that changed
/// when the length is the same (a send updates the list every second).
fn set_rows<T: Clone + PartialEq + 'static>(
    current: &ModelRc<T>,
    items: Vec<T>,
    set: impl FnOnce(ModelRc<T>),
) {
    if let Some(m) = current.as_any().downcast_ref::<VecModel<T>>()
        && m.row_count() == items.len()
    {
        for (i, item) in items.into_iter().enumerate() {
            if m.row_data(i).as_ref() != Some(&item) {
                m.set_row_data(i, item);
            }
        }
        return;
    }
    set(ModelRc::new(VecModel::from(items)));
}

/// An album row on the send screen.
fn send_album_item(a: &SendAlbum, bringing: bool, copying: bool) -> SendAlbumItem {
    let (artist, title) = a.folder.split_once('/').unwrap_or(("", &a.folder));
    let fraction = if a.bytes > 0 {
        (a.done_bytes as f64 / a.bytes as f64).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    let (state, kind, progress) = match a.state {
        SendAlbumState::ToCopy if copying => ("Waiting".to_string(), SendRowKind::Muted, -1.0),
        SendAlbumState::ToCopy => (
            match (bringing, a.partly_there) {
                (false, false) => "New",
                (false, true) => "Changed",
                (true, false) => "Not on this computer",
                (true, true) => "Songs missing here",
            }
            .to_string(),
            SendRowKind::Busy,
            -1.0,
        ),
        SendAlbumState::Copying => (
            format!(
                "{} {}%",
                if bringing { "Copying" } else { "Sending" },
                (fraction * 100.0).floor()
            ),
            SendRowKind::Busy,
            fraction,
        ),
        SendAlbumState::Copied => (
            if bringing { "Copied" } else { "Sent" }.to_string(),
            SendRowKind::Good,
            -1.0,
        ),
        SendAlbumState::Failed => (
            format!("{} failed", plural(a.failed_files as u64, "file")),
            SendRowKind::Bad,
            -1.0,
        ),
        SendAlbumState::Stopped => (
            match (bringing, a.done_files > 0) {
                (false, true) => "Partly sent",
                (false, false) => "Not sent",
                (true, true) => "Partly copied",
                (true, false) => "Not copied",
            }
            .to_string(),
            SendRowKind::Muted,
            -1.0,
        ),
    };
    SendAlbumItem {
        title: title.into(),
        artist: artist.into(),
        detail: format!(
            "{} · {}",
            plural(a.files as u64, "file"),
            file_size(a.bytes)
        )
        .into(),
        state: state.into(),
        kind,
        progress,
    }
}

/// The "Bring music from the server?" question.
fn fetch_text(p: &sloppy_core_api::SendPreview) -> String {
    let mut out = Vec::new();
    if p.files > 0 {
        let what = match (p.new_albums, p.changed_albums) {
            (n, 0) => plural(n as u64, "album"),
            (0, c) => format!("Songs from {}", plural(c as u64, "album")),
            (n, c) => format!("{} and songs from {} more", plural(n as u64, "album"), c),
        };
        out.push(format!(
            "{what} ({}) will be copied from the server into your music folder.",
            file_size(p.bytes),
        ));
    }
    let gone = p.replaced_files + p.removed_files;
    if gone > 0 {
        out.push(format!(
            "{} here will be {} to match the server. {} into the trash in your music folder, \
             not deleted.",
            plural(gone as u64, "file"),
            match (p.replaced_files, p.removed_files) {
                (_, 0) => "replaced",
                (0, _) => "removed",
                _ => "replaced or removed",
            },
            if gone == 1 { "It goes" } else { "They go" },
        ));
    } else {
        out.push("Nothing on this computer is replaced or removed.".into());
    }
    out.join(" ")
}

/// The trash card: what it holds, and where.
fn trash_text(t: &sloppy_core_api::TrashView) -> String {
    let mut out = String::new();
    if t.moved_now > 0 {
        out.push_str(&format!(
            "{} replaced or removed by this copy {} in the trash. ",
            plural(t.moved_now as u64, "file"),
            if t.moved_now == 1 { "is" } else { "are" },
        ));
    }
    let places: Vec<String> = [
        (t.server_bytes, "on the server"),
        (t.local_bytes, "in your music folder"),
    ]
    .iter()
    .filter(|(b, _)| *b > 0)
    .map(|(b, w)| format!("{} {w}", file_size(*b)))
    .collect();
    out.push_str(&format!(
        "The trash holds {}. Empty it once you are sure you do not need those files.",
        places.join(" and ")
    ));
    out
}

/// "Empty the trash?" in words.
fn trash_confirm_text(t: &sloppy_core_api::TrashView) -> String {
    format!(
        "This deletes {} of replaced and removed music for good, on the server and in your \
         music folder. It cannot be undone.",
        file_size(t.server_bytes + t.local_bytes)
    )
}

/// "Last sent 3 days ago: 3.4 GB (120 files)".
fn last_sent_text(l: &LastSent, now: u64) -> String {
    let ago = now.saturating_sub(l.at_unix);
    let when = match ago {
        0..60 => "just now".to_string(),
        60..3600 => plural(ago / 60, "minute") + " ago",
        3600..86_400 => plural(ago / 3600, "hour") + " ago",
        _ => plural(ago / 86_400, "day") + " ago",
    };
    let files = plural(l.files, "file");
    let size = file_size(l.bytes);
    if l.complete {
        format!("Last sent {when}: {size} ({files}).")
    } else {
        format!("Last sent {when}: {size} ({files}), not finished.")
    }
}

fn plural(n: u64, what: &str) -> String {
    if n == 1 {
        format!("1 {what}")
    } else {
        format!("{n} {what}s")
    }
}

fn wire_cd(ui: &AppWindow, b: &Rc<Bridge>) {
    let c = b.clone();
    ui.on_cd_drive_selected(move |i| {
        let path = usize::try_from(i)
            .ok()
            .and_then(|i| c.cd_drives.borrow().get(i).cloned());
        if let Some(p) = path {
            (c.send)(Command::ReadCd { drive: Some(p) });
        }
    });
    let c = b.clone();
    ui.on_cd_track_toggled(move |n, on| {
        if let Ok(track) = u32::try_from(n) {
            (c.send)(Command::SelectCdTrack {
                track,
                selected: on,
            });
        }
    });
    /// Sets one of the window's no-argument callbacks.
    type SetCallback = fn(&AppWindow, Box<dyn Fn()>);
    let simple: [(SetCallback, Command); 12] = [
        (|ui, f| ui.on_cd_rip(f), Command::RipCd),
        (|ui, f| ui.on_cd_stop(f), Command::StopRip),
        (
            |ui, f| ui.on_cd_answer_keep(f),
            Command::Answer(CdAnswer::KeepAnyway),
        ),
        (
            |ui, f| ui.on_cd_answer_again(f),
            Command::Answer(CdAnswer::RipAgain),
        ),
        (
            |ui, f| ui.on_cd_answer_replace(f),
            Command::Answer(CdAnswer::Replace),
        ),
        (
            |ui, f| ui.on_cd_answer_skip(f),
            Command::Answer(CdAnswer::Skip),
        ),
        (|ui, f| ui.on_cd_dismiss(f), Command::DismissCdResult),
        (|ui, f| ui.on_cd_eject(f), Command::EjectCd),
        (|ui, f| ui.on_cd_close_tray(f), Command::CloseTray),
        (
            |ui, f| ui.on_cd_read_again(f),
            Command::ReadCd { drive: None },
        ),
        (|ui, f| ui.on_cd_retry_waiting(f), Command::RetryWaiting),
        (|ui, f| ui.on_cd_skip_join(f), Command::SkipCdJoin),
    ];
    for (set, command) in simple {
        let c = b.clone();
        set(ui, Box::new(move || (c.send)(command.clone())));
    }
    let c = b.clone();
    ui.on_cd_choose(move |id| (c.send)(Command::ChooseRelease(id.to_string())));
    let c = b.clone();
    ui.on_cd_own_names(move |artist, album| {
        (c.send)(Command::UseOwnNames {
            artist: artist.to_string(),
            album: album.to_string(),
        })
    });
    let c = b.clone();
    ui.on_cd_open_waiting(move |id| (c.send)(Command::OpenWaiting(id.to_string())));
    let c = b.clone();
    ui.on_cd_remove_waiting(move |id| (c.send)(Command::RemoveWaiting(id.to_string())));
    let c = b.clone();
    ui.on_cd_join(move || {
        if let Some((album_id, release_id)) = c.cd_join.borrow().clone() {
            (c.send)(Command::JoinCdSet {
                album_id,
                release_id,
            });
        }
    });
}

/// A click that starts a lookup: ignored while another one's answer is
/// awaited (clicking again used to open its window once per click), else
/// shown as loading (`key`, see the window's `loading`) and sent.
fn lookup(ui: &AppWindow, b: &Bridge, key: String, command: Command) {
    if !ui.get_loading().is_empty() {
        return;
    }
    ui.set_loading(key.into());
    (b.send)(command);
}

fn wire_album_fixes(ui: &AppWindow, b: &Rc<Bridge>) {
    let c = b.clone();
    let weak = ui.as_weak();
    ui.on_find_lyrics(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        ui.set_searched(SharedString::new());
        lookup(
            &ui,
            &c,
            format!("lyrics:{id}"),
            Command::FindLyrics(i64::from(id)),
        );
    });
    let c = b.clone();
    let weak = ui.as_weak();
    ui.on_download_lyrics(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        let command = Command::DownloadLyrics(vec![i64::from(id)]);
        lookup(&ui, &c, format!("download:{id}"), command);
    });
    let c = b.clone();
    let weak = ui.as_weak();
    ui.on_download_all_lyrics(move || {
        let Some(ui) = weak.upgrade() else { return };
        let ids: Vec<i64> = ui
            .get_album_songs()
            .iter()
            .filter(|s| !s.has_lyrics)
            .map(|s| i64::from(s.id))
            .collect();
        if !ids.is_empty() {
            lookup(&ui, &c, "download-all".into(), Command::DownloadLyrics(ids));
        }
    });
    let c = b.clone();
    let weak = ui.as_weak();
    ui.on_search_lyrics(move |song, text| {
        let Some(ui) = weak.upgrade() else { return };
        ui.set_searched(text.trim().into());
        let command = Command::SearchLyrics {
            song_id: i64::from(song),
            query: text.trim().to_string(),
        };
        lookup(&ui, &c, "search".into(), command);
    });
    let c = b.clone();
    let weak = ui.as_weak();
    ui.on_search_covers(move |album, text| {
        let Some(ui) = weak.upgrade() else { return };
        ui.set_searched(text.trim().into());
        let query = text.trim().to_string();
        let command = if album == CD_COVERS {
            Command::SearchCdCovers(query)
        } else {
            Command::SearchCovers {
                album_id: i64::from(album),
                query,
            }
        };
        lookup(&ui, &c, "search".into(), command);
    });
    let c = b.clone();
    let weak = ui.as_weak();
    ui.on_cd_covers_wanted(move || {
        let Some(ui) = weak.upgrade() else { return };
        ui.set_searched(SharedString::new());
        lookup(&ui, &c, "cd-covers".into(), Command::FindCdCovers);
    });
    let c = b.clone();
    ui.on_edit_song(move |id, title, artist, genre| {
        (c.send)(Command::EditSong {
            song_id: i64::from(id),
            title: title.to_string(),
            artist: artist.to_string(),
            genre: genre.to_string(),
        })
    });
    let c = b.clone();
    ui.on_use_lyrics(move |song, id| {
        (c.send)(Command::UseLyrics {
            song_id: i64::from(song),
            lyrics_id: i64::from(id),
        })
    });
    let c = b.clone();
    ui.on_edit_album(move |id, title, artist, year, genre| {
        (c.send)(Command::EditAlbum {
            album_id: i64::from(id),
            title: title.to_string(),
            artist: artist.to_string(),
            year: year.trim().parse().ok(),
            genre: genre.to_string(),
        })
    });
    let c = b.clone();
    let weak = ui.as_weak();
    ui.on_album_releases_wanted(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        lookup(
            &ui,
            &c,
            format!("releases:{id}"),
            Command::AlbumReleases(i64::from(id)),
        );
    });
    let c = b.clone();
    ui.on_use_album_release(move |id, release| {
        (c.send)(Command::UseAlbumRelease {
            album_id: i64::from(id),
            release_id: release.to_string(),
        })
    });
    let c = b.clone();
    let weak = ui.as_weak();
    ui.on_covers_wanted(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        ui.set_searched(SharedString::new());
        lookup(
            &ui,
            &c,
            format!("covers:{id}"),
            Command::FindCovers(i64::from(id)),
        );
    });
    let c = b.clone();
    ui.on_use_cover(move |album, id| {
        (c.send)(cover_command(
            &c,
            album,
            CoverPick::Listed(u32::try_from(id).unwrap_or(u32::MAX)),
        ))
    });
    let weak = ui.as_weak();
    ui.on_choose_cover_file(move |album| {
        // The system's file picker on its own thread (as for the music
        // folder); the core reads the file.
        let weak = weak.clone();
        std::thread::spawn(move || {
            let picked = rfd::FileDialog::new()
                .set_title("Choose a picture for the cover")
                .add_filter("Pictures", &["jpg", "jpeg", "png", "webp"])
                .pick_file();
            if let Some(file) = picked {
                let file = file.to_string_lossy().into_owned();
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    ui.invoke_cover_file_picked(album, file.into());
                });
            }
        });
    });
    let c = b.clone();
    ui.on_cover_file_picked(move |album, file| {
        (c.send)(cover_command(
            &c,
            album,
            CoverPick::File(PathBuf::from(file.as_str())),
        ))
    });
}

/// The cover picker's album id while it shows covers for the CD screen
/// (library album ids are positive).
const CD_COVERS: i32 = i32::MIN;

fn cover_command(b: &Bridge, album: i32, cover: CoverPick) -> Command {
    if album == CD_COVERS {
        Command::UseCdCover {
            session: b.cd_cover_session.get(),
            cover,
        }
    } else {
        Command::UseCover {
            album_id: i64::from(album),
            cover,
        }
    }
}

fn cover_items(choices: &[sloppy_core_api::CoverChoice]) -> ModelRc<CoverItem> {
    let items: Vec<CoverItem> = choices
        .iter()
        .map(|c| CoverItem {
            id: i32::try_from(c.id).unwrap_or(i32::MAX),
            source: c.source.as_str().into(),
            label: c.label.as_str().into(),
            // Not cached: the same names are reused per album.
            thumb: Image::load_from_path(&c.thumb).unwrap_or_default(),
            best: c.best,
        })
        .collect();
    ModelRc::new(VecModel::from(items))
}

fn wire_settings(ui: &AppWindow, b: &Rc<Bridge>) {
    let c = b.clone();
    ui.on_setting_bool(move |key, on| {
        if let Some(change) = setting_bool(&key, on) {
            (c.send)(Command::SetSetting(change));
        }
    });
    let c = b.clone();
    ui.on_setting_text(move |key, text| {
        let text = text.to_string();
        let change = match key.as_str() {
            "gnudb" => Setting::GnudbContact(text),
            "country" => Setting::PreferredCountry(text),
            // Enter in the speed box: any text goes, the core says what is wrong.
            "speed" => Setting::BandwidthLimit(speed_limit(&text).or_else(|| {
                let t = text.trim();
                (!t.is_empty()).then(|| t.to_string())
            })),
            // While typing: only once it reads as a speed.
            "speed-typing" => match speed_limit(&text) {
                Some(limit) => Setting::BandwidthLimit(Some(limit)),
                None if text.trim().is_empty() => Setting::BandwidthLimit(None),
                None => return,
            },
            "cyanrip-path" => Setting::CyanripPath(tool_path(&text)),
            "rclone-path" => Setting::RclonePath(tool_path(&text)),
            _ => return,
        };
        (c.send)(Command::SetSetting(change));
    });
    let c = b.clone();
    ui.on_setting_index(move |key, i| {
        let Ok(i) = usize::try_from(i) else { return };
        let change = match key.as_str() {
            "naming" => match c.settings.borrow().naming_presets.get(i) {
                Some((_, pattern)) => Setting::NamingPattern(pattern.clone()),
                None => return, // "Custom": nothing to change
            },
            "cover-source" => Setting::CoverSource(match i {
                0 => CoverSource::AppleFirst,
                1 => CoverSource::CoverArtArchiveFirst,
                _ => CoverSource::CoverArtArchiveOnly,
            }),
            // The list goes from the most careful (3) down to 0.
            "paranoia" => match u8::try_from(i) {
                Ok(i @ 0..=3) => Setting::Paranoia(3 - i),
                _ => return,
            },
            "cover-size" => match COVER_SIZES.get(i) {
                Some(px) => Setting::CoverSize(*px),
                None => return,
            },
            "text-size" => match TEXT_SIZES.get(i) {
                Some((_, pct)) => Setting::TextSize(*pct),
                None => return,
            },
            "retries" => match RETRY_CHOICES.get(i) {
                Some(n) => Setting::MaxRetries(*n),
                None => return, // a value set in the file: keep it
            },
            // 0 is "No limit", then SPEED_LIMITS in order.
            "speed" => match i.checked_sub(1) {
                None => Setting::BandwidthLimit(None),
                Some(i) => match SPEED_LIMITS.get(i) {
                    Some((_, limit)) => Setting::BandwidthLimit(Some((*limit).to_string())),
                    None => return,
                },
            },
            _ => return,
        };
        (c.send)(Command::SetSetting(change));
    });
    let c = b.clone();
    let weak = ui.as_weak();
    ui.on_choose_music_folder(move || {
        // The system's folder picker, on its own thread so the window keeps
        // drawing; the answer comes back through `music-folder-picked`.
        let current = c.settings.borrow().music_folder.clone();
        let weak = weak.clone();
        std::thread::spawn(move || {
            let mut dialog = rfd::FileDialog::new().set_title("Choose your music folder");
            if !current.is_empty() {
                dialog = dialog.set_directory(&current);
            }
            if let Some(folder) = dialog.pick_folder() {
                let folder = folder.to_string_lossy().into_owned();
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    ui.invoke_music_folder_picked(folder.into());
                });
            }
        });
    });
    let weak = ui.as_weak();
    ui.on_choose_tool(move |key| {
        let weak = weak.clone();
        std::thread::spawn(move || {
            let name = key.trim_end_matches("-path").to_string();
            let dialog = rfd::FileDialog::new().set_title(format!("Choose the {name} program"));
            if let Some(file) = dialog.pick_file() {
                let file = file.to_string_lossy().into_owned();
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    ui.invoke_tool_picked(key, file.into());
                });
            }
        });
    });
    let c = b.clone();
    ui.on_tool_picked(move |key, file| {
        let file = tool_path(&file);
        let change = match key.as_str() {
            "cyanrip-path" => Setting::CyanripPath(file),
            "rclone-path" => Setting::RclonePath(file),
            _ => return,
        };
        (c.send)(Command::SetSetting(change));
    });
    let c = b.clone();
    ui.on_rebuild_library(move || (c.send)(Command::RebuildLibrary));
    let c = b.clone();
    ui.on_welcome_done(move || (c.send)(Command::SetSetting(Setting::WelcomeDone)));
    let c = b.clone();
    ui.on_music_folder_picked(move |folder| {
        (c.send)(Command::SetSetting(Setting::MusicFolder(PathBuf::from(
            folder.as_str(),
        ))));
    });
}

/// A speed typed by the user as rclone's `--bwlimit`: a plain number is
/// MB/s ("3.5" → "3.5M"); a number with K, M or G is taken as it is.
fn speed_limit(text: &str) -> Option<String> {
    let t = text.trim();
    let (number, unit) = match t.char_indices().last()? {
        (i, c) if c.is_ascii_alphabetic() => (&t[..i], c.to_ascii_uppercase()),
        _ => (t, 'M'),
    };
    let n: f64 = number.trim().parse().ok()?;
    (n.is_finite() && n > 0.0 && matches!(unit, 'K' | 'M' | 'G'))
        .then(|| format!("{}{unit}", number.trim()))
}

/// A chosen program's path; empty: the included copy.
fn tool_path(text: &str) -> Option<PathBuf> {
    (!text.trim().is_empty()).then(|| PathBuf::from(text.trim()))
}

/// A check box on the settings screen.
fn setting_bool(key: &str, on: bool) -> Option<Setting> {
    Some(match key {
        "updates" => Setting::CheckForUpdates(on),
        "eject" => Setting::EjectWhenDone(on),
        "fast-first" => Setting::FastFirst(on),
        "rip-on-insert" => Setting::RipOnInsert(on),
        "disc-folders" => Setting::DiscFolders(on),
        "windows-safe" => Setting::WindowsSafeNames(on),
        "genres" => Setting::WriteGenres(on),
        "original-year" => Setting::OriginalYear(on),
        "cover-file" => Setting::CoverFile(on),
        "cover-embed" => Setting::CoverEmbed(on),
        "lyrics-ripping" => Setting::LyricsWhenRipping(on),
        "lyrics-file" => Setting::LyricsFile(on),
        "lyrics-embed" => Setting::LyricsEmbed(on),
        "sidebar-folded" => Setting::SidebarFolded(on),
        "prefer-synced" => Setting::PreferSynced(on),
        "detailed-log" => Setting::DetailedLog(on),
        _ => return None,
    })
}

fn settings_data(v: &SettingsView) -> SettingsData {
    let mut labels: Vec<SharedString> = v
        .naming_presets
        .iter()
        .map(|(l, _)| l.as_str().into())
        .collect();
    let naming_index = match v
        .naming_presets
        .iter()
        .position(|(_, p)| *p == v.naming_pattern)
    {
        Some(i) => i,
        None => {
            labels.push(format!("Custom: {}", v.naming_pattern).into());
            labels.len() - 1
        }
    };
    let sizes: Vec<SharedString> = COVER_SIZES
        .iter()
        .map(|px| format!("{px} × {px}").into())
        .collect();
    // A value set in the file but not offered shows as its own entry.
    let mut retry_labels: Vec<SharedString> = RETRY_CHOICES
        .iter()
        .map(|n| format!("{n} times").into())
        .collect();
    let retry_index = RETRY_CHOICES
        .iter()
        .position(|n| *n == v.max_retries)
        .unwrap_or_else(|| {
            retry_labels.push(format!("{} times", v.max_retries).into());
            retry_labels.len() - 1
        });
    let mut speed_labels: Vec<SharedString> = std::iter::once("No limit")
        .chain(SPEED_LIMITS.iter().map(|(label, _)| *label))
        .map(SharedString::from)
        .collect();
    speed_labels.push("Custom".into());
    let (speed_index, speed_custom) = if v.bandwidth_limit.is_empty() {
        (0, String::new())
    } else {
        match SPEED_LIMITS
            .iter()
            .position(|(_, l)| *l == v.bandwidth_limit)
        {
            Some(i) => (i + 1, String::new()),
            // Shown in MB/s when it is; otherwise as written ("750K").
            None => (
                speed_labels.len() - 1,
                v.bandwidth_limit
                    .strip_suffix('M')
                    .unwrap_or(&v.bandwidth_limit)
                    .to_string(),
            ),
        }
    };
    SettingsData {
        music_folder: v.music_folder.as_str().into(),
        check_for_updates: v.check_for_updates,
        eject_when_done: v.eject_when_done,
        rip_on_insert: v.rip_on_insert,
        fast_first: v.fast_first,
        paranoia_index: 3 - i32::from(v.paranoia.min(3)),
        gnudb_contact: v.gnudb_contact.as_str().into(),
        country: v.preferred_country.as_str().into(),
        computer_country: v.computer_country.as_str().into(),
        naming_labels: ModelRc::new(VecModel::from(labels)),
        naming_index: i32::try_from(naming_index).unwrap_or(0),
        disc_folders: v.disc_folders,
        windows_safe_names: v.windows_safe_names,
        // Always on on Windows itself (see sloppy_core::options::naming).
        windows_safe_fixed: cfg!(windows),
        write_genres: v.write_genres,
        original_year: v.original_year,
        cover_source: match v.cover_source {
            CoverSource::AppleFirst => 0,
            CoverSource::CoverArtArchiveFirst => 1,
            CoverSource::CoverArtArchiveOnly => 2,
        },
        cover_size_labels: ModelRc::new(VecModel::from(sizes)),
        cover_size_index: COVER_SIZES
            .iter()
            .position(|px| *px == v.cover_size)
            .and_then(|i| i32::try_from(i).ok())
            .unwrap_or(1),
        cover_file: v.cover_file,
        cover_embed: v.cover_embed,
        lyrics_when_ripping: v.lyrics_when_ripping,
        lyrics_file: v.lyrics_file,
        lyrics_embed: v.lyrics_embed,
        prefer_synced: v.prefer_synced,
        retry_labels: ModelRc::new(VecModel::from(retry_labels)),
        retry_index: i32::try_from(retry_index).unwrap_or(0),
        speed_labels: ModelRc::new(VecModel::from(speed_labels)),
        speed_index: i32::try_from(speed_index).unwrap_or(0),
        speed_custom: speed_custom.into(),
        cyanrip_path: v.cyanrip_path.as_str().into(),
        rclone_path: v.rclone_path.as_str().into(),
        detailed_log: v.detailed_log,
        text_size_labels: ModelRc::new(VecModel::from(
            TEXT_SIZES
                .iter()
                .map(|(label, _)| SharedString::from(*label))
                .collect::<Vec<_>>(),
        )),
        text_size_index: TEXT_SIZES
            .iter()
            .position(|(_, p)| *p == v.text_size)
            .and_then(|i| i32::try_from(i).ok())
            .unwrap_or(0),
    }
}

fn lyrics_item(c: &LyricsChoice) -> LyricsItem {
    let mut detail: Vec<String> = Vec::new();
    if !c.album.is_empty() {
        detail.push(c.album.clone());
    }
    if let Some(ms) = c.duration_ms {
        detail.push(format_duration(ms));
    }
    detail.push(
        if c.instrumental {
            "Instrumental"
        } else if c.synced {
            "Synced"
        } else {
            "Plain"
        }
        .into(),
    );
    if !c.fits {
        detail.push("length does not match the song".into());
    }
    LyricsItem {
        id: i32::try_from(c.id).unwrap_or(i32::MAX),
        title: if c.artist.is_empty() {
            c.title.as_str().into()
        } else {
            format!("{} – {}", c.title, c.artist).into()
        },
        detail: detail.join(" · ").into(),
        preview: c.preview.as_str().into(),
        words: c.words.as_str().into(),
        fits: c.fits,
        in_use: c.in_use,
    }
}

fn release_item(c: &sloppy_core_api::ReleaseChoice) -> ReleaseItem {
    let mut detail: Vec<String> = Vec::new();
    detail.extend(c.year.map(|y| y.to_string()));
    detail.extend(c.country.clone());
    detail.extend(c.label.clone());
    detail.push(c.formats.clone());
    detail.push(format!("{} tracks", c.track_count));
    ReleaseItem {
        id: c.release_id.as_str().into(),
        title: c.title.as_str().into(),
        artist: c.artist.as_str().into(),
        detail: detail.join(" · ").into(),
    }
}

fn cd_stage(s: CdStage) -> CdStageUi {
    match s {
        CdStage::NoDrive => CdStageUi::NoDrive,
        CdStage::NoDisc => CdStageUi::NoDisc,
        CdStage::Reading => CdStageUi::Reading,
        CdStage::Ready => CdStageUi::Ready,
        CdStage::Measuring => CdStageUi::Measuring,
        CdStage::Ripping => CdStageUi::Ripping,
        CdStage::Asking => CdStageUi::Asking,
        CdStage::Finishing => CdStageUi::Finishing,
        CdStage::Done => CdStageUi::Done,
    }
}

/// The possible-errors question: what it means and what each answer does.
/// `same_twice`: those of `tracks` that read the same on both reads.
fn possible_errors_text(tracks: &[u32], same_twice: &[u32]) -> String {
    let one = tracks.len() == 1;
    let it = if one { "it" } else { "they" };
    let which = tracks_words(tracks).to_lowercase();
    let what = if !same_twice.is_empty() && same_twice.len() == tracks.len() {
        format!(
            "{} read exactly the same on both reads, but {} match other people's rips of this CD, \
             though the other tracks do. A scratch or dirt can read the same wrong way twice. \
             If the CD looks clean, {it}'s probably fine.",
            tracks_words(tracks),
            if one { "doesn't" } else { "don't" },
        )
    } else {
        let mut t = format!(
            "Other people's rips of this CD (in AccurateRip and the CUETools database) don't match {which}. \
             Either the CD has dirt or a scratch there, or your copy is a pressing nobody has added yet."
        );
        if !same_twice.is_empty() {
            t.push_str(&format!(
                " {} read the same on both reads: if the CD looks clean, {}.",
                tracks_words(same_twice),
                if same_twice.len() == 1 {
                    "it's probably fine"
                } else {
                    "they're probably fine"
                }
            ));
        }
        t
    };
    let again = if same_twice.len() == tracks.len() {
        format!(
            "Read again carefully: wipe the CD from the middle outwards first, then {it} {} read once more, as carefully as the drive can.",
            if one { "is" } else { "are" }
        )
    } else {
        format!(
            "Read again carefully: wipe the CD from the middle outwards first. If {it} then {} the same twice, your copy is most likely fine.",
            if one { "reads" } else { "read" }
        )
    };
    format!(
        "{what}\n{again}\n\
         Keep as ripped: the album is added now. If the CD was dirty or scratched, {it} may have a click or a short gap."
    )
}

/// Plain words and colour for a track's state.
pub fn track_state_text(s: TrackState) -> (String, TrackKind, f32) {
    match s {
        TrackState::Idle => (String::new(), TrackKind::Plain, -1.0),
        TrackState::Queued => ("Waiting".into(), TrackKind::Plain, -1.0),
        TrackState::Ripping(p) => (format!("Ripping {p:.0}%"), TrackKind::Busy, p / 100.0),
        TrackState::Verified => ("Verified".into(), TrackKind::Good, -1.0),
        TrackState::VerifiedElsewhere => {
            ("Verified (other pressing)".into(), TrackKind::Good, -1.0)
        }
        TrackState::NotInDatabase => ("Ripped, not checked".into(), TrackKind::Plain, -1.0),
        TrackState::PossibleErrors => ("Possible errors".into(), TrackKind::Bad, -1.0),
        TrackState::SameTwice => ("Same on both reads".into(), TrackKind::Plain, -1.0),
        TrackState::Ripped => ("Ripped".into(), TrackKind::Plain, -1.0),
        TrackState::Failed => ("Not ripped".into(), TrackKind::Bad, -1.0),
    }
}

fn tracks_words(tracks: &[u32]) -> String {
    let list: Vec<String> = tracks.iter().map(u32::to_string).collect();
    match list.as_slice() {
        [one] => format!("Track {one}"),
        _ => format!("Tracks {}", list.join(", ")),
    }
}

fn apply_cd(ui: &AppWindow, b: &Bridge, v: CdView) {
    b.cd_busy.set(v.drives.iter().any(|d| d.busy));
    // A new disc opens the CD screen.
    if b.cd_stage.get() == Some(CdStage::NoDisc) && v.stage == CdStage::Reading {
        ui.set_page(Page::Cd);
    }
    b.cd_stage.set(Some(v.stage));

    *b.cd_drives.borrow_mut() = v.drives.iter().map(|d| d.path.clone()).collect();
    let drives: Vec<DriveItem> = v
        .drives
        .iter()
        .map(|d| DriveItem {
            name: d.name.as_str().into(),
            album: d.album.as_str().into(),
            state: if d.unplugged {
                format!("Unplugged · {}", d.state).into()
            } else {
                d.state.as_str().into()
            },
            needs_you: d.needs_you,
            progress: d.progress.map_or(-1.0, |p| f32::from(p) / 100.0),
            unplugged: d.unplugged,
        })
        .collect();
    ui.set_cd_drives(ModelRc::new(VecModel::from(drives)));
    // -1: the screen shows no drive of the list (a waiting album).
    let shown = v
        .drive
        .as_ref()
        .and_then(|p| v.drives.iter().position(|d| &d.path == p));
    ui.set_cd_drive_index(shown.and_then(|i| i32::try_from(i).ok()).unwrap_or(-1));
    ui.set_cd_tray_open(shown.is_some_and(|i| v.drives[i].tray_open));
    ui.set_cd_drive_gone(shown.is_some_and(|i| v.drives[i].unplugged));
    ui.set_cd_checking(shown.is_some_and(|i| v.drives[i].checking));
    ui.set_cd_rip_progress(
        shown
            .and_then(|i| v.drives[i].progress)
            .map_or(-1.0, |p| f32::from(p) / 100.0),
    );
    let selected = v.tracks.iter().filter(|t| t.selected).count();
    ui.set_cd_rip_label(
        match selected {
            0 => "Rip".to_string(),
            1 => "Rip 1 track".to_string(),
            n if n == v.tracks.len() => format!("Rip all {n} tracks"),
            n => format!("Rip {n} tracks"),
        }
        .into(),
    );
    ui.set_cd_stage(cd_stage(v.stage));
    ui.set_cd_status(v.status.as_str().into());
    ui.set_cd_looking_up(v.looking_up);
    ui.set_cd_can_eject(
        shown.is_some_and(|i| !v.drives[i].unplugged)
            && !matches!(
                v.stage,
                CdStage::NoDrive | CdStage::Ripping | CdStage::Measuring
            ),
    );
    let problem = v.problem.unwrap_or_default();
    ui.set_cd_problem_diagnostics(asks_for_diagnostics(&problem));
    ui.set_cd_problem(problem.into());
    ui.set_cd_warning_text(v.warning.clone().unwrap_or_default().into());
    ui.set_cd_summary(v.summary.unwrap_or_default().into());
    ui.set_cd_already_text(
        v.already
            .as_ref()
            .map_or(String::new(), |a| a.text.clone())
            .into(),
    );
    ui.set_cd_already_album(
        v.already
            .as_ref()
            .and_then(|a| a.album_id)
            .and_then(|id| i32::try_from(id).ok())
            .unwrap_or(-1),
    );
    ui.set_cd_join_text(
        v.join_offer
            .as_ref()
            .map(|o| {
                format!(
                    "Disc {} of this album is already in your music as “{}”. Move it into this album? Its songs get this album’s tags and go into its folder.",
                    o.disc, o.album
                )
            })
            .unwrap_or_default()
            .into(),
    );
    *b.cd_join.borrow_mut() = v
        .join_offer
        .as_ref()
        .map(|o| (o.album_id, o.release_id.clone()));
    ui.set_cd_can_rip(v.stage == CdStage::Ready && v.tracks.iter().any(|t| t.selected));
    match &v.album {
        Some(a) => {
            ui.set_cd_has_album(true);
            ui.set_cd_album_title(a.title.as_str().into());
            ui.set_cd_album_artist(a.artist.as_str().into());
            let total: u64 = v.tracks.iter().map(|t| t.duration_ms).sum();
            let mut detail = Vec::new();
            if let Some(y) = a.year {
                detail.push(y.to_string());
            }
            detail.push(format!("{} tracks", v.tracks.len()));
            detail.push(format!("{} min", (total + 30_000) / 60_000));
            ui.set_cd_album_detail(detail.join(" · ").into());
            let cover = b.thumbs.get(a.thumb.as_ref());
            ui.set_cd_has_cover(cover.is_some());
            ui.set_cd_cover(cover.unwrap_or_default());
        }
        None => {
            ui.set_cd_has_album(false);
            ui.set_cd_album_detail("".into());
            ui.set_cd_has_cover(false);
        }
    }
    let tracks: Vec<CdTrackItem> = v
        .tracks
        .iter()
        .map(|t| {
            let (state, kind, progress) = track_state_text(t.state);
            CdTrackItem {
                number: i32::try_from(t.number).unwrap_or(0),
                title: t.title.as_str().into(),
                artist: t.artist.as_str().into(),
                duration: format_duration(t.duration_ms).into(),
                selected: t.selected,
                state: state.into(),
                kind,
                progress,
            }
        })
        .collect();
    ui.set_cd_track_states(
        tracks
            .iter()
            .any(|t| !t.state.is_empty() || t.progress >= 0.0),
    );
    ui.set_cd_tracks(ModelRc::new(VecModel::from(tracks)));
    let choices: Vec<ReleaseItem> = v.choices.iter().map(release_item).collect();
    ui.set_cd_choices(ModelRc::new(VecModel::from(choices)));
    ui.set_cd_chosen_id(v.chosen_release.unwrap_or_default().into());
    ui.set_cd_ask_names(v.ask_names);
    let (kind, text) = match &v.question {
        None => (QuestionKind::None, String::new()),
        Some(CdQuestion::PossibleErrors { tracks, same_twice }) => (
            QuestionKind::Errors,
            possible_errors_text(tracks, same_twice),
        ),
        Some(CdQuestion::AlreadyInLibrary { folder }) => (
            QuestionKind::Exists,
            format!(
                "This album is already in your music ({}).",
                folder.display()
            ),
        ),
    };
    ui.set_cd_question(kind);
    ui.set_cd_question_text(text.into());
    let waiting: Vec<WaitingItem> = v
        .waiting
        .iter()
        .map(|w| WaitingItem {
            id: w.id.as_str().into(),
            title: format!(
                "{} {}, {}",
                w.tracks,
                if w.tracks == 1 { "track" } else { "tracks" },
                w.ripped
            )
            .into(),
            status: w.status.as_str().into(),
            needs_you: w.needs_you,
        })
        .collect();
    ui.set_cd_waiting(ModelRc::new(VecModel::from(waiting)));
}

/// Ask the core for what the current music view shows.
fn request_view(ui: &AppWindow, b: &Bridge) {
    match ui.get_music_view() {
        MusicView::Albums => (b.send)(Command::ListAlbums {
            sort: album_sort(ui.get_album_sort()),
            search: ui.get_album_search().to_string(),
        }),
        MusicView::Songs => (b.send)(Command::ListSongs {
            sort: song_sort(ui.get_song_sort()),
            search: ui.get_song_search().to_string(),
        }),
        MusicView::Artists => {
            (b.send)(Command::ListArtists {
                sort: artist_sort(ui.get_artist_sort()),
                search: ui.get_artist_search().to_string(),
            });
            let artist = ui.get_artist();
            if !artist.is_empty() {
                (b.send)(Command::OpenArtist(artist.to_string()));
            }
        }
        // By one of its songs: song ids survive a retag, album ids do not
        // (a new release makes a new album).
        // Any song still there will do (the first may have been deleted).
        MusicView::Album => {
            let songs: Vec<i64> = ui
                .get_album_songs()
                .iter()
                .map(|s| i64::from(s.id))
                .collect();
            (b.send)(Command::OpenAlbumOfSong {
                songs,
                album_id: i64::from(ui.get_album().id),
            });
        }
    }
}

fn album_sort(i: i32) -> AlbumSort {
    match i {
        1 => AlbumSort::Title,
        2 => AlbumSort::Year,
        3 => AlbumSort::RecentlyAdded,
        _ => AlbumSort::Artist,
    }
}

fn artist_sort(i: i32) -> ArtistSort {
    match i {
        1 => ArtistSort::MostAlbums,
        2 => ArtistSort::MostSongs,
        _ => ArtistSort::Name,
    }
}

fn song_sort(i: i32) -> SongSort {
    match i {
        1 => SongSort::Title,
        2 => SongSort::Album,
        3 => SongSort::Duration,
        _ => SongSort::Artist,
    }
}

/// `3:07`, or `1:02:03` for an hour or more.
pub fn format_duration(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// "1991 · 11 songs · 44 min"
fn album_detail(a: &AlbumSummary) -> String {
    let mut parts = Vec::new();
    if let Some(y) = a.year {
        parts.push(y.to_string());
    }
    parts.push(if a.track_count == 1 {
        "1 song".to_string()
    } else {
        format!("{} songs", a.track_count)
    });
    parts.push(format!("{} min", (a.duration_ms + 30_000) / 60_000));
    parts.join(" · ")
}

/// "FLAC · 16-bit / 44.1 kHz · 312 MB · 1,012 kbps": what the album's
/// files are. Mixed formats say so.
pub fn album_quality(songs: &[SongSummary]) -> String {
    let Some(first) = songs.first() else {
        return String::new();
    };
    let mut parts = vec!["FLAC".to_string()];
    let same = songs
        .iter()
        .all(|s| s.sample_rate == first.sample_rate && s.bits == first.bits);
    if !same {
        parts.push("mixed bit depths and sample rates".into());
    } else if first.sample_rate > 0 && first.bits > 0 {
        let khz = f64::from(first.sample_rate) / 1000.0;
        let khz = if first.sample_rate.is_multiple_of(1000) {
            format!("{khz:.0}")
        } else {
            format!("{khz:.1}")
        };
        parts.push(format!("{}-bit / {khz} kHz", first.bits));
    }
    let bytes: u64 = songs.iter().map(|s| s.size_bytes).sum();
    let ms: u64 = songs.iter().map(|s| s.duration_ms).sum();
    if bytes > 0 {
        parts.push(file_size(bytes));
    }
    if bytes > 0 && ms > 0 {
        parts.push(bitrate(bytes, ms));
    }
    parts.join(" · ")
}

/// "312 MB", "1.2 GB" (decimal units, as file managers show them).
fn file_size(bytes: u64) -> String {
    const MB: u64 = 1_000_000;
    const TENTH_GB: u64 = 100_000_000;
    // Rounded to the unit shown first, so 999.8 MB reads "1.0 GB".
    let mb = bytes.saturating_add(MB / 2) / MB;
    if mb < 1000 {
        format!("{mb} MB")
    } else {
        let tenths = bytes.saturating_add(TENTH_GB / 2) / TENTH_GB;
        format!("{}.{} GB", tenths / 10, tenths % 10)
    }
}

/// 1012 → "1,012".
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn id32(id: i64) -> i32 {
    i32::try_from(id).unwrap_or(-1)
}

/// The colour wash for `thumb`, made once per album.
fn cached_wash(b: &Bridge, thumb: Option<&PathBuf>, cover: &Image) -> Option<Image> {
    let thumb = thumb?;
    if let Some((t, i)) = b.wash.borrow().as_ref()
        && t == thumb
    {
        return Some(i.clone());
    }
    let wash = colour_wash(cover)?;
    *b.wash.borrow_mut() = Some((thumb.clone(), wash.clone()));
    Some(wash)
}

/// Blocks across and down that the cover's colours are averaged over.
const WASH_BLOCKS: usize = 5;

/// Edge length of the colour wash image (pixels). Blended smoothly here,
/// so it stays soft even where stretching is not smoothed (the software
/// renderer).
const WASH_SIZE: usize = 96;

/// A soft wash of the cover's colours: the cover averaged over a few
/// blocks, blended smoothly between them. Drawn stretched behind Now
/// Playing.
fn colour_wash(cover: &Image) -> Option<Image> {
    let px = cover.to_rgba8()?;
    let (w, h) = (px.width() as usize, px.height() as usize);
    if w < WASH_BLOCKS || h < WASH_BLOCKS {
        return None;
    }
    let src = px.as_slice();
    let mut blocks = [[0f32; 3]; WASH_BLOCKS * WASH_BLOCKS];
    for by in 0..WASH_BLOCKS {
        for bx in 0..WASH_BLOCKS {
            let (x0, x1) = (bx * w / WASH_BLOCKS, (bx + 1) * w / WASH_BLOCKS);
            let (y0, y1) = (by * h / WASH_BLOCKS, (by + 1) * h / WASH_BLOCKS);
            let mut sum = [0u64; 3];
            for y in y0..y1 {
                for p in &src[y * w + x0..y * w + x1] {
                    sum[0] += u64::from(p.r);
                    sum[1] += u64::from(p.g);
                    sum[2] += u64::from(p.b);
                }
            }
            let n = ((x1 - x0) * (y1 - y0)).max(1) as f32;
            blocks[by * WASH_BLOCKS + bx] = sum.map(|c| c as f32 / n);
        }
    }
    // Where an output pixel falls between block centres: the two blocks
    // and how far towards the second (eased, so no seams show).
    let between = |o: usize| {
        let g = ((o as f32 + 0.5) * WASH_BLOCKS as f32 / WASH_SIZE as f32 - 0.5)
            .clamp(0.0, (WASH_BLOCKS - 1) as f32);
        let i = (g.floor() as usize).min(WASH_BLOCKS - 2);
        let t = g - i as f32;
        (i, t * t * (3.0 - 2.0 * t))
    };
    let mut out =
        slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(WASH_SIZE as u32, WASH_SIZE as u32);
    let dst = out.make_mut_slice();
    for oy in 0..WASH_SIZE {
        let (iy, ty) = between(oy);
        for ox in 0..WASH_SIZE {
            let (ix, tx) = between(ox);
            let at = |x: usize, y: usize, c: usize| blocks[y * WASH_BLOCKS + x][c];
            let mix = |c: usize| {
                let top = at(ix, iy, c) * (1.0 - tx) + at(ix + 1, iy, c) * tx;
                let bottom = at(ix, iy + 1, c) * (1.0 - tx) + at(ix + 1, iy + 1, c) * tx;
                (top * (1.0 - ty) + bottom * ty).round().clamp(0.0, 255.0) as u8
            };
            dst[oy * WASH_SIZE + ox] = slint::Rgb8Pixel {
                r: mix(0),
                g: mix(1),
                b: mix(2),
            };
        }
    }
    Some(Image::from_rgb8(out))
}

/// Decoded cover thumbnails. The files are the core's cache in the app's
/// data folder (never the music folder); only covers on screen are loaded.
#[derive(Default)]
struct ThumbCache(RefCell<HashMap<PathBuf, Image>>);

/// Enough for a few screens of covers; then start again.
const THUMB_CACHE_SIZE: usize = 240;

impl ThumbCache {
    fn clear(&self) {
        self.0.borrow_mut().clear();
    }

    fn get(&self, path: Option<&PathBuf>) -> Option<Image> {
        let path = path?;
        if let Some(i) = self.0.borrow().get(path) {
            return Some(i.clone());
        }
        let img = Image::load_from_path(path).ok()?;
        let mut cache = self.0.borrow_mut();
        if cache.len() >= THUMB_CACHE_SIZE {
            cache.clear();
        }
        cache.insert(path.clone(), img.clone());
        Some(img)
    }
}

fn album_item(a: &AlbumSummary, thumbs: &ThumbCache) -> AlbumItem {
    let cover = thumbs.get(a.thumb.as_ref());
    AlbumItem {
        id: id32(a.id),
        title: a.title.as_str().into(),
        artist: a.artist.as_str().into(),
        detail: album_detail(a).into(),
        quality: SharedString::default(),
        has_cover: cover.is_some(),
        cover: cover.unwrap_or_default(),
        year: a.year.map(|y| y.to_string()).unwrap_or_default().into(),
        genre: a.genre.as_str().into(),
    }
}

/// Albums whose covers are decoded when a row asks for them.
struct AlbumModel {
    items: Vec<AlbumSummary>,
    thumbs: Rc<ThumbCache>,
    notify: ModelNotify,
}

impl Model for AlbumModel {
    type Data = AlbumItem;

    fn row_count(&self) -> usize {
        self.items.len()
    }

    fn row_data(&self, row: usize) -> Option<AlbumItem> {
        self.items.get(row).map(|a| album_item(a, &self.thumbs))
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}

fn album_model(items: Vec<AlbumSummary>, thumbs: &Rc<ThumbCache>) -> ModelRc<AlbumItem> {
    ModelRc::new(AlbumModel {
        items,
        thumbs: thumbs.clone(),
        notify: ModelNotify::default(),
    })
}

fn song_item(s: &SongSummary, multi_disc: bool) -> SongItem {
    let number = match (s.track_no, multi_disc) {
        (0, _) => String::new(),
        (n, true) => format!("{}-{n}", s.disc_no),
        (n, false) => n.to_string(),
    };
    SongItem {
        id: id32(s.id),
        album_id: id32(s.album_id),
        number: number.into(),
        title: s.title.as_str().into(),
        artist: s.artist.as_str().into(),
        album: s.album.as_str().into(),
        duration: format_duration(s.duration_ms).into(),
        genre: s.genre.as_str().into(),
        bitrate: bitrate(s.size_bytes, s.duration_ms).into(),
        has_lyrics: s.has_lyrics,
    }
}

/// "1,023 kbps" (the file's average); empty when unknown.
fn bitrate(bytes: u64, ms: u64) -> String {
    if bytes == 0 || ms == 0 {
        return String::new();
    }
    // bits per millisecond = kbit/s
    format!("{} kbps", thousands(bytes.saturating_mul(8) / ms))
}

fn songs_model(songs: &[SongSummary], multi_disc: bool) -> ModelRc<SongItem> {
    ModelRc::new(VecModel::from(
        songs
            .iter()
            .map(|s| song_item(s, multi_disc))
            .collect::<Vec<_>>(),
    ))
}

fn repeat_text(r: RepeatMode) -> &'static str {
    match r {
        RepeatMode::Off => "Repeat: off",
        RepeatMode::All => "Repeat: all",
        RepeatMode::One => "Repeat: one",
    }
}

/// Applies core events to the window. Must be used on the UI thread.
#[derive(Clone)]
pub struct EventApplier {
    b: Rc<Bridge>,
}

impl EventApplier {
    pub fn apply(&self, ui: &AppWindow, event: Event) {
        let b = &self.b;
        match event {
            Event::ThemeChanged(mode) => set_theme(ui, mode),
            Event::Cd(view) => apply_cd(ui, b, *view),
            Event::Send(view) => {
                b.send_busy.set(match view.stage {
                    SendStage::Sending => Some(true),
                    SendStage::Fetching => Some(false),
                    _ => None,
                });
                apply_send(ui, &view, now_unix());
            }
            Event::Notice(text) => {
                ui.set_loading(SharedString::new());
                ui.set_notice_text(text.into());
            }
            Event::Settings(view) => {
                ui.set_settings(settings_data(&view));
                ui.set_sidebar_collapsed(view.sidebar_folded);
                set_text_size(ui, view.text_size);
                // Once: after "Finish" the welcome stays closed even if an
                // older view (sent before the core heard of it) comes in.
                if view.show_welcome && !b.welcome_shown.replace(true) {
                    ui.set_welcome_open(true);
                }
                *b.settings.borrow_mut() = *view;
            }
            Event::LyricsChoices {
                song_id,
                title,
                choices,
            } => {
                let items: Vec<LyricsItem> = choices.iter().map(lyrics_item).collect();
                ui.set_lyrics_choices(ModelRc::new(VecModel::from(items)));
                ui.set_lyrics_song_title(title.into());
                ui.set_lyrics_song_id(id32(song_id));
                ui.set_lyrics_open(true);
                ui.set_loading(SharedString::new());
            }
            Event::CoverChoices {
                album_id,
                title,
                choices,
            } => {
                ui.set_cover_choices(cover_items(&choices));
                ui.set_covers_album_title(title.into());
                ui.set_covers_album_id(id32(album_id));
                ui.set_covers_open(true);
                ui.set_loading(SharedString::new());
            }
            Event::CdCoverChoices {
                session,
                title,
                choices,
            } => {
                b.cd_cover_session.set(session);
                ui.set_cover_choices(cover_items(&choices));
                ui.set_covers_album_title(title.into());
                ui.set_covers_album_id(CD_COVERS);
                ui.set_covers_open(true);
                ui.set_loading(SharedString::new());
            }
            Event::Working(what) => {
                if what.is_none() {
                    ui.set_loading(SharedString::new());
                }
                ui.set_working_text(what.unwrap_or_default().into());
            }
            Event::AlbumReleases {
                choices, chosen, ..
            } => {
                let items: Vec<ReleaseItem> = choices.iter().map(release_item).collect();
                ui.set_album_releases(ModelRc::new(VecModel::from(items)));
                ui.set_album_release_chosen(chosen.unwrap_or_default().into());
                ui.set_album_releases_open(true);
                ui.set_loading(SharedString::new());
            }
            Event::UpdateAvailable(version) => ui.set_update_version(version.into()),
            Event::Problem { message, action } => {
                b.current_action.set(Some(action));
                ui.set_problem_text(message.into());
                ui.set_problem_action_text(action_label(action).into());
            }
            Event::LibraryCleared => clear_library(ui, b),
            Event::LibraryScanning { done, total } => ui.set_library_status(
                format!("Reading your music: {done} of {total} new or changed files").into(),
            ),
            Event::LibraryReady { albums, .. } => {
                ui.set_library_status(if albums == 0 {
                    "No music found in your music folder yet.".into()
                } else {
                    "".into()
                });
                request_view(ui, b);
            }
            Event::Albums(albums) => ui.set_albums(album_model(albums, &b.thumbs)),
            Event::Artists(artists) => ui.set_artists(ModelRc::new(VecModel::from(
                artists
                    .iter()
                    .map(|a| ArtistItem {
                        name: a.name.as_str().into(),
                        detail: if a.album_count == 1 {
                            "1 album".into()
                        } else {
                            format!("{} albums", a.album_count).into()
                        },
                    })
                    .collect::<Vec<_>>(),
            ))),
            Event::ArtistAlbums { artist, albums } => {
                // An artist no longer in the music folder: none chosen.
                ui.set_artist(if albums.is_empty() {
                    SharedString::new()
                } else {
                    artist.into()
                });
                ui.set_artist_albums(album_model(albums, &b.thumbs));
            }
            Event::Songs(songs) => {
                *b.song_ids.borrow_mut() = songs.iter().map(|s| s.id).collect();
                ui.set_songs(songs_model(&songs, false));
            }
            Event::AlbumOpened { album, songs } => {
                let multi_disc = songs.iter().any(|s| s.disc_no > 1);
                let mut item = album_item(&album, &b.thumbs);
                item.quality = album_quality(&songs).into();
                ui.set_album(item);
                ui.set_album_songs(songs_model(&songs, multi_disc));
                let missing = songs.iter().filter(|s| !s.has_lyrics).count();
                ui.set_album_missing_lyrics(i32::try_from(missing).unwrap_or(i32::MAX));
                ui.set_music_view(MusicView::Album);
            }
            Event::NowPlaying(n) => {
                b.repeat.set(n.repeat);
                if let Some(s) = &n.song {
                    b.duration_ms.set(s.duration_ms);
                }
                let cover = b.thumbs.get(n.thumb.as_ref());
                let wash = cover
                    .as_ref()
                    .and_then(|c| cached_wash(b, n.thumb.as_ref(), c));
                // The large cover once it is made for this album.
                let large = b
                    .large_cover
                    .borrow()
                    .as_ref()
                    .filter(|(t, _)| Some(t) == n.thumb.as_ref())
                    .map(|(_, i)| i.clone());
                *b.now_thumb.borrow_mut() = n.thumb.clone();
                let song = n.song.as_ref();
                ui.set_now(NowInfo {
                    has_song: song.is_some(),
                    song_id: song.map_or(-1, |s| id32(s.id)),
                    title: song.map(|s| s.title.as_str()).unwrap_or_default().into(),
                    artist: song.map(|s| s.artist.as_str()).unwrap_or_default().into(),
                    album: song.map(|s| s.album.as_str()).unwrap_or_default().into(),
                    album_id: song.map_or(-1, |s| id32(s.album_id)),
                    has_cover: cover.is_some(),
                    cover: large.or(cover).unwrap_or_default(),
                    has_wash: wash.is_some(),
                    wash: wash.unwrap_or_default(),
                    playing: n.state == PlaybackState::Playing || n.state == PlaybackState::Loading,
                    shuffle: n.shuffle,
                    repeat_text: repeat_text(n.repeat).into(),
                    repeat_on: n.repeat != RepeatMode::Off,
                    repeat_one: n.repeat == RepeatMode::One,
                    volume: f32::from(n.volume) / 100.0,
                });
                if song.is_none() {
                    ui.set_progress(0.0);
                    ui.set_position_text("".into());
                    ui.set_duration_text("".into());
                }
            }
            Event::LargeCover { thumb, cover } => {
                let Ok(img) = Image::load_from_path(&cover) else {
                    return;
                };
                if b.now_thumb.borrow().as_ref() == Some(&thumb) {
                    let mut now = ui.get_now();
                    if now.has_cover {
                        now.cover = img.clone();
                        ui.set_now(now);
                    }
                }
                *b.large_cover.borrow_mut() = Some((thumb, img));
            }
            Event::Position {
                position_ms,
                duration_ms,
            } => {
                let duration = if duration_ms > 0 {
                    duration_ms
                } else {
                    b.duration_ms.get()
                };
                b.duration_ms.set(duration);
                ui.set_progress(if duration > 0 {
                    (position_ms as f64 / duration as f64).min(1.0) as f32
                } else {
                    0.0
                });
                ui.set_position_text(format_duration(position_ms).into());
                ui.set_duration_text(format_duration(duration).into());
            }
            Event::Lyrics { lines, synced } => {
                ui.set_lyric_line(-1);
                ui.set_lyrics_synced(synced);
                ui.set_lyrics(ModelRc::new(VecModel::from(
                    lines
                        .into_iter()
                        .map(SharedString::from)
                        .collect::<Vec<_>>(),
                )));
            }
            Event::LyricLine(line) => {
                ui.set_lyric_line(line.and_then(|l| i32::try_from(l).ok()).unwrap_or(-1));
            }
        }
    }
}

/// Nothing from the old music folder stays on screen.
fn clear_library(ui: &AppWindow, b: &Bridge) {
    let empty_albums = || ModelRc::new(VecModel::<AlbumItem>::default());
    ui.set_albums(empty_albums());
    ui.set_artist_albums(empty_albums());
    ui.set_artists(ModelRc::new(VecModel::<ArtistItem>::default()));
    ui.set_songs(ModelRc::new(VecModel::<SongItem>::default()));
    ui.set_album_songs(ModelRc::new(VecModel::<SongItem>::default()));
    ui.set_album_missing_lyrics(0);
    ui.set_album(AlbumItem::default());
    ui.set_artist(SharedString::new());
    b.song_ids.borrow_mut().clear();
    b.thumbs.clear();
    if ui.get_music_view() == MusicView::Album {
        ui.set_music_view(MusicView::Albums);
    }
    ui.set_library_status("Reading your music folder...".into());
}

fn clear_problem(ui: &AppWindow) {
    ui.set_problem_text("".into());
    ui.set_problem_action_text("".into());
}

/// A message that tells the user to copy the diagnostics gets the button
/// that does it, wherever it is shown.
fn asks_for_diagnostics(message: &str) -> bool {
    message.to_lowercase().contains("diagnostics")
}

/// Button text for each action, in plain words.
pub fn action_label(action: Action) -> &'static str {
    match action {
        Action::TryAgain => "Try again",
        Action::OpenSettings => "Open settings",
        Action::CopyDiagnostics => "Copy diagnostics",
        Action::OpenDownloadPage => "Download",
        Action::OpenLogFolder => "Open log folder",
    }
}

pub fn to_ui_mode(mode: ApiThemeMode) -> ThemeMode {
    match mode {
        ApiThemeMode::System => ThemeMode::System,
        ApiThemeMode::Light => ThemeMode::Light,
        ApiThemeMode::Dark => ThemeMode::Dark,
    }
}

pub fn to_api_mode(mode: ThemeMode) -> ApiThemeMode {
    match mode {
        ThemeMode::System => ApiThemeMode::System,
        ThemeMode::Light => ApiThemeMode::Light,
        ThemeMode::Dark => ApiThemeMode::Dark,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn window() -> AppWindow {
        i_slint_backend_testing::init_no_event_loop();
        create_window(ApiThemeMode::Light).unwrap()
    }

    #[test]
    fn colour_wash_is_soft_and_keeps_the_colours() {
        // Left half red, right half blue.
        let mut px = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(100, 100);
        for (i, p) in px.make_mut_slice().iter_mut().enumerate() {
            *p = if i % 100 < 50 {
                slint::Rgb8Pixel { r: 200, g: 0, b: 0 }
            } else {
                slint::Rgb8Pixel { r: 0, g: 0, b: 200 }
            };
        }
        let wash = colour_wash(&Image::from_rgb8(px)).unwrap();
        let out = wash.to_rgb8().unwrap();
        assert_eq!(
            (out.width(), out.height()),
            (WASH_SIZE as u32, WASH_SIZE as u32)
        );
        let row = &out.as_slice()[..WASH_SIZE];
        assert_eq!((row[0].r, row[0].b), (200, 0));
        assert_eq!((row[WASH_SIZE - 1].r, row[WASH_SIZE - 1].b), (0, 200));
        // No hard edges: neighbours differ by a few levels at most.
        for pair in row.windows(2) {
            assert!(pair[0].r.abs_diff(pair[1].r) <= 12, "{pair:?}");
        }
    }

    #[test]
    fn theme_switches_live() {
        let ui = window();
        let theme = ui.global::<Theme>();
        assert!(!theme.get_dark());
        let light_bg = theme.get_bg();
        let applier = wire(&ui, |_| {}, |_| {});
        applier.apply(&ui, Event::ThemeChanged(ApiThemeMode::Dark));
        assert!(theme.get_dark());
        assert_ne!(theme.get_bg(), light_bg);
        // Built-in widgets follow Palette: it must match the pick.
        assert!(ui.get_palette_dark());
        applier.apply(&ui, Event::ThemeChanged(ApiThemeMode::Light));
        assert!(!theme.get_dark());
        assert_eq!(theme.get_bg(), light_bg);
        assert!(!ui.get_palette_dark());
        // System hands the palette back to the OS (light in the test backend).
        applier.apply(&ui, Event::ThemeChanged(ApiThemeMode::Dark));
        applier.apply(&ui, Event::ThemeChanged(ApiThemeMode::System));
        assert!(!ui.get_palette_dark());
        assert!(!theme.get_dark());
    }

    #[test]
    fn theme_choice_sends_command() {
        let ui = window();
        let sent = Rc::new(RefCell::new(Vec::new()));
        let s = sent.clone();
        wire(&ui, move |c| s.borrow_mut().push(c), |_| {});
        ui.invoke_theme_selected(ThemeMode::Dark);
        assert_eq!(*sent.borrow(), vec![Command::SetTheme(ApiThemeMode::Dark)]);
    }

    #[test]
    fn problem_shows_one_action_and_clears() {
        let ui = window();
        let ran = Rc::new(Cell::new(None));
        let r = ran.clone();
        let applier = wire(&ui, |_| {}, move |a| r.set(Some(a)));
        applier.apply(
            &ui,
            Event::Problem {
                message: "Something went wrong.".into(),
                action: Action::CopyDiagnostics,
            },
        );
        assert_eq!(ui.get_problem_action_text(), "Copy diagnostics");
        ui.invoke_problem_action_clicked();
        assert_eq!(ran.get(), Some(Action::CopyDiagnostics));
        assert_eq!(ui.get_problem_text(), "");
    }

    /// Press and let go of one key.
    fn key(ui: &AppWindow, k: slint::platform::Key) {
        use slint::platform::WindowEvent;
        let text: SharedString = k.into();
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text });
    }

    #[test]
    fn keyboard_reaches_settings_dialogs_and_sliders() {
        use i_slint_backend_testing::{AccessibleRole, ElementHandle};
        use slint::platform::Key;
        let ui = window();
        let sent = Rc::new(RefCell::new(Vec::new()));
        let s = sent.clone();
        let applier = wire(&ui, move |c| s.borrow_mut().push(c), |_| {});
        applier.apply(
            &ui,
            Event::Settings(Box::new(SettingsView {
                text_size: 100,
                max_retries: 10,
                ..SettingsView::default()
            })),
        );
        ui.set_page(Page::Settings);
        let open_group = |ui: &AppWindow| {
            ui_elements(ui)
                .find(|e| {
                    e.accessible_role() == Some(AccessibleRole::Button)
                        && e.accessible_expanded() == Some(true)
                })
                .and_then(|e| e.accessible_label())
        };
        // Tab along; at each stop Space acts. The settings parts open in
        // their order on the page.
        let mut opened = Vec::new();
        for _ in 0..60 {
            key(&ui, Key::Tab);
            key(&ui, Key::Space);
            if let Some(label) = open_group(&ui) {
                opened.push(label.to_string());
                key(&ui, Key::Space); // close it again
                assert_eq!(open_group(&ui), None);
            }
            // A sidebar entry may have changed the page.
            ui.set_page(Page::Settings);
            ui.set_sidebar_collapsed(false);
        }
        assert!(
            opened.starts_with(&[
                "Music folder".to_string(),
                "Appearance".into(),
                "Ripping".into(),
                "File names".into()
            ]),
            "{opened:?}"
        );

        // Escape closes a dialog; its Cancel is the same.
        ui.set_quit_asking(true);
        key(&ui, Key::Escape);
        assert!(!ui.get_quit_asking());

        // The volume answers to the arrow keys (as screen readers ask).
        let volume = ElementHandle::find_by_accessible_label(&ui, "Volume")
            .find(|e| e.accessible_role() == Some(AccessibleRole::Slider))
            .unwrap();
        // (at 0: nothing has set it in this test)
        volume.invoke_accessible_increment_action();
        assert_eq!(sent.borrow().last(), Some(&Command::SetVolume(5)));
        volume.invoke_accessible_decrement_action();
        assert_eq!(sent.borrow().last(), Some(&Command::SetVolume(0)));

        // Text size scales the theme.
        ui.invoke_setting_index("text-size".into(), 2);
        assert_eq!(
            sent.borrow().last(),
            Some(&Command::SetSetting(Setting::TextSize(130)))
        );
        applier.apply(
            &ui,
            Event::Settings(Box::new(SettingsView {
                text_size: 130,
                ..SettingsView::default()
            })),
        );
        assert!((ui.global::<Theme>().get_text_scale() - 1.3).abs() < 1e-6);
        assert_eq!(ui.get_settings().text_size_index, 2);
    }

    fn ui_elements(ui: &AppWindow) -> impl Iterator<Item = i_slint_backend_testing::ElementHandle> {
        use i_slint_backend_testing::ElementRoot;
        ui.root_element().query_descendants().find_all().into_iter()
    }

    #[test]
    fn opening_the_ripping_settings_changes_nothing() {
        let ui = window();
        let sent = Rc::new(RefCell::new(Vec::new()));
        let s = sent.clone();
        let applier = wire(&ui, move |c| s.borrow_mut().push(c), |_| {});
        let view = SettingsView {
            paranoia: 3,
            max_retries: 10,
            ..SettingsView::default()
        };
        applier.apply(&ui, Event::Settings(Box::new(view.clone())));
        ui.set_page(Page::Settings);
        click(&ui, "Ripping");
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(100));
        applier.apply(&ui, Event::Settings(Box::new(view)));
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(100));
        assert_eq!(ui.get_settings().paranoia_index, 0);
        let changed: Vec<Command> = sent
            .borrow()
            .iter()
            .filter(|c| matches!(c, Command::SetSetting(Setting::Paranoia(_))))
            .cloned()
            .collect();
        assert!(changed.is_empty(), "{changed:?}");
    }

    #[test]
    fn welcome_on_first_start_and_the_new_settings() {
        let ui = window();
        let ran = Rc::new(RefCell::new(Vec::new()));
        let r = ran.clone();
        let sent = Rc::new(RefCell::new(Vec::new()));
        let s = sent.clone();
        let applier = wire(
            &ui,
            move |c| s.borrow_mut().push(c),
            move |a| r.borrow_mut().push(a),
        );
        let first = SettingsView {
            show_welcome: true,
            music_folder: "/home/sam/Music".into(),
            max_retries: 10,
            ..SettingsView::default()
        };
        applier.apply(&ui, Event::Settings(Box::new(first.clone())));
        assert!(ui.get_welcome_open());

        // Three steps; the last one offers the server set-up.
        click(&ui, "Next step");
        click(&ui, "Dark");
        click(&ui, "Previous step");
        click(&ui, "Next step");
        click(&ui, "Next step");
        click(&ui, "Set up server");
        assert!(!ui.get_welcome_open());
        assert_eq!(ui.get_page(), Page::Send);
        assert!(ui.get_send_editing());
        assert!(
            sent.borrow()
                .contains(&Command::SetTheme(ApiThemeMode::Dark))
        );
        assert!(
            sent.borrow()
                .contains(&Command::SetSetting(Setting::WelcomeDone))
        );
        // A view sent before the core heard "done" does not bring it back.
        applier.apply(&ui, Event::Settings(Box::new(first.clone())));
        assert!(!ui.get_welcome_open());

        // Settings → the new choices.
        let d = ui.get_settings();
        assert_eq!(d.retry_index, 1, "10 times");
        assert_eq!(d.speed_index, 0, "no limit");
        ui.invoke_setting_index("retries".into(), 3);
        ui.invoke_setting_index("speed".into(), 2);
        ui.invoke_setting_index("speed".into(), 0);
        ui.invoke_setting_bool("prefer-synced".into(), false);
        ui.invoke_setting_bool("detailed-log".into(), true);
        ui.invoke_tool_picked("rclone-path".into(), "/opt/rclone".into());
        ui.invoke_setting_text("rclone-path".into(), "".into());
        ui.invoke_rebuild_library();
        let tail: Vec<Command> = sent.borrow().iter().rev().take(8).rev().cloned().collect();
        assert_eq!(
            tail,
            [
                Command::SetSetting(Setting::MaxRetries(50)),
                Command::SetSetting(Setting::BandwidthLimit(Some("2M".into()))),
                Command::SetSetting(Setting::BandwidthLimit(None)),
                Command::SetSetting(Setting::PreferSynced(false)),
                Command::SetSetting(Setting::DetailedLog(true)),
                Command::SetSetting(Setting::RclonePath(Some("/opt/rclone".into()))),
                Command::SetSetting(Setting::RclonePath(None)),
                Command::RebuildLibrary,
            ]
        );
        ui.invoke_open_log_folder();
        assert_eq!(*ran.borrow(), [Action::OpenLogFolder]);

        // Values set by hand in the file still show.
        applier.apply(
            &ui,
            Event::Settings(Box::new(SettingsView {
                max_retries: 7,
                bandwidth_limit: "750k".into(),
                ..first
            })),
        );
        let d = ui.get_settings();
        assert_eq!(d.retry_labels.row_data(4).as_deref(), Some("7 times"));
        assert_eq!(d.retry_index, 4);
        assert_eq!(d.speed_index, 6, "Custom");
        assert_eq!(d.speed_custom, "750k");
        assert_eq!(speed_limit("3.5").as_deref(), Some("3.5M"));
        assert_eq!(speed_limit(" 750k ").as_deref(), Some("750K"));
        assert_eq!(speed_limit("2 G").as_deref(), Some("2G"));
        for bad in ["", "0", "-1", "fast", "3x", "nan", "inf"] {
            assert_eq!(speed_limit(bad), None, "{bad}");
        }
        ui.invoke_setting_text("speed-typing".into(), "fa".into());
        assert_eq!(sent.borrow().last(), Some(&Command::RebuildLibrary));
        ui.invoke_setting_text("speed-typing".into(), "3.5".into());
        assert_eq!(
            sent.borrow().last(),
            Some(&Command::SetSetting(Setting::BandwidthLimit(Some(
                "3.5M".into()
            ))))
        );
        ui.invoke_setting_text("speed".into(), "fast".into());
        assert_eq!(
            sent.borrow().last(),
            Some(&Command::SetSetting(Setting::BandwidthLimit(Some(
                "fast".into()
            ))))
        );
    }

    #[test]
    fn diagnostics_offered_where_asked_for_and_updates_announced() {
        let ui = window();
        let ran = Rc::new(RefCell::new(Vec::new()));
        let r = ran.clone();
        let sent = Rc::new(RefCell::new(Vec::new()));
        let s = sent.clone();
        let applier = wire(
            &ui,
            move |c| s.borrow_mut().push(c),
            move |a| r.borrow_mut().push(a),
        );
        assert_eq!(ui.get_issues_url(), ISSUES_URL);

        // A CD problem that asks for the diagnostics gets the button.
        let mut v = cd_view(CdStage::NoDisc);
        v.problem = Some("The CD reader (cyanrip) could not be started. Copy the diagnostics and report the problem.".into());
        applier.apply(&ui, Event::Cd(Box::new(v)));
        assert!(ui.get_cd_problem_diagnostics());
        let mut v = cd_view(CdStage::NoDisc);
        v.problem = Some("The drive could not be opened.".into());
        applier.apply(&ui, Event::Cd(Box::new(v)));
        assert!(!ui.get_cd_problem_diagnostics());
        ui.invoke_copy_diagnostics();
        assert_eq!(*ran.borrow(), [Action::CopyDiagnostics]);

        // So does a failed send, and a server check.
        applier.apply(
            &ui,
            Event::Send(Box::new(SendView {
                stage: SendStage::Failed,
                detail: "Sending did not work. Try again; if it keeps failing, copy the diagnostics and report the problem.".into(),
                setup_problem: "This user may not save files in that folder on the server.".into(),
                ..Default::default()
            })),
        );
        assert!(ui.get_send_detail_diagnostics());
        assert!(!ui.get_send_setup_diagnostics());

        // A newer version: the banner, and its link.
        assert_eq!(ui.get_update_version(), "");
        applier.apply(&ui, Event::UpdateAvailable("0.2.0".into()));
        assert_eq!(ui.get_update_version(), "0.2.0");
        ui.invoke_open_download_page();
        assert_eq!(ran.borrow().last(), Some(&Action::OpenDownloadPage));

        ui.invoke_setting_bool("updates".into(), false);
        assert_eq!(
            sent.borrow().last(),
            Some(&Command::SetSetting(Setting::CheckForUpdates(false)))
        );
    }

    #[test]
    fn app_name_comes_from_the_constant() {
        let ui = window();
        assert_eq!(ui.get_app_name(), APP_NAME);
    }

    fn sent_log(ui: &AppWindow) -> (EventApplier, Rc<RefCell<Vec<Command>>>) {
        let sent = Rc::new(RefCell::new(Vec::new()));
        let s = sent.clone();
        let applier = wire(ui, move |c| s.borrow_mut().push(c), |_| {});
        (applier, sent)
    }

    fn album(id: i64, thumb: Option<PathBuf>) -> AlbumSummary {
        AlbumSummary {
            id,
            title: "Out of Time".into(),
            artist: "R.E.M.".into(),
            year: Some(1991),
            genre: "Rock".into(),
            track_count: 11,
            duration_ms: 44 * 60_000 + 10_000,
            thumb,
        }
    }

    fn song(id: i64, disc_no: u32, track_no: u32) -> SongSummary {
        SongSummary {
            id,
            album_id: 1,
            title: format!("Song {id}"),
            artist: "R.E.M.".into(),
            album: "Out of Time".into(),
            disc_no,
            track_no,
            duration_ms: 187_000,
            has_lyrics: true,
            genre: String::new(),
            size_bytes: 30_000_000,
            sample_rate: 44_100,
            bits: 16,
        }
    }

    #[test]
    fn library_ready_asks_for_the_current_view() {
        let ui = window();
        let (applier, sent) = sent_log(&ui);
        applier.apply(
            &ui,
            Event::LibraryReady {
                albums: 3,
                tracks: 30,
            },
        );
        assert_eq!(
            *sent.borrow(),
            vec![Command::ListAlbums {
                sort: AlbumSort::Artist,
                search: String::new()
            }]
        );
        ui.set_music_view(MusicView::Songs);
        ui.set_song_sort(2);
        ui.set_song_search("helena".into());
        ui.invoke_list_changed();
        assert_eq!(
            sent.borrow().last(),
            Some(&Command::ListSongs {
                sort: SongSort::Album,
                search: "helena".into()
            })
        );
        // Each list keeps its own search.
        ui.set_music_view(MusicView::Artists);
        ui.set_artist_sort(1);
        ui.set_artist_search("rem".into());
        ui.invoke_list_changed();
        assert_eq!(
            sent.borrow().last(),
            Some(&Command::ListArtists {
                sort: ArtistSort::MostAlbums,
                search: "rem".into()
            })
        );
        ui.set_music_view(MusicView::Albums);
        ui.invoke_music_view_opened(MusicView::Albums);
        assert_eq!(
            sent.borrow().last(),
            Some(&Command::ListAlbums {
                sort: AlbumSort::Artist,
                search: String::new()
            })
        );
    }

    #[test]
    fn albums_load_covers_when_asked() {
        let ui = window();
        let (applier, _) = sent_log(&ui);
        let png = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tags/tests/fixtures/tiny.png");
        applier.apply(
            &ui,
            Event::Albums(vec![
                album(1, Some(png)),
                album(2, None),
                album(3, Some("/nope.jpg".into())),
            ]),
        );
        let model = ui.get_albums();
        assert_eq!(model.row_count(), 3);
        let first = model.row_data(0).unwrap();
        assert!(first.has_cover);
        assert_eq!(first.detail, "1991 · 11 songs · 44 min");
        assert!(!model.row_data(1).unwrap().has_cover);
        assert!(!model.row_data(2).unwrap().has_cover);
    }

    #[test]
    fn playing_from_the_songs_list_sends_its_order() {
        let ui = window();
        let (applier, sent) = sent_log(&ui);
        applier.apply(&ui, Event::Songs(vec![song(5, 1, 2), song(7, 1, 1)]));
        ui.invoke_play_song(1);
        assert_eq!(
            sent.borrow().last(),
            Some(&Command::PlaySongs {
                song_ids: vec![5, 7],
                start: 1
            })
        );
    }

    #[test]
    fn an_opened_album_numbers_discs() {
        let ui = window();
        let (applier, sent) = sent_log(&ui);
        applier.apply(
            &ui,
            Event::AlbumOpened {
                album: album(1, None),
                songs: vec![song(1, 1, 1), song(2, 2, 1)],
            },
        );
        assert_eq!(ui.get_music_view(), MusicView::Album);
        assert_eq!(ui.get_album_songs().row_data(1).unwrap().number, "2-1");
        ui.invoke_play_album(1, 1, false);
        assert_eq!(
            sent.borrow().last(),
            Some(&Command::PlayAlbum {
                album_id: 1,
                start: 1,
                shuffle: false
            })
        );
    }

    #[test]
    fn now_playing_position_and_lyrics() {
        let ui = window();
        let (applier, sent) = sent_log(&ui);
        applier.apply(
            &ui,
            Event::NowPlaying(sloppy_core_api::NowPlaying {
                state: PlaybackState::Playing,
                song: Some(song(5, 1, 2)),
                queue_index: Some(0),
                queue_len: 1,
                repeat: RepeatMode::All,
                volume: 50,
                ..Default::default()
            }),
        );
        let now = ui.get_now();
        assert!(now.has_song && now.playing);
        assert_eq!(now.title, "Song 5");
        assert_eq!(now.repeat_text, "Repeat: all");
        assert!(now.repeat_on && !now.repeat_one);
        applier.apply(
            &ui,
            Event::Position {
                position_ms: 93_500,
                duration_ms: 187_000,
            },
        );
        assert_eq!(ui.get_position_text(), "1:33");
        assert_eq!(ui.get_duration_text(), "3:07");
        assert!((ui.get_progress() - 0.5).abs() < 0.01);
        ui.invoke_seek(0.25);
        assert_eq!(sent.borrow().last(), Some(&Command::Seek(46_750)));
        ui.invoke_repeat_clicked();
        assert_eq!(
            sent.borrow().last(),
            Some(&Command::SetRepeat(RepeatMode::One))
        );
        ui.invoke_volume(0.333);
        assert_eq!(sent.borrow().last(), Some(&Command::SetVolume(33)));

        applier.apply(
            &ui,
            Event::Lyrics {
                lines: vec!["one".into(), "two".into()],
                synced: true,
            },
        );
        assert_eq!(ui.get_lyrics().row_count(), 2);
        assert_eq!(ui.get_lyric_line(), -1);
        applier.apply(&ui, Event::LyricLine(Some(1)));
        assert_eq!(ui.get_lyric_line(), 1);
        ui.invoke_lyric_clicked(0);
        assert_eq!(sent.borrow().last(), Some(&Command::SeekToLyricLine(0)));
    }

    #[test]
    fn album_details_say_what_the_files_are() {
        let songs = vec![song(1, 1, 1), song(2, 1, 2)];
        // 60 MB over 374 s.
        assert_eq!(
            album_quality(&songs),
            "FLAC · 16-bit / 44.1 kHz · 60 MB · 1,283 kbps"
        );
        let mut hi = songs.clone();
        hi[1].sample_rate = 96_000;
        hi[1].bits = 24;
        assert_eq!(
            album_quality(&hi),
            "FLAC · mixed bit depths and sample rates · 60 MB · 1,283 kbps"
        );
        hi[0].sample_rate = 48_000;
        hi[0].bits = 24;
        hi[1].sample_rate = 48_000;
        hi[0].size_bytes = 1_234_000_000;
        // 1.234 GB + 30 MB, rounded.
        assert!(album_quality(&hi).starts_with("FLAC · 24-bit / 48 kHz · 1.3 GB"));
        assert_eq!(album_quality(&[]), "");
    }

    /// The album view's artist opens that artist, also after another
    /// artist was shown (opening the tab asks for that one again).
    #[test]
    fn album_artist_link_opens_that_artist() {
        let ui = window();
        let (applier, sent) = sent_log(&ui);
        applier.apply(
            &ui,
            Event::ArtistAlbums {
                artist: "Nirvana".into(),
                albums: vec![album(2, None)],
            },
        );
        applier.apply(
            &ui,
            Event::AlbumOpened {
                album: album(1, None),
                songs: vec![song(1, 1, 1)],
            },
        );
        click(&ui, "Artist: R.E.M.");
        assert_eq!(ui.get_music_view(), MusicView::Artists);
        let last_artist = sent.borrow().iter().rev().find_map(|c| match c {
            Command::OpenArtist(a) => Some(a.clone()),
            _ => None,
        });
        assert_eq!(last_artist.as_deref(), Some("R.E.M."));
    }

    #[test]
    fn durations_read_naturally() {
        assert_eq!(format_duration(0), "0:00");
        assert_eq!(format_duration(187_999), "3:07");
        assert_eq!(format_duration(3_723_000), "1:02:03");
    }

    /// One press-and-release on the first button labelled `label`.
    fn click(ui: &AppWindow, label: &str) {
        use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementRoot};
        let el = ElementHandle::find_by_accessible_label(ui, label)
            .find(|e| e.accessible_role() == Some(AccessibleRole::Button))
            .unwrap_or_else(|| {
                let all: Vec<String> = ui
                    .root_element()
                    .query_descendants()
                    .find_all()
                    .into_iter()
                    .filter_map(|e| {
                        Some(format!(
                            "{:?}={:?}",
                            e.accessible_role()?,
                            e.accessible_label()?
                        ))
                    })
                    .collect();
                panic!("no button labelled {label}: {all:?}")
            });
        el.mock_single_click(slint::platform::PointerEventButton::Left);
    }

    /// Type into the text field with this label.
    fn type_into(ui: &AppWindow, label: &str, text: &str) {
        use i_slint_backend_testing::{AccessibleRole, ElementHandle};
        let el = ElementHandle::find_by_accessible_label(ui, label)
            .find(|e| e.accessible_role() == Some(AccessibleRole::TextInput))
            .unwrap_or_else(|| panic!("no text field labelled {label}"));
        el.set_accessible_value(text);
    }

    #[test]
    fn send_screen_sets_up_a_server_then_sends() {
        let ui = window();
        ui.window().set_size(slint::PhysicalSize::new(1100, 720));
        let (applier, sent) = sent_log(&ui);
        click(&ui, "Send to server");
        applier.apply(
            &ui,
            Event::Send(Box::new(SendView {
                status: "Set up the server your music goes to.".into(),
                ..SendView::default()
            })),
        );
        type_into(&ui, "Server", "192.168.1.20");
        type_into(&ui, "Share", "Media");
        type_into(&ui, "Folder in the share", "Music/Library");
        type_into(&ui, "User", "music");
        type_into(&ui, "Password", "hunter2");
        click(&ui, "Check and save");
        let saved = sent.borrow().last().cloned();
        assert_eq!(
            saved,
            Some(Command::SaveServer {
                server: ServerForm {
                    kind: ServerKind::Smb,
                    host: "192.168.1.20".into(),
                    port: 0,
                    user: "music".into(),
                    share: "Media".into(),
                    path: "Music/Library".into(),
                    key_file: String::new(),
                },
                password: Some(Password("hunter2".into())),
            })
        );

        // SFTP with a key: no password is sent.
        click(&ui, "SFTP");
        type_into(&ui, "Folder on the server", "/mnt/user/music");
        type_into(&ui, "Key file", "/home/a/.ssh/id_ed25519");
        click(&ui, "Check and save");
        let Some(Command::SaveServer { server, password }) = sent.borrow().last().cloned() else {
            panic!()
        };
        assert_eq!(server.kind, ServerKind::Sftp);
        assert_eq!(server.path, "/mnt/user/music");
        assert_eq!(password, None);

        // Saved and compared: one button sends.
        let form = ServerForm {
            kind: ServerKind::Smb,
            host: "192.168.1.20".into(),
            port: 445,
            user: "music".into(),
            share: "Media".into(),
            path: "Music/Library".into(),
            key_file: String::new(),
        };
        applier.apply(
            &ui,
            Event::Send(Box::new(SendView {
                stage: SendStage::Previewed,
                server: Some(form),
                server_text: "music@192.168.1.20 › Media/Music/Library".into(),
                status: "1 new album to send (312 MB).".into(),
                preview: Some(sloppy_core_api::SendPreview {
                    new_albums: 1,
                    files: 12,
                    bytes: 312_000_000,
                    ..Default::default()
                }),
                ..SendView::default()
            })),
        );
        assert_eq!(ui.get_send_server().port, "", "the usual port is not shown");
        click(&ui, "Send 312 MB");
        assert_eq!(sent.borrow().last(), Some(&Command::StartSend));

        // The albums it found are listed.
        applier.apply(
            &ui,
            Event::Send(Box::new(SendView {
                stage: SendStage::Previewed,
                server: Some(ServerForm::default()),
                server_text: "music@192.168.1.20 › Media".into(),
                albums: vec![SendAlbum {
                    folder: "AC-DC/Back in Black (1980)".into(),
                    files: 12,
                    bytes: 312_000_000,
                    ..SendAlbum::default()
                }],
                ..SendView::default()
            })),
        );
        let row = ui.get_send_albums().row_data(0).unwrap();
        assert_eq!(
            (row.title.as_str(), row.artist.as_str(), row.state.as_str()),
            ("Back in Black (1980)", "AC-DC", "New")
        );
        assert_eq!(row.detail, "12 files · 312 MB");

        // The pencil by the server changes it; Cancel goes back and
        // compares again.
        click(&ui, "Change server");
        assert!(ui.get_send_editing());
        click(&ui, "Cancel");
        assert!(!ui.get_send_editing());
        assert_eq!(
            sent.borrow().last(),
            Some(&Command::RefreshSend),
            "compares again"
        );
        // A check that passes closes the form, even when only the
        // password changed (the server's name stays the same).
        ui.set_send_editing(true);
        let saved = SendView {
            server: Some(ServerForm::default()),
            server_text: "music@192.168.1.20 › Media".into(),
            ..SendView::default()
        };
        applier.apply(
            &ui,
            Event::Send(Box::new(SendView {
                stage: SendStage::Testing,
                ..saved.clone()
            })),
        );
        tick(1);
        applier.apply(
            &ui,
            Event::Send(Box::new(SendView {
                stage: SendStage::Previewing,
                notice: "Connected to music@192.168.1.20 › Media.".into(),
                ..saved
            })),
        );
        tick(1);
        assert!(!ui.get_send_editing(), "back to the comparison");

        // Settings can change or forget it too.
        // Tall enough for the last settings group to be on screen.
        ui.window().set_size(slint::PhysicalSize::new(1100, 1600));
        ui.set_page(Page::Settings);
        click(&ui, "Server");
        tick(25);
        click(&ui, "Forget server");
        assert_eq!(sent.borrow().last(), Some(&Command::ForgetServer));
        click(&ui, "Change server");
        assert_eq!(ui.get_page(), Page::Send);
        assert!(ui.get_send_editing());
    }

    fn has_button(ui: &AppWindow, label: &str) -> bool {
        use i_slint_backend_testing::{AccessibleRole, ElementHandle};
        ElementHandle::find_by_accessible_label(ui, label)
            .any(|e| e.accessible_role() == Some(AccessibleRole::Button))
    }

    /// Decision 0007: after another computer sent, Download first (blue)
    /// or Send anyway; the trash is offered and emptied only after a yes.
    #[test]
    fn download_first_and_the_trash() {
        let ui = window();
        ui.window().set_size(slint::PhysicalSize::new(1100, 720));
        let (applier, sent) = sent_log(&ui);
        click(&ui, "Send to server");
        let view = SendView {
            stage: SendStage::Previewed,
            server: Some(ServerForm::default()),
            server_text: "music@192.168.1.20 › music/Library".into(),
            preview: Some(sloppy_core_api::SendPreview {
                new_albums: 1,
                files: 3,
                bytes: 30_000_000,
                ..Default::default()
            }),
            newer_on_server: "LIVING-ROOM sent music to the server on 11 Dec 2026.".into(),
            trash: Some(sloppy_core_api::TrashView {
                server_bytes: 4_000_000,
                local_bytes: 0,
                moved_now: 2,
            }),
            ..SendView::default()
        };
        applier.apply(&ui, Event::Send(Box::new(view.clone())));
        assert!(!has_button(&ui, "Send 30 MB"), "no plain send");
        click(&ui, "Download first");
        assert_eq!(sent.borrow().last(), Some(&Command::PreviewFetch));
        click(&ui, "Send anyway");
        assert_eq!(sent.borrow().last(), Some(&Command::SendAnyway));
        assert_eq!(
            ui.get_send_trash_text(),
            "2 files replaced or removed by this copy are in the trash. The trash holds \
             4 MB on the server. Empty it once you are sure you do not need those files."
        );
        click(&ui, "Empty trash");
        assert!(ui.get_send_trash_asking());
        assert_eq!(
            sent.borrow().last(),
            Some(&Command::SendAnyway),
            "asks first"
        );
        click(&ui, "Keep it");
        assert!(!ui.get_send_trash_asking());
        // Up to date: the usual Send button.
        let view = SendView {
            newer_on_server: String::new(),
            ..view
        };
        applier.apply(&ui, Event::Send(Box::new(view)));
        click(&ui, "Send 30 MB");
        assert_eq!(sent.borrow().last(), Some(&Command::StartSend));
    }

    #[test]
    fn bringing_music_from_the_server_asks_first() {
        let ui = window();
        ui.window().set_size(slint::PhysicalSize::new(1100, 720));
        let (applier, sent) = sent_log(&ui);
        click(&ui, "Send to server");
        let view = SendView {
            stage: SendStage::Previewed,
            server: Some(ServerForm::default()),
            server_text: "music@192.168.1.20 › music/Library".into(),
            ..SendView::default()
        };
        applier.apply(&ui, Event::Send(Box::new(view.clone())));
        // "Check for new music" compares again.
        click(&ui, "Check for new music");
        assert_eq!(sent.borrow().last(), Some(&Command::PreviewSend));
        // On the send screen (not in Settings).
        click(&ui, "Download music from server");
        assert_eq!(sent.borrow().last(), Some(&Command::PreviewFetch));

        // What it found is listed, with one button to copy it.
        let offer = SendView {
            bringing: true,
            status: "4 albums to bring to this computer".into(),
            fetch_offer: Some(sloppy_core_api::SendPreview {
                new_albums: 3,
                changed_albums: 1,
                files: 40,
                bytes: 1_200_000_000,
                ..Default::default()
            }),
            albums: vec![SendAlbum {
                folder: "Band/Theirs".into(),
                files: 40,
                bytes: 1_200_000_000,
                ..SendAlbum::default()
            }],
            ..view.clone()
        };
        applier.apply(&ui, Event::Send(Box::new(offer.clone())));
        assert_eq!(
            ui.get_send_albums().row_data(0).unwrap().state,
            "Not on this computer"
        );
        assert!(
            !has_button(&ui, "Copy"),
            "asks only when the copy is wanted"
        );
        // Are you sure?
        click(&ui, "Download 1.2 GB");
        assert!(ui.get_send_fetch_asking());
        assert_eq!(
            ui.get_send_fetch_text(),
            "3 albums and songs from 1 more (1.2 GB) will be copied from the server into your \
             music folder. Nothing on this computer is replaced or removed."
        );
        assert_eq!(
            sent.borrow().last(),
            Some(&Command::PreviewFetch),
            "nothing copied before a yes"
        );
        click(&ui, "Download");
        assert!(!ui.get_send_fetch_asking());
        assert_eq!(sent.borrow().last(), Some(&Command::StartFetch));

        // Cancel on the page goes back to sending.
        applier.apply(&ui, Event::Send(Box::new(offer)));
        click(&ui, "Cancel");
        assert_eq!(sent.borrow().last(), Some(&Command::DismissFetch));

        // Nothing to bring: OK goes back to sending.
        applier.apply(
            &ui,
            Event::Send(Box::new(SendView {
                bringing: true,
                status: "Nothing to bring".into(),
                nothing_to_fetch: true,
                ..view.clone()
            })),
        );
        click(&ui, "OK");
        assert_eq!(sent.borrow().last(), Some(&Command::DismissFetch));
        // After a send, OK compares again.
        applier.apply(
            &ui,
            Event::Send(Box::new(SendView {
                stage: SendStage::Sent,
                ..view.clone()
            })),
        );
        click(&ui, "OK");
        assert_eq!(sent.borrow().last(), Some(&Command::PreviewSend));

        // Not in Settings any more.
        ui.window().set_size(slint::PhysicalSize::new(1100, 1600));
        ui.set_page(Page::Settings);
        click(&ui, "Server");
        tick(25);
        assert!(!has_button(&ui, "Download music from server"));
    }

    /// Closing the window while a CD is ripped or music is sent asks
    /// first; otherwise it just closes.
    #[test]
    fn quitting_during_a_rip_or_a_send_asks_first() {
        use slint::platform::WindowEvent;
        let ui = window();
        ui.show().unwrap();
        let (applier, _sent) = sent_log(&ui);
        ui.window().dispatch_event(WindowEvent::CloseRequested);
        assert!(!ui.get_quit_asking(), "nothing running: no question");

        let mut v = cd_view(CdStage::Ripping);
        v.drives = vec![sloppy_core_api::CdDrive {
            path: "/dev/sr0".into(),
            busy: true,
            ..Default::default()
        }];
        applier.apply(&ui, Event::Cd(Box::new(v)));
        ui.show().unwrap();
        ui.window().dispatch_event(WindowEvent::CloseRequested);
        assert!(ui.get_quit_asking());
        assert!(ui.get_quit_text().contains("CD is being ripped"));
        click(&ui, "Keep working");
        assert!(!ui.get_quit_asking());
        assert!(!applier.quit_requested(&ui));
        assert!(ui.get_quit_asking());
        click(&ui, "Keep working");

        applier.apply(&ui, Event::Cd(Box::new(cd_view(CdStage::Done))));
        applier.apply(
            &ui,
            Event::Send(Box::new(SendView {
                stage: SendStage::Sending,
                ..SendView::default()
            })),
        );
        assert!(!applier.quit_requested(&ui));
        assert!(ui.get_quit_text().contains("being sent to the server"));
        click(&ui, "Keep working");
        applier.apply(
            &ui,
            Event::Send(Box::new(SendView {
                stage: SendStage::Sent,
                ..SendView::default()
            })),
        );
        assert!(applier.quit_requested(&ui), "done: quits at once");
    }

    #[test]
    fn last_sent_in_words() {
        let l = LastSent {
            at_unix: 1_000_000,
            files: 120,
            bytes: 3_400_000_000,
            complete: true,
        };
        assert_eq!(
            last_sent_text(&l, 1_000_000 + 3 * 86_400 + 5),
            "Last sent 3 days ago: 3.4 GB (120 files)."
        );
        let l = LastSent {
            complete: false,
            files: 1,
            ..l
        };
        assert_eq!(
            last_sent_text(&l, 1_000_030),
            "Last sent just now: 3.4 GB (1 file), not finished."
        );
    }

    /// The sidebar folds to its icons and back; "Send to server" opens its
    /// page.
    #[test]
    fn sidebar_folds_and_send_is_a_page() {
        let ui = window();
        let (applier, sent) = sent_log(&ui);
        click(&ui, "Hide names");
        assert!(ui.get_sidebar_collapsed());
        assert!(
            sent.borrow()
                .contains(&Command::SetSetting(Setting::SidebarFolded(true))),
            "folding is remembered"
        );
        click(&ui, "Show names");
        assert!(!ui.get_sidebar_collapsed());
        // The saved choice comes back with the settings at start-up.
        applier.apply(
            &ui,
            Event::Settings(Box::new(SettingsView {
                sidebar_folded: true,
                ..SettingsView::default()
            })),
        );
        assert!(ui.get_sidebar_collapsed());
        click(&ui, "Show names");
        click(&ui, "Send to server");
        assert_eq!(ui.get_page(), Page::Send);
        assert!(sent.borrow().contains(&Command::RefreshSend));
    }

    #[test]
    fn one_click_is_enough() {
        let ui = window();
        ui.window().set_size(slint::PhysicalSize::new(1100, 720));
        ui.show().unwrap();
        let (applier, sent) = sent_log(&ui);

        // Sidebar item.
        click(&ui, "Settings");
        assert_eq!(ui.get_page(), Page::Settings);
        // A text button.
        // Each part of the settings opens with one click on its title.
        click(&ui, "Appearance");
        tick(25);
        click(&ui, "Dark");
        assert_eq!(
            sent.borrow().last(),
            Some(&Command::SetTheme(ApiThemeMode::Dark))
        );
        // Icon buttons in the playback bar.
        applier.apply(
            &ui,
            Event::NowPlaying(sloppy_core_api::NowPlaying {
                state: PlaybackState::Playing,
                song: Some(song(5, 1, 2)),
                ..Default::default()
            }),
        );
        click(&ui, "Next");
        assert_eq!(sent.borrow().last(), Some(&Command::Next));
        click(&ui, "Pause");
        assert_eq!(sent.borrow().last(), Some(&Command::TogglePause));
        // A second sidebar item right after a button: still one click.
        click(&ui, "Music");
        assert_eq!(ui.get_page(), Page::Library);
    }

    fn cd_view(stage: CdStage) -> CdView {
        use sloppy_core_api::{CdDrive, CdTrack};
        CdView {
            drives: vec![CdDrive {
                path: "/dev/sr0".into(),
                name: "HL-DT-ST BD-RE BP60NB10".into(),
                ..CdDrive::default()
            }],
            drive: Some("/dev/sr0".into()),
            stage,
            tracks: (1..=3)
                .map(|n| CdTrack {
                    number: n,
                    title: format!("Track {n:02}"),
                    artist: "Band".into(),
                    duration_ms: 180_000,
                    selected: true,
                    state: TrackState::Idle,
                })
                .collect(),
            ..CdView::default()
        }
    }

    fn click_role(ui: &AppWindow, label: &str, role: i_slint_backend_testing::AccessibleRole) {
        use i_slint_backend_testing::ElementHandle;
        let el = ElementHandle::find_by_accessible_label(ui, label)
            .find(|e| e.accessible_role() == Some(role))
            .unwrap_or_else(|| panic!("no {role:?} labelled {label}"));
        el.mock_single_click(slint::platform::PointerEventButton::Left);
    }

    #[test]
    fn drive_tabs_settings_and_lyrics_by_clicks() {
        use i_slint_backend_testing::AccessibleRole;
        use sloppy_core_api::{CdDrive, LyricsChoice};
        let ui = window();
        ui.window().set_size(slint::PhysicalSize::new(1100, 720));
        ui.show().unwrap();
        let (applier, sent) = sent_log(&ui);
        let last = || sent.borrow().last().cloned();

        // Every drive is listed; clicking one shows it.
        let mut v = cd_view(CdStage::Ready);
        v.drives.push(CdDrive {
            path: "/dev/sr1".into(),
            name: "LG GP65NB60".into(),
            album: "Out of Time".into(),
            state: "Ripping 40%".into(),
            progress: Some(40),
            ..CdDrive::default()
        });
        applier.apply(&ui, Event::Cd(Box::new(v)));
        ui.set_page(Page::Cd);
        click_role(
            &ui,
            "LG GP65NB60: Out of Time, Ripping 40%",
            AccessibleRole::Tab,
        );
        assert_eq!(
            last(),
            Some(Command::ReadCd {
                drive: Some("/dev/sr1".into())
            })
        );

        // Settings: a check box sends its change.
        applier.apply(
            &ui,
            Event::Settings(Box::new(SettingsView {
                eject_when_done: true,
                ..SettingsView::default()
            })),
        );
        ui.set_page(Page::Settings);
        click(&ui, "Ripping");
        tick(25);
        click_role(
            &ui,
            "Eject the CD when the rip is done",
            AccessibleRole::Checkbox,
        );
        assert_eq!(
            last(),
            Some(Command::SetSetting(Setting::EjectWhenDone(false)))
        );

        // Lyrics: LRCLIB's records in a picker; a click saves one.
        ui.set_page(Page::Library);
        applier.apply(
            &ui,
            Event::LyricsChoices {
                song_id: 7,
                title: "Helena".into(),
                choices: vec![LyricsChoice {
                    id: 42,
                    title: "Helena".into(),
                    artist: "MCR".into(),
                    album: String::new(),
                    duration_ms: Some(203_000),
                    synced: true,
                    instrumental: false,
                    fits: true,
                    preview: "First test line".into(),
                    words: "First test line\nSecond test line".into(),
                    in_use: false,
                }],
            },
        );
        assert!(ui.get_lyrics_open());
        // Clicking a record shows its words; only "Use these lyrics" saves.
        let before = last();
        click_role(&ui, "Helena – MCR, 3:23 · Synced", AccessibleRole::Button);
        assert_eq!(last(), before);
        assert!(ui.get_lyrics_open());
        assert!(
            i_slint_backend_testing::ElementHandle::find_by_accessible_label(
                &ui,
                "Lyrics: First test line\nSecond test line"
            )
            .next()
            .is_some()
        );
        click(&ui, "Use these lyrics");
        assert_eq!(
            last(),
            Some(Command::UseLyrics {
                song_id: 7,
                lyrics_id: 42
            })
        );
        assert!(!ui.get_lyrics_open());
    }

    #[test]
    fn new_music_folder_clears_the_music_screen() {
        let ui = window();
        let (applier, _sent) = sent_log(&ui);
        applier.apply(&ui, Event::Albums(vec![album(1, None)]));
        applier.apply(
            &ui,
            Event::ArtistAlbums {
                artist: "R.E.M.".into(),
                albums: vec![album(1, None)],
            },
        );
        ui.set_music_view(MusicView::Album);
        applier.apply(&ui, Event::LibraryCleared);
        assert_eq!(ui.get_albums().row_count(), 0);
        assert_eq!(ui.get_artist_albums().row_count(), 0);
        assert_eq!(ui.get_artist(), "");
        assert_eq!(ui.get_music_view(), MusicView::Albums);
        // An artist that is not in the new folder: none chosen.
        applier.apply(
            &ui,
            Event::ArtistAlbums {
                artist: "R.E.M.".into(),
                albums: Vec::new(),
            },
        );
        assert_eq!(ui.get_artist(), "");
    }

    #[test]
    fn covers_and_busy_text_by_clicks() {
        use i_slint_backend_testing::AccessibleRole;
        use sloppy_core_api::CoverChoice;
        let ui = window();
        ui.window().set_size(slint::PhysicalSize::new(1100, 720));
        ui.show().unwrap();
        let (applier, sent) = sent_log(&ui);
        let last = || sent.borrow().last().cloned();
        applier.apply(
            &ui,
            Event::AlbumOpened {
                album: album(3, None),
                songs: vec![song(5, 3, 1)],
            },
        );
        click_role(
            &ui,
            "Change the cover of Out of Time",
            AccessibleRole::Button,
        );
        assert_eq!(last(), Some(Command::FindCovers(3)));

        applier.apply(&ui, Event::Working(Some("Looking for covers...".into())));
        assert_eq!(ui.get_working_text(), "Looking for covers...");
        applier.apply(&ui, Event::Working(None));
        assert_eq!(ui.get_working_text(), "");

        applier.apply(
            &ui,
            Event::CoverChoices {
                album_id: 3,
                title: "Out of Time".into(),
                choices: vec![CoverChoice {
                    id: 4,
                    source: "Cover Art Archive".into(),
                    label: "Front".into(),
                    thumb: PathBuf::from("/nonexistent.jpg"),
                    best: false,
                }],
            },
        );
        assert!(ui.get_covers_open());
        click_role(&ui, "Cover Art Archive: Front", AccessibleRole::Button);
        assert_eq!(
            last(),
            Some(Command::UseCover {
                album_id: 3,
                cover: CoverPick::Listed(4)
            })
        );
        assert!(!ui.get_covers_open());
    }

    /// Songs without lyrics get a download button (and the album one to
    /// download them all); songs with lyrics keep "Change lyrics".
    #[test]
    fn lyrics_buttons_in_the_album_view() {
        use i_slint_backend_testing::{AccessibleRole, ElementHandle};
        let ui = window();
        ui.window().set_size(slint::PhysicalSize::new(1100, 720));
        ui.show().unwrap();
        let (applier, sent) = sent_log(&ui);
        let last = || sent.borrow().last().cloned();
        let mut without = song(6, 1, 2);
        without.has_lyrics = false;
        let mut also_without = song(7, 1, 3);
        also_without.has_lyrics = false;
        applier.apply(
            &ui,
            Event::AlbumOpened {
                album: album(3, None),
                songs: vec![song(5, 1, 1), without, also_without],
            },
        );
        assert_eq!(ui.get_album_missing_lyrics(), 2);
        click_role(&ui, "Change lyrics for Song 5", AccessibleRole::Button);
        assert_eq!(last(), Some(Command::FindLyrics(5)));
        // A tester clicked again while it loaded: one lookup, one window. The
        // button turns into a spinner meanwhile.
        assert!(!has_button(&ui, "Change lyrics for Song 5"));
        assert_eq!(
            ElementHandle::find_by_accessible_label(&ui, "Getting lyrics for Song 5").count(),
            1
        );
        click_role(&ui, "Download lyrics for Song 6", AccessibleRole::Button);
        assert_eq!(sent.borrow().len(), 1, "ignored while loading");
        applier.apply(&ui, Event::Working(None));
        assert!(has_button(&ui, "Change lyrics for Song 5"));

        click_role(&ui, "Download lyrics for Song 6", AccessibleRole::Button);
        assert_eq!(last(), Some(Command::DownloadLyrics(vec![6])));
        applier.apply(&ui, Event::Notice("Lyrics added.".into()));
        click(&ui, "Download lyrics for the 2 songs without them");
        assert_eq!(last(), Some(Command::DownloadLyrics(vec![6, 7])));
        assert!(!has_button(&ui, "Download lyrics for Song 7"), "spinner");
        applier.apply(&ui, Event::Working(None));

        // The lyrics window's own search: "Search by name" opens a box at
        // the top.
        applier.apply(
            &ui,
            Event::LyricsChoices {
                song_id: 5,
                title: "Song 5".into(),
                choices: Vec::new(),
            },
        );
        assert!(!has_button(&ui, "Search"));
        click(&ui, "Search by name");
        assert!(!has_button(&ui, "Search by name"));
        type_into(&ui, "Song and artist", "losing my religion");
        click(&ui, "Search");
        assert_eq!(
            last(),
            Some(Command::SearchLyrics {
                song_id: 5,
                query: "losing my religion".into()
            })
        );
        assert_eq!(ui.get_loading(), "search");
        applier.apply(
            &ui,
            Event::LyricsChoices {
                song_id: 5,
                title: "Song 5".into(),
                choices: Vec::new(),
            },
        );
        assert_eq!(ui.get_loading(), "");
        assert!(ui.get_lyrics_open());
        assert_eq!(ui.get_searched(), "losing my religion");
        // All there: no album button.
        applier.apply(
            &ui,
            Event::AlbumOpened {
                album: album(3, None),
                songs: vec![song(5, 1, 1)],
            },
        );
        assert_eq!(ui.get_album_missing_lyrics(), 0);
        assert!(!has_button(
            &ui,
            "Download lyrics for the 1 song without them"
        ));
    }

    #[test]
    fn cd_screen_by_clicks() {
        use sloppy_core_api::ReleaseChoice;
        let ui = window();
        ui.window().set_size(slint::PhysicalSize::new(1100, 720));
        ui.show().unwrap();
        let (applier, sent) = sent_log(&ui);
        let last = || sent.borrow().last().cloned();

        // A disc going in opens the CD screen.
        applier.apply(&ui, Event::Cd(Box::new(cd_view(CdStage::NoDisc))));
        assert_eq!(ui.get_page(), Page::Library);
        applier.apply(&ui, Event::Cd(Box::new(cd_view(CdStage::Reading))));
        assert_eq!(ui.get_page(), Page::Cd);

        // Several releases: the picker; choosing sends the release.
        let mut v = cd_view(CdStage::Ready);
        v.choices = vec![ReleaseChoice {
            release_id: "r1".into(),
            title: "Album".into(),
            artist: "Band".into(),
            year: Some(2004),
            country: Some("US".into()),
            label: Some("Reprise".into()),
            formats: "CD".into(),
            track_count: 3,
        }];
        v.album = Some(sloppy_core_api::CdAlbum {
            title: "Album".into(),
            ..Default::default()
        });
        applier.apply(&ui, Event::Cd(Box::new(v.clone())));
        click(&ui, "Change release");
        click(&ui, "Album by Band, 2004 · US · Reprise · CD · 3 tracks");
        assert_eq!(last(), Some(Command::ChooseRelease("r1".into())));
        click(&ui, "Eject");
        assert_eq!(last(), Some(Command::EjectCd));
        // "None of these" swaps the picker for the names form.
        click(&ui, "Change release");
        click(&ui, "None of these");
        assert!(ElementHandleExt::has_button(&ui, "Use these names"));

        // Already in the music folder: Rip asks first.
        let mut v = cd_view(CdStage::Ready);
        v.already = Some(sloppy_core_api::AlreadyInMusic {
            text: "This album is already in your music (Band/Album).".into(),
            album_id: Some(9),
        });
        applier.apply(&ui, Event::Cd(Box::new(v)));
        sent.borrow_mut().clear();
        click(&ui, "Rip all 3 tracks");
        assert!(ui.get_cd_rip_warning(), "the warning pops up");
        assert_eq!(last(), None, "nothing ripped yet");
        click(&ui, "Don't rip");
        assert!(!ui.get_cd_rip_warning());
        assert_eq!(last(), None);
        click(&ui, "Rip all 3 tracks");
        click(&ui, "Rip anyway");
        assert!(!ui.get_cd_rip_warning());
        assert_eq!(last(), Some(Command::RipCd));
        click(&ui, "Rip all 3 tracks");
        click(&ui, "Open it");
        assert_eq!(last(), Some(Command::OpenAlbum(9)));
        assert_eq!(ui.get_page(), Page::Library);
        ui.set_page(Page::Cd);

        // An empty drive with its tray open: one click closes it.
        let mut v = cd_view(CdStage::NoDisc);
        v.drives[0].tray_open = true;
        v.drives[0].state = "Tray open".into();
        applier.apply(&ui, Event::Cd(Box::new(v)));
        assert!(ui.get_cd_tray_open());
        click(&ui, "Close the tray");
        assert_eq!(last(), Some(Command::CloseTray));
        // Then the drive looks for a CD: no button meanwhile.
        let mut v = cd_view(CdStage::NoDisc);
        v.drives[0].checking = true;
        v.drives[0].state = "Checking".into();
        applier.apply(&ui, Event::Cd(Box::new(v)));
        assert!(ui.get_cd_checking());
        assert!(!ElementHandleExt::has_button(&ui, "Open the tray"));

        // Ready: one click rips.
        applier.apply(&ui, Event::Cd(Box::new(cd_view(CdStage::Ready))));
        click(&ui, "Rip all 3 tracks");
        assert_eq!(last(), Some(Command::RipCd));

        // Ripping shows progress and Stop.
        let mut v = cd_view(CdStage::Ripping);
        v.tracks[0].state = TrackState::Ripping(40.0);
        applier.apply(&ui, Event::Cd(Box::new(v)));
        assert_eq!(ui.get_cd_tracks().row_data(0).unwrap().state, "Ripping 40%");
        click(&ui, "Stop");
        assert_eq!(last(), Some(Command::StopRip));
        // Stuck: the warning shows, Stop still works.
        let mut v = cd_view(CdStage::Ripping);
        v.tracks[0].state = TrackState::Ripping(40.0);
        v.warning = Some("Track 1 has not moved for a few minutes.".into());
        applier.apply(&ui, Event::Cd(Box::new(v)));
        assert_eq!(
            ui.get_cd_warning_text(),
            "Track 1 has not moved for a few minutes."
        );
        sent.borrow_mut().clear();
        click(&ui, "Stop");
        assert_eq!(last(), Some(Command::StopRip));

        // Possible errors: one question, two answers.
        let mut v = cd_view(CdStage::Asking);
        v.question = Some(CdQuestion::PossibleErrors {
            tracks: vec![2],
            same_twice: Vec::new(),
        });
        applier.apply(&ui, Event::Cd(Box::new(v)));
        assert!(ui.get_cd_question_text().contains("don't match track 2."));
        assert!(
            ui.get_cd_question_text()
                .contains("a pressing nobody has added yet"),
            "{}",
            ui.get_cd_question_text()
        );
        // Read the same twice while other tracks matched: said so.
        let mut v = cd_view(CdStage::Asking);
        v.question = Some(CdQuestion::PossibleErrors {
            tracks: vec![2],
            same_twice: vec![2],
        });
        applier.apply(&ui, Event::Cd(Box::new(v)));
        assert!(
            ui.get_cd_question_text()
                .starts_with("Track 2 read exactly the same on both reads"),
            "{}",
            ui.get_cd_question_text()
        );
        click(&ui, "Read again carefully");
        assert_eq!(last(), Some(Command::Answer(CdAnswer::RipAgain)));
        click(&ui, "Keep as ripped");
        assert_eq!(last(), Some(Command::Answer(CdAnswer::KeepAnyway)));

        // A waiting rip is removed only after the user says yes.
        let mut v = cd_view(CdStage::Ready);
        v.waiting = vec![sloppy_core_api::WaitingAlbum {
            id: "rip-1".into(),
            tracks: 16,
            ripped: "yesterday".into(),
            status: "Track 1 of this rip is damaged.".into(),
            needs_you: false,
        }];
        applier.apply(&ui, Event::Cd(Box::new(v)));
        // Tall enough for the waiting list to be on screen.
        ui.window().set_size(slint::PhysicalSize::new(1100, 1400));
        click(&ui, "Remove this rip");
        assert_eq!(ui.get_cd_remove_asking(), "rip-1");
        click(&ui, "Keep it");
        assert_eq!(ui.get_cd_remove_asking(), "");
        assert_ne!(last(), Some(Command::RemoveWaiting("rip-1".into())));
        click(&ui, "Remove this rip");
        click(&ui, "Remove rip");
        assert_eq!(last(), Some(Command::RemoveWaiting("rip-1".into())));

        // Summary card.
        let mut v = cd_view(CdStage::Done);
        v.summary = Some("3 tracks ripped, 3 verified, lyrics for 2.".into());
        applier.apply(&ui, Event::Cd(Box::new(v)));
        click(&ui, "OK");
        assert_eq!(last(), Some(Command::DismissCdResult));
    }

    /// Lookups on the window for tests.
    struct ElementHandleExt;
    impl ElementHandleExt {
        fn has_button(ui: &AppWindow, label: &str) -> bool {
            use i_slint_backend_testing::{AccessibleRole, ElementHandle};
            ElementHandle::find_by_accessible_label(ui, label)
                .any(|e| e.accessible_role() == Some(AccessibleRole::Button))
        }
    }

    /// Let `n` event-loop turns of 20 ms pass (timers started by a change
    /// need one turn to start and another to fire).
    fn tick(n: usize) {
        for _ in 0..n {
            i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(20));
        }
    }

    /// Number of the lyric line ("Line N") marked as being sung, if any.
    fn shown_lyric(ui: &AppWindow) -> Option<usize> {
        use i_slint_backend_testing::{AccessibleRole, ElementRoot};
        ui.root_element()
            .query_descendants()
            .find_all()
            .into_iter()
            .filter(|e| e.accessible_role() == Some(AccessibleRole::ListItem))
            .find(|e| e.accessible_item_selected() == Some(true))
            .and_then(|e| e.accessible_label()?.strip_prefix("Line ")?.parse().ok())
    }

    #[test]
    fn lyrics_follow_the_song_even_when_opened_mid_song() {
        let ui = window();
        ui.window().set_size(slint::PhysicalSize::new(1100, 720));
        ui.show().unwrap();
        let (applier, _) = sent_log(&ui);
        let lines: Vec<String> = (0..40).map(|i| format!("Line {i}")).collect();
        applier.apply(
            &ui,
            Event::Lyrics {
                lines,
                synced: true,
            },
        );
        applier.apply(&ui, Event::LyricLine(Some(10)));
        // Open the page while line 10 is being sung. (Only lines on screen
        // are in the accessibility tree, so the line is one already in view.)
        ui.set_page(Page::NowPlaying);
        tick(5);
        assert_eq!(shown_lyric(&ui), Some(10));
        // And it follows the next line.
        applier.apply(&ui, Event::LyricLine(Some(11)));
        tick(5);
        assert_eq!(shown_lyric(&ui), Some(11));
        // Leaving and coming back mid-song still shows the line.
        ui.set_page(Page::Library);
        tick(5);
        applier.apply(&ui, Event::LyricLine(Some(12)));
        ui.set_page(Page::NowPlaying);
        tick(5);
        assert_eq!(shown_lyric(&ui), Some(12));
        // A line far below the fold: only in the tree if the view scrolled.
        applier.apply(&ui, Event::LyricLine(Some(35)));
        tick(20);
        assert_eq!(shown_lyric(&ui), Some(35));
        // Opening the page while it is down there scrolls there too.
        ui.set_page(Page::Library);
        tick(5);
        ui.set_page(Page::NowPlaying);
        tick(20);
        assert_eq!(shown_lyric(&ui), Some(35));
    }

    #[test]
    fn file_sizes_round_to_the_unit_shown() {
        assert_eq!(file_size(312_400_000), "312 MB");
        assert_eq!(file_size(999_400_000), "999 MB");
        assert_eq!(file_size(999_800_000), "1.0 GB");
        assert_eq!(file_size(1_290_000_000), "1.3 GB");
        assert_eq!(file_size(1_240_000_000), "1.2 GB");
    }

    /// Drives with a tab role in the window (the list or the menu's rows).
    fn drive_rows(ui: &AppWindow) -> usize {
        use i_slint_backend_testing::{AccessibleRole, ElementQuery};
        ElementQuery::from_root(ui)
            .match_accessible_role(AccessibleRole::Tab)
            .find_all()
            .len()
    }

    /// One drive (or none): no choice of drives. Two or more: a list, or
    /// in a small window a menu; drives coming and going update it.
    #[test]
    fn drives_are_chosen_from_a_list_only_when_there_is_a_choice() {
        use i_slint_backend_testing::AccessibleRole;
        use sloppy_core_api::CdDrive;
        let ui = window();
        ui.window().set_size(slint::PhysicalSize::new(1100, 720));
        ui.show().unwrap();
        ui.set_page(Page::Cd);
        let (applier, sent) = sent_log(&ui);

        let none = CdView {
            stage: CdStage::NoDrive,
            ..CdView::default()
        };
        applier.apply(&ui, Event::Cd(Box::new(none)));
        assert_eq!(drive_rows(&ui), 0);
        assert_eq!(ui.get_cd_drive_index(), -1);

        applier.apply(&ui, Event::Cd(Box::new(cd_view(CdStage::Ready))));
        assert_eq!(drive_rows(&ui), 0, "one drive: nothing to choose");
        assert_eq!(ui.get_cd_rip_label(), "Rip all 3 tracks");

        // A second drive plugged in: the list appears.
        let mut two = cd_view(CdStage::Ready);
        two.drives.push(CdDrive {
            path: "/dev/sr1".into(),
            name: "LG GP65NB60".into(),
            album: "Out of Time".into(),
            state: "Ripping 40%".into(),
            progress: Some(40),
            ..CdDrive::default()
        });
        applier.apply(&ui, Event::Cd(Box::new(two.clone())));
        assert_eq!(drive_rows(&ui), 2);

        // Unplugged mid-finish: still listed, and it says so.
        let mut gone = two.clone();
        gone.drives[1].unplugged = true;
        gone.drives[1].state = "Finishing".into();
        gone.drive = Some("/dev/sr1".into());
        applier.apply(&ui, Event::Cd(Box::new(gone)));
        assert_eq!(ui.get_cd_drive_index(), 1);
        assert!(!ui.get_cd_can_eject(), "no tray to open");
        click_role(
            &ui,
            "LG GP65NB60: Out of Time, Unplugged · Finishing",
            AccessibleRole::Tab,
        );

        // Small window: one menu, which lists every drive when opened.
        ui.window().set_size(slint::PhysicalSize::new(960, 600));
        applier.apply(&ui, Event::Cd(Box::new(two)));
        tick(5);
        click_role(
            &ui,
            "Drive: HL-DT-ST BD-RE BP60NB10",
            AccessibleRole::Combobox,
        );
        tick(5);
        click_role(
            &ui,
            "LG GP65NB60: Out of Time, Ripping 40%",
            AccessibleRole::Tab,
        );
        assert_eq!(
            sent.borrow().last(),
            Some(&Command::ReadCd {
                drive: Some("/dev/sr1".into())
            })
        );

        // Back to one drive: the menu goes.
        applier.apply(&ui, Event::Cd(Box::new(cd_view(CdStage::Ready))));
        assert_eq!(drive_rows(&ui), 0);
    }
}
