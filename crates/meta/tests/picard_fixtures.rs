//! Picard-compatible tags from real MusicBrainz releases (fetched 7 Dec 2026).
#![allow(clippy::unwrap_used)] // test code

use std::path::Path;

use sloppy_meta::{Release, TagOptions, album_tags};

fn release(mbid: &str) -> Release {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/musicbrainz")
        .join(format!("release-{mbid}.json"));
    serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()
}

const MCR: &str = "9108adbb-b065-408b-9f59-c1af1f4a241a";
const MCR_DISC: &str = "CcIn7Q4pv122cwPiqQxlcmga9.s-";

#[test]
fn mcr_track_one_has_exactly_the_picard_tags() {
    let tracks = album_tags(&release(MCR), 1, &[MCR_DISC], &TagOptions::default()).unwrap();
    assert_eq!(tracks.len(), 13);
    let t = &tracks[0];
    assert_eq!(t.position, 1);
    let mut got: Vec<(String, String)> = t.tags.0.clone();
    got.sort();
    let mut want: Vec<(String, String)> = [
        ("ALBUM", "Three Cheers for Sweet Revenge"),
        ("ALBUMARTIST", "My Chemical Romance"),
        ("ALBUMARTISTS", "My Chemical Romance"),
        ("ALBUMARTISTSORT", "My Chemical Romance"),
        ("ARTIST", "My Chemical Romance"),
        ("ARTISTS", "My Chemical Romance"),
        ("ARTISTSORT", "My Chemical Romance"),
        ("ASIN", "B00025ETIW"),
        ("BARCODE", "093624861522"),
        ("CATALOGNUMBER", "48615-2"),
        ("DATE", "2004-06-08"),
        ("DISCNUMBER", "1"),
        ("DISCTOTAL", "1"),
        ("ENGINEER", "Eric Miller"),
        // rock 4+3 = 7 votes beats pop punk 1+5 = 6 (85% < 90%).
        ("GENRE", "Rock"),
        ("ISRC", "USRE10400656"),
        ("ISRC", "USRE11300593"),
        ("ISRC", "USRE11600521"),
        ("LABEL", "Reprise Records"),
        ("MEDIA", "CD"),
        (
            "MUSICBRAINZ_ALBUMARTISTID",
            "c07f0676-9143-4217-8a9f-4c26bd636f13",
        ),
        ("MUSICBRAINZ_ALBUMID", MCR),
        (
            "MUSICBRAINZ_ARTISTID",
            "c07f0676-9143-4217-8a9f-4c26bd636f13",
        ),
        ("MUSICBRAINZ_DISCID", MCR_DISC),
        (
            "MUSICBRAINZ_RELEASEGROUPID",
            "1d563513-87dc-308f-8bac-418fab4054cf",
        ),
        (
            "MUSICBRAINZ_RELEASETRACKID",
            "36a6e17e-e703-386e-97ce-425e0b401cea",
        ),
        (
            "MUSICBRAINZ_TRACKID",
            "c9bc8da1-94ee-4a08-a7cb-ae3000fc721a",
        ),
        ("ORIGINALDATE", "2004-01-08"),
        ("ORIGINALYEAR", "2004"),
        ("PERFORMER", "Howard Benson (Hammond organ)"),
        ("RELEASECOUNTRY", "US"),
        ("RELEASESTATUS", "official"),
        ("RELEASETYPE", "album"),
        ("SCRIPT", "Latn"),
        ("TITLE", "Helena"),
        ("TOTALDISCS", "1"),
        ("TOTALTRACKS", "13"),
        ("TRACKNUMBER", "1"),
        ("TRACKTOTAL", "13"),
    ]
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .to_vec();
    want.sort();
    assert_eq!(got, want);
}

#[test]
fn genres_can_be_switched_off() {
    let opts = TagOptions {
        genres: false,
        ..TagOptions::default()
    };
    let tracks = album_tags(&release(MCR), 1, &[MCR_DISC], &opts).unwrap();
    assert!(tracks.iter().all(|t| t.tags.get("GENRE").is_empty()));
}

#[test]
fn disc_id_only_when_the_disc_was_looked_up() {
    let tracks = album_tags(&release(MCR), 1, &[], &TagOptions::default()).unwrap();
    assert!(tracks[0].tags.get("MUSICBRAINZ_DISCID").is_empty());
}

#[test]
fn missing_medium_is_an_error() {
    assert!(album_tags(&release(MCR), 2, &[], &TagOptions::default()).is_err());
}

/// Every test album: one tag set per track, the basics present and sane.
#[test]
fn all_five_test_albums() {
    let cases = [
        (MCR, 13, "My Chemical Romance"),
        ("bd797f26-ddc1-43ae-8950-1757e28753cb", 11, "R.E.M."),
        (
            "cbb007ac-5f98-372d-a1cb-dc9da94a733e",
            10,
            "Avenged Sevenfold",
        ),
        (
            "4c2cf16f-07a0-47e7-ad9c-d1adbba0b7f3",
            9,
            "Bring Me the Horizon",
        ),
        ("fc8ec1b0-3e18-48cd-a4b4-e761310ad8fb", 16, "*NSYNC"),
    ];
    for (mbid, n, artist) in cases {
        let r = release(mbid);
        let tracks = album_tags(&r, 1, &[], &TagOptions::default()).unwrap();
        assert_eq!(tracks.len(), n, "{mbid}");
        for (i, t) in tracks.iter().enumerate() {
            let tags = &t.tags;
            assert_eq!(
                tags.first("TRACKNUMBER"),
                Some((i + 1).to_string().as_str())
            );
            assert_eq!(tags.first("TOTALTRACKS"), Some(n.to_string().as_str()));
            assert_eq!(tags.first("ALBUMARTIST"), Some(artist), "{mbid}");
            assert_eq!(tags.first("ALBUM"), Some(r.title.as_str()));
            assert!(tags.first("TITLE").is_some_and(|s| !s.is_empty()));
            assert_eq!(tags.get("MUSICBRAINZ_TRACKID").len(), 1);
            assert!(
                tags.get("GENRE").len() <= 3,
                "{mbid}: {:?}",
                tags.get("GENRE")
            );
            // Every key is a valid Vorbis field name: printable ASCII, no '='.
            for (k, v) in tags.iter() {
                assert!(
                    k.bytes().all(|b| (0x20..=0x7d).contains(&b) && b != b'='),
                    "{k}"
                );
                assert!(!v.is_empty(), "{mbid}: empty {k}");
            }
        }
    }
}

/// Prints every album's tags for a human look: `cargo test -p sloppy-meta
/// --test picard_fixtures -- --ignored --nocapture`.
#[test]
#[ignore]
fn print_all() {
    for mbid in [
        MCR,
        "bd797f26-ddc1-43ae-8950-1757e28753cb",
        "cbb007ac-5f98-372d-a1cb-dc9da94a733e",
        "4c2cf16f-07a0-47e7-ad9c-d1adbba0b7f3",
        "fc8ec1b0-3e18-48cd-a4b4-e761310ad8fb",
    ] {
        let tracks = album_tags(&release(mbid), 1, &[], &TagOptions::default()).unwrap();
        println!("== {mbid}");
        for (k, v) in tracks[0].tags.iter() {
            println!("  {k}={v}");
        }
        for t in &tracks {
            println!(
                "  #{} {:?} {:?}",
                t.position,
                t.tags.first("TITLE"),
                t.tags.get("GENRE")
            );
        }
    }
}

#[test]
fn featured_artists_join_like_picard() {
    let r = release("fc8ec1b0-3e18-48cd-a4b4-e761310ad8fb");
    let tracks = album_tags(&r, 1, &[], &TagOptions::default()).unwrap();
    let t2 = &tracks[1].tags;
    assert_eq!(t2.get("ARTIST"), vec!["*NSYNC feat. Nelly"]);
    assert_eq!(t2.get("ARTISTSORT"), vec!["NSYNC feat. Nelly"]);
    assert_eq!(t2.get("ARTISTS"), vec!["*NSYNC", "Nelly"]);
    assert_eq!(t2.get("MUSICBRAINZ_ARTISTID").len(), 2);
    let t12 = &tracks[11].tags;
    assert_eq!(t12.get("ARTIST"), vec!["*NSYNC & Gloria Estefan"]);
    assert_eq!(t12.get("ARTISTSORT"), vec!["NSYNC & Estefan, Gloria"]);
    // The album artist stays the release's.
    assert_eq!(t12.get("ALBUMARTIST"), vec!["*NSYNC"]);
    // CD + DVD release: two discs, this CD is disc 1 with format CD.
    assert_eq!(t12.get("TOTALDISCS"), vec!["2"]);
    assert_eq!(t12.get("MEDIA"), vec!["CD"]);
    assert_eq!(t12.get("RELEASETYPE"), vec!["album", "compilation"]);
}
