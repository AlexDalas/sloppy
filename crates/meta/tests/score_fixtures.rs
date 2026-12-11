//! Release choice on a real MusicBrainz answer (MCR disc, 7 Dec 2026).
#![allow(clippy::unwrap_used)] // test code

use std::path::Path;

use sloppy_meta::mb::DiscIdResponse;
use sloppy_meta::score::{BARCODE_POINTS, COUNTRY_POINTS};
use sloppy_meta::{Choice, DiscFacts, Preferences, choose};

const MCR_DISC: &str = "CcIn7Q4pv122cwPiqQxlcmga9.s-";

fn mcr() -> DiscIdResponse {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/musicbrainz")
        .join(format!("discid-{MCR_DISC}.json"));
    serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()
}

fn disc() -> DiscFacts {
    DiscFacts {
        disc_id: MCR_DISC.into(),
        mcn: Some("0093624861522".into()),
        audio_tracks: 13,
    }
}

#[test]
fn parses_the_live_discid_answer() {
    let r = mcr();
    assert_eq!(r.id.as_deref(), Some(MCR_DISC));
    assert_eq!(r.releases.len(), 5);
    let us = &r.releases[0];
    assert_eq!(us.title, "Three Cheers for Sweet Revenge");
    let m = us.medium_with_disc(MCR_DISC).unwrap();
    assert_eq!(m.track_count, 13);
    assert_eq!(m.tracks[0].title, "Helena");
    assert_eq!(m.tracks[0].recording.isrcs[0], "USRE10400656");
    assert_eq!(us.artist_credit[0].name, "My Chemical Romance");
    assert_eq!(us.label_info[0].catalog_number.as_deref(), Some("48615-2"));
    assert_eq!(us.countries(), vec!["US"]);
}

#[test]
fn the_discs_barcode_beats_the_preferred_country() {
    // The preferred country is AU, but this copy carries the US barcode; the AU
    // release has a different one, so it must not win on country alone.
    const { assert!(BARCODE_POINTS > COUNTRY_POINTS) };
    let r = mcr();
    let prefs = Preferences {
        country: Some("AU".into()),
        ..Preferences::default()
    };
    let choice = choose(&r.releases, &disc(), &prefs);
    let best = choice.best().unwrap();
    assert_ne!(best.release.country.as_deref(), Some("AU"));
    assert_eq!(best.release.barcode.as_deref(), Some("093624861522"));
    // US, GB, XE and a second US entry share the barcode: a genuine tie.
    match choice {
        Choice::Ambiguous(tied) => {
            assert_eq!(tied.len(), 4);
            // Earliest precise date first: the US release of 2004-06-08.
            assert_eq!(tied[0].release.id, "9108adbb-b065-408b-9f59-c1af1f4a241a");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_preferred_country_with_the_barcode_breaks_the_tie() {
    let r = mcr();
    let prefs = Preferences {
        country: Some("GB".into()),
        ..Preferences::default()
    };
    match choose(&r.releases, &disc(), &prefs) {
        Choice::Clear(s) => {
            assert_eq!(s.release.id, "882aeb95-0408-3aba-b2dc-7b6ac1539a3e");
            assert!(s.reasons.contains(&"barcode matches the disc"));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_other_discs_release_wins() {
    // The AU release would lose on the barcode, but the other CD of the
    // set already went to it: this disc follows.
    let r = mcr();
    let au = r
        .releases
        .iter()
        .find(|r| r.country.as_deref() == Some("AU"))
        .unwrap();
    let prefs = Preferences {
        country: Some("GB".into()),
        prefer_releases: vec![au.id.clone()],
    };
    match choose(&r.releases, &disc(), &prefs) {
        Choice::Clear(s) => {
            assert_eq!(s.release.id, au.id);
            assert!(s.reasons.contains(&"another disc of it is already chosen"));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn without_a_barcode_the_country_decides() {
    let r = mcr();
    let no_mcn = DiscFacts {
        mcn: None,
        ..disc()
    };
    let prefs = Preferences {
        country: Some("AU".into()),
        ..Preferences::default()
    };
    match choose(&r.releases, &no_mcn, &prefs) {
        Choice::Clear(s) => assert_eq!(s.release.country.as_deref(), Some("AU")),
        other => panic!("{other:?}"),
    }
}

#[test]
fn no_releases_is_none() {
    assert_eq!(choose(&[], &disc(), &Preferences::default()), Choice::None);
}
