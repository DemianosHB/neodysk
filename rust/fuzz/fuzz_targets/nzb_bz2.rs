#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    // The first byte selects the bzip2 block size (1..=9); the rest is the raw
    // stream after the "BZh" magic, so `decompress` always takes the bzip2 path
    // and the bounded inflate stays within MAX_NZB.
    let Some((&level, stream)) = data.split_first() else {
        return;
    };
    let mut raw = Vec::with_capacity(stream.len() + 4);
    raw.extend_from_slice(b"BZh");
    raw.push(b'1' + level % 9);
    raw.extend_from_slice(stream);
    if let Ok(xml) = infinidysk_queue::nzb::decompress(&raw)
        && let Ok(nzb) = infinidysk_queue::nzb::parse(&xml)
    {
        let _ = nzb.files.len();
    }
});
