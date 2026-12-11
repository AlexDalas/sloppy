//! Continuous sample-rate conversion to the sound card's rate (rubato).
//!
//! rodio converts too, but restarts its converter at every span boundary and
//! drops a sample each time: on a 48 kHz card a CD crackles about 20 times a
//! second (decision 0005). This converter keeps its state across chunks, so
//! the music is one continuous signal, gapless joins included.

use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Resampler};

/// Input frames per conversion step.
const CHUNK_FRAMES: usize = 1024;

pub struct Converter {
    resampler: Fft<f32>,
    pub channels: u16,
    pub from: u32,
    pub to: u32,
    /// Input samples (interleaved) not converted yet.
    pending: Vec<f32>,
    scratch: Vec<f32>,
    /// Frames taken in and handed out since the start (or the last flush).
    frames_in: u64,
    frames_out: u64,
}

impl Converter {
    /// `None` if rubato refuses the rates (then the audio plays unconverted).
    pub fn new(channels: u16, from: u32, to: u32) -> Option<Self> {
        let resampler = Fft::<f32>::new(
            usize::try_from(from).ok()?,
            usize::try_from(to).ok()?,
            CHUNK_FRAMES,
            usize::from(channels.max(1)),
            FixedSync::Input,
        )
        .ok()?;
        let scratch = vec![0.0; resampler.output_frames_max() * usize::from(channels.max(1))];
        Some(Self {
            resampler,
            channels: channels.max(1),
            from,
            to,
            pending: Vec::new(),
            scratch,
            frames_in: 0,
            frames_out: 0,
        })
    }

    fn ch(&self) -> usize {
        usize::from(self.channels)
    }

    /// Convert `input`; whole output chunks are appended to `out`.
    pub fn push(&mut self, input: &[f32], out: &mut Vec<f32>) {
        self.pending.extend_from_slice(input);
        self.frames_in += (input.len() / self.ch()) as u64;
        loop {
            let need = self.resampler.input_frames_next() * self.ch();
            if self.pending.len() < need {
                return;
            }
            let before = out.len();
            let used = self.step(need, out);
            self.frames_out += ((out.len() - before) / self.ch()) as u64;
            self.pending.drain(..used.min(self.pending.len()));
        }
    }

    /// Convert what is left (padded with silence) and the filter's tail;
    /// the output stops where the input's end lands.
    pub fn flush(&mut self, out: &mut Vec<f32>) {
        let ch = self.ch();
        let total = (self.frames_in * u64::from(self.to)).div_ceil(u64::from(self.from.max(1)))
            + self.resampler.output_delay() as u64;
        let start = out.len();
        let mut made = self.frames_out;
        // A few steps at most; the bound only guards against a stuck resampler.
        for _ in 0..8 {
            if made >= total {
                break;
            }
            let need = self.resampler.input_frames_next() * ch;
            self.pending.resize(need.max(self.pending.len()), 0.0);
            let before = out.len();
            let used = self.step(need, out);
            self.pending.drain(..used.min(self.pending.len()));
            made += ((out.len() - before) / ch) as u64;
        }
        let extra = usize::try_from(made.saturating_sub(total)).unwrap_or(0) * ch;
        out.truncate(out.len().saturating_sub(extra).max(start));
        self.pending.clear();
        self.resampler.reset();
        self.frames_in = 0;
        self.frames_out = 0;
    }

    /// One conversion step over the first `need` pending samples; returns
    /// the input samples used. A failed step gives silence of the right
    /// length rather than stopping the music.
    fn step(&mut self, need: usize, out: &mut Vec<f32>) -> usize {
        let ch = self.ch();
        let frames_in = need / ch;
        let frames_out = self.scratch.len() / ch;
        let result = match (
            InterleavedSlice::new(&self.pending[..need], ch, frames_in),
            InterleavedSlice::new_mut(&mut self.scratch, ch, frames_out),
        ) {
            (Ok(input), Ok(mut output)) => self
                .resampler
                .process_into_buffer(&input, &mut output, None)
                .ok(),
            _ => None,
        };
        match result {
            Some((read, written)) => {
                out.extend_from_slice(&self.scratch[..written * ch]);
                read * ch
            }
            None => {
                let n = self.resampler.output_frames_next() * ch;
                out.resize(out.len() + n, 0.0);
                need
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::cast_precision_loss)]
    use super::*;

    #[test]
    fn a_sine_stays_a_clean_sine_across_chunks() {
        // 1 kHz stereo sine at 44.1 kHz, fed in odd-sized pieces.
        let frames = 44_100;
        let input: Vec<f32> = (0..frames)
            .flat_map(|i| {
                let v = (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 44_100.0).sin() * 0.5;
                [v, v]
            })
            .collect();
        let mut c = Converter::new(2, 44_100, 48_000).unwrap();
        let mut out = Vec::new();
        for piece in input.chunks(2 * 1777) {
            c.push(piece, &mut out);
        }
        c.flush(&mut out);
        let delay = c.resampler.output_delay();
        let got = out.len() / 2 - delay;
        assert!((got as i64 - 48_000).abs() <= 2, "{got} frames");
        // Compare with the ideal 48 kHz sine (skip the filter's edges).
        let mut worst = 0f32;
        for f in 2000..46_000 {
            let want = (2.0 * std::f32::consts::PI * 1000.0 * f as f32 / 48_000.0).sin() * 0.5;
            let l = out[(f + delay) * 2];
            worst = worst.max((l - want).abs());
        }
        assert!(worst < 1e-3, "worst error {worst}");
    }
}
