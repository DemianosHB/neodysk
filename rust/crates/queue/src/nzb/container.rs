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
/// archive, named after that member. The parts together stay within [`MAX_NZB`], and so do
/// the decodes together — the ZIP members' inflates, the 7z folder decodes, and for a solid
/// RAR the members decoded ahead of the last NZB — so an archive that is small on the wire
/// cannot expand into unbounded memory or an unbounded queue. A decode is charged to its own
/// budget and not to the parts' one, so a member is never counted twice. A member that is
/// itself an archive is not opened: nesting is out of scope.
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
    // Inflating a member carries its own cumulative budget, like the 7z folder decodes: the
    // stream the decoder produces is charged here, so a ZIP of many members that each inflate
    // to a large stream cannot buy unbounded work while the NZBs they hold stay small. The
    // members' final NZB bytes are charged to `budget` when they are recorded, so nothing is
    // counted twice.
    let mut decoding = Decoding::new();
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
            zip::Method::Deflate => {
                let decoded = deflate(packed?, decoding.room(*budget))?;
                decoding.spend(decoded.len() as u64);
                decoded
            }
            zip::Method::Other(_) => {
                return Err(Error::Container(format!(
                    "{}: the ZIP compression method is not one this build decodes",
                    entry.name
                )));
            }
        };
        verify(&entry.name, entry.size, Some(entry.crc), &data)?;
        record(parts, budget, entry.name, &data)?;
    }
    Ok(())
}

fn sevenzip_members(raw: &[u8], parts: &mut Vec<Part>, budget: &mut u64) -> Result<(), Error> {
    let entries = sevenzip_entries(raw)?;
    // Each solid folder decodes once for every NZB member it holds, so a folder is not
    // re-decoded from its start for each member. `folder` holds the last decoded folder,
    // keyed by the start of its packed range.
    let mut folder: Option<(u64, Vec<u8>)> = None;
    // The decodes carry their own cumulative budget: the members are charged to `budget` when
    // they are recorded, and a run of folders that each declared a large size would otherwise
    // buy unbounded decode work.
    let mut decoding = Decoding::new();
    for entry in &entries {
        if !is_nzb(&entry.name) {
            continue;
        }
        if entry.encrypted {
            return Err(Error::Encrypted);
        }
        let data = match (&entry.data, &entry.solid) {
            (Some(range), _) => member_bytes(raw, range.clone(), range.start)?.to_vec(),
            (None, Some(solid)) => {
                if folder
                    .as_ref()
                    .is_none_or(|(at, _)| *at != solid.range.start)
                {
                    // A decode must fit the room the parts have left and what the folder
                    // decodes together have spent. The members themselves are charged to
                    // `budget` when they are recorded, so nothing is counted twice.
                    let room = decoding.room(*budget);
                    let decoded = decode_folder(raw, solid, room)?;
                    decoding.spend(decoded.len() as u64);
                    folder = Some((solid.range.start, decoded));
                }
                let (_, decoded) = folder.as_ref().expect("decoded above");
                let start =
                    usize::try_from(solid.at.start).map_err(|_| outside(solid.range.start))?;
                let end = usize::try_from(solid.at.end).map_err(|_| outside(solid.range.start))?;
                decoded
                    .get(start..end)
                    .ok_or_else(|| outside(solid.range.start))?
                    .to_vec()
            }
            (None, None) if entry.size == 0 => Vec::new(),
            (None, None) => {
                return Err(Error::Container(format!(
                    "{}: the 7z member is compressed with a coder this build does not decode",
                    entry.name
                )));
            }
        };
        verify(&entry.name, entry.size, entry.crc32, &data)?;
        record(parts, budget, entry.name.clone(), &data)?;
    }
    Ok(())
}

/// Checks a member's extracted bytes against the size and CRC its archive header carries:
/// a member whose data was corrupted in transit must not be stored as a valid NZB.
fn verify(name: &str, size: u64, crc32: Option<u32>, data: &[u8]) -> Result<(), Error> {
    if data.len() as u64 != size {
        return Err(Error::Container(format!(
            "{name}: the member holds {} bytes, its header declares {size}",
            data.len()
        )));
    }
    if let Some(crc) = crc32 {
        let mut hasher = flate2::Crc::new();
        hasher.update(data);
        if hasher.sum() != crc {
            return Err(Error::Container(format!(
                "{name}: the member's CRC does not match its data"
            )));
        }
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

/// The decode budget of one upload: every folder decode is charged here, so a run of folders
/// that each declare a large size cannot decode far past [`MAX_NZB`] together.
struct Decoding(u64);

impl Decoding {
    const fn new() -> Self {
        Self(MAX_NZB)
    }

    /// The room a decode may use, given the room the parts have left.
    const fn room(&self, left: u64) -> u64 {
        if self.0 < left { self.0 } else { left }
    }

    /// Charges a decoded folder against what the decodes have left.
    fn spend(&mut self, decoded: u64) {
        self.0 = self.0.saturating_sub(decoded);
    }
}

/// Decodes one solid 7z folder whole. The folder's declared size caps the whole decode: it
/// must fit the room the upload has left, and [`archive::lzma::decode`] keeps the decoder's
/// memory and output within it. A lying stream therefore fails instead of exhausting memory.
fn decode_folder(raw: &[u8], solid: &sevenzip::Solid, budget: u64) -> Result<Vec<u8>, Error> {
    if solid.size > budget {
        return Err(Error::TooLarge);
    }
    let packed = member_bytes(raw, solid.range.clone(), solid.range.start)?;
    let out =
        archive::lzma::decode(&solid.method, packed, solid.size).map_err(|error| match error {
            archive::lzma::DecodeError::TooLarge => Error::TooLarge,
            error => Error::Container(format!("the 7z folder does not decode: {error}")),
        })?;
    if out.len() as u64 != solid.size {
        return Err(Error::Container(format!(
            "the 7z folder decodes to {} bytes, its header declares {}",
            out.len(),
            solid.size
        )));
    }
    Ok(out)
}

/// What a solid archive costs to reach its last NZB (`last` is that member's index in
/// `members`, `None` when it holds none). Every member up to it is decoded to get there, so
/// their declared sizes must fit one cap; members after it are never decoded and so are
/// never charged, and a member whose size is not declared cannot be counted at all: decoding
/// it would run past the cap unseen, so the upload is refused instead.
fn solid_decoding(members: &[(&str, Option<u64>)], last: Option<usize>) -> Result<(), Error> {
    let end = last.map_or(0, |last| last + 1);
    members
        .get(..end)
        .unwrap_or_default()
        .iter()
        .try_fold(MAX_NZB, |left, (name, unpacked)| {
            let unpacked = unpacked.ok_or_else(|| {
                Error::Container(format!("{name}: the solid archive does not declare a size"))
            })?;
            left.checked_sub(unpacked).ok_or(Error::TooLarge)
        })?;
    Ok(())
}

/// RAR members are decoded by unrar-rs, which reads through one `Read + Seek` it owns, so
/// the upload's bytes are copied into one. A solid archive decodes every member from the
/// start of its block, so each skipped member before an NZB is decoded and thrown away; that
/// work is charged against the same cap as the NZBs, or a compressed archive with a large
/// non-NZB prefix could make this blocking path decode far past it.
fn rar_members(raw: &[u8], parts: &mut Vec<Part>, budget: &mut u64) -> Result<(), Error> {
    let mut archive = RarArchive::open(Cursor::new(raw.to_vec()))
        .map_err(|error| Error::Container(error.to_string()))?;
    let solid = archive.is_solid();
    let members: Vec<_> = archive.entries().collect();
    if solid {
        let listed: Vec<_> = members
            .iter()
            .filter(|member| !member.is_directory)
            .map(|member| (member.name.as_str(), member.unpacked_size))
            .collect();
        let last = listed.iter().rposition(|(name, _)| is_nzb(name));
        solid_decoding(&listed, last)?;
    }
    for (index, member) in members.iter().enumerate() {
        if member.is_directory {
            continue;
        }
        if !is_nzb(&member.name) {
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

    #[test]
    fn a_solid_archive_is_charged_only_for_the_members_it_decodes() {
        // Two NZBs with a 300 MB attachment behind them: the attachment is never decoded, so
        // it costs nothing and the archive fits.
        let listed = [
            ("one.nzb", Some(1_000_000)),
            ("two.nzb", Some(1_000_000)),
            ("big.mkv", Some(300_000_000)),
        ];
        assert!(solid_decoding(&listed, Some(1)).is_ok());
        // The same attachment ahead of the NZBs is decoded to reach them, so it is charged.
        let listed = [
            ("big.mkv", Some(100_000_000)),
            ("one.nzb", Some(1_000_000)),
            ("two.nzb", Some(1_000_000)),
        ];
        assert!(solid_decoding(&listed, Some(2)).is_ok());
        // A prefix that exhausts the cap before the NZBs behind it are reached is refused.
        assert!(matches!(
            solid_decoding(
                &[("big.mkv", Some(MAX_NZB)), ("one.nzb", Some(1_000_000))],
                Some(1)
            ),
            Err(Error::TooLarge)
        ));
        // A member whose size is not declared cannot be charged, so it is refused.
        assert!(matches!(
            solid_decoding(&[("one.nzb", None)], Some(0)),
            Err(Error::Container(reason)) if reason.contains("does not declare a size")
        ));
        // Declared sizes past the cap are refused before anything is decoded.
        assert!(matches!(
            solid_decoding(&[("one.nzb", Some(MAX_NZB + 1))], Some(0)),
            Err(Error::TooLarge)
        ));
        // An archive holding no NZB decodes nothing and so is charged nothing.
        assert!(solid_decoding(&[("big.mkv", Some(MAX_NZB))], None).is_ok());
    }

    #[test]
    fn a_zips_inflates_are_charged_together_whatever_its_nzbs_weigh() {
        // Two deflated members whose streams inflate to 150 MB each while the NZBs inside are
        // a few bytes: the first is spent here, so the second no longer fits the cap.
        let mut decoding = Decoding::new();
        decoding.spend(150_000_000);
        assert!(decoding.room(MAX_NZB) < 150_000_000);
        // The parts' room still bounds a decode, whatever the decodes have left.
        assert_eq!(decoding.room(10_000), 10_000);
    }

    #[test]
    fn the_folder_decodes_of_one_upload_share_the_cap() {
        let mut decoding = Decoding::new();
        // One folder of 150 MB fits while the parts have room for it; its members are charged
        // to the parts' budget when they are recorded, so nothing is counted twice here.
        assert_eq!(decoding.room(MAX_NZB), MAX_NZB);
        decoding.spend(150_000_000);
        // A second folder of that size no longer fits: the decodes together stay within the
        // cap, though the parts' budget is almost untouched.
        assert_eq!(decoding.room(MAX_NZB), MAX_NZB - 150_000_000);
        assert!(
            decoding.room(MAX_NZB) < 150_000_000,
            "a second 150 MB folder must not pass"
        );
        // Whichever is smaller still bounds a decode.
        assert_eq!(decoding.room(10), 10);
        decoding.spend(MAX_NZB);
        assert_eq!(decoding.room(MAX_NZB), 0);
    }

    #[test]
    fn a_member_whose_size_or_crc_does_not_match_is_refused() {
        let data = b"<nzb/>";
        let mut hasher = flate2::Crc::new();
        hasher.update(data);
        assert!(verify("a.nzb", 6, Some(hasher.sum()), data).is_ok());
        assert!(verify("a.nzb", 5, None, data).is_err());
        assert!(verify("a.nzb", 6, Some(0), data).is_err());
    }
}
