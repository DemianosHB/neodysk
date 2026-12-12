//! Bounded LZMA and LZMA2 decoding of a 7z folder.
//!
//! A 7z folder declares its decoded size, and a stream that lies about it must fail instead of
//! taking more memory than that. LZMA gets a dictionary memory limit of the declared size.
//! The LZMA2 decoder buffers its whole output internally, so its chunk headers are walked
//! first and must not declare more than the folder. The writer refuses any byte past the
//! declared size either way.

use std::io::{Read as _, Write};

use lzma_rs::decompress::{Options, UnpackedSize};

use crate::sevenzip::Method;

/// One LZMA match can overshoot a chunk's declared size by at most this much.
const CHUNK_SLACK: u64 = 273 + 1;
/// Total overshoot the chunk walk allows across all LZMA chunks, so the decoder's internal
/// buffer stays within the folder's declared size plus this. An uncompressed chunk copies its
/// declared size exactly and adds nothing.
const SLACK_CAP: u64 = 16 << 20;
/// Output capacity reserved up front. A declared size is only a claim, so the output grows
/// with bytes that were actually decoded beyond this.
const INITIAL_CAPACITY: usize = 1 << 20;
/// LZMA property bytes: one `lc`/`lp`/`pb` byte, then the dictionary size as `u32` LE.
const LZMA_PROPS: usize = 5;

/// Why a folder did not decode.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum DecodeError {
    #[error("the stream declares more bytes than the folder")]
    TooLarge,
    #[error("invalid LZMA properties")]
    Properties,
    #[error("the LZMA2 stream ends before its end marker")]
    Unterminated,
    #[error("the LZMA2 header is truncated")]
    TruncatedHeader,
    #[error("the LZMA2 chunk runs past the folder")]
    ChunkOverrun,
    #[error("invalid LZMA2 chunk control {0:#04x}")]
    Control(u8),
    #[error("{0}")]
    Stream(String),
}

/// Decodes `packed` with `method` into at most `size` bytes. The caller compares the length
/// (and CRC, when there is one) with what the folder declares.
pub fn decode(method: &Method, packed: &[u8], size: u64) -> Result<Vec<u8>, DecodeError> {
    let memlimit = usize::try_from(size).map_err(|_| DecodeError::TooLarge)?;
    let mut out = Vec::with_capacity(memlimit.min(INITIAL_CAPACITY));
    let mut writer = Limited::new(&mut out, size);
    let decoded = match method {
        Method::Lzma(props) => {
            lzma_model_bytes(props).ok_or(DecodeError::Properties)?;
            // The dictionary buffer grows with decoded bytes, which stop at `size`.
            let options = Options {
                unpacked_size: UnpackedSize::UseProvided(Some(size)),
                memlimit: Some(memlimit),
                ..Options::default()
            };
            lzma_rs::lzma_decompress_with_options(
                &mut props.as_slice().chain(packed),
                &mut writer,
                &options,
            )
        }
        Method::Lzma2 => {
            lzma2_declared_size(packed, size)?;
            lzma_rs::lzma2_decompress(&mut &packed[..], &mut writer)
        }
    };
    decoded.map_err(|error| DecodeError::Stream(error.to_string()))?;
    Ok(out)
}

/// Bytes the LZMA probability model takes for these 7z coder properties, or `None` when they
/// are not 5 bytes with a valid `lc`/`lp`/`pb` byte. The literal coder dominates: `0x300`
/// `u16` probabilities per `2^(lc + lp)` contexts.
pub fn lzma_model_bytes(props: &[u8]) -> Option<u64> {
    let &first = props.first().filter(|_| props.len() == LZMA_PROPS)?;
    if first >= 9 * 5 * 5 {
        return None;
    }
    let (lc, lp) = (u32::from(first % 9), u32::from(first / 9 % 5));
    Some((0x300 * 2) << (lc + lp))
}

/// Walks an LZMA2 stream's chunk headers and refuses a stream that is truncated, invalid,
/// or declares more unpacked bytes than `limit` allows. The decoder stops at each chunk's
/// declared size, so this caps what its internal buffer can hold before the writer sees
/// anything.
pub fn lzma2_declared_size(packed: &[u8], limit: u64) -> Result<(), DecodeError> {
    let mut at = 0usize;
    let mut declared = 0u64;
    let mut slack = 0u64;
    loop {
        let &control = packed.get(at).ok_or(DecodeError::Unterminated)?;
        at += 1;
        if control == 0 {
            return Ok(());
        }
        let unpacked = if control == 1 || control == 2 {
            // Uncompressed chunk: a two-byte size, then that many bytes.
            let size = u64::from(read_u16(packed, at)?) + 1;
            at = at
                .checked_add(2 + usize::try_from(size).map_err(|_| DecodeError::ChunkOverrun)?)
                .ok_or(DecodeError::ChunkOverrun)?;
            size
        } else if control >= 0x80 {
            // LZMA chunk: two-byte unpacked size, two-byte packed size, maybe one props byte.
            let unpacked = (u64::from(control & 0x1f) << 16) + u64::from(read_u16(packed, at)?) + 1;
            let packed_size = usize::from(read_u16(packed, at + 2)?) + 1;
            let props = usize::from((control >> 5) & 0x3 >= 2);
            at = at
                .checked_add(4 + props + packed_size)
                .ok_or(DecodeError::ChunkOverrun)?;
            // Only a match can land past the chunk's declared size.
            slack = slack.saturating_add(CHUNK_SLACK);
            unpacked
        } else {
            return Err(DecodeError::Control(control));
        };
        declared = declared
            .checked_add(unpacked)
            .ok_or(DecodeError::TooLarge)?;
        // The decoder buffers its whole output internally, so the declared sizes plus the
        // matches' overshoot are the memory it can take.
        if declared > limit || declared.saturating_add(slack) > limit.saturating_add(SLACK_CAP) {
            return Err(DecodeError::TooLarge);
        }
        if at > packed.len() {
            return Err(DecodeError::ChunkOverrun);
        }
    }
}

fn read_u16(data: &[u8], at: usize) -> Result<u16, DecodeError> {
    let bytes = data
        .get(at..at.saturating_add(2))
        .ok_or(DecodeError::TruncatedHeader)?;
    Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
}

/// A writer that refuses any byte past `limit`, so a decoder that overruns the folder's
/// declared size stops instead of allocating the overrun.
pub struct Limited<'a> {
    out: &'a mut Vec<u8>,
    limit: u64,
}

impl<'a> Limited<'a> {
    pub const fn new(out: &'a mut Vec<u8>, limit: u64) -> Self {
        Self { out, limit }
    }
}

impl Write for Limited<'_> {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let total = u64::try_from(self.out.len() + data.len()).unwrap_or(u64::MAX);
        if total > self.limit {
            return Err(std::io::Error::other(
                "the folder decodes past its declared size",
            ));
        }
        self.out.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_limited_writer_refuses_bytes_past_its_limit() {
        let mut out = Vec::new();
        let mut limited = Limited::new(&mut out, 3);
        assert_eq!(limited.write(b"abc").ok(), Some(3));
        assert!(limited.write(b"x").is_err());
        assert!(limited.flush().is_ok());
        assert_eq!(out, b"abc");
    }

    #[test]
    fn lzma2_chunk_headers_are_walked_and_capped() {
        // The end marker alone is an empty stream.
        assert_eq!(lzma2_declared_size(&[0], 0), Ok(()));
        // An uncompressed chunk of two bytes, then the end marker.
        let plain = [1, 0, 1, b'a', b'b', 0];
        assert_eq!(lzma2_declared_size(&plain, 2), Ok(()));
        assert_eq!(lzma2_declared_size(&plain, 1), Err(DecodeError::TooLarge));
        // An LZMA chunk (control 0xE0: reset dict, state and props) declaring two bytes,
        // packing three, carrying one props byte, then the end marker.
        let lzma = [0xE0, 0x00, 0x01, 0x00, 0x02, 0x40, b'p', b'a', b'c', 0];
        assert_eq!(lzma2_declared_size(&lzma, 2), Ok(()));
        assert_eq!(lzma2_declared_size(&lzma, 1), Err(DecodeError::TooLarge));
        // A truncated header, an invalid control byte, a chunk past the end and a missing
        // end marker all fail.
        assert_eq!(
            lzma2_declared_size(&[1, 0], 100),
            Err(DecodeError::TruncatedHeader)
        );
        assert_eq!(
            lzma2_declared_size(&[0x7f, 0, 0, 0], 100),
            Err(DecodeError::Control(0x7f))
        );
        assert_eq!(
            lzma2_declared_size(&[1, 0, 9, b'a'], 100),
            Err(DecodeError::ChunkOverrun)
        );
        assert_eq!(
            lzma2_declared_size(&[1, 0, 0, b'a'], 100),
            Err(DecodeError::Unterminated)
        );
    }

    #[test]
    fn uncompressed_chunks_are_not_charged_a_match_slack() {
        // 62,000 one-byte uncompressed chunks copy their declared size exactly, so a stream
        // that decodes to exactly its limit is accepted; a match slack per chunk would have
        // refused it.
        let mut stream = Vec::with_capacity(62_000 * 4 + 1);
        for _ in 0..62_000 {
            stream.extend_from_slice(&[1, 0, 0, b'a']);
        }
        stream.push(0);
        assert_eq!(lzma2_declared_size(&stream, 62_000), Ok(()));
    }

    #[test]
    fn lzma_properties_are_checked_and_priced() {
        // lc=3, lp=0, pb=2: the 7-Zip default.
        assert_eq!(lzma_model_bytes(&[93, 0, 0, 1, 0]), Some(0x300 * 2 * 8));
        // lc=8, lp=4, pb=4: the largest valid model.
        assert_eq!(
            lzma_model_bytes(&[224, 0, 0, 0, 0]),
            Some((0x300 * 2) << 12)
        );
        assert_eq!(lzma_model_bytes(&[225, 0, 0, 0, 0]), None);
        assert_eq!(lzma_model_bytes(&[93, 0, 0, 1]), None);
        assert_eq!(lzma_model_bytes(&[]), None);
    }

    #[test]
    fn decode_stops_at_the_declared_size() {
        let mut packed = Vec::new();
        lzma_rs::lzma2_compress(&mut &b"hello hello hello"[..], &mut packed)
            .expect("compressing into a Vec cannot fail");
        assert_eq!(
            decode(&Method::Lzma2, &packed, 17).as_deref(),
            Ok(&b"hello hello hello"[..])
        );
        assert_eq!(
            decode(&Method::Lzma2, &packed, 16),
            Err(DecodeError::TooLarge)
        );
        // Raw LZMA with an end marker but no size in its header, as 7z stores it.
        let mut lzma = Vec::new();
        lzma_rs::lzma_compress(&mut &b"abcabcabc"[..], &mut lzma)
            .expect("compressing into a Vec cannot fail");
        let (props, rest) = lzma.split_at(LZMA_PROPS);
        let body = &rest[8..];
        assert_eq!(
            decode(&Method::Lzma(props.to_vec()), body, 9).as_deref(),
            Ok(&b"abcabcabc"[..])
        );
        // A shorter declared size stops the decoder there.
        assert_eq!(
            decode(&Method::Lzma(props.to_vec()), body, 3).as_deref(),
            Ok(&b"abc"[..])
        );
        assert_eq!(
            decode(&Method::Lzma(vec![225, 0, 0, 1, 0]), body, 9),
            Err(DecodeError::Properties)
        );
        assert!(matches!(
            decode(&Method::Lzma(props.to_vec()), &[0xff; 8], 1 << 20),
            Err(DecodeError::Stream(_))
        ));
    }
}
