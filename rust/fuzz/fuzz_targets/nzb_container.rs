#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    // An upload is unpacked member by member when it is a ZIP, RAR or 7z holding NZBs, and
    // read as one NZB otherwise, so every path an upload takes runs here.
    if let Ok(parts) = infinidysk_queue::nzb::expand(data) {
        for part in parts {
            let _ = infinidysk_queue::nzb::parse(&part.data);
        }
    }
});
