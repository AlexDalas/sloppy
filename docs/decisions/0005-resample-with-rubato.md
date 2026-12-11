# 0005: Convert sample rates with rubato, not rodio

Date: 7 Dec 2026. Status: accepted by the maintainer ("Add rubato").

## Finding

The maintainer heard crackle in the app on a fast-ripped Avenged Sevenfold track that
played clean elsewhere. The files are fine: bit-identical to his older rip
(after the +6 sample offset) and AccurateRip-confirmed. The decoder is fine
too: our Symphonia decode equals ffmpeg's sample for sample.

The fault is in rodio 0.23's mixer. His sound card runs at 48 kHz
(PipeWire), CDs are 44.1 kHz, so rodio converts. `UniformSourceIterator`
builds a new linear-interpolation `SampleRateConverter` at every span
boundary of the source (our chunks of 2048 frames, every 46 ms) and the
restart loses a frame. Measured on the first 10 s of Critical Acclaim:
the output falls 19 frames behind per second, i.e. a discontinuity about 21
times a second. That is the crackle. (Linear interpolation without a
filter also aliases, a smaller quality issue.)

## Decision

- New dependency: `rubato = 5.1.0` (MIT OR Apache-2.0, the standard Rust
  audio resampler), its synchronous FFT resampler.
- `DeviceOutput` reads the opened sink's rate and gives it to
  `GaplessSource::at_rate`. The source converts any track at another rate
  itself, continuously across chunks and gapless joins, so what reaches
  rodio is already at the card's rate and rodio passes it through.
- A format change (rate or channels) flushes the converter and starts a
  new one; same-format gapless joins keep the converter running (tested:
  two-file and one-file versions of the same music give the same 48 kHz
  output).
- Measured after the change: constant 7 ms latency (the filter's delay),
  no drift, output matches an ffmpeg/soxr resample.

## Alternatives considered

- Open the device at 44.1 kHz and let PipeWire/Windows convert: fixes CDs
  on a test PC only when the device accepts the rate; otherwise rodio's
  converter is back.
- Our own windowed-sinc converter: more code of ours to maintain.

Developer tool: `cargo run --release -p sloppy-player --example
output_check -- <file.flac> <reference-48k.s16le>` (see its header).
