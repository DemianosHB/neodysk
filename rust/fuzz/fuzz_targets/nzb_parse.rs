#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(nzb) = infinidysk_queue::nzb::parse(data) {
        for file in &nzb.files {
            let _ = file.name();
            let _ = file.bytes();
            for segment in &file.segments {
                let _ = (&segment.id, segment.bytes, segment.number);
            }
        }
        let _ = nzb.meta("password").count();
    }
});
