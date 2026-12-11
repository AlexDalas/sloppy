//! Client behaviour against a scripted fake transport, on tokio's paused
//! clock (the mock clock): no real network, no real waiting.
#![allow(clippy::unwrap_used)] // test code

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sloppy_net::{
    Client, HostPolicy, NetError, Request, Response, RetryPolicy, Transport, TransportError,
};
use tokio::time::Instant;

type Reply = Result<Response, TransportError>;

#[derive(Clone, Default)]
struct Fake {
    replies: Arc<Mutex<VecDeque<Reply>>>,
    seen: Arc<Mutex<Vec<(Instant, Request)>>>,
}

impl Fake {
    fn reply(&self, r: Reply) {
        self.replies.lock().unwrap().push_back(r);
    }
    fn times(&self) -> Vec<Instant> {
        let mut t: Vec<_> = self.seen.lock().unwrap().iter().map(|(t, _)| *t).collect();
        t.sort();
        t
    }
}

impl Transport for Fake {
    async fn get(&self, req: Request) -> Reply {
        self.seen.lock().unwrap().push((Instant::now(), req));
        // Unscripted requests succeed.
        self.replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Ok(ok(b"{}")))
    }
}

fn ok(body: &[u8]) -> Response {
    Response {
        status: 200,
        headers: vec![],
        body: body.to_vec(),
    }
}

fn status(code: u16, retry_after: Option<&str>) -> Response {
    Response {
        status: code,
        headers: retry_after
            .map(|v| vec![("Retry-After".to_string(), v.to_string())])
            .unwrap_or_default(),
        body: vec![],
    }
}

const MB: &str = "https://musicbrainz.org/ws/2/discid/abc";

fn assert_spaced(times: &[Instant], min: Duration) {
    for w in times.windows(2) {
        assert!(w[1] - w[0] >= min, "requests {:?} apart", w[1] - w[0]);
    }
}

/// M2 acceptance: MusicBrainz never gets more than 1 request per second.
#[tokio::test(start_paused = true)]
async fn musicbrainz_is_never_asked_more_than_once_per_second() {
    let fake = Fake::default();
    let client = Client::new(fake.clone());

    // In sequence...
    for _ in 0..5 {
        client.get(MB, &[]).await.unwrap();
    }
    // ...and all at once from several tasks.
    let tasks: Vec<_> = (0..10)
        .map(|_| {
            let c = client.clone();
            tokio::spawn(async move { c.get(MB, &[]).await })
        })
        .collect();
    for t in tasks {
        t.await.unwrap().unwrap();
    }

    let times = fake.times();
    assert_eq!(times.len(), 15);
    assert_spaced(&times, Duration::from_secs(1));
    // And not slower than needed: 15 requests take 14 s.
    assert_eq!(times[14] - times[0], Duration::from_secs(14));
}

#[tokio::test(start_paused = true)]
async fn retries_count_against_the_rate_limit_too() {
    let fake = Fake::default();
    let client = Client::new(fake.clone());
    fake.reply(Ok(status(503, None)));
    fake.reply(Ok(status(503, Some("0"))));
    client.get(MB, &[]).await.unwrap();
    assert_spaced(&fake.times(), Duration::from_secs(1));
}

#[tokio::test(start_paused = true)]
async fn other_hosts_are_not_held_up_by_musicbrainz() {
    let fake = Fake::default();
    let client = Client::new(fake.clone());
    let start = Instant::now();
    client.get(MB, &[]).await.unwrap();
    client.get(MB, &[]).await.unwrap();
    let t = Instant::now();
    client
        .get("https://archive.org/download/x", &[])
        .await
        .unwrap();
    client
        .get("https://archive.org/download/x", &[])
        .await
        .unwrap();
    assert_eq!(Instant::now() - t, Duration::ZERO);
    assert_eq!(t - start, Duration::from_secs(1));
}

#[tokio::test(start_paused = true)]
async fn apple_and_lrclib_are_spaced_out() {
    let fake = Fake::default();
    let client = Client::new(fake.clone());
    for _ in 0..3 {
        client
            .get("https://itunes.apple.com/search?term=x", &[])
            .await
            .unwrap();
    }
    for _ in 0..3 {
        client
            .get("https://lrclib.net/api/get?x", &[])
            .await
            .unwrap();
    }
    let t = fake.times();
    assert_eq!(t[2] - t[0], Duration::from_secs(6));
    assert_eq!(t[5] - t[3], Duration::from_millis(1400));
}

#[tokio::test(start_paused = true)]
async fn retry_after_is_honoured() {
    let fake = Fake::default();
    let client = Client::new(fake.clone());
    fake.reply(Ok(status(503, Some("5"))));
    fake.reply(Ok(ok(b"done")));
    let resp = client.get(MB, &[]).await.unwrap();
    assert_eq!(resp.body, b"done");
    let t = fake.times();
    assert_eq!(t[1] - t[0], Duration::from_secs(5));
}

#[tokio::test(start_paused = true)]
async fn a_long_retry_after_is_reported_not_waited() {
    let fake = Fake::default();
    let client = Client::new(fake.clone());
    fake.reply(Ok(status(429, Some("3600"))));
    let err = client.get(MB, &[]).await.unwrap_err();
    assert_eq!(
        err,
        NetError::Busy {
            host: "musicbrainz.org".into(),
            wait: Duration::from_secs(3600)
        }
    );
    assert_eq!(fake.times().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn busy_without_retry_after_backs_off_then_gives_up() {
    let fake = Fake::default();
    let client = Client::new(fake.clone());
    for _ in 0..4 {
        fake.reply(Ok(status(503, None)));
    }
    let err = client.get(MB, &[]).await.unwrap_err();
    assert!(matches!(err, NetError::Busy { .. }), "{err:?}");
    let t = fake.times();
    assert_eq!(t.len(), 4);
    // 1 s, 2 s, 4 s between attempts.
    assert_eq!(t[1] - t[0], Duration::from_secs(1));
    assert_eq!(t[2] - t[1], Duration::from_secs(2));
    assert_eq!(t[3] - t[2], Duration::from_secs(4));
}

#[tokio::test(start_paused = true)]
async fn no_connection_is_offline() {
    let fake = Fake::default();
    let client = Client::with(
        fake.clone(),
        "test".into(),
        [],
        RetryPolicy {
            max_attempts: 2,
            ..RetryPolicy::default()
        },
    );
    fake.reply(Err(TransportError::Connect("refused".into())));
    fake.reply(Err(TransportError::Timeout));
    let err = client.get("https://example.com/", &[]).await.unwrap_err();
    assert_eq!(
        err,
        NetError::Offline {
            host: "example.com".into()
        }
    );
}

#[tokio::test(start_paused = true)]
async fn not_found_is_none_and_errors_are_not_retried() {
    let fake = Fake::default();
    let client = Client::new(fake.clone());
    fake.reply(Ok(status(404, None)));
    let got: Option<serde_json::Value> = client.get_json(MB, &[]).await.unwrap();
    assert_eq!(got, None);

    fake.reply(Ok(status(400, None)));
    let err = client
        .get_json::<serde_json::Value>(MB, &[])
        .await
        .unwrap_err();
    assert!(matches!(err, NetError::Status { status: 400, .. }));
    assert_eq!(fake.times().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn sends_the_user_agent_and_extra_headers() {
    let fake = Fake::default();
    let client = Client::with(
        fake.clone(),
        "SloppyCDOrganiser/0.1.0 ( test )".into(),
        [(
            "musicbrainz.org".to_string(),
            HostPolicy {
                min_interval: Duration::from_secs(1),
            },
        )],
        RetryPolicy::default(),
    );
    client
        .get(MB, &[("Accept", "application/json")])
        .await
        .unwrap();
    let seen = fake.seen.lock().unwrap();
    let h = &seen[0].1.headers;
    assert!(h.contains(&(
        "User-Agent".to_string(),
        "SloppyCDOrganiser/0.1.0 ( test )".to_string()
    )));
    assert!(h.contains(&("Accept".to_string(), "application/json".to_string())));
}

#[test]
fn default_user_agent_names_the_app_and_never_an_email() {
    let ua = sloppy_core_api::user_agent();
    assert!(ua.starts_with("SloppyCDOrganiser/"), "{ua}");
    assert!(!ua.contains('@'), "{ua}");
}
