#![no_main]

use libfuzzer_sys::fuzz_target;

use infinidysk_yenc::{DecoderState, crc32, decode, decode_incremental};

fuzz_target!(|data: &[u8]| {
    let raw = data.first().is_none_or(|b| b % 2 == 0);
    let mut dst = vec![0u8; data.len()];
    let mut state = DecoderState::default();
    let written = decode(raw, data, &mut dst, &mut state);
    let _ = crc32(0, &dst[..written]);

    let mut out = Vec::with_capacity(data.len());
    let mut state = DecoderState::default();
    let mut pos = 0;
    while pos < data.len() {
        let end = (pos + 7).min(data.len());
        let (consumed, _) = decode_incremental(&data[pos..end], &mut out, &mut state);
        if consumed == 0 {
            break;
        }
        pos += consumed;
    }
});
