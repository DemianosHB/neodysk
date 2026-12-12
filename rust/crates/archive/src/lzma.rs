//! Bounded LZMA and LZMA2 decoding of a 7z folder.
//!
//! A 7z folder declares its decoded size, and a stream that lies about it must fail instead of
//! taking more memory than that. Both decoders stream: they hold a dictionary of at most the
//! folder's size (a match can never reach back further than the bytes decoded so far) and a
//! fixed set of buffers, and write into an output that is reserved once at the declared size
//! and never grows. A byte past the declared size is an error, so the peak is known before
//! the first byte is decoded: see [`peak_bytes`].

use std::io::Read;

use lzma_rust2::{Lzma2Reader, LzmaReader};

use infinidysk_core::lzma2_dictionary;

use crate::sevenzip::Method;

/// LZMA property bytes: one `lc`/`lp`/`pb` byte, then the dictionary size as `u32` LE.
const LZMA_PROPS: usize = 5;
/// The most `lc + lp` an LZMA2 chunk may declare.
const LZMA2_MAX_LITERAL_BITS: u32 = 4;
/// The smallest dictionary the decoders allocate.
const MIN_DICT: u64 = 4096;
/// Bytes a decode reads from the decoder at a time.
const READ_CHUNK: usize = 64 << 10;

/// Why a folder did not decode.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum DecodeError {
    #[error("the stream declares more bytes than the folder")]
    TooLarge,
    #[error("invalid LZMA properties")]
    Properties,
    #[error("{0}")]
    Stream(String),
}

/// The dictionary a decode of `size` bytes needs: the declared one, but never more than the
/// output, as nothing can be matched beyond the bytes decoded so far.
fn dictionary(declared: u64, size: u64) -> u32 {
    u32::try_from(declared.min(size).max(MIN_DICT)).unwrap_or(u32::MAX)
}

fn declared_dictionary(props: &[u8]) -> Option<u64> {
    let bytes: [u8; 4] = props.get(1..LZMA_PROPS)?.try_into().ok()?;
    Some(u64::from(u32::from_le_bytes(bytes)))
}

/// The most memory decoding `size` bytes with `method` takes at once: the output, the
/// decoder's dictionary and its probability model. The few fixed buffers (under 1 MiB)
/// are left to the caller's slack. `None` when the properties are invalid.
pub fn peak_bytes(method: &Method, size: u64) -> Option<u64> {
    match method {
        Method::Lzma(props) => {
            let model = lzma_model_bytes(props)?;
            let dict = u64::from(dictionary(declared_dictionary(props)?, size));
            Some(size.saturating_add(dict).saturating_add(model))
        }
        // The chunks carry the model properties (`lc + lp` is at most 4).
        Method::Lzma2(prop) => Some(
            size.saturating_add(u64::from(dictionary(lzma2_dictionary(*prop), size)))
                .saturating_add((0x300 * 2) << LZMA2_MAX_LITERAL_BITS),
        ),
    }
}

/// Decodes `packed` with `method` into at most `size` bytes. The caller compares the length
/// (and CRC, when there is one) with what the folder declares.
pub fn decode(method: &Method, packed: &[u8], size: u64) -> Result<Vec<u8>, DecodeError> {
    let length = usize::try_from(size).map_err(|_| DecodeError::TooLarge)?;
    let stream = |error: std::io::Error| DecodeError::Stream(error.to_string());
    let mut reader: Box<dyn Read + '_> = match method {
        Method::Lzma(props) => {
            lzma_model_bytes(props).ok_or(DecodeError::Properties)?;
            let dict = dictionary(
                declared_dictionary(props).ok_or(DecodeError::Properties)?,
                size,
            );
            Box::new(
                LzmaReader::new_with_props(packed, size, props[0], dict, None).map_err(stream)?,
            )
        }
        Method::Lzma2(prop) => Box::new(Lzma2Reader::new(
            packed,
            dictionary(lzma2_dictionary(*prop), size),
            None,
        )),
    };
    // Reserved once: the output never grows, so there is no copy of it on the way.
    let mut out = Vec::new();
    out.try_reserve_exact(length)
        .map_err(|_| DecodeError::TooLarge)?;
    let mut chunk = vec![0; READ_CHUNK.min(length.saturating_add(1))];
    loop {
        let read = reader.read(&mut chunk).map_err(stream)?;
        if read == 0 {
            return Ok(out);
        }
        if out.len() + read > length {
            return Err(DecodeError::TooLarge);
        }
        out.extend_from_slice(&chunk[..read]);
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A real compressed LZMA2 stream of `plain`.
    fn lzma2(plain: &[u8]) -> Vec<u8> {
        use std::io::Write as _;
        let mut writer =
            lzma_rust2::Lzma2Writer::new(Vec::new(), lzma_rust2::Lzma2Options::with_preset(1));
        writer
            .write_all(plain)
            .expect("writing into a Vec cannot fail");
        writer.finish().expect("finishing into a Vec cannot fail")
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
    fn the_dictionary_never_exceeds_the_output() {
        assert_eq!(dictionary(1 << 30, 10_000), 10_000);
        // The decoder's own minimum.
        assert_eq!(dictionary(1 << 30, 10), 4096);
        assert_eq!(dictionary(1 << 12, 1 << 20), 1 << 12);
    }

    #[test]
    fn the_peak_is_output_plus_dictionary_plus_model() {
        // A 4 GiB dictionary on a 1 MiB folder costs the folder's size, not 4 GiB.
        let big_dictionary = [93, 0, 0, 0, 0xff];
        let peak = peak_bytes(&Method::Lzma(big_dictionary.to_vec()), 1 << 20);
        assert_eq!(peak, Some((1 << 20) + (1 << 20) + 0x300 * 2 * 8));
        assert_eq!(
            peak_bytes(&Method::Lzma(vec![225, 0, 0, 0, 0]), 1 << 20),
            None
        );
        // LZMA2's dictionary comes from its property byte, and is cut to the output.
        let model = (0x300 * 2) << LZMA2_MAX_LITERAL_BITS;
        assert_eq!(
            peak_bytes(&Method::Lzma2(40), 1 << 20),
            Some((2 << 20) + model)
        );
        // Property 0 is a 4 KiB dictionary; property 18 is 2 MiB.
        assert_eq!(lzma2_dictionary(0), 4096);
        assert_eq!(lzma2_dictionary(1), 6144);
        assert_eq!(lzma2_dictionary(18), 2 << 20);
        assert_eq!(
            peak_bytes(&Method::Lzma2(0), 1 << 20),
            Some((1 << 20) + 4096 + model)
        );
    }

    #[test]
    fn decode_stops_at_the_declared_size() {
        let packed = lzma2(b"hello hello hello");
        assert_eq!(
            decode(&Method::Lzma2(0), &packed, 17).as_deref(),
            Ok(&b"hello hello hello"[..])
        );
        assert_eq!(
            decode(&Method::Lzma2(0), &packed, 16),
            Err(DecodeError::TooLarge)
        );
        // Raw LZMA with an end marker but no size in its header, as 7z stores it.
        let options = lzma_rust2::LzmaOptions::with_preset(1);
        let mut writer = lzma_rust2::LzmaWriter::new_no_header(Vec::new(), &options, true)
            .expect("a preset is valid");
        {
            use std::io::Write as _;
            writer
                .write_all(b"abcabcabc")
                .expect("writing into a Vec cannot fail");
        }
        let mut props = vec![writer.props()];
        props.extend_from_slice(&options.dict_size.to_le_bytes());
        let body = writer.finish().expect("finishing into a Vec cannot fail");
        let body = &body[..];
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

    #[test]
    fn a_stream_that_outgrows_its_declared_size_never_grows_the_output() {
        // 1 MiB of zeros packs into a few hundred bytes.
        let packed = lzma2(&vec![0u8; 1 << 20]);
        assert!(packed.len() < 4096);
        assert_eq!(
            decode(&Method::Lzma2(0), &packed, 1 << 20).map(|out| out.len()),
            Ok(1 << 20)
        );
        // Declared as 1 KiB it fails after 1 KiB; the output was reserved once at the
        // declared size and is never grown to take the rest.
        assert_eq!(
            decode(&Method::Lzma2(0), &packed, 1024),
            Err(DecodeError::TooLarge)
        );
    }

    #[test]
    fn an_lzma2_stream_missing_its_end_marker_or_cut_short_fails_or_stops_early() {
        let packed = lzma2(b"some header bytes some header bytes");
        // Cut inside a chunk: the decoder reports it, and nothing is returned.
        let cut = &packed[..packed.len() / 2];
        assert!(matches!(
            decode(&Method::Lzma2(0), cut, 35),
            Err(DecodeError::Stream(_))
        ));
        // The caller rejects a short output (it compares the length with the folder's).
        assert!(decode(&Method::Lzma2(0), &[0], 35).is_ok_and(|out| out.is_empty()));
    }
}
