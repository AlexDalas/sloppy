//! Retagging a FLAC with cyanrip's real tag set (fixture: 0.1 s tone with the
//! tags cyanrip wrote on the MCR rip, 7 Dec 2026).
#![allow(clippy::unwrap_used)] // test code

use std::path::{Path, PathBuf};

use sloppy_tags::{TagError, read_vorbis, retag_flac, same_audio};

fn copy_fixture(dir: &Path) -> PathBuf {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cyanrip-like.flac");
    let dst = dir.join("01.flac");
    std::fs::copy(src, &dst).unwrap();
    dst
}

fn ours() -> Vec<(String, String)> {
    [
        ("TITLE", "Helena"),
        ("ARTIST", "My Chemical Romance"),
        ("ISRC", "USRE10400656"),
        ("ISRC", "USRE11300593"),
        ("TRACKNUMBER", "1"),
        ("totaltracks", "13"),
    ]
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .to_vec()
}

#[test]
fn replaces_cyanrips_tags_and_keeps_replaygain() {
    let dir = tempfile::tempdir().unwrap();
    let f = copy_fixture(dir.path());
    let before = std::fs::read(&f).unwrap();

    let done = retag_flac(&f, &ours(), "SLCDORG").unwrap();

    let tags = read_vorbis(&f).unwrap();
    let keys: Vec<&str> = tags.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        keys,
        [
            "TITLE",
            "ARTIST",
            "ISRC",
            "ISRC",
            "TRACKNUMBER",
            "TOTALTRACKS",
            "ENCODEDBY",
            "REPLAYGAIN_TRACK_GAIN",
            "REPLAYGAIN_TRACK_RANGE",
            "REPLAYGAIN_TRACK_PEAK",
            "REPLAYGAIN_REFERENCE_LOUDNESS",
            "REPLAYGAIN_ALBUM_GAIN",
            "REPLAYGAIN_ALBUM_RANGE",
            "REPLAYGAIN_ALBUM_PEAK",
        ]
    );
    let get = |k: &str| {
        tags.iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(get("ENCODEDBY"), Some("SLCDORG"));
    assert_eq!(get("REPLAYGAIN_TRACK_GAIN"), Some("-12.80 dB"));
    assert_eq!(get("REPLAYGAIN_ALBUM_PEAK"), Some("1.155157"));
    // cyanrip's own tags are gone, R128 included.
    for gone in [
        "discid",
        "disc_mcn",
        "cddb",
        "R128_TRACK_GAIN",
        "DESCRIPTION",
        "encoder",
    ] {
        assert!(
            done.removed.iter().any(|k| k == gone),
            "{gone} not reported"
        );
        assert!(
            !keys.iter().any(|k| k.eq_ignore_ascii_case(gone)),
            "{gone} still there"
        );
    }
    assert_eq!(done.kept.len(), 7);

    // The audio is untouched and no temporary file is left behind.
    let orig = dir.path().join("orig.flac");
    std::fs::write(&orig, &before).unwrap();
    assert!(same_audio(&orig, &f).unwrap());
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".sloppy-tmp"))
        .collect();
    assert!(leftovers.is_empty());
}

#[test]
fn retagging_twice_gives_the_same_tags() {
    let dir = tempfile::tempdir().unwrap();
    let f = copy_fixture(dir.path());
    retag_flac(&f, &ours(), "SLCDORG").unwrap();
    let first = read_vorbis(&f).unwrap();
    retag_flac(&f, &ours(), "SLCDORG").unwrap();
    assert_eq!(read_vorbis(&f).unwrap(), first);
}

#[test]
fn caller_cannot_override_encodedby_or_replaygain() {
    let dir = tempfile::tempdir().unwrap();
    let f = copy_fixture(dir.path());
    let mut tags = ours();
    tags.push(("ENCODEDBY".into(), "someone else".into()));
    tags.push(("REPLAYGAIN_TRACK_GAIN".into(), "+99 dB".into()));
    retag_flac(&f, &tags, "SLCDORG").unwrap();
    let back = read_vorbis(&f).unwrap();
    let all = |k: &str| {
        back.iter()
            .filter(|(key, _)| key == k)
            .map(|(_, v)| v.as_str())
            .collect::<Vec<_>>()
    };
    assert_eq!(all("ENCODEDBY"), ["SLCDORG"]);
    assert_eq!(all("REPLAYGAIN_TRACK_GAIN"), ["-12.80 dB"]);
}

#[test]
fn bad_input_leaves_the_file_alone() {
    let dir = tempfile::tempdir().unwrap();
    let f = copy_fixture(dir.path());
    let before = std::fs::read(&f).unwrap();

    let bad = vec![("TI=TLE".to_string(), "x".to_string())];
    assert!(matches!(
        retag_flac(&f, &bad, "SLCDORG"),
        Err(TagError::BadKey(_))
    ));
    assert_eq!(std::fs::read(&f).unwrap(), before);

    let not_flac = dir.path().join("notes.flac");
    std::fs::write(&not_flac, b"not audio").unwrap();
    assert!(matches!(
        retag_flac(&not_flac, &ours(), "SLCDORG"),
        Err(TagError::Parse { .. })
    ));
    assert_eq!(std::fs::read(&not_flac).unwrap(), b"not audio");
}

/// The same on a real 13-track rip, when the git-ignored test rips exist.
/// Run with `cargo test -p sloppy-tags -- --ignored`.
#[test]
#[ignore]
fn real_rip_track() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/rips/mcr-three-cheers/disc/01.flac");
    if !src.exists() {
        eprintln!("skipped: {} not found", src.display());
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("01.flac");
    std::fs::copy(&src, &f).unwrap();
    retag_flac(&f, &ours(), "SLCDORG").unwrap();
    assert!(same_audio(&src, &f).unwrap());
    let tags = read_vorbis(&f).unwrap();
    assert!(tags.iter().any(|(k, v)| k == "TITLE" && v == "Helena"));
    if let Ok(status) = std::process::Command::new("flac")
        .args(["-t", "-s"])
        .arg(&f)
        .status()
    {
        assert!(status.success(), "flac -t failed");
    }
}

#[test]
fn same_audio_notices_a_changed_byte() {
    let dir = tempfile::tempdir().unwrap();
    let a = copy_fixture(dir.path());
    let b = dir.path().join("02.flac");
    let mut bytes = std::fs::read(&a).unwrap();
    assert!(same_audio(&a, &a).unwrap());
    let last = bytes.len() - 1;
    bytes[last] ^= 0x01;
    std::fs::write(&b, &bytes).unwrap();
    assert!(!same_audio(&a, &b).unwrap());
    // Tags alone differing is still "same audio".
    retag_flac(&b, &ours(), "SLCDORG").unwrap();
    std::fs::write(&b, std::fs::read(&a).unwrap()).unwrap();
    retag_flac(&b, &ours(), "SLCDORG").unwrap();
    assert!(same_audio(&a, &b).unwrap());
}

#[test]
fn embeds_a_front_cover_and_reads_the_length() {
    let dir = tempfile::tempdir().unwrap();
    let f = copy_fixture(dir.path());
    let png = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tiny.png"))
        .unwrap();
    sloppy_tags::retag_flac_with_cover(&f, &ours(), "SLCDORG", Some(&png)).unwrap();
    assert_eq!(sloppy_tags::front_cover(&f).unwrap(), Some(png.clone()));
    // A second cover replaces the first instead of adding another.
    sloppy_tags::retag_flac_with_cover(&f, &ours(), "SLCDORG", Some(&png)).unwrap();
    assert_eq!(sloppy_tags::front_cover(&f).unwrap(), Some(png));
    // Retagging without a cover keeps the embedded one.
    retag_flac(&f, &ours(), "SLCDORG").unwrap();
    assert!(sloppy_tags::front_cover(&f).unwrap().is_some());
    // 4410 samples at 44.1 kHz.
    assert_eq!(sloppy_tags::duration_ms(&f).unwrap(), 100);

    let not_image = b"definitely not a picture";
    assert!(matches!(
        sloppy_tags::retag_flac_with_cover(&f, &ours(), "SLCDORG", Some(not_image)),
        Err(TagError::BadCover(_))
    ));
}
