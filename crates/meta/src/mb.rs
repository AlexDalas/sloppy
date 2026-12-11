//! MusicBrainz WS/2 JSON types (only the fields the app uses) and the lookup
//! client. Field names were checked against live responses on 7 Dec 2026;
//! see `docs/apis.md`.

use serde::Deserialize;
use sloppy_net::{Client, NetError, Transport};

pub const BASE_URL: &str = "https://musicbrainz.org/ws/2";

/// Includes for a disc ID or TOC lookup. `media` is **not** allowed here
/// (HTTP 400); media and tracks come back anyway.
pub const DISCID_INC: &str = "artists+recordings+release-groups+labels+isrcs+artist-credits";

/// Includes for the full release lookup: what Picard 3.0.6 asks for with its
/// default settings (`release_ars` on), plus `genres`. Collections and
/// annotation are left out: they produce no tags.
pub const RELEASE_INC: &str = "aliases+artist-credits+artists+discids+isrcs+labels+media+recordings+release-groups+genres+artist-rels+recording-rels+label-rels+release-group-level-rels+release-rels+series-rels+url-rels+work-rels";

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub struct DiscIdResponse {
    /// Absent for a TOC-only (fuzzy) match.
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub releases: Vec<Release>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub struct Release {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub country: Option<String>,
    #[serde(default)]
    pub barcode: Option<String>,
    #[serde(default)]
    pub asin: Option<String>,
    #[serde(default)]
    pub disambiguation: Option<String>,
    #[serde(default)]
    pub artist_credit: Vec<ArtistCredit>,
    #[serde(default)]
    pub release_group: Option<ReleaseGroup>,
    #[serde(default)]
    pub media: Vec<Medium>,
    #[serde(default)]
    pub label_info: Vec<LabelInfo>,
    #[serde(default)]
    pub text_representation: Option<TextRepresentation>,
    #[serde(default)]
    pub release_events: Vec<ReleaseEvent>,
    #[serde(default)]
    pub relations: Vec<Relation>,
    #[serde(default)]
    pub genres: Vec<Genre>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub struct Medium {
    #[serde(default)]
    pub position: u32,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub track_count: u32,
    #[serde(default)]
    pub discs: Vec<Disc>,
    #[serde(default)]
    pub tracks: Vec<Track>,
    #[serde(default)]
    pub pregap: Option<Track>,
    #[serde(default)]
    pub data_tracks: Vec<Track>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Disc {
    pub id: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub struct Track {
    pub id: String,
    #[serde(default)]
    pub number: Option<String>,
    pub position: u32,
    pub title: String,
    #[serde(default)]
    pub length: Option<u64>,
    #[serde(default)]
    pub artist_credit: Vec<ArtistCredit>,
    pub recording: Recording,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub struct Recording {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub length: Option<u64>,
    #[serde(default)]
    pub isrcs: Vec<String>,
    #[serde(default)]
    pub artist_credit: Vec<ArtistCredit>,
    #[serde(default)]
    pub first_release_date: Option<String>,
    #[serde(default)]
    pub genres: Vec<Genre>,
    #[serde(default)]
    pub relations: Vec<Relation>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct ArtistCredit {
    pub name: String,
    #[serde(default)]
    pub joinphrase: Option<String>,
    pub artist: Artist,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub struct Artist {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub sort_name: Option<String>,
    #[serde(default)]
    pub disambiguation: Option<String>,
    #[serde(default)]
    pub genres: Vec<Genre>,
    #[serde(default)]
    pub aliases: Vec<Alias>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub struct Alias {
    pub name: String,
    #[serde(default)]
    pub sort_name: Option<String>,
    #[serde(default)]
    pub type_id: Option<String>,
    #[serde(default)]
    pub ended: bool,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub struct ReleaseGroup {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub primary_type: Option<String>,
    #[serde(default)]
    pub secondary_types: Vec<String>,
    #[serde(default)]
    pub first_release_date: Option<String>,
    #[serde(default)]
    pub genres: Vec<Genre>,
    #[serde(default)]
    pub relations: Vec<Relation>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub struct LabelInfo {
    #[serde(default)]
    pub catalog_number: Option<String>,
    #[serde(default)]
    pub label: Option<Label>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Label {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct TextRepresentation {
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub script: Option<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct ReleaseEvent {
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub area: Option<Area>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Area {
    #[serde(default, rename = "iso-3166-1-codes")]
    pub iso_3166_1_codes: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Genre {
    pub name: String,
    #[serde(default)]
    pub count: u32,
}

/// A relationship. Only the parts used for credits are kept.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub struct Relation {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub target_type: Option<String>,
    #[serde(default)]
    pub direction: Option<String>,
    #[serde(default)]
    pub attributes: Vec<String>,
    #[serde(default)]
    pub attribute_credits: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub target_credit: Option<String>,
    #[serde(default)]
    pub artist: Option<Artist>,
    #[serde(default)]
    pub url: Option<UrlTarget>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct UrlTarget {
    pub resource: String,
}

impl Release {
    /// Countries of all release events (ISO codes).
    pub fn countries(&self) -> Vec<&str> {
        self.release_events
            .iter()
            .filter_map(|e| e.area.as_ref())
            .flat_map(|a| a.iso_3166_1_codes.iter().map(String::as_str))
            .collect()
    }

    /// The medium that carries this disc ID, if any.
    pub fn medium_with_disc(&self, disc_id: &str) -> Option<&Medium> {
        self.media
            .iter()
            .find(|m| m.discs.iter().any(|d| d.id == disc_id))
    }
}

/// MusicBrainz lookups over the shared client.
pub struct MusicBrainz<T: Transport> {
    client: Client<T>,
}

impl<T: Transport> MusicBrainz<T> {
    pub fn new(client: Client<T>) -> Self {
        Self { client }
    }

    /// Releases for a disc ID. `toc` (from `DiscInfo::musicbrainz_toc`) lets
    /// MusicBrainz fall back to a fuzzy TOC match when the ID is unknown.
    pub async fn lookup_disc(
        &self,
        disc_id: &str,
        toc: Option<&str>,
    ) -> Result<Vec<Release>, NetError> {
        let mut url = format!("{BASE_URL}/discid/{disc_id}?inc={DISCID_INC}&cdstubs=no");
        if let Some(toc) = toc {
            url.push_str("&toc=");
            url.push_str(toc);
        }
        let found: Option<DiscIdResponse> = self.client.get_json(&url, &ACCEPT_JSON).await?;
        Ok(found.map(|r| r.releases).unwrap_or_default())
    }

    /// Releases called `title` by `artist` (MusicBrainz search, best
    /// match first). For albums whose tags hold no disc ID.
    pub async fn search_releases(
        &self,
        title: &str,
        artist: &str,
    ) -> Result<Vec<Release>, NetError> {
        let mut query = format!("release:\"{}\"", lucene_phrase(title));
        if !artist.trim().is_empty() {
            query.push_str(&format!(" AND artist:\"{}\"", lucene_phrase(artist)));
        }
        let url = format!(
            "{BASE_URL}/release?query={}&limit={SEARCH_LIMIT}",
            sloppy_net::query_escape(&query)
        );
        let found: Option<SearchResponse> = self.client.get_json(&url, &ACCEPT_JSON).await?;
        Ok(found.map(|r| r.releases).unwrap_or_default())
    }

    /// The full release with credits and genres.
    pub async fn release(&self, mbid: &str) -> Result<Option<Release>, NetError> {
        let url = format!("{BASE_URL}/release/{mbid}?inc={RELEASE_INC}");
        self.client.get_json(&url, &ACCEPT_JSON).await
    }
}

const ACCEPT_JSON: [(&str, &str); 1] = [("Accept", "application/json")];

/// Releases asked for in a search.
pub const SEARCH_LIMIT: u32 = 25;

#[derive(Debug, Clone, Deserialize, PartialEq)]
struct SearchResponse {
    #[serde(default)]
    releases: Vec<Release>,
}

/// Text for inside a quoted Lucene phrase.
fn lucene_phrase(s: &str) -> String {
    s.trim().replace('\\', "\\\\").replace('"', "\\\"")
}
