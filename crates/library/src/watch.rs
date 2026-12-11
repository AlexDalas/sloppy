//! Watching the music folder: any change (outside hidden folders and our
//! staging area) calls back once things have been quiet for a moment, so a
//! whole album being copied in causes one rescan, not hundreds.

use std::path::{Component, Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use notify::{RecursiveMode, Watcher};

use crate::index::SKIPPED_DIRS;

/// How long the folder must be quiet before the callback runs.
pub const QUIET: Duration = Duration::from_secs(2);

#[derive(Debug, thiserror::Error)]
#[error("the music folder {path} cannot be watched for changes: {message}")]
pub struct WatchError {
    pub path: PathBuf,
    pub message: String,
}

/// Stops watching when dropped.
pub struct FolderWatch {
    _watcher: notify::RecommendedWatcher,
    _debounce: std::thread::JoinHandle<()>,
}

/// True for changes the library cares about: not inside a hidden folder
/// (this includes `.sloppy-staging`) and not a hidden file.
pub fn is_relevant(root: &Path, path: &Path) -> bool {
    let Ok(rel) = path.strip_prefix(root) else {
        return false;
    };
    rel.components().all(|c| match c {
        Component::Normal(n) => {
            let n = n.to_string_lossy();
            !n.starts_with('.') && !SKIPPED_DIRS.contains(&n.as_ref())
        }
        _ => true,
    })
}

/// Watch `root` recursively; call `on_change` after [`QUIET`] (`quiet` in
/// tests) without further relevant changes.
pub fn watch_folder(
    root: &Path,
    quiet: Duration,
    on_change: impl Fn() + Send + 'static,
) -> Result<FolderWatch, WatchError> {
    let err = |e: notify::Error| WatchError {
        path: root.to_path_buf(),
        message: e.to_string(),
    };
    let (tx, rx) = mpsc::channel::<()>();
    let base = root.to_path_buf();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if let Ok(event) = res
            && !event.kind.is_access()
            && event.paths.iter().any(|p| is_relevant(&base, p))
        {
            let _ = tx.send(());
        }
    })
    .map_err(err)?;
    watcher.watch(root, RecursiveMode::Recursive).map_err(err)?;
    let debounce = std::thread::Builder::new()
        .name("library-watch".into())
        .spawn(move || {
            // Wait for a first change, then until `quiet` passes without one.
            while rx.recv().is_ok() {
                let mut deadline = Instant::now() + quiet;
                loop {
                    match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                        Ok(()) => deadline = Instant::now() + quiet,
                        Err(mpsc::RecvTimeoutError::Timeout) => break,
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                }
                on_change();
            }
        })
        .map_err(|e| WatchError {
            path: root.to_path_buf(),
            message: e.to_string(),
        })?;
    Ok(FolderWatch {
        _watcher: watcher,
        _debounce: debounce,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_and_staging_changes_are_ignored() {
        let root = Path::new("/m");
        assert!(is_relevant(root, Path::new("/m/A/B/01.flac")));
        assert!(is_relevant(root, Path::new("/m/A/B/cover.png")));
        assert!(!is_relevant(
            root,
            Path::new("/m/.sloppy-staging/x/disc/1.flac")
        ));
        assert!(!is_relevant(root, Path::new("/m/A/.01.flac.tmp")));
        assert!(!is_relevant(root, Path::new("/elsewhere/a.flac")));
    }
}
