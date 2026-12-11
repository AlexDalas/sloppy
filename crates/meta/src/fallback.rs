//! Album info for CDs MusicBrainz has no release for (decided 7 Dec 2026:
//! "Picard first, then what K3b and Windows Media Player use").
//!
//! 1. MusicBrainz CD stubs: track lists users typed in for unknown discs
//!    (`/ws/2/discid/{id}?cdstubs=yes`).
//! 2. GnuDB, the CDDB database K3b uses (the freedb successor). GnuDB
//!    requires a contact email in every request, so it is only asked when the
//!    user has given one in Settings. Windows Media Player uses Gracenote,
//!    which has no public access.
//!
//! Both give names only: artist, album, year, genre and track titles.

use std::collections::BTreeMap;

use serde::Deserialize;
use sloppy_net::{Client, NetError, Transport, query_escape};

/// Names found for a CD without a MusicBrainz release.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FoundNames {
    pub artist: String,
    pub album: String,
    pub year: Option<i32>,
    pub genre: Option<String>,
    /// Track number → (title, track artist if different from `artist`).
    pub tracks: BTreeMap<u32, (String, Option<String>)>,
    /// "MusicBrainz CD stub" or "GnuDB", shown to the user.
    pub source: &'static str,
}

#[derive(Debug, Deserialize)]
struct Stub {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    artist: Option<String>,
    #[serde(default)]
    tracks: Vec<StubTrack>,
}

#[derive(Debug, Deserialize)]
struct StubTrack {
    title: String,
    #[serde(default)]
    artist: Option<String>,
}

/// The MusicBrainz CD stub for `disc_id`, if one exists.
pub async fn cd_stub<T: Transport>(
    client: &Client<T>,
    disc_id: &str,
) -> Result<Option<FoundNames>, NetError> {
    let url = format!("https://musicbrainz.org/ws/2/discid/{disc_id}?cdstubs=yes");
    let stub: Option<Stub> = client
        .get_json(&url, &[("Accept", "application/json")])
        .await?;
    let Some(stub) = stub else { return Ok(None) };
    // A disc MusicBrainz knows answers with releases, not a stub.
    let (Some(album), false) = (stub.title, stub.tracks.is_empty()) else {
        return Ok(None);
    };
    let artist = stub.artist.unwrap_or_default();
    let tracks = stub
        .tracks
        .into_iter()
        .zip(1u32..)
        .map(|(t, n)| {
            let a = t.artist.filter(|a| !a.is_empty() && *a != artist);
            (n, (t.title, a))
        })
        .collect();
    Ok(Some(FoundNames {
        artist,
        album,
        year: None,
        genre: None,
        tracks,
        source: "MusicBrainz CD stub",
    }))
}

pub const GNUDB_URL: &str = "https://gnudb.gnudb.org/~cddb/cddb.cgi";

/// A CD layout for a CDDB query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CddbToc {
    /// 8 hex digits, as cyanrip reports it.
    pub disc_id: String,
    /// Start of each audio track in frames, including the 150-frame lead-in.
    pub offsets: Vec<u32>,
    /// Lead-out in frames (including lead-in).
    pub leadout: u32,
}

impl CddbToc {
    /// From a MusicBrainz TOC string (`first+last+leadout+off1+…`).
    pub fn from_musicbrainz(disc_id: &str, toc: &str) -> Option<Self> {
        let n: Vec<u32> = toc
            .split('+')
            .map(|x| x.parse().ok())
            .collect::<Option<_>>()?;
        let (&leadout, offsets) = n.get(2).zip(n.get(3..))?;
        Some(Self {
            disc_id: disc_id.to_lowercase(),
            offsets: offsets.to_vec(),
            leadout,
        })
    }
}

/// `hello` for GnuDB: the user's contact email (required by GnuDB) and the
/// app. `user@host` becomes `user host`.
fn hello(contact: &str) -> Option<String> {
    let (user, host) = contact.trim().split_once('@')?;
    if user.is_empty() || !host.contains('.') {
        return None;
    }
    Some(format!(
        "{}+{}+{}+{}",
        query_escape(user),
        query_escape(host),
        sloppy_core_api::USER_AGENT_PRODUCT,
        sloppy_core_api::APP_VERSION
    ))
}

fn gnudb_cmd(cmd: &str, contact: &str) -> Option<String> {
    let cmd = cmd
        .split(' ')
        .map(query_escape)
        .collect::<Vec<_>>()
        .join("+");
    Some(format!(
        "{GNUDB_URL}?cmd={cmd}&hello={}&proto=6",
        hello(contact)?
    ))
}

/// Look the disc up on GnuDB. `contact` is the email GnuDB requires.
pub async fn gnudb<T: Transport>(
    client: &Client<T>,
    toc: &CddbToc,
    contact: &str,
) -> Result<Option<FoundNames>, NetError> {
    let mut query = format!("cddb query {} {}", toc.disc_id, toc.offsets.len());
    for o in &toc.offsets {
        query.push_str(&format!(" {o}"));
    }
    query.push_str(&format!(" {}", toc.leadout / 75));
    let Some(url) = gnudb_cmd(&query, contact) else {
        return Ok(None);
    };
    let text = get_text(client, &url).await?;
    let Some((category, id)) = parse_query(&text) else {
        return Ok(None);
    };
    let Some(url) = gnudb_cmd(&format!("cddb read {category} {id}"), contact) else {
        return Ok(None);
    };
    let text = get_text(client, &url).await?;
    Ok(parse_xmcd(&text))
}

async fn get_text<T: Transport>(client: &Client<T>, url: &str) -> Result<String, NetError> {
    let resp = client.get(url, &[]).await?;
    if !resp.is_success() {
        return Err(NetError::Status {
            url: url.into(),
            status: resp.status,
        });
    }
    Ok(String::from_utf8_lossy(&resp.body).into_owned())
}

/// The first match of a `cddb query` answer: (category, disc ID).
/// 200: one exact match on the status line; 210/211: a list ending in `.`.
pub fn parse_query(text: &str) -> Option<(String, String)> {
    let mut lines = text.lines();
    let status = lines.next()?;
    let code = status.get(..3)?;
    let entry = match code {
        "200" => status.get(4..)?,
        "210" | "211" => lines.next().filter(|l| *l != ".")?,
        _ => return None,
    };
    let mut parts = entry.split_whitespace();
    Some((parts.next()?.to_string(), parts.next()?.to_string()))
}

/// Undo xmcd escapes (`\n`, `\t`, `\\`).
fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(o) => out.push(o),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Read an xmcd record (`cddb read` answer). Repeated keys continue the
/// value. `DTITLE` is `Artist / Album`; a track title may be `Artist / Title`.
pub fn parse_xmcd(text: &str) -> Option<FoundNames> {
    let mut lines = text.lines();
    if !lines.next()?.starts_with("210") {
        return None;
    }
    let mut keys: BTreeMap<String, String> = BTreeMap::new();
    for line in lines {
        if line == "." {
            break;
        }
        if line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            keys.entry(k.trim().to_string()).or_default().push_str(v);
        }
    }
    let dtitle = unescape(keys.get("DTITLE")?);
    let (artist, album) = match dtitle.split_once(" / ") {
        Some((a, b)) => (a.trim().to_string(), b.trim().to_string()),
        None => (dtitle.trim().to_string(), dtitle.trim().to_string()),
    };
    let mut tracks = BTreeMap::new();
    for (k, v) in &keys {
        let Some(n) = k.strip_prefix("TTITLE").and_then(|n| n.parse::<u32>().ok()) else {
            continue;
        };
        let v = unescape(v);
        let (title, track_artist) = match v.split_once(" / ") {
            Some((a, t)) if artist.eq_ignore_ascii_case("various") => {
                (t.trim().to_string(), Some(a.trim().to_string()))
            }
            _ => (v.trim().to_string(), None),
        };
        tracks.insert(n + 1, (title, track_artist));
    }
    Some(FoundNames {
        artist,
        album,
        year: keys.get("DYEAR").and_then(|y| y.trim().parse().ok()),
        genre: keys
            .get("DGENRE")
            .map(|g| unescape(g).trim().to_string())
            .filter(|g| !g.is_empty()),
        tracks,
        source: "GnuDB",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_answers() {
        assert_eq!(
            parse_query("200 rock 940aac0d Greek Artist / Αλμπουμ\n"),
            Some(("rock".into(), "940aac0d".into()))
        );
        assert_eq!(
            parse_query("211 close matches found\nmisc 0a0b0c0d A / B\nrock 11111111 C / D\n.\n"),
            Some(("misc".into(), "0a0b0c0d".into()))
        );
        assert_eq!(parse_query("202 No match found\n"), None);
    }

    #[test]
    fn xmcd_record() {
        let text = "210 rock 940aac0d CD database entry follows\n# xmcd\n#\nDISCID=940aac0d\nDTITLE=Χαρούλα Αλεξίου / Τα Τσίλικα\nDYEAR=1992\nDGENRE=Laïkó\nTTITLE0=Πρώτο\nTTITLE1=A very long title that goes on\nTTITLE1= and on\nTTITLE2=Line\\\\break\nEXTD=\n.\n";
        let f = parse_xmcd(text).unwrap();
        assert_eq!(f.artist, "Χαρούλα Αλεξίου");
        assert_eq!(f.album, "Τα Τσίλικα");
        assert_eq!(f.year, Some(1992));
        assert_eq!(f.genre.as_deref(), Some("Laïkó"));
        assert_eq!(f.tracks[&1].0, "Πρώτο");
        assert_eq!(f.tracks[&2].0, "A very long title that goes on and on");
        assert_eq!(f.tracks[&3].0, "Line\\break");
    }

    #[test]
    fn hello_needs_an_email() {
        assert_eq!(hello("nobody"), None);
        let h = hello("someone@example.org").unwrap();
        assert!(
            h.starts_with("someone+example.org+SloppyCDOrganiser+"),
            "{h}"
        );
    }

    #[test]
    fn toc_from_musicbrainz() {
        let t = CddbToc::from_musicbrainz("940AAC0D", "1+3+20000+150+5000+12000").unwrap();
        assert_eq!(t.offsets, [150, 5000, 12000]);
        assert_eq!(t.leadout, 20000);
        assert_eq!(t.disc_id, "940aac0d");
    }
}
