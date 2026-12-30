//! Preflight (v1 fork Phase 3), ported from `backend/Services/PreflightOrchestrator.cs`,
//! `PreflightCache.cs`, `PreflightSessionRegistry.cs`, `PlaybackFastVerifier.cs` and
//! `backend/Services/CandidateNegativeCache.cs`: after a profile search, background-verify
//! the top candidates (fetch NZB, STAT/BODY-probe sample segments on the Usenet providers)
//! so the play path can skip dead releases. Warden fingerprints feed in via `Warden`.

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use infinidysk_core::redact;
use infinidysk_nntp::{Client, Demand, Error as NntpError, Expect, Progress, Workload};
use infinidysk_profiles::cache::Candidate;
use infinidysk_profiles::hits::HitType;
use infinidysk_profiles::preferred;
use infinidysk_queue::nzb;
use infinidysk_stream::{Cache, HealedGeometry};

use crate::config::ConfigStore;
use crate::nzb_fetch::{FetchError, FetchKey, NzbFetchCoalescer};
use infinidysk_forkapi::NzbMiss;
use infinidysk_forkapi::warden::Warden;

/// v1 `PlaybackFastVerifier.Verdict`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Available,
    Dead,
    Timeout,
}

#[derive(Debug, Clone)]
pub struct VerifyOutcome {
    pub verdict: Verdict,
    /// v1 attributes the responder host; the Rust client does not expose it per call, so
    /// this is always `None` (documented deviation).
    pub responder_host: Option<String>,
}

/// v1 `PlaybackFastVerifier`: probes sample segments of the largest non-PAR2 file.
pub struct FastVerifier {
    client: Arc<Client>,
    /// Where the first segment a geometry measurement fetched goes, so the stream that
    /// follows reads it from memory instead of fetching it again (#663).
    cache: Option<Arc<Cache>>,
}

impl FastVerifier {
    #[must_use]
    pub fn new(client: Arc<Client>) -> Self {
        Self {
            client,
            cache: None,
        }
    }

    /// Keeps the segment a geometry measurement fetched in `cache`.
    #[must_use]
    pub fn with_cache(mut self, cache: Arc<Cache>) -> Self {
        self.cache = Some(cache);
        self
    }

    /// v1 `VerifyAsync`. `mode`: "stat" (STAT, fall back to BODY on indefinite-missing),
    /// "body" (BODY directly), "none" → Available without probing.
    pub async fn verify(
        &self,
        nzb_bytes: &[u8],
        mode: &str,
        sample_count: u32,
        segment_timeout: Duration,
        ct: &CancellationToken,
    ) -> VerifyOutcome {
        if mode == "none" {
            return VerifyOutcome {
                verdict: Verdict::Available,
                responder_host: None,
            };
        }
        let xml = match nzb::decompress(nzb_bytes) {
            Ok(x) => x,
            Err(e) => {
                debug!(reason = %e, "fast-verify: NZB decompress failed");
                return VerifyOutcome {
                    verdict: Verdict::Dead,
                    responder_host: None,
                };
            }
        };
        let doc = match nzb::parse(&xml) {
            Ok(d) => d,
            Err(e) => {
                debug!(reason = %e, "fast-verify: NZB parse failed");
                return VerifyOutcome {
                    verdict: Verdict::Dead,
                    responder_host: None,
                };
            }
        };
        let samples = pick_sample_segments(&doc, sample_count.max(1) as usize);
        if samples.is_empty() {
            return VerifyOutcome {
                verdict: Verdict::Dead,
                responder_host: None,
            };
        }
        // The samples are checked side by side: one slow or missing article no longer
        // delays the others, and a verification takes about one probe instead of one per
        // sample. The count is at most `play.verify-sample-count`, which is clamped to 10.
        let results = futures_util::future::join_all(
            samples
                .iter()
                .map(|id| self.check_segment(id, mode, segment_timeout, ct)),
        )
        .await;
        if ct.is_cancelled() {
            return VerifyOutcome {
                verdict: Verdict::Timeout,
                responder_host: None,
            };
        }
        if results.contains(&Verdict::Dead) {
            return VerifyOutcome {
                verdict: Verdict::Dead,
                responder_host: None,
            };
        }
        if results.iter().all(|r| *r == Verdict::Timeout) {
            return VerifyOutcome {
                verdict: Verdict::Timeout,
                responder_host: None,
            };
        }
        VerifyOutcome {
            verdict: Verdict::Available,
            responder_host: None,
        }
    }

    async fn check_segment(
        &self,
        message_id: &str,
        mode: &str,
        timeout: Duration,
        ct: &CancellationToken,
    ) -> Verdict {
        let probe_ct = CancellationToken::new();
        let link = ct.clone();
        let watcher = probe_ct.clone();
        tokio::spawn(async move {
            link.cancelled().await;
            watcher.cancel();
        });
        let work = async {
            if mode == "body" {
                return self.probe_body(message_id, ct).await;
            }
            match self.client.stat(message_id, Workload::Health, None).await {
                Ok(()) => Verdict::Available,
                Err(NntpError::NotFound) => self.probe_body(message_id, ct).await,
                Err(_) => Verdict::Timeout,
            }
        };
        tokio::select! {
            () = probe_ct.cancelled() => Verdict::Timeout,
            () = tokio::time::sleep(timeout) => Verdict::Timeout,
            r = work => r,
        }
    }

    async fn probe_body(&self, message_id: &str, ct: &CancellationToken) -> Verdict {
        if ct.is_cancelled() {
            return Verdict::Timeout;
        }
        match self.client.body(message_id, Workload::Health, None).await {
            Ok(_) => Verdict::Available,
            Err(NntpError::NotFound) => Verdict::Dead,
            Err(_) => Verdict::Timeout,
        }
    }

    /// Measures the posted geometry of the file direct play would stream from
    /// `nzb_bytes`: one BODY of its first segment under the layout's claimed expectation.
    /// When no provider has a copy where the NZB claims, the provider walk ends in a
    /// quorum's placement, which measures the whole run's uniform geometry in the same
    /// walk (#358, #360). Returns the file's content-hash key and the geometry.
    /// `file_key` picks the file to measure by its content hash (an episode of a season
    /// pack); `None` measures the file direct play would stream without one.
    pub async fn measure_geometry(
        &self,
        nzb_bytes: &[u8],
        file_key: Option<&str>,
        timeout: Duration,
        ct: &CancellationToken,
    ) -> Option<(String, HealedGeometry)> {
        let xml = nzb::decompress(nzb_bytes).ok()?;
        let doc = nzb::parse(&xml).ok()?;
        let file = match file_key {
            Some(key) => doc.files.iter().find(|f| f.content_hash() == key)?,
            None => infinidysk_forkapi::play::pick_stream_file(&doc)?,
        };
        let first = file.segments.first()?;
        let expect = Expect::exact(0, first.bytes);
        let probe_ct = CancellationToken::new();
        let link = ct.clone();
        let watcher = probe_ct.clone();
        tokio::spawn(async move {
            link.cancelled().await;
            watcher.cancel();
        });
        // The play request waits on this fetch before its first byte, so it runs as stream
        // work with a blocked reader: ahead of other streams' read-ahead and of background
        // work in the download queue (#386, #487). Nothing reads the progress channel; the
        // body is not wanted early.
        let (tx, _unread) = tokio::sync::mpsc::unbounded_channel();
        let progress = Progress {
            tx,
            wanted: Arc::new(AtomicBool::new(false)),
            demand: Demand::blocking(),
            watch: None,
        };
        let work = async {
            match self
                .client
                .body_with(
                    &first.id,
                    Workload::Stream,
                    None,
                    Some(&progress),
                    Some(expect),
                )
                .await
            {
                // The copy sits where the NZB claims: it is the stream's first segment,
                // checked against that layout, so the reader need not fetch it again.
                Ok(body) => {
                    if let Some(cache) = &self.cache {
                        cache.insert(&first.id, &body);
                    }
                    None
                }
                // A quorum posted the copy elsewhere: the walk measured the geometry.
                Err(NntpError::Placement(placement)) => {
                    HealedGeometry::from_placement(&placement, file.segments.len())
                }
                // The copy fits the claimed layout, or no quorum formed: nothing to heal.
                _ => None,
            }
        };
        let geometry = tokio::select! {
            () = probe_ct.cancelled() => None,
            () = tokio::time::sleep(timeout) => None,
            r = work => r,
        };
        geometry.map(|geometry| (file.content_hash(), geometry))
    }
}

/// The content-hash key of the file direct play would stream from `nzb_bytes`.
#[must_use]
pub fn geometry_key(nzb_bytes: &[u8]) -> Option<String> {
    let xml = nzb::decompress(nzb_bytes).ok()?;
    let doc = nzb::parse(&xml).ok()?;
    infinidysk_forkapi::play::pick_stream_file(&doc).map(nzb::File::content_hash)
}

/// The articles `stat` and `body` verification probes (v1 `PickSampleSegments`):
/// `sample_count` of them spread evenly over the release's data, the first and the last
/// included, so a split release is checked across its volumes. The data is every non-PAR2
/// file of at least a fifth of the largest one, and every archive volume (the last can be
/// short). A release whose largest file is a video is probed in that file alone: its other
/// videos are samples or other episodes, which this click does not play.
fn pick_sample_segments(doc: &nzb::Nzb, sample_count: usize) -> Vec<String> {
    use infinidysk_queue::names::{self, Kind};
    let is_par2 = |subject: &str| subject.to_ascii_lowercase().contains(".par2");
    let size_of = |f: &nzb::File| -> u64 { f.segments.iter().map(|s| u64::from(s.bytes)).sum() };
    let listed = || doc.files.iter().filter(|f| !f.segments.is_empty());
    let data = || listed().filter(|f| !is_par2(&f.subject));
    let Some(largest) = data()
        .max_by_key(|f| size_of(f))
        .or_else(|| listed().max_by_key(|f| size_of(f)))
    else {
        return Vec::new();
    };
    let mut files: Vec<&nzb::File> = if names::is_video(largest.name()) {
        Vec::new()
    } else {
        let part_of_the_data = |f: &nzb::File| {
            size_of(f).saturating_mul(5) >= size_of(largest)
                || !matches!(names::classify(f.name()), Kind::Plain | Kind::Par2)
        };
        data().filter(|f| part_of_the_data(f)).collect()
    };
    if files.is_empty() {
        files.push(largest);
    }
    let segs: Vec<&nzb::Segment> = files.iter().flat_map(|f| &f.segments).collect();
    let n = sample_count.min(segs.len());
    if n <= 1 {
        return vec![segs[0].id.clone()];
    }
    let mut indices = std::collections::BTreeSet::new();
    // v1: (int)Math.Round(i * (count - 1.0) / (n - 1)) with C#'s MidpointRounding.ToEven,
    // computed in integer math: round-half-even of num/den.
    let len1 = u128::try_from(segs.len() - 1).unwrap_or(u128::MAX);
    let den = u128::try_from(n - 1).unwrap_or(u128::MAX);
    for i in 0..n {
        let num = u128::try_from(i).unwrap_or(u128::MAX) * len1;
        let (q, r) = (num / den, num % den);
        let rounded = if 2 * r > den || (2 * r == den && q % 2 == 1) {
            q + 1
        } else {
            q
        };
        let idx = usize::try_from(rounded.min(len1)).unwrap_or(segs.len() - 1);
        indices.insert(idx);
    }
    indices.into_iter().map(|i| segs[i].id.clone()).collect()
}

/// A live [`PreflightCache`] hit.
#[derive(Debug, Clone)]
pub struct CacheHit {
    pub verdict: Verdict,
    pub nzb_bytes: Option<Arc<Vec<u8>>>,
    pub responder_host: Option<String>,
}

/// v1 `PreflightCache`: verified-NZB cache with byte/entry budget and per-entry TTL.
#[derive(Default)]
pub struct PreflightCache {
    entries: Mutex<HashMap<String, CacheEntry>>,
    current_bytes: Mutex<u64>,
}

struct CacheEntry {
    nzb_bytes: Option<Arc<Vec<u8>>>,
    verdict: Verdict,
    responder_host: Option<String>,
    expires_at: Timestamp,
}

/// v1 `NzbFetchLimits.PreflightMaxCacheBytes` (256 MiB) and entry cap.
pub const PREFLIGHT_MAX_CACHE_BYTES: u64 = 256 * 1024 * 1024;
pub const PREFLIGHT_MAX_CACHE_ENTRIES: usize = 256;

impl PreflightCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, nzb_url: &str) -> Option<CacheHit> {
        let now = Timestamp::now();
        let mut entries = self.entries.lock().expect("lock");
        match entries.get(nzb_url) {
            Some(e) if now <= e.expires_at => Some(CacheHit {
                verdict: e.verdict,
                nzb_bytes: e.nzb_bytes.clone(),
                responder_host: e.responder_host.clone(),
            }),
            Some(_) => {
                let e = entries.remove(nzb_url).expect("present");
                let mut current = self.current_bytes.lock().expect("lock");
                *current =
                    current.saturating_sub(e.nzb_bytes.as_ref().map_or(0, |b| b.len() as u64));
                drop(current);
                drop(entries);
                None
            }
            None => None,
        }
    }

    /// v1 `SetVerified`.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "guards are used until the end of the fn"
    )]
    pub fn set_verified(
        &self,
        nzb_url: &str,
        nzb_bytes: Option<Vec<u8>>,
        verdict: Verdict,
        responder_host: Option<String>,
        ttl: Duration,
    ) {
        let now = Timestamp::now();
        let bytes = nzb_bytes.map(Arc::new);
        let len = bytes.as_ref().map_or(0, |b| b.len() as u64);
        let mut entries = self.entries.lock().expect("lock");
        let mut current = self.current_bytes.lock().expect("lock");
        // Sweep expired.
        let expired: Vec<String> = entries
            .iter()
            .filter(|(_, e)| now > e.expires_at)
            .map(|(k, _)| k.clone())
            .collect();
        for k in expired {
            if let Some(e) = entries.remove(&k) {
                *current =
                    current.saturating_sub(e.nzb_bytes.as_ref().map_or(0, |b| b.len() as u64));
            }
        }
        if let Some(old) = entries.remove(nzb_url) {
            *current = current.saturating_sub(old.nzb_bytes.as_ref().map_or(0, |b| b.len() as u64));
        }
        // Evict soonest-expiring until the budget fits.
        while (entries.len() >= PREFLIGHT_MAX_CACHE_ENTRIES
            || *current + len > PREFLIGHT_MAX_CACHE_BYTES)
            && !entries.is_empty()
        {
            let Some(oldest) = entries
                .iter()
                .min_by_key(|(_, e)| e.expires_at)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(e) = entries.remove(&oldest) {
                *current =
                    current.saturating_sub(e.nzb_bytes.as_ref().map_or(0, |b| b.len() as u64));
            }
        }
        if entries.len() < PREFLIGHT_MAX_CACHE_ENTRIES
            && *current + len <= PREFLIGHT_MAX_CACHE_BYTES
        {
            entries.insert(
                nzb_url.to_owned(),
                CacheEntry {
                    nzb_bytes: bytes,
                    verdict,
                    responder_host,
                    expires_at: now + ttl,
                },
            );
            *current += len;
        }
    }

    pub fn invalidate(&self, nzb_url: &str) {
        let mut entries = self.entries.lock().expect("lock");
        if let Some(e) = entries.remove(nzb_url) {
            let mut current = self.current_bytes.lock().expect("lock");
            *current = current.saturating_sub(e.nzb_bytes.as_ref().map_or(0, |b| b.len() as u64));
        }
    }
}

/// v1 `PreflightSessionRegistry`: one live session per (token, type, id); a new session
/// cancels the previous one. Each session also carries a `done` signal, so a stream list
/// can wait for the verification it started before it answers.
#[derive(Default)]
pub struct SessionRegistry {
    sessions: Mutex<HashMap<String, Session>>,
}

struct Session {
    cancel: CancellationToken,
    /// Fired when the session ends: completed, cancelled or replaced by a newer one.
    done: CancellationToken,
}

impl Session {
    fn end(&self) {
        self.cancel.cancel();
        self.done.cancel();
    }
}

fn session_key(profile_token: &str, r#type: &str, id: &str) -> String {
    format!("{profile_token}\x1f{type}\x1f{id}")
}

impl SessionRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the session token; a previous session for the same key is cancelled.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the guard is used by insert at the end"
    )]
    pub fn begin(&self, profile_token: &str, r#type: &str, id: &str) -> CancellationToken {
        let key = session_key(profile_token, r#type, id);
        let ct = CancellationToken::new();
        let mut sessions = self.sessions.lock().expect("lock");
        let session = Session {
            cancel: ct.clone(),
            done: CancellationToken::new(),
        };
        if let Some(prior) = sessions.insert(key, session) {
            prior.end();
        }
        ct
    }

    pub fn cancel(&self, profile_token: &str, r#type: &str, id: &str) {
        let key = session_key(profile_token, r#type, id);
        if let Some(session) = self.sessions.lock().expect("lock").remove(&key) {
            session.end();
        }
    }

    /// Waits at most `timeout` for the running session of this key to end. `true` when no
    /// session runs or it ended in time; `false` when the wait ran out first. The session
    /// itself keeps running either way.
    pub async fn wait(
        &self,
        profile_token: &str,
        r#type: &str,
        id: &str,
        timeout: Duration,
    ) -> bool {
        let done = {
            let key = session_key(profile_token, r#type, id);
            let sessions = self.sessions.lock().expect("lock");
            match sessions.get(&key) {
                Some(session) => session.done.clone(),
                None => return true,
            }
        };
        tokio::select! {
            () = done.cancelled() => true,
            () = tokio::time::sleep(timeout) => false,
        }
    }

    fn complete_if_owned(&self, key: &str, owned: &CancellationToken) {
        let mut sessions = self.sessions.lock().expect("lock");
        if sessions.get(key).is_some_and(|s| s.cancel == *owned)
            && let Some(session) = sessions.remove(key)
        {
            session.done.cancel();
        }
    }
}

/// v1 `CandidateNegativeCache`: failed (queue-failure), stalled (serving-stall, shorter
/// TTL), broken-history-item and broken-file-name marks; TTLs come from `play.*`.
#[derive(Default)]
pub struct CandidateNegativeCache {
    failed_at: Mutex<HashMap<String, Timestamp>>,
    stalled_at: Mutex<HashMap<String, Timestamp>>,
    broken_history_at: Mutex<HashMap<String, Timestamp>>,
    broken_file_at: Mutex<HashMap<String, Timestamp>>,
    inspect_failed_at: Mutex<HashMap<String, Timestamp>>,
    /// Head-only abandonments a player made per NZB URL, within [`ABANDON_WINDOW`] (#646).
    abandons: Mutex<HashMap<String, Vec<Timestamp>>>,
    abandoned_at: Mutex<HashMap<String, Timestamp>>,
}

/// How long head-only abandonments of one release count towards its mark (#646).
const ABANDON_WINDOW: Duration = Duration::from_secs(600);

impl CandidateNegativeCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_failed(&self, nzb_url: &str, ttl: Duration) -> bool {
        let now = Timestamp::now();
        let mut map = self.failed_at.lock().expect("lock");
        if let Some(at) = map.get(nzb_url) {
            if now.as_second() - at.as_second() < ttl.as_secs().cast_signed() {
                return true;
            }
            map.remove(nzb_url);
        }
        false
    }

    pub fn mark_failed(&self, nzb_url: &str) {
        let mut map = self.failed_at.lock().expect("lock");
        map.insert(nzb_url.to_owned(), Timestamp::now());
        if map.len() > 512 {
            let cutoff = Timestamp::now() - Duration::from_secs(3600);
            map.retain(|_, at| *at > cutoff);
        }
    }

    /// Direct play's archive inspection (timeout, import failure, no video member, a
    /// nested NZB) recently found this NZB unstreamable-to-direct (#385). The queue
    /// fallback still plays it, so the candidate stays selectable: this mark never
    /// feeds [`Self::is_failed`].
    pub fn is_uninspectable(&self, nzb_url: &str, ttl: Duration) -> bool {
        let now = Timestamp::now();
        let mut map = self.inspect_failed_at.lock().expect("lock");
        if let Some(at) = map.get(nzb_url) {
            if now.as_second() - at.as_second() < ttl.as_secs().cast_signed() {
                return true;
            }
            map.remove(nzb_url);
        }
        false
    }

    /// Records a direct-play archive-inspection failure for this NZB URL (#385).
    pub fn mark_uninspectable(&self, nzb_url: &str) {
        let mut map = self.inspect_failed_at.lock().expect("lock");
        map.insert(nzb_url.to_owned(), Timestamp::now());
        if map.len() > 512 {
            let cutoff = Timestamp::now() - Duration::from_secs(3600);
            map.retain(|_, at| *at > cutoff);
        }
    }

    pub fn is_stalled(&self, nzb_url: &str, ttl: Duration) -> bool {
        let now = Timestamp::now();
        let mut map = self.stalled_at.lock().expect("lock");
        if let Some(at) = map.get(nzb_url) {
            if now.as_second() - at.as_second() < ttl.as_secs().cast_signed() {
                return true;
            }
            map.remove(nzb_url);
        }
        false
    }

    pub fn mark_stalled(&self, nzb_url: &str) {
        let mut map = self.stalled_at.lock().expect("lock");
        map.insert(nzb_url.to_owned(), Timestamp::now());
        if map.len() > 512 {
            let cutoff = Timestamp::now() - Duration::from_secs(3600);
            map.retain(|_, at| *at > cutoff);
        }
    }

    /// A player gave up on this NZB URL after the head, without seeking (#646). Returns
    /// `true` and sets the mark when `sessions` such abandonments fall in the window.
    pub fn note_abandoned(&self, nzb_url: &str, sessions: u32) -> bool {
        let now = Timestamp::now();
        let cutoff = now - ABANDON_WINDOW;
        let mut map = self.abandons.lock().expect("lock");
        let events = map.entry(nzb_url.to_owned()).or_default();
        events.retain(|at| *at > cutoff);
        events.push(now);
        let marked = events.len() >= sessions as usize;
        if marked {
            map.remove(nzb_url);
        } else if map.len() > 512 {
            map.retain(|_, v| v.iter().any(|at| *at > cutoff));
        }
        drop(map);
        if marked {
            let mut marks = self.abandoned_at.lock().expect("lock");
            marks.insert(nzb_url.to_owned(), now);
            if marks.len() > 512 {
                let old = now - Duration::from_secs(3600);
                marks.retain(|_, at| *at > old);
            }
        }
        marked
    }

    /// The player progressed on this NZB URL (a seek or more than the head): earlier
    /// abandonments no longer count and an existing mark is lifted (#646).
    pub fn clear_abandoned(&self, nzb_url: &str) {
        self.abandons.lock().expect("lock").remove(nzb_url);
        self.abandoned_at.lock().expect("lock").remove(nzb_url);
    }

    /// Was this NZB URL marked as abandoned by a player within `ttl` (#646)?
    pub fn is_abandoned(&self, nzb_url: &str, ttl: Duration) -> bool {
        warm(&self.abandoned_at, nzb_url, ttl)
    }

    /// v1 `IsHistoryItemBroken`; `history_item_id` is the job id as lowercase hex.
    pub fn is_history_broken(&self, history_item_id: &str, ttl: Duration) -> bool {
        warm(&self.broken_history_at, history_item_id, ttl)
    }

    pub fn mark_history_broken(&self, history_item_id: &str) {
        let mut map = self.broken_history_at.lock().expect("lock");
        map.insert(history_item_id.to_owned(), Timestamp::now());
        if map.len() > 512 {
            let cutoff = Timestamp::now() - Duration::from_secs(3600);
            map.retain(|_, at| *at > cutoff);
        }
    }

    /// v1 `SnapshotBrokenHistoryItems`: warm broken history ids right now.
    pub fn snapshot_broken_history_items(&self, ttl: Duration) -> Vec<String> {
        let now = Timestamp::now();
        let map = self.broken_history_at.lock().expect("lock");
        map.iter()
            .filter(|(_, at)| now.as_second() - at.as_second() < ttl.as_secs().cast_signed())
            .map(|(k, _)| k.clone())
            .collect()
    }

    /// v1 `IsFileNameBroken` (keyed by the generated `.nzb` file name, as v1 stores it).
    pub fn is_file_name_broken(&self, file_name: &str, ttl: Duration) -> bool {
        if file_name.is_empty() {
            return false;
        }
        warm(&self.broken_file_at, file_name, ttl)
    }

    pub fn mark_file_name_broken(&self, file_name: &str) {
        if file_name.is_empty() {
            return;
        }
        let mut map = self.broken_file_at.lock().expect("lock");
        map.insert(file_name.to_owned(), Timestamp::now());
        if map.len() > 512 {
            let cutoff = Timestamp::now() - Duration::from_secs(3600);
            map.retain(|_, at| *at > cutoff);
        }
    }
}

fn warm(map: &Mutex<HashMap<String, Timestamp>>, key: &str, ttl: Duration) -> bool {
    let now = Timestamp::now();
    let mut map = map.lock().expect("lock");
    if let Some(at) = map.get(key) {
        if now.as_second() - at.as_second() < ttl.as_secs().cast_signed() {
            return true;
        }
        map.remove(key);
    }
    false
}

/// v1 `PreflightOrchestrator`: background verification of the top search candidates.
pub struct Orchestrator {
    pub config: Arc<RwLock<ConfigStore>>,
    /// Last settings snapshot for the sync `start` hook (refreshed by [`Orchestrator::sync_settings`]).
    snapshot: std::sync::RwLock<Snapshot>,
    pub cache: Arc<PreflightCache>,
    pub sessions: Arc<SessionRegistry>,
    pub verifier: Arc<FastVerifier>,
    pub coalescer: Arc<NzbFetchCoalescer>,
    pub warden: Arc<Warden>,
    pub negative: Arc<CandidateNegativeCache>,
    /// The search service whose hit tracker and rate limiter gate preflight fetches.
    pub search: Arc<infinidysk_profiles::SearchService>,
}

/// Construction parts for [`Orchestrator::new`].
pub struct Parts {
    pub config: Arc<RwLock<ConfigStore>>,
    pub cache: Arc<PreflightCache>,
    pub sessions: Arc<SessionRegistry>,
    pub verifier: Arc<FastVerifier>,
    pub coalescer: Arc<NzbFetchCoalescer>,
    pub warden: Arc<Warden>,
    pub negative: Arc<CandidateNegativeCache>,
    pub search: Arc<infinidysk_profiles::SearchService>,
}

impl Orchestrator {
    #[must_use]
    pub fn new(p: Parts) -> Arc<Self> {
        let Parts {
            config,
            cache,
            sessions,
            verifier,
            coalescer,
            warden,
            negative,
            search,
        } = p;
        Arc::new(Self {
            config,
            snapshot: std::sync::RwLock::new(Snapshot {
                mode: "off".to_owned(),
                max_attempts: 20,
                parallel: 3,
                ttl: Duration::from_secs(120),
                max_wait: Duration::from_secs(5),
            }),
            cache,
            sessions,
            verifier,
            coalescer,
            warden,
            negative,
            search,
        })
    }
}

/// Budget for the preflight NZB fetch. v1 used 8 s, which a large NZB from a public indexer
/// exceeds (#693); preflight runs in the background, so it matches the server NZB route.
const PREFLIGHT_FETCH_TIMEOUT: Duration = Duration::from_mins(1);
/// v1 `DefaultSegmentTimeout`.
const DEFAULT_SEGMENT_TIMEOUT: Duration = Duration::from_secs(15);

impl Orchestrator {
    /// v1 `Start`: spawn the background preflight for one search result.
    pub fn start(
        self: &Arc<Self>,
        profile_token: &str,
        r#type: &str,
        id: &str,
        candidates: &[Candidate],
    ) {
        let snap = self.snapshot.read().expect("lock").clone();
        let Snapshot {
            mode,
            max_attempts,
            parallel,
            ttl,
            max_wait,
        } = snap;
        if mode == "off" || candidates.is_empty() {
            return;
        }
        let this = Arc::clone(self);
        let token = self.sessions.begin(profile_token, r#type, id);
        let key = session_key(profile_token, r#type, id);
        let ty = r#type.to_owned();
        let idd = id.to_owned();
        let candidates = candidates.to_vec();
        tokio::spawn(async move {
            let prepared = this
                .preflight(
                    &mode,
                    &candidates,
                    Rounds {
                        max_attempts,
                        parallel,
                    },
                    ttl,
                    max_wait,
                    &token,
                )
                .await;
            if prepared > 0 {
                debug!(
                    count = prepared,
                    r#type = %ty,
                    id = %idd,
                    mode = %mode,
                    "preflight readied candidate(s)"
                );
            }
            this.sessions.complete_if_owned(&key, &token);
        });
    }

    /// Verifies the top candidates in rounds of `rounds.parallel`, side by side. The first
    /// round with an available candidate ends the session; dead ones of every finished
    /// round are already marked by then. Returns how many candidates the last round readied.
    async fn preflight(
        &self,
        mode: &str,
        candidates: &[Candidate],
        rounds: Rounds,
        ttl: Duration,
        max_wait: Duration,
        ct: &CancellationToken,
    ) -> usize {
        let max_attempts = (rounds.max_attempts as usize).min(candidates.len());
        let indexers: HashMap<String, infinidysk_indexer::models::ConnectionDetails> = {
            let store = self.config.read().await;
            store
                .settings()
                .indexers
                .indexers
                .iter()
                .map(|x| (x.name.clone(), x.clone()))
                .collect()
        };
        let sample_count = {
            let store = self.config.read().await;
            store.settings().play.verify_sample_count()
        };
        for round in candidates[..max_attempts].chunks(rounds.parallel.max(1) as usize) {
            if ct.is_cancelled() {
                return 0;
            }
            let readied = futures_util::future::join_all(round.iter().map(|c| {
                self.preflight_candidate(mode, c, &indexers, max_wait, sample_count, ttl, ct)
            }))
            .await
            .into_iter()
            .filter(|ok| *ok)
            .count();
            if readied > 0 {
                return readied;
            }
        }
        0
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "v1 PreflightCandidateAsync parameters"
    )]
    async fn preflight_candidate(
        &self,
        mode: &str,
        candidate: &Candidate,
        indexers: &HashMap<String, infinidysk_indexer::models::ConnectionDetails>,
        max_wait: Duration,
        sample_count: u32,
        ttl: Duration,
        ct: &CancellationToken,
    ) -> bool {
        if ct.is_cancelled() {
            return false;
        }
        let fp = preferred::warden_fingerprint(
            candidate.size,
            candidate.poster.as_deref(),
            candidate.usenet_date,
        );
        if self.warden.is_dead_anywhere(fp.as_deref()).await {
            return false;
        }
        if let Some(indexer) = indexers.get(&candidate.indexer_name) {
            let now = Timestamp::now();
            let check = self
                .search
                .hit_tracker()
                .check(
                    &candidate.indexer_name,
                    HitType::Download,
                    indexer.download_limit.map(i64::from),
                    indexer
                        .hit_limit_reset_time
                        .and_then(|h| i32::try_from(h).ok()),
                    now,
                )
                .await;
            if let Some(c) = &check
                && !c.allowed
            {
                debug!(indexer = %candidate.indexer_name, "preflight skipped: hit limit");
                return false;
            }
            if self
                .search
                .rate_limiter()
                .try_wait(
                    &candidate.indexer_name,
                    indexer.max_requests_per_minute,
                    max_wait,
                    ct,
                )
                .await
                .is_err()
            {
                return false;
            }
        }
        let Some(nzb_bytes) = self.fetch_nzb(candidate, ct).await else {
            return false;
        };
        if ct.is_cancelled() {
            return false;
        }
        let outcome = self
            .verifier
            .verify(&nzb_bytes, mode, sample_count, DEFAULT_SEGMENT_TIMEOUT, ct)
            .await;
        if outcome.verdict == Verdict::Dead {
            self.negative.mark_failed(&candidate.nzb_url);
            self.warden.mark_dead(fp.as_deref()).await;
            return false;
        }
        let bytes_to_cache = if mode == "light" {
            None
        } else {
            Some(nzb_bytes.as_ref().clone())
        };
        self.cache.set_verified(
            &candidate.nzb_url,
            bytes_to_cache,
            outcome.verdict,
            outcome.responder_host,
            ttl,
        );
        // v1 `full` mode additionally pre-warms lazy-RAR library items; that is local-library
        // machinery with no Rust equivalent yet (documented deviation), so `full` currently
        // behaves like `standard`.
        true
    }

    async fn fetch_nzb(&self, c: &Candidate, ct: &CancellationToken) -> Option<Arc<Vec<u8>>> {
        let (skip_tls, policy, indexer_host) = {
            let store = self.config.read().await;
            let settings = store.settings();
            let fetch = (
                settings
                    .indexers
                    .should_skip_tls_verification(&c.indexer_name),
                crate::fetch::policy_from_settings(settings),
                settings.indexers.host_of(&c.indexer_name),
            );
            drop(store);
            fetch
        };
        let key = FetchKey {
            url: c.nzb_url.clone(),
            proxy_url: c.proxy_url.clone().unwrap_or_default(),
            skip_tls_verification: skip_tls,
        };
        let ua = c.indexer_user_agent.clone();
        let url = c.nzb_url.clone();
        let proxy = c.proxy_url.clone();
        let indexer = c.indexer_name.clone();
        let search = Arc::clone(&self.search);
        let started = Instant::now();
        let result = self
            .coalescer
            .get_or_fetch(key, ct, move |hard| async move {
                crate::search::transfer_nzb(
                    &search,
                    &indexer,
                    &crate::fetch::IndexerNzb {
                        url: &url,
                        user_agent: &ua,
                        skip_tls_verification: skip_tls,
                        proxy: proxy.as_deref(),
                        policy: &policy,
                        indexer_host: indexer_host.as_deref(),
                        timeout: PREFLIGHT_FETCH_TIMEOUT,
                        warn_oversized: true,
                    },
                    &hard,
                )
                .await
            })
            .await;
        match result {
            Ok(Some(bytes)) => Some(bytes),
            Err(FetchError::Cancelled) => None,
            Ok(None) => {
                warn_nzb_fetch_failed(&c.indexer_name, &c.nzb_url, started, NzbMiss::NoNzb);
                None
            }
            Err(FetchError::Failed(miss)) => {
                warn_nzb_fetch_failed(&c.indexer_name, &c.nzb_url, started, miss);
                None
            }
        }
    }
}

/// How many candidates one preflight session verifies, and how many side by side.
#[derive(Clone, Copy)]
struct Rounds {
    max_attempts: u32,
    parallel: u32,
}

/// Owned Phase-3 preflight knobs (v1 getters with their clamps).
#[derive(Clone)]
pub struct Snapshot {
    pub mode: String,
    pub max_attempts: u32,
    /// Candidates verified side by side per round (`preflight.parallel_checks`).
    pub parallel: u32,
    pub ttl: Duration,
    pub max_wait: Duration,
}

impl Orchestrator {
    /// Refreshes the snapshot used by the sync `start` hook (call per request, like
    /// `Search::sync_settings`).
    pub async fn sync_settings(&self) {
        let snap = {
            let store = self.config.read().await;
            let p = store.settings().preflight.clone();
            drop(store);
            Snapshot {
                mode: p.mode().to_owned(),
                max_attempts: p.max_attempts(),
                parallel: p.parallel_checks(),
                ttl: Duration::from_secs(u64::from(p.ttl_seconds())),
                max_wait: Duration::from_secs(u64::from(p.indexer_max_wait_seconds())),
            }
        };
        *self.snapshot.write().expect("lock") = snap;
    }
}

/// One warning for a preflight NZB fetch that ended without an NZB (#693): `elapsed_ms`
/// next to `budget_seconds` shows whether the indexer was slow or refused.
fn warn_nzb_fetch_failed(indexer: &str, nzb_url: &str, started: Instant, miss: NzbMiss) {
    warn!(
        indexer,
        url = %redact::credentials(nzb_url),
        reason = miss.reason(),
        elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        budget_seconds = PREFLIGHT_FETCH_TIMEOUT.as_secs(),
        cause = miss.hint(),
        "preflight: the NZB could not be fetched from the indexer"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(files: Vec<(&str, Vec<u32>)>) -> nzb::Nzb {
        nzb::Nzb {
            meta: Vec::new(),
            files: files
                .into_iter()
                .map(|(subject, segs)| nzb::File {
                    subject: subject.to_owned(),
                    date: None,
                    gap: false,
                    segments: segs
                        .into_iter()
                        .enumerate()
                        .map(|(i, b)| nzb::Segment {
                            id: format!("seg{i}@x"),
                            bytes: b,
                            number: i64::try_from(i).unwrap_or(i64::MAX) + 1,
                            disputed: false,
                        })
                        .collect(),
                })
                .collect(),
        }
    }

    #[test]
    fn sample_segments_spread_evenly_and_skip_par2() {
        let d = doc(vec![
            ("movie.par2", vec![100, 100]),
            ("movie.mkv", vec![10; 10]),
        ]);
        let s = pick_sample_segments(&d, 3);
        assert_eq!(s, vec!["seg0@x", "seg4@x", "seg9@x"]);
        let s = pick_sample_segments(&d, 1);
        assert_eq!(s, vec!["seg0@x"]);
        let d2 = doc(vec![("only.par2", vec![5, 5])]);
        let s = pick_sample_segments(&d2, 2);
        assert_eq!(s.len(), 2);
    }

    #[test]
    fn sample_segments_reach_the_volumes_of_a_split_release() {
        // Ten volumes, the last one short, next to a small text file.
        let names: Vec<String> = (1..=10)
            .map(|n| format!("generic.part{n:02}.rar"))
            .collect();
        let mut files = vec![("generic.nfo", vec![1])];
        for (i, name) in names.iter().enumerate() {
            files.push((name.as_str(), if i == 9 { vec![10] } else { vec![100; 10] }));
        }
        let mut release = doc(files);
        // Every segment id names its file, so a sample tells which volume it reads.
        for (f, file) in release.files.iter_mut().enumerate() {
            for (i, segment) in file.segments.iter_mut().enumerate() {
                segment.id = format!("{f}-{i}@x");
            }
        }
        let files_of = |samples: &[String]| -> Vec<usize> {
            samples
                .iter()
                .map(|id| id.split('-').next().unwrap().parse().unwrap())
                .collect()
        };
        let three = pick_sample_segments(&release, 3);
        assert_eq!(three.first().map(String::as_str), Some("1-0@x"));
        assert_eq!(three.last().map(String::as_str), Some("10-0@x"));
        assert_eq!(files_of(&three), [1, 5, 10]);
        let ten = pick_sample_segments(&release, 10);
        assert_eq!(files_of(&ten), [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);

        // A pack of plain videos is not spread over episodes the click does not play.
        let pack = doc(vec![
            ("generic.series.S01E01.mkv", vec![10; 4]),
            ("generic.series.S01E02.mkv", vec![10; 5]),
        ]);
        assert_eq!(pick_sample_segments(&pack, 3).len(), 3);
        assert_eq!(
            pick_sample_segments(&pack, 3).last().map(String::as_str),
            Some("seg4@x")
        );
    }

    #[test]
    fn negative_cache_ttls() {
        let c = CandidateNegativeCache::new();
        assert!(!c.is_failed("u", Duration::from_secs(60)));
        c.mark_failed("u");
        assert!(c.is_failed("u", Duration::from_secs(60)));
        assert!(!c.is_failed("u", Duration::from_millis(0)));
        c.mark_stalled("u");
        assert!(c.is_stalled("u", Duration::from_secs(60)));
        assert!(!c.is_stalled("v", Duration::from_secs(60)));
    }

    #[test]
    fn abandon_mark_needs_a_second_head_only_session_and_progress_resets_it() {
        let c = CandidateNegativeCache::new();
        let ttl = Duration::from_secs(60);
        assert!(
            !c.note_abandoned("u", 2),
            "one abandonment is not a pattern"
        );
        assert!(!c.is_abandoned("u", ttl));
        c.clear_abandoned("u");
        assert!(
            !c.note_abandoned("u", 2),
            "progress in between restarts the count"
        );
        assert!(c.note_abandoned("u", 2), "the second one in a row marks");
        assert!(c.is_abandoned("u", ttl));
        assert!(!c.is_abandoned("v", ttl), "marks are per release");
        c.clear_abandoned("u");
        assert!(!c.is_abandoned("u", ttl), "progress lifts the mark");
        assert!(!c.note_abandoned("u", 2));
        assert!(c.note_abandoned("u", 2));
        assert!(
            !c.is_abandoned("u", Duration::from_millis(0)),
            "marks expire"
        );
        assert!(!c.is_stalled("u", ttl) && !c.is_failed("u", ttl));
    }

    #[test]
    fn uninspectable_marks_expire_with_their_ttl_and_stay_failed_free() {
        let c = CandidateNegativeCache::new();
        assert!(!c.is_uninspectable("u", Duration::from_secs(60)));
        c.mark_uninspectable("u");
        assert!(c.is_uninspectable("u", Duration::from_secs(60)));
        assert!(!c.is_uninspectable("v", Duration::from_secs(60)));
        assert!(!c.is_uninspectable("u", Duration::from_millis(0)));
        // An unstreamable-to-direct archive still plays through the queue path, so the
        // inspection mark must not read as a dead candidate (#385).
        assert!(!c.is_failed("u", Duration::from_secs(60)));
    }

    #[test]
    fn session_registry_supersedes() {
        let r = SessionRegistry::new();
        let a = r.begin("t", "movie", "tt1");
        let b = r.begin("t", "movie", "tt1");
        assert!(a.is_cancelled());
        assert!(!b.is_cancelled());
        r.cancel("t", "movie", "tt1");
        assert!(b.is_cancelled());
    }

    #[test]
    fn cache_budget_and_ttl() {
        let c = PreflightCache::new();
        c.set_verified(
            "u",
            Some(vec![1, 2, 3]),
            Verdict::Available,
            None,
            Duration::from_secs(60),
        );
        let hit = c.get("u").expect("hit");
        assert_eq!(hit.verdict, Verdict::Available);
        assert_eq!(
            hit.nzb_bytes.as_deref().map(Vec::as_slice),
            Some(&[1, 2, 3][..])
        );
        c.set_verified("u", None, Verdict::Dead, None, Duration::from_millis(0));
        std::thread::sleep(Duration::from_millis(5));
        assert!(c.get("u").is_none());
        c.set_verified(
            "v",
            Some(vec![9]),
            Verdict::Timeout,
            None,
            Duration::from_secs(60),
        );
        c.invalidate("v");
        assert!(c.get("v").is_none());
    }

    /// A client over `servers`, one provider per server on its own backbone.
    fn loopback_client(servers: &[&infinidysk_testkit::LoopbackServer]) -> Arc<Client> {
        use infinidysk_nntp::{Downloads, Endpoint, Pool, PoolConfig, Provider, TlsMode};
        let config = PoolConfig {
            max_connections: 2,
            pipeline_depth: 1,
            idle_timeout: Duration::from_secs(5),
            min_connections: 0,
        };
        Arc::new(Client::new(servers.iter().enumerate().map(
            |(i, server)| {
                let endpoint = Endpoint::new(
                    "127.0.0.1",
                    server.addr().port(),
                    TlsMode::Plain,
                    None,
                    Duration::from_secs(5),
                )
                .unwrap();
                Provider {
                    pool: Pool::new(endpoint, config, Downloads::new(8)).unwrap(),
                    key: format!("p{i}"),
                    name: String::new(),
                    priority: u32::try_from(i).unwrap_or(u32::MAX),
                    backbone: Some(format!("b{i}")),
                }
            },
        )))
    }

    /// An NZB whose video file claims `claimed` bytes per segment while the articles are
    /// posted uniformly in `ARTICLE`-byte parts.
    fn uniform_nzb(claimed: &[u32]) -> Vec<u8> {
        use std::fmt::Write as _;
        let mut xml = String::from("<?xml version=\"1.0\"?>\n<nzb>\n");
        xml.push_str("<file poster=\"p\" date=\"0\" subject=\"release-name.mkv yEnc\"><groups><group>a.b</group></groups><segments>");
        for (i, &bytes) in claimed.iter().enumerate() {
            let _ = write!(
                xml,
                "<segment bytes=\"{bytes}\" number=\"{}\">s{i}@t</segment>",
                i + 1
            );
        }
        xml.push_str("</segments></file>\n</nzb>\n");
        xml.into_bytes()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn measure_geometry_reads_the_posted_run_from_a_provider_quorum() {
        use infinidysk_testkit::{LoopbackServer, placed};
        const ARTICLE: usize = 1000;
        const PARTS: usize = 4;
        let data: Vec<u8> = (0..PARTS * ARTICLE)
            .map(|i| u8::try_from(i % 251).unwrap())
            .collect();
        let articles: Vec<infinidysk_testkit::Article> = data
            .chunks(ARTICLE)
            .enumerate()
            .map(|(i, payload)| {
                placed(
                    &format!("s{i}@t"),
                    i + 1,
                    PARTS,
                    data.len(),
                    i * ARTICLE,
                    payload,
                )
            })
            .collect();
        // The NZB claims the first segment holds 4 bytes fewer than posted.
        let xml = uniform_nzb(&[996, 1000, 1000, 1000]);
        let doc = nzb::parse(&nzb::decompress(&xml).unwrap()).unwrap();
        let key = doc.files[0].content_hash();

        let a = LoopbackServer::start(articles.clone()).await.unwrap();
        let b = LoopbackServer::start(articles).await.unwrap();
        let verifier = FastVerifier::new(loopback_client(&[&a, &b]));
        let ct = CancellationToken::new();
        let (measured_key, geometry) = verifier
            .measure_geometry(&xml, None, Duration::from_secs(10), &ct)
            .await
            .expect("a quorum of two providers measures the run");
        assert_eq!(measured_key, key);
        assert_eq!(
            geometry,
            HealedGeometry {
                part_len: ARTICLE as u64,
                file_size: data.len() as u64,
                segments: PARTS,
            }
        );

        // One provider alone forms no quorum, so nothing is measured.
        let only = LoopbackServer::start(
            data.chunks(ARTICLE)
                .enumerate()
                .map(|(i, payload)| {
                    placed(
                        &format!("s{i}@t"),
                        i + 1,
                        PARTS,
                        data.len(),
                        i * ARTICLE,
                        payload,
                    )
                })
                .collect::<Vec<_>>(),
        )
        .await
        .unwrap();
        let verifier = FastVerifier::new(loopback_client(&[&only]));
        assert!(
            verifier
                .measure_geometry(&xml, None, Duration::from_secs(10), &ct)
                .await
                .is_none()
        );
    }

    /// A season pack streams the clicked episode, which need not be the largest file: the
    /// key names the file to measure.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn measure_geometry_reads_the_file_the_key_names() {
        use infinidysk_testkit::{LoopbackServer, placed};
        const ARTICLE: usize = 1000;
        let posted = |name: &str, parts: usize| {
            let data = vec![7u8; parts * ARTICLE];
            data.chunks(ARTICLE)
                .enumerate()
                .map(|(i, payload)| {
                    let id = format!("{name}{i}@t");
                    placed(&id, i + 1, parts, data.len(), i * ARTICLE, payload)
                })
                .collect::<Vec<_>>()
        };
        let file = |name: &str, parts: usize| {
            let segments = (0..parts)
                .map(|i| {
                    let number = i + 1;
                    // The first segment is claimed 4 bytes short of the posted one.
                    let bytes = if i == 0 { ARTICLE - 4 } else { ARTICLE };
                    format!("<segment bytes=\"{bytes}\" number=\"{number}\">{name}{i}@t</segment>")
                })
                .collect::<Vec<_>>()
                .concat();
            format!(
                "<file poster=\"p\" date=\"0\" subject=\"{name}.mkv yEnc\"><groups><group>a.b</group></groups><segments>{segments}</segments></file>"
            )
        };
        let xml = format!(
            "<?xml version=\"1.0\"?><nzb>{}{}</nzb>",
            file("small", 2),
            file("large", 4)
        )
        .into_bytes();
        let doc = nzb::parse(&xml).unwrap();
        let wanted = doc.files[0].content_hash();
        let articles: Vec<_> = posted("small", 2)
            .into_iter()
            .chain(posted("large", 4))
            .collect();
        let a = LoopbackServer::start(articles.clone()).await.unwrap();
        let b = LoopbackServer::start(articles).await.unwrap();
        let verifier = FastVerifier::new(loopback_client(&[&a, &b]));

        let (key, geometry) = verifier
            .measure_geometry(
                &xml,
                Some(&wanted),
                Duration::from_secs(10),
                &CancellationToken::new(),
            )
            .await
            .expect("the named file is measured");
        assert_eq!(key, wanted);
        assert_eq!(geometry.file_size, 2 * ARTICLE as u64);
        assert!(
            verifier
                .measure_geometry(
                    &xml,
                    Some("no such file"),
                    Duration::from_secs(10),
                    &CancellationToken::new(),
                )
                .await
                .is_none()
        );
    }

    #[test]
    fn geometry_key_names_the_streamable_video_file() {
        let xml = uniform_nzb(&[1000; 3]);
        let doc = nzb::parse(&nzb::decompress(&xml).unwrap()).unwrap();
        assert_eq!(
            geometry_key(&xml).as_deref(),
            Some(doc.files[0].content_hash().as_str())
        );
        assert_eq!(geometry_key(b"not an nzb"), None);
    }

    #[test]
    fn a_failed_nzb_fetch_warns_once_and_the_budget_outlasts_a_slow_indexer() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tracing_subscriber::layer::SubscriberExt;

        #[derive(Clone, Default)]
        struct Warnings(Arc<AtomicUsize>);
        impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Warnings {
            fn on_event(
                &self,
                event: &tracing::Event<'_>,
                _: tracing_subscriber::layer::Context<'_, S>,
            ) {
                if *event.metadata().level() == tracing::Level::WARN {
                    self.0.fetch_add(1, Ordering::Relaxed);
                }
            }
        }

        // #693: a large NZB from a public indexer took 15.5 s, more than v1's 8 s.
        assert!(PREFLIGHT_FETCH_TIMEOUT >= Duration::from_secs(30));
        let warnings = Warnings::default();
        let subscriber = tracing_subscriber::registry().with(warnings.clone());
        tracing::subscriber::with_default(subscriber, || {
            warn_nzb_fetch_failed(
                "idx",
                "https://indexer.invalid/get?apikey=k",
                Instant::now(),
                NzbMiss::NoNzb,
            );
        });
        assert_eq!(warnings.0.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn session_wait_returns_at_once_without_a_session() {
        let reg = SessionRegistry::new();
        assert!(
            reg.wait("tok", "movie", "tt1", Duration::from_secs(5))
                .await
        );
    }

    #[tokio::test]
    async fn session_wait_ends_when_the_session_completes() {
        let reg = Arc::new(SessionRegistry::new());
        let ct = reg.begin("tok", "movie", "tt1");
        let done = Arc::clone(&reg);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            done.complete_if_owned(&session_key("tok", "movie", "tt1"), &ct);
        });
        assert!(
            reg.wait("tok", "movie", "tt1", Duration::from_secs(5))
                .await
        );
    }

    #[tokio::test]
    async fn session_wait_gives_up_at_the_timeout_and_the_session_keeps_running() {
        let reg = SessionRegistry::new();
        let ct = reg.begin("tok", "movie", "tt1");
        assert!(
            !reg.wait("tok", "movie", "tt1", Duration::from_millis(20))
                .await
        );
        assert!(!ct.is_cancelled(), "the wait must not cancel the preflight");
    }

    #[tokio::test]
    async fn session_wait_ends_when_a_newer_session_replaces_it() {
        let reg = Arc::new(SessionRegistry::new());
        reg.begin("tok", "movie", "tt1");
        let waiter = Arc::clone(&reg);
        let wait = tokio::spawn(async move {
            waiter
                .wait("tok", "movie", "tt1", Duration::from_secs(5))
                .await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        reg.begin("tok", "movie", "tt1");
        assert!(wait.await.expect("join"));
    }
}
