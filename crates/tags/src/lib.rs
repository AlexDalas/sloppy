//! Writing and reading FLAC tags (Vorbis comments) via lofty.
//!
//! [`retag_flac`] replaces every tag cyanrip wrote with ours, keeping only
//! cyanrip's ReplayGain measurements. It never edits the music file in
//! place: it writes a copy next to it, checks that the copy's audio bytes are
//! identical to the original's and that the tags read back as intended, and
//! only then renames the copy over the original. Embedded pictures are kept,
//! unless a new front cover is given, which replaces the old front cover.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use lofty::config::{ParseOptions, WriteOptions};
use lofty::file::AudioFile;
use lofty::flac::FlacFile;
use lofty::ogg::OggPictureStorage;
use lofty::ogg::tag::VorbisComments;
use lofty::picture::{Picture, PictureType};

pub mod pcm;
pub mod replaygain;

/// Tags from cyanrip that are kept: its ReplayGain measurements (track and
/// album gain, peak, range, reference loudness). `R128_*` are Opus-only and
/// are dropped with everything else.
pub const KEEP_PREFIX: &str = "REPLAYGAIN_";

#[derive(Debug, thiserror::Error)]
pub enum TagError {
    #[error("could not read {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{path} is not a FLAC file lofty can read: {message}")]
    Parse { path: PathBuf, message: String },
    #[error("could not write tags to {path}: {message}")]
    Write { path: PathBuf, message: String },
    /// The safety check failed; the original file was not touched.
    #[error("tagging {path} would have changed the audio; the file was left as it was")]
    AudioChanged { path: PathBuf },
    #[error("tags written to {path} did not read back correctly; the file was left as it was")]
    Readback { path: PathBuf },
    #[error("invalid tag name {0:?}")]
    BadKey(String),
    #[error("the cover image is not a JPEG or PNG lofty can embed: {0}")]
    BadCover(String),
}

/// What [`retag_flac`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Retagged {
    /// ReplayGain values carried over from cyanrip.
    pub kept: Vec<(String, String)>,
    /// Keys of the old tags that were removed.
    pub removed: Vec<String>,
}

/// All Vorbis comments of a FLAC file, in order.
pub fn read_vorbis(path: &Path) -> Result<Vec<(String, String)>, TagError> {
    let flac = open_flac(path)?;
    Ok(flac
        .vorbis_comments()
        .map(|vc| {
            vc.items()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        })
        .unwrap_or_default())
}

/// Replace all tags of `path` with `tags` plus `ENCODEDBY=<encoded_by>` and
/// the ReplayGain values already in the file. Keys are written upper case.
pub fn retag_flac(
    path: &Path,
    tags: &[(String, String)],
    encoded_by: &str,
) -> Result<Retagged, TagError> {
    retag_flac_with_cover(path, tags, encoded_by, None)
}

/// [`retag_flac`], also embedding `front_cover` (JPEG or PNG bytes) as the
/// front cover, replacing any front cover already in the file.
pub fn retag_flac_with_cover(
    path: &Path,
    tags: &[(String, String)],
    encoded_by: &str,
    front_cover: Option<&[u8]>,
) -> Result<Retagged, TagError> {
    let cover = front_cover
        .map(|bytes| {
            let mut pic = Picture::from_reader(&mut &bytes[..])
                .map_err(|e| TagError::BadCover(e.to_string()))?;
            pic.set_pic_type(PictureType::CoverFront);
            Ok::<_, TagError>(pic)
        })
        .transpose()?;
    for (k, _) in tags {
        if !valid_key(k) {
            return Err(TagError::BadKey(k.clone()));
        }
    }
    let original = open_flac(path)?;
    let old: Vec<(String, String)> = original
        .vorbis_comments()
        .map(|vc| {
            vc.items()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let vendor = original
        .vorbis_comments()
        .map(|vc| vc.vendor().to_string())
        .unwrap_or_default();

    let kept: Vec<(String, String)> = old
        .iter()
        .filter(|(k, _)| k.to_ascii_uppercase().starts_with(KEEP_PREFIX))
        .map(|(k, v)| (k.to_ascii_uppercase(), v.clone()))
        .collect();
    let mut removed: Vec<String> = old
        .iter()
        .map(|(k, _)| k.clone())
        .filter(|k| !k.to_ascii_uppercase().starts_with(KEEP_PREFIX))
        .collect();
    removed.dedup();

    let mut wanted: Vec<(String, String)> = tags
        .iter()
        .filter(|(k, _)| {
            let k = k.to_ascii_uppercase();
            k != "ENCODEDBY" && !k.starts_with(KEEP_PREFIX)
        })
        .map(|(k, v)| (k.to_ascii_uppercase(), v.clone()))
        .collect();
    if !encoded_by.is_empty() {
        wanted.push(("ENCODEDBY".into(), encoded_by.into()));
    }
    wanted.extend(kept.iter().cloned());

    let tmp = temp_path(path);
    let result = write_checked(path, &tmp, &vendor, &wanted, cover);
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result?;
    fs::rename(&tmp, path).map_err(|source| {
        let _ = fs::remove_file(&tmp);
        TagError::Io {
            path: path.to_path_buf(),
            source,
        }
    })?;
    tracing::debug!(path = %path.display(), tags = wanted.len(), "retagged");
    Ok(Retagged { kept, removed })
}

/// Set `tags` in `path`, replacing any values those keys had and keeping
/// every other tag and picture. Same copy, check and rename as [`retag_flac`].
pub fn set_tags(path: &Path, tags: &[(String, String)]) -> Result<(), TagError> {
    set_tags_and_cover(path, tags, None)
}

/// Embed `front_cover` (JPEG or PNG bytes) as the front cover, replacing
/// the old one and keeping every tag. Same copy, check and rename.
pub fn set_front_cover(path: &Path, front_cover: &[u8]) -> Result<(), TagError> {
    set_tags_and_cover(path, &[], Some(front_cover))
}

fn set_tags_and_cover(
    path: &Path,
    tags: &[(String, String)],
    front_cover: Option<&[u8]>,
) -> Result<(), TagError> {
    let cover = front_cover
        .map(|bytes| {
            let mut pic = Picture::from_reader(&mut &bytes[..])
                .map_err(|e| TagError::BadCover(e.to_string()))?;
            pic.set_pic_type(PictureType::CoverFront);
            Ok::<_, TagError>(pic)
        })
        .transpose()?;
    for (k, _) in tags {
        if !valid_key(k) {
            return Err(TagError::BadKey(k.clone()));
        }
    }
    let original = open_flac(path)?;
    let vendor = original
        .vorbis_comments()
        .map(|vc| vc.vendor().to_string())
        .unwrap_or_default();
    let mut wanted: Vec<(String, String)> = original
        .vorbis_comments()
        .map(|vc| {
            vc.items()
                .filter(|(k, _)| !tags.iter().any(|(t, _)| t.eq_ignore_ascii_case(k)))
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        })
        .unwrap_or_default();
    wanted.extend(
        tags.iter()
            .map(|(k, v)| (k.to_ascii_uppercase(), v.clone())),
    );
    let tmp = temp_path(path);
    let result = write_checked(path, &tmp, &vendor, &wanted, cover);
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result?;
    fs::rename(&tmp, path).map_err(|source| {
        let _ = fs::remove_file(&tmp);
        TagError::Io {
            path: path.to_path_buf(),
            source,
        }
    })
}

/// `.<name>.sloppy-tmp` in the same folder, so the final rename stays on one
/// file system.
fn temp_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    path.with_file_name(format!(".{name}.sloppy-tmp"))
}

fn write_checked(
    path: &Path,
    tmp: &Path,
    vendor: &str,
    wanted: &[(String, String)],
    cover: Option<Picture>,
) -> Result<(), TagError> {
    let cover_len = cover.as_ref().map(|c| c.data().len());
    fs::copy(path, tmp).map_err(|source| TagError::Io {
        path: tmp.to_path_buf(),
        source,
    })?;
    {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(tmp)
            .map_err(|source| TagError::Io {
                path: tmp.to_path_buf(),
                source,
            })?;
        let mut flac =
            FlacFile::read_from(&mut file, ParseOptions::new()).map_err(|e| TagError::Parse {
                path: tmp.to_path_buf(),
                message: e.to_string(),
            })?;
        let mut vc = VorbisComments::new();
        vc.set_vendor(vendor.to_string());
        for (k, v) in wanted {
            vc.push(k.clone(), v.clone());
        }
        flac.set_vorbis_comments(vc);
        if let Some(pic) = cover {
            flac.remove_picture_type(PictureType::CoverFront);
            flac.insert_picture(pic, None)
                .map_err(|e| TagError::BadCover(e.to_string()))?;
        }
        // A stray ID3v2 tag in a FLAC file confuses players; drop it.
        flac.remove_id3v2();
        file.seek(SeekFrom::Start(0))
            .map_err(|source| TagError::Io {
                path: tmp.to_path_buf(),
                source,
            })?;
        flac.save_to(&mut file, WriteOptions::default())
            .map_err(|e| TagError::Write {
                path: tmp.to_path_buf(),
                message: e.to_string(),
            })?;
        file.sync_all().map_err(|source| TagError::Io {
            path: tmp.to_path_buf(),
            source,
        })?;
    }
    if !same_audio(path, tmp)? {
        return Err(TagError::AudioChanged {
            path: path.to_path_buf(),
        });
    }
    let back_file = open_flac(tmp)?;
    let back: Vec<(String, String)> = back_file
        .vorbis_comments()
        .map(|vc| {
            vc.items()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let cover_ok = cover_len.is_none_or(|len| {
        let fronts: Vec<_> = back_file
            .pictures()
            .iter()
            .filter(|(p, _)| p.pic_type() == PictureType::CoverFront)
            .collect();
        fronts.len() == 1 && fronts[0].0.data().len() == len
    });
    if back != wanted || !cover_ok {
        return Err(TagError::Readback {
            path: path.to_path_buf(),
        });
    }
    Ok(())
}

/// What the library scanner needs from a file: all tags and the length.
/// Pictures are not read (fast).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileInfo {
    pub tags: Vec<(String, String)>,
    pub duration_ms: u64,
    /// Hz, from the stream info (0 if unknown).
    pub sample_rate: u32,
    /// Bits per sample (0 if unknown).
    pub bits: u8,
}

pub fn read_file_info(path: &Path) -> Result<FileInfo, TagError> {
    let mut file = File::open(path).map_err(|source| TagError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let flac =
        FlacFile::read_from(&mut file, ParseOptions::new().read_cover_art(false)).map_err(|e| {
            TagError::Parse {
                path: path.to_path_buf(),
                message: e.to_string(),
            }
        })?;
    let tags = flac
        .vorbis_comments()
        .map(|vc| {
            vc.items()
                .map(|(k, v)| (k.to_ascii_uppercase(), v.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let props = flac.properties();
    Ok(FileInfo {
        tags,
        duration_ms: u64::try_from(props.duration().as_millis()).unwrap_or(u64::MAX),
        sample_rate: props.sample_rate(),
        bits: props.bit_depth(),
    })
}

/// Length of the audio in milliseconds, from the FLAC stream info.
pub fn duration_ms(path: &Path) -> Result<u64, TagError> {
    let flac = open_flac(path)?;
    Ok(u64::try_from(flac.properties().duration().as_millis()).unwrap_or(u64::MAX))
}

/// Front cover bytes embedded in the file, if any.
pub fn front_cover(path: &Path) -> Result<Option<Vec<u8>>, TagError> {
    let flac = open_flac(path)?;
    Ok(flac
        .pictures()
        .iter()
        .find(|(p, _)| p.pic_type() == PictureType::CoverFront)
        .map(|(p, _)| p.data().to_vec()))
}

fn open_flac(path: &Path) -> Result<FlacFile, TagError> {
    let mut file = File::open(path).map_err(|source| TagError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    FlacFile::read_from(&mut file, ParseOptions::new()).map_err(|e| TagError::Parse {
        path: path.to_path_buf(),
        message: e.to_string(),
    })
}

/// Vorbis field names: printable ASCII 0x20–0x7D except `=`.
fn valid_key(k: &str) -> bool {
    !k.is_empty() && k.bytes().all(|b| (0x20..=0x7d).contains(&b) && b != b'=')
}

/// Byte offset where the audio frames start: after `fLaC` and the metadata
/// blocks (each with a 4-byte header: last-block flag, type, 24-bit length).
pub fn audio_offset(path: &Path) -> Result<u64, TagError> {
    let io = |source| TagError::Io {
        path: path.to_path_buf(),
        source,
    };
    let mut f = File::open(path).map_err(io)?;
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic).map_err(io)?;
    // An ID3v2 tag may sit in front of `fLaC`.
    let mut pos = 0u64;
    if &magic[..3] == b"ID3" {
        let mut rest = [0u8; 6];
        f.read_exact(&mut rest).map_err(io)?;
        let size = rest[2..6]
            .iter()
            .fold(0u64, |acc, b| (acc << 7) | u64::from(b & 0x7f));
        let footer = if rest[1] & 0x10 != 0 { 10 } else { 0 };
        pos = 10 + size + footer;
        f.seek(SeekFrom::Start(pos)).map_err(io)?;
        f.read_exact(&mut magic).map_err(io)?;
    }
    if &magic != b"fLaC" {
        return Err(TagError::Parse {
            path: path.to_path_buf(),
            message: "no fLaC marker".into(),
        });
    }
    pos += 4;
    loop {
        let mut h = [0u8; 4];
        f.read_exact(&mut h).map_err(io)?;
        let len = (u64::from(h[1]) << 16) | (u64::from(h[2]) << 8) | u64::from(h[3]);
        pos += 4 + len;
        if h[0] & 0x80 != 0 {
            return Ok(pos);
        }
        f.seek(SeekFrom::Start(pos)).map_err(io)?;
    }
}

/// True when both files carry byte-identical audio frames.
pub fn same_audio(a: &Path, b: &Path) -> Result<bool, TagError> {
    let (oa, ob) = (audio_offset(a)?, audio_offset(b)?);
    let open_at = |p: &Path, off: u64| -> Result<(File, u64), TagError> {
        let io = |source| TagError::Io {
            path: p.to_path_buf(),
            source,
        };
        let mut f = File::open(p).map_err(io)?;
        let len = f.metadata().map_err(io)?.len();
        f.seek(SeekFrom::Start(off)).map_err(io)?;
        Ok((f, len.saturating_sub(off)))
    };
    let (mut fa, la) = open_at(a, oa)?;
    let (mut fb, lb) = open_at(b, ob)?;
    if la != lb {
        return Ok(false);
    }
    let mut ba = vec![0u8; 1 << 16];
    let mut bb = vec![0u8; 1 << 16];
    loop {
        let n = fa.read(&mut ba).map_err(|source| TagError::Io {
            path: a.to_path_buf(),
            source,
        })?;
        if n == 0 {
            return Ok(true);
        }
        fb.read_exact(&mut bb[..n]).map_err(|source| TagError::Io {
            path: b.to_path_buf(),
            source,
        })?;
        if ba[..n] != bb[..n] {
            return Ok(false);
        }
    }
}
