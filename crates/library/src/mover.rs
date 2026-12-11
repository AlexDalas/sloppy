//! Moving a finished album from its staging folder into the music folder.
//!
//! Rules (CLAUDE.md, "Safety of user files"):
//! - Never overwrite: if any destination exists, nothing is moved and the
//!   caller gets [`MoveError::AlreadyExists`] (Replace/Skip comes with the UI).
//! - Never write outside the music folder: destinations must be plain
//!   relative paths.
//! - All or nothing: if a move fails halfway, the files already moved go back.
//! - Staging lives inside the music folder, so a move is a rename. If it is on
//!   another drive anyway, the file is copied, checked and only then removed.

use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use crate::cue::{CueNames, rewrite_cue};

/// One file to move: from the staging folder to a path relative to the
/// music folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedFile {
    pub from: PathBuf,
    pub to: PathBuf,
}

/// A whole album (or one disc of it).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlbumMove {
    pub tracks: Vec<PlannedFile>,
    /// Files that travel with the tracks: `cover.jpg`, `.lrc` lyrics.
    pub extras: Vec<PlannedFile>,
    /// cyanrip's log; kept as `rip.log` next to the tracks.
    pub log: Option<PathBuf>,
    /// cyanrip's CUE sheet; rewritten for the new names and kept as `rip.cue`.
    pub cue: Option<(PathBuf, CueNames)>,
    /// Removed afterwards if it ended up empty (the `disc/` staging folder).
    pub staging_dir: Option<PathBuf>,
}

/// Where everything went (absolute paths).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Moved {
    pub tracks: Vec<PathBuf>,
    pub extras: Vec<PathBuf>,
    pub log: Option<PathBuf>,
    pub cue: Option<PathBuf>,
}

#[derive(Debug, thiserror::Error)]
pub enum MoveError {
    #[error("{0} is already in your music folder")]
    AlreadyExists(PathBuf),
    #[error("two tracks would both be called {0}; add the track number to the naming pattern")]
    SameName(PathBuf),
    #[error("{0} is not a folder inside the music folder")]
    OutsideLibrary(PathBuf),
    #[error("could not move {from} to {to}: {source}")]
    Io {
        from: PathBuf,
        to: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("copying {0} to the music folder gave a different file; the original was kept")]
    CopyMismatch(PathBuf),
}

/// A relative path made only of normal names.
fn is_plain_relative(p: &Path) -> bool {
    !p.as_os_str().is_empty() && p.components().all(|c| matches!(c, Component::Normal(_)))
}

pub fn move_album(library: &Path, plan: &AlbumMove) -> Result<Moved, MoveError> {
    // 1. Work out every destination and check them all before touching anything.
    let mut steps: Vec<(PathBuf, PathBuf)> = Vec::new();
    for f in &plan.tracks {
        if !is_plain_relative(&f.to) {
            return Err(MoveError::OutsideLibrary(f.to.clone()));
        }
        steps.push((f.from.clone(), library.join(&f.to)));
    }
    let mut extra_steps: Vec<(PathBuf, PathBuf)> = Vec::new();
    for f in &plan.extras {
        if !is_plain_relative(&f.to) {
            return Err(MoveError::OutsideLibrary(f.to.clone()));
        }
        extra_steps.push((f.from.clone(), library.join(&f.to)));
    }
    let side_dir = steps
        .first()
        .and_then(|(_, to)| to.parent())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| library.to_path_buf());
    let log_to = plan.log.as_ref().map(|_| side_dir.join("rip.log"));
    let cue_to = plan.cue.as_ref().map(|_| side_dir.join("rip.cue"));

    let mut all_dest: Vec<&Path> = steps
        .iter()
        .chain(&extra_steps)
        .map(|(_, to)| to.as_path())
        .collect();
    all_dest.extend(log_to.iter().map(PathBuf::as_path));
    all_dest.extend(cue_to.iter().map(PathBuf::as_path));
    for (i, d) in all_dest.iter().enumerate() {
        // File names compare case-insensitively: Windows and SMB shares do.
        let lower = d.to_string_lossy().to_lowercase();
        if all_dest[..i]
            .iter()
            .any(|e| e.to_string_lossy().to_lowercase() == lower)
        {
            return Err(MoveError::SameName(d.to_path_buf()));
        }
        if d.exists() {
            return Err(MoveError::AlreadyExists(d.to_path_buf()));
        }
    }

    // 2. Move, remembering what was done so it can be undone.
    let mut done: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut made_dirs: Vec<PathBuf> = Vec::new();
    let mut run = || -> Result<(), MoveError> {
        let mut all = steps.clone();
        all.extend(extra_steps.iter().cloned());
        if let (Some(from), Some(to)) = (&plan.log, &log_to) {
            all.push((from.clone(), to.clone()));
        }
        for (from, to) in all {
            if let Some(parent) = to.parent() {
                make_dirs(parent, &mut made_dirs).map_err(|source| MoveError::Io {
                    from: from.clone(),
                    to: to.clone(),
                    source,
                })?;
            }
            move_file(&from, &to)?;
            done.push((from, to));
        }
        if let (Some((from, names)), Some(to)) = (&plan.cue, &cue_to) {
            let io = |source| MoveError::Io {
                from: from.clone(),
                to: to.clone(),
                source,
            };
            let text = fs::read(from).map_err(io)?;
            let new = rewrite_cue(&String::from_utf8_lossy(&text), names);
            write_new(to, new.as_bytes()).map_err(io)?;
            fs::remove_file(from).map_err(io)?;
        }
        Ok(())
    };
    if let Err(e) = run() {
        tracing::warn!(error = %e, "moving the album failed; undoing");
        for (from, to) in done.iter().rev() {
            if let Err(undo) = move_file(to, from) {
                tracing::error!(error = %undo, file = %to.display(), "could not move a file back");
            }
        }
        if let Some(to) = &cue_to {
            let _ = fs::remove_file(to);
        }
        for d in made_dirs.iter().rev() {
            let _ = fs::remove_dir(d); // only succeeds when empty
        }
        return Err(e);
    }

    if let Some(dir) = &plan.staging_dir {
        let _ = fs::remove_dir(dir); // only when empty
    }
    Ok(Moved {
        tracks: steps.into_iter().map(|(_, to)| to).collect(),
        extras: extra_steps.into_iter().map(|(_, to)| to).collect(),
        log: log_to,
        cue: cue_to,
    })
}

/// `create_dir_all`, recording each folder it creates.
fn make_dirs(dir: &Path, made: &mut Vec<PathBuf>) -> std::io::Result<()> {
    let mut missing = Vec::new();
    let mut d = dir;
    while !d.exists() {
        missing.push(d.to_path_buf());
        match d.parent() {
            Some(p) => d = p,
            None => break,
        }
    }
    for m in missing.into_iter().rev() {
        fs::create_dir(&m)?;
        made.push(m);
    }
    Ok(())
}

/// Write a new file; fails if it exists.
fn write_new(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

fn move_file(from: &Path, to: &Path) -> Result<(), MoveError> {
    let io = |source| MoveError::Io {
        from: from.to_path_buf(),
        to: to.to_path_buf(),
        source,
    };
    if to.exists() {
        return Err(MoveError::AlreadyExists(to.to_path_buf()));
    }
    match fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {
            // Different drive: copy, compare, then remove the original.
            fs::copy(from, to).map_err(io)?;
            if !same_bytes(from, to).map_err(io)? {
                let _ = fs::remove_file(to);
                return Err(MoveError::CopyMismatch(from.to_path_buf()));
            }
            fs::remove_file(from).map_err(io)
        }
        Err(e) => Err(io(e)),
    }
}

fn same_bytes(a: &Path, b: &Path) -> std::io::Result<bool> {
    let (mut fa, mut fb) = (fs::File::open(a)?, fs::File::open(b)?);
    if fa.metadata()?.len() != fb.metadata()?.len() {
        return Ok(false);
    }
    let (mut ba, mut bb) = (vec![0u8; 1 << 16], vec![0u8; 1 << 16]);
    loop {
        let n = fa.read(&mut ba)?;
        if n == 0 {
            return Ok(true);
        }
        fb.read_exact(&mut bb[..n])?;
        if ba[..n] != bb[..n] {
            return Ok(false);
        }
    }
}
