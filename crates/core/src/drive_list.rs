//! AccurateRip's drive offset list: fetched when a drive needs it, at most
//! once per run, and kept in the app's data folder for the next start.

use std::path::Path;

use sloppy_net::{Client, Transport};
use sloppy_rip::offsets::{DRIVE_LIST_URL, DriveList};

/// The copy kept on disk, if there is a usable one.
pub(crate) fn load(path: &Path) -> Option<DriveList> {
    let text = std::fs::read_to_string(path).ok()?;
    Some(DriveList::from_text(&text)).filter(|l| !l.is_empty())
}

/// Fetch the list and keep a copy at `path` (written to a temporary file,
/// then renamed). `None` when it could not be fetched or read.
pub(crate) async fn fetch<T: Transport>(client: &Client<T>, path: &Path) -> Option<DriveList> {
    let body = match client.get(DRIVE_LIST_URL, &[]).await {
        Ok(r) if r.is_success() => r.body,
        Ok(r) => {
            tracing::warn!(status = r.status, "AccurateRip drive list not fetched");
            return None;
        }
        Err(e) => {
            tracing::warn!(error = %e, "AccurateRip drive list not fetched");
            return None;
        }
    };
    // The page is Windows-1252; drive names are plain ASCII.
    let list = DriveList::parse_html(&String::from_utf8_lossy(&body));
    if list.is_empty() {
        tracing::warn!("AccurateRip drive list had no drives; its page may have changed");
        return None;
    }
    tracing::info!(drives = list.drives.len(), "AccurateRip drive list fetched");
    let tmp = path.with_extension("txt.tmp");
    let saved = async {
        if let Some(dir) = path.parent() {
            tokio::fs::create_dir_all(dir).await?;
        }
        tokio::fs::write(&tmp, list.to_text()).await?;
        tokio::fs::rename(&tmp, path).await
    }
    .await;
    if let Err(e) = saved {
        tracing::warn!(error = %e, "AccurateRip drive list not kept");
    }
    Some(list)
}
