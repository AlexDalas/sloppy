//! The whole chain on a fake network with real recorded answers:
//! identify → plan → cover and lyrics → tag → move.
#![allow(clippy::unwrap_used)] // test code

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use sloppy_art::{ArtOptions, Source};
use sloppy_core::pipeline::{self, ExtrasOptions, FinishOptions, PipelineError, RipFiles};
use sloppy_meta::MusicBrainz;
use sloppy_meta::naming::NamingOptions;
use sloppy_meta::picard::TagOptions;
use sloppy_meta::score::Preferences;
use sloppy_net::{Client, Request, Response, Transport, TransportError};

/// (URL prefix, status, body).
type Route = (String, u16, Vec<u8>);

#[derive(Clone, Default)]
struct Routes {
    routes: Arc<Mutex<Vec<Route>>>,
}

impl Routes {
    fn add(&self, prefix: &str, body: Vec<u8>) {
        self.routes
            .lock()
            .unwrap()
            .push((prefix.to_string(), 200, body));
    }
}

impl Transport for Routes {
    async fn get(&self, req: Request) -> Result<Response, TransportError> {
        let routes = self.routes.lock().unwrap();
        let (status, body) = routes
            .iter()
            .find(|(p, _, _)| req.url.starts_with(p.as_str()))
            .map(|(_, s, b)| (*s, b.clone()))
            .unwrap_or((404, Vec::new()));
        Ok(Response {
            status,
            headers: vec![],
            body,
        })
    }
}

fn repo(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(rel)
}

fn read(rel: &str) -> Vec<u8> {
    std::fs::read(repo(rel)).unwrap()
}

fn jpeg() -> Vec<u8> {
    let img = image::RgbImage::from_pixel(1200, 1200, image::Rgb([10, 10, 10]));
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
    out.into_inner()
}

fn network() -> Routes {
    let net = Routes::default();
    net.add(
        "https://musicbrainz.org/ws/2/discid/CcIn7Q4pv122cwPiqQxlcmga9.s-?",
        read("meta/tests/fixtures/musicbrainz/discid-CcIn7Q4pv122cwPiqQxlcmga9.s-.json"),
    );
    net.add(
        "https://musicbrainz.org/ws/2/release/9108adbb-b065-408b-9f59-c1af1f4a241a?",
        read("meta/tests/fixtures/musicbrainz/release-9108adbb-b065-408b-9f59-c1af1f4a241a.json"),
    );
    net.add(
        "https://itunes.apple.com/lookup?upc=093624861522",
        read("art/tests/fixtures/itunes-upc-093624861522.json"),
    );
    net.add("https://is1-ssl.mzstatic.com/", jpeg());
    net.add(
        "https://lrclib.net/api/get?track_name=Helena&",
        read("lyrics/tests/fixtures/get-helena.json"),
    );
    net
}

/// A cyanrip folder for the MCR disc with two (tiny) tracks.
fn staging(music: &Path) -> PathBuf {
    let disc = music.join(".sloppy-staging/rip-1/disc");
    std::fs::create_dir_all(&disc).unwrap();
    for n in [1, 2] {
        std::fs::copy(
            repo("tags/tests/fixtures/cyanrip-like.flac"),
            disc.join(format!("{n:02}.flac")),
        )
        .unwrap();
    }
    std::fs::copy(
        repo("rip/tests/fixtures/log/linux-sr0-bp60nb10-verified.log"),
        disc.join("rip.log"),
    )
    .unwrap();
    std::fs::write(
        disc.join("rip.cue"),
        "TITLE \"Unknown disc\"\nFILE \"01.flac\" WAVE\n  TRACK 01 AUDIO\n    TITLE \"Unknown track\"\n    INDEX 01 00:00:00\n",
    )
    .unwrap();
    disc
}

fn finish_opts() -> FinishOptions {
    FinishOptions {
        encoded_by: "SLCDORG".into(),
        embed_cover: true,
        save_cover_file: true,
        embed_lyrics: true,
        save_lrc: true,
        prefer_synced: true,
    }
}

#[tokio::test(start_paused = true)]
async fn rip_folder_to_finished_album() {
    let music = tempfile::tempdir().unwrap();
    let disc_dir = staging(music.path());
    let log = sloppy_rip::parse::parse_report(
        &std::fs::read_to_string(disc_dir.join("rip.log")).unwrap(),
    );
    let client = Client::new(network());
    let mb = MusicBrainz::new(client.clone());

    let album = pipeline::identify(&mb, &log.disc, &Preferences::default(), None)
        .await
        .unwrap();
    assert_eq!(album.release.id, "9108adbb-b065-408b-9f59-c1af1f4a241a");
    assert!(!album.clear, "four US/GB/XE releases share the barcode");
    assert_eq!(album.candidates.len(), 5);

    let files = pipeline::staged_tracks(&disc_dir).unwrap();
    let plan = pipeline::plan_album(
        &album,
        &files,
        &TagOptions::default(),
        &NamingOptions::default(),
    )
    .unwrap();
    assert_eq!(
        plan.tracks[1].dest,
        PathBuf::from(
            "My Chemical Romance/Three Cheers for Sweet Revenge/02 - Give ’Em Hell, Kid.flac"
        )
    );
    assert!(plan.conflicts(music.path()).is_empty());

    let mut extras = pipeline::fetch_extras(
        &client,
        &plan,
        &ExtrasOptions {
            cover: true,
            art: ArtOptions::default(),
            lyrics: true,
        },
    )
    .await;
    assert_eq!(extras.cover.as_ref().unwrap().source, Source::Apple);
    // Unsynced lyrics for track 2 go beside it as a `.txt`.
    extras
        .lyrics
        .insert(2, sloppy_lyrics::Lyrics::Plain("First test line".into()));

    let rip = RipFiles {
        log: Some(disc_dir.join("rip.log")),
        cue: Some(disc_dir.join("rip.cue")),
        staging_dir: Some(disc_dir.clone()),
    };
    let done = pipeline::finish(music.path(), &plan, &extras, &rip, &finish_opts()).unwrap();
    assert_eq!(done.lyrics_synced, 1, "only Helena is on the fake LRCLIB");
    assert!(done.cover);

    let album_dir = music
        .path()
        .join("My Chemical Romance/Three Cheers for Sweet Revenge");
    let mut names: Vec<String> = std::fs::read_dir(&album_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "01 - Helena.flac",
            "01 - Helena.lrc",
            "02 - Give ’Em Hell, Kid.flac",
            "02 - Give ’Em Hell, Kid.txt",
            "cover.jpg",
            "rip.cue",
            "rip.log",
        ]
    );
    let tags = sloppy_tags::read_vorbis(&album_dir.join("01 - Helena.flac")).unwrap();
    let get = |k: &str| {
        tags.iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(get("TITLE"), Some("Helena"));
    assert_eq!(get("ENCODEDBY"), Some("SLCDORG"));
    assert_eq!(get("REPLAYGAIN_TRACK_GAIN"), Some("-12.80 dB"));
    assert!(
        get("LYRICS")
            .unwrap()
            .starts_with("[00:02.05] First test line")
    );
    assert!(
        sloppy_tags::front_cover(&album_dir.join("02 - Give ’Em Hell, Kid.flac"))
            .unwrap()
            .is_some()
    );
    let cue = std::fs::read_to_string(album_dir.join("rip.cue")).unwrap();
    assert!(cue.contains("FILE \"01 - Helena.flac\" WAVE"), "{cue}");
    // Staging is gone, up to (not including) the music folder.
    assert!(!music.path().join(".sloppy-staging").exists());
    assert!(music.path().exists());

    // Filing the same disc again stops before touching anything.
    let disc_dir = staging(music.path());
    let files = pipeline::staged_tracks(&disc_dir).unwrap();
    let plan = pipeline::plan_album(
        &album,
        &files,
        &TagOptions::default(),
        &NamingOptions::default(),
    )
    .unwrap();
    assert_eq!(plan.conflicts(music.path()).len(), 2);
    let rip = RipFiles {
        staging_dir: Some(disc_dir.clone()),
        ..RipFiles::default()
    };
    let err = pipeline::finish(
        music.path(),
        &plan,
        &pipeline::Extras::default(),
        &rip,
        &finish_opts(),
    )
    .unwrap_err();
    assert!(matches!(err, PipelineError::Move(_)), "{err:?}");
    assert!(disc_dir.join("01.flac").exists());
}

#[tokio::test(start_paused = true)]
async fn unknown_disc_and_offline_extras() {
    let net = Routes::default(); // every request is a 404
    let client = Client::new(net);
    let mb = MusicBrainz::new(client.clone());
    let log = sloppy_rip::parse::parse_report(
        &String::from_utf8(read(
            "rip/tests/fixtures/log/linux-sr0-bp60nb10-verified.log",
        ))
        .unwrap(),
    );
    let err = pipeline::identify(&mb, &log.disc, &Preferences::default(), None)
        .await
        .unwrap_err();
    assert!(matches!(err, PipelineError::NotFound { .. }), "{err}");
}

#[tokio::test(start_paused = true)]
async fn the_discs_own_isrc_is_kept_when_musicbrainz_has_none() {
    let music = tempfile::tempdir().unwrap();
    let disc_dir = staging(music.path());
    let log = sloppy_rip::parse::parse_report(
        &std::fs::read_to_string(disc_dir.join("rip.log")).unwrap(),
    );
    let mb = MusicBrainz::new(Client::new(network()));
    let mut album = pipeline::identify(&mb, &log.disc, &Preferences::default(), None)
        .await
        .unwrap();
    for m in &mut album.release.media {
        for t in &mut m.tracks {
            if t.position == 2 {
                t.recording.isrcs.clear();
            }
        }
    }
    let files = pipeline::staged_tracks(&disc_dir).unwrap();
    let plan = pipeline::plan_album(
        &album,
        &files,
        &TagOptions::default(),
        &NamingOptions::default(),
    )
    .unwrap();
    // Track 1: MusicBrainz's three ISRCs. Track 2: the one cyanrip read.
    assert_eq!(plan.track(1).unwrap().tags.get("ISRC").len(), 3);
    assert_eq!(plan.track(2).unwrap().tags.get("ISRC"), ["USRE10400656"]);
}

/// Without "prefer synced" (and lyrics not in the file), synced lyrics go
/// beside the song as plain text; a sidecar left in staging by an earlier,
/// failed attempt does not stop the album being filed.
#[tokio::test(start_paused = true)]
async fn synced_lyrics_are_kept_as_plain_text_and_retries_go_through() {
    let music = tempfile::tempdir().unwrap();
    let disc_dir = staging(music.path());
    let log = sloppy_rip::parse::parse_report(
        &std::fs::read_to_string(disc_dir.join("rip.log")).unwrap(),
    );
    let client = Client::new(network());
    let mb = MusicBrainz::new(client.clone());
    let album = pipeline::identify(&mb, &log.disc, &Preferences::default(), None)
        .await
        .unwrap();
    let files = pipeline::staged_tracks(&disc_dir).unwrap();
    let plan = pipeline::plan_album(
        &album,
        &files,
        &TagOptions::default(),
        &NamingOptions::default(),
    )
    .unwrap();
    let mut extras = pipeline::Extras::default();
    extras.lyrics.insert(
        1,
        sloppy_lyrics::Lyrics::Synced(
            "[00:02.05] First test line\n[00:05.00] Second test line".into(),
        ),
    );
    // Left by an earlier attempt that failed later on.
    std::fs::write(disc_dir.join("01.txt"), "stale").unwrap();
    let opts = FinishOptions {
        embed_lyrics: false,
        prefer_synced: false,
        ..finish_opts()
    };
    let rip = RipFiles {
        staging_dir: Some(disc_dir.clone()),
        ..RipFiles::default()
    };
    let done = pipeline::finish(music.path(), &plan, &extras, &rip, &opts).unwrap();
    assert_eq!(done.lyrics_synced, 1);
    let album_dir = music
        .path()
        .join("My Chemical Romance/Three Cheers for Sweet Revenge");
    assert!(!album_dir.join("01 - Helena.lrc").exists());
    let txt = std::fs::read_to_string(album_dir.join("01 - Helena.txt")).unwrap();
    assert!(txt.starts_with("First test line"), "{txt}");
    assert!(!txt.contains('['), "{txt}");
}

/// A FLAC copy of `fixture` (in core's tests/fixtures) at `path`, tagged.
fn tone(fixture: &str, path: &Path, tags: &[(&str, &str)]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(fixture),
        path,
    )
    .unwrap();
    let tags: Vec<(String, String)> = tags
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    sloppy_tags::retag_flac(path, &tags, "SLCDORG").unwrap();
}

fn tag(path: &Path, key: &str) -> Option<String> {
    sloppy_tags::read_vorbis(path)
        .unwrap()
        .into_iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
}

/// Each disc of a double album was measured on its own; once both are in
/// the music folder the album gain covers both (decided 8 Dec 2026).
#[test]
fn album_gain_is_measured_over_every_disc() {
    let dir = tempfile::tempdir().unwrap();
    let music = dir.path();
    let root = Path::new("Band/Album");
    let d1 = music.join(root).join("Disc 01/01 - Loud.flac");
    let d2 = music.join(root).join("Disc 02/01 - Quiet.flac");
    let other = music.join(root).join("Disc 01/02 - Other release.flac");
    let disc = |n| {
        vec![
            ("MUSICBRAINZ_ALBUMID", "set"),
            ("DISCNUMBER", n),
            ("REPLAYGAIN_TRACK_PEAK", "0.5"),
        ]
    };
    tone("tone-loud.flac", &d1, &disc("1"));
    tone("tone-quiet.flac", &d2, &disc("2"));
    tone(
        "tone-loud.flac",
        &other,
        &[("MUSICBRAINZ_ALBUMID", "elsewhere"), ("DISCNUMBER", "1")],
    );
    let alone = |f: &Path| {
        sloppy_tags::replaygain::measure_album(&[f.to_path_buf()])
            .unwrap()
            .gain
    };
    let together = sloppy_tags::replaygain::measure_album(&[d1.clone(), d2.clone()])
        .unwrap()
        .gain;
    assert!((alone(&d1) - together).abs() > 1.0, "the discs differ");

    // One disc alone: nothing to do.
    assert_eq!(
        pipeline::regain_set(music, root, "missing").unwrap(),
        0,
        "no files of that release"
    );
    assert_eq!(pipeline::regain_set(music, root, "set").unwrap(), 2);
    let want = format!("{together:.2} dB");
    assert_eq!(tag(&d1, "REPLAYGAIN_ALBUM_GAIN"), Some(want.clone()));
    assert_eq!(tag(&d2, "REPLAYGAIN_ALBUM_GAIN"), Some(want));
    assert_eq!(tag(&other, "REPLAYGAIN_ALBUM_GAIN"), None, "not that album");
    // Never the whole music folder.
    assert!(pipeline::set_files(music, Path::new(""), "set").is_empty());
}

/// The folder above `Disc 01` / `Disc 02`, whatever the naming.
#[test]
fn album_root_of_a_double_album() {
    use sloppy_meta::naming::{MultiDisc, Template};
    use sloppy_meta::picard::Tags;
    let mut tags = Tags::default();
    for (k, v) in [
        ("ALBUMARTIST", "Drowning Pool"),
        ("ARTIST", "Drowning Pool"),
        ("ALBUM", "Sinner"),
        ("TITLE", "Bodies"),
        ("TRACKNUMBER", "1"),
        ("DISCNUMBER", "2"),
    ] {
        tags.push(k, v);
    }
    let opts = NamingOptions::default();
    let t = Template::parse(&opts.template).unwrap();
    assert_eq!(
        pipeline::dest_path(&t, &tags, 2, &opts),
        PathBuf::from("Drowning Pool/Sinner/Disc 02/01 - Bodies.flac")
    );
    assert_eq!(
        pipeline::album_root(&t, &tags, 2, &opts),
        PathBuf::from("Drowning Pool/Sinner")
    );
    assert_eq!(
        pipeline::album_root(&t, &tags, 1, &opts),
        PathBuf::from("Drowning Pool/Sinner")
    );
    let prefix = NamingOptions {
        multi_disc: MultiDisc::Prefix,
        ..NamingOptions::default()
    };
    assert_eq!(
        pipeline::album_root(&t, &tags, 2, &prefix),
        PathBuf::from("Drowning Pool/Sinner")
    );
}
