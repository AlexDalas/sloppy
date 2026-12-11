//! MusicBrainz lookups against a fake transport (no network).
#![allow(clippy::unwrap_used)] // test code

use std::path::Path;
use std::sync::{Arc, Mutex};

use sloppy_meta::MusicBrainz;
use sloppy_net::{Client, Request, Response, Transport, TransportError};

#[derive(Clone, Default)]
struct Fake {
    seen: Arc<Mutex<Vec<Request>>>,
    status: u16,
    body: Vec<u8>,
}

impl Transport for Fake {
    async fn get(&self, req: Request) -> Result<Response, TransportError> {
        self.seen.lock().unwrap().push(req);
        Ok(Response {
            status: self.status,
            headers: vec![],
            body: self.body.clone(),
        })
    }
}

fn fixture() -> Vec<u8> {
    std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/musicbrainz/discid-CcIn7Q4pv122cwPiqQxlcmga9.s-.json"),
    )
    .unwrap()
}

#[tokio::test]
async fn disc_lookup_url_and_answer() {
    let fake = Fake {
        status: 200,
        body: fixture(),
        ..Fake::default()
    };
    let mb = MusicBrainz::new(Client::new(fake.clone()));
    let releases = mb
        .lookup_disc("CcIn7Q4pv122cwPiqQxlcmga9.s-", Some("1+13+178845+150"))
        .await
        .unwrap();
    assert_eq!(releases.len(), 5);

    let seen = fake.seen.lock().unwrap();
    let url = &seen[0].url;
    assert!(url.starts_with("https://musicbrainz.org/ws/2/discid/CcIn7Q4pv122cwPiqQxlcmga9.s-?"));
    assert!(url.contains("inc=artists+recordings+release-groups+labels+isrcs+artist-credits&"));
    assert!(
        !url.contains("+media"),
        "media is rejected for discid lookups"
    );
    assert!(url.contains("cdstubs=no"));
    assert!(url.ends_with("&toc=1+13+178845+150"));
    assert!(
        seen[0]
            .headers
            .contains(&("Accept".into(), "application/json".into()))
    );
}

#[tokio::test]
async fn unknown_disc_is_an_empty_list() {
    let fake = Fake {
        status: 404,
        body: br#"{"error":"Not Found"}"#.to_vec(),
        ..Fake::default()
    };
    let mb = MusicBrainz::new(Client::new(fake));
    assert!(mb.lookup_disc("nope-", None).await.unwrap().is_empty());
}
