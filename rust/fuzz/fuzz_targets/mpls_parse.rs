#![no_main]

use std::collections::HashMap;

use infinidysk_core::mpls::{Playlist, episodes, main_title, parse};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some(items) = parse(data) else { return };
    let clips: HashMap<String, u64> = items.iter().map(|i| (i.clip.clone(), 1)).collect();
    let playlists = [Playlist { number: 0, items }];
    let _ = main_title(&playlists, &clips);
    let _ = episodes(&playlists, &clips);
});
