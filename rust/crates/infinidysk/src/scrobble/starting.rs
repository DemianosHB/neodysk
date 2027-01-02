//! #1381: the reads of plays that are not followed yet, because their title and logins are
//! still being looked up, and the titles that turned out to have no id.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::tracker::Key;

/// How long a title without an id is not looked up again. A player opens many ranges.
const RETRY: Duration = Duration::from_mins(10);
/// Reads kept for one play that is being looked up.
const READS: usize = 64;

pub struct Starting<T> {
    waiting: HashMap<Key, Vec<T>>,
    unknown: HashMap<Key, Instant>,
}

impl<T> Default for Starting<T> {
    fn default() -> Self {
        Self {
            waiting: HashMap::new(),
            unknown: HashMap::new(),
        }
    }
}

impl<T> Starting<T> {
    /// Keeps a read of a play that is not followed. `true` when the caller has to look the
    /// play up.
    pub fn open(&mut self, key: &Key, read: T, now: Instant) -> bool {
        self.unknown.retain(|_, until| *until > now);
        if self.unknown.contains_key(key) {
            return false;
        }
        if let Some(reads) = self.waiting.get_mut(key) {
            if reads.len() < READS {
                reads.push(read);
            }
            return false;
        }
        self.waiting.insert(key.clone(), vec![read]);
        true
    }

    /// The reads that waited for the lookup of `key`.
    pub fn done(&mut self, key: &Key) -> Vec<T> {
        self.waiting.remove(key).unwrap_or_default()
    }

    /// Remembers for a while that `key` cannot be reported.
    pub fn give_up(&mut self, key: Key, now: Instant) {
        self.unknown.insert(key, now + RETRY);
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    fn key() -> Key {
        Key {
            access_id: Uuid::nil(),
            content: "movie:tt0000001".to_owned(),
        }
    }

    #[test]
    fn a_play_is_looked_up_once_and_its_reads_wait() {
        let mut starting = Starting::default();
        let now = Instant::now();
        assert!(starting.open(&key(), 1, now));
        assert!(!starting.open(&key(), 2, now));
        assert_eq!(starting.done(&key()), [1, 2]);
        assert!(starting.open(&key(), 3, now));
    }

    #[test]
    fn a_title_without_an_id_is_left_alone_for_a_while() {
        let mut starting = Starting::default();
        let now = Instant::now();
        starting.give_up(key(), now);
        assert!(!starting.open(&key(), 1, now));
        assert!(starting.open(&key(), 2, now + RETRY));
    }
}
