# 0003: Symphonia is used through rodio, so the decoder is 0.5.5, not 0.6.1

Date: 7 Dec 2026 · Status: **accepted by the maintainer (7 Dec 2026: "0.5.5 is fine")**

PLAN.md's stack pins rodio 0.23 for output and Symphonia 0.6.1 for decoding.
rodio 0.23.0 depends on Symphonia **0.5.5**, and Symphonia 0.6 changed the
decoding API (`AudioBufferRef`/`SampleBuffer` and the codec registry were
reworked).

**What M4 does:** the player decodes FLAC with rodio's built-in Symphonia
decoder (`rodio::Decoder`, gapless on, seekable), so the decoding code is
Symphonia 0.5.5. The player feeds one endless rodio `Source`
(`crates/player/src/stream.rs`) that switches from one track's decoder to the
next at the exact sample. The test `two_tracks_join_at_the_exact_sample`
checks this: one signal is cut at frame 13,337, which is not on a FLAC block
boundary, and the two halves play back identical to the whole.

**Why not call Symphonia 0.6.1 directly:** that means two Symphonia versions
in the build and about 150 lines of our own decode, resample and seek code,
for no gain on FLAC. rodio's decoder already does accurate seeking.

**Alternative, if the maintainer prefers the pinned version:** decode with Symphonia
0.6.1 ourselves and hand rodio plain samples. It is only needed if a later
milestone needs a 0.6-only feature.

The unused `symphonia = "=0.6.1"` line has been removed from the root `Cargo.toml`.
