#![no_main]

use infinidysk_queue::nzb;
use libfuzzer_sys::fuzz_target;

/// Decompression ceiling during fuzzing (2 MB; the production cap is 256 MB).
const FUZZ_NZB_LIMIT: u64 = 2_000_000;

fuzz_target!(|data: &[u8]| {
    // Plain, gzip and bzip2 input all go through the bounded decompression first.
    let Ok(xml) = nzb::decompress_within(data, FUZZ_NZB_LIMIT) else {
        return;
    };
    assert!(
        xml.len() as u64 <= FUZZ_NZB_LIMIT,
        "decompressed NZB exceeded limit: {}",
        xml.len()
    );

    let Ok(parsed) = nzb::parse(&xml) else {
        return;
    };
    assert!(!parsed.files.is_empty(), "parsed NZB had no files");

    for file in &parsed.files {
        assert!(!file.segments.is_empty(), "parsed file had no segments");
        let _ = file.name();
        let _ = file.bytes();
        for segment in &file.segments {
            assert!(!segment.id.is_empty(), "empty segment message-id");
        }
        for pair in file.segments.windows(2) {
            assert!(
                pair[0].number < pair[1].number,
                "segments not strictly ordered: {} >= {}",
                pair[0].number,
                pair[1].number
            );
        }
    }
    let _ = parsed.meta("password").count();

    let hash = parsed.content_hash();
    assert_eq!(hash.len(), 64);
    assert!(
        hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
        "invalid hex content hash: {hash}"
    );
});
