//! Cover art for an album.
//!
//! Order (PLAN.md, "Cover art lookup"; endpoints in `docs/apis.md`):
//! 1. Apple by barcode: `itunes.apple.com/lookup?upc=…&entity=album`; an
//!    exact barcode hit is taken as is.
//! 2. Apple by search: `itunes.apple.com/search?term=…&entity=album`; a
//!    result counts only if artist and album match closely (Jaro-Winkler
//!    over 0.9 after normalising) and the track count is the same.
//! 3. Apple's `artworkUrl100` with `100x100bb` replaced by `{N}x{N}bb`,
//!    checked to be a square image of at least `min_size` pixels.
//! 4. Cover Art Archive: release `front-1200`, then `front-500`, then the
//!    release group's front.
//!
//! Apple's size trick is undocumented, so anything going wrong on the Apple
//! side silently falls through to the Cover Art Archive. Only "no network at
//! all" is reported, so the caller can try again later.

use sloppy_net::{Client, NetError, Transport, query_escape};

pub mod similarity;

pub const ITUNES_BASE: &str = "https://itunes.apple.com";
pub const CAA_BASE: &str = "https://coverartarchive.org";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Apple,
    CoverArtArchive,
    /// A picture the user chose from their own files.
    OwnPicture,
}

/// Which sources to try, in order (Settings → Cover art).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SourceOrder {
    #[default]
    AppleFirst,
    CoverArtArchiveFirst,
    CoverArtArchiveOnly,
}

impl SourceOrder {
    fn sources(self) -> &'static [Source] {
        match self {
            SourceOrder::AppleFirst => &[Source::Apple, Source::CoverArtArchive],
            SourceOrder::CoverArtArchiveFirst => &[Source::CoverArtArchive, Source::Apple],
            SourceOrder::CoverArtArchiveOnly => &[Source::CoverArtArchive],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtOptions {
    pub order: SourceOrder,
    /// Requested edge length in pixels (Apple and CAA both offer 1200).
    pub size: u32,
    /// Apple images smaller than this are rejected.
    pub min_size: u32,
    /// Apple store front, two-letter country code.
    pub country: String,
}

impl Default for ArtOptions {
    fn default() -> Self {
        Self {
            order: SourceOrder::AppleFirst,
            size: 1200,
            min_size: 600,
            country: "US".into(),
        }
    }
}

/// What we know about the album.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AlbumQuery {
    pub barcode: Option<String>,
    pub artist: String,
    pub album: String,
    /// Tracks on the disc (Apple's `trackCount` counts the whole release, so
    /// multi-disc callers pass the release total).
    pub track_count: u32,
    pub release_id: Option<String>,
    pub release_group_id: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Cover {
    pub bytes: Vec<u8>,
    /// `image/jpeg` or `image/png`.
    pub mime: &'static str,
    pub width: u32,
    pub height: u32,
    pub source: Source,
    pub url: String,
}

impl std::fmt::Debug for Cover {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cover")
            .field("bytes", &self.bytes.len())
            .field("mime", &self.mime)
            .field("size", &(self.width, self.height))
            .field("source", &self.source)
            .field("url", &self.url)
            .finish()
    }
}

impl Cover {
    /// File extension for `cover.<ext>`.
    pub fn extension(&self) -> &'static str {
        if self.mime == "image/png" {
            "png"
        } else {
            "jpg"
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ArtError {
    /// No source could be reached at all; try again when back online.
    #[error("no cover art service could be reached: {0}")]
    Offline(NetError),
}

/// Find the front cover. `Ok(None)`: nothing suitable anywhere.
pub async fn find_cover<T: Transport>(
    client: &Client<T>,
    q: &AlbumQuery,
    opts: &ArtOptions,
) -> Result<Option<Cover>, ArtError> {
    let mut offline: Option<NetError> = None;
    let mut reached_any = false;
    for source in opts.order.sources() {
        let found = match source {
            Source::Apple => apple(client, q, opts).await,
            Source::CoverArtArchive => cover_art_archive(client, q).await,
            Source::OwnPicture => continue,
        };
        match found {
            Ok(Some(c)) => return Ok(Some(c)),
            Ok(None) => reached_any = true,
            Err(e @ NetError::Offline { .. }) => {
                tracing::info!(error = %e, ?source, "cover source unreachable");
                offline.get_or_insert(e);
            }
            Err(e) => {
                reached_any = true;
                tracing::info!(error = %e, ?source, "cover source failed; trying the next");
            }
        }
    }
    match offline {
        Some(e) if !reached_any => Err(ArtError::Offline(e)),
        _ => Ok(None),
    }
}

#[derive(Debug, serde::Deserialize)]
struct ItunesResults {
    #[serde(default)]
    results: Vec<ItunesAlbum>,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ItunesAlbum {
    #[serde(default)]
    collection_id: u64,
    #[serde(default)]
    wrapper_type: Option<String>,
    #[serde(default)]
    artist_name: String,
    #[serde(default)]
    collection_name: String,
    #[serde(default)]
    track_count: u32,
    #[serde(default)]
    artwork_url100: Option<String>,
}

async fn apple<T: Transport>(
    client: &Client<T>,
    q: &AlbumQuery,
    opts: &ArtOptions,
) -> Result<Option<Cover>, NetError> {
    let country = query_escape(&opts.country);
    if let Some(upc) = q.barcode.as_deref().filter(|b| !b.trim().is_empty()) {
        let url = format!(
            "{ITUNES_BASE}/lookup?upc={}&entity=album&country={country}",
            query_escape(upc.trim())
        );
        let found: Option<ItunesResults> = client.get_json(&url, &[]).await?;
        let hit = found
            .into_iter()
            .flat_map(|r| r.results)
            .find(|a| a.wrapper_type.as_deref() == Some("collection"));
        if let Some(a) = hit
            && let Some(c) = apple_artwork(client, &a, opts).await?
        {
            return Ok(Some(c));
        }
    }
    let term = format!("{} {}", q.artist, similarity::strip_edition(&q.album));
    let url = format!(
        "{ITUNES_BASE}/search?term={}&entity=album&limit=10&country={country}",
        query_escape(term.trim())
    );
    let found: Option<ItunesResults> = client.get_json(&url, &[]).await?;
    let results = found.map(|r| r.results).unwrap_or_default();
    match best_search_match(&results, q) {
        Some(a) => apple_artwork(client, a, opts).await,
        None => Ok(None),
    }
}

/// The search result that is really this album, if any.
fn best_search_match<'a>(results: &'a [ItunesAlbum], q: &AlbumQuery) -> Option<&'a ItunesAlbum> {
    results
        .iter()
        .filter(|a| a.track_count == q.track_count)
        .map(|a| {
            let artist = similarity::name_similarity(&a.artist_name, &q.artist);
            let album = similarity::name_similarity(&a.collection_name, &q.album);
            (a, artist.min(album))
        })
        .filter(|(_, s)| *s > similarity::MATCH_THRESHOLD)
        .max_by(|x, y| x.1.total_cmp(&y.1))
        .map(|(a, _)| a)
}

/// `…/100x100bb.jpg` → `…/1200x1200bb.jpg`.
pub fn resize_artwork_url(url: &str, size: u32) -> Option<String> {
    let (head, file) = url.rsplit_once('/')?;
    let rest = file.strip_prefix("100x100bb")?;
    Some(format!("{head}/{size}x{size}bb{rest}"))
}

async fn apple_artwork<T: Transport>(
    client: &Client<T>,
    a: &ItunesAlbum,
    opts: &ArtOptions,
) -> Result<Option<Cover>, NetError> {
    let Some(url) = a
        .artwork_url100
        .as_deref()
        .and_then(|u| resize_artwork_url(u, opts.size))
    else {
        return Ok(None);
    };
    let resp = client.get(&url, &[]).await?;
    if !resp.is_success() {
        return Ok(None);
    }
    Ok(check_image(resp.body, Source::Apple, url)
        .filter(|c| c.width == c.height && c.width >= opts.min_size))
}

async fn cover_art_archive<T: Transport>(
    client: &Client<T>,
    q: &AlbumQuery,
) -> Result<Option<Cover>, NetError> {
    let mut urls = Vec::new();
    if let Some(id) = &q.release_id {
        urls.push(format!("{CAA_BASE}/release/{id}/front-1200"));
        urls.push(format!("{CAA_BASE}/release/{id}/front-500"));
    }
    if let Some(id) = &q.release_group_id {
        urls.push(format!("{CAA_BASE}/release-group/{id}/front-1200"));
        urls.push(format!("{CAA_BASE}/release-group/{id}/front-500"));
    }
    for url in urls {
        // 307 to archive.org is followed by the transport; 404 = not there.
        let resp = client.get(&url, &[]).await?;
        if resp.is_success()
            && let Some(c) = check_image(resp.body, Source::CoverArtArchive, url)
        {
            return Ok(Some(c));
        }
    }
    Ok(None)
}

// ---- covers to choose from (album view: click the cover) -------------

/// Edge length of Apple's small pictures in the cover picker
/// (`200x200bb`: sharp at the picker's size on 2x screens). CAA's smallest
/// thumbnail, `250`, is used for its covers.
pub const CHOICE_THUMB: u32 = 200;
/// At most this many Apple albums are offered.
pub const APPLE_CHOICES: usize = 8;

/// A cover the user can pick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub source: Source,
    /// Apple: "Out of Time (Remastered) · R.E.M. · 11 songs".
    /// Cover Art Archive: "Front" or "Front (release group)".
    pub label: String,
    pub thumb_url: String,
    /// At the size asked for in `ArtOptions::size`.
    pub full_url: String,
    /// What the automatic lookup would take (exact match).
    pub best: bool,
}

/// Every cover on offer for the album, sources in the settings' order.
/// Apple: the barcode's album and up to [`APPLE_CHOICES`] search results,
/// closest names first. Cover Art Archive: the release's front images, else
/// the release group's. An unreachable source is skipped; only "offline
/// everywhere" is an error.
pub async fn choices<T: Transport>(
    client: &Client<T>,
    q: &AlbumQuery,
    opts: &ArtOptions,
) -> Result<Vec<Choice>, ArtError> {
    let mut out = Vec::new();
    let mut offline: Option<NetError> = None;
    let mut reached_any = false;
    let sources = opts.order.sources();
    // Both sources at once (they are different hosts); listed in order.
    let apple = async {
        if sources.contains(&Source::Apple) {
            Some(apple_choices(client, q, opts).await)
        } else {
            None
        }
    };
    let (mut apple, mut caa) = tokio::join!(apple, caa_choices(client, q, opts));
    for source in sources {
        let found = match source {
            Source::Apple => match apple.take() {
                Some(f) => f,
                None => continue,
            },
            Source::CoverArtArchive => std::mem::replace(&mut caa, Ok(Vec::new())),
            Source::OwnPicture => continue,
        };
        match found {
            Ok(mut c) => {
                reached_any = true;
                out.append(&mut c);
            }
            Err(e @ NetError::Offline { .. }) => {
                offline.get_or_insert(e);
            }
            Err(e) => {
                reached_any = true;
                tracing::info!(error = %e, ?source, "cover choices failed");
            }
        }
    }
    one_best(&mut out);
    match offline {
        Some(e) if !reached_any => Err(ArtError::Offline(e)),
        _ => Ok(out),
    }
}

/// Apple Music albums for words the user typed, in Apple's order (none is
/// marked best: the user is choosing). The Cover Art Archive has no search
/// by words.
pub async fn search_choices<T: Transport>(
    client: &Client<T>,
    text: &str,
    opts: &ArtOptions,
) -> Result<Vec<Choice>, ArtError> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let country = query_escape(&opts.country);
    let url = format!(
        "{ITUNES_BASE}/search?term={}&entity=album&limit=25&country={country}",
        query_escape(text)
    );
    let found: Option<ItunesResults> = match client.get_json(&url, &[]).await {
        Ok(f) => f,
        Err(e @ NetError::Offline { .. }) => return Err(ArtError::Offline(e)),
        Err(e) => {
            tracing::info!(error = %e, "cover search failed");
            None
        }
    };
    Ok(found
        .map(|r| r.results)
        .unwrap_or_default()
        .into_iter()
        .filter(|a| a.wrapper_type.as_deref() == Some("collection"))
        .filter_map(|a| apple_choice(&a, false, opts))
        .take(APPLE_CHOICES * 2)
        .collect())
}

/// Only the first "best match" stays marked: a barcode can find several
/// editions on Apple, and the Cover Art Archive marks its first front.
fn one_best(choices: &mut [Choice]) {
    let mut seen = false;
    for c in choices {
        c.best = c.best && !seen;
        seen |= c.best;
    }
}

async fn apple_choices<T: Transport>(
    client: &Client<T>,
    q: &AlbumQuery,
    opts: &ArtOptions,
) -> Result<Vec<Choice>, NetError> {
    let country = query_escape(&opts.country);
    let mut albums: Vec<(ItunesAlbum, bool)> = Vec::new();
    if let Some(upc) = q.barcode.as_deref().filter(|b| !b.trim().is_empty()) {
        let url = format!(
            "{ITUNES_BASE}/lookup?upc={}&entity=album&country={country}",
            query_escape(upc.trim())
        );
        let found: Option<ItunesResults> = client.get_json(&url, &[]).await?;
        albums.extend(
            found
                .into_iter()
                .flat_map(|r| r.results)
                .filter(|a| a.wrapper_type.as_deref() == Some("collection"))
                .map(|a| (a, true)),
        );
    }
    let term = format!("{} {}", q.artist, similarity::strip_edition(&q.album));
    let url = format!(
        "{ITUNES_BASE}/search?term={}&entity=album&limit=25&country={country}",
        query_escape(term.trim())
    );
    let found: Option<ItunesResults> = client.get_json(&url, &[]).await?;
    let results = found.map(|r| r.results).unwrap_or_default();
    let best_id = if albums.is_empty() {
        best_search_match(&results, q).map(|a| a.collection_id)
    } else {
        None
    };
    let mut searched: Vec<(ItunesAlbum, f64)> = results
        .into_iter()
        .map(|a| {
            let artist = similarity::name_similarity(&a.artist_name, &q.artist);
            let album = similarity::name_similarity(&a.collection_name, &q.album);
            let same_count = a.track_count == q.track_count;
            // Same names first; the same number of songs breaks ties.
            let score = artist.min(album) + if same_count { 0.05 } else { 0.0 };
            (a, score)
        })
        .collect();
    searched.sort_by(|x, y| y.1.total_cmp(&x.1));
    for (a, _) in searched {
        let best = best_id == Some(a.collection_id) && a.collection_id != 0;
        albums.push((a, best));
    }
    let mut seen = std::collections::HashSet::new();
    Ok(albums
        .into_iter()
        .filter(|(a, _)| seen.insert(a.collection_id))
        .filter_map(|(a, best)| apple_choice(&a, best, opts))
        .take(APPLE_CHOICES)
        .collect())
}

fn apple_choice(a: &ItunesAlbum, best: bool, opts: &ArtOptions) -> Option<Choice> {
    let small = a.artwork_url100.as_deref()?;
    let thumb_url = resize_artwork_url(small, CHOICE_THUMB)?;
    let full_url = resize_artwork_url(small, opts.size)?;
    let songs = if a.track_count == 1 {
        "1 song".to_string()
    } else {
        format!("{} songs", a.track_count)
    };
    Some(Choice {
        source: Source::Apple,
        label: format!("{} · {} · {songs}", a.collection_name, a.artist_name),
        thumb_url,
        full_url,
        best,
    })
}

#[derive(Debug, serde::Deserialize)]
struct CaaListing {
    #[serde(default)]
    images: Vec<CaaImage>,
}

#[derive(Debug, serde::Deserialize)]
struct CaaImage {
    #[serde(default)]
    front: bool,
    #[serde(default)]
    types: Vec<String>,
    #[serde(default)]
    comment: String,
    image: String,
    #[serde(default)]
    thumbnails: std::collections::HashMap<String, String>,
}

async fn caa_choices<T: Transport>(
    client: &Client<T>,
    q: &AlbumQuery,
    opts: &ArtOptions,
) -> Result<Vec<Choice>, NetError> {
    let mut lists = Vec::new();
    if let Some(id) = &q.release_id {
        lists.push((format!("{CAA_BASE}/release/{id}/"), ""));
    }
    if let Some(id) = &q.release_group_id {
        lists.push((
            format!("{CAA_BASE}/release-group/{id}/"),
            " (release group)",
        ));
    }
    let mut out: Vec<Choice> = Vec::new();
    for (url, whose) in lists {
        let found: Option<CaaListing> = client.get_json(&url, &[]).await?;
        for img in found.map(|l| l.images).unwrap_or_default() {
            if !img.front && !img.types.iter().any(|t| t == "Front") {
                continue;
            }
            let thumb_url = img
                .thumbnails
                .get("250")
                .or_else(|| img.thumbnails.get("small"))
                .cloned()
                .unwrap_or_else(|| img.image.clone());
            let full_url = caa_sized(&img, opts.size);
            // The release group's front is usually one of the release's.
            if out.iter().any(|c| c.full_url == full_url) {
                continue;
            }
            let label = if img.comment.trim().is_empty() {
                format!("Front{whose}")
            } else {
                format!("Front{whose}: {}", img.comment.trim())
            };
            let best = out.is_empty() && opts.order != SourceOrder::AppleFirst;
            out.push(Choice {
                source: Source::CoverArtArchive,
                label,
                thumb_url,
                full_url,
                best,
            });
        }
    }
    Ok(out)
}

/// The CAA thumbnail closest to `size` from above; the original past 1200.
fn caa_sized(img: &CaaImage, size: u32) -> String {
    let key = match size {
        0..=250 => "250",
        251..=500 => "500",
        501..=1200 => "1200",
        _ => "",
    };
    img.thumbnails
        .get(key)
        .cloned()
        .unwrap_or_else(|| img.image.clone())
}

/// Download a picture (a choice's thumbnail or full image). `Ok(None)`: not
/// there, or not a JPEG/PNG that decodes.
pub async fn download<T: Transport>(
    client: &Client<T>,
    url: &str,
    source: Source,
) -> Result<Option<Cover>, NetError> {
    let resp = client.get(url, &[]).await?;
    if !resp.is_success() {
        return Ok(None);
    }
    Ok(check_image(resp.body, source, url.to_string()))
}

/// A picture ready to save as the cover: JPEG or PNG no larger than
/// `max_edge` on its longest side. Smaller JPEG/PNG pictures are kept byte
/// for byte; anything else (bigger, or WebP) is scaled down and saved as
/// JPEG. `None`: not a picture the app can read.
pub fn prepare_cover(bytes: Vec<u8>, max_edge: u32) -> Option<(Vec<u8>, &'static str)> {
    let format = image::guess_format(&bytes).ok()?;
    let img = image::load_from_memory_with_format(&bytes, format).ok()?;
    let mime = match format {
        image::ImageFormat::Jpeg => Some("image/jpeg"),
        image::ImageFormat::Png => Some("image/png"),
        _ => None,
    };
    if let Some(mime) = mime
        && img.width().max(img.height()) <= max_edge
    {
        return Some((bytes, mime));
    }
    let small = if img.width().max(img.height()) > max_edge {
        img.resize(max_edge, max_edge, image::imageops::FilterType::Lanczos3)
    } else {
        img
    };
    let mut out = Vec::new();
    let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY);
    small.to_rgb8().write_with_encoder(encoder).ok()?;
    Some((out, "image/jpeg"))
}

/// JPEG quality for covers the app had to re-encode.
const JPEG_QUALITY: u8 = 90;

/// Decode fully (catches truncated downloads) and note the size.
pub fn check_image(bytes: Vec<u8>, source: Source, url: String) -> Option<Cover> {
    let format = image::guess_format(&bytes).ok()?;
    let mime = match format {
        image::ImageFormat::Jpeg => "image/jpeg",
        image::ImageFormat::Png => "image/png",
        _ => return None,
    };
    let img = image::load_from_memory_with_format(&bytes, format).ok()?;
    Some(Cover {
        width: img.width(),
        height: img.height(),
        bytes,
        mime,
        source,
        url,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_are_kept_or_scaled_down() {
        let mut png = Vec::new();
        image::DynamicImage::new_rgb8(40, 30)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let (kept, mime) = prepare_cover(png.clone(), 100).unwrap();
        assert_eq!((kept == png, mime), (true, "image/png"));
        let (small, mime) = prepare_cover(png, 20).unwrap();
        assert_eq!(mime, "image/jpeg");
        let img = image::load_from_memory(&small).unwrap();
        assert_eq!((img.width(), img.height()), (20, 15));
        assert!(prepare_cover(b"not a picture".to_vec(), 100).is_none());
    }

    #[test]
    fn artwork_url_resizing() {
        assert_eq!(
            resize_artwork_url(
                "https://is1-ssl.mzstatic.com/image/thumb/Music115/v4/42/093624917731.jpg/100x100bb.jpg",
                1200
            )
            .as_deref(),
            Some("https://is1-ssl.mzstatic.com/image/thumb/Music115/v4/42/093624917731.jpg/1200x1200bb.jpg")
        );
        assert_eq!(resize_artwork_url("https://x/60x60bb.jpg", 1200), None);
    }

    fn album(artist: &str, name: &str, tracks: u32) -> ItunesAlbum {
        ItunesAlbum {
            collection_id: 0,
            wrapper_type: Some("collection".into()),
            artist_name: artist.into(),
            collection_name: name.into(),
            track_count: tracks,
            artwork_url100: Some("https://x/100x100bb.jpg".into()),
        }
    }

    #[test]
    fn only_one_cover_is_the_best_match() {
        let c = |best| Choice {
            source: Source::Apple,
            label: String::new(),
            thumb_url: String::new(),
            full_url: String::new(),
            best,
        };
        let mut list = vec![c(false), c(true), c(true), c(false), c(true)];
        one_best(&mut list);
        let marked: Vec<bool> = list.iter().map(|c| c.best).collect();
        assert_eq!(marked, [false, true, false, false, false]);
        let mut none = vec![c(false), c(false)];
        one_best(&mut none);
        assert!(none.iter().all(|c| !c.best));
    }

    #[test]
    fn search_needs_names_and_track_count_to_match() {
        let q = AlbumQuery {
            artist: "R.E.M.".into(),
            album: "Out of Time".into(),
            track_count: 11,
            ..AlbumQuery::default()
        };
        let results = vec![
            album("R.E.M.", "Out of Time (25th Anniversary Edition)", 41),
            album("R.E.M.", "Out of Time (Remastered)", 11),
            album("Rem Koolhaas", "Out of Time", 11),
        ];
        let best = best_search_match(&results, &q).unwrap();
        assert_eq!(best.collection_name, "Out of Time (Remastered)");

        let wrong_artist = vec![album("Rem Koolhaas", "Out of Time", 11)];
        assert!(best_search_match(&wrong_artist, &q).is_none());
    }
}
