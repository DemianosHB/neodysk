//! The `OpenSubtitles` hash of a file (#942): its size plus the sums of its first and last
//! 64 KiB as little-endian `u64` words, wrapping, in 16 lowercase hex digits. Stremio and
//! other clients look subtitles up by it.
//!
//! Computing it reads the file's first and last segment, so it is only ever done for a file
//! whose geometry is measured (the tail position is then right) and never while a stream list
//! is built. The result is cached per file content hash with the size it was computed for.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

/// Bytes hashed at each end of the file.
pub const HASH_WINDOW: usize = 65_536;
/// Files shorter than two windows get no hash.
pub const MIN_FILE: u64 = 2 * HASH_WINDOW as u64;
/// Entries kept; the oldest goes first.
const MAX_ENTRIES: usize = 4096;

/// The hash of a file of `size` bytes whose first and last [`HASH_WINDOW`] bytes are `head`
/// and `tail`. `None` for a file under 128 KiB or a window of the wrong length.
#[must_use]
pub fn opensubtitles_hash(size: u64, head: &[u8], tail: &[u8]) -> Option<String> {
    if size < MIN_FILE || head.len() != HASH_WINDOW || tail.len() != HASH_WINDOW {
        return None;
    }
    let sum = |window: &[u8]| {
        window.as_chunks::<8>().0.iter().fold(0u64, |acc, word| {
            acc.wrapping_add(u64::from_le_bytes(*word))
        })
    };
    let hash = size.wrapping_add(sum(head)).wrapping_add(sum(tail));
    Some(format!("{hash:016x}"))
}

/// Hashes computed so far, by file content hash. An entry carries the file size it was
/// computed for, and a lookup names the size it expects: a hash never goes with another size.
#[derive(Debug, Default)]
pub struct SubtitleHashes {
    entries: Mutex<Stored>,
}

/// An insertion counter and the entries: (inserted at, file size, hash) by content hash.
#[derive(Debug, Default)]
struct Stored {
    counter: u64,
    map: HashMap<String, (u64, u64, String)>,
}

impl SubtitleHashes {
    /// The hash stored for `key` when it was computed for a file of `size` bytes.
    #[must_use]
    pub fn get(&self, key: &str, size: u64) -> Option<String> {
        let entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries
            .map
            .get(key)
            .filter(|(_, stored_size, _)| *stored_size == size)
            .map(|(_, _, hash)| hash.clone())
    }

    pub fn store(&self, key: &str, size: u64, hash: String) {
        let mut stored = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        stored.counter += 1;
        let at = stored.counter;
        if stored.map.len() >= MAX_ENTRIES
            && !stored.map.contains_key(key)
            && let Some(oldest) = stored
                .map
                .iter()
                .min_by_key(|(_, (n, ..))| *n)
                .map(|(k, _)| k.clone())
        {
            stored.map.remove(&oldest);
        }
        stored.map.insert(key.to_owned(), (at, size, hash));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(words: &[(usize, u64)]) -> Vec<u8> {
        let mut bytes = vec![0u8; HASH_WINDOW];
        for (i, word) in words {
            bytes[i * 8..i * 8 + 8].copy_from_slice(&word.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn the_hash_is_the_size_plus_both_window_sums() {
        // 131072 + 1 (head word 0) + 2 << 32 (tail word 5).
        let head = window(&[(0, 1)]);
        let tail = window(&[(5, 2 << 32)]);
        assert_eq!(
            opensubtitles_hash(131_072, &head, &tail).as_deref(),
            Some("0000000200020001")
        );
    }

    #[test]
    fn the_sum_wraps_and_the_words_are_little_endian() {
        let head = window(&[(0, u64::MAX)]);
        let tail = window(&[]);
        // 131072 + (2^64 - 1) wraps to 131071.
        assert_eq!(
            opensubtitles_hash(131_072, &head, &tail).as_deref(),
            Some("000000000001ffff")
        );
        // The bytes 01 00 .. 00 are the word 1, not 1 << 56.
        let head = window(&[]);
        let mut tail = window(&[]);
        tail[HASH_WINDOW - 8] = 1;
        assert_eq!(
            opensubtitles_hash(131_072, &head, &tail).as_deref(),
            Some("0000000000020001")
        );
    }

    #[test]
    fn small_files_and_wrong_windows_get_no_hash() {
        let w = window(&[]);
        assert_eq!(opensubtitles_hash(131_071, &w, &w), None);
        assert_eq!(opensubtitles_hash(200_000, &w[1..], &w), None);
        assert_eq!(opensubtitles_hash(200_000, &w, &w[..8]), None);
    }

    #[test]
    fn a_stored_hash_answers_only_for_the_size_it_was_computed_for() {
        let hashes = SubtitleHashes::default();
        hashes.store("key", 1_000_000, "00000000000000aa".into());
        assert_eq!(
            hashes.get("key", 1_000_000).as_deref(),
            Some("00000000000000aa")
        );
        assert_eq!(hashes.get("key", 999_999), None);
        assert_eq!(hashes.get("other", 1_000_000), None);
    }
}
