//! AccurateRip checked by the app when cyanrip's own lookup failed.
//!
//! [`ArChecked`] wraps any [`Ripper`]. When cyanrip says a disc is not in
//! AccurateRip (or the lookup failed), it fetches the record itself through
//! the shared [`Client`] and judges the logged checksums with
//! [`sloppy_rip::accuraterip`]. The pinned Windows cyanrip gets the URL
//! wrong for about half of all discs (decision 0006); a network blip during
//! cyanrip's lookup is covered the same way.
//!
//! - After `disc_info`, a disc found this way is marked `Found`, so the
//!   fast-first rip (decision 0004) works for it.
//! - After `rip`, every ripped track gets the record's verdict.
//! - Records are kept per disc ID, so a careful re-read of a few tracks
//!   (whose log lacks the full TOC) is judged too.
//!
//! A failed fetch never fails a rip: the result is left as cyanrip gave it.
//!
//! It also measures drive offsets ([`Ripper::find_offset`]) itself, from
//! three tracks read with offset 0, instead of `cyanrip -f` (decision 0006,
//! update of 11 Dec 2026).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use sloppy_net::{Client, Transport};
use sloppy_rip::accuraterip::{ArIds, Entry, Record};
use sloppy_rip::offset_search;
use sloppy_rip::{
    CancellationToken, DiscAccurateRip, DiscInfo, MeasuredOffset, Problem, ProgressLine, RipError,
    RipOutcome, RipRequest, Ripper,
};
use tokio::sync::mpsc;

/// A [`Ripper`] whose AccurateRip results do not depend on cyanrip's lookup.
pub struct ArChecked<R, T: Transport> {
    inner: R,
    client: Client<T>,
    /// Disc ID → its record (`None`: AccurateRip does not have the disc).
    records: Arc<Mutex<HashMap<String, Option<Arc<Record>>>>>,
}

impl<R, T: Transport> ArChecked<R, T> {
    pub fn new(inner: R, client: Client<T>) -> Self {
        Self {
            inner,
            client,
            records: Arc::default(),
        }
    }

    /// The record for `disc`: from the cache, else fetched. `None` when the
    /// disc is unknown to AccurateRip or the lookup failed.
    async fn record(&self, disc: &DiscInfo) -> Option<Arc<Record>> {
        let key = disc.disc_id.clone();
        if let Some(k) = &key
            && let Ok(cache) = self.records.lock()
            && let Some(hit) = cache.get(k)
        {
            return hit.clone();
        }
        let ids = ArIds::from_disc(disc)?;
        let url = ids.url();
        let found = match self.client.get(&url, &[]).await {
            Ok(r) if r.is_success() => match Record::parse(&r.body, &ids) {
                Ok(rec) => Some(Arc::new(rec)),
                Err(e) => {
                    tracing::warn!(%url, error = %e, "AccurateRip record not usable");
                    None
                }
            },
            Ok(r) if r.status == 404 => None,
            Ok(r) => {
                // Not cached: a server error is not an answer.
                tracing::warn!(%url, status = r.status, "AccurateRip lookup failed");
                return None;
            }
            Err(e) => {
                tracing::warn!(%url, error = %e, "AccurateRip lookup failed");
                return None;
            }
        };
        tracing::info!(%ids, found = found.is_some(), "AccurateRip checked by the app");
        if let Some(k) = key
            && let Ok(mut cache) = self.records.lock()
        {
            cache.insert(k, found.clone());
        }
        found
    }
}

/// Check a finished rip's log against AccurateRip when cyanrip could not
/// (for logs read back from disk). Returns whether a record was applied.
pub async fn recheck_log<T: Transport>(client: &Client<T>, log: &mut sloppy_rip::RipLog) -> bool {
    if !unchecked(log.disc.accuraterip) {
        return false;
    }
    let checker = ArChecked::new((), client.clone());
    match checker.record(&log.disc).await {
        Some(rec) => {
            rec.apply_to_log(log);
            true
        }
        None => false,
    }
}

/// cyanrip's answer needs a second opinion.
fn unchecked(state: DiscAccurateRip) -> bool {
    matches!(
        state,
        DiscAccurateRip::NotFound | DiscAccurateRip::Error | DiscAccurateRip::Unknown
    )
}

impl<R, T: Transport> ArChecked<R, T> {
    /// The record for `disc` if it was fetched already (never fetches).
    fn cached(&self, disc: &DiscInfo) -> Option<Arc<Record>> {
        let key = disc.disc_id.as_ref()?;
        self.records.lock().ok()?.get(key).cloned().flatten()
    }
}

impl<R: Ripper, T: Transport> Ripper for ArChecked<R, T> {
    fn salvage(&self, staging_dir: &std::path::Path) -> Option<RipOutcome> {
        let mut outcome = self.inner.salvage(staging_dir)?;
        if unchecked(outcome.log.disc.accuraterip)
            && let Some(rec) = self.cached(&outcome.log.disc)
        {
            rec.apply_to_log(&mut outcome.log);
        }
        Some(outcome)
    }

    async fn disc_info(
        &self,
        drive: &str,
        cancel: CancellationToken,
    ) -> Result<DiscInfo, RipError> {
        let mut disc = self.inner.disc_info(drive, cancel).await?;
        if unchecked(disc.accuraterip) && self.record(&disc).await.is_some() {
            disc.accuraterip = DiscAccurateRip::Found;
        }
        Ok(disc)
    }

    async fn rip(
        &self,
        req: &RipRequest,
        progress: mpsc::UnboundedSender<ProgressLine>,
        cancel: CancellationToken,
    ) -> Result<RipOutcome, RipError> {
        match self.inner.rip(req, progress, cancel).await {
            Ok(mut outcome) => {
                if unchecked(outcome.log.disc.accuraterip)
                    && let Some(rec) = self.record(&outcome.log.disc).await
                {
                    rec.apply_to_log(&mut outcome.log);
                }
                Ok(outcome)
            }
            // Tracks that were ripped before others failed are judged too.
            Err(RipError::Incomplete { missing, mut log }) => {
                if unchecked(log.disc.accuraterip)
                    && let Some(rec) = self.record(&log.disc).await
                {
                    rec.apply_to_log(&mut log);
                }
                Err(RipError::Incomplete { missing, log })
            }
            Err(e) => Err(e),
        }
    }

    /// Measured by the app, not by `cyanrip -f` (whose lookup is wrong on
    /// Windows for half of all discs): see [`measure_offset`].
    async fn find_offset(
        &self,
        drive: &str,
        progress: mpsc::UnboundedSender<ProgressLine>,
        cancel: CancellationToken,
    ) -> Result<MeasuredOffset, RipError> {
        let disc = self.inner.disc_info(drive, cancel.clone()).await?;
        let not_found = |why: &str| RipError::Problem(Problem::OffsetNotFound(why.into()));
        let Some(record) = self.record(&disc).await else {
            return Err(not_found("disc is not in the AccurateRip database"));
        };
        let Some(track) = track_to_measure(&disc, &record) else {
            return Err(not_found(
                "the CD has no track AccurateRip knows between two others",
            ));
        };
        let staging = std::env::temp_dir().join(format!(
            "sloppy-offset-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let req = RipRequest {
            drive: drive.to_string(),
            offset: 0,
            staging_dir: staging.clone(),
            tracks: vec![track - 1, track, track + 1],
            paranoia: 0,
            retries: 5,
            eject_when_done: false,
        };
        let ripped = self.inner.rip(&req, progress, cancel).await;
        let result = match ripped {
            Ok(outcome) => {
                let entries = record.entries_of(track).to_vec();
                let files = outcome.files;
                tokio::task::spawn_blocking(move || measure_offset(&files, track, &entries))
                    .await
                    .map_err(|e| not_found(&e.to_string()))
                    .and_then(|r| r.ok_or_else(|| not_found("no offset matched AccurateRip")))
            }
            Err(e) => Err(e),
        };
        // Only the folder made above, which holds nothing else.
        if let Err(e) = tokio::fs::remove_dir_all(&staging).await {
            tracing::warn!(error = %e, dir = %staging.display(), "offset measuring folder not removed");
        }
        result
    }
}

/// The track to measure on: AccurateRip has entries for it, it has a track
/// either side, and it is long enough for the frame AccurateRip keeps for
/// finding offsets. Of those, the one whose three tracks are shortest to
/// read.
fn track_to_measure(disc: &DiscInfo, record: &Record) -> Option<u32> {
    let frames = |n: u32| {
        let t = disc.tracks.iter().find(|t| t.number == n && !t.is_data)?;
        Some(t.end_lsn? - t.start_lsn? + 1)
    };
    let last = disc.tracks.iter().map(|t| t.number).max()?;
    (2..last)
        .filter(|n| !record.entries_of(*n).is_empty())
        .filter_map(|n| {
            let (a, b, c) = (frames(n - 1)?, frames(n)?, frames(n + 1)?);
            // 451 frames, plus the search range either side; neighbours
            // at least as long as the range.
            (b >= 461 && a >= 5 && c >= 5).then_some((a + b + c, n))
        })
        .min()
        .map(|(_, n)| n)
}

/// Find every offset at which `track` (ripped with offset 0, with its
/// neighbours, as `files`) matches AccurateRip's `entries`.
fn measure_offset(
    files: &[(u32, std::path::PathBuf)],
    track: u32,
    entries: &[Entry],
) -> Option<MeasuredOffset> {
    let read = |n: u32| {
        let path = files.iter().find(|(t, _)| *t == n).map(|(_, p)| p)?;
        sloppy_tags::pcm::cd_frames(path)
            .inspect_err(|e| tracing::warn!(error = %e, "offset measuring could not read a track"))
            .ok()
    };
    let before = read(track - 1)?;
    let this = read(track)?;
    let after = read(track + 1)?;
    let start = before.len();
    let len = this.len();
    let audio: Vec<u32> = before.into_iter().chain(this).chain(after).collect();
    let hits = offset_search::search(entries, &audio, start, len, offset_search::SEARCH_RANGE);
    let best = hits.first()?;
    Some(MeasuredOffset {
        offset: best.offset,
        confidence: best.confidence,
        matches: hits.iter().map(|h| h.offset).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sloppy_net::{Request, Response, TransportError};
    use sloppy_rip::{ArChecksums, RipLog, TrackInfo, Verification};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const STARTS: [i64; 2] = [0, 100];
    const LEADOUT: i64 = 200;

    fn ids() -> ArIds {
        ArIds::from_toc(&STARTS, LEADOUT).unwrap()
    }

    fn disc(state: DiscAccurateRip, ripped: &[u32]) -> DiscInfo {
        let ends = [99, 199];
        DiscInfo {
            disc_id: Some("abc".into()),
            disc_tracks: Some(2),
            accuraterip: state,
            tracks: (1u32..=2)
                .filter(|n| ripped.is_empty() || ripped.contains(n))
                .map(|n| {
                    let i = n as usize - 1;
                    TrackInfo {
                        number: n,
                        start_lsn: Some(STARTS[i]),
                        end_lsn: Some(ends[i]),
                        eac_crc: (!ripped.is_empty()).then_some(1),
                        ar_checksums: ArChecksums {
                            v1: Some(0x10 + n),
                            v2: Some(0xEE),
                            v1_450: None,
                        },
                        verification: if ripped.is_empty() {
                            Verification::Unknown
                        } else {
                            Verification::NotInDatabase
                        },
                        ..TrackInfo::default()
                    }
                })
                .collect(),
            ..DiscInfo::default()
        }
    }

    /// AccurateRip: knows track 1's checksum only.
    struct FakeAr {
        status: u16,
        calls: AtomicUsize,
    }

    struct FakeNet(Arc<FakeAr>);

    impl Transport for FakeNet {
        async fn get(&self, req: Request) -> Result<Response, TransportError> {
            self.0.calls.fetch_add(1, Ordering::SeqCst);
            assert_eq!(req.url, ids().url());
            let i = ids();
            let mut body = vec![i.tracks];
            for x in [i.id1, i.id2, i.cddb] {
                body.extend(x.to_le_bytes());
            }
            for (conf, crc) in [(7u8, 0x11u32), (7, 0x99)] {
                body.push(conf);
                body.extend(crc.to_le_bytes());
                body.extend(0u32.to_le_bytes());
            }
            Ok(Response {
                status: self.0.status,
                headers: Vec::new(),
                body: if self.0.status == 200 {
                    body
                } else {
                    Vec::new()
                },
            })
        }
    }

    struct FakeRipper {
        info: DiscInfo,
        ripped: DiscInfo,
    }

    impl Ripper for FakeRipper {
        async fn disc_info(&self, _: &str, _: CancellationToken) -> Result<DiscInfo, RipError> {
            Ok(self.info.clone())
        }
        async fn rip(
            &self,
            _: &RipRequest,
            _: mpsc::UnboundedSender<ProgressLine>,
            _: CancellationToken,
        ) -> Result<RipOutcome, RipError> {
            Ok(RipOutcome {
                log: RipLog {
                    disc: self.ripped.clone(),
                    ..RipLog::default()
                },
                log_file: "rip.log".into(),
                cue_file: None,
                files: Vec::new(),
            })
        }
        async fn find_offset(
            &self,
            _: &str,
            _: mpsc::UnboundedSender<ProgressLine>,
            _: CancellationToken,
        ) -> Result<MeasuredOffset, RipError> {
            Err(RipError::InvalidRequest("not here".into()))
        }
    }

    fn checked(
        status: u16,
        info: DiscInfo,
        ripped: DiscInfo,
    ) -> (ArChecked<FakeRipper, FakeNet>, Arc<FakeAr>) {
        let ar = Arc::new(FakeAr {
            status,
            calls: AtomicUsize::new(0),
        });
        let client = Client::with(
            FakeNet(Arc::clone(&ar)),
            "test".into(),
            [],
            sloppy_net::RetryPolicy::default(),
        );
        (ArChecked::new(FakeRipper { info, ripped }, client), ar)
    }

    fn req() -> RipRequest {
        RipRequest {
            drive: "D:".into(),
            offset: 6,
            staging_dir: "x".into(),
            tracks: vec![2],
            paranoia: 3,
            retries: 10,
            eject_when_done: false,
        }
    }

    #[tokio::test]
    async fn a_disc_cyanrip_missed_is_found_and_verified() {
        let (r, ar) = checked(
            200,
            disc(DiscAccurateRip::NotFound, &[]),
            // A re-read of track 2 only: its log has no full TOC.
            disc(DiscAccurateRip::NotFound, &[2]),
        );
        let info = r.disc_info("D:", CancellationToken::new()).await.unwrap();
        assert_eq!(info.accuraterip, DiscAccurateRip::Found);

        let (tx, _rx) = mpsc::unbounded_channel();
        let out = r.rip(&req(), tx, CancellationToken::new()).await.unwrap();
        assert_eq!(out.log.disc.accuraterip, DiscAccurateRip::Found);
        assert_eq!(
            out.log.disc.tracks[0].verification,
            Verification::NotMatched,
            "track 2's checksum is not in the record"
        );
        assert_eq!(out.log.summary.accurate, Some((0, 1)));
        assert_eq!(
            ar.calls.load(Ordering::SeqCst),
            1,
            "the record is fetched once"
        );
    }

    #[tokio::test]
    async fn a_full_rip_is_judged_from_its_own_toc() {
        let (r, _) = checked(
            200,
            disc(DiscAccurateRip::NotFound, &[]),
            disc(DiscAccurateRip::NotFound, &[1, 2]),
        );
        let (tx, _rx) = mpsc::unbounded_channel();
        let out = r.rip(&req(), tx, CancellationToken::new()).await.unwrap();
        assert!(matches!(
            out.log.disc.tracks[0].verification,
            Verification::Verified { confidence: 7, .. }
        ));
        assert_eq!(out.log.summary.accurate, Some((1, 2)));
    }

    #[tokio::test]
    async fn unknown_discs_and_cyanrips_own_results_are_left_alone() {
        let (r, ar) = checked(
            404,
            disc(DiscAccurateRip::NotFound, &[]),
            disc(DiscAccurateRip::NotFound, &[1, 2]),
        );
        let info = r.disc_info("D:", CancellationToken::new()).await.unwrap();
        assert_eq!(info.accuraterip, DiscAccurateRip::NotFound);
        let (tx, _rx) = mpsc::unbounded_channel();
        let out = r.rip(&req(), tx, CancellationToken::new()).await.unwrap();
        assert_eq!(
            out.log.disc.tracks[0].verification,
            Verification::NotInDatabase
        );
        assert_eq!(ar.calls.load(Ordering::SeqCst), 1, "a 404 is remembered");

        let (r, ar) = checked(
            200,
            disc(DiscAccurateRip::Found, &[]),
            disc(DiscAccurateRip::Found, &[1, 2]),
        );
        r.disc_info("D:", CancellationToken::new()).await.unwrap();
        let (tx, _rx) = mpsc::unbounded_channel();
        let out = r.rip(&req(), tx, CancellationToken::new()).await.unwrap();
        assert_eq!(
            out.log.disc.tracks[0].verification,
            Verification::NotInDatabase
        );
        assert_eq!(
            ar.calls.load(Ordering::SeqCst),
            0,
            "cyanrip found it itself"
        );
    }

    /// On a real rip (git-ignored test data):
    /// `SLOPPY_OFFSET_RIP=<disc folder> SLOPPY_OFFSET_DBAR=<its dBAR file>
    /// cargo test -p sloppy-core -- --ignored real_rip`. Optional:
    /// `SLOPPY_OFFSET_TOC` (a log with the whole disc, when the rip has only
    /// some tracks), `SLOPPY_OFFSET_TRACK` (the track to measure) and
    /// `SLOPPY_OFFSET_EXPECT` (the offset that must be among the matches;
    /// default 0, for rips already corrected).
    ///
    /// Run 11 Dec 2026: the five test rips (corrected by +6) all have 0 among
    /// their matches; a live offset-0 read of MCR tracks 1 to 3 on the
    /// GP60NB50 has +6.
    #[test]
    #[ignore = "needs a real rip and its AccurateRip record"]
    fn real_rip_offsets() {
        let var = |k: &str| std::env::var(k).ok();
        let dir = std::path::PathBuf::from(var("SLOPPY_OFFSET_RIP").unwrap());
        let toc = var("SLOPPY_OFFSET_TOC").map_or(dir.join("rip.log"), Into::into);
        let log = sloppy_rip::parse::parse_report(&std::fs::read_to_string(toc).unwrap());
        let ids = ArIds::from_disc(&log.disc).unwrap();
        let rec = Record::parse(
            &std::fs::read(var("SLOPPY_OFFSET_DBAR").unwrap()).unwrap(),
            &ids,
        )
        .unwrap();
        let track = var("SLOPPY_OFFSET_TRACK")
            .map(|t| t.parse().unwrap())
            .unwrap_or_else(|| track_to_measure(&log.disc, &rec).unwrap());
        let files: Vec<(u32, std::path::PathBuf)> = (track - 1..=track + 1)
            .map(|n| (n, dir.join(format!("{n:02}.flac"))))
            .collect();
        let m = measure_offset(&files, track, rec.entries_of(track)).unwrap();
        println!("track {track}: {m:?}");
        let expect: i32 = var("SLOPPY_OFFSET_EXPECT").map_or(0, |e| e.parse().unwrap());
        assert!(m.matches.contains(&expect), "{m:?}");
    }
}
