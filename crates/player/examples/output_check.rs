//! Developer tool: run a FLAC through the player's stream and rodio's
//! conversion to the sound card's rate (as the speakers get it), then count
//! clicks: jumps (second difference) bigger than any in a clean reference
//! resample of the same file (48 kHz, 16-bit LE stereo, e.g. from ffmpeg).
//!
//! cargo run --release -p sloppy-player --example output_check -- <file.flac> <reference-48k.s16le>
//!
//! OLD=1 skips our converter (rodio converts, as before decision 0005);
//! DUMP=<path> writes the output as 32-bit float stereo.

use sloppy_player::stream::{GaplessSource, Shared, load};

fn jumps(x: &[f32], channels: usize) -> Vec<f32> {
    let mut out = vec![0.0; x.len()];
    for i in 2 * channels..x.len() {
        out[i] = (x[i] - 2.0 * x[i - channels] + x[i - 2 * channels]).abs();
    }
    out
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [flac, reference] = args.as_slice() else {
        anyhow::bail!("usage: output_check <file.flac> <reference-48k.s16le>");
    };
    let shared = Shared::default();
    shared.play_now(load(std::path::Path::new(flac), 1)?);
    let rate = std::num::NonZero::new(48_000).unwrap_or(std::num::NonZero::<u32>::MIN);
    let two = std::num::NonZero::new(2).unwrap_or(std::num::NonZero::<u16>::MIN);
    let source = if std::env::var_os("OLD").is_some() {
        GaplessSource::new(shared.clone())
    } else {
        GaplessSource::new(shared.clone()).at_rate(48_000)
    };
    let converted = rodio::source::UniformSourceIterator::new(source, two, rate);
    // The first 60 s.
    let ours: Vec<f32> = converted.take(48_000 * 2 * 60).collect();
    if let Ok(dump) = std::env::var("DUMP") {
        let raw: Vec<u8> = ours.iter().flat_map(|x| x.to_le_bytes()).collect();
        std::fs::write(dump, raw)?;
    }
    let bytes = std::fs::read(reference)?;
    let clean: Vec<f32> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .take(ours.len())
        .map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0)
        .collect();
    let limit = jumps(&clean, 2).into_iter().fold(0.0f32, f32::max);
    let ours_j = jumps(&ours, 2);
    let clicks: Vec<usize> = (0..ours_j.len()).filter(|&i| ours_j[i] > limit).collect();
    println!("largest jump in the clean resample: {limit:.3}");
    println!(
        "player output, 60 s: {} samples jump further (clicks), largest {:.3}",
        clicks.len(),
        ours_j.iter().fold(0.0f32, |a, b| a.max(*b))
    );
    // Error against the clean resample, by distance (in output frames) from
    // the seams where rodio restarts its converter (every 2048 input frames).
    let seam = 2048.0 * 48_000.0 / 44_100.0;
    let mut sum = [0f64; 12];
    let mut count = [0usize; 12];
    for f in 0..ours.len() / 2 {
        let pos = f as f64 / seam;
        let dist = ((pos - pos.round()).abs() * seam) as usize;
        let bin = dist.min(11);
        for c in 0..2 {
            let e = f64::from(ours[f * 2 + c] - clean[f * 2 + c]);
            sum[bin] += e * e;
            count[bin] += 1;
        }
    }
    for b in 0..12 {
        let rms = (sum[b] / count[b].max(1) as f64).sqrt();
        let label = if b == 11 {
            "11+".to_string()
        } else {
            b.to_string()
        };
        println!("frames from a seam {label:>3}: error rms {rms:.4}");
    }
    let shown: Vec<String> = clicks
        .iter()
        .take(8)
        .map(|i| format!("{:.3}s", (*i / 2) as f64 / 48_000.0))
        .collect();
    println!("first at: {}", shown.join(", "));
    Ok(())
}
