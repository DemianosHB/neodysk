//! Minimal EBML/Matroska reading: subtitle track entries from the header, and subtitle
//! block payloads extracted from a byte stream. Parsers do no I/O.
//!
//! Only what subtitle serving needs is parsed: the element header, `Tracks`/`TrackEntry`
//! and, per `Cluster`, `SimpleBlock`/`BlockGroup`/`Block` payloads of one subtitle track.
//! Video and audio blocks are skipped without being buffered. Laced blocks are skipped
//! too; subtitle tracks are not laced in practice.

/// Element ids this reader cares about.
const EBML: u64 = 0x1A45_DFA3;
const SEGMENT: u64 = 0x1853_8067;
const TRACKS: u64 = 0x1654_AE6B;
const TRACK_ENTRY: u64 = 0xAE;
const TRACK_NUMBER: u64 = 0xD7;
const TRACK_TYPE: u64 = 0x83;
const CODEC_ID: u64 = 0x86;
const LANGUAGE: u64 = 0x0022_B59C;
const NAME: u64 = 0x536E;
const FLAG_FORCED: u64 = 0x55AA;
const FLAG_DEFAULT: u64 = 0x88;
pub(crate) const CLUSTER: u64 = 0x1F43_B675;
pub(crate) const BLOCK_GROUP: u64 = 0xA0;
pub(crate) const BLOCK: u64 = 0xA1;
pub(crate) const SIMPLE_BLOCK: u64 = 0xA3;
/// `TrackType` of a subtitle track.
const TRACK_TYPE_SUBTITLE: u64 = 0x11;
/// Marks an element size of unknown length (all bits set).
pub(crate) const UNKNOWN: u64 = u64::MAX;

/// How a subtitle track's block payload is served: original text format, no conversion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubFormat {
    /// `S_TEXT/UTF8` (SubRip): block payloads are SRT cues, concatenated as stored.
    Srt,
    /// `S_TEXT/ASS` / `S_TEXT/SSA`: an ASS header is synthesized once, payloads follow.
    Ass,
    /// `S_TEXT/WEBVTT`: a `WEBVTT` header is synthesized once, cue payloads follow.
    Vtt,
}

impl SubFormat {
    /// The Matroska `CodecID` of a text subtitle track and the format it serves as.
    #[must_use]
    pub fn from_codec_id(codec_id: &str) -> Option<Self> {
        match codec_id {
            "S_TEXT/UTF8" => Some(Self::Srt),
            "S_TEXT/ASS" | "S_TEXT/SSA" => Some(Self::Ass),
            "S_TEXT/WEBVTT" => Some(Self::Vtt),
            _ => None,
        }
    }
}

/// Reads an EBML id (marker bit kept) or size (marker bit stripped) at `buf[pos..]`;
/// `None` when more bytes are needed. Unknown sizes read as [`UNKNOWN`].
fn read_vint(buf: &[u8], pos: usize, keep_marker: bool) -> Option<(u64, usize)> {
    let first = *buf.get(pos)?;
    if first == 0 {
        return None;
    }
    let len = (first.leading_zeros() + 1) as usize;
    if buf.len() < pos + len {
        return None;
    }
    let mut value = u64::from(first);
    if !keep_marker {
        // The marker is the highest set bit of the first byte, so it sits at bit
        // `8 - len` of that byte, not at bit `7 * len` of the shifted value.
        value &= !(1u64 << (8 - len));
    }
    for &b in &buf[pos + 1..pos + len] {
        value = (value << 8) | u64::from(b);
    }
    if !keep_marker && value == (1u64 << (7 * len)) - 1 {
        return Some((UNKNOWN, len));
    }
    Some((value, len))
}

/// One element header: id, payload size and header length.
pub(crate) fn read_element(buf: &[u8], pos: usize) -> Option<(u64, u64, usize)> {
    let (id, id_len) = read_vint(buf, pos, true)?;
    let (size, size_len) = read_vint(buf, pos + id_len, false)?;
    Some((id, size, id_len + size_len))
}

/// One `TrackEntry` of the header.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrackEntry {
    pub number: u64,
    pub track_type: u64,
    pub codec_id: String,
    pub language: Option<String>,
    pub name: Option<String>,
    pub forced: bool,
    pub default: bool,
}

impl TrackEntry {
    /// Whether this track is a text subtitle track.
    #[must_use]
    pub fn is_subtitle(&self) -> bool {
        self.track_type == TRACK_TYPE_SUBTITLE
    }
}

#[derive(Default)]
struct TrackAcc {
    number: Option<u64>,
    track_type: Option<u64>,
    codec_id: String,
    language: Option<String>,
    name: Option<String>,
    forced: bool,
    default: bool,
}

impl TrackAcc {
    fn uint(payload: &[u8]) -> Option<u64> {
        if payload.is_empty() || payload.len() > 8 {
            return None;
        }
        Some(payload.iter().fold(0u64, |v, &b| (v << 8) | u64::from(b)))
    }

    fn text(payload: &[u8]) -> Option<String> {
        let s = std::str::from_utf8(payload).ok()?.trim_end_matches('\0');
        Some(s.to_owned())
    }

    fn entry(self) -> Option<TrackEntry> {
        Some(TrackEntry {
            number: self.number?,
            track_type: self.track_type.unwrap_or(1),
            codec_id: self.codec_id,
            language: self.language,
            name: self.name,
            forced: self.forced,
            default: self.default,
        })
    }
}

/// The `Tracks` element of a header buffer.
#[must_use]
pub fn parse_tracks(buf: &[u8]) -> Vec<TrackEntry> {
    let mut ex = Extractor::header_only();
    ex.push(buf);
    ex.finish();
    ex.tracks
}

/// A synthesized ASS file header; block payloads are appended as `Dialogue` events.
const ASS_HEADER: &str = "[Script Info]\nScriptType: v4.00+\nPlayResX: 384\nPlayResY: 288\n\
    WrapStyle: 0\n\n[V4+ Styles]\n\
    Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, \
    BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, \
    BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
    Style: Default,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,2,2,10,10,10,1\n\n\
    [Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";

/// Streaming extractor of one subtitle track, chosen by its ordinal among the file's
/// subtitle `TrackEntry`s (the order ffprobe lists subtitle streams in).
pub struct Extractor {
    /// Ordinal of the subtitle track to extract.
    ordinal: usize,
    /// Track number and format of the chosen track, once its `TrackEntry` was read.
    target: Option<(u64, SubFormat)>,
    tracks: Vec<TrackEntry>,
    subtitle_seen: usize,
    acc: Option<TrackAcc>,
    buf: Vec<u8>,
    pos: usize,
    /// Absolute stream offset of `buf[0]`; grows as consumed bytes are drained.
    base: u64,
    stack: Vec<Frame>,
    out: Vec<u8>,
    header_emitted: bool,
    done: bool,
}

/// One open element; `end` is its absolute payload end, [`UNKNOWN`] when undeclared.
struct Frame {
    id: u64,
    end: u64,
    /// For block elements: absolute payload start, track number and flags, once the
    /// block header was read.
    block: Option<(u64, u64, u8)>,
}

impl Extractor {
    /// Extracts the `ordinal`-th subtitle track (0-based, in `TrackEntry` order).
    #[must_use]
    pub fn new(ordinal: usize) -> Self {
        Self {
            ordinal,
            target: None,
            tracks: Vec::new(),
            subtitle_seen: 0,
            acc: None,
            buf: Vec::new(),
            pos: 0,
            base: 0,
            stack: Vec::new(),
            out: Vec::new(),
            header_emitted: false,
            done: false,
        }
    }

    /// Only collects the track list, for header inspection.
    #[must_use]
    pub fn header_only() -> Self {
        Self::new(usize::MAX)
    }

    /// The track entries read so far.
    #[must_use]
    pub fn tracks(&self) -> &[TrackEntry] {
        &self.tracks
    }

    /// Feeds input bytes; returns the subtitle bytes extracted from them.
    pub fn push(&mut self, input: &[u8]) -> Vec<u8> {
        self.buf.extend_from_slice(input);
        self.pump();
        std::mem::take(&mut self.out)
    }

    /// Ends the stream; returns any remaining subtitle bytes (headers included).
    pub fn finish(&mut self) -> Vec<u8> {
        self.done = true;
        self.pump();
        std::mem::take(&mut self.out)
    }

    fn emit_header(&mut self, format: SubFormat) {
        if !self.header_emitted {
            self.header_emitted = true;
            match format {
                SubFormat::Srt => {}
                SubFormat::Ass => self.out.extend_from_slice(ASS_HEADER.as_bytes()),
                SubFormat::Vtt => self.out.extend_from_slice(b"WEBVTT\n\n"),
            }
        }
    }

    fn pump(&mut self) {
        loop {
            if self.step() {
                let drained = self.pos;
                self.buf.drain(..drained);
                self.base += u64::try_from(drained).unwrap_or(u64::MAX);
                self.pos = 0;
            } else {
                return;
            }
        }
    }

    /// Absolute stream offset of `buf[pos]`.
    fn at(&self, pos: usize) -> u64 {
        self.base + u64::try_from(pos).unwrap_or(u64::MAX)
    }

    /// One parse step; `false` when more input is needed or the stream is done.
    fn step(&mut self) -> bool {
        if self.stack.is_empty() {
            let Some((id, size, header)) = read_element(&self.buf, self.pos) else {
                return false;
            };
            let end = self.at(self.pos + header).saturating_add(size);
            self.pos += header;
            self.stack.push(Frame {
                id,
                end,
                block: None,
            });
            return true;
        }
        let Some(frame) = self.stack.last() else {
            return false;
        };
        if self.at(self.pos) >= frame.end {
            let frame = self.stack.pop().expect("frame present");
            if frame.id == TRACK_ENTRY
                && let Some(acc) = self.acc.take()
                && let Some(entry) = acc.entry()
            {
                if entry.is_subtitle() {
                    if self.subtitle_seen == self.ordinal {
                        self.target = SubFormat::from_codec_id(&entry.codec_id)
                            .map(|format| (entry.number, format));
                    }
                    self.subtitle_seen += 1;
                }
                self.tracks.push(entry);
            }
            return true;
        }
        let avail = usize::try_from(frame.end.saturating_sub(self.at(self.pos)))
            .unwrap_or(usize::MAX)
            .min(self.buf.len() - self.pos);
        if avail == 0 {
            return false;
        }
        let id = frame.id;
        match id {
            EBML | SEGMENT | TRACKS | TRACK_ENTRY | CLUSTER | BLOCK_GROUP => {
                if id == TRACK_ENTRY && self.acc.is_none() {
                    self.acc = Some(TrackAcc::default());
                }
                let Some((child, size, header)) = read_element(&self.buf, self.pos) else {
                    return false;
                };
                let end = self.at(self.pos + header).saturating_add(size);
                self.pos += header;
                self.stack.push(Frame {
                    id: child,
                    end,
                    block: None,
                });
                true
            }
            SIMPLE_BLOCK | BLOCK => self.block(avail, frame.end),
            TRACK_NUMBER | TRACK_TYPE | CODEC_ID | LANGUAGE | NAME | FLAG_FORCED | FLAG_DEFAULT => {
                // TrackEntry leaves are tiny; wait for the whole element so a value split
                // across input chunks is read once, complete.
                if self.at(self.pos) + u64::try_from(avail).unwrap_or(u64::MAX) < frame.end {
                    return false;
                }
                let payload = &self.buf[self.pos..self.pos + avail];
                if let Some(acc) = &mut self.acc {
                    match id {
                        TRACK_NUMBER => acc.number = TrackAcc::uint(payload),
                        TRACK_TYPE => acc.track_type = TrackAcc::uint(payload),
                        CODEC_ID => acc.codec_id = TrackAcc::text(payload).unwrap_or_default(),
                        LANGUAGE => acc.language = TrackAcc::text(payload),
                        NAME => acc.name = TrackAcc::text(payload),
                        FLAG_FORCED => acc.forced = TrackAcc::uint(payload) == Some(1),
                        FLAG_DEFAULT => acc.default = TrackAcc::uint(payload) == Some(1),
                        _ => {}
                    }
                }
                self.pos += avail;
                true
            }
            _ => {
                self.pos += avail;
                true
            }
        }
    }

    /// Consumes up to `avail` bytes of one block element ending at absolute `end`, emitting
    /// the subtitle payload; `false` when the block header is not complete yet and more
    /// of the element is still to come.
    fn block(&mut self, avail: usize, end: u64) -> bool {
        let at = self.at(self.pos);
        let avail = u64::try_from(avail).unwrap_or(u64::MAX);
        let stop = self.pos + usize::try_from(avail).unwrap_or(usize::MAX);
        if self.stack.last().is_none_or(|f| f.block.is_none()) {
            let header = read_vint(&self.buf[self.pos..stop], 0, false)
                .filter(|(_, len)| stop - self.pos >= len + 3);
            let Some((track, track_len)) = header else {
                if at + avail < end {
                    return false;
                }
                self.pos = stop;
                return true;
            };
            let flags = self.buf[self.pos + track_len + 2];
            let payload_at = at + u64::try_from(track_len).unwrap_or(u64::MAX) + 3;
            if let Some(frame) = self.stack.last_mut() {
                frame.block = Some((payload_at, track, flags));
            }
        }
        let Some((payload_at, track, flags)) = self.stack.last().and_then(|f| f.block) else {
            self.pos = stop;
            return true;
        };
        let body_start = self
            .pos
            .max(usize::try_from(payload_at.saturating_sub(self.base)).unwrap_or(usize::MAX));
        let body = self.buf[body_start..stop].to_vec();
        let complete = at + avail >= end;
        // Laced blocks are not emitted; subtitle tracks are not laced in practice.
        if let Some((target, format)) = self.target
            && track == target
            && flags & 0x06 == 0
        {
            self.emit_header(format);
            match format {
                SubFormat::Srt | SubFormat::Vtt => {
                    self.out.extend_from_slice(&body);
                    if complete && !body.is_empty() && !body.ends_with(b"\n") {
                        self.out.push(b'\n');
                    }
                }
                SubFormat::Ass => {
                    if body.starts_with(b"Dialogue:") || body.starts_with(b"dialogue:") {
                        self.out.extend_from_slice(&body);
                    } else {
                        self.out.extend_from_slice(
                            b"Dialogue: 0,0:00:00.00,0:00:00.00,Default,,0,0,0,,",
                        );
                        self.out.extend_from_slice(&body);
                    }
                    if complete && !body.is_empty() && !body.ends_with(b"\n") {
                        self.out.push(b'\n');
                    }
                }
            }
        }
        self.pos = stop;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An element id already carries its length's marker bit, so its minimal big-endian
    /// bytes are the id vint.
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

    fn block(track: u64, payload: &[u8]) -> Vec<u8> {
        let mut body = vint_size(track); // track vint has the marker stripped like a size
        body.extend_from_slice(&0i16.to_be_bytes());
        body.push(0u8); // no lacing
        body.extend_from_slice(payload);
        element(SIMPLE_BLOCK, &body)
    }

    fn track_entry(number: u64, track_type: u64, codec: &str, lang: &str) -> Vec<u8> {
        let mut payload = uint_el(TRACK_NUMBER, number);
        payload.extend_from_slice(&uint_el(TRACK_TYPE, track_type));
        payload.extend_from_slice(&str_el(CODEC_ID, codec));
        payload.extend_from_slice(&str_el(LANGUAGE, lang));
        element(TRACK_ENTRY, &payload)
    }

    pub(super) fn mkv() -> Vec<u8> {
        let mut tracks = track_entry(1, 1, "V_MPEG4/ISO/AVC", "und");
        tracks.extend_from_slice(&track_entry(2, 0x11, "S_TEXT/UTF8", "deu"));
        tracks.extend_from_slice(&track_entry(3, 0x11, "S_TEXT/ASS", "eng"));
        let tracks = element(TRACKS, &tracks);
        let mut cluster_payload = Vec::new();
        cluster_payload.extend_from_slice(&block(1, b"video-frame"));
        cluster_payload.extend_from_slice(&block(2, b"1\n00:00:01,000 --> 00:00:02,000\nHallo"));
        cluster_payload.extend_from_slice(&block(
            3,
            b"Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,Hi",
        ));
        cluster_payload.extend_from_slice(&block(2, b"2\n00:00:03,000 --> 00:00:04,000\nWelt"));
        let cluster = element(CLUSTER, &cluster_payload);
        let mut segment = tracks;
        segment.extend_from_slice(&cluster);
        let mut out = element(EBML, &element(0x4286, b"\x01")); // EBMLVersion
        out.extend_from_slice(&element(SEGMENT, &segment));
        out
    }

    #[test]
    fn reads_track_entries_from_the_header() {
        let tracks = parse_tracks(&mkv());
        assert_eq!(tracks.len(), 3);
        assert_eq!(tracks[1].number, 2);
        assert!(tracks[1].is_subtitle());
        assert_eq!(tracks[1].codec_id, "S_TEXT/UTF8");
        assert_eq!(tracks[1].language.as_deref(), Some("deu"));
        assert!(!tracks[0].is_subtitle());
    }

    #[test]
    fn extracts_the_chosen_subtitle_track_across_chunks() {
        let data = mkv();
        let mut ex = Extractor::new(0); // first subtitle track = track 2, SRT
        let mut out = Vec::new();
        for chunk in data.chunks(7) {
            out.extend_from_slice(&ex.push(chunk));
        }
        out.extend_from_slice(&ex.finish());
        let text = String::from_utf8(out).unwrap();
        assert_eq!(
            text,
            "1\n00:00:01,000 --> 00:00:02,000\nHallo\n2\n00:00:03,000 --> 00:00:04,000\nWelt\n"
        );
    }

    #[test]
    fn extracts_ass_with_a_synthesized_header() {
        let mut ex = Extractor::new(1); // second subtitle track = track 3, ASS
        let out = ex.push(&mkv());
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("[Script Info]\n"));
        assert!(text.contains("[Events]\n"));
        assert!(text.contains("Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,Hi\n"));
        assert!(!text.contains("Hallo"));
    }

    /// A video block larger than 126 bytes needs a size vint of two bytes or more, as every
    /// real block does; the subtitle blocks behind it must still be found.
    #[test]
    fn extracts_after_a_block_whose_size_needs_a_long_vint() {
        let mut cluster_payload = block(1, &vec![7u8; 4096]);
        cluster_payload.extend_from_slice(&block(2, b"1\n00:00:01,000 --> 00:00:02,000\nHallo"));
        let cluster = element(CLUSTER, &cluster_payload);
        let mut segment = element(TRACKS, &track_entry(2, 0x11, "S_TEXT/UTF8", "deu"));
        segment.extend_from_slice(&cluster);
        let mut data = element(EBML, &[]);
        data.extend_from_slice(&element(SEGMENT, &segment));
        let mut ex = Extractor::new(0);
        let mut out = Vec::new();
        for chunk in data.chunks(512) {
            out.extend_from_slice(&ex.push(chunk));
        }
        out.extend_from_slice(&ex.finish());
        assert_eq!(out, b"1\n00:00:01,000 --> 00:00:02,000\nHallo\n");
    }

    #[test]
    fn skips_laced_blocks_and_unknown_tracks() {
        let mut body = vint_size(2);
        body.extend_from_slice(&0i16.to_be_bytes());
        body.push(0x02); // Xiph lacing
        body.extend_from_slice(b"ignored");
        let laced = element(SIMPLE_BLOCK, &body);
        let cluster = element(CLUSTER, &laced);
        let mut tracks = element(TRACKS, &track_entry(2, 0x11, "S_TEXT/UTF8", "deu"));
        tracks.extend_from_slice(&cluster);
        let mut data = element(EBML, &[]);
        data.extend_from_slice(&element(SEGMENT, &tracks));
        let mut ex = Extractor::new(0);
        let out = ex.push(&data);
        assert_eq!(out, Vec::<u8>::new());
    }
}
