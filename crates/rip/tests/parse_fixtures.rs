//! Parser tests against recorded and synthetic cyanrip output.
#![allow(clippy::unwrap_used)] // test code

use std::path::{Path, PathBuf};

use sloppy_rip::parse::parse_report;
use sloppy_rip::{ArVersion, DiscAccurateRip, Verification};

fn fixture(rel: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(rel);
    std::fs::read_to_string(p).unwrap()
}

#[test]
fn real_info_output_from_all_four_discs() {
    // (file, disc ID, tracks, drive model start)
    let cases = [
        (
            "info/linux-sr0-info.txt",
            "naFjEJrYG4k_zDlyfWrdk8LZO2U-",
            20,
            "HL-DT-ST BD-RE BP60NB10",
        ),
        (
            "info/linux-sr2-info.txt",
            "MPhWXYM03Ja6EnKkIBreI1IRUj4-",
            21,
            "HL-DT-ST BD-RE BP60NB10",
        ),
        (
            "info/linux-sr3-info.txt",
            "t5twmmx9Arj2gMm._t3QBUtmuj8-",
            20,
            "HL-DT-ST DVDRAM GP60NB50",
        ),
        (
            "info/linux-sr4-info.txt",
            "N_3JuF9ZgfDvHLUUyiPosRsG7VM-",
            15,
            "HL-DT-ST DVDRAM GP65NB60",
        ),
    ];
    for (file, id, n, model) in cases {
        let log = parse_report(&fixture(file));
        let d = &log.disc;
        assert_eq!(d.disc_id.as_deref(), Some(id), "{file}");
        assert_eq!(d.tracks.len(), n, "{file}");
        assert_eq!(d.disc_tracks, Some(n as u32), "{file}");
        assert!(
            d.device_model.as_deref().unwrap().starts_with(model),
            "{file}"
        );
        assert_eq!(d.accuraterip, DiscAccurateRip::NotFound, "{file}");
        assert_eq!(
            d.cyanrip_version.as_deref(),
            Some("cyanrip 0.9.3 (523e132)")
        );
        assert_eq!(d.offset, Some(0));
        assert!(log.problems.is_empty(), "{file}: {:?}", log.problems);
        // Track numbers run 1..=n and LSNs are contiguous.
        for (i, t) in d.tracks.iter().enumerate() {
            assert_eq!(t.number, i as u32 + 1);
            assert_eq!(t.verification, Verification::Unknown);
            assert!(t.isrc.is_none(), "all-zero ISRC must be dropped");
            if i > 0 {
                assert_eq!(t.start_lsn, d.tracks[i - 1].end_lsn.map(|e| e + 1));
            }
        }
        assert!(d.musicbrainz_url.as_deref().unwrap().contains(id));
    }
}

#[test]
fn real_info_track_details() {
    let d = parse_report(&fixture("info/linux-sr0-info.txt")).disc;
    let t1 = &d.tracks[0];
    assert_eq!(t1.samples, Some(11_531_856));
    assert_eq!(t1.duration_ms(), Some(261_493)); // 4:21.493, not cyanrip's ".240"
    assert_eq!(t1.frames, Some(19_612));
    assert_eq!(t1.pregap_lsn, Some(0));
    assert_eq!((t1.start_lsn, t1.end_lsn), (Some(1), Some(19_612)));
    assert_eq!(d.tracks[1].pregap_lsn, None);
    assert_eq!(
        t1.files,
        vec![PathBuf::from(
            "Unknown disc (NAFJ) [FLAC]/01 - Unknown track.flac"
        )]
    );
    assert_eq!(d.cddb_id.as_deref(), Some("01117314"));
}

#[test]
fn synthetic_log_verified_partly_and_mismatch() {
    let log = parse_report(&fixture("log/synthetic-verified-and-mismatch.log"));
    let d = &log.disc;
    assert_eq!(d.accuraterip, DiscAccurateRip::Found);
    assert_eq!(d.offset, Some(6));
    assert_eq!(d.mcn.as_deref(), Some("0724384260729"));
    assert_eq!(d.tracks.len(), 3);

    let [t1, t2, t3] = &d.tracks[..] else {
        panic!()
    };
    assert_eq!(
        t1.verification,
        Verification::Verified {
            confidence: 25,
            version: ArVersion::V2
        }
    );
    assert_eq!(t1.eac_crc, Some(0x1A2B3C4D));
    assert_eq!(t1.isrc.as_deref(), Some("GBAYE0000351"));
    assert_eq!(
        t2.verification,
        Verification::PartlyVerified { confidence: 20 }
    );
    assert_eq!(t2.rip_repeats, Some(3));
    assert!(t2.preemphasis);
    assert_eq!(t3.verification, Verification::NotMatched);
    assert_eq!(t3.pregap_lsn, Some(29_900));

    assert_eq!(log.summary.accurate, Some((1, 3)));
    assert_eq!(log.summary.partly_accurate, Some((1, 2)));
    assert_eq!(log.summary.ripping_errors, Some(2));
    assert_eq!(log.summary.tracks_succeeded, vec![1, 2, 3]);
    assert_eq!(
        log.summary.finished_at.as_deref(),
        Some("2026-12-06T19:00:00")
    );
}

/// Real mismatch (11 Dec 2026): My Chemical Romance, tracks 1 to 3, read on
/// the GP60NB50 with offset 0 instead of +6 on purpose. AccurateRip has the
/// disc, and no pressing matches at that offset.
#[test]
fn real_log_mismatch() {
    let log = parse_report(&fixture("log/linux-sr1-gp60nb50-mismatch.log"));
    assert!(log.problems.is_empty(), "{:?}", log.problems);
    let d = &log.disc;
    assert_eq!(d.accuraterip, DiscAccurateRip::Found);
    assert_eq!(d.offset, Some(0));
    assert_eq!(d.disc_id.as_deref(), Some("CcIn7Q4pv122cwPiqQxlcmga9.s-"));
    assert_eq!(d.tracks.len(), 3);
    for t in &d.tracks {
        assert_eq!(
            t.verification,
            Verification::NotMatched,
            "track {}",
            t.number
        );
        assert!(t.ar_checksums.v1.is_some() && t.ar_checksums.v2.is_some());
    }
    assert_eq!(log.summary.tracks_succeeded, vec![1, 2, 3]);
    assert_eq!(log.summary.ripping_errors, Some(0));
}

#[test]
fn synthetic_log_not_in_database() {
    let log = parse_report(&fixture("log/synthetic-not-in-database.log"));
    let t = &log.disc.tracks[0];
    assert_eq!(t.verification, Verification::NotInDatabase);
    assert_eq!(t.eac_crc, Some(0xABCDEF01));
    assert_eq!(log.summary.ripping_errors, Some(0));
    assert_eq!(log.summary.accurate, None);
}

#[test]
fn real_info_output_for_a_disc_in_accuraterip() {
    // My Chemical Romance CD on sr0 (BP60NB10), 7 Dec 2026.
    let log = parse_report(&fixture("info/linux-sr0-ar-found-info.txt"));
    let d = &log.disc;
    assert_eq!(d.disc_id.as_deref(), Some("CcIn7Q4pv122cwPiqQxlcmga9.s-"));
    assert_eq!(d.cddb_id.as_deref(), Some("B1094E0D"));
    assert_eq!(d.mcn.as_deref(), Some("0093624861522"));
    assert_eq!(d.accuraterip, DiscAccurateRip::Found);
    assert_eq!(d.tracks.len(), 13);
    assert_eq!(d.tracks[0].isrc.as_deref(), Some("USRE10400656"));
    assert_eq!(d.tracks[0].samples, Some(8_944_656));
    // Nothing was ripped, so no track may be reported as "possible errors".
    for t in &d.tracks {
        assert_eq!(t.verification, Verification::Unknown, "track {}", t.number);
    }
}

#[test]
fn real_rip_log_all_tracks_verified() {
    // Real log: MCR disc on sr0 (BP60NB10), offset +6, paranoia max, 7 Dec 2026.
    let log = parse_report(&fixture("log/linux-sr0-bp60nb10-verified.log"));
    let d = &log.disc;
    assert!(log.problems.is_empty(), "{:?}", log.problems);
    assert_eq!(d.offset, Some(6));
    assert_eq!(d.accuraterip, DiscAccurateRip::Found);
    assert_eq!(d.disc_id.as_deref(), Some("CcIn7Q4pv122cwPiqQxlcmga9.s-"));
    assert_eq!(d.tracks.len(), 13);
    assert_eq!(log.summary.tracks_succeeded, (1..=13).collect::<Vec<_>>());
    assert_eq!(log.summary.accurate, Some((13, 13)));
    assert_eq!(log.summary.ripping_errors, Some(0));
    for (i, t) in d.tracks.iter().enumerate() {
        assert_eq!(t.number, i as u32 + 1);
        assert!(t.eac_crc.is_some(), "track {}", t.number);
        assert_eq!(t.files, vec![format!("disc/{:02}.flac", t.number)]);
        // The stronger of v1/v2 is kept; on this disc that is always v2.
        assert!(
            matches!(
                t.verification,
                Verification::Verified { confidence, version: ArVersion::V2 } if confidence >= 108
            ),
            "track {}: {:?}",
            t.number,
            t.verification
        );
    }
    let t1 = &d.tracks[0];
    assert_eq!(t1.eac_crc, Some(0x8515_9B9C));
    assert_eq!(t1.samples, Some(8_944_656));
    // "End LSN: 15211 (with offset: 15212)" keeps the plain value.
    assert_eq!(t1.end_lsn, Some(15211));
    assert_eq!(t1.isrc.as_deref(), Some("USRE10400656"));
}

#[test]
fn real_rip_logs_from_all_three_drive_models() {
    // 7 Dec 2026, four discs ripped in parallel at +6. (file, tracks)
    let cases = [
        ("log/linux-sr0-bp60nb10-verified-2.log", 11),
        ("log/linux-sr1-gp60nb50-verified.log", 10),
        ("log/linux-sr3-gp60nb50-verified.log", 9),
        ("log/linux-sr4-gp65nb60-verified.log", 16),
    ];
    for (file, n) in cases {
        let log = parse_report(&fixture(file));
        assert!(log.problems.is_empty(), "{file}: {:?}", log.problems);
        assert_eq!(log.disc.offset, Some(6), "{file}");
        assert_eq!(log.disc.tracks.len(), n, "{file}");
        assert_eq!(log.summary.accurate, Some((n as u32, n as u32)), "{file}");
        assert_eq!(log.summary.ripping_errors, Some(0), "{file}");
        assert!(
            log.disc
                .tracks
                .iter()
                .all(|t| matches!(t.verification, Verification::Verified { .. })),
            "{file}"
        );
    }
}

#[test]
fn real_windows_rip_log() {
    // 8 Dec 2026, the Windows test PC: My Chemical Romance on the GP65NB60 (F:), +6.
    // The pinned Windows cyanrip asked AccurateRip for the wrong file
    // (decision 0006), so every track says "not found"; the checksums it
    // logged are the Linux rip's, and the app verifies them itself.
    let log = parse_report(&fixture("log/windows-gp65nb60-mcr.log"));
    assert!(log.problems.is_empty(), "{:?}", log.problems);
    let d = &log.disc;
    assert_eq!(
        d.cyanrip_version.as_deref(),
        Some("cyanrip 0.9.3 (063d848)")
    );
    assert_eq!(d.device_path.as_deref(), Some("F:"));
    assert!(
        d.device_model
            .as_deref()
            .unwrap()
            .starts_with("HL-DT-ST DVDRAM GP65NB60")
    );
    assert_eq!(d.offset, Some(6));
    assert_eq!(d.disc_id.as_deref(), Some("CcIn7Q4pv122cwPiqQxlcmga9.s-"));
    assert_eq!(d.accuraterip, DiscAccurateRip::NotFound);
    assert_eq!(d.tracks.len(), 13);
    assert_eq!(log.summary.ripping_errors, Some(0));
    assert_eq!(log.summary.tracks_succeeded.len(), 13);
    assert!(
        d.tracks
            .iter()
            .all(|t| t.verification == Verification::NotInDatabase)
    );

    let linux = parse_report(&fixture("log/linux-sr0-bp60nb10-verified.log"));
    assert_eq!(linux.disc.disc_id, d.disc_id, "same disc on both OSes");
    for (w, l) in d.tracks.iter().zip(&linux.disc.tracks) {
        assert_eq!(w.eac_crc, l.eac_crc, "track {}: same audio", w.number);
        assert_eq!(w.ar_checksums.v1, l.ar_checksums.v1, "track {}", w.number);
        assert_eq!(w.ar_checksums.v2, l.ar_checksums.v2, "track {}", w.number);
        assert!(w.ar_checksums.v2.is_some());
    }
}

#[test]
fn real_windows_rip_logs_from_both_drive_models() {
    // 8 Dec 2026, the Windows test PC, two drives on their own USB ports, +6. All
    // tracks were then verified by the app (decision 0006). (file, tracks)
    let cases = [
        ("log/windows-gp65nb60-mcr.log", 13),
        ("log/windows-gp60nb50-fallen.log", 11),
        // Marginal disc: the GP60NB50 stopped twice on track 3 ("cdio
        // error: 007"); the GP65NB60 read it, slowly, with 0 errors.
        ("log/windows-gp65nb60-ratm-xx.log", 13),
        // Radiohead, OK Computer; The Offspring, Ixnay on the Hombre.
        ("log/windows-gp65nb60-ok-computer.log", 12),
        ("log/windows-gp60nb50-ixnay.log", 14),
    ];
    for (file, n) in cases {
        let log = parse_report(&fixture(file));
        assert!(log.problems.is_empty(), "{file}: {:?}", log.problems);
        assert_eq!(log.disc.offset, Some(6), "{file}");
        assert_eq!(log.disc.tracks.len(), n, "{file}");
        assert_eq!(log.summary.ripping_errors, Some(0), "{file}");
        assert_eq!(log.summary.tracks_succeeded.len(), n, "{file}");
        assert!(
            log.disc.tracks.iter().all(|t| t.ar_checksums.v1.is_some()
                && t.ar_checksums.v2.is_some()
                && t.eac_crc.is_some()),
            "{file}"
        );
    }
}

#[test]
fn accuraterip_ids_match_cyanrips_cddb_id_on_every_real_log() {
    for file in [
        "log/linux-sr0-bp60nb10-verified.log",
        "log/linux-sr0-bp60nb10-verified-2.log",
        "log/linux-sr1-gp60nb50-verified.log",
        "log/linux-sr3-gp60nb50-verified.log",
        "log/linux-sr4-gp65nb60-verified.log",
        "log/windows-gp65nb60-mcr.log",
        "log/windows-gp60nb50-fallen.log",
        "log/windows-gp65nb60-ratm-xx.log",
        "log/windows-gp65nb60-ok-computer.log",
        "log/windows-gp60nb50-ixnay.log",
        "info/windows-gp65nb60-info.txt",
    ] {
        let d = parse_report(&fixture(file)).disc;
        let ids = sloppy_rip::accuraterip::ArIds::from_disc(&d)
            .unwrap_or_else(|| panic!("{file}: no ids"));
        let printed = u32::from_str_radix(d.cddb_id.as_deref().unwrap(), 16).unwrap();
        assert_eq!(ids.cddb, printed, "{file}");
        assert_eq!(usize::from(ids.tracks), d.tracks.len(), "{file}");
    }
    let mcr = parse_report(&fixture("log/windows-gp65nb60-mcr.log")).disc;
    assert_eq!(
        sloppy_rip::accuraterip::ArIds::from_disc(&mcr)
            .unwrap()
            .url(),
        "http://www.accuraterip.com/accuraterip/f/6/5/dBAR-013-0012956f-00ba1ed6-b1094e0d.bin"
    );
}

#[test]
fn musicbrainz_toc_matches_cyanrips_own_url() {
    // Same disc: info output (has cyanrip's URL) and a real rip log (does not).
    let info = parse_report(&fixture("info/linux-sr0-ar-found-info.txt")).disc;
    let url = info.musicbrainz_url.clone().unwrap();
    let expected = url.split("toc=").nth(1).unwrap().split('&').next().unwrap();
    assert_eq!(info.musicbrainz_toc().as_deref(), Some(expected));
    let ripped = parse_report(&fixture("log/linux-sr0-bp60nb10-verified.log")).disc;
    assert_eq!(ripped.musicbrainz_toc().as_deref(), Some(expected));
    assert_eq!(ripped.audio_track_count(), 13);
}

#[test]
fn musicbrainz_toc_for_every_real_fixture_matches_cyanrip() {
    for file in [
        "info/linux-sr0-info.txt",
        "info/linux-sr2-info.txt",
        "info/linux-sr3-info.txt",
        "info/linux-sr4-info.txt",
    ] {
        let d = parse_report(&fixture(file)).disc;
        let url = d.musicbrainz_url.clone().unwrap();
        let expected = url.split("toc=").nth(1).unwrap().split('&').next().unwrap();
        assert_eq!(d.musicbrainz_toc().as_deref(), Some(expected), "{file}");
    }
}

/// A rip cut off mid-disc (the drive disconnected, cyanrip crashed): the
/// tracks its log calls finished, and whose files are there, are salvaged;
/// the half-written one is not.
#[test]
fn salvage_a_rip_cut_off_mid_disc() {
    let full = fixture("log/linux-sr0-bp60nb10-verified.log");
    let cut = full
        .find("Track 4 ripped and encoded successfully!")
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let disc = dir.path().join("disc");
    std::fs::create_dir_all(&disc).unwrap();
    std::fs::write(disc.join("rip.log"), &full[..cut]).unwrap();
    for n in 1..=4 {
        std::fs::write(disc.join(format!("{n:02}.flac")), b"fLaC").unwrap();
    }
    let got = sloppy_rip::cyanrip::salvage(dir.path()).unwrap();
    let tracks: Vec<u32> = got.files.iter().map(|(n, _)| *n).collect();
    assert_eq!(tracks, [1, 2, 3]);
    assert_eq!(got.files[0].1, disc.join("01.flac"));
    assert!(matches!(
        got.log.disc.tracks[0].verification,
        Verification::Verified { .. }
    ));
    assert_eq!(got.cue_file, None);

    // Nothing finished, or no log at all: nothing to keep.
    let first = full
        .find("Track 1 ripped and encoded successfully!")
        .unwrap();
    std::fs::write(disc.join("rip.log"), &full[..first]).unwrap();
    assert!(sloppy_rip::cyanrip::salvage(dir.path()).is_none());
    assert!(sloppy_rip::cyanrip::salvage(&dir.path().join("nothing")).is_none());
}
