//! The NZB bags an upload can arrive in: SABnzbd accepts a ZIP, RAR or 7z holding NZBs and
//! adds one job per NZB it finds (#573).

use std::io::{Cursor, Read, Write};

use infinidysk_archive::{self as archive, Format, sevenzip, zip};
use unrar_rs::RarArchive;

use super::{Error, MAX_NZB, decompress_within};

/// One NZB an upload carried.
#[derive(Debug, PartialEq, Eq)]
pub struct Part {
    /// The member's name inside the archive; `None` when the upload was the NZB itself.
    pub name: Option<String>,
    /// The NZB file, decompressed.
    pub data: Vec<u8>,
}

/// Every NZB `raw` carries, in the order the upload lists them: the upload itself when that
/// is one NZB (plain, gzip or bzip2), else one part per `.nzb` member of a ZIP, RAR or 7z
/// archive, named after that member. The parts together stay within [`MAX_NZB`], so an
/// archive that is small on the wire cannot expand into unbounded memory or an unbounded
/// queue. A member that is itself an archive is not opened: nesting is out of scope.
pub fn expand(raw: &[u8]) -> Result<Vec<Part>, Error> {
    let Some(format) = archive::detect(raw) else {
        return Ok(vec![Part {
            name: None,
            data: decompress_within(raw, MAX_NZB)?.into_owned(),
        }]);
    };
    let mut parts = Vec::new();
    let mut budget = MAX_NZB;
    match format {
        Format::Zip => zip_members(raw, &mut parts, &mut budget)?,
        Format::Rar4 | Format::Rar5 => rar_members(raw, &mut parts, &mut budget)?,
        Format::SevenZip => sevenzip_members(raw, &mut parts, &mut budget)?,
    }
    if parts.is_empty() {
        return Err(Error::NoNzb);
    }
    Ok(parts)
}

/// What a member's name ends in to count as an NZB.
const NZB: &str = ".nzb";

/// Whether a member is an NZB, as SABnzbd reads the name: the extension ignores case, and a
/// member that is one NZB still compressed counts.
fn is_nzb(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let stem = lower
        .strip_suffix(".gz")
        .or_else(|| lower.strip_suffix(".bz2"))
        .unwrap_or(&lower);
    stem.len() > NZB.len() && stem.ends_with(NZB)
}

/// Adds one member as a part, decompressing a member that is a compressed NZB and spending
/// the room the upload has left.
fn record(
    parts: &mut Vec<Part>,
    budget: &mut u64,
    name: String,
    member: &[u8],
) -> Result<(), Error> {
    let data = decompress_within(member, *budget)?.into_owned();
    *budget -= data.len() as u64;
    parts.push(Part {
        name: Some(name),
        data,
    });
    Ok(())
}

fn zip_members(raw: &[u8], parts: &mut Vec<Part>, budget: &mut u64) -> Result<(), Error> {
    for entry in zip::central_directory(raw, raw.len() as u64)? {
        if !is_nzb(&entry.name) {
            continue;
        }
        if entry.encrypted {
            return Err(Error::Encrypted);
        }
        // A member's data starts after a local header only the archive holds; a header
        // outside the upload is the corruption `data_offset` reports.
        let start = entry.data_offset(tail(raw, entry.local_offset))?;
        let packed = member_bytes(
            raw,
            start..start.saturating_add(entry.compressed_size),
            entry.local_offset,
        );
        let data = match entry.method {
            zip::Method::Stored => packed?.to_vec(),
            zip::Method::Deflate => deflate(packed?, *budget)?,
            zip::Method::Other(_) => {
                return Err(Error::Container(format!(
                    "{}: the ZIP compression method is not one this build decodes",
                    entry.name
                )));
            }
        };
        record(parts, budget, entry.name, &data)?;
    }
    Ok(())
}

fn sevenzip_members(raw: &[u8], parts: &mut Vec<Part>, budget: &mut u64) -> Result<(), Error> {
    for entry in sevenzip_entries(raw)? {
        if !is_nzb(&entry.name) {
            continue;
        }
        if entry.encrypted {
            return Err(Error::Encrypted);
        }
        let data = match (&entry.data, &entry.solid) {
            (Some(range), _) => member_bytes(raw, range.clone(), range.start)?.to_vec(),
            (None, Some(solid)) => decode_7z(raw, solid, &entry, *budget)?,
            (None, None) if entry.size == 0 => Vec::new(),
            (None, None) => {
                return Err(Error::Container(format!(
                    "{}: the 7z member is compressed with a coder this build does not decode",
                    entry.name
                )));
            }
        };
        record(parts, budget, entry.name, &data)?;
    }
    Ok(())
}

/// The archive's file list; an archive whose headers are encrypted asks for a password
/// first, which an upload cannot give.
fn sevenzip_entries(raw: &[u8]) -> Result<Vec<sevenzip::Entry>, Error> {
    let mut reader = sevenzip::Reader::new();
    let (mut at, mut buf) = (0, &raw[..0]);
    loop {
        match reader.next(at, buf)? {
            sevenzip::Step::Need { offset, len } => {
                let start = usize::try_from(offset).unwrap_or(usize::MAX);
                let end = usize::try_from(offset.saturating_add(len)).unwrap_or(usize::MAX);
                buf = raw.get(start..end).ok_or_else(|| outside(offset))?;
                at = offset;
            }
            sevenzip::Step::Key(_) => return Err(Error::Encrypted),
            sevenzip::Step::Done(entries) => return Ok(entries),
        }
    }
}

/// One compressed 7z member, decoded out of the folder it shares with the members before
/// it. A solid folder only decodes from its start, so the decode runs until this member's
/// bytes are in hand and then stops.
fn decode_7z(
    raw: &[u8],
    solid: &sevenzip::Solid,
    entry: &sevenzip::Entry,
    budget: u64,
) -> Result<Vec<u8>, Error> {
    let size = solid.at.end.saturating_sub(solid.at.start);
    if size > budget {
        return Err(Error::TooLarge);
    }
    let packed = member_bytes(raw, solid.range.clone(), solid.range.start)?;
    let mut out = Slice::new(solid.at.start, size);
    let decoded = match &solid.method {
        sevenzip::Method::Lzma(props) => {
            let options = lzma_rs::decompress::Options {
                unpacked_size: lzma_rs::decompress::UnpackedSize::UseProvided(Some(solid.size)),
                ..lzma_rs::decompress::Options::default()
            };
            lzma_rs::lzma_decompress_with_options(
                &mut props.as_slice().chain(packed),
                &mut out,
                &options,
            )
        }
        sevenzip::Method::Lzma2 => lzma_rs::lzma2_decompress(&mut &packed[..], &mut out),
    };
    if !out.complete() {
        return Err(match decoded {
            Err(error) => Error::Container(format!("{}: {error}", entry.name)),
            Ok(()) => Error::Container(format!(
                "{}: the 7z folder stops before this member does",
                entry.name
            )),
        });
    }
    Ok(out.buf)
}

/// RAR members are decoded by unrar-rs, which reads through one `Read + Seek` it owns, so
/// the upload's bytes are copied into one.
fn rar_members(raw: &[u8], parts: &mut Vec<Part>, budget: &mut u64) -> Result<(), Error> {
    let mut archive = RarArchive::open(Cursor::new(raw.to_vec()))
        .map_err(|error| Error::Container(error.to_string()))?;
    let members: Vec<_> = archive.entries().collect();
    for (index, member) in members.iter().enumerate() {
        if member.is_directory || !is_nzb(&member.name) {
            continue;
        }
        if member.is_encrypted {
            return Err(Error::Encrypted);
        }
        let mut out = Slice::new(0, *budget);
        let copied = archive
            .by_index(index)
            .and_then(|entry| entry.copy_to(&mut out));
        match copied {
            Ok(_) => {}
            // The member ran past the room the upload has left.
            Err(_) if out.complete() => return Err(Error::TooLarge),
            Err(error) => return Err(Error::Container(format!("{}: {error}", member.name))),
        }
        record(parts, budget, member.name.clone(), &out.buf)?;
    }
    Ok(())
}

/// The upload's bytes from `offset` on, or nothing when the offset lies outside it.
fn tail(raw: &[u8], offset: u64) -> &[u8] {
    usize::try_from(offset)
        .ok()
        .and_then(|at| raw.get(at..))
        .unwrap_or_default()
}

/// The archive bytes spanning `range`.
fn member_bytes(raw: &[u8], range: std::ops::Range<u64>, at: u64) -> Result<&[u8], Error> {
    let start = usize::try_from(range.start).map_err(|_| outside(at))?;
    let end = usize::try_from(range.end).map_err(|_| outside(at))?;
    raw.get(start..end).ok_or_else(|| outside(at))
}

fn outside(offset: u64) -> Error {
    Error::Archive(archive::Error::Corrupt {
        offset,
        reason: "member data lies outside the archive",
    })
}

/// One member's bytes, decoded from a ZIP deflate stream.
fn deflate(packed: &[u8], budget: u64) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    flate2::read::DeflateDecoder::new(packed)
        .take(budget.saturating_add(1))
        .read_to_end(&mut out)?;
    if out.len() as u64 > budget {
        return Err(Error::TooLarge);
    }
    Ok(out)
}

/// A writer that picks one member's bytes out of a decoded archive stream: it drops
/// everything before them and everything after, so a solid folder decodes into the memory
/// that member needs alone, and it stops the decode once the member is complete.
struct Slice {
    buf: Vec<u8>,
    /// Bytes of the stream still to drop before the member starts.
    skip: u64,
    /// Bytes of the member still to keep.
    left: u64,
}

impl Slice {
    const fn new(skip: u64, len: u64) -> Self {
        Self {
            buf: Vec::new(),
            skip,
            left: len,
        }
    }

    /// Whether all of the member's bytes are in `buf`.
    const fn complete(&self) -> bool {
        self.left == 0 && self.skip == 0
    }
}

impl Write for Slice {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let given = data.len();
        let dropped = u64::try_from(given).unwrap_or(u64::MAX).min(self.skip);
        let data = data
            .get(usize::try_from(dropped).unwrap_or(usize::MAX)..)
            .unwrap_or_default();
        self.skip -= dropped;
        let kept = u64::try_from(data.len()).unwrap_or(u64::MAX).min(self.left);
        let kept = usize::try_from(kept).unwrap_or(usize::MAX);
        self.buf.extend_from_slice(&data[..kept]);
        self.left -= u64::try_from(kept).unwrap_or(u64::MAX);
        if self.complete() && kept < data.len() {
            return Err(std::io::Error::other("the member is complete"));
        }
        Ok(given)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nzb_names_ignore_case_and_a_compressed_extension() {
        for name in ["a.nzb", "A.NZB", "dir/b.nzb", "c.nzb.gz", "d.NZB.BZ2"] {
            assert!(is_nzb(name), "{name}");
        }
        for name in ["a.nzb.txt", "nzb", "a.nzb/", "a.zip"] {
            assert!(!is_nzb(name), "{name}");
        }
    }

    #[test]
    fn a_writer_keeps_only_the_members_bytes_and_stops_when_it_has_them() {
        // A stream that runs past the member stops right after its last byte.
        let mut beyond = Slice::new(2, 3);
        assert!(beyond.write(b"abcdef").is_err());
        assert!(beyond.complete());
        assert_eq!(beyond.buf, b"cde");

        // A stream that ends with the member is taken whole.
        let mut exact = Slice::new(2, 3);
        assert_eq!(exact.write(b"abcde").unwrap(), 5);
        assert!(exact.complete());
        assert_eq!(exact.buf, b"cde");
    }
}
