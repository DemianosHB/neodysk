//! Rewrites a filled gap in a Matroska file into `Void` elements that end on the next valid
//! element, so a strict demuxer skips the damage instead of stopping at a zero byte (#1373).
//! A pure planner: it does no I/O and only ever replaces the gap's own bytes.

use std::ops::Range;

use crate::matroska::{BLOCK, BLOCK_GROUP, CLUSTER, SIMPLE_BLOCK, UNKNOWN, read_element};

const VOID: u8 = 0xEC;
const TIMESTAMP: u64 = 0xE7;
const CRC32: u64 = 0xBF;

/// Where in the element tree the rewrite stands.
#[derive(Clone, Copy)]
enum Level {
    /// Between clusters.
    Segment,
    /// Inside a cluster, which ends at the offset if it declares one.
    Cluster(Option<usize>),
}

/// Where the last `Cluster` of `buf` starts: the place a plan's `before` can begin.
#[must_use]
pub fn last_cluster(buf: &[u8]) -> Option<usize> {
    (0..buf.len()).rev().find(|&at| is_cluster(buf, at))
}

/// The replacement for a gap of `gap` bytes. `before` starts at a `Cluster` id and ends where
/// the gap starts; `after` starts where it ends. `None` when no safe rewrite exists: the
/// header of an element is cut by the gap's start (those bytes may already be with the
/// player), there is not room for a `Void` header, or no valid element follows.
///
/// All offsets inside are relative to the start of `before`.
#[must_use]
pub fn plan(before: &[u8], gap: usize, after: &[u8]) -> Option<Vec<u8>> {
    let start = before.len();
    let stop = start.checked_add(gap)?;
    let walked = walk(before)?;
    let mut out = vec![0; gap];
    // The element the gap starts in keeps its declared size.
    if walked.from >= stop {
        return Some(out);
    }
    let mut cursor = walked.from;
    let mut level = walked.level;
    let mut group = walked.group;
    // Parents ending inside the gap are closed first, the inner one before the outer one.
    if let Some(end) = group.filter(|end| *end <= stop) {
        if end > cursor {
            void(&mut out, start, cursor..end)?;
            cursor = end;
        }
        group = None;
    }
    if let Level::Cluster(Some(end)) = level
        && end <= stop
    {
        if end > cursor {
            void(&mut out, start, cursor..end)?;
            cursor = end;
        }
        level = Level::Segment;
    }
    if cursor == stop {
        return Some(out);
    }
    let resume = match group {
        Some(end) => end,
        None => resync(after, stop, level)?,
    };
    void(&mut out, start, cursor..resume)?;
    Some(out)
}

struct Walked {
    /// Where the rewrite may start: the gap's start, or the end of the element it cuts.
    from: usize,
    level: Level,
    /// End of an open `BlockGroup`.
    group: Option<usize>,
}

/// Follows the element chain from the cluster at the start of `before` to its end.
fn walk(before: &[u8]) -> Option<Walked> {
    let stop = before.len();
    let (id, size, header) = read_element(before, 0)?;
    if id != CLUSTER {
        return None;
    }
    let mut level = Level::Cluster(end_of(header, size)?);
    let mut group = None;
    let mut pos = header;
    while pos < stop {
        if matches!(level, Level::Cluster(Some(end)) if pos >= end) {
            level = Level::Segment;
        }
        group = group.filter(|end| pos < *end);
        let (id, size, header) = read_element(before, pos)?;
        if id == CLUSTER {
            level = Level::Cluster(end_of(pos + header, size)?);
            pos += header;
            continue;
        }
        let end = end_of(pos + header, size)??;
        if id == BLOCK_GROUP && end > stop {
            group = Some(end);
            pos += header;
        } else {
            pos = end;
        }
    }
    let from = pos.max(stop);
    if matches!(level, Level::Cluster(Some(end)) if from >= end) && from > stop {
        level = Level::Segment;
    }
    Some(Walked {
        from,
        level,
        group: group.filter(|end| from < *end),
    })
}

/// The end of a payload of `size` at `at`: `Some(None)` for an unknown size, `None` when it
/// does not fit this machine's offsets.
#[expect(
    clippy::option_option,
    reason = "unknown size and overflow are not the same"
)]
fn end_of(at: usize, size: u64) -> Option<Option<usize>> {
    if size == UNKNOWN {
        return Some(None);
    }
    Some(Some(at.checked_add(usize::try_from(size).ok()?)?))
}

/// The first offset from `stop` on where a valid element of this `level` starts.
fn resync(after: &[u8], stop: usize, level: Level) -> Option<usize> {
    let declared = match level {
        Level::Cluster(end) => end,
        Level::Segment => None,
    };
    for at in 0..=after.len() {
        let offset = stop + at;
        // A declared end is a boundary by itself.
        if declared == Some(offset) {
            return Some(offset);
        }
        let found = match level {
            // A cluster before the declared end is video data that looks like one.
            Level::Cluster(Some(_)) => is_block(after, at, declared.map(|end| end - stop)),
            Level::Cluster(None) => is_block(after, at, None) || is_cluster(after, at),
            Level::Segment => is_cluster(after, at),
        };
        if found {
            return Some(offset);
        }
    }
    None
}

/// A four-byte id alone is no proof: the first child has to be a cluster's.
fn is_cluster(buf: &[u8], at: usize) -> bool {
    // Checked first: the backward search asks at every byte.
    buf.get(at) == Some(&0x1F)
        && read_element(buf, at).is_some_and(|(id, _, header)| {
            id == CLUSTER
                && read_element(buf, at + header).is_some_and(|(child, size, _)| {
                    (child == TIMESTAMP && (1..=8).contains(&size)) || (child == CRC32 && size == 4)
                })
        })
}

/// A block whose header parses and that is followed by another element (or the cluster's
/// declared `end`).
fn is_block(buf: &[u8], at: usize, end: Option<usize>) -> bool {
    let Some(next) = block_end(buf, at) else {
        return false;
    };
    end.map_or_else(
        || block_end(buf, next).is_some() || is_cluster(buf, next),
        |end| next == end || (next < end && block_end(buf, next).is_some()),
    )
}

/// Where the `SimpleBlock` or `BlockGroup` at `at` ends, if its header is a plausible one.
fn block_end(buf: &[u8], at: usize) -> Option<usize> {
    let (id, size, header) = read_element(buf, at)?;
    let end = end_of(at.checked_add(header)?, size)??;
    let payload = match id {
        SIMPLE_BLOCK => at + header,
        BLOCK_GROUP => {
            let (child, _, child_header) = read_element(buf, at + header)?;
            (child == BLOCK).then_some(at + header + child_header)?
        }
        _ => return None,
    };
    // A track number of one byte, two bytes of time and the flags.
    let track = *buf.get(payload)?;
    (size >= 4 && (0x81..0xFF).contains(&track)).then_some(end)
}

/// Writes the header of a `Void` covering `range`; its payload may run past the gap, its
/// header may not.
fn void(out: &mut [u8], start: usize, range: Range<usize>) -> Option<()> {
    let total = range.end.checked_sub(range.start)? as u64;
    let at = range.start - start;
    for width in 1..=8_u32 {
        let payload = total.checked_sub(1 + u64::from(width))?;
        if payload < (1 << (7 * width)) - 1 {
            let bytes = (payload | 1 << (7 * width)).to_be_bytes();
            let header = out.get_mut(at..at + 1 + width as usize)?;
            header[0] = VOID;
            header[1..].copy_from_slice(&bytes[8 - width as usize..]);
            return Some(());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::plan;

    const CLUSTER: &[u8] = &[0x1F, 0x43, 0xB6, 0x75];

    fn size(n: usize) -> Vec<u8> {
        // Two bytes are enough for every test element.
        let n = u16::try_from(n).unwrap();
        (n | 0x4000).to_be_bytes().to_vec()
    }

    fn el(id: &[u8], payload: &[u8]) -> Vec<u8> {
        [id, &size(payload.len()), payload].concat()
    }

    fn timestamp() -> Vec<u8> {
        el(&[0xE7], &[1])
    }

    fn block(len: usize) -> Vec<u8> {
        let mut payload = vec![0x81, 0, 0, 0x80];
        payload.resize(4 + len, 0x55);
        el(&[0xA3], &payload)
    }

    fn group(len: usize) -> Vec<u8> {
        let mut inner = vec![0x81, 0, 0, 0];
        inner.resize(4 + len, 0x55);
        el(&[0xA0], &[el(&[0xA1], &inner), el(&[0x9B], &[40])].concat())
    }

    fn cluster(children: &[Vec<u8>]) -> Vec<u8> {
        el(CLUSTER, &children.concat())
    }

    fn unknown_cluster(children: &[Vec<u8>]) -> Vec<u8> {
        [CLUSTER, &[0xFF], &children.concat()].concat()
    }

    /// Walks the element chain as a strict demuxer does; panics where it would stop.
    fn walk(file: &[u8]) {
        let read = |pos: usize| {
            let first = file[pos];
            assert_ne!(first, 0, "no element id at {pos}");
            let id_len = first.leading_zeros() as usize + 1;
            let first = file[pos + id_len];
            assert_ne!(first, 0, "no element size at {pos}");
            let len = first.leading_zeros() as usize + 1;
            let mut value = u64::from(first) & (0xFF >> len);
            for b in &file[pos + id_len + 1..pos + id_len + len] {
                value = value << 8 | u64::from(*b);
            }
            let unknown = value == (1 << (7 * len)) - 1;
            (
                &file[pos..pos + id_len],
                (!unknown).then(|| usize::try_from(value).unwrap()),
                id_len + len,
            )
        };
        let mut pos = 0;
        let mut parents: Vec<usize> = Vec::new();
        while pos < file.len() {
            while parents.last() == Some(&pos) {
                parents.pop();
            }
            let (id, len, header) = read(pos);
            let end = len.map(|len| pos + header + len);
            if let (Some(end), Some(parent)) = (end, parents.last()) {
                assert!(end <= *parent, "element at {pos} crosses its parent");
            }
            if id == CLUSTER || id == [0xA0] {
                parents.extend(end);
                pos += header;
            } else {
                assert!(
                    [&[0xE7][..], &[0xA3], &[0xA1], &[0x9B], &[0xEC]].contains(&id),
                    "unknown element {id:?} at {pos}"
                );
                pos = end.unwrap();
            }
        }
        assert_eq!(pos, file.len(), "the chain overruns the file");
    }

    /// `file` with the gap planned; `None` when the planner gave up.
    fn patched(file: &[u8], at: usize, gap: usize) -> Option<Vec<u8>> {
        let planned = plan(&file[..at], gap, &file[at + gap..])?;
        assert_eq!(planned.len(), gap, "gap {at}+{gap}");
        let mut out = file.to_vec();
        out[at..at + gap].copy_from_slice(&planned);
        Some(out)
    }

    fn two_clusters(known: bool) -> Vec<u8> {
        let first = [timestamp(), block(40), group(30), block(20), block(50)];
        // Longer than any tested gap, so one cluster header always survives behind it.
        let second = [timestamp(), block(60), block(60)];
        let build = if known { cluster } else { unknown_cluster };
        [build(&first), build(&second), build(&second)].concat()
    }

    /// Whether the gap's start cuts an element's header.
    fn header_cut(file: &[u8], at: usize) -> bool {
        let mut pos = 0;
        while pos < at {
            let cluster = file[pos..].starts_with(CLUSTER);
            let head = match (cluster, cluster && file[pos + 4] == 0xFF) {
                (true, true) => 5,
                (true, false) => 6,
                _ => 3,
            };
            if at > pos && at < pos + head {
                return true;
            }
            pos += if cluster || file[pos] == 0xA0 {
                head
            } else {
                head + usize::from(u16::from_be_bytes([file[pos + 1], file[pos + 2]]) & 0x3FFF)
            };
        }
        false
    }

    #[test]
    fn every_planned_gap_leaves_a_chain_that_reaches_the_end() {
        for known in [true, false] {
            let file = two_clusters(known);
            walk(&file);
            let first_child = if known { 6 } else { 5 };
            let (mut planned, mut tried) = (0, 0);
            let first = file.windows(4).skip(1).position(|w| w == CLUSTER).unwrap() + 1;
            for at in first_child..first {
                for gap in 1..90 {
                    if header_cut(&file, at) {
                        assert_eq!(patched(&file, at, gap), None, "gap {at}+{gap}");
                        continue;
                    }
                    tried += 1;
                    if let Some(out) = patched(&file, at, gap) {
                        planned += 1;
                        walk(&out);
                    }
                }
            }
            // Only a byte or two too few for a `Void` header may be left unplanned.
            assert!(
                planned * 10 >= tried * 9,
                "{planned} of {tried}, known {known}"
            );
        }
    }

    #[test]
    fn a_gap_inside_one_block_stays_zeros() {
        let file = cluster(&[timestamp(), block(100), block(10)]);
        let at = 6 + 4 + 3 + 20;
        assert_eq!(plan(&file[..at], 10, &file[at + 10..]), Some(vec![0; 10]));
    }

    #[test]
    fn void_sizes_add_up_exactly() {
        for len in [2, 3, 127, 128, 129, 300] {
            let file = cluster(&[timestamp(), vec![0; len], block(10), block(10)]);
            let at = 6 + 4;
            let out = patched(&file, at, len).expect("planned");
            assert_eq!(out[at], 0xEC, "{len}");
            walk(&out);
        }
        let file = cluster(&[timestamp(), vec![0; 1], block(10), block(10)]);
        assert_eq!(patched(&file, 6 + 4, 1), None);
    }

    #[test]
    fn a_cluster_id_inside_a_payload_is_not_taken_for_a_cluster() {
        let mut big = vec![0x81, 0, 0, 0x80];
        big.extend_from_slice(&[0x55; 30]);
        big.extend_from_slice(CLUSTER);
        big.extend_from_slice(&[0x55; 30]);
        let file = unknown_cluster(&[timestamp(), el(&[0xA3], &big), block(10), block(10)]);
        // The gap takes the block's header, so the resync has to pass over its payload.
        let at = 5 + 4;
        let out = patched(&file, at, 12).expect("planned");
        walk(&out);
    }

    #[test]
    fn the_last_cluster_is_found_by_its_first_child_not_by_its_id() {
        let file = cluster(&[timestamp(), block(10)]);
        let mut fake = file;
        fake.extend_from_slice(CLUSTER);
        fake.extend_from_slice(&[0x55; 8]);
        assert_eq!(super::last_cluster(&fake), Some(0));
        assert_eq!(super::last_cluster(&[0; 40]), None);
    }

    #[test]
    fn nothing_is_planned_without_a_cluster_or_a_way_back() {
        assert_eq!(plan(&[0; 20], 10, &[0; 20]), None);
        let file = unknown_cluster(&[timestamp(), block(30)]);
        assert_eq!(plan(&file[..9], 20, &[0x55; 40]), None);
    }
}
