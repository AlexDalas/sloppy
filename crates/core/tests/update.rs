//! The update check at start: GitHub's newest release against this app.
#![allow(clippy::unwrap_used)] // test code

mod common;

use std::time::Duration;

use common::{FakeRipper, Net, NoDrives, client};
use sloppy_core::{CdDeps, CorePaths, ManualOutput};
use sloppy_core_api::{Event, LATEST_RELEASE_API};
use sloppy_settings::Settings;
use tokio::sync::mpsc;

/// Start a core and collect what it says in its first second.
async fn first_events(net: Net, check: bool) -> Vec<Event> {
    let dir = tempfile::tempdir().unwrap();
    let mut settings = Settings::default();
    settings.general.music_folder = Some(dir.path().join("Music"));
    settings.general.check_for_updates = check;
    let (etx, mut rx) = mpsc::unbounded_channel();
    let (_core, _join) = sloppy_core::spawn(
        &tokio::runtime::Handle::current(),
        settings,
        CorePaths {
            settings_file: dir.path().join("config/settings.toml"),
            library_db: dir.path().join("data/library.db"),
            thumbs: dir.path().join("data/thumbs"),
        },
        ManualOutput::default(),
        CdDeps {
            ripper: FakeRipper::mcr(),
            client: client(net),
            sensor: NoDrives,
            stuck_after: sloppy_core::STUCK_AFTER,
        },
        common::no_send(),
        move |e| {
            let _ = etx.send(e);
        },
    );
    let mut events = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(1), async {
        while let Some(e) = rx.recv().await {
            events.push(e);
        }
    })
    .await;
    events
}

fn release(tag: &str) -> Net {
    let net = Net::default();
    net.add(
        LATEST_RELEASE_API,
        format!(r#"{{"tag_name":"{tag}","html_url":"https://example.com"}}"#).into_bytes(),
    );
    net
}

fn update(events: &[Event]) -> Option<&str> {
    events.iter().find_map(|e| match e {
        Event::UpdateAvailable(v) => Some(v.as_str()),
        _ => None,
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newer_release_is_announced() {
    let events = first_events(release("v99.0.0"), true).await;
    assert_eq!(update(&events), Some("99.0.0"));
}

#[tokio::test(flavor = "multi_thread")]
async fn quiet_when_up_to_date_offline_or_switched_off() {
    let current = format!("v{}", sloppy_core_api::APP_VERSION);
    assert_eq!(update(&first_events(release(&current), true).await), None);
    assert_eq!(update(&first_events(release("v99.0.0"), false).await), None);
    // No release published yet (404).
    assert_eq!(update(&first_events(Net::default(), true).await), None);
    let offline = release("v99.0.0");
    offline.set_offline(true);
    assert_eq!(update(&first_events(offline, true).await), None);
}
