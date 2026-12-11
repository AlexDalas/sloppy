//! Cover lookup against a fake network, and (ignored) the live M3 check.
#![allow(clippy::unwrap_used)] // test code

use std::io::Cursor;
use std::path::Path;
use std::sync::{Arc, Mutex};

use sloppy_art::{AlbumQuery, ArtError, ArtOptions, Source, SourceOrder, find_cover};
use sloppy_net::{Client, Request, Response, Transport, TransportError};

/// Answers by URL prefix; anything unknown is a 404.
/// (URL prefix, answer).
type Route = (String, Result<Response, TransportError>);

#[derive(Clone, Default)]
struct Routes {
    routes: Arc<Mutex<Vec<Route>>>,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Routes {
    fn add(&self, prefix: &str, status: u16, body: Vec<u8>) {
        self.routes.lock().unwrap().push((
            prefix.to_string(),
            Ok(Response {
                status,
                headers: vec![],
                body,
            }),
        ));
    }
    fn offline(&self, prefix: &str) {
        self.routes.lock().unwrap().push((
            prefix.to_string(),
            Err(TransportError::Connect("down".into())),
        ));
    }
    fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

impl Transport for Routes {
    async fn get(&self, req: Request) -> Result<Response, TransportError> {
        self.seen.lock().unwrap().push(req.url.clone());
        let routes = self.routes.lock().unwrap();
        for (prefix, resp) in routes.iter() {
            if req.url.starts_with(prefix.as_str()) {
                return resp.clone();
            }
        }
        Ok(Response {
            status: 404,
            headers: vec![],
            body: vec![],
        })
    }
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name),
    )
    .unwrap()
}

fn jpeg(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_pixel(w, h, image::Rgb([200, 30, 30]));
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
    out.into_inner()
}

const MZ: &str = "https://is1-ssl.mzstatic.com/image/thumb/Music115/v4/42/58/f7/4258f7bb-eb5b-62b8-573d-6200df0fe3e1/093624917731.jpg/";
const MCR_RELEASE: &str = "9108adbb-b065-408b-9f59-c1af1f4a241a";

fn mcr() -> AlbumQuery {
    AlbumQuery {
        barcode: Some("093624861522".into()),
        artist: "My Chemical Romance".into(),
        album: "Three Cheers for Sweet Revenge".into(),
        track_count: 13,
        release_id: Some(MCR_RELEASE.into()),
        release_group_id: Some("rg-1".into()),
    }
}

/// Real Apple answer (7 Dec 2026) for the MCR barcode.
#[tokio::test(start_paused = true)]
async fn apple_by_barcode_at_1200() {
    let net = Routes::default();
    net.add(
        "https://itunes.apple.com/lookup?upc=093624861522&entity=album",
        200,
        fixture("itunes-upc-093624861522.json"),
    );
    net.add(&format!("{MZ}1200x1200bb.jpg"), 200, jpeg(1200, 1200));
    let cover = find_cover(&Client::new(net.clone()), &mcr(), &ArtOptions::default())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cover.source, Source::Apple);
    assert_eq!((cover.width, cover.height), (1200, 1200));
    assert_eq!(cover.mime, "image/jpeg");
    assert_eq!(cover.extension(), "jpg");
    // The barcode hit is taken without searching.
    assert_eq!(net.seen().len(), 2);
}

/// Real Apple search answer for BMTH (no barcode on the disc).
#[tokio::test(start_paused = true)]
async fn apple_by_search_when_there_is_no_barcode() {
    let net = Routes::default();
    net.add(
        "https://itunes.apple.com/search?term=Bring+Me+the+Horizon+POST+HUMAN%3A+SURVIVAL+HORROR&entity=album&limit=10&country=AU",
        200,
        fixture("itunes-search-bmth.json"),
    );
    net.add("https://is1-ssl.mzstatic.com/", 200, jpeg(1200, 1200));
    let q = AlbumQuery {
        artist: "Bring Me the Horizon".into(),
        album: "POST HUMAN: SURVIVAL HORROR".into(),
        track_count: 9,
        ..AlbumQuery::default()
    };
    let opts = ArtOptions {
        country: "AU".into(),
        ..ArtOptions::default()
    };
    let cover = find_cover(&Client::new(net.clone()), &q, &opts)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cover.source, Source::Apple);
    assert!(
        net.seen()[1].ends_with("/1200x1200bb.jpg"),
        "{:?}",
        net.seen()
    );

    // The same search with a different track count is not trusted.
    let net2 = Routes::default();
    net2.add(
        "https://itunes.apple.com/search",
        200,
        fixture("itunes-search-bmth.json"),
    );
    let q = AlbumQuery {
        track_count: 12,
        ..q
    };
    assert_eq!(
        find_cover(&Client::new(net2), &q, &opts).await.unwrap(),
        None
    );
}

#[tokio::test(start_paused = true)]
async fn small_or_broken_apple_art_falls_back_to_the_cover_art_archive() {
    for apple_image in [
        jpeg(300, 300),
        jpeg(1200, 1000),
        b"<html>error</html>".to_vec(),
    ] {
        let net = Routes::default();
        net.add(
            "https://itunes.apple.com/lookup",
            200,
            fixture("itunes-upc-093624861522.json"),
        );
        net.add(MZ, 200, apple_image);
        net.add(
            &format!("https://coverartarchive.org/release/{MCR_RELEASE}/front-1200"),
            200,
            jpeg(1200, 1180),
        );
        let cover = find_cover(&Client::new(net), &mcr(), &ArtOptions::default())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cover.source, Source::CoverArtArchive);
        assert_eq!((cover.width, cover.height), (1200, 1180));
    }
}

#[tokio::test(start_paused = true)]
async fn cover_art_archive_order_and_fallbacks() {
    let net = Routes::default();
    // Release has no 1200 or 500 front; the release group does.
    net.add(
        "https://coverartarchive.org/release-group/rg-1/front-1200",
        200,
        jpeg(1000, 1000),
    );
    let opts = ArtOptions {
        order: SourceOrder::CoverArtArchiveOnly,
        ..ArtOptions::default()
    };
    let cover = find_cover(&Client::new(net.clone()), &mcr(), &opts)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cover.source, Source::CoverArtArchive);
    assert_eq!(
        net.seen(),
        [
            format!("https://coverartarchive.org/release/{MCR_RELEASE}/front-1200"),
            format!("https://coverartarchive.org/release/{MCR_RELEASE}/front-500"),
            "https://coverartarchive.org/release-group/rg-1/front-1200".to_string(),
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn nothing_anywhere_is_none_and_no_network_is_offline() {
    let net = Routes::default();
    assert_eq!(
        find_cover(&Client::new(net), &mcr(), &ArtOptions::default())
            .await
            .unwrap(),
        None
    );

    let net = Routes::default();
    net.offline("https://");
    assert!(matches!(
        find_cover(&Client::new(net), &mcr(), &ArtOptions::default()).await,
        Err(ArtError::Offline(_))
    ));
}

/// M3 acceptance: 20 popular albums, Apple should give 1200x1200 for at
/// least 16, the rest must come from the Cover Art Archive without errors.
/// Album facts come from MusicBrainz search. Live network, about 2 minutes:
/// `cargo test -p sloppy-art --test find_cover -- --ignored --nocapture`.
#[tokio::test]
#[ignore]
async fn live_twenty_popular_albums() {
    const ALBUMS: [(&str, &str); 20] = [
        ("Michael Jackson", "Thriller"),
        ("Fleetwood Mac", "Rumours"),
        ("Nirvana", "Nevermind"),
        ("Adele", "21"),
        ("Taylor Swift", "1989"),
        ("Pink Floyd", "The Dark Side of the Moon"),
        ("Oasis", "(What's the Story) Morning Glory?"),
        ("AC/DC", "Back in Black"),
        ("Green Day", "American Idiot"),
        ("Linkin Park", "Hybrid Theory"),
        ("Radiohead", "OK Computer"),
        ("Amy Winehouse", "Back to Black"),
        ("Coldplay", "A Rush of Blood to the Head"),
        ("Eminem", "The Marshall Mathers LP"),
        ("Queen", "A Night at the Opera"),
        ("Metallica", "Metallica"),
        ("Norah Jones", "Come Away With Me"),
        ("The Killers", "Hot Fuss"),
        ("Arctic Monkeys", "AM"),
        ("Daft Punk", "Random Access Memories"),
    ];
    let client = Client::new(sloppy_net::ReqwestTransport::new().unwrap());
    let opts = ArtOptions::default();
    let (mut apple_1200, mut caa, mut none) = (0, 0, Vec::new());
    for (artist, album) in ALBUMS {
        let q = format!(
            "release:\"{album}\" AND artist:\"{artist}\" AND format:CD AND status:official"
        );
        let url = format!(
            "https://musicbrainz.org/ws/2/release/?query={}&limit=1&fmt=json",
            sloppy_net::query_escape(&q)
        );
        let found: Option<serde_json::Value> = client.get_json(&url, &[]).await.unwrap();
        let r = &found.unwrap()["releases"][0];
        let query = AlbumQuery {
            barcode: r["barcode"].as_str().map(String::from),
            artist: artist.to_string(),
            album: r["title"].as_str().unwrap_or(album).to_string(),
            track_count: u32::try_from(r["track-count"].as_u64().unwrap_or(0)).unwrap(),
            release_id: r["id"].as_str().map(String::from),
            release_group_id: r["release-group"]["id"].as_str().map(String::from),
        };
        let cover = find_cover(&client, &query, &opts).await.unwrap();
        match &cover {
            Some(c) if c.source == Source::Apple && c.width == 1200 => apple_1200 += 1,
            Some(c) if c.source == Source::CoverArtArchive => caa += 1,
            Some(_) => {}
            None => none.push(album),
        }
        println!(
            "{artist} - {album}: {:?}",
            cover.map(|c| (c.source, c.width, c.height))
        );
    }
    println!("Apple 1200: {apple_1200}, CAA: {caa}, none: {none:?}");
    assert!(
        apple_1200 >= 16,
        "Apple gave 1200x1200 for only {apple_1200}"
    );
    assert!(none.is_empty(), "no cover for {none:?}");
}
