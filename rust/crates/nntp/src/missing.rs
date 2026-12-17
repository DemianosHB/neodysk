//! Articles a backbone (or a provider without one) recently answered as missing, so
//! repeat requests skip it without touching the network.

use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

const TTL: Duration = Duration::from_secs(300);
const MAX_ENTRIES: usize = 10_000;
/// Shards of the map, so concurrent lookups on different articles do not queue on one
/// lock at high connection fan-out. A power of two; the key is a hash, so the low bits
/// spread evenly.
const SHARDS: usize = 16;

pub(crate) struct Missing {
    shards: [Mutex<Inner>; SHARDS],
    hits: AtomicU64,
}

impl Default for Missing {
    fn default() -> Self {
        Self {
            shards: std::array::from_fn(|_| Mutex::new(Inner::default())),
            hits: AtomicU64::new(0),
        }
    }
}

#[derive(Default)]
struct Inner {
    expires: HashMap<u128, Instant>,
    /// Insertion order; every entry lives [`TTL`], so the front expires first.
    order: VecDeque<(u128, Instant)>,
}

/// `group` is a backbone or provider key; the newline cannot occur in a message-id.
/// Hashed instead of concatenated, so a lookup needs no heap allocation.
fn key(group: &str, message_id: &str) -> u128 {
    let mut hash = Sha256::new();
    hash.update(group.as_bytes());
    hash.update(b"\n");
    hash.update(message_id.as_bytes());
    let digest = hash.finalize();
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    u128::from_be_bytes(bytes)
}

impl Missing {
    pub(crate) fn contains(&self, group: &str, message_id: &str) -> bool {
        let hit = self.peek(group, message_id);
        if hit {
            self.hits.fetch_add(1, Ordering::Relaxed);
        }
        hit
    }

    /// Like [`contains`](Self::contains), without counting a hit: for a check that only
    /// predicts what a request would do, such as whether a hedge has a provider to ask.
    pub(crate) fn peek(&self, group: &str, message_id: &str) -> bool {
        let now = Instant::now();
        let key = key(group, message_id);
        let shard = &self.shards[(key as usize) & (SHARDS - 1)];
        shard
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .expires
            .get(&key)
            .is_some_and(|&at| at > now)
    }

    pub(crate) fn insert(&self, group: &str, message_id: &str) {
        let now = Instant::now();
        let key = key(group, message_id);
        let shard = &self.shards[(key as usize) & (SHARDS - 1)];
        let mut inner = shard.lock().unwrap_or_else(PoisonError::into_inner);
        while let Some((front, at)) = inner.order.front()
            && (*at <= now || inner.order.len() >= MAX_ENTRIES)
        {
            let (front, at) = (*front, *at);
            inner.order.pop_front();
            // A re-inserted key has a later expiry and stays.
            if inner.expires.get(&front) == Some(&at) {
                inner.expires.remove(&front);
            }
        }
        let at = now + TTL;
        inner.expires.insert(key, at);
        inner.order.push_back((key, at));
    }

    /// Requests answered from here since start.
    pub(crate) fn hits(&self) -> u64 {
        self.hits.load(Ordering::Relaxed)
    }
}
