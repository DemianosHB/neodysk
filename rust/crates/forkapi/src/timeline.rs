//! Byte offset ↔ playback time of a video file, from its own seek index (#742).
//!
//! A mid-stream failover can swap a stream onto another encode of the same title. Its
//! byte offsets mean nothing in the new file, so the position is mapped through time: the
//! old file's seek index turns the byte offset into a timestamp, and the new file's turns
//! the timestamp into the offset of the keyframe at or before it.
//!
//! Matroska is read through its `Cues` (both directions); MP4 through its `moov` sample
//! tables (offset → time only). Only Matroska is a valid target: a Matroska cluster is
//! self-contained, so a player that already holds the tracks can continue at a cluster
//! boundary, while MP4 sample data without its `moov` is not decodable.

use std::io::{self, SeekFrom};

use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncSeek, AsyncSeekExt as _};

/// Most seek points one index keeps; a longer one is thinned evenly.
const MAX_POINTS: usize = 16_384;
/// Most bytes of `Cues` or `moov` read to build an index.
const MAX_INDEX_BYTES: u64 = 8_000_000;
/// How far past the last seek point of the target a timestamp may lie: a file's last
/// cluster starts before its end, but not minutes before it.
const END_SLACK_MS: u64 = 120_000;

const ID_EBML: u32 = 0x1A45_DFA3;
const ID_SEGMENT: u32 = 0x1853_8067;
const ID_SEEK_HEAD: u32 = 0x114D_9B74;
const ID_SEEK: u32 = 0x4DBB;
const ID_SEEK_ID: u32 = 0x53AB;
const ID_SEEK_POSITION: u32 = 0x53AC;
const ID_INFO: u32 = 0x1549_A966;
const ID_TIMESTAMP_SCALE: u32 = 0x2A_D7B1;
const ID_DURATION: u32 = 0x4489;
const ID_CUES: u32 = 0x1C53_BB6B;
const ID_CUE_POINT: u32 = 0xBB;
const ID_CUE_TIME: u32 = 0xB3;
const ID_CUE_TRACK_POSITIONS: u32 = 0xB7;
const ID_CUE_CLUSTER_POSITION: u32 = 0xF1;
const ID_CLUSTER: u32 = 0x1F43_B675;

/// The seek points of one file: `(milliseconds, byte offset)`, ascending in both.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SeekIndex {
    points: Vec<(u64, u64)>,
    size: u64,
    /// Whether a response may start at a seek point's offset and still be decodable by a
    /// player that holds the file's headers (Matroska clusters).
    resumable: bool,
}

impl SeekIndex {
    pub(crate) fn new(mut points: Vec<(u64, u64)>, size: u64, resumable: bool) -> Option<Self> {
        points.retain(|&(_, offset)| offset < size);
        points.sort_unstable();
        // Both coordinates must grow, or neither direction of the lookup is a function.
        points.dedup_by(|b, a| b.1 <= a.1 || b.0 < a.0);
        if points.is_empty() {
            return None;
        }
        if points.len() > MAX_POINTS {
            let step = points.len().div_ceil(MAX_POINTS);
            points = points.into_iter().step_by(step).collect();
        }
        Some(Self {
            points,
            size,
            resumable,
        })
    }

    /// The length of the file the index was built for.
    pub(crate) const fn size(&self) -> u64 {
        self.size
    }

    /// The playback time at `offset`, in milliseconds; interpolated between the two seek
    /// points around it.
    pub(crate) fn time_at(&self, offset: u64) -> u64 {
        let next = self.points.partition_point(|&(_, o)| o <= offset);
        let Some(&(t0, o0)) = next.checked_sub(1).and_then(|i| self.points.get(i)) else {
            return 0;
        };
        let Some(&(t1, o1)) = self.points.get(next) else {
            return t0;
        };
        let span = u128::from(o1 - o0).max(1);
        let into = u128::from(offset - o0);
        t0 + u64::try_from(u128::from(t1 - t0) * into / span).unwrap_or(0)
    }

    /// The offset of the seek point at or before `ms`; the first one for a time before it.
    fn offset_at(&self, ms: u64) -> Option<u64> {
        let next = self.points.partition_point(|&(t, _)| t <= ms);
        let point = self.points.get(next.saturating_sub(1))?;
        Some(point.1)
    }

    /// The offset in `self` that continues playback from byte `offset` of `from`. `None`
    /// when `self` cannot be resumed mid-file, or when the time lies beyond its end.
    pub(crate) fn map_from(&self, from: &Self, offset: u64) -> Option<u64> {
        if !self.resumable {
            return None;
        }
        let ms = from.time_at(offset.min(from.size));
        let last = self.points.last()?.0;
        if ms > last.saturating_add(END_SLACK_MS) {
            return None;
        }
        self.offset_at(ms)
    }
}

/// Builds the seek index of the `size`-byte file `source` reads, or `None` when its
/// container is unknown, has no index or the index is out of bounds.
pub(crate) async fn build<R>(source: &mut R, size: u64) -> io::Result<Option<SeekIndex>>
where
    R: AsyncRead + AsyncSeek + Unpin,
{
    let head = read_at(source, 0, 12.min(size)).await?;
    if head.len() >= 4 && head[..4] == ID_EBML.to_be_bytes() {
        return matroska(source, size).await;
    }
    if head.len() >= 8 && matches!(&head[4..8], b"ftyp" | b"moov" | b"free" | b"mdat" | b"wide") {
        return mp4(source, size).await;
    }
    Ok(None)
}

async fn read_at<R>(source: &mut R, offset: u64, len: u64) -> io::Result<Vec<u8>>
where
    R: AsyncRead + AsyncSeek + Unpin,
{
    source.seek(SeekFrom::Start(offset)).await?;
    let mut bytes = Vec::new();
    source.take(len).read_to_end(&mut bytes).await?;
    Ok(bytes)
}

// --- Matroska ---

/// An EBML element id with its marker bits, and the bytes it took.
fn ebml_id(bytes: &[u8]) -> Option<(u32, usize)> {
    let first = *bytes.first()?;
    let len = usize::try_from(first.leading_zeros()).ok()? + 1;
    if len > 4 {
        return None;
    }
    let raw = bytes.get(..len)?;
    Some((raw.iter().fold(0, |id, &b| (id << 8) | u32::from(b)), len))
}

/// An EBML data size, `None` for the reserved "unknown" value, and the bytes it took.
fn ebml_size(bytes: &[u8]) -> Option<(Option<u64>, usize)> {
    let first = *bytes.first()?;
    let len = usize::try_from(first.leading_zeros()).ok()? + 1;
    if len > 8 {
        return None;
    }
    let raw = bytes.get(..len)?;
    let mut value = u64::from(first) & (0xFF >> len);
    for &b in &raw[1..] {
        value = (value << 8) | u64::from(b);
    }
    let unknown = (1_u64 << (7 * len)) - 1;
    Some(((value != unknown).then_some(value), len))
}

/// Walks the elements of `bytes`, handing each `(id, payload)` to `f`.
fn elements(bytes: &[u8], mut f: impl FnMut(u32, &[u8])) {
    let mut at = 0;
    while at < bytes.len() {
        let Some((id, id_len)) = ebml_id(&bytes[at..]) else {
            return;
        };
        let Some((Some(size), size_len)) = ebml_size(&bytes[at + id_len..]) else {
            return;
        };
        let start = at + id_len + size_len;
        let Some(end) = usize::try_from(size)
            .ok()
            .and_then(|size| start.checked_add(size))
            .filter(|&end| end <= bytes.len())
        else {
            return;
        };
        f(id, &bytes[start..end]);
        at = end;
    }
}

fn uint(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0, |v, &b| (v << 8) | u64::from(b))
}

/// The head of the first element at `offset`: its id, payload size and header length.
async fn element_head<R>(
    source: &mut R,
    offset: u64,
    size: u64,
) -> io::Result<Option<(u32, Option<u64>, u64)>>
where
    R: AsyncRead + AsyncSeek + Unpin,
{
    let head = read_at(source, offset, 12.min(size.saturating_sub(offset))).await?;
    let Some((id, id_len)) = ebml_id(&head) else {
        return Ok(None);
    };
    let Some((payload, size_len)) = ebml_size(&head[id_len..]) else {
        return Ok(None);
    };
    Ok(Some((id, payload, (id_len + size_len) as u64)))
}

async fn matroska<R>(source: &mut R, size: u64) -> io::Result<Option<SeekIndex>>
where
    R: AsyncRead + AsyncSeek + Unpin,
{
    // The EBML header, then the Segment whose offsets everything else is relative to.
    let Some((_, Some(header), header_len)) = element_head(source, 0, size).await? else {
        return Ok(None);
    };
    let segment_at = header_len + header;
    let Some((ID_SEGMENT, _, segment_header)) = element_head(source, segment_at, size).await?
    else {
        return Ok(None);
    };
    let base = segment_at + segment_header;

    // Walk the top-level elements up to the first cluster: the SeekHead names the Cues,
    // Info carries the timestamp scale.
    let mut cues_at = None;
    let mut scale = 1_000_000_u64;
    let mut at = base;
    while at < size {
        let Some((id, Some(payload), head_len)) = element_head(source, at, size).await? else {
            break;
        };
        match id {
            ID_CLUSTER => break,
            ID_SEEK_HEAD | ID_INFO if payload <= MAX_INDEX_BYTES => {
                let body = read_at(source, at + head_len, payload).await?;
                if id == ID_INFO {
                    elements(&body, |id, data| {
                        if id == ID_TIMESTAMP_SCALE && !data.is_empty() {
                            scale = uint(data).max(1);
                        }
                    });
                } else {
                    elements(&body, |id, seek| {
                        if id != ID_SEEK {
                            return;
                        }
                        let (mut target, mut position) = (None, None);
                        elements(seek, |id, data| match id {
                            ID_SEEK_ID => target = Some(uint(data)),
                            ID_SEEK_POSITION => position = Some(uint(data)),
                            _ => {}
                        });
                        if target == Some(u64::from(ID_CUES)) {
                            cues_at = position;
                        }
                    });
                }
            }
            ID_CUES => cues_at = Some(at - base),
            _ => {}
        }
        at += head_len + payload;
    }
    let Some(cues_at) = cues_at.map(|rel| base + rel) else {
        return Ok(None);
    };
    let Some((ID_CUES, Some(payload), head_len)) = element_head(source, cues_at, size).await?
    else {
        return Ok(None);
    };
    if payload > MAX_INDEX_BYTES {
        return Ok(None);
    }
    let body = read_at(source, cues_at + head_len, payload).await?;
    let mut points = Vec::new();
    elements(&body, |id, point| {
        if id != ID_CUE_POINT {
            return;
        }
        let (mut time, mut cluster) = (None, None);
        elements(point, |id, data| match id {
            ID_CUE_TIME => time = Some(uint(data)),
            ID_CUE_TRACK_POSITIONS if cluster.is_none() => {
                elements(data, |id, data| {
                    if id == ID_CUE_CLUSTER_POSITION {
                        cluster = Some(uint(data));
                    }
                });
            }
            _ => {}
        });
        if let (Some(time), Some(cluster)) = (time, cluster) {
            let ms =
                u64::try_from(u128::from(time) * u128::from(scale) / 1_000_000).unwrap_or(u64::MAX);
            points.push((ms, base.saturating_add(cluster)));
        }
    });
    Ok(SeekIndex::new(points, size, true))
}

// --- MP4 ---

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn be64(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

/// The boxes of `bytes`: `(type, payload)`.
fn boxes(bytes: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 8 <= bytes.len() {
        let Some(len) = be32(bytes, at) else { break };
        let Ok(kind) = <[u8; 4]>::try_from(&bytes[at + 4..at + 8]) else {
            break;
        };
        let (head, total) = match len {
            0 => (8, bytes.len() - at),
            1 => match be64(bytes, at + 8).and_then(|l| usize::try_from(l).ok()) {
                Some(total) => (16, total),
                None => break,
            },
            _ => (8, len as usize),
        };
        if total < head || at + total > bytes.len() {
            break;
        }
        out.push((kind, &bytes[at + head..at + total]));
        at += total;
    }
    out
}

fn find<'a>(list: &[([u8; 4], &'a [u8])], kind: &[u8]) -> Option<&'a [u8]> {
    list.iter().find(|(k, _)| k[..] == *kind).map(|&(_, b)| b)
}

/// The runtime the container of the `size`-byte file `source` reads states, in
/// milliseconds: Matroska's `Info`, or MP4's `mvhd`.
pub(crate) async fn duration_ms<R>(source: &mut R, size: u64) -> io::Result<Option<u64>>
where
    R: AsyncRead + AsyncSeek + Unpin,
{
    let head = read_at(source, 0, 12.min(size)).await?;
    if head.len() >= 4 && head[..4] == ID_EBML.to_be_bytes() {
        return matroska_duration(source, size).await;
    }
    if head.len() >= 8 && matches!(&head[4..8], b"ftyp" | b"moov" | b"free" | b"mdat" | b"wide") {
        return mp4_duration(source, size).await;
    }
    Ok(None)
}

#[expect(clippy::cast_precision_loss, reason = "a runtime is far below 2^52")]
async fn matroska_duration<R>(source: &mut R, size: u64) -> io::Result<Option<u64>>
where
    R: AsyncRead + AsyncSeek + Unpin,
{
    let Some((_, Some(header), header_len)) = element_head(source, 0, size).await? else {
        return Ok(None);
    };
    let segment_at = header_len + header;
    let Some((ID_SEGMENT, _, segment_header)) = element_head(source, segment_at, size).await?
    else {
        return Ok(None);
    };
    let mut at = segment_at + segment_header;
    while at < size {
        let Some((id, Some(payload), head_len)) = element_head(source, at, size).await? else {
            break;
        };
        match id {
            ID_CLUSTER => break,
            ID_INFO if payload <= MAX_INDEX_BYTES => {
                let body = read_at(source, at + head_len, payload).await?;
                let (mut scale, mut ticks) = (1_000_000_u64, None);
                elements(&body, |id, data| match id {
                    ID_TIMESTAMP_SCALE if !data.is_empty() => scale = uint(data).max(1),
                    ID_DURATION => ticks = float(data),
                    _ => {}
                });
                return Ok(ticks.and_then(|t| millis(t * scale as f64 / 1_000_000.0)));
            }
            _ => {}
        }
        at += head_len + payload;
    }
    Ok(None)
}

/// An EBML float: four or eight bytes, big endian.
fn float(data: &[u8]) -> Option<f64> {
    match data.len() {
        4 => Some(f64::from(f32::from_be_bytes(data.try_into().ok()?))),
        8 => Some(f64::from_be_bytes(data.try_into().ok()?)),
        _ => None,
    }
}

/// A duration in milliseconds, if it is a sensible one.
fn millis(ms: f64) -> Option<u64> {
    let ms = std::time::Duration::try_from_secs_f64(ms / 1000.0)
        .ok()?
        .as_millis();
    u64::try_from(ms)
        .ok()
        .filter(|ms| (1..100_000_000_000).contains(ms))
}

#[expect(clippy::cast_precision_loss, reason = "a runtime is far below 2^52")]
async fn mp4_duration<R>(source: &mut R, size: u64) -> io::Result<Option<u64>>
where
    R: AsyncRead + AsyncSeek + Unpin,
{
    let Some(body) = mp4_moov(source, size).await? else {
        return Ok(None);
    };
    let Some(mvhd) = find(&boxes(&body), b"mvhd") else {
        return Ok(None);
    };
    let read = if mvhd.first() == Some(&1) {
        be32(mvhd, 20).zip(be64(mvhd, 24))
    } else {
        be32(mvhd, 12).zip(be32(mvhd, 16).map(u64::from))
    };
    Ok(read.and_then(|(timescale, duration)| {
        millis(duration as f64 * 1000.0 / f64::from(timescale.max(1)))
    }))
}

async fn mp4<R>(source: &mut R, size: u64) -> io::Result<Option<SeekIndex>>
where
    R: AsyncRead + AsyncSeek + Unpin,
{
    Ok(mp4_moov(source, size)
        .await?
        .and_then(|body| moov(&body, size)))
}

/// The payload of the file's `moov` box.
async fn mp4_moov<R>(source: &mut R, size: u64) -> io::Result<Option<Vec<u8>>>
where
    R: AsyncRead + AsyncSeek + Unpin,
{
    // Top-level boxes: only their headers are read, `mdat` is skipped.
    let mut at = 0;
    while at + 8 <= size {
        let head = read_at(source, at, 16.min(size - at)).await?;
        let Some(len) = be32(&head, 0) else { break };
        let (head_len, total) = match len {
            0 => (8, size - at),
            1 => match be64(&head, 8) {
                Some(total) => (16, total),
                None => break,
            },
            _ => (8, u64::from(len)),
        };
        if total < head_len || at + total > size {
            break;
        }
        if head.get(4..8) == Some(b"moov") {
            if total - head_len > MAX_INDEX_BYTES {
                return Ok(None);
            }
            let body = read_at(source, at + head_len, total - head_len).await?;
            return Ok(Some(body));
        }
        at += total;
    }
    Ok(None)
}

/// The sync samples of the first video track of a `moov` payload.
fn moov(body: &[u8], size: u64) -> Option<SeekIndex> {
    let top = boxes(body);
    for (kind, trak) in &top {
        if kind != b"trak" {
            continue;
        }
        let trak = boxes(trak);
        let mdia = boxes(find(&trak, b"mdia")?);
        let hdlr = find(&mdia, b"hdlr")?;
        if hdlr.get(8..12) != Some(b"vide") {
            continue;
        }
        let mdhd = find(&mdia, b"mdhd")?;
        let timescale = if *mdhd.first()? == 1 {
            be32(mdhd, 20)?
        } else {
            be32(mdhd, 12)?
        };
        let minf = boxes(find(&mdia, b"minf")?);
        let stbl = boxes(find(&minf, b"stbl")?);
        return sync_samples(&stbl, timescale, size);
    }
    None
}

fn sync_samples(stbl: &[([u8; 4], &[u8])], timescale: u32, size: u64) -> Option<SeekIndex> {
    let stts = find(stbl, b"stts")?;
    let stsc = find(stbl, b"stsc")?;
    let stsz = find(stbl, b"stsz")?;
    let (offsets, wide) = match find(stbl, b"co64") {
        Some(co64) => (co64, true),
        None => (find(stbl, b"stco")?, false),
    };
    let stss = find(stbl, b"stss");
    let timescale = u64::from(timescale.max(1));

    // Sample sizes.
    let fixed = be32(stsz, 4)?;
    let count = be32(stsz, 8)? as usize;
    let size_of = |i: usize| -> Option<u64> {
        if fixed != 0 {
            Some(u64::from(fixed))
        } else {
            be32(stsz, 12 + i * 4).map(u64::from)
        }
    };
    if count == 0 || (fixed == 0 && stsz.len() < 12 + count * 4) {
        return None;
    }

    // Decode time of every sample, as run-length (count, delta) pairs.
    let runs = be32(stts, 4)? as usize;
    let mut times = Vec::with_capacity(count);
    let mut time = 0_u64;
    'runs: for r in 0..runs {
        let n = be32(stts, 8 + r * 8)?;
        let delta = u64::from(be32(stts, 12 + r * 8)?);
        for _ in 0..n {
            if times.len() == count {
                break 'runs;
            }
            times.push(time);
            time += delta;
        }
    }
    if times.len() != count {
        return None;
    }

    // Byte offset of every sample: chunk offset plus the sizes before it in the chunk.
    let chunks = be32(offsets, 4)? as usize;
    let chunk_offset = |c: usize| -> Option<u64> {
        if wide {
            be64(offsets, 8 + c * 8)
        } else {
            be32(offsets, 8 + c * 4).map(u64::from)
        }
    };
    let runs = be32(stsc, 4)? as usize;
    let mut sample_offsets = Vec::with_capacity(count);
    for r in 0..runs {
        let first = (be32(stsc, 8 + r * 12)? as usize).checked_sub(1)?;
        let per = be32(stsc, 12 + r * 12)? as usize;
        let last = if r + 1 < runs {
            (be32(stsc, 8 + (r + 1) * 12)? as usize).checked_sub(1)?
        } else {
            chunks
        };
        for c in first..last.min(chunks) {
            let mut at = chunk_offset(c)?;
            for _ in 0..per {
                if sample_offsets.len() == count {
                    break;
                }
                let i = sample_offsets.len();
                sample_offsets.push(at);
                at += size_of(i)?;
            }
        }
    }
    if sample_offsets.len() != count {
        return None;
    }

    let to_ms = |t: u64| u64::try_from(u128::from(t) * 1000 / u128::from(timescale)).ok();
    let mut points = Vec::new();
    match stss {
        Some(stss) => {
            for k in 0..be32(stss, 4)? as usize {
                let i = (be32(stss, 8 + k * 4)? as usize).checked_sub(1)?;
                points.push((to_ms(*times.get(i)?)?, *sample_offsets.get(i)?));
            }
        }
        None => {
            for (&t, &o) in times.iter().zip(&sample_offsets) {
                points.push((to_ms(t)?, o));
            }
        }
    }
    SeekIndex::new(points, size, false)
}

#[cfg(test)]
#[expect(
    clippy::cast_possible_truncation,
    clippy::trivially_copy_pass_by_ref,
    clippy::doc_markdown,
    reason = "synthetic test files are a few hundred bytes"
)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn vint(n: u64) -> Vec<u8> {
        // Always eight bytes: simple, and exercises the long form.
        let mut out = vec![0x01];
        out.extend_from_slice(&n.to_be_bytes()[1..]);
        out
    }

    fn element(id: u32, payload: &[u8]) -> Vec<u8> {
        let mut out: Vec<u8> = id
            .to_be_bytes()
            .into_iter()
            .skip_while(|&b| b == 0)
            .collect();
        out.extend(vint(payload.len() as u64));
        out.extend_from_slice(payload);
        out
    }

    fn be4(n: u64) -> Vec<u8> {
        u32::try_from(n).unwrap().to_be_bytes().to_vec()
    }

    fn be(n: u64) -> Vec<u8> {
        let bytes: Vec<u8> = n
            .to_be_bytes()
            .into_iter()
            .skip_while(|&b| b == 0)
            .collect();
        if bytes.is_empty() { vec![0] } else { bytes }
    }

    /// A Matroska file: header, segment, SeekHead naming the Cues, Info, Cues, then one
    /// filler cluster per cue point of `cues` (`(ms, cluster length)`).
    fn mkv(scale: u64, cues: &[(u64, usize)]) -> (Vec<u8>, Vec<(u64, u64)>) {
        let ebml = element(ID_EBML, &[]);
        let info = element(ID_INFO, &element(ID_TIMESTAMP_SCALE, &be(scale)));
        // Cues are fixed-size entries, so their length is known before positions are.
        let cue_len = |positions: &[u64]| -> Vec<u8> {
            let mut body = Vec::new();
            for (&(ms, _), &pos) in cues.iter().zip(positions) {
                let ticks = ms * 1_000_000 / scale;
                let mut point = element(ID_CUE_TIME, &be4(ticks));
                let mut tp = element(0xF7, &[1]);
                tp.extend(element(ID_CUE_CLUSTER_POSITION, &be4(pos)));
                point.extend(element(ID_CUE_TRACK_POSITIONS, &tp));
                body.extend(element(ID_CUE_POINT, &point));
            }
            element(ID_CUES, &body)
        };
        let seek_head_len = element(
            ID_SEEK_HEAD,
            &element(
                ID_SEEK,
                &[
                    element(ID_SEEK_ID, &be(u64::from(ID_CUES))),
                    element(ID_SEEK_POSITION, &[0, 0, 0, 0]),
                ]
                .concat(),
            ),
        )
        .len();
        let cues_len = cue_len(&vec![0; cues.len()]).len();
        let cues_rel = (seek_head_len + info.len()) as u64;
        let first_cluster = cues_rel + cues_len as u64;
        let mut positions = Vec::new();
        let mut clusters = Vec::new();
        let mut at = first_cluster;
        for &(_, len) in cues {
            positions.push(at);
            clusters.extend(element(ID_CLUSTER, &vec![0; len]));
            at += element(ID_CLUSTER, &vec![0; len]).len() as u64;
        }
        let seek_head = element(
            ID_SEEK_HEAD,
            &element(
                ID_SEEK,
                &[
                    element(ID_SEEK_ID, &be(u64::from(ID_CUES))),
                    element(ID_SEEK_POSITION, &[0, 0, 0, cues_rel as u8]),
                ]
                .concat(),
            ),
        );
        assert_eq!(seek_head.len(), seek_head_len);
        let cues_el = cue_len(&positions);
        assert_eq!(cues_el.len(), cues_len);
        let mut segment = Vec::new();
        segment.extend(seek_head);
        segment.extend(info);
        segment.extend(cues_el);
        segment.extend(clusters);
        let mut file = ebml;
        file.extend(element(ID_SEGMENT, &segment));
        let base = (file.len() - segment.len()) as u64;
        let expected = cues
            .iter()
            .zip(&positions)
            .map(|(&(ms, _), &p)| (ms, base + p))
            .collect();
        (file, expected)
    }

    #[tokio::test]
    async fn the_duration_comes_from_the_matroska_info() {
        let info = element(
            ID_INFO,
            &[
                element(ID_TIMESTAMP_SCALE, &be(1_000_000)),
                element(ID_DURATION, &5_400_000.0_f64.to_be_bytes()),
            ]
            .concat(),
        );
        let mut file = element(ID_EBML, &[]);
        file.extend(element(ID_SEGMENT, &info));
        assert_eq!(duration_of(&file).await, Some(5_400_000));
        // Four-byte floats are as valid.
        let info = element(ID_INFO, &element(ID_DURATION, &90_000.0_f32.to_be_bytes()));
        let mut file = element(ID_EBML, &[]);
        file.extend(element(ID_SEGMENT, &info));
        assert_eq!(duration_of(&file).await, Some(90_000));
    }

    #[tokio::test]
    async fn the_duration_comes_from_the_mp4_movie_header() {
        let mvhd = full(0, &[0, 0, 1000, 7_200_000]);
        let file = [
            mp4_box(b"ftyp", b"isom\0\0\0\0isom"),
            mp4_box(b"moov", &mp4_box(b"mvhd", &mvhd)),
        ]
        .concat();
        assert_eq!(duration_of(&file).await, Some(7_200_000));
        assert_eq!(duration_of(b"not a video file").await, None);
    }

    async fn duration_of(file: &[u8]) -> Option<u64> {
        duration_ms(&mut Cursor::new(file.to_vec()), file.len() as u64)
            .await
            .unwrap()
    }

    async fn index(file: &[u8]) -> Option<SeekIndex> {
        build(&mut Cursor::new(file.to_vec()), file.len() as u64)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_matroska_index_comes_from_its_cues() {
        let (file, expected) = mkv(1_000_000, &[(0, 500), (10_000, 700), (20_000, 300)]);
        let index = index(&file).await.unwrap();
        assert_eq!(index.points, expected);
        assert!(index.resumable);
        assert_eq!(index.size(), file.len() as u64);
    }

    #[tokio::test]
    async fn the_timestamp_scale_turns_cue_ticks_into_milliseconds() {
        // 1 ms is 2 000 ns ticks of 500 µs: ten seconds are 20 000 ticks.
        let (file, expected) = mkv(500_000, &[(0, 100), (10_000, 100)]);
        let index = index(&file).await.unwrap();
        assert_eq!(index.points, expected);
        assert_eq!(index.points[1].0, 10_000);
    }

    #[tokio::test]
    async fn an_offset_maps_to_the_keyframe_at_or_before_the_same_time() {
        let (old, _) = mkv(1_000_000, &[(0, 1000), (10_000, 1000), (20_000, 1000)]);
        let (new, new_points) = mkv(
            1_000_000,
            &[(0, 300), (4_000, 300), (12_000, 300), (24_000, 300)],
        );
        let old = index(&old).await.unwrap();
        let new = index(&new).await.unwrap();
        // The start of the second old cluster is ten seconds in: the new keyframe at four
        // seconds is the last one at or before it.
        let second = old.points[1].1;
        assert_eq!(old.time_at(second), 10_000);
        assert_eq!(new.map_from(&old, second), Some(new_points[1].1));
        // Before the first cluster: the new file's first one.
        assert_eq!(new.map_from(&old, 0), Some(new_points[0].1));
        // Halfway through the second old cluster: 15 s, so the 12 s keyframe.
        let mid = old.points[1].1 + (old.points[2].1 - old.points[1].1) / 2;
        assert_eq!(new.map_from(&old, mid), Some(new_points[2].1));
    }

    #[tokio::test]
    async fn a_time_far_beyond_the_target_is_not_mapped() {
        let (old, _) = mkv(1_000_000, &[(0, 100), (3_600_000, 100)]);
        let (new, _) = mkv(1_000_000, &[(0, 100), (60_000, 100)]);
        let old = index(&old).await.unwrap();
        let new = index(&new).await.unwrap();
        assert_eq!(new.map_from(&old, old.points[1].1), None);
    }

    #[tokio::test]
    async fn bytes_without_an_index_have_none() {
        assert!(index(&[0; 64]).await.is_none());
        assert!(index(&[]).await.is_none());
        // A Matroska file whose first cluster comes before any Cues.
        let mut file = element(ID_EBML, &[]);
        file.extend(element(ID_SEGMENT, &element(ID_CLUSTER, &[0; 8])));
        assert!(index(&file).await.is_none());
    }

    #[test]
    fn an_index_keeps_both_coordinates_ascending() {
        let index =
            SeekIndex::new(vec![(0, 10), (5, 5), (7, 40), (9, 40), (8, 100)], 200, true).unwrap();
        for pair in index.points.windows(2) {
            assert!(pair[0].0 <= pair[1].0 && pair[0].1 < pair[1].1);
        }
        assert!(SeekIndex::new(vec![(1, 500)], 100, true).is_none());
    }

    fn mp4_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend(kind);
        out.extend(payload);
        out
    }

    fn full(version_flags: u32, fields: &[u32]) -> Vec<u8> {
        let mut out = version_flags.to_be_bytes().to_vec();
        for f in fields {
            out.extend(f.to_be_bytes());
        }
        out
    }

    /// An MP4 with one video track of four samples in two chunks, a sync sample at the
    /// first and the third, one second per sample.
    fn mp4_file() -> (Vec<u8>, Vec<(u64, u64)>) {
        let ftyp = mp4_box(b"ftyp", b"isom\0\0\0\0isom");
        let build_moov = |chunk0: u32, chunk1: u32| {
            let mut mdhd = full(0, &[0, 0, 1000, 4000]);
            mdhd.extend([0; 4]);
            let mut hdlr = full(0, &[0]);
            hdlr.extend(b"vide");
            hdlr.extend([0; 12]);
            let stts = full(0, &[1, 4, 1000]);
            let stss = full(0, &[2, 1, 3]);
            let stsc = full(0, &[1, 1, 2, 1]);
            let stsz = full(0, &[0, 4, 100, 200, 300, 400]);
            let stco = full(0, &[2, chunk0, chunk1]);
            let stbl = [
                mp4_box(b"stts", &stts),
                mp4_box(b"stss", &stss),
                mp4_box(b"stsc", &stsc),
                mp4_box(b"stsz", &stsz),
                mp4_box(b"stco", &stco),
            ]
            .concat();
            let minf = mp4_box(b"minf", &mp4_box(b"stbl", &stbl));
            let mdia = mp4_box(
                b"mdia",
                &[mp4_box(b"mdhd", &mdhd), mp4_box(b"hdlr", &hdlr), minf].concat(),
            );
            mp4_box(b"moov", &mp4_box(b"trak", &mdia))
        };
        let moov_len = build_moov(0, 0).len() as u32;
        let data_at = ftyp.len() as u32 + moov_len + 8;
        let moov = build_moov(data_at, data_at + 300);
        let mdat = mp4_box(b"mdat", &vec![0; 1000]);
        let file = [ftyp, moov, mdat].concat();
        let points = vec![(0, u64::from(data_at)), (2000, u64::from(data_at) + 300)];
        (file, points)
    }

    #[tokio::test]
    async fn an_mp4_index_lists_the_sync_samples_but_cannot_be_resumed_into() {
        let (file, expected) = mp4_file();
        let mp4 = index(&file).await.unwrap();
        assert_eq!(mp4.points, expected);
        assert!(!mp4.resumable);
        // An MP4 source maps into a Matroska target, never the other way round.
        let (mkv_file, mkv_points) = mkv(1_000_000, &[(0, 100), (1_500, 100), (3_000, 100)]);
        let mkv_index = index(&mkv_file).await.unwrap();
        assert_eq!(
            mkv_index.map_from(&mp4, expected[1].1),
            Some(mkv_points[1].1)
        );
        assert_eq!(mp4.map_from(&mkv_index, mkv_points[1].1), None);
    }
}
