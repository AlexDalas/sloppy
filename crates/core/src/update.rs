//! The update check: once at start (if the setting is on), ask GitHub for
//! the newest release and say so when it is newer than this app. No
//! download or install; the user gets a link to the release page.

use std::sync::Arc;

use serde::Deserialize;
use sloppy_core_api::{APP_VERSION, Event, LATEST_RELEASE_API};
use sloppy_net::{Client, Transport};

use crate::EventSink;

#[derive(Deserialize)]
struct Release {
    tag_name: String,
}

/// Ask once; quiet when offline, when there is no release yet, or when this
/// app is up to date.
pub(crate) async fn check<T: Transport>(client: Client<T>, sink: Arc<dyn EventSink>) {
    let found: Option<Release> = match client
        .get_json(
            LATEST_RELEASE_API,
            &[("Accept", "application/vnd.github+json")],
        )
        .await
    {
        Ok(found) => found,
        Err(e) => {
            tracing::info!(error = %e, "update check skipped");
            return;
        }
    };
    let Some(release) = found else {
        tracing::info!("no release published yet");
        return;
    };
    match newer(&release.tag_name, APP_VERSION) {
        Some(version) => {
            tracing::info!(%version, "a newer version is available");
            sink.send(Event::UpdateAvailable(version));
        }
        None => tracing::info!(latest = %release.tag_name, "up to date"),
    }
}

/// The release's version ("0.2.0") if it is newer than `current`.
fn newer(tag: &str, current: &str) -> Option<String> {
    let version = tag.trim().trim_start_matches(['v', 'V']);
    (numbers(version)? > numbers(current)?).then(|| version.to_string())
}

/// "1.2.3" (or "1.2.3-rc1") as numbers; missing parts count as 0.
fn numbers(version: &str) -> Option<[u64; 3]> {
    let core = version.split(['-', '+']).next()?;
    let mut parts = [0u64; 3];
    for (i, p) in core.split('.').enumerate() {
        *parts.get_mut(i)? = p.parse().ok()?;
    }
    Some(parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert_eq!(newer("v0.2.0", "0.1.0").as_deref(), Some("0.2.0"));
        assert_eq!(newer("0.1.10", "0.1.9").as_deref(), Some("0.1.10"));
        assert_eq!(newer("v1.0", "0.9.9").as_deref(), Some("1.0"));
        assert_eq!(newer("v0.1.0", "0.1.0"), None);
        assert_eq!(newer("v0.0.9", "0.1.0"), None);
        assert_eq!(newer("nightly", "0.1.0"), None);
        assert_eq!(newer("v1.2.3.4", "0.1.0"), None);
        // A pre-release of the same numbers is not newer.
        assert_eq!(newer("v0.1.0-rc1", "0.1.0"), None);
    }
}
