//! Time-based one-time passwords (RFC 6238, HMAC-SHA-1, 6 digits, 30-second steps) and the
//! recovery codes that stand in for them. Pure functions: no I/O, no clock.

use std::fmt::Write as _;

use hmac::{Hmac, KeyInit as _, Mac as _};
use sha1::Sha1;
use sha2::{Digest as _, Sha256};

/// Length of a time step in seconds.
pub const STEP_SECS: u64 = 30;
/// Digits in a code.
pub const DIGITS: u32 = 6;
/// Steps either side of the current one that still count, for a clock that is a little off.
pub const SKEW: u64 = 1;
/// Recovery codes handed out on enrollment.
pub const RECOVERY_CODES: usize = 10;
const SECRET_BYTES: usize = 20;
const BASE32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
/// 32 distinct symbols without the look-alikes `0 1 i o`.
const RECOVERY_ALPHABET: &[u8; 32] = b"abcdefghjklmnpqrstuvwxyz23456789";

/// The 30-second step a Unix time falls in.
#[must_use]
pub const fn step_of(unix_secs: u64) -> u64 {
    unix_secs / STEP_SECS
}

/// RFC 4226 HOTP of `secret` at `counter`, truncated to `digits` digits.
#[must_use]
pub fn hotp(secret: &[u8], counter: u64, digits: u32) -> u32 {
    let mut mac = Hmac::<Sha1>::new_from_slice(secret).expect("HMAC accepts keys of any length");
    mac.update(&counter.to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let offset = usize::from(digest[19] & 0x0f);
    let word = u32::from_be_bytes([
        digest[offset] & 0x7f,
        digest[offset + 1],
        digest[offset + 2],
        digest[offset + 3],
    ]);
    word % 10u32.pow(digits)
}

/// The code for a step, zero padded.
#[must_use]
pub fn code_at(secret: &[u8], step: u64) -> String {
    format!(
        "{:0width$}",
        hotp(secret, step, DIGITS),
        width = DIGITS as usize
    )
}

/// The step `code` is valid for at `unix_secs`, within [`SKEW`] steps, if it is one.
/// Every candidate is compared, so the time taken does not say which step matched.
#[must_use]
pub fn matching_step(secret: &[u8], code: &str, unix_secs: u64) -> Option<u64> {
    let code = code.trim();
    if code.len() != DIGITS as usize || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let now = step_of(unix_secs);
    let mut found = None;
    for step in now.saturating_sub(SKEW)..=now + SKEW {
        if infinidysk_core::secret::same(code_at(secret, step).as_bytes(), code.as_bytes()) {
            found = Some(step);
        }
    }
    found
}

/// A fresh random secret.
///
/// # Errors
/// When the operating system cannot provide randomness.
pub fn new_secret() -> Result<Vec<u8>, getrandom::Error> {
    let mut secret = vec![0; SECRET_BYTES];
    getrandom::fill(&mut secret)?;
    Ok(secret)
}

/// RFC 4648 base32 without padding, the form authenticator apps take.
#[must_use]
pub fn base32(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(5) * 8);
    let (mut buffer, mut bits) = (0u32, 0u32);
    for byte in bytes {
        buffer = (buffer << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(char::from(BASE32[((buffer >> bits) & 31) as usize]));
        }
    }
    if bits > 0 {
        out.push(char::from(BASE32[((buffer << (5 - bits)) & 31) as usize]));
    }
    out
}

/// Decodes [`base32`] output; `None` for any other character.
#[must_use]
pub fn unbase32(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 5 / 8);
    let (mut buffer, mut bits) = (0u32, 0u32);
    for c in text.bytes() {
        let value = BASE32.iter().position(|b| *b == c.to_ascii_uppercase())?;
        buffer = (buffer << 5) | u32::try_from(value).ok()?;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((buffer >> bits) & 0xff).ok()?);
        }
    }
    Some(out)
}

/// The `otpauth://` link an authenticator app reads from a QR code.
#[must_use]
pub fn otpauth_uri(issuer: &str, account: &str, secret_base32: &str) -> String {
    let issuer = escape(issuer);
    format!(
        "otpauth://totp/{issuer}:{}?secret={secret_base32}&issuer={issuer}&algorithm=SHA1&digits={DIGITS}&period={STEP_SECS}",
        escape(account)
    )
}

fn escape(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}"); // Writing to a String cannot fail.
        }
    }
    out
}

/// [`RECOVERY_CODES`] new recovery codes, each `xxxxx-xxxxx`.
///
/// # Errors
/// When the operating system cannot provide randomness.
pub fn new_recovery_codes() -> Result<Vec<String>, getrandom::Error> {
    (0..RECOVERY_CODES)
        .map(|_| {
            let mut bytes = [0u8; 10];
            getrandom::fill(&mut bytes)?;
            let mut code = String::with_capacity(11);
            for (i, byte) in bytes.iter().enumerate() {
                if i == 5 {
                    code.push('-');
                }
                // 32 symbols: the low five bits pick one without bias.
                code.push(char::from(RECOVERY_ALPHABET[usize::from(byte & 31)]));
            }
            Ok(code)
        })
        .collect()
}

/// Whether `input` looks like a recovery code rather than a 6-digit code.
#[must_use]
pub fn looks_like_recovery(input: &str) -> bool {
    normalize_recovery(input).len() == 10
}

fn normalize_recovery(input: &str) -> String {
    input
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// What is stored for a recovery code: SHA-256 hex of the code without dash and case. The
/// codes are random, so a plain hash is enough.
#[must_use]
pub fn hash_recovery(input: &str) -> String {
    let digest = Sha256::digest(normalize_recovery(input).as_bytes());
    digest.iter().fold(String::with_capacity(64), |mut hex, b| {
        let _ = write!(hex, "{b:02x}"); // Writing to a String cannot fail.
        hex
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RFC_SECRET: &[u8] = b"12345678901234567890";

    #[test]
    fn the_recovery_alphabet_has_32_distinct_symbols() {
        let distinct: std::collections::HashSet<_> = RECOVERY_ALPHABET.iter().collect();
        assert_eq!(distinct.len(), 32);
    }

    #[test]
    fn rfc_6238_test_vectors() {
        // RFC 6238 appendix B, SHA-1, 8 digits.
        for (time, code) in [
            (59, 94_287_082),
            (1_111_111_109, 7_081_804),
            (1_111_111_111, 14_050_471),
            (1_234_567_890, 89_005_924),
            (2_000_000_000, 69_279_037),
            (20_000_000_000, 65_353_130),
        ] {
            assert_eq!(hotp(RFC_SECRET, step_of(time), 8), code, "at {time}");
        }
    }

    #[test]
    fn rfc_4226_counter_vectors() {
        for (counter, code) in [(0, 755_224), (1, 287_082), (9, 520_489)] {
            assert_eq!(hotp(RFC_SECRET, counter, 6), code);
        }
    }

    #[test]
    fn codes_are_zero_padded_to_six_digits() {
        // About one code in ten starts with 0; scan until one does.
        let padded = (0..2000)
            .map(|s| code_at(RFC_SECRET, s))
            .find(|c| c.starts_with('0'));
        assert_eq!(padded.expect("some code starts with 0").len(), 6);
    }

    #[test]
    fn the_skew_window_is_one_step_either_side() {
        let time = 1_000_000_u64;
        let now = step_of(time);
        for (step, ok) in [
            (now - 2, false),
            (now - 1, true),
            (now, true),
            (now + 1, true),
            (now + 2, false),
        ] {
            let code = code_at(RFC_SECRET, step);
            assert_eq!(
                matching_step(RFC_SECRET, &code, time),
                ok.then_some(step),
                "step offset {}",
                i128::from(step) - i128::from(now)
            );
        }
    }

    #[test]
    fn malformed_codes_never_match() {
        for bad in ["", "12345", "1234567", "abcdef", "12 456"] {
            assert_eq!(matching_step(RFC_SECRET, bad, 59), None, "{bad:?}");
        }
        // Surrounding whitespace is fine; a pasted code often has it.
        let code = code_at(RFC_SECRET, step_of(59));
        assert!(matching_step(RFC_SECRET, &format!(" {code}\n"), 59).is_some());
    }

    #[test]
    fn base32_round_trips_and_matches_rfc_4648() {
        assert_eq!(base32(b"foobar"), "MZXW6YTBOI");
        assert_eq!(base32(b"fooba"), "MZXW6YTB");
        assert_eq!(unbase32("MZXW6YTBOI").as_deref(), Some(&b"foobar"[..]));
        assert_eq!(unbase32("mzxw6ytb").as_deref(), Some(&b"fooba"[..]));
        assert_eq!(unbase32("not base32!"), None);
        let secret = new_secret().unwrap();
        assert_eq!(secret.len(), 20);
        assert_eq!(unbase32(&base32(&secret)), Some(secret));
    }

    #[test]
    fn the_otpauth_uri_escapes_issuer_and_account() {
        let uri = otpauth_uri("neodysk", "ann lee@home", "ABC234");
        assert_eq!(
            uri,
            "otpauth://totp/neodysk:ann%20lee%40home?secret=ABC234&issuer=neodysk&algorithm=SHA1&digits=6&period=30"
        );
    }

    #[test]
    fn recovery_codes_are_unique_and_hash_without_dash_or_case() {
        let codes = new_recovery_codes().unwrap();
        assert_eq!(codes.len(), RECOVERY_CODES);
        let mut seen = std::collections::HashSet::new();
        for code in &codes {
            assert_eq!(code.len(), 11);
            assert_eq!(code.as_bytes()[5], b'-');
            assert!(looks_like_recovery(code));
            assert!(seen.insert(hash_recovery(code)));
        }
        let code = &codes[0];
        assert_eq!(
            hash_recovery(code),
            hash_recovery(&code.replace('-', "").to_uppercase())
        );
        assert_ne!(hash_recovery(code), hash_recovery(&codes[1]));
        assert!(!looks_like_recovery("123456"));
    }
}
