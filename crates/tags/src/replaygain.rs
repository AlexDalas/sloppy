//! Album ReplayGain measured again over the whole album.
//!
//! cyanrip measures ReplayGain while ripping (EBU R128 via ffmpeg, -18 LUFS
//! reference). When only some tracks are ripped again, its album values cover
//! just those tracks, so the album gain and loudness range are measured again
//! here over every track (decided 7 Dec 2026). Track values stay cyanrip's. The
//! album peak is the highest track peak cyanrip measured (true peak).
//!
//! Checked on a real 14-track rip: album gain within 0.01 dB of cyanrip's.
//! The album loudness range (unused by players) can differ by about 0.5 LU,
//! as ffmpeg combines it differently.

use std::fs::File;
use std::path::{Path, PathBuf};

use ebur128::{EbuR128, Mode};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{CODEC_TYPE_NULL, DecoderOptions};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

use crate::{TagError, read_vorbis, set_tags};

/// ReplayGain 2.0 reference loudness.
pub const REFERENCE_LUFS: f64 = -18.0;

/// Album values written to every track.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AlbumGain {
    /// dB, to reach [`REFERENCE_LUFS`].
    pub gain: f64,
    /// Loudness range in LU.
    pub range: f64,
    /// Highest track peak (linear), if the tracks carry one.
    pub peak: Option<f64>,
}

impl AlbumGain {
    /// Vorbis comments, formatted as cyanrip writes them.
    pub fn tags(&self) -> Vec<(String, String)> {
        let mut out = vec![
            (
                "REPLAYGAIN_ALBUM_GAIN".to_string(),
                format!("{:.2} dB", self.gain),
            ),
            (
                "REPLAYGAIN_ALBUM_RANGE".to_string(),
                format!("{:.2} dB", self.range),
            ),
        ];
        if let Some(p) = self.peak {
            out.push(("REPLAYGAIN_ALBUM_PEAK".to_string(), format!("{p:.6}")));
        }
        out
    }
}

fn decode_err(path: &Path, e: impl std::fmt::Display) -> TagError {
    TagError::Parse {
        path: path.to_path_buf(),
        message: e.to_string(),
    }
}

/// Loudness state of one decoded FLAC file.
fn measure_file(path: &Path) -> Result<EbuR128, TagError> {
    let file = File::open(path).map_err(|source| TagError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    hint.with_extension("flac");
    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| decode_err(path, e))?;
    let mut format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or_else(|| decode_err(path, "no audio"))?;
    let track_id = track.id;
    let channels = track
        .codec_params
        .channels
        .map(|c| c.count())
        .ok_or_else(|| decode_err(path, "unknown channel count"))?;
    let rate = track
        .codec_params
        .sample_rate
        .ok_or_else(|| decode_err(path, "unknown sample rate"))?;
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| decode_err(path, e))?;
    let mut meter = EbuR128::new(
        u32::try_from(channels).map_err(|e| decode_err(path, e))?,
        rate,
        Mode::I | Mode::LRA,
    )
    .map_err(|e| decode_err(path, e))?;
    let mut buf: Option<SampleBuffer<f32>> = None;
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(decode_err(path, e)),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = decoder.decode(&packet).map_err(|e| decode_err(path, e))?;
        let b = buf
            .get_or_insert_with(|| SampleBuffer::new(decoded.capacity() as u64, *decoded.spec()));
        if b.capacity() < decoded.capacity() {
            *b = SampleBuffer::new(decoded.capacity() as u64, *decoded.spec());
        }
        b.copy_interleaved_ref(decoded);
        meter
            .add_frames_f32(b.samples())
            .map_err(|e| decode_err(path, e))?;
    }
    Ok(meter)
}

/// Measure the album over `files` (without writing anything).
pub fn measure_album(files: &[PathBuf]) -> Result<AlbumGain, TagError> {
    let meters = files
        .iter()
        .map(|f| measure_file(f))
        .collect::<Result<Vec<_>, _>>()?;
    let path = files.first().cloned().unwrap_or_default();
    let loudness =
        EbuR128::loudness_global_multiple(meters.iter()).map_err(|e| decode_err(&path, e))?;
    if !loudness.is_finite() {
        return Err(decode_err(&path, "the album is silent"));
    }
    let range =
        EbuR128::loudness_range_multiple(meters.iter()).map_err(|e| decode_err(&path, e))?;
    let peak = files
        .iter()
        .filter_map(|f| {
            read_vorbis(f).ok()?.into_iter().find_map(|(k, v)| {
                k.eq_ignore_ascii_case("REPLAYGAIN_TRACK_PEAK")
                    .then(|| v.trim().parse::<f64>().ok())
                    .flatten()
            })
        })
        .reduce(f64::max);
    Ok(AlbumGain {
        gain: REFERENCE_LUFS - loudness,
        range,
        peak,
    })
}

/// Measure the album over `files` and write the album values into each.
pub fn remeasure_album(files: &[PathBuf]) -> Result<AlbumGain, TagError> {
    let gain = measure_album(files)?;
    let tags = gain.tags();
    for f in files {
        set_tags(f, &tags)?;
    }
    Ok(gain)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real MCR rip (git-ignored): our album gain over its 14 tracks
    /// must match what cyanrip measured over the same tracks.
    #[test]
    #[ignore = "needs testdata/rips (not in git)"]
    fn matches_cyanrip_on_a_real_album() {
        let dir =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/rips/mcr-three-cheers/disc");
        let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "flac"))
            .collect();
        files.sort();
        let ours = measure_album(&files).unwrap();
        let theirs = read_vorbis(&files[0]).unwrap();
        let get = |k: &str| {
            theirs
                .iter()
                .find(|(key, _)| key == k)
                .map(|(_, v)| v.split_whitespace().next().unwrap().parse::<f64>().unwrap())
                .unwrap()
        };
        let (gain, range, peak) = (
            get("REPLAYGAIN_ALBUM_GAIN"),
            get("REPLAYGAIN_ALBUM_RANGE"),
            get("REPLAYGAIN_ALBUM_PEAK"),
        );
        eprintln!("ours {ours:?}; cyanrip gain {gain} range {range} peak {peak}");
        assert!(
            (ours.gain - gain).abs() <= 0.02,
            "gain {} vs {gain}",
            ours.gain
        );
        // ffmpeg combines album range differently (4.79 vs 5.23 LU on this
        // album); no player uses the range, so only rough agreement is asked.
        assert!(
            (ours.range - range).abs() <= 0.5,
            "range {} vs {range}",
            ours.range
        );
        assert_eq!(ours.peak, Some(peak));
    }
}
