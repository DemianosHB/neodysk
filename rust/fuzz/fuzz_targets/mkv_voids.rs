#![no_main]

//! The Matroska gap planner reads damaged files: it must never panic, and a plan is
//! exactly as long as its gap.

use infinidysk_core::mkv_voids;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: (Vec<u8>, u16, Vec<u8>)| {
    let (before, gap, after) = input;
    let gap = usize::from(gap);
    let from = mkv_voids::last_cluster(&before).unwrap_or(0);
    if let Some(planned) = mkv_voids::plan(&before[from..], gap, &after) {
        assert_eq!(planned.len(), gap);
    }
});
