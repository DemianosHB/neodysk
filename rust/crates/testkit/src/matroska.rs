//! A tiny Matroska file for subtitle tests: one video track, one `S_TEXT/UTF8` (deu)
//! subtitle track with two cues, and one `S_TEXT/ASS` (eng) track with one event.

/// Minimal big-endian bytes of an element id (the id carries its length's marker bit).
fn vint_id(id: u64) -> Vec<u8> {
    let len = if id >= 0x1000_0000 {
        4
    } else if id >= 0x20_0000 {
        3
    } else if id >= 0x4000 {
        2
    } else {
        1
    };
    id.to_be_bytes()[8 - len..].to_vec()
}

/// EBML size vint: the value with the length's marker bit set.
fn vint_size(size: u64) -> Vec<u8> {
    for len in 1..=8 {
        let max = if len == 8 {
            u64::MAX
        } else {
            (1u64 << (7 * len)) - 2
        };
        if size <= max {
            return (size | (1u64 << (7 * len))).to_be_bytes()[8 - len..].to_vec();
        }
    }
    unreachable!()
}

fn element(id: u64, payload: &[u8]) -> Vec<u8> {
    let mut out = vint_id(id);
    out.extend_from_slice(&vint_size(payload.len() as u64));
    out.extend_from_slice(payload);
    out
}

fn uint_el(id: u64, value: u64) -> Vec<u8> {
    let bytes = value.to_be_bytes();
    let start = bytes.iter().position(|&b| b != 0).unwrap_or(8);
    element(id, &bytes[start..])
}

fn str_el(id: u64, s: &str) -> Vec<u8> {
    element(id, s.as_bytes())
}

/// One `SimpleBlock`: track vint, i16 timecode, flags byte (no lacing), payload.
fn block(track: u64, payload: &[u8]) -> Vec<u8> {
    let mut body = vint_size(track);
    body.extend_from_slice(&0i16.to_be_bytes());
    body.push(0u8);
    body.extend_from_slice(payload);
    element(0xA3, &body)
}

fn track_entry(number: u64, track_type: u64, codec: &str, lang: &str) -> Vec<u8> {
    let mut payload = uint_el(0xD7, number);
    payload.extend_from_slice(&uint_el(0x83, track_type));
    payload.extend_from_slice(&str_el(0x86, codec));
    payload.extend_from_slice(&str_el(0x0022_B59C, lang));
    element(0xAE, &payload)
}

/// The sample MKV: track 1 video, track 2 `S_TEXT/UTF8` deu, track 3 `S_TEXT/ASS` eng.
#[must_use]
pub fn sample_mkv() -> Vec<u8> {
    sample_mkv_padded(0)
}

/// [`sample_mkv`] with the first video block stretched to `video` payload bytes, so the
/// subtitle blocks start that much later in the file (and in a later article).
#[must_use]
pub fn sample_mkv_padded(video: usize) -> Vec<u8> {
    let mut tracks = track_entry(1, 1, "V_MPEG4/ISO/AVC", "und");
    tracks.extend_from_slice(&track_entry(2, 0x11, "S_TEXT/UTF8", "deu"));
    tracks.extend_from_slice(&track_entry(3, 0x11, "S_TEXT/ASS", "eng"));
    let tracks = element(0x1654_AE6B, &tracks);
    let mut cluster = Vec::new();
    let first_video = if video == 0 {
        b"video-frame".to_vec()
    } else {
        vec![0u8; video]
    };
    cluster.extend_from_slice(&block(1, &first_video));
    cluster.extend_from_slice(&block(2, b"1\n00:00:01,000 --> 00:00:02,000\nHallo"));
    cluster.extend_from_slice(&block(
        3,
        b"Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,Hi",
    ));
    cluster.extend_from_slice(&block(2, b"2\n00:00:03,000 --> 00:00:04,000\nWelt"));
    let cluster = element(0x1F43_B675, &cluster);
    let mut segment = tracks;
    segment.extend_from_slice(&cluster);
    let mut out = element(0x1A45_DFA3, &element(0x4286, b"\x01"));
    out.extend_from_slice(&element(0x1853_8067, &segment));
    out
}

/// The SRT text the sample's first subtitle track extracts to.
pub const SAMPLE_SRT: &str =
    "1\n00:00:01,000 --> 00:00:02,000\nHallo\n2\n00:00:03,000 --> 00:00:04,000\nWelt\n";

/// A stored `MediaInfo` JSON for [`sample_mkv`]: one video and two subtitle streams.
#[must_use]
pub fn sample_media_info() -> String {
    r#"{"v":1,"container":"matroska,webm","duration_ms":4000,"streams":[
        {"kind":"video","codec":"h264"},
        {"kind":"subtitle","codec":"subrip","language":"deu","title":"German","forced":false,"default":true},
        {"kind":"subtitle","codec":"ass","language":"eng","title":"English","forced":false,"default":false}
    ]}"#
    .to_owned()
}

/// A Matroska file with a `SeekHead` naming its `Cues` and one filler cluster per entry of
/// `clusters`, each `(start in ms, payload bytes)`. Returns the file and, per cluster, its
/// `(ms, absolute byte offset)`: what a seek index of the file must hold (#742).
#[must_use]
pub fn mkv_with_cues(clusters: &[(u64, usize)]) -> (Vec<u8>, Vec<(u64, u64)>) {
    const SEEK_HEAD: u64 = 0x114D_9B74;
    const CUES: u64 = 0x1C53_BB6B;
    let uint4 = |id: u64, value: u64| {
        element(
            id,
            &u32::try_from(value)
                .expect("a test offset fits four bytes")
                .to_be_bytes(),
        )
    };
    let seek_head = |cues_at: u64| {
        let seek = [uint4(0x53AB, CUES), uint4(0x53AC, cues_at)].concat();
        element(SEEK_HEAD, &element(0x4DBB, &seek))
    };
    let cues = |positions: &[u64]| {
        let mut body = Vec::new();
        for (&(ms, _), &position) in clusters.iter().zip(positions) {
            let mut at = uint4(0xF7, 1);
            at.extend_from_slice(&uint4(0xF1, position));
            let mut point = uint4(0xB3, ms);
            point.extend_from_slice(&element(0xB7, &at));
            body.extend_from_slice(&element(0xBB, &point));
        }
        element(CUES, &body)
    };
    // The one-millisecond timestamp scale, so cue ticks are milliseconds.
    let info = element(0x1549_A966, &uint_el(0x2A_D7B1, 1_000_000));
    let cues_at = (seek_head(0).len() + info.len()) as u64;
    let first = cues_at + cues(&vec![0; clusters.len()]).len() as u64;
    let mut positions = Vec::new();
    let mut body = Vec::new();
    for &(_, len) in clusters {
        positions.push(first + body.len() as u64);
        body.extend_from_slice(&element(0x1F43_B675, &vec![0; len]));
    }
    let mut segment = seek_head(cues_at);
    segment.extend_from_slice(&info);
    segment.extend_from_slice(&cues(&positions));
    segment.extend_from_slice(&body);
    let mut out = element(0x1A45_DFA3, &element(0x4286, b"\x01"));
    let base = out.len() as u64
        + (vint_id(0x1853_8067).len() + vint_size(segment.len() as u64).len()) as u64;
    out.extend_from_slice(&element(0x1853_8067, &segment));
    let expected = clusters
        .iter()
        .zip(&positions)
        .map(|(&(ms, _), &position)| (ms, base + position))
        .collect();
    (out, expected)
}
