//! Comparing secrets without leaking where they differ.
//!
//! The API key gates, the `WebDAV` logins and the SAB authentication all compare a
//! caller-supplied secret against a configured one; a plain `==` exits at the first
//! differing byte and leaks a shared prefix through timing.

/// Compares two secrets without an early exit, so a timing side channel cannot reveal a
/// shared prefix.
#[must_use]
pub fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_compares_the_whole_of_both_secrets() {
        assert!(same(b"", b""));
        assert!(same(b"correct horse", b"correct horse"));
        assert!(!same(b"correct horse", b"correct horsf"));
        assert!(!same(b"correct horse", b"correct horse "));
        assert!(!same(b"", b"x"));
        assert!(!same(b"x", b""));
    }
}
