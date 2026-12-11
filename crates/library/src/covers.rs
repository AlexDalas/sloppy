//! Small cover images for the album grid, cached in the data folder.

use std::path::{Path, PathBuf};

/// Edge length of grid thumbnails (pixels): sharp on 1.5x screens at the
/// grid's tile size and small enough to keep a screenful in memory. Not a
/// theme value: it is the size of a cached file, not of anything drawn.
pub const THUMB_SIZE: u32 = 256;

/// Stable short hash (FNV-1a, 64 bit) of a cover signature and the
/// thumbnail size, used in the thumbnail file name so a changed cover (or
/// size) gets a new file.
pub fn sig_hash(sig: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in sig.bytes().chain(THUMB_SIZE.to_le_bytes()) {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

fn abs(root: &Path, rel: &str) -> PathBuf {
    let mut p = root.to_path_buf();
    for part in rel.split('/') {
        p.push(part);
    }
    p
}

/// Original cover bytes: a cover file, or the front cover embedded in
/// `source` when it is a track.
pub fn cover_bytes(root: &Path, source: &str) -> Option<Vec<u8>> {
    let path = abs(root, source);
    if source.to_ascii_lowercase().ends_with(".flac") {
        sloppy_tags::front_cover(&path).ok().flatten()
    } else {
        std::fs::read(&path).ok()
    }
}

/// Write `<thumbs>/<hash>.jpg` for the album; `None` when it has no
/// readable cover.
pub fn make_thumbnail(
    root: &Path,
    thumbs: &Path,
    source: Option<&str>,
    first_track: Option<&str>,
    sig: &str,
) -> Option<PathBuf> {
    let bytes = source
        .and_then(|s| cover_bytes(root, s))
        // A cover file that fails falls back to the embedded cover.
        .or_else(|| first_track.and_then(|t| cover_bytes(root, t)))?;
    thumbnail_from_bytes(&bytes, thumbs, sig)
}

/// Write `<thumbs>/<hash of key>.jpg` from cover image bytes (a cover just
/// downloaded, before it is in the library).
pub fn thumbnail_from_bytes(bytes: &[u8], thumbs: &Path, sig: &str) -> Option<PathBuf> {
    let img = match image::load_from_memory(bytes) {
        Ok(i) => i,
        Err(e) => {
            tracing::debug!(error = %e, "cover could not be decoded");
            return None;
        }
    };
    let small = img.thumbnail(THUMB_SIZE, THUMB_SIZE).to_rgb8();
    let out = thumbs.join(format!("{}.jpg", sig_hash(sig)));
    let tmp = thumbs.join(format!(".{}.jpg.tmp", sig_hash(sig)));
    if small
        .save_with_format(&tmp, image::ImageFormat::Jpeg)
        .is_err()
    {
        let _ = std::fs::remove_file(&tmp);
        return None;
    }
    std::fs::rename(&tmp, &out).ok()?;
    Some(out)
}

/// Edge length of the Now Playing cover (pixels): sharp at the largest
/// size that screen draws it on a 2x screen.
pub const LARGE_SIZE: u32 = 1024;

/// Large covers kept in the cache (the albums played most recently).
const LARGE_KEEP: usize = 16;

/// JPEG quality of large covers (the encoder's default, 75, shows blocks
/// in smooth skies at this size).
const LARGE_QUALITY: u8 = 90;

/// A large copy of an album's cover for the Now Playing screen, cached as
/// `<thumbs>/large/<the thumbnail's file name>` (so it is renewed with the
/// thumbnail when the cover changes). Read from `cover_file`, or from the
/// cover embedded in `track` when the album has no cover file. `None` when
/// there is no readable cover. Never writes outside the thumbnail folder.
pub fn large_cover(thumb: &Path, cover_file: Option<&Path>, track: &Path) -> Option<PathBuf> {
    let dir = thumb.parent()?.join("large");
    let out = dir.join(thumb.file_name()?);
    if out.exists() {
        // Mark it as used, so pruning keeps it.
        let _ = std::fs::File::options()
            .write(true)
            .open(&out)
            .and_then(|f| f.set_modified(std::time::SystemTime::now()));
        return Some(out);
    }
    let bytes = cover_file
        .and_then(|p| std::fs::read(p).ok())
        .or_else(|| sloppy_tags::front_cover(track).ok().flatten())?;
    let img = match image::load_from_memory(&bytes) {
        Ok(i) => i,
        Err(e) => {
            tracing::debug!(error = %e, "cover could not be decoded");
            return None;
        }
    };
    let large = if img.width() > LARGE_SIZE || img.height() > LARGE_SIZE {
        img.resize(
            LARGE_SIZE,
            LARGE_SIZE,
            image::imageops::FilterType::Lanczos3,
        )
    } else {
        img
    }
    .to_rgb8();
    std::fs::create_dir_all(&dir).ok()?;
    let tmp = dir.join(format!(".{}.tmp", out.file_name()?.to_string_lossy()));
    let written = std::fs::File::create(&tmp).ok().and_then(|f| {
        let mut w = std::io::BufWriter::new(f);
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut w, LARGE_QUALITY)
            .encode_image(&large)
            .ok()?;
        std::io::Write::flush(&mut w).ok()
    });
    if written.is_none() {
        let _ = std::fs::remove_file(&tmp);
        return None;
    }
    std::fs::rename(&tmp, &out).ok()?;
    prune_large(&dir);
    Some(out)
}

/// Keep the `LARGE_KEEP` newest large covers; only `*.jpg` files in the
/// app's own large-cover folder are deleted.
fn prune_large(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jpg"))
        .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
        .collect();
    if files.len() <= LARGE_KEEP {
        return;
    }
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    for (_, p) in files.into_iter().skip(LARGE_KEEP) {
        let _ = std::fs::remove_file(p);
    }
}
