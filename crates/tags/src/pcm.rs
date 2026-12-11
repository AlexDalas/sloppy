//! A ripped CD track's audio as AccurateRip sums it, for measuring a
//! drive's read offset.

use std::fs::File;
use std::path::Path;

use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{CODEC_TYPE_NULL, DecoderOptions};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

use crate::TagError;

fn decode_err(path: &Path, e: impl std::fmt::Display) -> TagError {
    TagError::Parse {
        path: path.to_path_buf(),
        message: e.to_string(),
    }
}

/// Every stereo sample of a 16-bit stereo FLAC as one 32-bit word: the
/// left sample in the low half, the right in the high half.
pub fn cd_frames(path: &Path) -> Result<Vec<u32>, TagError> {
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
    let params = &track.codec_params;
    if params.channels.map(|c| c.count()) != Some(2) || params.bits_per_sample != Some(16) {
        return Err(decode_err(path, "not 16-bit stereo CD audio"));
    }
    let track_id = track.id;
    let mut decoder = symphonia::default::get_codecs()
        .make(params, &DecoderOptions::default())
        .map_err(|e| decode_err(path, e))?;
    let mut out = Vec::new();
    let mut buf: Option<SampleBuffer<i16>> = None;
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
        out.extend(
            b.samples()
                .as_chunks::<2>()
                .0
                .iter()
                .map(|[l, r]| u32::from(l.cast_unsigned()) | (u32::from(r.cast_unsigned()) << 16)),
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_cyanrip_flac() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/tests/fixtures/tone-quiet.flac");
        let frames = cd_frames(&path).unwrap();
        assert!(!frames.is_empty());
        assert!(frames.iter().any(|f| *f != 0));
    }
}
