//! Parsers for cyanrip 0.9.3.x text output.
//!
//! Formats come from `src/cyanrip_log.c` and `src/cyanrip_main.c` at tag
//! v0.9.3.1 and are checked against recorded output in `tests/fixtures`.
//! cyanrip's exit code is not a reliable success signal (most failures exit
//! 0), so callers decide success from what is parsed here plus the files on disk.

use std::path::PathBuf;

use crate::model::*;

/// Parse a complete report: cyanrip's info-mode stdout, rip-mode stdout, or a
/// `.log` file. Unknown lines are ignored.
pub fn parse_report(text: &str) -> RipLog {
    let mut log = RipLog::default();
    let mut section = Section::Header;
    let mut current: Option<TrackInfo> = None;
    let mut disc_in_db = false;

    for raw in text.split(['\n', '\r']) {
        let line = raw.trim_end();
        let trimmed = line.trim_start();

        // Problems and success markers can appear anywhere.
        if let Some(p) = problem_line(trimmed) {
            log.problems.push(p);
            continue;
        }
        // In a rip log the success line is also the header of that track's
        // section ("Summary:", loudness, properties...). A track that failed
        // gets no section at all. Info mode uses "Track N info:" instead.
        let success = track_success(trimmed);
        if let Some(n) = success
            && !log.summary.tracks_succeeded.contains(&n)
        {
            log.summary.tracks_succeeded.push(n);
        }

        if let Some(n) = success.or_else(|| track_header(trimmed)) {
            if let Some(t) = current.take() {
                push_track(&mut log.disc, t);
            }
            let is_data = trimmed.ends_with("is data:");
            current = Some(TrackInfo {
                number: n,
                is_data,
                ..TrackInfo::default()
            });
            section = Section::Track(TrackPart::Properties);
            disc_in_db = false;
            continue;
        }

        // The finish report closes the last track.
        if trimmed.starts_with("Album Loudness Summary:")
            || trimmed.starts_with("Tracks ripped accurately:")
            || trimmed.starts_with("Paranoia status counts:")
            || trimmed.starts_with("Ripping errors:")
        {
            if let Some(t) = current.take() {
                push_track(&mut log.disc, t);
            }
            section = Section::Finish;
        }

        match section {
            Section::Header => header_line(&mut log.disc, trimmed),
            Section::Track(part) => {
                if let Some(t) = current.as_mut() {
                    section = Section::Track(track_line(t, line, trimmed, part, &mut disc_in_db));
                }
            }
            Section::Finish => finish_line(&mut log.summary, trimmed),
        }

        // The MusicBrainz URL is printed on the line after its label.
        if log.disc.musicbrainz_url.is_none()
            && trimmed.starts_with("https://musicbrainz.org/cdtoc/")
        {
            log.disc.musicbrainz_url = Some(trimmed.to_string());
        }
    }
    if let Some(t) = current.take() {
        push_track(&mut log.disc, t);
    }
    log
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Header,
    Track(TrackPart),
    Finish,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TrackPart {
    Properties,
    Metadata,
    Files,
}

fn push_track(disc: &mut DiscInfo, t: TrackInfo) {
    // Rip mode prints each track twice on stdout (before and after ripping);
    // keep the later, fuller block.
    if let Some(existing) = disc.tracks.iter_mut().find(|e| e.number == t.number) {
        *existing = t;
    } else {
        disc.tracks.push(t);
    }
}

fn header_line(d: &mut DiscInfo, l: &str) {
    if l.starts_with("cyanrip ") && d.cyanrip_version.is_none() && l.contains('(') {
        d.cyanrip_version = Some(l.to_string());
    } else if let Some(v) = field(l, "System device:") {
        d.device_path = Some(v.into());
    } else if let Some(v) = field(l, "Device model:") {
        d.device_model = Some(v.into());
    } else if let Some(v) = field(l, "Offset:") {
        d.offset = v.split_whitespace().next().and_then(parse_signed);
    } else if let Some(v) = field(l, "Disc tracks:") {
        d.disc_tracks = v.parse().ok();
    } else if let Some(v) = field(l, "DiscID:") {
        d.disc_id = Some(v.into());
    } else if let Some(v) = field(l, "CDDB ID:") {
        d.cddb_id = Some(v.into());
    } else if let Some(v) = field(l, "Disc MCN:") {
        d.mcn = Some(v.into());
    } else if let Some(v) = field(l, "AccurateRip:") {
        d.accuraterip = match v {
            "found" => DiscAccurateRip::Found,
            "not found" => DiscAccurateRip::NotFound,
            "mismatch" => DiscAccurateRip::Mismatch,
            "error" => DiscAccurateRip::Error,
            "disabled" => DiscAccurateRip::Disabled,
            _ => DiscAccurateRip::Unknown,
        };
    }
}

fn track_line(
    t: &mut TrackInfo,
    line: &str,
    l: &str,
    part: TrackPart,
    disc_in_db: &mut bool,
) -> TrackPart {
    if l == "Metadata:" {
        return TrackPart::Metadata;
    }
    if l == "File(s):" {
        return TrackPart::Files;
    }
    if l.is_empty() {
        // Blank lines separate sub-blocks; stay put until the next header.
        return part;
    }
    match part {
        TrackPart::Metadata => {
            // cyanrip prints 000000000000 when the disc has no ISRC.
            if let Some((k, v)) = l.split_once(": ")
                && k.trim() == "isrc"
                && !v.trim().chars().all(|c| c == '0')
            {
                t.isrc = Some(v.trim().to_string());
            }
            part
        }
        TrackPart::Files => {
            // Paths are indented by four spaces; keep them verbatim.
            if let Some(p) = line.strip_prefix("    ") {
                t.files.push(PathBuf::from(p));
            }
            part
        }
        TrackPart::Properties => {
            if let Some(v) = field(l, "Preemphasis:") {
                t.preemphasis = v.starts_with("present");
            } else if let Some(v) = field(l, "Samples:") {
                t.samples = v.parse().ok();
            } else if let Some(v) = field(l, "Frames:") {
                t.frames = v.parse().ok();
            } else if let Some(v) = field(l, "Pregap LSN:") {
                t.pregap_lsn = v.split_whitespace().next().and_then(|n| n.parse().ok());
            } else if let Some(v) = field(l, "Start LSN:") {
                t.start_lsn = v.split_whitespace().next().and_then(|n| n.parse().ok());
            } else if let Some(v) = field(l, "End LSN:") {
                t.end_lsn = v.split_whitespace().next().and_then(|n| n.parse().ok());
            } else if let Some(v) = field(l, "EAC CRC32:") {
                t.eac_crc = v.get(..8).and_then(|h| u32::from_str_radix(h, 16).ok());
                t.rip_repeats = between(v, "(after ", " rips)").and_then(|n| n.parse().ok());
            } else if let Some(v) = field(l, "Accurip:") {
                *disc_in_db = v.starts_with("disc found in database");
                t.verification = if v.starts_with("disabled") {
                    Verification::Disabled
                } else if t.eac_crc.is_none() {
                    // Info mode: nothing was ripped, so nothing is verified,
                    // even when the disc is in the database.
                    Verification::Unknown
                } else if *disc_in_db {
                    // Decided by the v1/v2/450 lines that follow.
                    Verification::NotMatched
                } else {
                    Verification::NotInDatabase
                };
            } else if let Some(v) = field(l, "Accurip v1:") {
                t.ar_checksums.v1 = hex8(v);
                apply_match(t, v, ArVersion::V1);
            } else if let Some(v) = field(l, "Accurip v2:") {
                t.ar_checksums.v2 = hex8(v);
                apply_match(t, v, ArVersion::V2);
            } else if let Some(v) = field(l, "Accurip 450:") {
                t.ar_checksums.v1_450 = hex8(v);
                if v.contains("track is partially accurately ripped")
                    && !matches!(t.verification, Verification::Verified { .. })
                {
                    let confidence = after_word(v, "confidence ").unwrap_or(0);
                    t.verification = Verification::PartlyVerified { confidence };
                }
            }
            part
        }
    }
}

fn apply_match(t: &mut TrackInfo, v: &str, version: ArVersion) {
    if !v.contains("(accurately ripped") {
        return;
    }
    let confidence = after_word(v, "confidence ").unwrap_or(0);
    // Keep the stronger of the v1 and v2 matches.
    let better = match t.verification {
        Verification::Verified { confidence: c, .. } => confidence > c,
        _ => true,
    };
    if better {
        t.verification = Verification::Verified {
            confidence,
            version,
        };
    }
}

fn finish_line(s: &mut RipSummary, l: &str) {
    if let Some(v) = field(l, "Tracks ripped accurately:") {
        s.accurate = fraction(v);
    } else if let Some(v) = field(l, "Tracks ripped partially accurately:") {
        s.partly_accurate = fraction(v);
    } else if let Some(v) = field(l, "Ripping errors:") {
        s.ripping_errors = v.parse().ok();
    } else if let Some(v) = field(l, "Ripping finished at") {
        s.finished_at = Some(v.to_string());
    }
}

/// Parse one line of live output.
pub fn parse_progress(line: &str) -> Option<ProgressLine> {
    let l = line.trim();
    if let Some(p) = problem_line(l) {
        return Some(ProgressLine::Problem(p));
    }
    if let Some(track) = track_success(l) {
        return Some(ProgressLine::TrackDone { track });
    }
    if let Some(rest) = l
        .strip_prefix("Ripping and encoding track ")
        .or_else(|| l.strip_prefix("Ripping track "))
    {
        let (num, rest) = rest.split_once(',')?;
        let track = num.trim().parse().ok()?;
        let mut percent = None;
        let mut eta_secs = None;
        let mut errors = 0;
        for part in rest.split(',') {
            let part = part.trim();
            if let Some(p) = part.strip_prefix("progress - ") {
                percent = p.trim_end_matches('%').parse().ok();
            } else if let Some(e) = part.strip_prefix("ETA - ") {
                eta_secs = parse_eta(e);
            } else if let Some(e) = part.strip_prefix("errors - ") {
                errors = e.parse().unwrap_or(0);
            }
        }
        return Some(ProgressLine::TrackProgress {
            track,
            percent: percent?,
            eta_secs,
            errors,
        });
    }
    if l.starts_with("Track ") && l.ends_with(" info:") {
        return track_header(l).map(|track| ProgressLine::TrackStarting { track });
    }
    if l.starts_with("Repeating ripping") || l.starts_with("Done; (") {
        return Some(ProgressLine::Repeating {
            track: None,
            detail: l.to_string(),
        });
    }
    if let Some(rest) = l.strip_prefix("Drive offset of ") {
        let (off, rest) = rest.split_once(' ')?;
        let offset = parse_signed(off)?;
        let confidence = after_word(rest, "confidence: ").unwrap_or(0);
        return Some(ProgressLine::OffsetFound { offset, confidence });
    }
    if let Some(rest) = l
        .strip_prefix("Offset of ")
        .or_else(|| l.strip_prefix("New offset of "))
    {
        let off = rest.split_whitespace().next()?;
        return Some(ProgressLine::OffsetCandidate {
            offset: parse_signed(off)?,
        });
    }
    None
}

/// Lines that mean something went wrong. Wording from cyanrip v0.9.3.1.
fn problem_line(l: &str) -> Option<Problem> {
    const OPEN: [&str; 5] = [
        "Unable to init cdio context",
        "Unable to init cddap context!",
        "Unable to open device!",
        "Unable to init paranoia!",
        "Device does not support changing speeds!",
    ];
    const OFFSET: [&str; 3] = [
        "No track had AccuRip entry, cannot find offset!",
        "No track was long enough, unable to find drive offset!",
        "Stopping, offset finding incomplete!",
    ];
    if l.starts_with("Offset is unset!") {
        Some(Problem::OffsetUnset)
    } else if OPEN.iter().any(|p| l.starts_with(p)) {
        Some(Problem::CannotOpenDrive(l.to_string()))
    } else if l.starts_with("Drive media changed") {
        Some(Problem::MediaChanged)
    } else if l.starts_with("Stopping, ripping incomplete!") || l == "Trying to quit" {
        Some(Problem::Stopped)
    } else if l.starts_with("cdio error:") || l.starts_with("Frame read failed!") {
        Some(Problem::ReadError(l.to_string()))
    } else if l.starts_with("Error in decoding")
        || l.starts_with("Error in encoding")
        || l.starts_with("Error encoding")
        || l.starts_with("Error sending flush")
        || l.starts_with("Error initializing")
        || l.starts_with("Error ripping")
    {
        Some(Problem::EncodeError(l.to_string()))
    } else if l.starts_with("Couldn't open path") {
        Some(Problem::CannotWrite(l.to_string()))
    } else if OFFSET.iter().any(|p| l.starts_with(p)) {
        Some(Problem::OffsetNotFound(l.to_string()))
    } else {
        None
    }
}

fn track_success(l: &str) -> Option<u32> {
    l.strip_prefix("Track ")?
        .strip_suffix(" ripped and encoded successfully!")?
        .parse()
        .ok()
}

fn track_header(l: &str) -> Option<u32> {
    let rest = l.strip_prefix("Track ")?;
    let rest = rest
        .strip_suffix(" info:")
        .or_else(|| rest.strip_suffix(" is data:"))?;
    rest.parse().ok()
}

/// `Key:   value` → `value`.
fn field<'a>(l: &'a str, key: &str) -> Option<&'a str> {
    l.strip_prefix(key).map(str::trim)
}

/// `B9AC908A (accurately ripped…)` → 0xB9AC908A.
fn hex8(v: &str) -> Option<u32> {
    v.get(..8).and_then(|h| u32::from_str_radix(h, 16).ok())
}

fn between<'a>(s: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let i = s.find(start)? + start.len();
    let j = s[i..].find(end)? + i;
    Some(&s[i..j])
}

/// The number right after `word`, e.g. `confidence 12)` → 12.
fn after_word(s: &str, word: &str) -> Option<u32> {
    let i = s.find(word)? + word.len();
    let digits: String = s[i..].chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

fn fraction(v: &str) -> Option<(u32, u32)> {
    let (a, b) = v.split_once('/')?;
    Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
}

fn parse_signed(s: &str) -> Option<i32> {
    s.strip_prefix('+').unwrap_or(s).parse().ok()
}

/// `1h 2m`, `12m` or `40s` → seconds.
fn parse_eta(s: &str) -> Option<u32> {
    let mut total = 0u32;
    let mut any = false;
    for part in s.split_whitespace() {
        let (num, unit) = part.split_at(part.len().checked_sub(1)?);
        let n: u32 = num.parse().ok()?;
        total += match unit {
            "h" => n * 3600,
            "m" => n * 60,
            "s" => n,
            _ => return None,
        };
        any = true;
    }
    any.then_some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_lines() {
        assert_eq!(
            parse_progress(
                "Ripping and encoding track 3, progress - 45.67%, ETA - 2m, errors - 1   "
            ),
            Some(ProgressLine::TrackProgress {
                track: 3,
                percent: 45.67,
                eta_secs: Some(120),
                errors: 1
            })
        );
        assert_eq!(
            parse_progress("Ripping track 12, progress - 0.01%, ETA - 1h 5m"),
            Some(ProgressLine::TrackProgress {
                track: 12,
                percent: 0.01,
                eta_secs: Some(3900),
                errors: 0
            })
        );
        assert_eq!(
            parse_progress("Track 7 ripped and encoded successfully!"),
            Some(ProgressLine::TrackDone { track: 7 })
        );
        assert_eq!(
            parse_progress("Track 2 info:"),
            Some(ProgressLine::TrackStarting { track: 2 })
        );
        assert_eq!(
            parse_progress("Offset is unset! To continue with an offset of 0, run with -s 0!"),
            Some(ProgressLine::Problem(Problem::OffsetUnset))
        );
        assert_eq!(
            parse_progress("Drive media changed, stopping!"),
            Some(ProgressLine::Problem(Problem::MediaChanged))
        );
        assert_eq!(parse_progress("Opening drive..."), None);
    }

    #[test]
    fn offset_lines() {
        assert_eq!(
            parse_progress("Drive offset of +6 found (confidence: 3)!"),
            Some(ProgressLine::OffsetFound {
                offset: 6,
                confidence: 3
            })
        );
        assert_eq!(
            parse_progress("Offset of -582 found in track 2, trying to confirm with another track"),
            Some(ProgressLine::OffsetCandidate { offset: -582 })
        );
        assert!(matches!(
            parse_progress("No track had AccuRip entry, cannot find offset!"),
            Some(ProgressLine::Problem(Problem::OffsetNotFound(_)))
        ));
        // A missing AccurateRip entry during info mode is not a problem.
        assert_eq!(
            parse_progress("Unable to get AccuRIP DB data: missing entry!"),
            None
        );
    }

    #[test]
    fn eta() {
        assert_eq!(parse_eta("40s"), Some(40));
        assert_eq!(parse_eta("2h 1m"), Some(7260));
        assert_eq!(parse_eta(""), None);
        assert_eq!(parse_eta("x"), None);
    }
}
