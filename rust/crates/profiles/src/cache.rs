//! Play-token resolution cache, ported from `backend/Services/NzbResolutionCache.cs`
//! (v1 fork). Registers a candidate group and returns one token per candidate; each token
//! points at the same ordered candidate list with its own start index so the play handler
//! can iterate from any position for fast-fail + fallback.
//!
//! Persistence (#63): with a database installed ([`ResolutionCache::set_db`]), every
//! group is also persisted to `nzb_resolution_groups` (migration 0020, v1
//! `NzbResolutionGroups`) and [`ResolutionCache::hydrate`] reloads the groups within the
//! TTL after a restart, so play URLs keep working. Expired rows are pruned opportunistically
//! every 20th persisted group (v1 purges on a timer with 5%-style semantics in the store).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use infinidysk_db::Db;
use jiff::{Span, Timestamp};
use serde::{Deserialize, Serialize};

/// Opportunistic store prune: every this many persisted groups, delete expired rows.
const PRUNE_EVERY: u64 = 20;

/// v1 `NzbResolutionCache.Candidate`.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    pub indexer_name: String,
    pub indexer_user_agent: String,
    pub nzb_url: String,
    pub title: String,
    pub size: i64,
    pub posted: Option<Timestamp>,
    pub usenet_date: Option<Timestamp>,
    pub poster: Option<String>,
    pub grabs: Option<i32>,
    pub password: Option<i32>,
    pub proxy_url: Option<String>,
    pub source_indexer_name: Option<String>,
    pub language: Option<String>,
    pub subs: Option<String>,
    pub info_hash: Option<String>,
    pub verified_available: bool,
    /// The indexer's details page, when it is safe to show to a third party
    /// ([`public_details_url`](crate::service::public_details_url)).
    pub details_url: Option<String>,
    /// The NZB URL of the listed release this one is another indexer's copy of (#1375,
    /// [`crate::merge`]). `None` for a listed release, and in groups persisted before it.
    #[serde(default)]
    pub copy_of: Option<String>,
}

/// v1 `NzbResolutionCache.Entry`.
#[derive(Debug, Clone)]
pub struct Entry {
    /// The play token this entry answers to. Every candidate of a group has its own token,
    /// and the token is the entry's exact identity: a failover carries it instead of
    /// searching the cache by content group (#944).
    pub token: String,
    pub candidates: Arc<Vec<Candidate>>,
    pub start_index: usize,
    pub r#type: String,
    pub profile_token: String,
    pub id: String,
    pub created_at: Timestamp,
}

impl Entry {
    #[must_use]
    pub fn primary(&self) -> &Candidate {
        &self.candidates[self.start_index]
    }
}

#[derive(Debug, Default)]
pub struct ResolutionCache {
    entries: RwLock<HashMap<String, Entry>>,
    /// Persisted store for the groups (#63); `None` keeps them in memory only (tests).
    db: RwLock<Option<Db>>,
    /// Retention window for persisted groups, from `play.resolution-cache-ttl-hours`.
    ttl: RwLock<Span>,
    /// Persisted groups since start, for the every-20th prune.
    persisted: AtomicU64,
}

impl ResolutionCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Installs the database handle and the retention `ttl`: `persist_group` writes each
    /// group and `hydrate` reloads the groups within the TTL after a restart (#63).
    pub fn set_db(&self, db: Db, ttl: Span) {
        *self.db.write().expect("lock") = Some(db);
        *self.ttl.write().expect("lock") = ttl;
    }

    fn db(&self) -> Option<Db> {
        self.db.read().expect("lock").clone()
    }

    /// v1 `AddGroupAsync` (in-memory part): one random 32-hex-char token per candidate.
    pub fn add_group(
        &self,
        candidates: Vec<Candidate>,
        r#type: &str,
        profile_token: &str,
        id: &str,
        now: Timestamp,
    ) -> Vec<String> {
        let candidates = Arc::new(candidates);
        let tokens: Vec<String> = (0..candidates.len()).map(|_| generate_token()).collect();
        let mut entries = self.entries.write().expect("lock");
        for (i, token) in tokens.iter().enumerate() {
            entries.insert(
                token.clone(),
                Entry {
                    token: token.clone(),
                    candidates: Arc::clone(&candidates),
                    start_index: i,
                    r#type: r#type.to_owned(),
                    profile_token: profile_token.to_owned(),
                    id: id.to_owned(),
                    created_at: now,
                },
            );
        }
        tokens
    }

    #[must_use]
    pub fn get(&self, token: &str) -> Option<Entry> {
        self.entries.read().expect("lock").get(token).cloned()
    }

    /// The entry of `token`, only when it belongs to `profile_token` and to the play
    /// content group `content_group_key` (`{type}:{id}`). A failover that carries the exact
    /// token of the stream it serves finds the candidates of that click and no other: not
    /// another token's `start_index`, not another profile's candidates (#944).
    #[must_use]
    pub fn get_exact(
        &self,
        token: &str,
        profile_token: &str,
        content_group_key: &str,
    ) -> Option<Entry> {
        self.get(token)
            .filter(|e| e.profile_token == profile_token && group_key(e) == content_group_key)
    }

    /// The entry of a play content group for a stream that only knows its release, such as a
    /// library item committed by an earlier click: its queue row stores the content group
    /// and the file name, not the token. An entry qualifies when it belongs to the group and
    /// `has_release` accepts one of its candidates, so another profile's list of releases is
    /// not taken. Among those the choice is fixed, never the map's iteration order: the
    /// newest group first, then the token whose own release is the stream's, then the lowest
    /// `start_index`, then the token (#944).
    #[must_use]
    pub fn find_for_release(
        &self,
        content_group_key: &str,
        has_release: impl Fn(&Candidate) -> bool,
    ) -> Option<Entry> {
        self.entries
            .read()
            .expect("lock")
            .values()
            .filter(|e| group_key(e) == content_group_key && e.candidates.iter().any(&has_release))
            .min_by(|a, b| {
                b.created_at
                    .cmp(&a.created_at)
                    .then_with(|| has_release(b.primary()).cmp(&has_release(a.primary())))
                    .then_with(|| a.start_index.cmp(&b.start_index))
                    .then_with(|| a.token.cmp(&b.token))
            })
            .cloned()
    }

    /// Evicts expired in-memory entries (v1 `PurgeExpiredAsync` memory half).
    pub fn purge_expired(&self, ttl: Span, now: Timestamp) {
        let cutoff = now - ttl;
        let mut entries = self.entries.write().expect("lock");
        entries.retain(|_, e| e.created_at >= cutoff);
    }

    /// Persists the group so its tokens survive a restart (v1 `NzbResolutionGroups`, #63).
    /// Best-effort: on error the in-memory entries still work, only the restart hydration
    /// misses them. Every 20th persisted group also prunes expired stored rows.
    pub async fn persist_group(
        &self,
        tokens: &[String],
        candidates: &[Candidate],
        r#type: &str,
        profile_token: &str,
        id: &str,
        created_at: Timestamp,
    ) {
        let Some(db) = self.db() else { return };
        let (Ok(candidates_json), Ok(tokens_json)) = (
            serde_json::to_string(candidates),
            serde_json::to_string(tokens),
        ) else {
            return;
        };
        let row = infinidysk_db::resolution::ResolutionGroupRow {
            id: uuid::Uuid::new_v4(),
            r#type: r#type.to_owned(),
            profile_token: profile_token.to_owned(),
            search_id: id.to_owned(),
            candidates_json,
            tokens_json,
            created_at: created_at.as_millisecond(),
        };
        if let Err(e) = db.save_resolution_group(&row).await {
            tracing::warn!(
                reason = %e,
                "could not persist the play-token group; its tokens will not survive a restart"
            );
        }
        let n = self.persisted.fetch_add(1, Ordering::Relaxed) + 1;
        if n.is_multiple_of(PRUNE_EVERY) {
            let ttl = *self.ttl.read().expect("lock");
            let cutoff = (created_at - ttl).as_millisecond();
            if let Err(e) = db.prune_resolution_groups_before(cutoff).await {
                tracing::warn!(reason = %e, "could not prune persisted play-token groups");
            }
        }
    }

    /// Loads the groups persisted within the TTL into memory (v1 `HydrateAsync`, #63).
    /// Returns how many groups were loaded, 0 without a database; a failed load is logged
    /// and yields 0. Rows whose JSON is broken or whose token/candidate counts mismatch are
    /// skipped.
    pub async fn hydrate(&self, now: Timestamp) -> usize {
        let (Some(db), ttl) = (self.db(), *self.ttl.read().expect("lock")) else {
            return 0;
        };
        let rows = match db
            .resolution_groups_since((now - ttl).as_millisecond())
            .await
        {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(reason = %e, "could not load persisted play-token groups");
                return 0;
            }
        };
        let mut loaded = 0;
        for row in rows {
            let candidates: Option<Vec<Candidate>> =
                serde_json::from_str(&row.candidates_json).ok();
            let tokens: Option<Vec<String>> = serde_json::from_str(&row.tokens_json).ok();
            let (Some(candidates), Some(tokens)) = (candidates, tokens) else {
                continue;
            };
            if tokens.len() != candidates.len() {
                continue;
            }
            let candidates = Arc::new(candidates);
            let created_at = Timestamp::from_millisecond(row.created_at).unwrap_or(now);
            {
                let mut entries = self.entries.write().expect("lock");
                for (i, token) in tokens.iter().enumerate() {
                    entries.insert(
                        token.clone(),
                        Entry {
                            token: token.clone(),
                            candidates: Arc::clone(&candidates),
                            start_index: i,
                            r#type: row.r#type.clone(),
                            profile_token: row.profile_token.clone(),
                            id: row.search_id.clone(),
                            created_at,
                        },
                    );
                }
            }
            loaded += 1;
        }
        loaded
    }

    #[cfg(test)]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.read().expect("lock").is_empty()
    }
}

/// `{type}:{id}`, the play content group an entry belongs to.
fn group_key(entry: &Entry) -> String {
    format!("{}:{}", entry.r#type, entry.id)
}

/// A play token: all 16 bytes of a random `UUIDv4` as lowercase hex (32 chars, 128 bits of which
/// 122 are random; a `UUIDv4` has 6 fixed bits). The play URL is the only authentication on its
/// route: the profile or access token must resolve to the profile that owns the entry named by the
/// play token, so the complete URL is a bearer credential. Keep both tokens private. v1 used the
/// first 8 bytes (16 chars); those entries still resolve until the cache drops them.
fn generate_token() -> String {
    use std::fmt::Write as _;
    let bytes = uuid::Uuid::new_v4();
    let b = bytes.as_bytes();
    let mut s = String::with_capacity(32);
    for byte in b {
        write!(s, "{byte:02x}").expect("writing to a String is infallible");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(nzb_url: &str) -> Candidate {
        Candidate {
            indexer_name: "idx".into(),
            indexer_user_agent: "ua".into(),
            nzb_url: nzb_url.into(),
            title: "t".into(),
            size: 1,
            posted: None,
            usenet_date: None,
            poster: None,
            grabs: None,
            password: None,
            proxy_url: None,
            source_indexer_name: None,
            language: None,
            subs: None,
            info_hash: None,
            verified_available: false,
            details_url: None,
            copy_of: None,
        }
    }

    fn now() -> Timestamp {
        "2026-01-10T12:00:00Z".parse().expect("ts")
    }

    #[test]
    fn add_group_returns_one_token_per_candidate_with_start_indices() {
        let cache = ResolutionCache::new();
        let tokens = cache.add_group(
            vec![candidate("u1"), candidate("u2"), candidate("u3")],
            "series",
            "tok",
            "tt1:1:1",
            now(),
        );
        assert_eq!(tokens.len(), 3);
        for t in &tokens {
            assert_eq!(t.len(), 32);
            assert!(
                t.chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            );
        }
        let distinct: std::collections::HashSet<&String> = tokens.iter().collect();
        assert_eq!(distinct.len(), 3);
        for (i, t) in tokens.iter().enumerate() {
            let e = cache.get(t).expect("entry");
            assert_eq!(e.start_index, i);
            assert_eq!(e.primary().nzb_url, format!("u{}", i + 1));
            assert_eq!(e.r#type, "series");
            assert_eq!(e.profile_token, "tok");
            assert_eq!(e.id, "tt1:1:1");
            assert_eq!(e.candidates.len(), 3);
        }
        assert!(cache.get("nope").is_none());
    }

    #[test]
    fn a_token_from_before_the_widening_still_resolves() {
        let cache = ResolutionCache::default();
        let legacy = "0123456789abcdef";
        cache.entries.write().expect("lock").insert(
            legacy.to_owned(),
            Entry {
                token: legacy.to_owned(),
                candidates: Arc::new(vec![candidate("u1")]),
                start_index: 0,
                r#type: "movie".to_owned(),
                profile_token: "tok".to_owned(),
                id: "tt1".to_owned(),
                created_at: now(),
            },
        );
        assert_eq!(cache.get(legacy).map(|e| e.id), Some("tt1".to_owned()));
        let fresh = cache.add_group(vec![candidate("u2")], "movie", "tok", "tt2", now());
        assert_eq!(fresh[0].len(), 32);
        assert!(cache.get(&fresh[0]).is_some());
        assert!(cache.get(legacy).is_some(), "old and new tokens coexist");
    }

    #[test]
    fn an_entry_knows_its_own_token() {
        let cache = ResolutionCache::new();
        let tokens = cache.add_group(
            vec![candidate("u1"), candidate("u2")],
            "movie",
            "tok",
            "tt1",
            now(),
        );
        for token in &tokens {
            assert_eq!(cache.get(token).expect("entry").token, *token);
        }
    }

    #[test]
    fn get_exact_answers_only_for_the_tokens_own_profile_and_group() {
        let cache = ResolutionCache::new();
        let a = cache.add_group(
            vec![candidate("a1"), candidate("a2")],
            "movie",
            "pa",
            "tt1",
            now(),
        );
        let b = cache.add_group(
            vec![candidate("b1"), candidate("b2")],
            "movie",
            "pb",
            "tt1",
            now(),
        );
        let hit = cache
            .get_exact(&a[1], "pa", "movie:tt1")
            .expect("own entry");
        assert_eq!(hit.start_index, 1);
        assert_eq!(hit.candidates[0].nzb_url, "a1");
        // Another profile's token, the other group's key and an unknown token all miss.
        assert!(cache.get_exact(&b[1], "pa", "movie:tt1").is_none());
        assert!(cache.get_exact(&a[1], "pb", "movie:tt1").is_none());
        assert!(cache.get_exact(&a[1], "pa", "movie:tt2").is_none());
        assert!(cache.get_exact("nope", "pa", "movie:tt1").is_none());
    }

    #[test]
    fn find_for_release_is_deterministic_and_never_takes_another_profiles_list() {
        let cache = ResolutionCache::new();
        let t0 = now();
        // Two profiles with the same content id and different candidate lists, and an
        // older group of the first profile with a third list.
        let old = cache.add_group(
            vec![candidate("o1"), candidate("o2"), candidate("o3")],
            "movie",
            "pa",
            "tt1",
            t0,
        );
        let a = cache.add_group(
            vec![candidate("a1"), candidate("a2"), candidate("a3")],
            "movie",
            "pa",
            "tt1",
            t0 + Span::new().seconds(10),
        );
        let b = cache.add_group(
            vec![candidate("b1"), candidate("b2")],
            "movie",
            "pb",
            "tt1",
            t0 + Span::new().seconds(20),
        );
        // The release `a2` is only in the first profile's newer group, and its own token
        // is the one whose primary it is.
        for _ in 0..50 {
            let hit = cache
                .find_for_release("movie:tt1", |c| c.nzb_url == "a2")
                .expect("the group that holds the release");
            assert_eq!(hit.token, a[1], "the token whose release is the stream's");
            assert_eq!(hit.profile_token, "pa");
        }
        // A release of the older group does not resolve to the newer groups.
        let hit = cache
            .find_for_release("movie:tt1", |c| c.nzb_url == "o3")
            .expect("old group");
        assert_eq!(hit.token, old[2]);
        // Another profile's list is found only for its own release.
        let hit = cache
            .find_for_release("movie:tt1", |c| c.nzb_url == "b2")
            .expect("profile b");
        assert_eq!(hit.token, b[1]);
        assert!(
            cache
                .find_for_release("movie:tt1", |c| c.nzb_url == "x")
                .is_none()
        );
        assert!(
            cache
                .find_for_release("movie:tt2", |c| c.nzb_url == "a2")
                .is_none()
        );
    }

    #[test]
    fn find_for_release_prefers_the_newest_group_when_two_lists_hold_the_release() {
        let cache = ResolutionCache::new();
        let t0 = now();
        let list = || vec![candidate("r1"), candidate("r2"), candidate("r3")];
        let older = cache.add_group(list(), "movie", "pa", "tt1", t0);
        let newer = cache.add_group(list(), "movie", "pa", "tt1", t0 + Span::new().seconds(5));
        assert_ne!(older[0], newer[0]);
        for _ in 0..50 {
            let hit = cache
                .find_for_release("movie:tt1", |c| c.nzb_url == "r3")
                .expect("hit");
            assert_eq!(hit.token, newer[2]);
        }
    }

    #[test]
    fn purge_expired_evicts_old_entries() {
        let cache = ResolutionCache::new();
        let t0 = now();
        let tokens = cache.add_group(vec![candidate("u1")], "movie", "tok", "tt1", t0);
        cache.purge_expired(Span::new().hours(1), t0 + Span::new().minutes(30));
        assert!(!cache.is_empty());
        cache.purge_expired(Span::new().hours(1), t0 + Span::new().hours(2));
        assert!(cache.is_empty());
        assert!(tokens.iter().all(|t| cache.get(t).is_none()));
    }

    #[tokio::test]
    async fn groups_survive_a_restart_through_the_database() {
        let path =
            std::env::temp_dir().join(format!("infinidysk-cache-{}.sqlite", uuid::Uuid::new_v4()));
        let url = format!("sqlite:{}", path.display());
        // Hours, not days: `Timestamp - Span` rejects calendar units.
        let ttl = Span::new().hours(168);
        let now = Timestamp::now();
        let candidates = vec![candidate("u1"), candidate("u2")];
        let db = infinidysk_db::Db::connect(&url).await.expect("connect");
        let cache = ResolutionCache::new();
        cache.set_db(db.clone(), ttl);
        let tokens = cache.add_group(candidates.clone(), "movie", "tok", "tt1", now);
        cache
            .persist_group(&tokens, &candidates, "movie", "tok", "tt1", now)
            .await;
        drop(cache);
        drop(db);
        // "Restart": a fresh cache over the same database file hydrates the group (#63).
        let db = infinidysk_db::Db::connect(&url).await.expect("reconnect");
        let cache = ResolutionCache::new();
        cache.set_db(db, ttl);
        assert_eq!(cache.hydrate(Timestamp::now()).await, 1);
        let e = cache.get(&tokens[1]).expect("token survives the restart");
        assert_eq!(e.start_index, 1);
        assert_eq!(e.primary().nzb_url, "u2");
        assert_eq!(e.r#type, "movie");
        assert_eq!(e.profile_token, "tok");
        assert_eq!(e.id, "tt1");
        assert_eq!(e.candidates.len(), 2);
    }
}
