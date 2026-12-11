//! Gapless playback: two tracks cut from one signal at a sample that is not
//! on a FLAC block boundary must play back as exactly the original signal.
#![allow(clippy::unwrap_used)] // test code

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use sloppy_player::stream::{self, CHUNK_SAMPLES, Shared, StreamEvent};
use sloppy_player::{ManualOutput, PlayState, Player, PlayerCommand, PlayerEvent, QueueItem};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn decode_all(name: &str) -> Vec<f32> {
    let mut d = stream::load(&fixture(name), 0).unwrap().decoder;
    std::iter::from_fn(|| d.next()).collect()
}

#[test]
fn two_tracks_join_at_the_exact_sample() {
    let whole = decode_all("gapless-whole.flac");
    assert_eq!(whole.len(), 26_460 * 2);

    let shared = Shared::default();
    shared.play_now(stream::load(&fixture("gapless-1.flac"), 1).unwrap());
    shared.set_next(Some(stream::load(&fixture("gapless-2.flac"), 2).unwrap()));
    let mut played = Vec::new();
    let mut chunk = Vec::new();
    let mut events = shared.take_events();
    while !events.contains(&StreamEvent::Finished(2)) {
        let (channels, rate) = shared.pull(&mut chunk, CHUNK_SAMPLES);
        assert_eq!((channels, rate), (2, 44_100));
        played.extend_from_slice(&chunk);
        events.extend(shared.take_events());
        assert!(played.len() < whole.len() * 2, "never finished");
    }
    assert_eq!(
        events,
        [
            StreamEvent::Started(1),
            StreamEvent::Started(2),
            StreamEvent::Finished(2)
        ]
    );
    // The last chunk is padded with nothing: it ends where the music ends.
    assert_eq!(played.len(), whole.len());
    let first_diff = played.iter().zip(&whole).position(|(a, b)| a != b);
    assert_eq!(
        first_diff, None,
        "samples differ (track 1 is 13,337 frames)"
    );
}

#[test]
fn pause_gives_silence_and_keeps_the_position() {
    let shared = Shared::default();
    shared.play_now(stream::load(&fixture("gapless-1.flac"), 1).unwrap());
    let mut chunk = Vec::new();
    shared.pull(&mut chunk, CHUNK_SAMPLES);
    let pos = shared.position();
    assert_eq!(pos, Duration::from_millis(2048 * 1000 / 44_100));
    shared.set_paused(true);
    shared.pull(&mut chunk, CHUNK_SAMPLES);
    assert!(chunk.iter().all(|s| *s == 0.0));
    assert_eq!(shared.position(), pos);
    shared.set_paused(false);
    shared.seek(Duration::from_millis(100)).unwrap();
    assert_eq!(shared.position(), Duration::from_millis(100));
}

fn item(name: &str, title: &str) -> QueueItem {
    QueueItem {
        path: fixture(name),
        song_id: 0,
        album_id: 0,
        title: title.into(),
        artist: "Test".into(),
        album: "Gapless".into(),
        duration_ms: 302,
    }
}

/// Wait for an event matching `want`, pulling audio meanwhile.
fn wait_for(
    rx: &mpsc::Receiver<PlayerEvent>,
    out: &ManualOutput,
    pull: bool,
    want: impl Fn(&PlayerEvent) -> bool,
) -> PlayerEvent {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        while let Ok(e) = rx.try_recv() {
            if want(&e) {
                return e;
            }
        }
        assert!(Instant::now() < deadline, "event never came");
        if pull && let Some(src) = out.source.lock().unwrap().as_mut() {
            for _ in 0..CHUNK_SAMPLES {
                src.next();
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn the_player_moves_through_the_queue() {
    let out = ManualOutput::default();
    let (tx, rx) = mpsc::channel();
    let player = Player::start(out.clone(), move |e| {
        let _ = tx.send(e);
    })
    .unwrap();
    player.send(PlayerCommand::Play {
        queue: vec![
            item("gapless-1.flac", "One"),
            item("missing.flac", "Gone"),
            item("gapless-2.flac", "Two"),
        ],
        start: 0,
    });
    let playing = |i: usize| move |e: &PlayerEvent| matches!(e, PlayerEvent::Now { state: PlayState::Playing, index: Some(x), .. } if *x == i);
    wait_for(&rx, &out, true, playing(0));
    // Track 2 is missing: a plain-words problem, then track 3.
    let p = wait_for(&rx, &out, true, |e| matches!(e, PlayerEvent::Problem(_)));
    assert!(matches!(p, PlayerEvent::Problem(m) if m.contains("\"Gone\"")));
    wait_for(&rx, &out, true, playing(2));
    wait_for(&rx, &out, true, |e| {
        matches!(
            e,
            PlayerEvent::Now {
                state: PlayState::Stopped,
                ..
            }
        )
    });

    player.send(PlayerCommand::Play {
        queue: vec![item("gapless-1.flac", "One"), item("gapless-2.flac", "Two")],
        start: 1,
    });
    wait_for(&rx, &out, false, playing(1));
    player.send(PlayerCommand::Pause);
    wait_for(&rx, &out, false, |e| {
        matches!(
            e,
            PlayerEvent::Now {
                state: PlayState::Paused,
                ..
            }
        )
    });
    player.send(PlayerCommand::Previous);
    wait_for(&rx, &out, false, playing(0));
}

#[test]
fn converted_to_48k_two_tracks_still_join_seamlessly() {
    // The same music as one file and as two: at 48 kHz the outputs must be
    // the same signal (the converter keeps going across the join).
    let take = |names: &[&str]| -> Vec<f32> {
        let shared = Shared::default();
        shared.play_now(stream::load(&fixture(names[0]), 1).unwrap());
        if let Some(next) = names.get(1) {
            shared.set_next(Some(stream::load(&fixture(next), 2).unwrap()));
        }
        let mut source = stream::GaplessSource::new(shared).at_rate(48_000);
        let out: Vec<f32> = source.by_ref().take(28_000 * 2).collect();
        assert_eq!(rodio::Source::sample_rate(&source).get(), 48_000);
        out
    };
    let whole = take(&["gapless-whole.flac"]);
    let split = take(&["gapless-1.flac", "gapless-2.flac"]);
    let worst = whole
        .iter()
        .zip(&split)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0f32, f32::max);
    assert!(worst < 1e-6, "differs by {worst}");
    assert!(whole.iter().any(|s| s.abs() > 0.01), "silence");
}
