//! Backup encryption with `age`, keyed by a passphrase (the scrypt recipient). Everything
//! is streamed through a `0600` part file, so a multi-gigabyte dump is never held in memory
//! and never becomes readable to another user, whatever the umask.

use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use age::scrypt;
use age::secrecy::SecretString;

use tokio_util::sync::CancellationToken;

use super::files::{self, Part};

/// What an encrypted backup's file name ends with.
pub(super) const SUFFIX: &str = ".age";
/// The header every age file starts with.
const HEADER: &[u8] = b"age-encryption.org/v1";

/// Why encryption or decryption did not finish. Every message is for a user and names no
/// path, URL or passphrase.
#[derive(Debug, thiserror::Error)]
pub(super) enum Error {
    #[error("The encrypted backup could not be written: {0}")]
    Encrypt(io::Error),
    #[error("This backup is encrypted. Set the backup passphrase to read it.")]
    NeedPassphrase,
    #[error("The backup passphrase does not open this backup.")]
    WrongPassphrase,
    #[error("The encrypted backup is damaged: {0}")]
    Damaged(String),
    #[error("The decrypted copy could not be written: {0}")]
    Decrypt(io::Error),
    #[error("Cancelled")]
    Cancelled,
}

/// `Error` as an `io::Error` for the blocking-job plumbing: a cancel keeps its kind so the
/// callers can tell it from a failure.
pub(super) fn into_io(error: Error) -> io::Error {
    match error {
        Error::Cancelled => io::ErrorKind::Interrupted.into(),
        other => io::Error::other(other),
    }
}

/// Whether the first bytes are an age header.
pub(super) fn is_age(bytes: &[u8]) -> bool {
    bytes.starts_with(HEADER)
}

/// Encrypts `src` into a new `0600` file at `dst`, which is removed if anything fails.
/// `work_factor` overrides the scrypt cost; `None` targets about one second on this
/// machine, which is what a backup written for a human should cost.
pub(super) fn encrypt(
    src: &Path,
    dst: &Path,
    passphrase: &str,
    work_factor: Option<u8>,
    cancel: &CancellationToken,
) -> Result<u64, Error> {
    if passphrase.is_empty() {
        return Err(Error::NeedPassphrase);
    }
    let mut recipient = scrypt::Recipient::new(secret(passphrase));
    if let Some(log_n) = work_factor {
        recipient.set_work_factor(log_n);
    }
    let source = File::open(src).map_err(Error::Encrypt)?;
    let (part, file) = Part::create(dst.to_owned()).map_err(Error::Encrypt)?;
    let encryptor = age::Encryptor::with_recipients(std::iter::once(&recipient as _))
        .map_err(|e| Error::Encrypt(io::Error::other(e)))?;
    let mut writer = encryptor
        .wrap_output(BufWriter::new(file))
        .map_err(|e| Error::Encrypt(io::Error::other(e)))?;
    {
        let mut reader = BufReader::new(source);
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let n = reader.read(&mut buf).map_err(Error::Encrypt)?;
            if n == 0 {
                break;
            }
            writer.write_all(&buf[..n]).map_err(Error::Encrypt)?;
        }
    }
    let file = writer
        .finish()
        .map_err(|e| Error::Encrypt(io::Error::other(e)))?
        .into_inner()
        .map_err(|e| Error::Encrypt(e.into_error()))?;
    let written = file.metadata().map_err(Error::Encrypt)?.len();
    file.sync_all().map_err(Error::Encrypt)?;
    drop(file);
    let path: PathBuf = part.keep();
    files::sync_dir(path.parent().unwrap_or_else(|| Path::new("."))).map_err(Error::Encrypt)?;
    Ok(written)
}

/// Decrypts `src` into a new `0600` file at `dst`, which is removed if anything fails.
pub(super) fn decrypt(
    src: &Path,
    dst: &Path,
    passphrase: &str,
    cancel: &CancellationToken,
) -> Result<u64, Error> {
    if passphrase.is_empty() {
        return Err(Error::NeedPassphrase);
    }
    let identity = scrypt::Identity::new(secret(passphrase));
    let source = File::open(src).map_err(Error::Decrypt)?;
    let decryptor =
        age::Decryptor::new_buffered(BufReader::new(source)).map_err(|e| damaged(&e))?;
    let mut reader = decryptor
        .decrypt(std::iter::once(&identity as _))
        .map_err(|e| match e {
            age::DecryptError::ExcessiveWork { .. } => {
                Error::Damaged("the passphrase cost is above what this server accepts".to_owned())
            }
            age::DecryptError::DecryptionFailed
            | age::DecryptError::KeyDecryptionFailed
            | age::DecryptError::NoMatchingKeys => Error::WrongPassphrase,
            other => damaged(&other),
        })?;
    let (part, file) = Part::create(dst.to_owned()).map_err(Error::Decrypt)?;
    let mut writer = BufWriter::new(file);
    // Reading the age stream fails on damaged data; a failed write is the disk's fault.
    let written = copy_decrypted(&mut reader, &mut writer, cancel)?;
    let file = writer
        .into_inner()
        .map_err(|e| Error::Decrypt(e.into_error()))?;
    file.sync_all().map_err(Error::Decrypt)?;
    drop(file);
    part.keep();
    Ok(written)
}

/// Why an age file could not be opened at all: a truncated or foreign file, never a wrong
/// passphrase (that surfaces later, when the payload is unwrapped).
fn damaged(error: &age::DecryptError) -> Error {
    Error::Damaged(match error {
        age::DecryptError::UnknownFormat => "the file is not an age file".to_owned(),
        other => other.to_string(),
    })
}

fn secret(passphrase: &str) -> SecretString {
    SecretString::from(passphrase.to_owned())
}

/// Copies the decrypted stream; a read error means damaged data, a write error is a disk error.
fn copy_decrypted(
    reader: &mut impl Read,
    writer: &mut impl Write,
    cancel: &CancellationToken,
) -> Result<u64, Error> {
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let n = match reader.read(&mut buf) {
            Ok(0) => return Ok(total),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(Error::Damaged("the encrypted data stops early".to_owned())),
        };
        writer.write_all(&buf[..n]).map_err(Error::Decrypt)?;
        total += n as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A cheap scrypt cost, so the tests do not spend a second per file.
    const FAST: Option<u8> = Some(10);

    fn fixture(dir: &Path, bytes: &[u8]) -> PathBuf {
        let path = dir.join("infinidysk-test.sqlite");
        std::fs::write(&path, bytes).expect("write fixture");
        path
    }

    #[test]
    fn encrypting_then_decrypting_returns_the_same_bytes() {
        let dir = tempfile();
        let plain = b"SQLite format 3\0with provider logins inside".to_vec();
        let src = fixture(&dir, &plain);
        let encrypted = dir.join("infinidysk-test.sqlite.age");
        encrypt(
            &src,
            &encrypted,
            "correct horse",
            FAST,
            &CancellationToken::new(),
        )
        .expect("encrypt");

        let mut head = [0u8; 21];
        File::open(&encrypted)
            .expect("open")
            .read_exact(&mut head)
            .expect("read");
        assert!(is_age(&head), "the file starts with the age header");
        assert!(
            !std::fs::read(&encrypted)
                .expect("read")
                .windows(6)
                .any(|w| w == b"inside")
        );

        let out = dir.join("out.sqlite");
        decrypt(&encrypted, &out, "correct horse", &CancellationToken::new()).expect("decrypt");
        assert_eq!(std::fs::read(&out).expect("read"), plain);
    }

    #[test]
    fn a_wrong_passphrase_is_named_and_writes_nothing() {
        let dir = tempfile();
        let src = fixture(&dir, b"payload");
        let encrypted = dir.join("infinidysk-test.sqlite.age");
        encrypt(
            &src,
            &encrypted,
            "correct horse",
            FAST,
            &CancellationToken::new(),
        )
        .expect("encrypt");

        let out = dir.join("out.sqlite");
        let refused = decrypt(&encrypted, &out, "wrong horse", &CancellationToken::new())
            .expect_err("refused");
        assert_eq!(refused.to_string(), Error::WrongPassphrase.to_string());
        assert!(!out.exists(), "nothing is written for a wrong passphrase");
    }

    #[test]
    fn a_missing_passphrase_says_so_on_both_sides() {
        let dir = tempfile();
        let src = fixture(&dir, b"payload");
        let encrypted = dir.join("infinidysk-test.sqlite.age");
        assert_eq!(
            encrypt(&src, &encrypted, "", FAST, &CancellationToken::new())
                .expect_err("refused")
                .to_string(),
            Error::NeedPassphrase.to_string()
        );
        assert!(!encrypted.exists());
        assert_eq!(
            decrypt(&src, &dir.join("out"), "", &CancellationToken::new())
                .expect_err("refused")
                .to_string(),
            Error::NeedPassphrase.to_string()
        );
    }

    #[test]
    fn a_damaged_age_file_is_reported_as_damaged() {
        let dir = tempfile();
        let broken = dir.join("broken.sqlite.age");
        std::fs::write(&broken, b"not an age file at all").expect("write");
        let refused = decrypt(
            &broken,
            &dir.join("out"),
            "correct horse",
            &CancellationToken::new(),
        )
        .expect_err("refused");
        assert!(
            refused
                .to_string()
                .starts_with("The encrypted backup is damaged")
        );
        assert!(!dir.join("out").exists());
    }

    fn tempfile() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("infinidysk-crypt-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn a_cancelled_encrypt_or_decrypt_stops_and_leaves_no_file() {
        let dir = tempfile();
        let src = fixture(&dir, &vec![7u8; 300_000]);
        let sealed = dir.join("sealed.age");
        encrypt(
            &src,
            &sealed,
            "correct horse",
            FAST,
            &CancellationToken::new(),
        )
        .expect("encrypt");

        let stopped = CancellationToken::new();
        stopped.cancel();
        let out = dir.join("never");
        let cut = encrypt(&src, &out, "correct horse", FAST, &stopped).expect_err("cancelled");
        assert!(matches!(cut, Error::Cancelled), "{cut}");
        assert!(!out.exists(), "no half-written file");
        let cut = decrypt(&sealed, &out, "correct horse", &stopped).expect_err("cancelled");
        assert!(matches!(cut, Error::Cancelled), "{cut}");
        assert!(!out.exists(), "no half-written file");
        assert_eq!(
            into_io(Error::Cancelled).kind(),
            io::ErrorKind::Interrupted,
            "callers can tell a cancel from a failure"
        );
    }
}
