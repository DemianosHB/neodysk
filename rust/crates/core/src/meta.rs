use std::collections::BTreeSet;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use crate::ByteRange;
use crate::crypt::Crypt;

/// Streaming metadata for one file, stored as a [`crate::blob`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileMeta {
    Nzb(NzbFile),
    Multipart(MultipartFile),
    Archive(ArchiveFile),
    /// Blob version 5 only.
    Sliced(SlicedFile),
}

impl FileMeta {
    /// Decoded file size in bytes.
    #[must_use]
    pub fn size(&self) -> u64 {
        match self {
            Self::Nzb(f) => f.segments.size(),
            Self::Multipart(f) => f.size(),
            Self::Archive(f) => f.plain,
            Self::Sliced(f) => f.size(),
        }
    }

    /// Whether reads go through AES.
    #[must_use]
    pub const fn encrypted(&self) -> bool {
        matches!(
            self,
            Self::Multipart(MultipartFile {
                unverified: None,
                crypt: Some(_),
                ..
            }) | Self::Sliced(_)
        )
    }

    /// Whether a segment has an empty id: an article the NZB never listed.
    #[must_use]
    pub fn has_placeholders(&self) -> bool {
        self.segment_lists()
            .iter()
            .any(|s| s.items.iter().any(|s| s.id.is_empty()))
    }

    /// The volume slices in file order; empty for an NZB file, which has none.
    #[must_use]
    pub fn file_parts(&self) -> Vec<&FilePart> {
        match self {
            Self::Nzb(_) => Vec::new(),
            Self::Multipart(f) => f.parts.iter().collect(),
            Self::Archive(f) => f.parts.iter().collect(),
            Self::Sliced(f) => f.slices.iter().flat_map(|s| &s.parts).collect(),
        }
    }

    /// [`Self::file_parts`], mutable.
    pub fn file_parts_mut(&mut self) -> Vec<&mut FilePart> {
        match self {
            Self::Nzb(_) => Vec::new(),
            Self::Multipart(f) => f.parts.iter_mut().collect(),
            Self::Archive(f) => f.parts.iter_mut().collect(),
            Self::Sliced(f) => f.slices.iter_mut().flat_map(|s| &mut s.parts).collect(),
        }
    }

    /// Every posted run of segments in file order, one per volume slice.
    #[must_use]
    pub fn runs(&self) -> Vec<Run<'_>> {
        match self {
            Self::Nzb(f) => vec![Run {
                segments: &f.segments,
                offset: 0,
                data: 0..f.segments.size(),
                proof: f.proof.as_ref(),
            }],
            _ => self
                .file_parts()
                .into_iter()
                .map(|p| Run {
                    segments: &p.segments,
                    offset: p.offset,
                    data: p.data.start..p.data.end,
                    proof: p.proof.as_ref(),
                })
                .collect(),
        }
    }

    /// The segment list of each run, in [`Self::runs`] order.
    #[must_use]
    pub fn segment_lists(&self) -> Vec<&Segments> {
        match self {
            Self::Nzb(f) => vec![&f.segments],
            _ => self.file_parts().into_iter().map(|p| &p.segments).collect(),
        }
    }

    /// [`Self::segment_lists`], mutable.
    pub fn segment_lists_mut(&mut self) -> Vec<&mut Segments> {
        match self {
            Self::Nzb(f) => vec![&mut f.segments],
            _ => self
                .file_parts_mut()
                .into_iter()
                .map(|p| &mut p.segments)
                .collect(),
        }
    }

    /// The PAR2 proof slot of each run, in [`Self::runs`] order.
    pub fn proofs_mut(&mut self) -> Vec<&mut Option<Par2Proof>> {
        match self {
            Self::Nzb(f) => vec![&mut f.proof],
            _ => self
                .file_parts_mut()
                .into_iter()
                .map(|p| &mut p.proof)
                .collect(),
        }
    }
}

/// One posted run of segments and the bytes a file takes from it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run<'a> {
    pub segments: &'a Segments,
    /// Volume offset where the first segment starts.
    pub offset: u64,
    /// The file's bytes, as volume offsets inside the segments' span.
    pub data: Range<u64>,
    pub proof: Option<&'a Par2Proof>,
}

/// A file that is exactly the decoded segments of one NZB file entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NzbFile {
    pub segments: Segments,
    pub proof: Option<Par2Proof>,
}

/// A file stitched from byte ranges of several volumes, in order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MultipartFile {
    pub parts: Vec<FilePart>,
    /// Set when the parts hold AES ciphertext (blob version 2).
    pub crypt: Option<Crypt>,
    /// Set by direct play when it derived some volumes instead of reading them. Never
    /// stored: a library import reads every volume.
    #[serde(skip)]
    pub unverified: Option<Arc<Unverified>>,
}

/// Volumes of a stored RAR5 member that were derived from their neighbour. A reader checks
/// each against its own headers before it serves a byte of it.
#[derive(Debug)]
pub struct Unverified {
    /// The member's name in the archive headers.
    pub member: String,
    /// The derived parts. A part's index is also its volume number.
    pub parts: Range<usize>,
    passed: Mutex<BTreeSet<usize>>,
    failed: AtomicBool,
}

impl Unverified {
    #[must_use]
    pub fn new(member: String, parts: Range<usize>) -> Self {
        Self {
            member,
            parts,
            passed: Mutex::default(),
            failed: AtomicBool::new(false),
        }
    }

    /// Whether part `index` was derived and no reader has checked it yet.
    #[must_use]
    pub fn needs_check(&self, index: usize) -> bool {
        let passed = self.passed.lock().unwrap_or_else(PoisonError::into_inner);
        self.parts.contains(&index) && !passed.contains(&index)
    }

    pub fn pass(&self, index: usize) {
        let mut passed = self.passed.lock().unwrap_or_else(PoisonError::into_inner);
        passed.insert(index);
    }

    /// A volume did not hold what was derived for it: the release must be inspected whole.
    pub fn fail(&self) {
        self.failed.store(true, Ordering::Relaxed);
    }

    #[must_use]
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }
}

impl PartialEq for Unverified {
    fn eq(&self, other: &Self) -> bool {
        self.member == other.member && self.parts == other.parts
    }
}

impl Eq for Unverified {}

impl MultipartFile {
    /// Plaintext size in bytes.
    #[must_use]
    pub fn size(&self) -> u64 {
        match &self.crypt {
            Some(c) => c.size,
            None => self.parts.iter().map(|p| p.data.len()).sum(),
        }
    }
}

/// A compressed member of an archive (ZIP today), stitched from byte ranges of the
/// archive's volumes and decoded on read. Stored members keep [`FileMeta::Multipart`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveFile {
    /// The member's compressed bytes, as volume ranges inside the parts' span.
    pub parts: Vec<FilePart>,
    pub codec: Codec,
    /// Uncompressed (plaintext) size in bytes.
    pub plain: u64,
}

/// The dictionary size in bytes an LZMA2 coder's property byte (0 to 40) declares.
#[must_use]
pub fn lzma2_dictionary(prop: u8) -> u64 {
    if prop >= 40 {
        return u64::from(u32::MAX);
    }
    (2 | u64::from(prop & 1)) << (prop / 2 + 11)
}

/// How a [`FileMeta::Archive`] member's bytes are compressed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Codec {
    /// ZIP deflate (raw deflate stream, method 8).
    Deflate,
    /// 7z LZMA with its 5-byte properties.
    Lzma(Vec<u8>),
    /// 7z LZMA2 (chunk headers carry their own properties).
    Lzma2,
    /// A RAR-packed member, extracted by name from the set's volumes: the
    /// [`ArchiveFile`]'s parts cover whole volumes in set order. `password` is the
    /// archive password when the NZB name carried one; it is never logged.
    Rar {
        name: String,
        password: Option<String>,
    },
    /// 7z LZMA2 with the dictionary-size property byte of its coder (0 to 40), so the
    /// decoder's window is the archive's, not a guess. Blob version 8 only; members stored
    /// before it are [`Codec::Lzma2`].
    Lzma2Dict(u8),
}

/// A file joined from plaintext slices of separately encrypted members, such as stored
/// RAR volumes that are each an encrypted 7z member (blob version 5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlicedFile {
    pub slices: Vec<Slice>,
}

impl SlicedFile {
    /// Plaintext size in bytes.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.slices.iter().map(Slice::size).sum()
    }
}

/// Plaintext bytes `skip..crypt.size` of one CBC chain. `parts` hold its ciphertext from
/// a block boundary, so `crypt.iv` is the ciphertext block before them (or the member's
/// IV at its start) and no read needs a block outside the slice.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Slice {
    pub parts: Vec<FilePart>,
    pub crypt: Crypt,
    /// Plaintext bytes before the slice's data in its first block; under 16.
    pub skip: u8,
}

impl Slice {
    /// Plaintext bytes the slice adds to the file.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.crypt.size.saturating_sub(u64::from(self.skip))
    }

    /// Ciphertext bytes in `parts`.
    #[must_use]
    pub fn posted(&self) -> u64 {
        self.parts.iter().map(|p| p.data.len()).sum()
    }
}

/// The slice of one volume that belongs to a multipart file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilePart {
    /// The volume segments that cover [`Self::data`], not necessarily the whole volume.
    pub segments: Segments,
    /// Volume offset where the first of [`Self::segments`] starts.
    pub offset: u64,
    /// The member's bytes, as volume offsets inside the segments' span.
    pub data: ByteRange,
    /// The member continues in the next volume.
    pub split_after: bool,
    /// PAR2 entry of the whole volume.
    pub proof: Option<Par2Proof>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Segments {
    pub items: Vec<Segment>,
    /// Sizes come from validated yEnc part headers, so seeks may compute offsets
    /// arithmetically instead of probing.
    pub sizes_trusted: bool,
    /// Ascending indices missing on every provider.
    pub missing: Vec<u32>,
    /// Ascending indices that decoded corrupt on every provider.
    pub corrupt: Vec<u32>,
}

impl Segments {
    #[must_use]
    pub fn size(&self) -> u64 {
        self.items.iter().map(|s| u64::from(s.size)).sum()
    }

    /// Whether stored index `i` names one of the items.
    #[must_use]
    pub fn holds(&self, i: u32) -> bool {
        usize::try_from(i).is_ok_and(|i| i < self.items.len())
    }

    /// Whether every stored missing and corrupt index names one of the items.
    #[must_use]
    pub fn damage_in_range(&self) -> bool {
        self.missing
            .iter()
            .chain(&self.corrupt)
            .all(|&i| self.holds(i))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Segment {
    /// Message-ID without angle brackets.
    pub id: String,
    /// Decoded size in bytes.
    pub size: u32,
    /// Alternate message-ids carried over from imported metadata. Neither playback nor
    /// health reads them; a segment is judged by `id` alone.
    pub fallbacks: Vec<String>,
}

/// PAR2 description of a whole file, enough to verify it slice by slice.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Par2Proof {
    /// Stored separately by metadata blob v4; legacy proof bytes stay unchanged.
    #[serde(skip)]
    pub set_id: Option<[u8; 16]>,
    pub file_length: u64,
    pub slice_size: u32,
    pub slice_md5: Vec<[u8; 16]>,
    pub slice_crc32: Vec<u32>,
    pub file_id: [u8; 16],
    pub file_md5: [u8; 16],
    pub md5_16k: [u8; 16],
}

#[cfg(test)]
mod tests {
    use super::Unverified;

    #[test]
    fn a_derived_layout_compares_without_its_check_state() {
        let checked = Unverified::new("generic.mkv".into(), 1..3);
        checked.pass(1);
        checked.fail();
        assert_eq!(checked, Unverified::new("generic.mkv".into(), 1..3));
        assert_ne!(checked, Unverified::new("generic.mkv".into(), 1..4));
    }
}
