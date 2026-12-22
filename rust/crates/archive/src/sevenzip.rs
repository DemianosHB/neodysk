//! 7z header reader.
//!
//! A 7z archive keeps its header at the end, pointed to by a 32-byte start
//! header. Split sets (`.7z.001`, `.002`, …) are raw byte splits, so every
//! offset here is into the volumes laid end to end.

use std::ops::Range;

use simd_yenc::crc32;

use crate::crypt::{BLOCK, Cipher, Derived, Encryption, Kdf, MAX_LG2};
use crate::{Error, lzma};

pub const SIGNATURE: &[u8] = b"7z\xbc\xaf\x27\x1c";

const START_HEADER: u64 = 32;
/// Upper bound for the (decoded) header; real headers are kilobytes.
const MAX_HEADER: u64 = 256 << 20;
/// Memory the parsed header may take; the same ceiling as the header bytes.
const MAX_INDEX: usize = 256 << 20;
/// Slack on top of the decoder's output, dictionary and model (which `lzma::peak_bytes`
/// counts): the decoders' fixed buffers, the largest being the 64 KiB read chunk.
const DECODE_SLACK: u64 = 1 << 20;

const COPY: &[u8] = &[0x00];
const LZMA: &[u8] = &[0x03, 0x01, 0x01];
const LZMA2: &[u8] = &[0x21];
const AES: &[u8] = &[0x06, 0xf1, 0x07, 0x01];
/// Coder property bytes beyond this are a corrupt header, not a real codec's props.
const MAX_PROPS: usize = 64;

/// One file in the archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub size: u64,
    pub crc32: Option<u32>,
    /// Byte range of the content when it is stored verbatim, or stored and encrypted
    /// (then the range holds whole cipher blocks); `None` when compressed.
    pub data: Option<Range<u64>>,
    /// Byte range and codec when the content is compressed with a single-coder,
    /// single-stream folder we can decode on the fly (LZMA/LZMA2); `None` otherwise.
    pub packed: Option<Packed>,
    /// The folder this member is compressed in, when that folder decodes whole: a solid
    /// folder's members arrive only in order, so a reader that holds every member's bytes
    /// decodes the folder once and slices this one out. `None` when the member is stored,
    /// encrypted, or compressed in a way this crate does not decode.
    pub solid: Option<Solid>,
    pub encrypted: bool,
    /// How to decrypt `data`.
    pub crypt: Option<Encryption>,
}

/// A compressed member's packed byte range in the archive stream and its codec.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packed {
    pub range: Range<u64>,
    pub method: Method,
}

/// The folder a compressed member shares with others, decoding to every member's bytes in
/// order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Solid {
    /// Packed byte range of the whole folder.
    pub range: Range<u64>,
    pub method: Method,
    /// Where this member's content starts in the decoded folder.
    pub at: Range<u64>,
    /// The decoded folder's size, which an LZMA stream needs before it decodes.
    pub size: u64,
}

/// A compression method this crate can decode on the fly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Method {
    /// LZMA with its 5 property bytes.
    Lzma(Vec<u8>),
    /// LZMA2 with the dictionary-size byte of its coder (0 to 40); chunk headers carry
    /// the other properties.
    Lzma2(u8),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Call [`Reader::next`] again with bytes covering `offset..offset + len`.
    Need { offset: u64, len: u64 },
    /// Headers are encrypted: derive this key and pass it to [`Reader::add_key`], then
    /// call [`Reader::next`] again.
    Key(Kdf),
    /// All entries; later calls return an empty list.
    Done(Vec<Entry>),
}

#[derive(Debug)]
pub struct Reader {
    state: State,
    keys: Vec<(Kdf, Derived)>,
    /// Bytes the header may take: read, decoded, and indexed.
    limit: usize,
}

impl Default for Reader {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Default)]
enum State {
    #[default]
    Start,
    Header {
        offset: u64,
        len: u64,
        crc: u32,
    },
    Packed {
        offset: u64,
        len: u64,
        folder: Folder,
    },
    Done,
}

impl Reader {
    /// A reader with the default limit of 256 MiB per header.
    pub fn new() -> Self {
        Self::with_limit(MAX_INDEX)
    }

    /// A reader whose header bytes, decoded header, decoder memory and parsed index each
    /// stay within `limit` bytes (capped at the default of 256 MiB). The decoder streams into
    /// one output reserved at the declared size, so the decoder memory is known exactly
    /// before decoding starts: output, dictionary (never larger than the output) and model.
    /// A parsed index over `limit` of a header without a folder CRC is reported as
    /// [`Error::EncryptedHeader`], because without a CRC a wrong key looks the same.
    pub fn with_limit(limit: usize) -> Self {
        Self {
            state: State::default(),
            keys: Vec::new(),
            limit: limit.min(MAX_INDEX),
        }
    }

    /// The limit as a byte count of the archive.
    fn header_limit(&self) -> u64 {
        u64::try_from(self.limit).unwrap_or(u64::MAX)
    }

    /// Supplies the key a [`Step::Key`] asked for.
    pub fn add_key(&mut self, kdf: Kdf, derived: Derived) {
        self.keys.push((kdf, derived));
    }

    fn key(&self, kdf: &Kdf) -> Option<Derived> {
        self.keys
            .iter()
            .find(|(k, _)| k == kdf)
            .map(|(_, d)| d.clone())
    }

    /// Continues reading using `buf`, which holds archive bytes starting at `at`.
    pub fn next(&mut self, at: u64, buf: &[u8]) -> Result<Step, Error> {
        loop {
            let (offset, len) = match &self.state {
                State::Start => (0, START_HEADER),
                State::Header { offset, len, .. } | State::Packed { offset, len, .. } => {
                    (*offset, *len)
                }
                State::Done => return Ok(Step::Done(Vec::new())),
            };
            let Some(bytes) = window(at, buf, offset, len) else {
                return Ok(Step::Need { offset, len });
            };
            let (header, packed) = match std::mem::take(&mut self.state) {
                State::Start => {
                    self.state = start_header(bytes, self.header_limit())?;
                    continue;
                }
                State::Header { crc, .. } => {
                    if !crate::crc_ok(crc32(0, bytes), crc) {
                        return Err(Error::HeaderCrc(offset));
                    }
                    (parse(bytes, offset, self.limit)?, false)
                }
                State::Packed { folder, .. } => {
                    // Check what the unencrypted outer header promises before asking for a
                    // key: a size or memory limit is not a wrong password.
                    let plan = Plan::new(&folder, bytes.len(), offset, self.header_limit())?;
                    let key = match aes(&folder, offset)? {
                        None => None,
                        Some(crypt) => {
                            let Some(derived) = self.key(&crypt.kdf) else {
                                let kdf = crypt.kdf;
                                self.state = State::Packed {
                                    offset,
                                    len,
                                    folder,
                                };
                                return Ok(Step::Key(kdf));
                            };
                            Some((crypt, derived))
                        }
                    };
                    let decoded = match plan.run(&folder, bytes, offset, key.as_ref()) {
                        // A wrong key or damaged ciphertext decrypts to garbage.
                        Err(Error::Corrupt { .. }) if key.is_some() => {
                            return Err(Error::EncryptedHeader);
                        }
                        decoded => decoded?,
                    };
                    let header = parse(&decoded, offset, self.limit)
                        .map_err(|error| keyed_parse_error(error, key.is_some(), &folder))?;
                    (header, true)
                }
                State::Done => unreachable!("handled above"),
            };
            match header {
                Header::Entries(entries) => {
                    self.state = State::Done;
                    return Ok(Step::Done(entries));
                }
                // 7-Zip reads one encoded header, never a chain of them.
                Header::Encoded { offset, .. } if packed => {
                    return Err(Error::Corrupt {
                        offset,
                        reason: "nested encoded header",
                    });
                }
                Header::Encoded {
                    offset,
                    len,
                    folder,
                } => {
                    self.state = State::Packed {
                        offset,
                        len,
                        folder,
                    }
                }
            }
        }
    }
}

fn window(at: u64, buf: &[u8], offset: u64, len: u64) -> Option<&[u8]> {
    let start = usize::try_from(offset.checked_sub(at)?).ok()?;
    buf.get(start..start.checked_add(usize::try_from(len).ok()?)?)
}

fn start_header(b: &[u8], limit: u64) -> Result<State, Error> {
    if !b.starts_with(SIGNATURE) {
        return Err(Error::Signature);
    }
    let u64_at = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().expect("8-byte slice"));
    if !crate::crc_ok(
        crc32(0, &b[12..32]),
        u32::from_le_bytes(b[8..12].try_into().expect("4-byte slice")),
    ) {
        return Err(Error::HeaderCrc(0));
    }
    let (offset, len) = (u64_at(12), u64_at(20));
    if len == 0 {
        return Ok(State::Done);
    }
    if len > limit {
        return Err(Error::Corrupt {
            offset: 0,
            reason: "header size",
        });
    }
    let offset = START_HEADER.checked_add(offset).ok_or(Error::Corrupt {
        offset: 0,
        reason: "header offset",
    })?;
    let crc = u32::from_le_bytes(b[28..32].try_into().expect("4-byte slice"));
    Ok(State::Header { offset, len, crc })
}

/// The folder's AES coder parameters, when it has one.
fn aes(folder: &Folder, offset: u64) -> Result<Option<Encryption>, Error> {
    let corrupt = |reason| Error::Corrupt { offset, reason };
    let Some(coder) = folder.coders.iter().find(|c| c.id == AES) else {
        return Ok(None);
    };
    let p = &coder.props;
    let b0 = *p.first().ok_or_else(|| corrupt("AES properties"))?;
    let cycles = b0 & 0x3f;
    if cycles > MAX_LG2 && cycles != 0x3f {
        return Err(corrupt("key derivation cost"));
    }
    let (mut salt, mut iv) = (Vec::new(), [0u8; BLOCK]);
    if b0 & 0xc0 != 0 {
        let b1 = *p.get(1).ok_or_else(|| corrupt("AES properties"))?;
        let salt_len = usize::from((b0 >> 7) & 1) + usize::from(b1 >> 4);
        let iv_len = usize::from((b0 >> 6) & 1) + usize::from(b1 & 0x0f);
        let rest = p
            .get(2..2 + salt_len + iv_len)
            .ok_or_else(|| corrupt("AES properties"))?;
        salt = rest[..salt_len].to_vec();
        iv[..iv_len].copy_from_slice(&rest[salt_len..]);
    }
    Ok(Some(Encryption {
        kdf: Kdf::SevenZip { salt, cycles },
        iv: Some(iv),
    }))
}

/// How a packed header decodes, checked from its unencrypted folder before any key is used.
struct Plan {
    /// The AES coder's index among the folder's coders.
    aes: Option<usize>,
    /// `None` when the header is stored.
    method: Option<Method>,
    /// Decoded header size.
    size: u64,
}

impl Plan {
    /// Checks the coders, the encrypted size, the decoded size against `limit` and the
    /// decoder's memory against `limit` plus [`DECODE_SLACK`].
    fn new(folder: &Folder, packed_len: usize, offset: u64, limit: u64) -> Result<Self, Error> {
        let corrupt = |reason| Error::Corrupt { offset, reason };
        let mut coders: Vec<&Coder> = folder.coders.iter().collect();
        let aes = coders.iter().position(|c| c.id == AES);
        if let Some(i) = aes {
            if !packed_len.is_multiple_of(BLOCK) {
                return Err(corrupt("encrypted header size"));
            }
            // The AES output is the ciphertext minus its block padding, so it can be
            // shorter than the packed bytes but never longer.
            let fits = folder
                .unpack_sizes
                .get(i)
                .is_some_and(|&n| n <= packed_len as u64);
            if !fits {
                return Err(corrupt("encrypted header size"));
            }
            coders.remove(i);
        }
        let size = folder.unpack_size();
        if size > limit {
            return Err(corrupt("header size"));
        }
        let method = match coders.as_slice() {
            [] => None,
            [coder] => match coder.id.as_slice() {
                COPY => None,
                LZMA => {
                    lzma::lzma_model_bytes(&coder.props)
                        .ok_or_else(|| corrupt("LZMA properties"))?;
                    Some(Method::Lzma(coder.props.clone()))
                }
                LZMA2 => {
                    // One dictionary-size byte; the chunks carry the model properties.
                    let [dict @ 0..=40] = coder.props.as_slice() else {
                        return Err(corrupt("LZMA2 properties"));
                    };
                    Some(Method::Lzma2(*dict))
                }
                _ => return Err(corrupt("unsupported header coder")),
            },
            _ => return Err(corrupt("unsupported header coders")),
        };
        // The decoder streams into one output of the declared size, so this peak is exact.
        if let Some(peak) = method.as_ref().and_then(|m| lzma::peak_bytes(m, size))
            && peak > limit.saturating_add(DECODE_SLACK)
        {
            return Err(corrupt("header memory limit"));
        }
        Ok(Self { aes, method, size })
    }

    /// Decrypts and decodes the packed header; any failure here is [`Error::Corrupt`].
    fn run(
        &self,
        folder: &Folder,
        packed: &[u8],
        offset: u64,
        key: Option<&(Encryption, Derived)>,
    ) -> Result<Vec<u8>, Error> {
        let corrupt = |reason| Error::Corrupt { offset, reason };
        let mut packed = packed.to_vec();
        if let Some(i) = self.aes {
            let (crypt, derived) = key.ok_or_else(|| corrupt("missing header key"))?;
            Cipher::new(&derived.key).decrypt(&mut crypt.iv(derived), &mut packed);
            let size = folder.unpack_sizes.get(i).copied().unwrap_or(u64::MAX);
            packed.truncate(usize::try_from(size).unwrap_or(usize::MAX));
        }
        let out = match &self.method {
            None => packed,
            Some(method) => lzma::decode(method, &packed, self.size).map_err(|error| {
                corrupt(match error {
                    lzma::DecodeError::TooLarge => "decoded header mismatch",
                    _ => "header does not decode",
                })
            })?,
        };
        if out.len() as u64 != self.size
            || folder
                .crc
                .is_some_and(|crc| !crate::crc_ok(crc32(0, &out), crc))
        {
            return Err(corrupt("decoded header mismatch"));
        }
        Ok(out)
    }
}

/// The error for a header that did not parse. Without a folder CRC, a wrong key on a stored
/// header only shows while parsing, and the format gives no way to tell it from a right key
/// and a bad header: every parse failure of a keyed header without a CRC, including an index
/// over the reader's limit (`"header too large to index"`), is [`Error::EncryptedHeader`], so
/// the caller still tries its other passwords. A folder CRC that matched proved the key, so
/// the parse error then stands on its own.
fn keyed_parse_error(error: Error, keyed: bool, folder: &Folder) -> Error {
    match error {
        Error::Corrupt { .. } | Error::HeaderCrc(_) if keyed && folder.crc.is_none() => {
            Error::EncryptedHeader
        }
        other => other,
    }
}

enum Header {
    Entries(Vec<Entry>),
    Encoded {
        offset: u64,
        len: u64,
        folder: Folder,
    },
}

#[derive(Debug, Default)]
struct Coder {
    id: Vec<u8>,
    props: Vec<u8>,
}

#[derive(Debug, Default)]
struct Folder {
    coders: Vec<Coder>,
    packed_streams: usize,
    /// Output stream index that leaves the folder (not bound to another coder).
    main_out: usize,
    unpack_sizes: Vec<u64>,
    crc: Option<u32>,
}

impl Folder {
    fn unpack_size(&self) -> u64 {
        self.unpack_sizes
            .get(self.main_out)
            .copied()
            .unwrap_or_default()
    }

    fn stored(&self) -> bool {
        matches!(self.coders.as_slice(), [c] if c.id == COPY) && self.packed_streams == 1
    }
}

/// Size and CRC of one file packed into a folder.
type Substream = (u64, Option<u32>);
/// One row of the flattened stream table `entries` builds.
type Stream = (
    u64,
    Option<u32>,
    Option<Range<u64>>,
    Option<Packed>,
    Option<Solid>,
    bool,
    Option<Encryption>,
);

/// Index bytes charged per folder, including its default single substream.
const FOLDER_INDEX: usize = size_of::<Folder>()
    + size_of::<Vec<Substream>>()
    + size_of::<Substream>()
    + size_of::<usize>()
    + size_of::<bool>()
    + size_of::<Option<u32>>();

#[derive(Debug, Default)]
struct Streams {
    pack_pos: u64,
    pack_sizes: Vec<u64>,
    folders: Vec<Folder>,
    substreams: Vec<Vec<Substream>>,
}

mod id {
    pub const END: u64 = 0x00;
    pub const HEADER: u64 = 0x01;
    pub const ARCHIVE_PROPERTIES: u64 = 0x02;
    pub const ADDITIONAL_STREAMS: u64 = 0x03;
    pub const MAIN_STREAMS: u64 = 0x04;
    pub const FILES: u64 = 0x05;
    pub const PACK_INFO: u64 = 0x06;
    pub const UNPACK_INFO: u64 = 0x07;
    pub const SUBSTREAMS: u64 = 0x08;
    pub const SIZE: u64 = 0x09;
    pub const CRC: u64 = 0x0a;
    pub const FOLDER: u64 = 0x0b;
    pub const UNPACK_SIZE: u64 = 0x0c;
    pub const NUM_UNPACK_STREAM: u64 = 0x0d;
    pub const EMPTY_STREAM: u64 = 0x0e;
    pub const EMPTY_FILE: u64 = 0x0f;
    pub const NAME: u64 = 0x11;
    pub const ATTRIBUTES: u64 = 0x15;
    pub const ENCODED_HEADER: u64 = 0x17;
}

fn parse(b: &[u8], offset: u64, budget: usize) -> Result<Header, Error> {
    let mut c = Cur { b, offset, budget };
    match c.number()? {
        id::HEADER => {}
        id::ENCODED_HEADER => {
            let streams = streams(&mut c)?;
            let (Some(&len), Some(folder)) = (
                streams.pack_sizes.first(),
                streams.folders.into_iter().next(),
            ) else {
                return Err(c.corrupt("encoded header without streams"));
            };
            let offset = START_HEADER
                .checked_add(streams.pack_pos)
                .ok_or_else(|| c.corrupt("encoded header offset"))?;
            if len > u64::try_from(budget).unwrap_or(u64::MAX).min(MAX_HEADER) {
                return Err(c.corrupt("encoded header size"));
            }
            return Ok(Header::Encoded {
                offset,
                len,
                folder,
            });
        }
        _ => return Err(c.corrupt("not a header")),
    }
    let mut main = Streams::default();
    let mut files = Vec::new();
    loop {
        match c.number()? {
            id::END => break,
            id::ARCHIVE_PROPERTIES => loop {
                if c.number()? == id::END {
                    break;
                }
                let len = c.count()?;
                c.take(len)?;
            },
            id::ADDITIONAL_STREAMS => {
                streams(&mut c)?;
            }
            id::MAIN_STREAMS => main = streams(&mut c)?,
            id::FILES => files = files_info(&mut c)?,
            _ => return Err(c.corrupt("unknown header property")),
        }
    }
    entries(&main, files, &c).map(Header::Entries)
}

fn streams(c: &mut Cur) -> Result<Streams, Error> {
    let mut s = Streams::default();
    let mut substreams = None;
    loop {
        match c.number()? {
            id::END => break,
            id::PACK_INFO => {
                s.pack_pos = c.number()?;
                let n = c.count()?;
                c.charge(
                    n,
                    size_of::<u64>() + size_of::<bool>() + size_of::<Option<u32>>(),
                )?;
                loop {
                    match c.number()? {
                        id::END => break,
                        id::SIZE => {
                            s.pack_sizes = (0..n).map(|_| c.number()).collect::<Result<_, _>>()?;
                        }
                        id::CRC => {
                            digests(c, n)?;
                        }
                        _ => return Err(c.corrupt("unknown pack property")),
                    }
                }
            }
            id::UNPACK_INFO => unpack_info(c, &mut s.folders)?,
            id::SUBSTREAMS => substreams = Some(substreams_info(c, &s.folders)?),
            _ => return Err(c.corrupt("unknown streams property")),
        }
    }
    s.substreams = if let Some(substreams) = substreams {
        substreams
    } else {
        c.charge(s.folders.len(), size_of::<Stream>())?;
        s.folders
            .iter()
            .map(|f| vec![(f.unpack_size(), f.crc)])
            .collect()
    };
    Ok(s)
}

fn unpack_info(c: &mut Cur, folders: &mut Vec<Folder>) -> Result<(), Error> {
    if c.number()? != id::FOLDER {
        return Err(c.corrupt("expected folders"));
    }
    let n = c.count()?;
    c.charge(n, FOLDER_INDEX)?;
    if c.byte()? != 0 {
        return Err(c.corrupt("external folders"));
    }
    *folders = (0..n).map(|_| folder(c)).collect::<Result<_, _>>()?;
    if c.number()? != id::UNPACK_SIZE {
        return Err(c.corrupt("expected unpack sizes"));
    }
    for f in folders.iter_mut() {
        let outs = f.unpack_sizes.len();
        f.unpack_sizes = (0..outs).map(|_| c.number()).collect::<Result<_, _>>()?;
    }
    loop {
        match c.number()? {
            id::END => return Ok(()),
            id::CRC => {
                for (f, crc) in folders.iter_mut().zip(digests(c, n)?) {
                    f.crc = crc;
                }
            }
            _ => return Err(c.corrupt("unknown unpack property")),
        }
    }
}

fn folder(c: &mut Cur) -> Result<Folder, Error> {
    let coders = c.small(64)?;
    let mut f = Folder::default();
    let (mut ins, mut outs) = (0, 0);
    for _ in 0..coders {
        let flags = c.byte()?;
        if flags & 0x80 != 0 {
            return Err(c.corrupt("alternative coder methods"));
        }
        let id = c.take(usize::from(flags & 0x0f))?.to_vec();
        let (i, o) = if flags & 0x10 != 0 {
            (c.small(64)?, c.small(64)?)
        } else {
            (1, 1)
        };
        let props = if flags & 0x20 != 0 {
            let len = c.count()?;
            // LZMA carries exactly its five property bytes and LZMA2 at most its one
            // dictionary byte. Anything longer is a corrupt header, and a folder's props
            // would be copied once per member below.
            if len > MAX_PROPS
                || (id.as_slice() == LZMA && len != 5)
                || (id.as_slice() == LZMA2 && len > 1)
            {
                return Err(c.corrupt("coder properties have an impossible length"));
            }
            c.charge(len, 1)?;
            c.take(len)?.to_vec()
        } else {
            Vec::new()
        };
        ins += i;
        outs += o;
        c.charge(1, size_of::<Coder>())?;
        f.coders.push(Coder { id, props });
    }
    c.charge(outs, size_of::<bool>() + 2 * size_of::<u64>())?;
    let mut bound_outs = vec![false; outs];
    for _ in 1..outs {
        c.small(ins)?; // in index
        let out = c.small(outs.saturating_sub(1))?;
        bound_outs[out] = true;
    }
    f.packed_streams = ins
        .checked_sub(outs.saturating_sub(1))
        .ok_or_else(|| c.corrupt("bind pairs"))?;
    if f.packed_streams > 1 {
        for _ in 0..f.packed_streams {
            c.small(ins)?;
        }
    }
    f.main_out = bound_outs
        .iter()
        .position(|bound| !bound)
        .unwrap_or_default();
    f.unpack_sizes = vec![0; outs];
    Ok(f)
}

fn substreams_info(c: &mut Cur, folders: &[Folder]) -> Result<Vec<Vec<Substream>>, Error> {
    let mut counts = vec![1; folders.len()];
    let mut prop = c.number()?;
    if prop == id::NUM_UNPACK_STREAM {
        for n in &mut counts {
            *n = c.count()?;
            c.charge(
                *n,
                size_of::<Substream>()
                    + size_of::<bool>()
                    + size_of::<Option<u32>>()
                    + size_of::<Stream>(),
            )?;
        }
        prop = c.number()?;
    }
    let mut sizes: Vec<Vec<Substream>> = Vec::with_capacity(folders.len());
    let explicit = prop == id::SIZE;
    for (f, &n) in folders.iter().zip(&counts) {
        let mut v = Vec::with_capacity(n);
        let mut sum = 0u64;
        if explicit {
            for _ in 1..n {
                let size = c.number()?;
                sum = sum
                    .checked_add(size)
                    .ok_or_else(|| c.corrupt("substream sizes"))?;
                v.push((size, None));
            }
        }
        if n > 0 {
            let last = f
                .unpack_size()
                .checked_sub(sum)
                .ok_or_else(|| c.corrupt("substream sizes"))?;
            v.push((last, if n == 1 { f.crc } else { None }));
        }
        sizes.push(v);
    }
    if explicit {
        prop = c.number()?;
    }
    loop {
        match prop {
            id::END => return Ok(sizes),
            id::CRC => {
                let missing = sizes
                    .iter()
                    .flatten()
                    .filter(|(_, crc)| crc.is_none())
                    .count();
                let mut crcs = digests(c, missing)?.into_iter();
                for slot in sizes.iter_mut().flatten().filter(|(_, crc)| crc.is_none()) {
                    slot.1 = crcs.next().flatten();
                }
            }
            _ => return Err(c.corrupt("unknown substreams property")),
        }
        prop = c.number()?;
    }
}

fn digests(c: &mut Cur, n: usize) -> Result<Vec<Option<u32>>, Error> {
    let defined = bits_or_all(c, n)?;
    defined
        .into_iter()
        .map(|d| d.then(|| c.u32()).transpose())
        .collect()
}

fn bits_or_all(c: &mut Cur, n: usize) -> Result<Vec<bool>, Error> {
    if c.byte()? != 0 {
        Ok(vec![true; n])
    } else {
        bits(c, n)
    }
}

fn bits(c: &mut Cur, n: usize) -> Result<Vec<bool>, Error> {
    let bytes = c.take(n.div_ceil(8))?;
    Ok((0..n)
        .map(|i| bytes[i / 8] & (0x80 >> (i % 8)) != 0)
        .collect())
}

struct FileInfo {
    name: String,
    has_stream: bool,
    dir: bool,
}

fn files_info(c: &mut Cur) -> Result<Vec<FileInfo>, Error> {
    let n = c.count()?;
    c.charge(
        n,
        3 * size_of::<bool>() + size_of::<String>() + size_of::<FileInfo>() + size_of::<Entry>(),
    )?;
    let mut empty_stream = vec![false; n];
    let mut empty_file = Vec::new();
    let mut names = vec![String::new(); n];
    let mut dir_attr = vec![false; n];
    loop {
        let prop = c.number()?;
        if prop == id::END {
            break;
        }
        let len = c.count()?;
        let mut p = Cur {
            b: c.take(len)?,
            offset: c.offset,
            budget: 0,
        };
        match prop {
            id::EMPTY_STREAM => empty_stream = bits(&mut p, n)?,
            id::EMPTY_FILE => {
                empty_file = bits(&mut p, empty_stream.iter().filter(|&&e| e).count())?;
            }
            id::NAME => {
                if p.byte()? != 0 {
                    return Err(p.corrupt("external names"));
                }
                let units: Vec<u16> =
                    p.b.as_chunks::<2>()
                        .0
                        .iter()
                        .map(|&u| u16::from_le_bytes(u))
                        .collect();
                for (slot, name) in names.iter_mut().zip(units.split(|&u| u == 0)) {
                    *slot = String::from_utf16_lossy(name);
                }
            }
            id::ATTRIBUTES => {
                let defined = bits_or_all(&mut p, n)?;
                if p.byte()? != 0 {
                    return Err(p.corrupt("external attributes"));
                }
                for (slot, defined) in dir_attr.iter_mut().zip(defined) {
                    *slot = defined && p.u32()? & 0x10 != 0;
                }
            }
            _ => {}
        }
    }
    let mut empty_files = empty_file.into_iter();
    Ok(names
        .into_iter()
        .zip(empty_stream)
        .zip(dir_attr)
        .map(|((name, empty), dir_attr)| {
            let dir = empty && (!empty_files.next().unwrap_or(false) || dir_attr);
            FileInfo {
                name: name.replace('\\', "/"),
                has_stream: !empty,
                dir,
            }
        })
        .collect())
}

fn entries(s: &Streams, files: Vec<FileInfo>, c: &Cur) -> Result<Vec<Entry>, Error> {
    // (folder, substream) for each stream in file order, plus where it starts.
    let overflow = || c.corrupt("pack offsets");
    let base = START_HEADER.checked_add(s.pack_pos).ok_or_else(overflow)?;
    let mut streams: Vec<Stream> = Vec::with_capacity(s.substreams.iter().map(Vec::len).sum());
    let mut pack_index = 0;
    for (f, subs) in s.folders.iter().zip(&s.substreams) {
        let mut start = s
            .pack_sizes
            .get(..pack_index)
            .ok_or_else(|| c.corrupt("pack streams"))?
            .iter()
            .try_fold(base, |acc, &n| acc.checked_add(n))
            .ok_or_else(overflow)?;
        let first_pack = pack_index;
        pack_index += f.packed_streams;
        let encrypted = f.coders.iter().any(|c| c.id == AES);
        // Only a folder holding one file, encrypted but not compressed, is readable in
        // place: CBC needs the chain from the folder's start.
        let sealed = encrypted
            && f.packed_streams == 1
            && f.coders.iter().all(|c| c.id == AES || c.id == COPY)
            && f.coders.len() <= 2;
        if let ([(size, crc)], true) = (subs.as_slice(), sealed) {
            let packed = *s
                .pack_sizes
                .get(first_pack)
                .ok_or_else(|| c.corrupt("pack streams"))?;
            let crypt = aes(f, c.offset)?;
            let fits = packed >= *size && packed % BLOCK as u64 == 0;
            let end = start.checked_add(packed).ok_or_else(overflow)?;
            streams.push((
                *size,
                *crc,
                fits.then_some(start..end),
                None,
                None,
                true,
                crypt,
            ));
            continue;
        }
        // A folder with one LZMA/LZMA2 coder and one packed stream decodes whole, in
        // order: its single file streams, and a reader holding every member's bytes can
        // slice any of them out. Chains and other coders stay unsupported.
        let codec = match f.coders.as_slice() {
            [coder] if f.packed_streams == 1 => match coder.id.as_slice() {
                LZMA => Some(Method::Lzma(coder.props.clone())),
                LZMA2 => match coder.props.as_slice() {
                    &[dict @ 0..=40] => Some(Method::Lzma2(dict)),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        };
        let range = codec.as_ref().and_then(|_| {
            let size = *s.pack_sizes.get(first_pack)?;
            start.checked_add(size).map(|end| start..end)
        });
        // LZMA2 is chunked and decodes chunk-wise on the fly; a solid LZMA1 stream is not
        // random-access enough to stream, so only LZMA2 becomes `packed`. A folder with
        // several members is not random access either: its members share the packed range
        // and only decode from the folder's start, so `Packed` stays limited to the one
        // member whose bytes are the whole folder.
        let packed = range
            .clone()
            .zip(codec.clone())
            .filter(|(_, method)| matches!(method, Method::Lzma2(_)))
            .filter(|_| subs.len() == 1)
            .map(|(range, method)| Packed { range, method });
        let solid = match (range, codec) {
            (Some(range), Some(method)) if !encrypted => {
                let size = subs
                    .iter()
                    .try_fold(0u64, |acc, (size, _)| acc.checked_add(*size))
                    .ok_or_else(overflow)?;
                Some(Solid {
                    range,
                    method,
                    at: 0..0,
                    size,
                })
            }
            _ => None,
        };
        let mut at = 0u64;
        for &(size, crc) in subs {
            let end = start.checked_add(size).ok_or_else(overflow)?;
            streams.push((
                size,
                crc,
                f.stored().then_some(start..end),
                packed.clone(),
                solid.as_ref().map(|solid| Solid {
                    at: at..at + size,
                    ..solid.clone()
                }),
                encrypted,
                None,
            ));
            start = end;
            at += size;
        }
    }
    let mut streams = streams.into_iter();
    let mut out = Vec::with_capacity(files.len());
    for file in files {
        if file.dir {
            continue;
        }
        let (size, crc32, data, packed, solid, encrypted, crypt) = if file.has_stream {
            streams
                .next()
                .ok_or_else(|| c.corrupt("more files than streams"))?
        } else {
            (0, None, Some(0..0), None, None, false, None)
        };
        out.push(Entry {
            name: file.name,
            size,
            crc32,
            data,
            packed,
            solid,
            encrypted,
            crypt,
        });
    }
    Ok(out)
}

struct Cur<'a> {
    b: &'a [u8],
    offset: u64,
    budget: usize,
}

impl<'a> Cur<'a> {
    const fn corrupt(&self, reason: &'static str) -> Error {
        Error::Corrupt {
            offset: self.offset,
            reason,
        }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        let (head, tail) = self
            .b
            .split_at_checked(n)
            .ok_or_else(|| self.corrupt("header too short"))?;
        self.b = tail;
        Ok(head)
    }

    fn byte(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }

    /// Takes `n * each` bytes from the parse budget, before they are allocated.
    fn charge(&mut self, n: usize, each: usize) -> Result<(), Error> {
        self.budget = n
            .checked_mul(each)
            .and_then(|bytes| self.budget.checked_sub(bytes))
            .ok_or_else(|| self.corrupt("header too large to index"))?;
        Ok(())
    }

    /// A count of at most `max`.
    fn small(&mut self, max: usize) -> Result<usize, Error> {
        let n = self.number()?;
        usize::try_from(n)
            .ok()
            .filter(|&n| n <= max)
            .ok_or_else(|| self.corrupt("count"))
    }

    /// A count bounded by what the remaining bytes could describe, so corrupt
    /// input cannot trigger huge allocations.
    fn count(&mut self) -> Result<usize, Error> {
        let max = self.b.len().saturating_mul(8);
        self.small(max)
    }

    fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().expect("4-byte slice"),
        ))
    }

    /// 7z NUMBER: leading one bits in the first byte count the extra bytes.
    fn number(&mut self) -> Result<u64, Error> {
        let first = self.byte()?;
        let extra = first.leading_ones() as usize;
        let bytes = self.take(extra)?;
        let mut value = 0u64;
        for (i, &b) in bytes.iter().enumerate() {
            value |= u64::from(b) << (8 * i);
        }
        // With 7 or 8 extra bytes the first byte carries no value bits, and the mask shift
        // below would overflow `u8`.
        if extra < 7 {
            let high = u64::from(first & (0xff >> (extra + 1)));
            value |= high << (8 * extra);
        }
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(crc: Option<u32>) -> Folder {
        Folder {
            coders: Vec::new(),
            packed_streams: 1,
            main_out: 0,
            unpack_sizes: vec![16],
            crc,
        }
    }

    fn over_the_limit() -> Error {
        Error::Corrupt {
            offset: 32,
            reason: "header too large to index",
        }
    }

    #[test]
    fn an_index_over_the_limit_without_a_folder_crc_is_an_encrypted_header() {
        // Without a CRC a wrong key cannot be told from a right key and an oversized index,
        // so the caller keeps trying its other passwords.
        assert_eq!(
            keyed_parse_error(over_the_limit(), true, &folder(None)),
            Error::EncryptedHeader
        );
        // A matching CRC proved the key: the limit is the answer.
        assert_eq!(
            keyed_parse_error(over_the_limit(), true, &folder(Some(1))),
            over_the_limit()
        );
        // An unkeyed header has no password to blame.
        assert_eq!(
            keyed_parse_error(over_the_limit(), false, &folder(None)),
            over_the_limit()
        );
    }

    #[test]
    fn number_decodes_seven_and_eight_extra_byte_forms_without_overflow() {
        for (b, want) in [
            (
                &[0xfd, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06][..],
                0x01_0605_0403_0201,
            ),
            (
                &[0xfe, 0x78, 0x56, 0x34, 0x12, 0xef, 0xcd, 0xab][..],
                0x00ab_cdef_1234_5678,
            ),
            (
                &[0xff, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08][..],
                0x0807_0605_0403_0201,
            ),
        ] {
            let mut cur = Cur {
                b,
                offset: 0,
                budget: MAX_INDEX,
            };
            assert_eq!(cur.number().ok(), Some(want), "{b:02x?}");
            assert!(cur.b.is_empty(), "{b:02x?} left bytes unread");
        }
    }

    fn too_large(parsed: &Result<Header, Error>) -> bool {
        matches!(
            parsed,
            Err(Error::Corrupt {
                reason: "header too large to index",
                ..
            })
        )
    }

    #[test]
    fn empty_folders_are_charged_before_they_are_collected() {
        let mut bytes = vec![0x01, 0x04, 0x07, 0x0b, 0x64, 0x00];
        bytes.extend([0x00; 100]);
        bytes.extend([0x0c, 0x00, 0x00, 0x00]);
        assert!(too_large(&parse(&bytes, 0, 1_000)));
        assert!(matches!(
            parse(&bytes, 0, MAX_INDEX),
            Ok(Header::Entries(e)) if e.is_empty()
        ));
    }

    #[test]
    fn implicit_substreams_are_charged_for_the_stream_table() {
        let mut bytes = vec![0x01, 0x04, 0x07, 0x0b, 0x64, 0x00];
        bytes.extend([0x00; 100]);
        bytes.extend([0x0c, 0x00, 0x00, 0x00]);
        assert!(too_large(&parse(&bytes, 0, 100 * FOLDER_INDEX)));
        assert!(matches!(
            parse(&bytes, 0, 100 * (FOLDER_INDEX + size_of::<Stream>())),
            Ok(Header::Entries(e)) if e.is_empty()
        ));
    }

    #[test]
    fn files_are_charged_before_they_are_allocated() {
        let bytes = [0x01, 0x05, 0x08, 0x00, 0x00];
        assert!(too_large(&parse(&bytes, 0, 100)));
        assert!(matches!(
            parse(&bytes, 0, MAX_INDEX),
            Err(Error::Corrupt {
                reason: "more files than streams",
                ..
            })
        ));
    }
}
