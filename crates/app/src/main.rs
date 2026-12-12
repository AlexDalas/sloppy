//! Starts logging, loads settings, starts the core runtime and runs the window.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod diagnostics;
mod media_keys;
#[cfg(windows)]
mod window_size;

use anyhow::Context;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use sloppy_core_api::{APP_NAME, APP_VERSION, Action, Command, DOWNLOAD_URL, Event};
use sloppy_settings::{AppDirs, Settings};
use sloppy_ui::{AppWindow, ComponentHandle, Page};
use tracing_subscriber::{EnvFilter, fmt, prelude::*};

fn main() -> anyhow::Result<()> {
    let dirs = AppDirs::from_os().context("could not find your home folder")?;
    // Before logging starts: the old log folder is among what moves.
    let not_moved = dirs.move_old_data();
    let (_log_guard, log_filter) = init_logging(&dirs);
    tracing::info!("{APP_NAME} {APP_VERSION} starting");
    for p in not_moved {
        tracing::warn!("old data left in the settings folder: {p}");
    }

    let settings_path = dirs.settings_file();
    let settings = Settings::load_or_default(&settings_path);
    // Settings → Advanced → Detailed log; RUST_LOG still wins.
    if settings.advanced.detailed_log && std::env::var_os("RUST_LOG").is_none() {
        if let Err(e) = log_filter.modify(|f| *f = EnvFilter::new(DETAILED_LOG)) {
            tracing::warn!(error = %e, "could not switch to the detailed log");
        }
        tracing::info!("detailed log is on");
    }
    let initial_theme = settings.appearance.theme;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("core")
        .build()
        .context("could not start background workers")?;

    let ui = sloppy_ui::create_window(initial_theme).context("could not open the window")?;
    sloppy_ui::set_text_size(&ui, settings.appearance.text_size);
    #[cfg(windows)]
    window_size::manage(&ui);

    // Events from the core hop onto the UI thread and go to the applier there.
    let weak = ui.as_weak();
    let sink = move |event| {
        let weak = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            MEDIA_KEYS.with(|m| {
                if let Some(keys) = m.borrow_mut().as_mut() {
                    keys.on_event(&event);
                }
            });
            if let Some(ui) = weak.upgrade() {
                APPLIER.with(|a| {
                    if let Some(applier) = a.borrow().as_ref() {
                        applier.apply(&ui, event);
                    }
                });
            }
        });
    };
    let log_dir = dirs.log_dir();
    let settings_file = settings_path.clone();
    let paths = sloppy_core::CorePaths {
        settings_file: settings_path,
        library_db: dirs.library_db(),
        thumbs: dirs.thumbs_dir(),
    };
    // A missing cyanrip is not fatal: the CD screen says so when used.
    let (cyanrip, cyanrip_found) =
        match sloppy_rip::cyanrip::Cyanrip::locate(settings.advanced.cyanrip_path.as_deref()) {
            Ok((c, found)) => {
                tracing::info!(path = %found.path.display(), source = ?found.source, "cyanrip");
                (c, Ok(found))
            }
            Err(e) => {
                tracing::warn!(error = %e, "cyanrip not found");
                (
                    sloppy_rip::cyanrip::Cyanrip::new("cyanrip"),
                    Err(e.to_string()),
                )
            }
        };
    let http = sloppy_net::ReqwestTransport::new().context("could not set up internet access")?;
    let client = sloppy_net::Client::new(http);
    let cd = sloppy_core::CdDeps {
        // The app checks AccurateRip itself when cyanrip could not (decision 0006).
        ripper: sloppy_core::accuraterip::ArChecked::new(cyanrip, client.clone()),
        client,
        sensor: sloppy_rip::SystemDrives,
        stuck_after: sloppy_core::STUCK_AFTER,
    };
    // A missing rclone is not fatal either: the send screen says so.
    let rclone_found = sloppy_tools::locate("rclone", settings.advanced.rclone_path.as_deref());
    let rclone = match &rclone_found {
        Ok(found) => {
            tracing::info!(path = %found.path.display(), source = ?found.source, "rclone");
            sloppy_sync::Rclone::new(found.path.clone())
        }
        Err(e) => {
            tracing::warn!(error = %e, "rclone not found");
            sloppy_sync::Rclone::new("rclone")
        }
    };
    let diag = Arc::new(diagnostics::Context {
        cyanrip: cyanrip_found,
        rclone: rclone_found.map_err(|e| e.to_string()),
        log_dir,
        settings_file,
    });
    let send = sloppy_core::SendDeps {
        uploader: rclone,
        secrets: sloppy_sync::OrForNow::new(sloppy_sync::Keychain),
    };
    let (core, core_join) = sloppy_core::spawn(
        runtime.handle(),
        settings,
        paths,
        sloppy_core::DeviceOutput::default(),
        cd,
        send,
        sink,
    );

    let weak = ui.as_weak();
    let core_for_ui = core.clone();
    let applier = sloppy_ui::wire(
        &ui,
        move |command| {
            if !core_for_ui.send(command) {
                tracing::error!("core is not running");
            }
        },
        {
            let runtime = runtime.handle().clone();
            move |action| run_action(&weak, &runtime, &diag, action)
        },
    );
    APPLIER.with(|a| *a.borrow_mut() = Some(applier));

    // Media keys need the native window on Windows, which is made once the
    // event loop runs.
    let weak = ui.as_weak();
    let core_for_keys = core.clone();
    let start_keys = move || {
        let Some(ui) = weak.upgrade() else { return };
        let raise = ui.as_weak();
        let on_request = move |r| match r {
            media_keys::Request::Core(c) => {
                core_for_keys.send(c);
            }
            media_keys::Request::Raise => {
                let raise = raise.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = raise.upgrade() {
                        let _ = ui.show();
                    }
                });
            }
            media_keys::Request::Quit => {
                // Asks first while a CD is ripped or music is sent.
                let weak = raise.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    let may_quit = match weak.upgrade() {
                        Some(ui) => {
                            let may = APPLIER.with(|a| {
                                a.borrow().as_ref().is_none_or(|a| a.quit_requested(&ui))
                            });
                            if !may {
                                let _ = ui.show();
                            }
                            may
                        }
                        None => true,
                    };
                    if may_quit {
                        let _ = slint::quit_event_loop();
                    }
                });
            }
        };
        let keys = media_keys::start(ui.window(), on_request, Default::default());
        MEDIA_KEYS.with(|m| *m.borrow_mut() = keys);
    };
    // Windows: once the window exists (a fixed delay could come too early
    // on a slow start, and the keys would stay off).
    #[cfg(windows)]
    {
        use slint::winit_030::WinitWindowAccessor;
        let weak = ui.as_weak();
        let started = slint::spawn_local(async move {
            let Some(ui) = weak.upgrade() else { return };
            if let Err(e) = ui.window().winit_window().await {
                tracing::warn!(error = %e, "no window for the media keys");
                return;
            }
            start_keys();
        });
        if let Err(e) = started {
            tracing::warn!(error = %e, "media keys not started");
        }
    }
    #[cfg(not(windows))]
    slint::Timer::single_shot(std::time::Duration::from_millis(100), start_keys);

    let result = ui.run();
    // Leave the desktop's media controls before the core stops.
    MEDIA_KEYS.with(|m| m.borrow_mut().take());

    core.send(Command::Shutdown);
    let _ = runtime.block_on(core_join);
    runtime.shutdown_timeout(std::time::Duration::from_secs(2));
    tracing::info!("{APP_NAME} stopped");
    result.context("the window stopped unexpectedly")
}

thread_local! {
    // Live on the UI thread only.
    static APPLIER: std::cell::RefCell<Option<sloppy_ui::EventApplier>> =
        const { std::cell::RefCell::new(None) };
    static MEDIA_KEYS: std::cell::RefCell<Option<media_keys::MediaKeys<media_keys::Souvlaki>>> =
        const { std::cell::RefCell::new(None) };
}

fn run_action(
    weak: &slint::Weak<AppWindow>,
    runtime: &tokio::runtime::Handle,
    diag: &Arc<diagnostics::Context>,
    action: Action,
) {
    match action {
        Action::OpenSettings => {
            if let Some(ui) = weak.upgrade() {
                ui.set_page(Page::Settings);
            }
        }
        Action::CopyDiagnostics => copy_diagnostics(weak, runtime, diag),
        Action::OpenDownloadPage => {
            if let Err(e) = webbrowser::open(DOWNLOAD_URL) {
                tracing::warn!(error = %e, "could not open the browser");
                notice(
                    weak,
                    format!(
                        "The browser could not be opened. The new version is at {DOWNLOAD_URL}"
                    ),
                );
            }
        }
        Action::OpenLogFolder => open_folder(weak, &diag.log_dir),
        // No problem offers it today; kept for the banner's one action.
        Action::TryAgain => tracing::info!(?action, "nothing to try again"),
    }
}

/// Gather the report off the window's thread, then put it on the
/// clipboard (from the window: the clipboard belongs to it) and say so.
/// Clicks while one is gathered are ignored.
fn copy_diagnostics(
    weak: &slint::Weak<AppWindow>,
    runtime: &tokio::runtime::Handle,
    diag: &Arc<diagnostics::Context>,
) {
    static GATHERING: AtomicBool = AtomicBool::new(false);
    if GATHERING.swap(true, Ordering::SeqCst) {
        return;
    }
    notice(weak, "Gathering the diagnostics...".into());
    let weak = weak.clone();
    let diag = Arc::clone(diag);
    runtime.spawn(async move {
        let report = diagnostics::report(&diag).await;
        let _ = slint::invoke_from_event_loop(move || {
            GATHERING.store(false, Ordering::SeqCst);
            let Some(ui) = weak.upgrade() else { return };
            ui.invoke_copy_text(report.into());
            notice(
                &ui.as_weak(),
                format!(
                    "Diagnostics copied. Paste them into your report at {}.",
                    sloppy_core_api::ISSUES_URL
                ),
            );
        });
    });
}

/// Show a folder in the system's file manager. The app hands it over at
/// once; a file manager that is not running yet can take a few seconds to
/// appear (Nautilus asks every drive first, and a drive that is reading a
/// CD answers slowly). Only a failure is shown.
fn open_folder(weak: &slint::Weak<AppWindow>, dir: &std::path::Path) {
    let opener = if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    };
    match std::process::Command::new(opener).arg(dir).spawn() {
        // Waited for on its own thread so it does not linger as a zombie.
        Ok(mut child) => {
            tracing::info!(folder = %dir.display(), "asked the file manager to open a folder");
            std::thread::spawn(move || child.wait());
        }
        Err(e) => {
            tracing::warn!(error = %e, "could not open {}", dir.display());
            notice(
                weak,
                format!("The folder could not be opened. It is {}", dir.display()),
            );
        }
    }
}

/// A notice in the window, as the core's are shown.
fn notice(weak: &slint::Weak<AppWindow>, text: String) {
    let Some(ui) = weak.upgrade() else { return };
    APPLIER.with(|a| {
        if let Some(applier) = a.borrow().as_ref() {
            applier.apply(&ui, Event::Notice(text));
        }
    });
}

/// The filter for Settings → Advanced → Detailed log: the app's own
/// crates (all named `sloppy_*`) at debug, everything else at info.
const DETAILED_LOG: &str = "info,sloppy=debug";

type LogFilter = tracing_subscriber::reload::Handle<EnvFilter, tracing_subscriber::Registry>;

/// Log to a daily rolling file in the data folder and to stderr. `RUST_LOG`
/// overrides the default `info` level. The filter can be changed once the
/// settings are read.
fn init_logging(
    dirs: &AppDirs,
) -> (
    Option<tracing_appender::non_blocking::WorkerGuard>,
    LogFilter,
) {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let (filter, handle) = tracing_subscriber::reload::Layer::new(filter);
    let stderr = fmt::layer().with_writer(std::io::stderr);
    let log_dir = dirs.log_dir();
    let _ = std::fs::create_dir_all(&log_dir);
    let file = tracing_appender::rolling::Builder::new()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix("sloppy-cd-organiser")
        .filename_suffix("log")
        .max_log_files(14)
        .build(&log_dir);
    match file {
        Ok(appender) => {
            let (writer, guard) = tracing_appender::non_blocking(appender);
            tracing_subscriber::registry()
                .with(filter)
                .with(stderr)
                .with(fmt::layer().with_ansi(false).with_writer(writer))
                .init();
            (Some(guard), handle)
        }
        Err(e) => {
            tracing_subscriber::registry()
                .with(filter)
                .with(stderr)
                .init();
            tracing::warn!("could not open log folder {}: {e}", log_dir.display());
            (None, handle)
        }
    }
}
