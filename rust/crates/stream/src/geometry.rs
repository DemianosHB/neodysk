//! Posted geometry a provider quorum measured, cached per file so an ephemeral reader
//! (direct play's adhoc item) starts healed instead of re-paying the quorum walk (#358).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use infinidysk_nntp::Placement;
use tokio::time::Instant;

/// Entry cap; one entry is 24 bytes of geometry plus the key.
pub const MAX_ENTRIES: usize = 4096;

/// A run posted uniformly: every article `part_len` bytes, the whole file `file_size`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HealedGeometry {
    pub part_len: u64,
    pub file_size: u64,
    /// Segments in the run.
    pub segments: usize,
}

impl HealedGeometry {
    /// The uniform geometry a quorum-measured `placement` proves for a run of
    /// `segments` articles: a multipart article whose part tiles its posted offset
    /// (part p at (p-1)*len), with as many parts as segments and a consistent file
    /// size, measures the whole run. A placement without a quorum measures nothing.
    #[must_use]
    pub fn from_placement(placement: &Placement, segments: usize) -> Option<Self> {
        if !placement.quorum() {
            return None;
        }
        let len = placement.decoded.unwrap_or(placement.len);
        let part = placement.part?;
        let total = placement.total?;
        let ordinal = u64::from(part.checked_sub(1)?);
        let parts = u64::from(total);
        if len == 0
            || total == 0
            || parts != u64::try_from(segments).ok()?
            || placement.offset != ordinal * len
            || placement.file_size <= (parts - 1) * len
            || placement.file_size > parts * len
        {
            return None;
        }
        Some(Self {
            part_len: len,
            file_size: placement.file_size,
            segments,
        })
    }
}

/// Lookups and writes of a [`GeometryCache`] since process start, read by the metrics
/// sampler: `hit` served a live entry, `miss` found none (absent or expired), `store`
/// wrote a quorum measurement.
#[derive(Debug, Default)]
pub struct GeometryStats {
    hits: AtomicU64,
    misses: AtomicU64,
    stores: AtomicU64,
    /// Files whose layout a provider quorum adopted, and the microseconds each took from
    /// its first untrusted read to the adoption.
    adoptions: AtomicU64,
    adoption_micros: AtomicU64,
}

impl GeometryStats {
    /// `(files, seconds)`: how many files adopted a posted layout since process start
    /// and the time they took from their first untrusted read, summed.
    #[must_use]
    pub fn adoptions(&self) -> (u64, f64) {
        let micros = self.adoption_micros.load(Ordering::Relaxed);
        #[allow(clippy::cast_precision_loss, reason = "a metric sum")]
        let seconds = micros as f64 / 1_000_000.0;
        (self.adoptions.load(Ordering::Relaxed), seconds)
    }

    pub(crate) fn record_adoption(&self, took: Duration) {
        self.adoptions.fetch_add(1, Ordering::Relaxed);
        let micros = u64::try_from(took.as_micros()).unwrap_or(u64::MAX);
        self.adoption_micros.fetch_add(micros, Ordering::Relaxed);
    }

    /// `(hits, misses, stores)` since process start.
    #[must_use]
    pub fn counts(&self) -> (u64, u64, u64) {
        (
            self.hits.load(Ordering::Relaxed),
            self.misses.load(Ordering::Relaxed),
            self.stores.load(Ordering::Relaxed),
        )
    }
}

/// Process-wide cache of healed geometry, keyed by a file's content hash (the NZB's
/// segment ids of that file). Entries expire after `ttl`; the cap evicts the
/// soonest-expiring entry first.
#[derive(Debug)]
pub struct GeometryCache {
    ttl: Mutex<Duration>,
    entries: Mutex<HashMap<String, Entry>>,
    stats: GeometryStats,
}

#[derive(Debug)]
struct Entry {
    geometry: HealedGeometry,
    expires_at: Instant,
    /// Measured here and not handed out by [`GeometryCache::take_unsaved`] yet.
    unsaved: bool,
}

impl GeometryCache {
    #[must_use]
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl: Mutex::new(ttl),
            entries: Mutex::default(),
            stats: GeometryStats::default(),
        }
    }

    /// The cache's lookup counters, for `infinidysk_geometry_cache_total`.
    #[must_use]
    pub fn stats(&self) -> &GeometryStats {
        &self.stats
    }

    /// Later stores expire after `ttl`; entries already cached keep their expiry.
    pub fn set_ttl(&self, ttl: Duration) {
        *self.ttl.lock().unwrap_or_else(PoisonError::into_inner) = ttl;
    }

    #[must_use]
    pub fn get(&self, key: &str) -> Option<HealedGeometry> {
        let geometry = {
            let mut entries = self.lock_entries();
            match entries.get(key) {
                Some(entry) if Instant::now() <= entry.expires_at => Some(entry.geometry),
                Some(_) => {
                    entries.remove(key);
                    None
                }
                None => None,
            }
        };
        let counter = if geometry.is_some() {
            &self.stats.hits
        } else {
            &self.stats.misses
        };
        counter.fetch_add(1, Ordering::Relaxed);
        geometry
    }

    pub fn store(&self, key: &str, geometry: HealedGeometry) {
        let ttl = *self.ttl.lock().unwrap_or_else(PoisonError::into_inner);
        self.insert(key, geometry, ttl, true);
        self.stats.stores.fetch_add(1, Ordering::Relaxed);
    }

    /// Takes back a measurement saved by an earlier run, with the life it has left.
    /// Anything measured since wins over it.
    pub fn restore(&self, key: &str, geometry: HealedGeometry, ttl: Duration) {
        if !self.lock_entries().contains_key(key) {
            self.insert(key, geometry, ttl, false);
        }
    }

    /// The measurements stored since the last call, each with the life it has left.
    #[must_use]
    pub fn take_unsaved(&self) -> Vec<(String, HealedGeometry, Duration)> {
        let now = Instant::now();
        self.lock_entries()
            .iter_mut()
            .filter(|(_, entry)| entry.unsaved && now < entry.expires_at)
            .map(|(key, entry)| {
                entry.unsaved = false;
                (key.clone(), entry.geometry, entry.expires_at - now)
            })
            .collect()
    }

    fn insert(&self, key: &str, geometry: HealedGeometry, ttl: Duration, unsaved: bool) {
        let now = Instant::now();
        let mut entries = self.lock_entries();
        entries.retain(|_, entry| now <= entry.expires_at);
        while entries.len() >= MAX_ENTRIES {
            let Some(oldest) = entries
                .iter()
                .min_by_key(|(_, entry)| entry.expires_at)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            entries.remove(&oldest);
        }
        entries.insert(
            key.to_owned(),
            Entry {
                geometry,
                expires_at: now + ttl,
                unsaved,
            },
        );
    }

    #[cfg(test)]
    pub fn clear(&self) {
        self.lock_entries().clear();
    }

    fn lock_entries(&self) -> MutexGuard<'_, HashMap<String, Entry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gaps::tests::placement;

    #[test]
    fn a_quorum_placement_measures_a_uniform_run() {
        let geometry =
            HealedGeometry::from_placement(&placement(3, 10, 2000, 1000, 10_000, 2, true), 10);
        assert_eq!(
            geometry,
            Some(HealedGeometry {
                part_len: 1000,
                file_size: 10_000,
                segments: 10,
            })
        );
    }

    #[test]
    fn a_placement_without_a_quorum_or_tiling_measures_nothing() {
        for (providers, agree) in [(1, true), (2, false)] {
            assert_eq!(
                HealedGeometry::from_placement(
                    &placement(3, 10, 2000, 1000, 10_000, providers, agree),
                    10
                ),
                None
            );
        }
        // Part 3 posted at 2004 does not tile (p-1)*len.
        assert_eq!(
            HealedGeometry::from_placement(&placement(3, 10, 2004, 1000, 10_000, 2, true), 10),
            None
        );
        // Fewer parts than segments: the run was not measured whole.
        assert_eq!(
            HealedGeometry::from_placement(&placement(3, 9, 2000, 1000, 10_000, 2, true), 10),
            None
        );
    }

    #[test]
    fn hits_misses_and_stores_are_counted() {
        let cache = GeometryCache::new(Duration::from_secs(60));
        let geometry = HealedGeometry {
            part_len: 1000,
            file_size: 10_000,
            segments: 10,
        };
        assert_eq!(cache.stats().counts(), (0, 0, 0));
        assert_eq!(cache.get("a"), None, "an unknown file is a miss");
        cache.store("a", geometry);
        assert_eq!(cache.get("a"), Some(geometry));
        assert_eq!(cache.stats().counts(), (1, 1, 1));
    }

    #[tokio::test(start_paused = true)]
    async fn entries_expire_and_the_cap_evicts_the_soonest_expiring() {
        let cache = GeometryCache::new(Duration::from_secs(60));
        let geometry = HealedGeometry {
            part_len: 1000,
            file_size: 10_000,
            segments: 10,
        };
        cache.store("a", geometry);
        assert_eq!(cache.get("a"), Some(geometry));

        tokio::time::advance(Duration::from_secs(61)).await;
        assert_eq!(cache.get("a"), None, "expired entries are not served");
        assert_eq!(
            cache.stats().counts(),
            (1, 1, 1),
            "the expired lookup counts as a miss, not a hit"
        );

        for i in 0..MAX_ENTRIES {
            cache.store(&format!("k{i}"), geometry);
        }
        cache.store("last", geometry);
        assert_eq!(cache.lock_entries().len(), MAX_ENTRIES);
        let kept = (0..MAX_ENTRIES)
            .filter(|i| cache.get(&format!("k{i}")).is_some())
            .count();
        assert_eq!(
            kept,
            MAX_ENTRIES - 1,
            "one entry was evicted to fit the cap"
        );
        assert_eq!(cache.get("last"), Some(geometry));
    }

    #[test]
    fn hands_out_new_measurements_once_and_takes_saved_ones_back() {
        let geometry = |file_size| HealedGeometry {
            part_len: 1000,
            file_size,
            segments: 10,
        };
        let cache = GeometryCache::new(Duration::from_secs(60));
        cache.store("new", geometry(10_000));
        cache.restore("saved", geometry(9_000), Duration::from_secs(30));
        // A restored entry never replaces what was measured since the start.
        cache.restore("new", geometry(1), Duration::from_secs(30));
        assert_eq!(cache.get("new"), Some(geometry(10_000)));
        assert_eq!(cache.get("saved"), Some(geometry(9_000)));

        let unsaved = cache.take_unsaved();
        assert_eq!(unsaved.len(), 1);
        assert_eq!(
            (unsaved[0].0.as_str(), unsaved[0].1),
            ("new", geometry(10_000))
        );
        assert!(unsaved[0].2 > Duration::from_secs(50));
        assert!(cache.take_unsaved().is_empty());
    }
}
