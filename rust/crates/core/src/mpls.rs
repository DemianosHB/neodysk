//! Blu-ray playlists (`BDMV/PLAYLIST/*.mpls`) and the choice of a disc's main title.

use std::collections::{HashMap, HashSet};
use std::hash::BuildHasher;

/// The largest playlist read; real ones are a few KB.
pub const MAX_BYTES: u64 = 256 * 1024;
/// The most play items one playlist may list.
const MAX_ITEMS: u16 = 999;
/// Ticks per second of a play item's in and out times.
const TICKS: u64 = 45_000;
/// Shorter playlists are menus, trailers and extras.
const MIN_TITLE: u64 = 600 * TICKS;

/// One clip a playlist plays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayItem {
    /// The five digits of `STREAM/<clip>.m2ts`.
    pub clip: String,
    pub in_time: u32,
    pub out_time: u32,
}

/// One playlist file of a disc.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Playlist {
    /// The number in its file name.
    pub number: u32,
    pub items: Vec<PlayItem>,
}

impl Playlist {
    fn ticks(&self) -> u64 {
        self.items
            .iter()
            .map(|i| u64::from(i.out_time.saturating_sub(i.in_time)))
            .sum()
    }
}

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    let bytes = data.get(at..at.checked_add(2)?)?;
    Some(u16::from_be_bytes(bytes.try_into().ok()?))
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes(bytes.try_into().ok()?))
}

/// The play items of one `.mpls` file; `None` when it is not a complete, sane playlist.
#[must_use]
pub fn parse(data: &[u8]) -> Option<Vec<PlayItem>> {
    if data.len() as u64 > MAX_BYTES || data.get(..4)? != b"MPLS" {
        return None;
    }
    let list = usize::try_from(u32_at(data, 8)?).ok()?;
    // Length (4) and reserved (2), then the item count and the sub path count.
    let count = u16_at(data, list.checked_add(6)?)?;
    if count > MAX_ITEMS {
        return None;
    }
    let mut at = list.checked_add(10)?;
    let mut items = Vec::new();
    for _ in 0..count {
        let length = usize::from(u16_at(data, at)?);
        let body = data.get(at.checked_add(2)?..at.checked_add(2)?.checked_add(length)?)?;
        let clip = body.get(..5).filter(|c| c.iter().all(u8::is_ascii_digit))?;
        items.push(PlayItem {
            clip: String::from_utf8_lossy(clip).into_owned(),
            in_time: u32_at(body, 12)?,
            out_time: u32_at(body, 16)?,
        });
        at = at.checked_add(2)?.checked_add(length)?;
    }
    Some(items)
}

/// Whether each item's clip starts at the time the one before ends. Only then do the
/// joined clips have one timeline; with timestamps that start over, players cannot seek
/// past the first clip.
#[must_use]
pub fn seamless(items: &[PlayItem]) -> bool {
    items
        .windows(2)
        .all(|w| u64::from(w[1].in_time.abs_diff(w[0].out_time)) <= TICKS)
}

/// Playlists worth playing: every clip exists, none repeats, at least ten minutes.
fn titles<'a, S: BuildHasher>(
    playlists: &'a [Playlist],
    clips: &HashMap<String, u64, S>,
) -> impl Iterator<Item = (&'a Playlist, u64)> {
    playlists.iter().filter_map(|p| {
        let mut seen = HashSet::new();
        let mut size = 0u64;
        for item in &p.items {
            let bytes = clips.get(&item.clip)?;
            if !seen.insert(&item.clip) {
                return None;
            }
            size = size.saturating_add(*bytes);
        }
        (p.ticks() >= MIN_TITLE).then_some((p, size))
    })
}

/// The longest title; on a tie the one with the larger clips, then the lower number.
/// `clips` maps each clip on the disc to its size.
#[must_use]
pub fn main_title<'a, S: BuildHasher>(
    playlists: &'a [Playlist],
    clips: &HashMap<String, u64, S>,
) -> Option<&'a Playlist> {
    titles(playlists, clips)
        .max_by_key(|(p, size)| (p.ticks(), *size, std::cmp::Reverse(p.number)))
        .map(|(p, _)| p)
}

/// The episodes of a series disc in playlist order: titles of similar length that share no
/// clip. A longer "play all" list of them is left out. Empty with fewer than two.
#[must_use]
pub fn episodes<'a, S: BuildHasher>(
    playlists: &'a [Playlist],
    clips: &HashMap<String, u64, S>,
) -> Vec<&'a Playlist> {
    let mut sorted: Vec<&Playlist> = titles(playlists, clips).map(|(p, _)| p).collect();
    sorted.sort_by_key(|p| p.number);
    let mut best: Vec<&Playlist> = Vec::new();
    for reference in &sorted {
        let length = reference.ticks();
        let mut used = HashSet::new();
        let group: Vec<&Playlist> = sorted
            .iter()
            .copied()
            // Within a fifth of the reference's length.
            .filter(|p| p.ticks().abs_diff(length) * 5 <= length)
            .filter(|p| {
                let free = p.items.iter().all(|i| !used.contains(&i.clip));
                if free {
                    used.extend(p.items.iter().map(|i| i.clip.clone()));
                }
                free
            })
            .collect();
        let total = |g: &[&Playlist]| g.iter().map(|p| p.ticks()).sum::<u64>();
        if group.len() >= 2 && total(&group) > total(&best) {
            best = group;
        }
    }
    best
}

/// The most play items of all playlists together that [`series`] compares; the work grows
/// with playlists times items.
const MAX_SERIES_ITEMS: usize = 10_000;

/// The titles of a series disc, in episode order: the [`episodes`], or the main title
/// alone. `None` when numbering them could start the wrong one: another title is long
/// enough to be an episode too, or one misses a clip.
#[must_use]
pub fn series<'a, S: BuildHasher>(
    playlists: &'a [Playlist],
    clips: &HashMap<String, u64, S>,
) -> Option<Vec<&'a Playlist>> {
    let missing = |p: &Playlist| p.items.iter().any(|i| !clips.contains_key(&i.clip));
    if playlists.iter().map(|p| p.items.len()).sum::<usize>() > MAX_SERIES_ITEMS
        || playlists
            .iter()
            .any(|p| p.ticks() >= MIN_TITLE && missing(p))
    {
        return None;
    }
    let mut found = episodes(playlists, clips);
    if found.is_empty() {
        found.extend(main_title(playlists, clips));
    }
    let shortest = found.iter().map(|p| p.ticks()).min()?;
    let used: HashSet<&String> = found
        .iter()
        .flat_map(|p| p.items.iter().map(|i| &i.clip))
        .collect();
    let rival = titles(playlists, clips).any(|(p, _)| {
        p.ticks().saturating_mul(2) >= shortest && p.items.iter().all(|i| !used.contains(&i.clip))
    });
    (!rival).then_some(found)
}

/// A playlist file of `items` (clip number, seconds) on one timeline, for tests.
#[doc(hidden)]
#[must_use]
pub fn generate(items: &[(u32, u32)]) -> Vec<u8> {
    let mut start = 0;
    let times: Vec<(u32, u32, u32)> = items
        .iter()
        .map(|&(clip, seconds)| {
            let from = start;
            start = from + seconds;
            (clip, from, start)
        })
        .collect();
    generate_at(&times)
}

/// [`generate`] with each item's in and out time in seconds.
#[doc(hidden)]
#[must_use]
pub fn generate_at(items: &[(u32, u32, u32)]) -> Vec<u8> {
    let mut list = Vec::new();
    list.extend_from_slice(&[0; 2]);
    list.extend_from_slice(&u16::try_from(items.len()).unwrap_or(0).to_be_bytes());
    list.extend_from_slice(&[0; 2]);
    for &(clip, from, to) in items {
        let mut body = format!("{clip:05}M2TS").into_bytes();
        body.extend_from_slice(&[0, 0, 0]);
        body.extend_from_slice(&(from.saturating_mul(45_000)).to_be_bytes());
        body.extend_from_slice(&(to.saturating_mul(45_000)).to_be_bytes());
        list.extend_from_slice(&u16::try_from(body.len()).unwrap_or(0).to_be_bytes());
        list.extend(body);
    }
    let mut out = b"MPLS0200".to_vec();
    out.extend_from_slice(&16u32.to_be_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&u32::try_from(list.len()).unwrap_or(0).to_be_bytes());
    out.extend(list);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn playlist(number: u32, items: &[(u32, u32)]) -> Playlist {
        Playlist {
            number,
            items: parse(&generate(items)).unwrap(),
        }
    }

    fn clips(sizes: &[(u32, u64)]) -> HashMap<String, u64> {
        sizes.iter().map(|&(n, s)| (format!("{n:05}"), s)).collect()
    }

    #[test]
    fn reads_the_clips_and_times_of_a_playlist() {
        let items = parse(&generate(&[(1, 60), (27, 30)])).unwrap();
        assert_eq!(
            items.iter().map(|i| i.clip.as_str()).collect::<Vec<_>>(),
            ["00001", "00027"]
        );
        assert_eq!(items[0].out_time, 60 * 45_000);
    }

    #[test]
    fn rejects_cut_off_and_oversized_input() {
        let good = generate(&[(1, 60), (2, 60)]);
        for end in 0..good.len() {
            assert_eq!(parse(&good[..end]), None, "cut at {end}");
        }
        assert_eq!(parse(&vec![0; 300 * 1024]), None);
        let mut many = good.clone();
        // The item count sits after the list's length and reserved bytes.
        many[22..24].copy_from_slice(&5000u16.to_be_bytes());
        assert_eq!(parse(&many), None);
        let mut far = good;
        far[8..12].copy_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(parse(&far), None);
    }

    #[test]
    fn a_title_that_could_be_an_episode_leaves_a_series_unnumbered() {
        let clips = clips(&[(1, 1), (2, 1), (3, 1)]);
        let numbers = |lists: &[Playlist]| {
            series(lists, &clips).map(|s| s.iter().map(|p| p.number).collect::<Vec<_>>())
        };
        // Two episodes and a short extra.
        let extra = [
            playlist(1, &[(1, 2700)]),
            playlist(2, &[(2, 2600)]),
            playlist(3, &[(3, 700)]),
        ];
        assert_eq!(numbers(&extra), Some(vec![1, 2]));
        // A third title of half an episode's length, or a double-length one.
        for odd in [1800, 5400] {
            let lists = [
                playlist(1, &[(1, 2700)]),
                playlist(2, &[(2, 2600)]),
                playlist(3, &[(3, odd)]),
            ];
            assert_eq!(numbers(&lists), None, "{odd}");
        }
        assert_eq!(numbers(&extra[..1]), Some(vec![1]));
        // An episode with a clip that is not there would shift every number after it.
        let gap = [
            playlist(1, &[(9, 2700)]),
            playlist(2, &[(1, 2700)]),
            playlist(3, &[(2, 2600)]),
        ];
        assert_eq!(numbers(&gap), None);
        // Too many items in all to compare.
        let huge: Vec<Playlist> = (0..30).map(|n| playlist(n, &[(1, 3); 400])).collect();
        assert_eq!(numbers(&huge), None);
    }

    #[test]
    fn only_clips_on_one_timeline_join() {
        let items = |times| parse(&generate_at(times)).unwrap();
        assert!(seamless(&items(&[(1, 10, 70), (2, 70, 90)])));
        assert!(!seamless(&items(&[(1, 600, 660), (2, 600, 660)])));
        assert!(seamless(&items(&[(1, 600, 660)])));
    }

    #[test]
    fn the_main_title_is_the_longest_real_one() {
        let clips = clips(&[(1, 900), (2, 100), (3, 100), (4, 50)]);
        let lists = [
            // A menu, a decoy that loops one clip, and one with a clip that is not there.
            playlist(1, &[(4, 120)]),
            playlist(2, &[(2, 4000), (2, 4000)]),
            playlist(3, &[(9, 9000)]),
            playlist(4, &[(2, 700), (3, 700)]),
            playlist(5, &[(1, 5000)]),
        ];
        assert_eq!(main_title(&lists, &clips).unwrap().number, 5);
        // Same length: the larger clips win, then the lower number.
        let tie = [
            playlist(7, &[(2, 700)]),
            playlist(8, &[(1, 700)]),
            playlist(9, &[(1, 700)]),
        ];
        assert_eq!(main_title(&tie, &clips).unwrap().number, 8);
        assert_eq!(main_title(&lists[..2], &clips), None);
    }

    #[test]
    fn a_series_disc_lists_its_episodes_without_the_play_all_list() {
        let clips = clips(&[(1, 1), (2, 1), (3, 1), (4, 1)]);
        let lists = [
            playlist(0, &[(1, 2600), (2, 2500), (3, 2550)]),
            playlist(1, &[(1, 2600)]),
            playlist(2, &[(2, 2500)]),
            playlist(3, &[(3, 2550)]),
            playlist(4, &[(4, 900)]),
        ];
        let numbers: Vec<u32> = episodes(&lists, &clips).iter().map(|p| p.number).collect();
        assert_eq!(numbers, [1, 2, 3]);
        assert_eq!(episodes(&lists[..2], &clips), [] as [&Playlist; 0]);
    }
}
