//! Rewriting cyanrip's CUE sheet for the renamed files.
//!
//! cyanrip writes `FILE "1.flac" WAVE` and `TITLE "Unknown track"`; after the
//! move the sheet should point at the new file names and carry real titles.
//! Everything else (REM lines, ISRCs, indexes, pregaps) is kept as is.

use std::collections::BTreeMap;

/// What to put into the sheet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CueNames {
    /// Old file name (as in the sheet) → new file name (same folder).
    pub files: BTreeMap<String, String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    /// Track number → (title, artist).
    pub tracks: BTreeMap<u32, (String, String)>,
}

/// Quote a CUE string: CUE has no escape for `"`, so it becomes `'`.
fn quoted(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "'"))
}

pub fn rewrite_cue(text: &str, names: &CueNames) -> String {
    let mut out = String::with_capacity(text.len() + 256);
    let mut in_track: Option<u32> = None;
    let mut album_done = false;
    let mut track_performer_written = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        let indent = &line[..line.len() - trimmed.len()];
        let word = trimmed.split_whitespace().next().unwrap_or("");
        match word {
            "FILE" => {
                in_track = None;
                // FILE "<name>" <type>
                let rest = trimmed["FILE".len()..].trim_start();
                let (name, kind) = match rest.strip_prefix('"').and_then(|r| r.split_once('"')) {
                    Some((name, kind)) => (name.to_string(), kind.trim().to_string()),
                    None => {
                        let mut it = rest.splitn(2, ' ');
                        let n = it.next().unwrap_or("").to_string();
                        (n, it.next().unwrap_or("").trim().to_string())
                    }
                };
                let new = names.files.get(&name).cloned().unwrap_or(name);
                out.push_str(&format!("{indent}FILE {} {kind}\n", quoted(&new)));
                continue;
            }
            "TRACK" => {
                in_track = trimmed
                    .split_whitespace()
                    .nth(1)
                    .and_then(|n| n.parse().ok());
                track_performer_written = false;
                out.push_str(line);
                out.push('\n');
                if let Some((_, artist)) = in_track.and_then(|n| names.tracks.get(&n))
                    && !artist.is_empty()
                {
                    out.push_str(&format!("{indent}  PERFORMER {}\n", quoted(artist)));
                    track_performer_written = true;
                }
                continue;
            }
            "TITLE" => {
                let new = match in_track {
                    None => names.album.as_ref().map(|a| {
                        album_done = true;
                        let mut s = format!("{indent}TITLE {}\n", quoted(a));
                        if let Some(p) = &names.album_artist {
                            s.push_str(&format!("{indent}PERFORMER {}\n", quoted(p)));
                        }
                        s
                    }),
                    Some(n) => names
                        .tracks
                        .get(&n)
                        .map(|(t, _)| format!("{indent}TITLE {}\n", quoted(t))),
                };
                match new {
                    Some(s) => out.push_str(&s),
                    None => {
                        out.push_str(line);
                        out.push('\n');
                    }
                }
                continue;
            }
            "PERFORMER" => {
                // Replaced by ours where we have one.
                let ours = match in_track {
                    None => album_done && names.album_artist.is_some(),
                    Some(_) => track_performer_written,
                };
                if ours {
                    continue;
                }
            }
            _ => {}
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const CYANRIP: &str = r#"REM MUSICBRAINZ_ID "CQ8wb1Bkqn3aHjOJwVAGqqCBTiA-"
REM DISCID "76078A09"
REM MEDIA_TYPE "CD"
REM COMMENT "cyanrip 0.9.3"
TITLE "Unknown disc (CQ8W)"
FILE "1.flac" WAVE
  TRACK 01 AUDIO
    TITLE "Unknown track"
    ISRC GBARL2001274
    INDEX 01 00:00:00
FILE "2.flac" WAVE
  TRACK 02 AUDIO
    TITLE "Unknown track"
    ISRC GBARL2001280
    INDEX 00 00:00:00
    INDEX 01 00:01:20
"#;

    #[test]
    fn renames_files_and_fills_in_titles() {
        let names = CueNames {
            files: [
                ("1.flac", "01 - Dear Diary,.flac"),
                ("2.flac", "02 - Parasite Eve.flac"),
            ]
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .into(),
            album: Some("POST HUMAN: SURVIVAL HORROR".into()),
            album_artist: Some("Bring Me the Horizon".into()),
            tracks: [
                (1, ("Dear Diary,", "Bring Me the Horizon")),
                (2, ("Parasite Eve \"Live\"", "Bring Me the Horizon")),
            ]
            .map(|(n, (t, a))| (n, (t.to_string(), a.to_string())))
            .into(),
        };
        let got = rewrite_cue(CYANRIP, &names);
        let want = r#"REM MUSICBRAINZ_ID "CQ8wb1Bkqn3aHjOJwVAGqqCBTiA-"
REM DISCID "76078A09"
REM MEDIA_TYPE "CD"
REM COMMENT "cyanrip 0.9.3"
TITLE "POST HUMAN: SURVIVAL HORROR"
PERFORMER "Bring Me the Horizon"
FILE "01 - Dear Diary,.flac" WAVE
  TRACK 01 AUDIO
    PERFORMER "Bring Me the Horizon"
    TITLE "Dear Diary,"
    ISRC GBARL2001274
    INDEX 01 00:00:00
FILE "02 - Parasite Eve.flac" WAVE
  TRACK 02 AUDIO
    PERFORMER "Bring Me the Horizon"
    TITLE "Parasite Eve 'Live'"
    ISRC GBARL2001280
    INDEX 00 00:00:00
    INDEX 01 00:01:20
"#;
        assert_eq!(got, want);
    }

    #[test]
    fn unknown_names_are_left_alone() {
        let got = rewrite_cue(CYANRIP, &CueNames::default());
        assert_eq!(got, CYANRIP);
    }
}
