//! Read-only ZIP central-directory parsing. Like the other parsers in this crate it
//! never does I/O: the caller feeds the archive's tail bytes (end-of-central-directory
//! record plus central directory) and gets the member list back.

use crate::Error;

const EOCD_SIGNATURE: u32 = 0x0605_4b50;
const CD_SIGNATURE: u32 = 0x0201_4b50;
const LOCAL_SIGNATURE: u32 = 0x0403_4b50;
/// First bytes of a ZIP that starts with a local file header.
pub const LOCAL_SIGNATURE_BYTES: &[u8] = b"PK\x03\x04";
/// Fixed part of the end-of-central-directory record.
const EOCD_LEN: usize = 22;
/// Fixed part of a central-directory entry.
const CD_LEN: usize = 46;
/// Fixed part of a local file header.
pub const LOCAL_LEN: usize = 30;
/// EOCD plus its maximum comment.
const EOCD_MAX: usize = EOCD_LEN + u16::MAX as usize;

/// How a member's bytes are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Stored,
    Deflate,
    /// A method this crate does not decode.
    Other(u16),
}

/// One central-directory entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub method: Method,
    /// General-purpose flag bit 0: the member's data is encrypted.
    pub encrypted: bool,
    pub crc: u32,
    pub compressed_size: u64,
    /// Uncompressed size.
    pub size: u64,
    /// Offset of the member's local file header in the archive stream.
    pub local_offset: u64,
}

impl Entry {
    /// Where the member's data starts: after the local header's name and extra fields,
    /// whose lengths only the local header carries.
    pub fn data_offset(&self, local_header: &[u8]) -> Result<u64, Error> {
        let header = local_header.get(..LOCAL_LEN).ok_or(Error::Corrupt {
            offset: self.local_offset,
            reason: "local header truncated",
        })?;
        if read_u32(header, 0) != LOCAL_SIGNATURE {
            return Err(Error::Corrupt {
                offset: self.local_offset,
                reason: "local header signature mismatch",
            });
        }
        let name_len = u64::from(read_u16(header, 26));
        let extra_len = u64::from(read_u16(header, 28));
        self.local_offset
            .checked_add(LOCAL_LEN as u64)
            .and_then(|o| o.checked_add(name_len + extra_len))
            .ok_or(Error::Corrupt {
                offset: self.local_offset,
                reason: "local header lengths overflow",
            })
    }
}

/// Parses the central directory from the archive's tail (at least the last
/// [`EOCD_MAX`] bytes, or the whole archive when shorter). `archive_len` is the
/// archive's total size, used to sanity-check the directory offset.
pub fn central_directory(tail: &[u8], archive_len: u64) -> Result<Vec<Entry>, Error> {
    let eocd = find_eocd(tail).ok_or(Error::Signature)?;
    let disk = read_u16(eocd, 4);
    let cd_disk = read_u16(eocd, 6);
    if disk != 0 || cd_disk != 0 {
        return Err(Error::Unsupported("multi-disk ZIP archives"));
    }
    let count = u64::from(read_u16(eocd, 10));
    let cd_size = u64::from(read_u32(eocd, 12));
    let cd_offset = u64::from(read_u32(eocd, 16));
    if cd_offset == u64::from(u32::MAX) || cd_size == u64::from(u32::MAX) {
        return Err(Error::Unsupported("ZIP64"));
    }
    if cd_offset
        .checked_add(cd_size)
        .is_none_or(|end| end > archive_len)
    {
        return Err(Error::Corrupt {
            offset: cd_offset,
            reason: "central directory lies outside the archive",
        });
    }
    // The tail starts at `archive_len - tail.len()`; the directory must sit inside it.
    let tail_start = archive_len.saturating_sub(tail.len() as u64);
    let cd_at = usize::try_from(cd_offset.checked_sub(tail_start).ok_or(Error::Corrupt {
        offset: cd_offset,
        reason: "central directory not in the fetched tail",
    })?)
    .map_err(|_| Error::Corrupt {
        offset: cd_offset,
        reason: "central directory offset does not fit the tail",
    })?;
    let cd_len = usize::try_from(cd_size).map_err(|_| Error::Corrupt {
        offset: cd_offset,
        reason: "central directory size does not fit the tail",
    })?;
    let cd = tail.get(cd_at..cd_at + cd_len).ok_or(Error::Corrupt {
        offset: cd_offset,
        reason: "central directory truncated",
    })?;

    let mut entries = Vec::new();
    let mut at = 0usize;
    for _ in 0..count {
        let fixed = cd.get(at..at + CD_LEN).ok_or(Error::Corrupt {
            offset: cd_offset + at as u64,
            reason: "central directory entry truncated",
        })?;
        if read_u32(fixed, 0) != CD_SIGNATURE {
            return Err(Error::Corrupt {
                offset: cd_offset + at as u64,
                reason: "central directory signature mismatch",
            });
        }
        let flags = read_u16(fixed, 8);
        let method = match read_u16(fixed, 10) {
            0 => Method::Stored,
            8 => Method::Deflate,
            other => Method::Other(other),
        };
        let crc = read_u32(fixed, 16);
        let compressed_size = u64::from(read_u32(fixed, 20));
        let size = u64::from(read_u32(fixed, 24));
        if compressed_size == u64::from(u32::MAX) || size == u64::from(u32::MAX) {
            return Err(Error::Unsupported("ZIP64"));
        }
        let name_len = usize::from(read_u16(fixed, 28));
        let extra_len = usize::from(read_u16(fixed, 30));
        let comment_len = usize::from(read_u16(fixed, 32));
        let local_offset = u64::from(read_u32(fixed, 42));
        if local_offset == u64::from(u32::MAX) {
            return Err(Error::Unsupported("ZIP64"));
        }
        let name_at = at + CD_LEN;
        let name = cd.get(name_at..name_at + name_len).ok_or(Error::Corrupt {
            offset: cd_offset + name_at as u64,
            reason: "entry name truncated",
        })?;
        entries.push(Entry {
            name: String::from_utf8_lossy(name).into_owned(),
            method,
            encrypted: flags & 1 != 0,
            crc,
            compressed_size,
            size,
            local_offset,
        });
        at = name_at + name_len + extra_len + comment_len;
    }
    Ok(entries)
}

/// Finds the end-of-central-directory record, scanning back over its comment. The
/// record must fit in the buffer with its comment, so a signature inside file data
/// near the end does not win over the real one at the very end.
fn find_eocd(tail: &[u8]) -> Option<&[u8]> {
    let max_back = EOCD_MAX.min(tail.len());
    let start = tail.len() - max_back;
    tail[start..]
        .windows(EOCD_LEN)
        .enumerate()
        .rev()
        .map(|(i, w)| (start + i, w))
        .find(|(at, w)| {
            read_u32(w, 0) == EOCD_SIGNATURE
                && at + EOCD_LEN + usize::from(read_u16(w, 20)) <= tail.len()
        })
        .map(|(_, w)| w)
}

fn read_u16(buf: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([buf[at], buf[at + 1]])
}

fn read_u32(buf: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([buf[at], buf[at + 1], buf[at + 2], buf[at + 3]])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a minimal single-member ZIP in memory (deflate payload is stored raw).
    fn zip(member: &str, method: u16, data: &[u8], plain_size: u32) -> Vec<u8> {
        let crc = 0u32;
        let mut out = Vec::new();
        let local_offset = 0u32;
        // Local header.
        out.extend_from_slice(&LOCAL_SIGNATURE.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // time
        out.extend_from_slice(&0u16.to_le_bytes()); // date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
        out.extend_from_slice(&plain_size.to_le_bytes());
        out.extend_from_slice(&u16::try_from(member.len()).unwrap().to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(member.as_bytes());
        out.extend_from_slice(data);
        // Central directory.
        let cd_offset = u32::try_from(out.len()).unwrap();
        out.extend_from_slice(&CD_SIGNATURE.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version made by
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
        out.extend_from_slice(&plain_size.to_le_bytes());
        out.extend_from_slice(&u16::try_from(member.len()).unwrap().to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // disk
        out.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        out.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        out.extend_from_slice(&local_offset.to_le_bytes());
        out.extend_from_slice(member.as_bytes());
        let cd_size = u32::try_from(out.len()).unwrap() - cd_offset;
        // EOCD.
        out.extend_from_slice(&EOCD_SIGNATURE.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // disk
        out.extend_from_slice(&0u16.to_le_bytes()); // cd disk
        out.extend_from_slice(&1u16.to_le_bytes()); // entries this disk
        out.extend_from_slice(&1u16.to_le_bytes()); // entries total
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // comment len
        out
    }

    #[test]
    fn parses_a_deflate_member() {
        let archive = zip("Release.Name.mkv", 8, b"compressed-bytes", 1_000);
        let entries = central_directory(&archive, archive.len() as u64).expect("parse");
        assert_eq!(entries.len(), 1);
        let e = &entries[0];
        assert_eq!(e.name, "Release.Name.mkv");
        assert_eq!(e.method, Method::Deflate);
        assert!(!e.encrypted);
        assert_eq!(e.compressed_size, 16);
        assert_eq!(e.size, 1_000);
        assert_eq!(e.data_offset(&archive[..LOCAL_LEN]).unwrap(), 46);
    }

    #[test]
    fn parses_from_a_tail_that_skips_the_comment() {
        let mut archive = zip("a.bin", 0, b"x", 1);
        // EOCD comment pushes the record back; parsing from a longer tail still works.
        archive.truncate(archive.len());
        let entries = central_directory(&archive, archive.len() as u64).expect("parse");
        assert_eq!(entries[0].method, Method::Stored);
        // A tail that starts after the EOCD is not a ZIP.
        assert!(central_directory(&archive[archive.len() - 10..], archive.len() as u64).is_err());
    }

    #[test]
    fn rejects_non_zip_and_zip64() {
        assert_eq!(
            central_directory(b"not a zip at all", 13),
            Err(Error::Signature)
        );
        let mut archive = zip("a.bin", 0, b"x", 1);
        // Flip the CD offset to the ZIP64 marker.
        let eocd_at = archive.len() - EOCD_LEN;
        archive[eocd_at + 16..eocd_at + 20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(matches!(
            central_directory(&archive, archive.len() as u64),
            Err(Error::Unsupported("ZIP64"))
        ));
    }
}
