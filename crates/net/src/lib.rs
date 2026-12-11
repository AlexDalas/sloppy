//! The one HTTP client the app uses.
//!
//! - Every request goes through [`Client`], which sends the app's User-Agent,
//!   spaces requests per host ([`HostPolicy`], MusicBrainz: 1 per second),
//!   honours `Retry-After` and backs off on busy/unavailable answers.
//! - The network itself is behind the [`Transport`] trait: [`ReqwestTransport`]
//!   in the app, a fake in tests.
//! - Time comes from `tokio::time`, so tests run on tokio's paused clock (the
//!   mock clock) and never sleep for real.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use serde::de::DeserializeOwned;
use tokio::time::Instant;

/// MusicBrainz asks for at most one request per second per client.
pub const MUSICBRAINZ_HOST: &str = "musicbrainz.org";
pub const MUSICBRAINZ_INTERVAL: Duration = Duration::from_secs(1);
/// Apple's Search API allows "approximately 20 calls per minute".
pub const ITUNES_HOST: &str = "itunes.apple.com";
pub const ITUNES_INTERVAL: Duration = Duration::from_secs(3);
/// Cover Art Archive answers 503 when rate-limited; one request a second is polite.
pub const COVER_ART_ARCHIVE_HOST: &str = "coverartarchive.org";
pub const COVER_ART_ARCHIVE_INTERVAL: Duration = Duration::from_secs(1);
/// LRCLIB asks for sequential requests with 200–500 ms between them
/// (identified clients get about 90 a minute).
pub const LRCLIB_HOST: &str = "lrclib.net";
pub const LRCLIB_INTERVAL: Duration = Duration::from_millis(700);
/// GnuDB (CDDB): no published limit; one request a second is polite.
pub const GNUDB_HOST: &str = "gnudb.gnudb.org";
pub const GNUDB_INTERVAL: Duration = Duration::from_secs(1);
/// AccurateRip (checked by the app when cyanrip's lookup failed, decision
/// 0006): no published limit; one disc record a second is polite.
pub const ACCURATERIP_HOST: &str = "www.accuraterip.com";
pub const ACCURATERIP_INTERVAL: Duration = Duration::from_secs(1);

/// Spacing for every service the app talks to.
pub fn app_policies() -> Vec<(String, HostPolicy)> {
    [
        (MUSICBRAINZ_HOST, MUSICBRAINZ_INTERVAL),
        (ITUNES_HOST, ITUNES_INTERVAL),
        (COVER_ART_ARCHIVE_HOST, COVER_ART_ARCHIVE_INTERVAL),
        (LRCLIB_HOST, LRCLIB_INTERVAL),
        (GNUDB_HOST, GNUDB_INTERVAL),
        (ACCURATERIP_HOST, ACCURATERIP_INTERVAL),
    ]
    .into_iter()
    .map(|(h, min_interval)| (h.to_string(), HostPolicy { min_interval }))
    .collect()
}

/// A GET request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub url: String,
    pub headers: Vec<(String, String)>,
}

/// A complete response (bodies here are small JSON documents and images).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    /// Header value, matched case-insensitively.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// Decode a JSON body.
    pub fn json<T: DeserializeOwned>(&self, url: &str) -> Result<T, NetError> {
        serde_json::from_slice(&self.body).map_err(|e| NetError::Decode {
            url: url.to_string(),
            message: e.to_string(),
        })
    }
}

/// What can go wrong below HTTP.
#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum TransportError {
    #[error("could not connect: {0}")]
    Connect(String),
    #[error("timed out")]
    Timeout,
    #[error("{0}")]
    Other(String),
}

/// The network edge. Implemented by [`ReqwestTransport`] and by test fakes.
pub trait Transport: Send + Sync + 'static {
    fn get(&self, req: Request) -> impl Future<Output = Result<Response, TransportError>> + Send;
}

/// Errors callers see. The app turns them into plain words.
#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum NetError {
    #[error("no connection to {host}")]
    Offline { host: String },
    #[error("{host} is busy; try again in {} s", wait.as_secs())]
    Busy { host: String, wait: Duration },
    #[error("not a valid web address: {0}")]
    BadUrl(String),
    #[error("{url} answered with HTTP {status}")]
    Status { url: String, status: u16 },
    #[error("could not read the answer from {url}: {message}")]
    Decode { url: String, message: String },
    #[error("could not set up the HTTP client: {0}")]
    Setup(String),
}

/// Spacing rule for one host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostPolicy {
    /// Minimum time between the starts of two requests.
    pub min_interval: Duration,
}

/// How hard to try before giving up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Total attempts, including the first.
    pub max_attempts: u32,
    /// Backoff after the first failure; doubles each time.
    pub base_backoff: Duration,
    pub max_backoff: Duration,
    /// A `Retry-After` longer than this is reported as [`NetError::Busy`]
    /// instead of waited out.
    pub max_retry_after: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 4,
            base_backoff: Duration::from_secs(1),
            max_backoff: Duration::from_secs(30),
            max_retry_after: Duration::from_secs(120),
        }
    }
}

/// The shared client. Cheap to clone; clones share rate limits.
pub struct Client<T: Transport> {
    inner: Arc<Inner<T>>,
}

impl<T: Transport> Clone for Client<T> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

struct Inner<T> {
    transport: T,
    user_agent: String,
    policies: HashMap<String, HostPolicy>,
    retry: RetryPolicy,
    /// Earliest start time of the next request, per host.
    next_slot: Mutex<HashMap<String, Instant>>,
}

impl<T: Transport> Client<T> {
    /// A client with the app's User-Agent and every service's spacing
    /// ([`app_policies`]).
    pub fn new(transport: T) -> Self {
        Self::with(
            transport,
            sloppy_core_api::user_agent(),
            app_policies(),
            RetryPolicy::default(),
        )
    }

    pub fn with(
        transport: T,
        user_agent: String,
        policies: impl IntoIterator<Item = (String, HostPolicy)>,
        retry: RetryPolicy,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                transport,
                user_agent,
                policies: policies.into_iter().collect(),
                retry,
                next_slot: Mutex::new(HashMap::new()),
            }),
        }
    }

    pub fn user_agent(&self) -> &str {
        &self.inner.user_agent
    }

    /// GET `url`. Busy answers (429, 502, 503, 504) and connection failures
    /// are retried; any other status, including 404, is returned for the
    /// caller to judge.
    pub async fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<Response, NetError> {
        let host = host_of(url)?;
        let mut req = Request {
            url: url.to_string(),
            headers: vec![("User-Agent".into(), self.inner.user_agent.clone())],
        };
        req.headers
            .extend(headers.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        let retry = self.inner.retry;

        for attempt in 1..=retry.max_attempts {
            let last = attempt == retry.max_attempts;
            self.wait_turn(&host).await;
            match self.inner.transport.get(req.clone()).await {
                Ok(resp) if is_busy(resp.status) => {
                    let wait = retry_after(&resp).unwrap_or_else(|| backoff(retry, attempt));
                    tracing::info!(%url, status = resp.status, wait_s = wait.as_secs_f32(), attempt, "server busy");
                    if last || wait > retry.max_retry_after {
                        return Err(NetError::Busy { host, wait });
                    }
                    self.push_back(&host, wait);
                }
                Ok(resp) => return Ok(resp),
                Err(e @ (TransportError::Connect(_) | TransportError::Timeout)) => {
                    tracing::info!(%url, error = %e, attempt, "request failed");
                    if last {
                        return Err(NetError::Offline { host });
                    }
                    self.push_back(&host, backoff(retry, attempt));
                }
                Err(TransportError::Other(m)) => {
                    tracing::warn!(%url, error = %m, "request failed");
                    return Err(NetError::Offline { host });
                }
            }
        }
        // max_attempts == 0
        Err(NetError::Offline { host })
    }

    /// GET and decode JSON. `Ok(None)` for 404 (e.g. an unknown disc ID).
    pub async fn get_json<D: DeserializeOwned>(
        &self,
        url: &str,
        headers: &[(&str, &str)],
    ) -> Result<Option<D>, NetError> {
        let resp = self.get(url, headers).await?;
        match resp.status {
            404 => Ok(None),
            s if (200..300).contains(&s) => resp.json(url).map(Some),
            status => Err(NetError::Status {
                url: url.to_string(),
                status,
            }),
        }
    }

    /// Wait until this host may be asked again, and book the next slot.
    async fn wait_turn(&self, host: &str) {
        let interval = self
            .inner
            .policies
            .get(host)
            .map_or(Duration::ZERO, |p| p.min_interval);
        let start = {
            let mut slots = self
                .inner
                .next_slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let now = Instant::now();
            let start = slots.get(host).copied().map_or(now, |s| s.max(now));
            slots.insert(host.to_string(), start + interval);
            start
        };
        tokio::time::sleep_until(start).await;
    }

    /// Nobody asks this host again before `wait` has passed.
    fn push_back(&self, host: &str, wait: Duration) {
        let mut slots = self
            .inner
            .next_slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let until = Instant::now() + wait;
        let slot = slots.entry(host.to_string()).or_insert(until);
        *slot = (*slot).max(until);
    }
}

fn is_busy(status: u16) -> bool {
    matches!(status, 429 | 502 | 503 | 504)
}

fn backoff(retry: RetryPolicy, attempt: u32) -> Duration {
    let factor = 1u32 << attempt.saturating_sub(1).min(16);
    retry
        .base_backoff
        .saturating_mul(factor)
        .min(retry.max_backoff)
}

/// `Retry-After` as seconds or an HTTP date.
pub fn retry_after(resp: &Response) -> Option<Duration> {
    let v = resp.header("Retry-After")?.trim();
    if let Ok(secs) = v.parse::<u64>() {
        return Some(Duration::from_secs(secs));
    }
    let when = httpdate::parse_http_date(v).ok()?;
    Some(
        when.duration_since(SystemTime::now())
            .unwrap_or(Duration::ZERO),
    )
}

/// Lower-case host name of an http(s) URL.
pub fn host_of(url: &str) -> Result<String, NetError> {
    let parsed = reqwest::Url::parse(url).map_err(|_| NetError::BadUrl(url.to_string()))?;
    match (parsed.scheme(), parsed.host_str()) {
        ("http" | "https", Some(h)) => Ok(h.to_ascii_lowercase()),
        _ => Err(NetError::BadUrl(url.to_string())),
    }
}

/// The real network, via reqwest (rustls).
pub struct ReqwestTransport {
    client: reqwest::Client,
}

impl ReqwestTransport {
    pub fn new() -> Result<Self, NetError> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|e| NetError::Setup(e.to_string()))?;
        Ok(Self { client })
    }
}

impl Transport for ReqwestTransport {
    async fn get(&self, req: Request) -> Result<Response, TransportError> {
        let mut builder = self.client.get(&req.url);
        for (k, v) in &req.headers {
            builder = builder.header(k, v);
        }
        let resp = builder.send().await.map_err(map_reqwest)?;
        let status = resp.status().as_u16();
        let headers = resp
            .headers()
            .iter()
            .filter_map(|(k, v)| Some((k.to_string(), v.to_str().ok()?.to_string())))
            .collect();
        let body = resp.bytes().await.map_err(map_reqwest)?.to_vec();
        Ok(Response {
            status,
            headers,
            body,
        })
    }
}

fn map_reqwest(e: reqwest::Error) -> TransportError {
    // reqwest's message ("error sending request for url ...") hides the
    // cause; keep the whole chain for the log.
    let mut msg = e.to_string();
    let mut cause = std::error::Error::source(&e);
    while let Some(c) = cause {
        msg.push_str(": ");
        msg.push_str(&c.to_string());
        cause = c.source();
    }
    if e.is_timeout() {
        TransportError::Timeout
    } else if e.is_connect() || e.is_request() {
        // A request that could not be sent (connection reset or closed by
        // a busy server) is worth another try, like a failed connect.
        TransportError::Connect(msg)
    } else {
        TransportError::Other(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_and_retry_after() {
        assert_eq!(
            host_of("https://MusicBrainz.org/ws/2/discid/x?fmt=json").unwrap(),
            "musicbrainz.org"
        );
        assert!(host_of("ftp://example.com/").is_err());
        assert!(host_of("not a url").is_err());

        let r = |v: &str| Response {
            status: 503,
            headers: vec![("retry-after".into(), v.into())],
            body: vec![],
        };
        assert_eq!(retry_after(&r("7")), Some(Duration::from_secs(7)));
        // A date in the past means "now".
        assert_eq!(
            retry_after(&r("Wed, 21 Oct 2015 07:28:00 GMT")),
            Some(Duration::ZERO)
        );
        assert_eq!(retry_after(&r("soon")), None);
    }

    #[test]
    fn backoff_doubles_and_caps() {
        let p = RetryPolicy::default();
        assert_eq!(backoff(p, 1), Duration::from_secs(1));
        assert_eq!(backoff(p, 2), Duration::from_secs(2));
        assert_eq!(backoff(p, 3), Duration::from_secs(4));
        assert_eq!(backoff(p, 30), Duration::from_secs(30));
    }
}

/// Encode a query-string value (`application/x-www-form-urlencoded`: space
/// becomes `+`, everything but letters, digits and `-._*` is percent-encoded).
pub fn query_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len() * 3);
    for b in value.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'*' => {
                out.push(char::from(b))
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod query_tests {
    #[test]
    fn escapes_like_a_form() {
        assert_eq!(
            super::query_escape("Give ’Em Hell, Kid & AC/DC"),
            "Give+%E2%80%99Em+Hell%2C+Kid+%26+AC%2FDC"
        );
    }
}
