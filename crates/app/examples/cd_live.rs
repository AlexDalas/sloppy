//! Developer tool: rip CDs through the real core (cyanrip, MusicBrainz,
//! cover and lyrics) without the window, printing each CD screen change.
//!
//! cargo run --release -p sloppy-app --example cd_live -- <drive> <music> <data>
//!
//! `<drive>`: one drive (nothing is ejected), or `all`: every drive with a
//! disc is ripped at the same time, ejected when done (the app's default),
//! then watched for 15 s more to see each drive stays "Done".

use std::collections::BTreeSet;
use std::path::PathBuf;

use sloppy_core_api::{CdStage, Command, Event};
use sloppy_rip::{DiscSensor, Drive, SystemDrives};

/// The system's drives, limited to one.
struct OneDrive(String);

impl DiscSensor for OneDrive {
    fn drives(&self) -> Vec<Drive> {
        SystemDrives
            .drives()
            .into_iter()
            .filter(|d| d.path == self.0)
            .collect()
    }
    fn media_key(&self, drive: &str) -> Option<u64> {
        (drive == self.0)
            .then(|| SystemDrives.media_key(drive))
            .flatten()
    }
    fn eject(&self, drive: &str) -> Result<(), String> {
        SystemDrives.eject(drive)
    }
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new("warn"))
        .init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [drive, music, data] = args.as_slice() else {
        anyhow::bail!("usage: cd_live <drive> <music folder> <data folder>");
    };
    let (music, data) = (PathBuf::from(music), PathBuf::from(data));
    if drive == "all" {
        return all_drives(music, data);
    }
    let runtime = tokio::runtime::Runtime::new()?;
    let (etx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut settings = sloppy_settings::Settings::default();
    settings.general.music_folder = Some(music.clone());
    settings.ripping.eject_when_done = false;
    let (cyanrip, found) = sloppy_rip::cyanrip::Cyanrip::locate(None)?;
    println!("cyanrip: {}", found.path.display());
    let http = sloppy_net::ReqwestTransport::new()?;
    let drive = drive.clone();
    runtime.block_on(async move {
        let (core, join) = sloppy_core::spawn(
            &tokio::runtime::Handle::current(),
            settings,
            sloppy_core::CorePaths {
                settings_file: data.join("settings.toml"),
                library_db: data.join("library.db"),
                thumbs: data.join("thumbs"),
            },
            sloppy_core::ManualOutput::default(),
            {
                let client = sloppy_net::Client::new(http);
                sloppy_core::CdDeps {
                    ripper: sloppy_core::accuraterip::ArChecked::new(cyanrip, client.clone()),
                    client,
                    sensor: OneDrive(drive),
                    stuck_after: sloppy_core::STUCK_AFTER,
                }
            },
            no_send(),
            move |e| {
                let _ = etx.send(e);
            },
        );
        let mut last = String::new();
        let mut started = false;
        let mut done = None;
        while let Some(e) = rx.recv().await {
            let Event::Cd(v) = e else { continue };
            let line = format!(
                "{:?} | {} | {} | {}",
                v.stage,
                v.album
                    .as_ref()
                    .map(|a| format!("{} – {}", a.artist, a.title))
                    .unwrap_or_default(),
                v.status,
                v.tracks
                    .iter()
                    .map(|t| format!("{}:{:?}", t.number, t.state))
                    .collect::<Vec<_>>()
                    .join(" ")
            );
            if line != last {
                println!("{line}");
                last = line;
            }
            if let Some(p) = &v.problem {
                println!("PROBLEM: {p}");
            }
            // Rip once the album is known (MusicBrainz, or a CD stub/GnuDB).
            let known = v.chosen_release.is_some() || v.status.starts_with("Found in");
            if v.stage == CdStage::Ready && !started && known {
                println!("choices: {}", v.choices.len());
                started = true;
                core.send(Command::RipCd);
            }
            if v.ask_names && !started {
                println!("MusicBrainz and the CD stubs do not know this disc.");
                break;
            }
            if v.stage == CdStage::Done {
                done = v.summary.clone();
                break;
            }
        }
        println!("summary: {done:?}");
        core.send(Command::Shutdown);
        let _ = join.await;
    });
    for e in walk(&music) {
        println!("  {}", e.strip_prefix(&music).unwrap_or(&e).display());
    }
    Ok(())
}

/// Every drive at once, like the app.
fn all_drives(music: PathBuf, data: PathBuf) -> anyhow::Result<()> {
    let runtime = tokio::runtime::Runtime::new()?;
    let (etx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut settings = sloppy_settings::Settings::default();
    settings.general.music_folder = Some(music.clone());
    settings.ripping.eject_when_done = true;
    let (cyanrip, found) = sloppy_rip::cyanrip::Cyanrip::locate(None)?;
    println!("cyanrip: {}", found.path.display());
    let http = sloppy_net::ReqwestTransport::new()?;
    runtime.block_on(async move {
        let (core, join) = sloppy_core::spawn(
            &tokio::runtime::Handle::current(),
            settings,
            sloppy_core::CorePaths {
                settings_file: data.join("settings.toml"),
                library_db: data.join("library.db"),
                thumbs: data.join("thumbs"),
            },
            sloppy_core::ManualOutput::default(),
            {
                let client = sloppy_net::Client::new(http);
                sloppy_core::CdDeps {
                    ripper: sloppy_core::accuraterip::ArChecked::new(cyanrip, client.clone()),
                    client,
                    sensor: SystemDrives,
                    stuck_after: sloppy_core::STUCK_AFTER,
                }
            },
            no_send(),
            move |e| {
                let _ = etx.send(e);
            },
        );
        let mut last = String::new();
        let mut started = BTreeSet::new();
        let mut finished_at: Option<tokio::time::Instant> = None;
        loop {
            let e = tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv()).await;
            if let Some(t) = finished_at
                && t.elapsed() > std::time::Duration::from_secs(15)
            {
                break;
            }
            let Ok(Some(Event::Cd(v))) = e else { continue };
            let tabs = v
                .drives
                .iter()
                .map(|d| format!("{} [{}] {}", d.path, d.state, d.album))
                .collect::<Vec<_>>()
                .join(" | ");
            if tabs != last {
                println!("{tabs}");
                last = tabs;
            }
            if let Some(p) = &v.problem {
                println!("PROBLEM on {:?}: {p}", v.drive);
            }
            for d in &v.drives {
                let known = !d.album.is_empty()
                    && d.album != "Unknown Album"
                    && d.album != "Reading..."
                    && d.album != "Looking up the album...";
                if d.state == "Ready to rip" && known && started.insert(d.path.clone()) {
                    println!("ripping {} ({})", d.path, d.album);
                    core.send(Command::ReadCd {
                        drive: Some(d.path.clone()),
                    });
                    core.send(Command::RipCd);
                }
            }
            let all_done = !started.is_empty()
                && v.drives
                    .iter()
                    .filter(|d| started.contains(&d.path))
                    .all(|d| d.state == "Done" || d.state == "Problem");
            if all_done && finished_at.is_none() {
                println!("all done; watching 15 s more");
                finished_at = Some(tokio::time::Instant::now());
            }
        }
        core.send(Command::Shutdown);
        let _ = join.await;
    });
    for e in walk(&music) {
        println!("  {}", e.strip_prefix(&music).unwrap_or(&e).display());
    }
    Ok(())
}

fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

/// No server: the send screen asks for one.
fn no_send() -> sloppy_core::SendDeps<sloppy_sync::Rclone, sloppy_sync::MemorySecrets> {
    sloppy_core::SendDeps {
        uploader: sloppy_sync::Rclone::new("/nonexistent/rclone"),
        secrets: sloppy_sync::MemorySecrets::default(),
    }
}
