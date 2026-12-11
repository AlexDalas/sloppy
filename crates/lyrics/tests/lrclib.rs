//! LRCLIB lookups against a fake network with real answers (7 Dec 2026).
#![allow(clippy::unwrap_used)] // test code

use std::path::Path;
use std::sync::{Arc, Mutex};

use sloppy_lyrics::{Lyrics, LyricsQuery, candidates, find_lyrics};
use sloppy_net::{Client, Request, Response, Transport, TransportError};

/// (URL prefix, status, body).
type Route = (String, u16, Vec<u8>);

#[derive(Clone, Default)]
struct Routes {
    routes: Arc<Mutex<Vec<Route>>>,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Routes {
    fn add(&self, prefix: &str, status: u16, body: Vec<u8>) {
        self.routes
            .lock()
            .unwrap()
            .push((prefix.to_string(), status, body));
    }
}

impl Transport for Routes {
    async fn get(&self, req: Request) -> Result<Response, TransportError> {
        self.seen.lock().unwrap().push(req.url.clone());
        let routes = self.routes.lock().unwrap();
        let (status, body) = routes
            .iter()
            .find(|(p, _, _)| req.url.starts_with(p.as_str()))
            .map(|(_, s, b)| (*s, b.clone()))
            .unwrap_or((404, b"{\"name\":\"TrackNotFound\"}".to_vec()));
        Ok(Response {
            status,
            headers: vec![],
            body,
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

fn helena(duration_secs: u32) -> LyricsQuery {
    LyricsQuery {
        title: "Helena".into(),
        artist: "My Chemical Romance".into(),
        album: "Three Cheers for Sweet Revenge".into(),
        duration_secs,
    }
}

#[tokio::test(start_paused = true)]
async fn get_and_search_are_ranked_by_length() {
    let net = Routes::default();
    net.add(
        "https://lrclib.net/api/get?",
        200,
        fixture("get-helena.json"),
    );
    net.add(
        "https://lrclib.net/api/search?",
        200,
        fixture("search-helena.json"),
    );
    let all = candidates(&Client::new(net.clone()), &helena(204))
        .await
        .unwrap();
    assert_eq!(
        net.seen.lock().unwrap().as_slice(),
        [
            "https://lrclib.net/api/get?track_name=Helena&artist_name=My+Chemical+Romance&album_name=Three+Cheers+for+Sweet+Revenge&duration=204",
            "https://lrclib.net/api/search?track_name=Helena&artist_name=My+Chemical+Romance"
        ]
    );
    let ids: Vec<i64> = all.iter().map(|c| c.id).collect();
    assert!(ids.contains(&563_164), "get's record is in the list once");
    assert_eq!(ids.iter().filter(|i| **i == 563_164).count(), 1);
    // LRCLIB's own pick (/api/get) is 206 s; a 203 s "Helena" fits better.
    let best = &all[0];
    assert!(best.fits && best.is_synced());
    assert_eq!(best.title, "Helena");
    assert_eq!(best.off_by, Some(1.0), "{best:?}");
    assert!(all.iter().any(|c| !c.fits), "far records are still listed");

    let got = find_lyrics(&Client::new(net), &helena(204)).await.unwrap();
    assert_eq!(got, best.lyrics);
}

#[tokio::test(start_paused = true)]
async fn search_when_get_finds_nothing() {
    let net = Routes::default();
    net.add(
        "https://lrclib.net/api/search?",
        200,
        fixture("search-helena.json"),
    );
    let got = find_lyrics(&Client::new(net.clone()), &helena(204))
        .await
        .unwrap();
    assert!(matches!(got, Lyrics::Synced(_)), "{got:?}");
    let seen = net.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    assert_eq!(
        seen[1],
        "https://lrclib.net/api/search?track_name=Helena&artist_name=My+Chemical+Romance"
    );

    // Nothing within 2 s of the length: no lyrics rather than wrong ones.
    let got = find_lyrics(&Client::new(net), &helena(400)).await.unwrap();
    assert_eq!(got, Lyrics::NotFound);
}

#[tokio::test(start_paused = true)]
async fn instrumental_writes_nothing() {
    let net = Routes::default();
    net.add(
        "https://lrclib.net/api/get?",
        200,
        fixture("get-orion.json"),
    );
    let q = LyricsQuery {
        title: "Orion".into(),
        artist: "Metallica".into(),
        album: "Master of Puppets".into(),
        duration_secs: 507,
    };
    let got = find_lyrics(&Client::new(net), &q).await.unwrap();
    assert_eq!(got, Lyrics::Instrumental);
    assert_eq!(got.text(), None);
}

#[tokio::test(start_paused = true)]
async fn not_found_anywhere() {
    let net = Routes::default();
    net.add("https://lrclib.net/api/search?", 200, b"[]".to_vec());
    let got = find_lyrics(&Client::new(net), &helena(204)).await.unwrap();
    assert_eq!(got, Lyrics::NotFound);
}
