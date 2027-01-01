//! Seekable readers over a file's bytes: in memory, one segment run, or parts of several.

use std::collections::BTreeMap;
use std::future::Future as _;
use std::io::{self, Cursor, SeekFrom};
use std::ops::Range;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};

use infinidysk_archive::rar as rar_headers;
use infinidysk_core::crypt::{BLOCK, Chains};
use infinidysk_core::trace::Trace;
use infinidysk_core::wait::Watch;
use infinidysk_core::{
    BlobId, ByteRange, Codec, FileMeta, Par2Proof, Segments, Unverified, repair::Omitted,
};
use infinidysk_nntp::{Client, Expect, Workload};
use infinidysk_stream::{
    Access, Budget, Cache, Filler, Gaps, Layout, Pace, Report, Segment, SegmentReader,
};
use tokio::io::{AsyncRead, AsyncSeek, ReadBuf};

use crate::Error;
use crate::rar;

/// Per-file read-ahead in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadAhead {
    /// Keep the configured window, including for analysis and small machines.
    Fixed(u64),
    /// Allow sustained direct reads of large articles to use more of the shared budget.
    Adaptive(u64),
}

impl ReadAhead {
    /// The configured byte window, whatever policy governs its sustained growth.
    pub const fn bytes(self) -> u64 {
        match self {
            Self::Fixed(bytes) | Self::Adaptive(bytes) => bytes,
        }
    }

    /// Ordinary and sustained windows, in segments. Completed articles behind a slow
    /// head still occupy positions. Allow two positions per connection for them.
    // ponytail: The `win-floor` A/B switch is deleted or made the default once its arm is
    /// decided. (#108)
    fn windows(
        self,
        size: u64,
        direct: bool,
        connections: usize,
        budget: usize,
        experiment: bool,
    ) -> (usize, usize) {
        let bytes = self.bytes();
        let base = usize::try_from(bytes / size).unwrap_or(usize::MAX).max(2);
        if bytes == 0 || size < 2_097_152 {
            return (base, base);
        }
        let target = connections.saturating_mul(2);
        if experiment {
            // The opt-in win-floor experiment also widens bounded and archive reads.
            return (base.max(target), base.max(target));
        }
        if !direct || matches!(self, Self::Fixed(_)) {
            return (base, base);
        }
        // Bound the extra work even for very large pools. The shared budget still
        // governs actual leases across all readers.
        let budget = u64::try_from(budget).unwrap_or(u64::MAX);
        let limit = bytes.saturating_mul(3).min(budget);
        let cap = usize::try_from(limit / size).unwrap_or(usize::MAX);
        (base, base.max(target.min(cap)))
    }
}

/// [`AsyncRead`] + [`AsyncSeek`] over one file of the tree.
pub enum Reader {
    Memory(Cursor<Vec<u8>>),
    /// A file of the external SABnzbd's completed folder (#571).
    Local(tokio::fs::File),
    Segments(SegmentReader),
    Parts(PartsReader),
    Crypt(Box<CryptReader>),
    Decode(Box<DecodeReader>),
    Live(Box<crate::live::LiveReader>),
    /// A Matroska file whose filled gaps are rewritten into `Void` elements.
    Voids(Box<crate::voids::VoidReader>),
    /// One embedded subtitle track extracted on the fly from a Matroska/WebM parent (#192).
    Subtitles(Box<SubtitlesReader>),
    /// One embedded subtitle track as its shared extraction produces it (#473).
    Shared(Box<crate::subs::SharedSubtitles>),
}

impl Reader {
    /// The length this reader serves now, when it knows one that can differ from the file's
    /// claimed size: a plain NZB file whose posted geometry was measured (#946). `None` for
    /// readers whose length is their metadata's.
    pub(crate) fn effective_len(&self) -> Option<u64> {
        match self {
            Self::Segments(reader) => Some(reader.effective_len()),
            Self::Voids(reader) => reader.effective_len(),
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)] // Source identity accompanies the existing reader options.
    pub(crate) fn new(
        meta: &FileMeta,
        source: Option<(BlobId, i64)>,
        client: &Arc<Client>,
        budget: &Budget,
        cache: Option<&Arc<Cache>>,
        read_ahead: u64,
        read_ahead_repair: Option<u32>,
        read_ahead_hedges: u32,
        max_connections: u32,
        trace: Option<&Arc<Trace>>,
        report: Option<&Report>,
    ) -> Result<Self, Error> {
        Self::with_read_ahead(
            meta,
            source,
            client,
            budget,
            cache,
            ReadAhead::Fixed(read_ahead),
            read_ahead_repair,
            read_ahead_hedges,
            max_connections,
            trace,
            report,
        )
    }

    #[allow(clippy::too_many_arguments)] // Source identity accompanies the existing reader options.
    pub(crate) fn with_read_ahead(
        meta: &FileMeta,
        source: Option<(BlobId, i64)>,
        client: &Arc<Client>,
        budget: &Budget,
        cache: Option<&Arc<Cache>>,
        read_ahead: ReadAhead,
        read_ahead_repair: Option<u32>,
        read_ahead_hedges: u32,
        max_connections: u32,
        trace: Option<&Arc<Trace>>,
        report: Option<&Report>,
    ) -> Result<Self, Error> {
        // One cap per open file, shared by every part reader, so the file as a whole
        // stays within it (#569).
        let cap = infinidysk_stream::ConnectionCap::new(max_connections);
        let experiment = infinidysk_core::experiment("win-floor");
        let reader = |segments: Vec<Segment>, omitted: Vec<(usize, Omitted)>| {
            let size = segments.first().map_or(1, |s| s.size.max(1));
            // Upstream widens only plain NZB posts. Keep the fork's multipart, archive
            // and encrypted/sliced readers on their existing windows.
            let direct = matches!(meta, FileMeta::Nzb(_));
            let (prefetch, sequential) = read_ahead.windows(
                size,
                direct,
                client.max_connections(),
                budget.capacity(),
                experiment,
            );
            let layout = Layout::new(segments)
                .with_omitted(omitted)
                .map_err(|_| Error::Corrupt("omitted segment identity differs from layout"))?;
            let mut reader = SegmentReader::new(Arc::clone(client), Arc::new(layout), prefetch)
                .with_sequential_prefetch(sequential)
                .with_budget(budget.clone())
                .with_read_ahead(read_ahead_repair)
                .with_read_ahead_hedges(read_ahead_hedges)
                .with_connection_cap(cap.clone());
            if let Some(cache) = cache {
                reader = reader.with_cache(Arc::clone(cache));
            }
            if let Some(report) = report {
                reader = reader.with_report(Arc::clone(report));
            }
            Ok::<_, Error>(match trace {
                Some(trace) => reader.with_trace(Arc::clone(trace)),
                None => reader,
            })
        };
        let (mut segments, mut omitted) = (Vec::new(), Vec::new());
        // Maps every part's data range onto its segments in one concatenated reader;
        // shared by multipart files and archive members (whose parts hold compressed
        // bytes).
        let build_parts = |parts: &[infinidysk_core::FilePart],
                           mut segments: Vec<Segment>,
                           mut omitted: Vec<(usize, Omitted)>|
         -> Result<PartsReader, Error> {
            let (mut starts, mut ats) = (Vec::new(), Vec::new());
            let (mut len, mut at) = (0, 0);
            for part in parts {
                let span = part.segments.size();
                if part.data.start < part.offset
                    || part
                        .offset
                        .checked_add(span)
                        .is_none_or(|end| part.data.end > end)
                {
                    return Err(Error::Corrupt("part data lies outside its segments"));
                }
                if !part.data.is_empty() {
                    starts.push(len);
                    ats.push(at + part.data.start - part.offset);
                    len += part.data.len();
                }
                at += span;
                append_layout(
                    &mut segments,
                    &mut omitted,
                    &part.segments,
                    part.offset,
                    part.data.start..part.data.end,
                    part.proof.as_ref(),
                    source,
                )?;
            }
            Ok(PartsReader {
                inner: reader(segments, omitted)?,
                starts,
                ats,
                len,
                pos: 0,
                inner_pos: 0,
                checks: None,
            })
        };
        Ok(match meta {
            FileMeta::Nzb(file) => {
                append_layout(
                    &mut segments,
                    &mut omitted,
                    &file.segments,
                    0,
                    0..file.segments.size(),
                    file.proof.as_ref(),
                    source,
                )?;
                Self::Segments(reader(segments, omitted)?)
            }
            FileMeta::Multipart(file) => {
                let parts = parts_reader(file.parts.iter(), &mut segments, &mut omitted, source)?;
                let mut parts = parts.over(reader(segments, omitted)?);
                parts.checks = file.unverified.as_ref().map(|unverified| {
                    Box::new(Checks::new(
                        &file.parts,
                        Arc::clone(unverified),
                        Arc::clone(client),
                        cache.map(Arc::clone),
                    ))
                });
                match &file.crypt {
                    None => Self::Parts(parts),
                    Some(crypt) => {
                        // An empty file has no chain; its reads end at once.
                        let chains = Chains::single(crypt, parts.len)
                            .map_err(|e| Error::Corrupt(e.reason()))?;
                        Self::Crypt(Box::new(CryptReader::new(parts, chains)))
                    }
                }
            }
            FileMeta::Archive(file) => {
                let parts = build_parts(&file.parts, segments, omitted)?;
                // A RAR member decodes from the whole set, so its parts cover whole
                // volumes in set order; remember each volume's offset and length.
                let mut vol_at = Vec::new();
                let mut vols = Vec::new();
                let mut at = 0u64;
                for part in &file.parts {
                    vol_at.push(at);
                    let span = part.segments.size();
                    vols.push(span);
                    at += span;
                }
                Self::Decode(Box::new(DecodeReader::new_with_volumes(
                    parts,
                    file.codec.clone(),
                    file.plain,
                    vol_at,
                    vols,
                )))
            }
            FileMeta::Sliced(file) => {
                let parts = parts_reader(
                    file.slices.iter().flat_map(|s| &s.parts),
                    &mut segments,
                    &mut omitted,
                    source,
                )?;
                let parts = parts.over(reader(segments, omitted)?);
                let chains =
                    Chains::from_slices(&file.slices).map_err(|e| Error::Corrupt(e.reason()))?;
                Self::Crypt(Box::new(CryptReader::new(parts, chains)))
            }
        })
    }
}

/// The segment reader of a wrapper, paced at the wrapper's own offsets.
fn with_outer_pace(reader: SegmentReader, pace: Option<&Pace>) -> SegmentReader {
    match pace {
        Some(pace) => reader.with_paced_read_ahead(true).with_outer_pace(pace),
        None => reader,
    }
}

/// Lays out the segments of `parts` and maps file offsets onto them.
fn parts_reader<'a>(
    parts: impl Iterator<Item = &'a infinidysk_core::FilePart>,
    segments: &mut Vec<Segment>,
    omitted: &mut Vec<(usize, Omitted)>,
    source: Option<(BlobId, i64)>,
) -> Result<Spans, Error> {
    let (mut starts, mut ats) = (Vec::new(), Vec::new());
    let (mut len, mut at) = (0, 0);
    for part in parts {
        let span = part.segments.size();
        if part.data.start < part.offset
            || part
                .offset
                .checked_add(span)
                .is_none_or(|end| part.data.end > end)
        {
            return Err(Error::Corrupt("part data lies outside its segments"));
        }
        if !part.data.is_empty() {
            starts.push(len);
            ats.push(at + (part.data.start - part.offset));
            len += part.data.len();
        }
        at += span;
        append_layout(
            segments,
            omitted,
            &part.segments,
            part.offset,
            part.data.start..part.data.end,
            part.proof.as_ref(),
            source,
        )?;
    }
    Ok(Spans { starts, ats, len })
}

/// File-to-layout offsets of a [`PartsReader`], before its segment reader exists.
struct Spans {
    starts: Vec<u64>,
    ats: Vec<u64>,
    len: u64,
}

impl Spans {
    fn over(self, inner: SegmentReader) -> PartsReader {
        PartsReader {
            inner,
            starts: self.starts,
            ats: self.ats,
            len: self.len,
            pos: 0,
            inner_pos: 0,
            checks: None,
        }
    }
}

/// The checks of the parts direct play derived without reading their volume (#1217).
struct Checks {
    unverified: Arc<Unverified>,
    client: Arc<Client>,
    cache: Option<Arc<Cache>>,
    /// The first segment of each part's volume, its length and where the member's bytes
    /// lie in the volume, by part index.
    volumes: BTreeMap<usize, (String, u32, ByteRange)>,
    running: Option<(usize, tokio::task::JoinHandle<io::Result<bool>>)>,
}

impl Checks {
    fn new(
        parts: &[infinidysk_core::FilePart],
        unverified: Arc<Unverified>,
        client: Arc<Client>,
        cache: Option<Arc<Cache>>,
    ) -> Self {
        let volumes = parts
            .iter()
            .enumerate()
            .filter(|(index, _)| unverified.parts.contains(index))
            .filter_map(|(index, part)| {
                let head = part.segments.items.first()?;
                Some((index, (head.id.clone(), head.size, part.data)))
            })
            .collect();
        Self {
            unverified,
            client,
            cache,
            volumes,
            running: None,
        }
    }

    /// Ready once part `index` may be served: it was read by the inspection, or its
    /// volume's headers hold what was derived for it. A derived layout has no empty
    /// part, so a part's span has its index.
    fn poll(&mut self, cx: &mut Context<'_>, index: usize) -> Poll<io::Result<()>> {
        let wrong = || {
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "a volume of this set is not the one derived for it",
            ))
        };
        if self.unverified.failed() {
            return Poll::Ready(wrong());
        }
        if !self.unverified.needs_check(index) {
            return Poll::Ready(Ok(()));
        }
        let Some((id, len, data)) = self.volumes.get(&index) else {
            return Poll::Ready(wrong());
        };
        if self.running.as_ref().is_none_or(|(at, _)| *at != index) {
            let check = holds(
                Arc::clone(&self.client),
                self.cache.clone(),
                (id.clone(), *len),
                (self.unverified.member.clone(), index, *data),
            );
            self.running = Some((index, tokio::spawn(check)));
        }
        let Some((_, running)) = &mut self.running else {
            return Poll::Ready(wrong());
        };
        let held = ready!(Pin::new(running).poll(cx));
        self.running = None;
        if held.map_err(io::Error::other)?? {
            self.unverified.pass(index);
            return Poll::Ready(Ok(()));
        }
        tracing::warn!(
            volume = index + 1,
            "a derived volume does not hold the member; the set has to be read whole"
        );
        self.unverified.fail();
        Poll::Ready(wrong())
    }
}

/// Whether the volume starting with the article `id` is volume `number` of the set and
/// continues `member` at `data`. An error says nothing either way.
async fn holds(
    client: Arc<Client>,
    cache: Option<Arc<Cache>>,
    (id, len): (String, u32),
    (member, number, data): (String, usize, ByteRange),
) -> io::Result<bool> {
    use infinidysk_nntp::Error as E;
    let expect = Some(Expect::exact(0, len));
    let body = match client
        .body_with(&id, Workload::Stream, None, None, expect)
        .await
    {
        Ok(body) => body,
        Err(E::NotFound | E::Placement(_) | E::Yenc(_) | E::CrcMismatch { .. }) => {
            return Ok(false);
        }
        Err(error) => return Err(io::Error::other(error)),
    };
    if let Some(cache) = cache {
        cache.insert(&id, &body);
    }
    let mut scanner = rar_headers::Scanner::new();
    let Ok(rar_headers::Step::Entry(entry)) = scanner.next(0, &body.data) else {
        return Ok(false);
    };
    Ok(scanner.volume().number == u32::try_from(number).ok()
        && entry.name == member
        && entry.stored
        && !entry.encrypted
        && entry.split_before
        && entry.split_after
        && entry.data == (data.start..data.end))
}

/// Stream segments; `offset` is where the first starts in its posted file and `data` is
/// the posted bytes read from them, so each segment knows where its article is posted.
fn append_layout(
    layout: &mut Vec<Segment>,
    omitted: &mut Vec<(usize, Omitted)>,
    segments: &Segments,
    mut at: u64,
    data: Range<u64>,
    proof: Option<&Par2Proof>,
    source: Option<(BlobId, i64)>,
) -> Result<(), Error> {
    let expects = Expect::for_run(segments, at, data);
    for (s, expect) in segments.items.iter().zip(expects) {
        let end = at
            .checked_add(u64::from(s.size))
            .ok_or(Error::Corrupt("segment range overflow"))?;
        let begin = segments.sizes_trusted.then_some(at);
        if let Some(key) = Omitted::for_segment(source, s, begin, proof)
            .map_err(|_| Error::Corrupt("invalid omitted article layout"))?
        {
            omitted.push((layout.len(), key));
        }
        layout.push(Segment {
            message_id: s.id.clone(),
            size: u64::from(s.size),
            expect,
            trusted: segments.sizes_trusted,
        });
        at = end;
    }
    Ok(())
}

impl Reader {
    /// Fills unavailable segments of the file `name` with its container's filler.
    #[must_use]
    pub(crate) fn with_filler(self, meta: &FileMeta, name: &str) -> Self {
        let filler = Filler::for_name(name);
        match (self, meta) {
            // Untrusted sizes may put layout offsets off the file's packet grid.
            (Self::Segments(r), FileMeta::Nzb(file)) if file.segments.sizes_trusted => {
                Self::Segments(r.with_filler(filler))
            }
            // A stored archive member fills on its own grid too: its layout offsets are
            // volume offsets, so they map to member offsets first.
            (Self::Parts(mut r), FileMeta::Multipart(file))
                if filler != Filler::Zeros
                    && !r.ats.is_empty()
                    && file.parts.iter().all(|p| p.segments.sizes_trusted) =>
            {
                let map = member_offsets(&r.starts, &r.ats);
                r.inner = r.inner.with_filler_map(filler, map);
                Self::Parts(r)
            }
            (Self::Decode(mut r), FileMeta::Archive(file))
                if filler != Filler::Zeros
                    && !r.inner.ats.is_empty()
                    && file.parts.iter().all(|p| p.segments.sizes_trusted) =>
            {
                // The filler maps compressed offsets; decoded output is exact, so the
                // map only needs to land inside the member's compressed span.
                let map = member_offsets(&r.inner.starts, &r.inner.ats);
                r.inner.inner = r.inner.inner.with_filler_map(filler, map);
                Self::Decode(r)
            }
            (reader, _) => reader,
        }
    }

    pub(crate) fn with_access(self, access: Access) -> Self {
        match self {
            Self::Memory(_)
            | Self::Local(_)
            | Self::Live(_)
            | Self::Voids(_)
            | Self::Subtitles(_)
            | Self::Shared(_) => self,
            Self::Segments(r) => Self::Segments(r.with_access(access)),
            Self::Parts(mut r) => {
                r.inner = r.inner.with_access(access);
                Self::Parts(r)
            }
            Self::Crypt(mut r) => {
                r.inner.inner = r.inner.inner.with_access(access);
                Self::Crypt(r)
            }
            Self::Decode(mut r) => {
                r.inner.inner = r.inner.inner.with_access(access);
                Self::Decode(r)
            }
        }
    }

    /// Shares `gaps` with the file's other readers; analysis readers stay without.
    #[must_use]
    pub(crate) fn with_gaps(self, gaps: Arc<Gaps>) -> Self {
        match self {
            Self::Memory(_)
            | Self::Local(_)
            | Self::Live(_)
            | Self::Voids(_)
            | Self::Subtitles(_)
            | Self::Shared(_) => self,
            Self::Segments(r) => Self::Segments(r.with_gaps(gaps)),
            Self::Parts(mut r) => {
                r.inner = r.inner.with_gaps(gaps);
                Self::Parts(r)
            }
            Self::Crypt(mut r) => {
                r.inner.inner = r.inner.inner.with_gaps(gaps);
                Self::Crypt(r)
            }
            Self::Decode(mut r) => {
                r.inner.inner = r.inner.inner.with_gaps(gaps);
                Self::Decode(r)
            }
        }
    }

    /// Names the library item read in warnings.
    #[must_use]
    pub(crate) fn with_item(self, item: impl std::fmt::Display + Copy) -> Self {
        match self {
            Self::Memory(_)
            | Self::Local(_)
            | Self::Live(_)
            | Self::Voids(_)
            | Self::Subtitles(_)
            | Self::Shared(_) => self,
            Self::Segments(r) => Self::Segments(r.with_item(item)),
            Self::Parts(mut r) => {
                r.inner = r.inner.with_item(item);
                Self::Parts(r)
            }
            Self::Crypt(mut r) => {
                r.inner.inner = r.inner.inner.with_item(item);
                Self::Crypt(r)
            }
            Self::Decode(mut r) => {
                r.inner.inner = r.inner.inner.with_item(item);
                Self::Decode(r)
            }
        }
    }

    /// Keeps `watch` up to date with what the reader is blocked on.
    #[must_use]
    pub(crate) fn with_watch(self, watch: Arc<Watch>) -> Self {
        match self {
            Self::Memory(_)
            | Self::Local(_)
            | Self::Live(_)
            | Self::Voids(_)
            | Self::Subtitles(_)
            | Self::Shared(_) => self,
            Self::Segments(r) => Self::Segments(r.with_watch(watch)),
            Self::Parts(mut r) => {
                r.inner = r.inner.with_watch(watch);
                Self::Parts(r)
            }
            Self::Crypt(mut r) => {
                r.inner.inner = r.inner.inner.with_watch(watch);
                Self::Crypt(r)
            }
            Self::Decode(mut r) => {
                r.inner.inner = r.inner.inner.with_watch(watch);
                Self::Decode(r)
            }
        }
    }

    /// Reads as bulk work an embedded subtitle extraction owns (#473): one segment at a
    /// time, never a permit or lane a player is waiting for.
    #[must_use]
    pub(crate) fn with_bulk(self) -> Self {
        match self {
            Self::Memory(_)
            | Self::Local(_)
            | Self::Live(_)
            | Self::Voids(_)
            | Self::Subtitles(_)
            | Self::Shared(_) => self,
            Self::Segments(r) => Self::Segments(r.with_bulk()),
            Self::Parts(mut r) => {
                r.inner = r.inner.with_bulk();
                Self::Parts(r)
            }
            Self::Crypt(mut r) => {
                r.inner.inner = r.inner.inner.with_bulk();
                Self::Crypt(r)
            }
            Self::Decode(mut r) => {
                r.inner.inner = r.inner.inner.with_bulk();
                Self::Decode(r)
            }
        }
    }

    /// Gives bounded player ranges the delivered-byte read-ahead ramp.
    #[must_use]
    pub(crate) fn with_paced_read_ahead(self, pace: Option<&Pace>) -> Self {
        match self {
            Self::Memory(_)
            | Self::Local(_)
            | Self::Live(_)
            | Self::Voids(_)
            | Self::Subtitles(_)
            | Self::Shared(_) => self,
            Self::Segments(r) => Self::Segments(match pace {
                Some(pace) => r.with_paced_read_ahead(true).with_pace(pace),
                None => r,
            }),
            // Member and plaintext offsets are not the posted layout's, so the wrapper
            // reports its own position: see `pace_at`.
            Self::Parts(mut r) => {
                r.inner = with_outer_pace(r.inner, pace);
                Self::Parts(r)
            }
            Self::Crypt(mut r) => {
                r.inner.inner = with_outer_pace(r.inner.inner, pace);
                Self::Crypt(r)
            }
            // A compressed member's range has no known compressed end, so its segment
            // reader stays open-ended and ramps within each request.
            Self::Decode(r) => Self::Decode(r),
        }
    }

    /// Reports a wrapper's position to the segment reader that paces for it.
    fn pace_at(&mut self) {
        match self {
            Self::Parts(r) => r.inner.pace_at(r.pos),
            Self::Crypt(r) => r.inner.inner.pace_at(r.pos),
            _ => {}
        }
    }

    /// A reader that only looks at what surrounds a gap: it counts no damage.
    #[must_use]
    pub(crate) fn uncounted(self) -> Self {
        match self {
            Self::Segments(r) => Self::Segments(r.uncounted()),
            Self::Parts(mut r) => {
                r.inner = r.inner.uncounted();
                Self::Parts(r)
            }
            other => other,
        }
    }

    /// The range of this file holding `pos` that is a hole: a plain file or a stored
    /// member, the ones whose offsets are the posted bytes'.
    pub(crate) fn hole_at(&self, pos: u64) -> Option<std::ops::Range<u64>> {
        match self {
            Self::Segments(r) => r.hole_at(pos),
            Self::Parts(r) => r.hole_at(pos),
            _ => None,
        }
    }

    /// Fails reads instead of serving bytes that are not exactly as posted.
    #[must_use]
    pub(crate) fn into_strict(self) -> Self {
        match self {
            Self::Memory(_)
            | Self::Local(_)
            | Self::Live(_)
            | Self::Subtitles(_)
            | Self::Shared(_) => self,
            // A rewritten gap is not what was posted.
            Self::Voids(r) => r.into_inner().into_strict(),
            Self::Segments(r) => Self::Segments(r.with_strict()),
            Self::Parts(mut r) => {
                r.inner = r.inner.with_strict();
                Self::Parts(r)
            }
            Self::Crypt(mut r) => {
                r.inner.inner = r.inner.inner.with_strict();
                Self::Crypt(r)
            }
            Self::Decode(mut r) => {
                r.inner.inner = r.inner.inner.with_strict();
                Self::Decode(r)
            }
        }
    }

    /// Waits for each article to decode and match its posted CRC before serving any of its
    /// bytes. For readers whose bytes outlive a failed read, such as FUSE with the kernel
    /// page cache.
    #[must_use]
    pub(crate) fn with_whole_articles(self) -> Self {
        match self {
            Self::Memory(_)
            | Self::Local(_)
            | Self::Live(_)
            | Self::Voids(_)
            | Self::Subtitles(_)
            | Self::Shared(_) => self,
            Self::Segments(r) => Self::Segments(r.with_whole_articles()),
            Self::Parts(mut r) => {
                r.inner = r.inner.with_whole_articles();
                Self::Parts(r)
            }
            Self::Crypt(mut r) => {
                r.inner.inner = r.inner.inner.with_whole_articles();
                Self::Crypt(r)
            }
            Self::Decode(mut r) => {
                r.inner.inner = r.inner.inner.with_whole_articles();
                Self::Decode(r)
            }
        }
    }

    /// The caller reads no further than `end`, so read-ahead stops there.
    pub fn set_end(&mut self, end: u64) {
        match self {
            Self::Memory(_) | Self::Local(_) | Self::Subtitles(_) | Self::Shared(_) => {}
            Self::Live(r) => r.set_end(end),
            Self::Voids(r) => r.set_end(end),
            Self::Segments(r) => r.set_end(end),
            Self::Parts(r) => r.set_end(end),
            Self::Crypt(r) => r.set_end(end),
            // `end` is a plaintext offset; the compressed span it needs is unknown
            // without decoding, so the inner reader keeps its own end.
            Self::Decode(r) => r.set_end(end),
        }
    }
}

impl AsyncRead for Reader {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        this.pace_at();
        let polled = match this {
            Self::Memory(r) => Pin::new(r).poll_read(cx, buf),
            Self::Local(r) => Pin::new(r).poll_read(cx, buf),
            Self::Segments(r) => Pin::new(r).poll_read(cx, buf),
            Self::Parts(r) => Pin::new(r).poll_read(cx, buf),
            Self::Crypt(r) => Pin::new(r).poll_read(cx, buf),
            Self::Decode(r) => Pin::new(r).poll_read(cx, buf),
            Self::Live(r) => Pin::new(r).poll_read(cx, buf),
            Self::Voids(r) => Pin::new(r).poll_read(cx, buf),
            Self::Subtitles(r) => Pin::new(r.as_mut()).poll_read(cx, buf),
            Self::Shared(r) => Pin::new(r.as_mut()).poll_read(cx, buf),
        };
        this.pace_at();
        polled
    }
}

impl AsyncSeek for Reader {
    fn start_seek(self: Pin<&mut Self>, position: SeekFrom) -> io::Result<()> {
        match self.get_mut() {
            Self::Memory(r) => Pin::new(r).start_seek(position),
            Self::Local(r) => Pin::new(r).start_seek(position),
            Self::Segments(r) => Pin::new(r).start_seek(position),
            Self::Parts(r) => Pin::new(r).start_seek(position),
            Self::Crypt(r) => Pin::new(r).start_seek(position),
            Self::Decode(r) => Pin::new(r).start_seek(position),
            Self::Live(r) => Pin::new(r).start_seek(position),
            Self::Voids(r) => Pin::new(r).start_seek(position),
            Self::Subtitles(r) => Pin::new(r.as_mut()).start_seek(position),
            Self::Shared(r) => Pin::new(r.as_mut()).start_seek(position),
        }
    }

    fn poll_complete(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<u64>> {
        match self.get_mut() {
            Self::Memory(r) => Pin::new(r).poll_complete(cx),
            Self::Local(r) => Pin::new(r).poll_complete(cx),
            Self::Segments(r) => Pin::new(r).poll_complete(cx),
            Self::Parts(r) => Pin::new(r).poll_complete(cx),
            Self::Crypt(r) => Pin::new(r).poll_complete(cx),
            Self::Decode(r) => Pin::new(r).poll_complete(cx),
            Self::Live(r) => Pin::new(r).poll_complete(cx),
            Self::Voids(r) => Pin::new(r).poll_complete(cx),
            Self::Subtitles(r) => Pin::new(r.as_mut()).poll_complete(cx),
            Self::Shared(r) => Pin::new(r.as_mut()).poll_complete(cx),
        }
    }
}

/// Maps a concatenated-layout offset to the member offset of the byte it holds: span
/// `i` starts at member offset `starts[i]` and at layout offset `ats[i]`.
fn member_offsets(starts: &[u64], ats: &[u64]) -> Arc<dyn Fn(u64) -> u64 + Send + Sync> {
    let starts = starts.to_vec();
    let ats = ats.to_vec();
    Arc::new(move |at| {
        let span = ats.partition_point(|&a| a <= at).saturating_sub(1);
        starts[span].saturating_add(at.saturating_sub(ats[span]))
    })
}

/// Byte ranges of one segment run read as a single file. All parts share one
/// [`SegmentReader`], so prefetch runs on across part boundaries.
pub struct PartsReader {
    inner: SegmentReader,
    /// File offset where each span starts.
    starts: Vec<u64>,
    /// Offset of each span in `inner`.
    ats: Vec<u64>,
    len: u64,
    pos: u64,
    inner_pos: u64,
    checks: Option<Box<Checks>>,
}

impl rar::RarSource for PartsReader {
    fn poll_seek(&mut self, cx: &mut Context<'_>, pos: u64) -> Poll<io::Result<()>> {
        Pin::new(&mut *self).start_seek(SeekFrom::Start(pos))?;
        Pin::new(&mut *self)
            .poll_complete(cx)
            .map(|r| r.map(|_| ()))
    }

    fn poll_read(&mut self, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(self).poll_read(cx, buf)
    }
}

impl AsyncRead for PartsReader {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.get_mut().read_into(cx, buf)
    }
}

impl PartsReader {
    /// A segment's hole, cut to the part of it this member holds, in member offsets.
    fn hole_at(&self, pos: u64) -> Option<std::ops::Range<u64>> {
        if pos >= self.len {
            return None;
        }
        let span = self.starts.partition_point(|&s| s <= pos) - 1;
        let (start, at) = (self.starts[span], self.ats[span]);
        let end = self.starts.get(span + 1).copied().unwrap_or(self.len);
        let hole = self.inner.hole_at(at + (pos - start))?;
        Some(start + hole.start.saturating_sub(at)..(start + (hole.end - at)).min(end))
    }

    fn set_end(&mut self, end: u64) {
        self.set_end_bounded(end, end < self.len);
    }

    /// Like [`Self::set_end`], with the caller's logical bound explicit: an open-ended
    /// read over a member whose inner layout holds trailing headers, footers or other
    /// members keeps `bounded = false`, so the inner reader stays on its progressive ramp
    /// instead of opening the full window at once.
    fn set_end_bounded(&mut self, end: u64, bounded: bool) {
        let end = end.min(self.len);
        let inner_end = match end.checked_sub(1) {
            Some(last) => {
                let span = self.starts.partition_point(|&s| s <= last) - 1;
                self.ats[span] + (last - self.starts[span]) + 1
            }
            None => 0,
        };
        self.inner.set_end_bounded(inner_end, bounded);
    }

    fn read_into(&mut self, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        if self.pos >= self.len || buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        let span = self.starts.partition_point(|&s| s <= self.pos) - 1;
        if let Some(checks) = &mut self.checks {
            ready!(checks.poll(cx, span))?;
        }
        let at = self.ats[span] + (self.pos - self.starts[span]);
        let end = self.starts.get(span + 1).copied().unwrap_or(self.len);
        if self.inner_pos != at {
            Pin::new(&mut self.inner).start_seek(SeekFrom::Start(at))?;
            self.inner_pos = ready!(Pin::new(&mut self.inner).poll_complete(cx))?;
        }
        let remaining = buf.remaining();
        let want = usize::try_from(end - self.pos).map_or(remaining, |left| left.min(remaining));
        let mut part = ReadBuf::new(buf.initialize_unfilled_to(want));
        ready!(Pin::new(&mut self.inner).poll_read(cx, &mut part))?;
        let n = part.filled().len();
        if n == 0 {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "segments end before the part they hold",
            )));
        }
        buf.advance(n);
        self.pos += n as u64;
        self.inner_pos += n as u64;
        Poll::Ready(Ok(()))
    }
}

impl AsyncSeek for PartsReader {
    fn start_seek(mut self: Pin<&mut Self>, position: SeekFrom) -> io::Result<()> {
        let pos = match position {
            SeekFrom::Start(pos) => Some(pos),
            SeekFrom::End(delta) => self.len.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
        };
        self.pos = pos.ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "seek before start of file")
        })?;
        Ok(())
    }

    fn poll_complete(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<u64>> {
        Poll::Ready(Ok(self.pos))
    }
}

/// AES-CBC plaintext over a [`PartsReader`] of ciphertext, in one or more chains laid end
/// to end. A seek costs one extra block: the ciphertext block before the target is its
/// IV. All chains share the one segment reader, so read-ahead runs across them.
pub struct CryptReader {
    inner: PartsReader,
    /// The chains the postings hold and the ciphers they name.
    chains: Chains,
    /// Plaintext length; the ciphertext pads each chain to whole blocks.
    size: u64,
    pos: u64,
    /// Decrypted bytes of chain `plain_chain`, starting at its offset `plain_at`.
    plain: Vec<u8>,
    plain_at: u64,
    plain_chain: usize,
    /// The chain `chain_at`, `seed`, `iv` and `pending` belong to.
    chain: usize,
    /// Chain offset `pending` starts at. `None` until the first read positions it.
    chain_at: Option<u64>,
    /// `pending` starts with the block that seeds `iv`, not with data.
    seed: bool,
    /// The ciphertext block before the next one to decrypt.
    iv: [u8; BLOCK],
    /// Ciphertext read but not yet a whole block.
    pending: Vec<u8>,
}

impl CryptReader {
    /// Reads further than the caller asks so small reads still decrypt in batches.
    const MIN_READ: usize = 64 * 1024;

    fn new(inner: PartsReader, chains: Chains) -> Self {
        Self {
            size: chains.size,
            inner,
            chains,
            pos: 0,
            plain: Vec::new(),
            plain_at: 0,
            plain_chain: usize::MAX,
            chain: usize::MAX,
            chain_at: None,
            seed: false,
            iv: [0; BLOCK],
            pending: Vec::new(),
        }
    }

    /// The chain holding file offset `pos`, which must be below `size`.
    fn chain_of(&self, pos: u64) -> usize {
        self.chains.chain_of(pos)
    }

    fn set_end(&mut self, end: u64) {
        self.set_end_bounded(end, end < self.chains.size);
    }

    /// Like [`Self::set_end`], with the caller's logical bound explicit; see
    /// [`PartsReader::set_end_bounded`].
    fn set_end_bounded(&mut self, end: u64, bounded: bool) {
        let end = end.min(self.size);
        let inner_end = match end.checked_sub(1) {
            Some(last) => {
                let c = self.chains.chains[self.chain_of(last)];
                c.at + (last - c.start + c.skip + 1).next_multiple_of(BLOCK as u64)
            }
            None => 0,
        };
        self.inner.set_end_bounded(inner_end, bounded);
    }

    fn read_into(&mut self, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let block_len = BLOCK as u64;
        loop {
            if self.pos >= self.size || buf.remaining() == 0 {
                return Poll::Ready(Ok(()));
            }
            let index = self.chain_of(self.pos);
            let chain = self.chains.chains[index];
            // The chain offset of `pos`.
            let at = self.pos - chain.start + chain.skip;
            if self.plain_chain == index
                && let Some(within) = at.checked_sub(self.plain_at)
                && let Ok(within) = usize::try_from(within)
                && within < self.plain.len()
            {
                let left = usize::try_from(chain.size - at).unwrap_or(usize::MAX);
                let n = (self.plain.len() - within).min(buf.remaining()).min(left);
                buf.put_slice(&self.plain[within..within + n]);
                self.pos += n as u64;
                return Poll::Ready(Ok(()));
            }
            let block = at - at % block_len;
            let next = self
                .chain_at
                .filter(|_| self.chain == index)
                .map(|at| at + if self.seed { block_len } else { 0 });
            if next != Some(block) {
                // Restart the chain: at 0 from its IV, else one block early to seed it.
                self.pending.clear();
                self.seed = block > 0;
                let from = block.saturating_sub(block_len);
                if !self.seed {
                    self.iv = chain.iv;
                }
                self.chain = index;
                self.chain_at = Some(from);
                Pin::new(&mut self.inner).start_seek(SeekFrom::Start(chain.at + from))?;
            }
            let have = self.pending.len();
            // Never read into the next chain: its bytes are not this chain's ciphertext.
            let read_at = self.chain_at.unwrap_or(0) + have as u64;
            let left = chain
                .size
                .next_multiple_of(block_len)
                .saturating_sub(read_at);
            let want = buf
                .remaining()
                .max(Self::MIN_READ)
                .next_multiple_of(BLOCK)
                .min(usize::try_from(left).unwrap_or(usize::MAX));
            if want == 0 {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "ciphertext ends before the file",
                )));
            }
            self.pending.resize(have + want, 0);
            let mut read = ReadBuf::new(&mut self.pending[have..]);
            let polled = self.inner.read_into(cx, &mut read);
            let n = read.filled().len();
            self.pending.truncate(have + n);
            ready!(polled)?;
            if n == 0 {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "ciphertext ends before the file",
                )));
            }
            let mut at = self.chain_at.unwrap_or(0);
            if self.seed && self.pending.len() >= BLOCK {
                self.iv.copy_from_slice(&self.pending[..BLOCK]);
                self.pending.drain(..BLOCK);
                self.seed = false;
                at += block_len;
            }
            let whole = if self.seed {
                0
            } else {
                self.pending.len() - self.pending.len() % BLOCK
            };
            if whole > 0 {
                self.plain.clear();
                self.plain.extend_from_slice(&self.pending[..whole]);
                self.pending.drain(..whole);
                self.chains.ciphers[chain.cipher].decrypt(&mut self.iv, &mut self.plain);
                self.plain_at = at;
                self.plain_chain = index;
                at += whole as u64;
            }
            self.chain_at = Some(at);
        }
    }
}

impl AsyncRead for CryptReader {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.get_mut().read_into(cx, buf)
    }
}

impl AsyncSeek for CryptReader {
    fn start_seek(mut self: Pin<&mut Self>, position: SeekFrom) -> io::Result<()> {
        let pos = match position {
            SeekFrom::Start(pos) => Some(pos),
            SeekFrom::End(delta) => self.size.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
        };
        self.pos = pos.ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "seek before start of file")
        })?;
        Ok(())
    }

    fn poll_complete(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<u64>> {
        Poll::Ready(Ok(self.pos))
    }
}

/// A compressed archive member: plaintext decoded on read over a [`PartsReader`] of the
/// member's compressed bytes. Deflate streams are not random-access, so a seek behind
/// the current position decodes again from the member start; a forward seek just decodes
/// ahead, which is also the common linear-play case.
pub struct DecodeReader {
    inner: PartsReader,
    /// Compressed bytes read from `inner`, consumed up to `comp_pos`.
    comp: Vec<u8>,
    comp_pos: usize,
    decoder: Decoder,
    codec: Codec,
    /// Plaintext length.
    plain: u64,
    /// Read no further than this plaintext offset (`set_end`).
    end: u64,
    pos: u64,
    inner_eof: bool,
    /// Seek target waiting to be reached by decoding; set by `start_seek`.
    seek_to: Option<u64>,
    scratch: Vec<u8>,
    /// RAR members decode on a bridge thread over the whole volume set; `None` until
    /// the first read spawns it.
    rar: Option<rar::RarState>,
    /// Volume `v`'s offset in the concatenated stream of all parts (RAR only).
    rar_vol_at: Vec<u64>,
    /// Volume `v`'s byte length (RAR only).
    rar_vols: Vec<u64>,
}

/// Stateful member decoder; recreated on a backward seek.
enum Decoder {
    Deflate(flate2::Decompress),
    Lzma2(Box<lzma_rust2::Lzma2Stream>),
    Lzma(Box<lzma_rust2::LzmaStream>),
    Failed(String),
}

impl Decoder {
    /// Whether the decoder holds output it has not been able to hand over yet, so it must
    /// be asked again even when all compressed bytes are consumed.
    fn has_output(&self) -> bool {
        match self {
            Self::Lzma2(stream) => stream.has_output(),
            Self::Lzma(stream) => stream.has_output(),
            Self::Deflate(_) | Self::Failed(_) => false,
        }
    }
}

/// The window for members whose LZMA2 dictionary was not recorded. The decoder's window
/// grows with the output, so a small member never takes this much.
const LEGACY_LZMA2_WINDOW: u64 = 1 << 30;

/// The decoder window for a member of `plain` bytes whose stream declares `dictionary`:
/// nothing can be matched beyond the bytes decoded so far.
fn window(dictionary: u64, plain: u64) -> u32 {
    u32::try_from(dictionary.min(plain)).unwrap_or(u32::MAX)
}

/// One push of compressed bytes through an LZMA decoder: decodes from `comp[*comp_pos..]`
/// into `out` until `out` is full or the decoder can do no more, and returns how many
/// bytes it wrote.
fn lzma_step(
    what: &str,
    mut process: impl FnMut(
        &[u8],
        &mut [u8],
        lzma_rust2::Action,
    ) -> lzma_rust2::Result<lzma_rust2::StreamResult>,
    comp: &[u8],
    comp_pos: &mut usize,
    out: &mut [u8],
    action: lzma_rust2::Action,
) -> io::Result<usize> {
    let mut written = 0;
    loop {
        let result = process(&comp[*comp_pos..], &mut out[written..], action).map_err(|e| {
            io::Error::new(io::ErrorKind::InvalidData, format!("{what} stream: {e}"))
        })?;
        *comp_pos += result.bytes_consumed;
        written += result.bytes_produced;
        let stalled = result.bytes_consumed == 0 && result.bytes_produced == 0;
        // With all input handed over and room to write, a decoder that neither reads nor
        // writes would be asked again forever.
        if stalled
            && action == lzma_rust2::Action::Finish
            && *comp_pos < comp.len()
            && written < out.len()
            && result.status != lzma_rust2::Status::StreamEnd
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{what} stream made no progress"),
            ));
        }
        if written == out.len() || stalled || result.status == lzma_rust2::Status::StreamEnd {
            return Ok(written);
        }
    }
}

impl DecodeReader {
    fn new(inner: PartsReader, codec: Codec, plain: u64) -> Self {
        let decoder = Self::new_decoder(&codec, plain);
        Self {
            inner,
            comp: Vec::new(),
            comp_pos: 0,
            decoder,
            codec,
            plain,
            end: u64::MAX,
            pos: 0,
            inner_eof: false,
            seek_to: None,
            scratch: Vec::new(),
            rar: None,
            rar_vol_at: Vec::new(),
            rar_vols: Vec::new(),
        }
    }

    fn new_with_volumes(
        inner: PartsReader,
        codec: Codec,
        plain: u64,
        vol_at: Vec<u64>,
        vols: Vec<u64>,
    ) -> Self {
        let mut reader = Self::new(inner, codec, plain);
        reader.rar_vol_at = vol_at;
        reader.rar_vols = vols;
        reader
    }

    fn new_decoder(codec: &Codec, plain: u64) -> Decoder {
        match codec {
            Codec::Deflate => Decoder::Deflate(flate2::Decompress::new(false)),
            Codec::Lzma(props) => {
                // The 7z coder props are the 5 LZMA property bytes: one lclppb byte,
                // then the dictionary size as u32 LE. Nothing reaches back further than
                // the member's own size.
                let stream = props.split_first().and_then(|(&lclppb, rest)| {
                    let dict = u32::from_le_bytes(<[u8; 4]>::try_from(rest).ok()?);
                    lzma_rust2::LzmaStream::new_with_props(
                        plain,
                        lclppb,
                        window(u64::from(dict), plain),
                        None,
                    )
                    .ok()
                });
                match stream {
                    Some(stream) => Decoder::Lzma(Box::new(stream)),
                    None => Decoder::Failed("LZMA properties are not valid".to_owned()),
                }
            }
            // Members stored before the dictionary was recorded: the window grows with
            // the output up to this size, which covers every dictionary 7-Zip's presets
            // write.
            Codec::Lzma2 => Decoder::Lzma2(Box::new(lzma_rust2::Lzma2Stream::new(window(
                LEGACY_LZMA2_WINDOW,
                plain,
            )))),
            Codec::Lzma2Dict(prop) => Decoder::Lzma2(Box::new(lzma_rust2::Lzma2Stream::new(
                window(infinidysk_core::lzma2_dictionary(*prop), plain),
            ))),
            // RAR members never go through this decoder; they pump on the bridge.
            Codec::Rar { .. } => {
                Decoder::Failed("RAR members decode on the volume bridge".to_owned())
            }
        }
    }

    fn set_end(&mut self, end: u64) {
        self.end = end.min(self.plain);
    }

    /// Restarts decoding from the member's first compressed byte: a backward seek decodes
    /// the member again from its start.
    fn reset(&mut self) -> io::Result<()> {
        if matches!(self.codec, Codec::Rar { .. }) {
            if let Some(rar) = &mut self.rar {
                let Codec::Rar { name, password } = &self.codec else {
                    unreachable!("checked above")
                };
                rar.reset(
                    rar::RarSpec {
                        name: name.clone(),
                        password: password.clone(),
                    },
                    self.rar_vols.clone(),
                );
            }
            self.pos = 0;
            return Ok(());
        }
        Pin::new(&mut self.inner).start_seek(SeekFrom::Start(0))?;
        self.comp.clear();
        self.comp_pos = 0;
        self.decoder = Self::new_decoder(&self.codec, self.plain);
        self.pos = 0;
        self.inner_eof = false;
        Ok(())
    }

    /// Pulls more compressed bytes from the member's segments, dropping the consumed
    /// prefix; a chunked codec may need more input before a whole chunk is available.
    fn fill(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.inner_eof {
            return Poll::Ready(Ok(()));
        }
        if self.comp_pos > 0 {
            self.comp.drain(..self.comp_pos);
            self.comp_pos = 0;
        }
        if self.scratch.is_empty() {
            self.scratch.resize(64 * 1024, 0);
        }
        let n = {
            let mut read = ReadBuf::new(&mut self.scratch);
            let polled = self.inner.read_into(cx, &mut read);
            ready!(polled)?;
            read.filled().len()
        };
        self.comp.extend_from_slice(&self.scratch[..n]);
        if n == 0 {
            self.inner_eof = true;
        }
        Poll::Ready(Ok(()))
    }

    /// Decodes into `out` until it holds at least one byte, the stream ends, or the
    /// member's plaintext size is reached. `Ok(0)` means the caller must refill or the
    /// plaintext ended.
    fn decode_into(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let produced = self.decode_some(out)?;
        self.pos += produced as u64;
        Ok(produced)
    }

    fn decode_some(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.plain {
            return Ok(0);
        }
        // Never decode past the member's plaintext size.
        let room = usize::try_from(self.plain - self.pos).unwrap_or(usize::MAX);
        let cap = out.len().min(room);
        let out = &mut out[..cap];
        let mut written = 0;
        // A decoder that still holds output is asked again even with no input left.
        if self.comp_pos >= self.comp.len() && !self.decoder.has_output() {
            if self.inner_eof {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "compressed member ends before its plaintext size",
                ));
            }
            return Ok(0); // caller refills via `fill`
        }
        match &mut self.decoder {
            Decoder::Deflate(decomp) => {
                let before_in = decomp.total_in();
                let before_out = decomp.total_out();
                let status = decomp.decompress(
                    &self.comp[self.comp_pos..],
                    &mut out[written..],
                    flate2::FlushDecompress::None,
                )?;
                self.comp_pos +=
                    usize::try_from(decomp.total_in() - before_in).unwrap_or(self.comp.len());
                let produced =
                    usize::try_from(decomp.total_out() - before_out).unwrap_or(out.len() - written);
                if produced == 0
                    && status != flate2::Status::StreamEnd
                    && self.comp_pos < self.comp.len()
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "deflate stream made no progress",
                    ));
                }
                written += produced;
            }
            Decoder::Lzma2(stream) => {
                let action = if self.inner_eof {
                    lzma_rust2::Action::Finish
                } else {
                    lzma_rust2::Action::Run
                };
                written += lzma_step(
                    "LZMA2",
                    |input, buf, action| stream.process(input, buf, action),
                    &self.comp,
                    &mut self.comp_pos,
                    out,
                    action,
                )?;
            }
            Decoder::Lzma(stream) => {
                let action = if self.inner_eof {
                    lzma_rust2::Action::Finish
                } else {
                    lzma_rust2::Action::Run
                };
                written += lzma_step(
                    "LZMA",
                    |input, buf, action| stream.process(input, buf, action),
                    &self.comp,
                    &mut self.comp_pos,
                    out,
                    action,
                )?;
            }
            Decoder::Failed(reason) => {
                return Err(io::Error::new(io::ErrorKind::InvalidData, reason.clone()));
            }
        }
        Ok(written)
    }

    /// Spawns the RAR decoder thread on first use.
    fn rar_start(&mut self) {
        if self.rar.is_none()
            && let Codec::Rar { name, password } = &self.codec
        {
            self.rar = Some(rar::RarState::start(
                rar::RarSpec {
                    name: name.clone(),
                    password: password.clone(),
                },
                self.rar_vols.clone(),
            ));
        }
    }

    fn rar_read_into(
        &mut self,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.rar_start();
        while self.pos < self.end.min(self.plain) && buf.remaining() > 0 {
            let Self {
                rar,
                inner,
                rar_vol_at,
                pos,
                ..
            } = self;
            let done = ready!(rar::poll_pump(
                inner,
                rar_vol_at,
                rar.as_mut().expect("started above"),
                pos,
                cx,
                buf,
            ))?;
            if done {
                break;
            }
        }
        Poll::Ready(Ok(()))
    }

    fn read_into(&mut self, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        if matches!(self.codec, Codec::Rar { .. }) {
            return self.rar_read_into(cx, buf);
        }
        while self.pos < self.end.min(self.plain) && buf.remaining() > 0 {
            ready!(self.fill(cx))?;
            let remaining = buf.remaining();
            let n = self.decode_into(buf.initialize_unfilled_to(remaining))?;
            if n == 0 {
                if self.comp_pos < self.comp.len() || !self.inner_eof {
                    continue;
                }
                break;
            }
            buf.advance(n);
            break;
        }
        Poll::Ready(Ok(()))
    }

    /// Decodes up to `target` plaintext bytes, discarding what passed `pos` already
    /// consumed; used to resolve a seek.
    fn decode_until(&mut self, target: u64, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if matches!(self.codec, Codec::Rar { .. }) {
            self.rar_start();
            while self.pos < target {
                let want = usize::try_from(target - self.pos).unwrap_or(usize::MAX);
                let mut scratch = vec![0u8; want.min(64 * 1024)];
                let mut buf = ReadBuf::new(&mut scratch);
                let Self {
                    rar,
                    inner,
                    rar_vol_at,
                    pos,
                    ..
                } = self;
                let done = ready!(rar::poll_pump(
                    inner,
                    rar_vol_at,
                    rar.as_mut().expect("started above"),
                    pos,
                    cx,
                    &mut buf,
                ))?;
                if done && *pos < target {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "RAR member ends before the seek target",
                    )));
                }
            }
            return Poll::Ready(Ok(()));
        }
        while self.pos < target {
            ready!(self.fill(cx))?;
            if self.scratch.is_empty() {
                self.scratch.resize(64 * 1024, 0);
            }
            // Never hand past the target to the caller: `pos` must not count bytes
            // beyond it (they stay in the decoder for the following read).
            let want = usize::try_from(target - self.pos).unwrap_or(usize::MAX);
            let mut scratch = std::mem::take(&mut self.scratch);
            let cap = want.min(scratch.len());
            let n = self.decode_into(&mut scratch[..cap]);
            self.scratch = scratch;
            let n = n?;
            if n == 0 && self.inner_eof && self.comp_pos >= self.comp.len() {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "compressed member ends before the seek target",
                )));
            }
        }
        Poll::Ready(Ok(()))
    }
}

impl AsyncRead for DecodeReader {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.get_mut().read_into(cx, buf)
    }
}

impl AsyncSeek for DecodeReader {
    fn start_seek(mut self: Pin<&mut Self>, position: SeekFrom) -> io::Result<()> {
        let pos = match position {
            SeekFrom::Start(pos) => Some(pos),
            SeekFrom::End(delta) => self.plain.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
        };
        let target = pos.ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "seek before start of file")
        })?;
        if target < self.pos {
            self.reset()?;
        }
        self.seek_to = Some(target);
        Ok(())
    }

    fn poll_complete(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<u64>> {
        // Keep `seek_to` until the seek resolves: a Pending here must not lose it.
        if let Some(target) = self.seek_to {
            ready!(self.decode_until(target, cx))?;
            self.seek_to = None;
        }
        Poll::Ready(Ok(self.pos))
    }
}

/// Streams one embedded subtitle track out of a Matroska/WebM parent reader: parses the
/// EBML elements on the fly and serves only the chosen track's payload, in its original
/// text format (#192). Not seekable; the parent's bytes are consumed in order.
pub struct SubtitlesReader {
    inner: Reader,
    extractor: infinidysk_core::matroska::Extractor,
    out: std::collections::VecDeque<u8>,
    done: bool,
}

impl SubtitlesReader {
    /// Extracts the `ordinal`-th subtitle track of the parent stream.
    #[must_use]
    pub fn new(inner: Reader, ordinal: usize) -> Self {
        Self {
            inner,
            extractor: infinidysk_core::matroska::Extractor::new(ordinal),
            out: std::collections::VecDeque::new(),
            done: false,
        }
    }
}

impl AsyncRead for SubtitlesReader {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        loop {
            if !this.out.is_empty() {
                let n = buf.remaining().min(this.out.len());
                let (head, _) = this.out.as_slices();
                let n = n.min(head.len());
                buf.put_slice(&head[..n]);
                this.out.drain(..n);
                return Poll::Ready(Ok(()));
            }
            if this.done {
                return Poll::Ready(Ok(()));
            }
            let mut tmp = [0u8; 16 * 1024];
            let mut chunk = ReadBuf::new(&mut tmp);
            match Pin::new(&mut this.inner).poll_read(cx, &mut chunk) {
                Poll::Ready(Ok(())) => {
                    let filled = chunk.filled().to_vec();
                    if filled.is_empty() {
                        this.done = true;
                        this.out.extend(this.extractor.finish());
                    } else {
                        this.out.extend(this.extractor.push(&filled));
                    }
                }
                other => return other,
            }
        }
    }
}

impl AsyncSeek for SubtitlesReader {
    fn start_seek(self: Pin<&mut Self>, position: SeekFrom) -> io::Result<()> {
        match position {
            SeekFrom::Current(0) => Ok(()),
            _ => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "a subtitle stream is not seekable",
            )),
        }
    }

    fn poll_complete(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<u64>> {
        Poll::Ready(Ok(0))
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;
    use std::time::Duration;

    use infinidysk_core::crypt::Cipher;
    use infinidysk_core::trace::{Event, Step};
    use infinidysk_core::{ByteRange, FilePart, MultipartFile, NzbFile, Segment as MetaSegment};
    use infinidysk_nntp::{Downloads, Endpoint, Pool, PoolConfig, Provider, TlsMode};
    use infinidysk_testkit::{Article, Corpus, LoopbackServer, post};
    use tokio::io::{AsyncReadExt, AsyncSeekExt};

    use super::*;

    #[test]
    fn adaptive_read_ahead_only_widens_sustained_large_direct_reads() {
        let adaptive = ReadAhead::Adaptive(60_000_000);
        let fixed = ReadAhead::Fixed(60_000_000);
        let windows =
            |size, connections| adaptive.windows(size, true, connections, 600_000_000, false);
        assert_eq!(windows(3_840_000, 20), (15, 40));
        assert_eq!(windows(4_194_304, 20), (14, 40));
        assert_eq!(windows(716_800, 20), (83, 83));
        assert_eq!(windows(2_097_151, 20), (28, 28));
        assert_eq!(windows(2_097_152, 20), (28, 40));
        assert_eq!(windows(3_840_000, 6), (15, 15));
        assert_eq!(windows(3_840_000, usize::MAX), (15, 46));
        assert_eq!(
            adaptive.windows(3_840_000, true, 20, 80_000_000, false),
            (15, 20)
        );
        assert_eq!(
            adaptive.windows(3_840_000, false, 20, 600_000_000, false),
            (15, 15)
        );
        assert_eq!(
            fixed.windows(3_840_000, true, 20, 600_000_000, false),
            (15, 15)
        );
        assert_eq!(
            fixed.windows(3_840_000, true, 20, 600_000_000, true),
            (40, 40)
        );
        assert_eq!(
            fixed.windows(768_000, true, 20, 600_000_000, true),
            (78, 78)
        );
        assert_eq!(
            ReadAhead::Fixed(0).windows(3_840_000, true, 20, 600_000_000, true),
            (2, 2)
        );
    }

    fn queued(trace: &Trace) -> Vec<u32> {
        trace
            .records()
            .0
            .into_iter()
            .filter_map(|record| match record.event {
                Event::Segment {
                    segment,
                    step: Step::Queued,
                    hedge: false,
                } => Some(segment),
                _ => None,
            })
            .collect()
    }

    fn queued_unique(trace: &Trace) -> Vec<u32> {
        let mut segments = queued(trace);
        segments.sort_unstable();
        segments.dedup();
        segments
    }

    #[tokio::test]
    async fn win_floor_preserves_large_reader_lifecycle() {
        const CHILD: &str = "INFINIDYSK_WF_TEST_CHILD";
        const ARTICLE: usize = 2_097_152;
        const PERMITS: usize = 32;
        if std::env::var_os(CHILD).is_none() {
            tokio::task::spawn_blocking(|| {
                for flags in ["", "win-floor"] {
                    let output = Command::new(std::env::current_exe().unwrap())
                        .args([
                            "--exact",
                            "reader::tests::win_floor_preserves_large_reader_lifecycle",
                            "--nocapture",
                        ])
                        .env(CHILD, flags)
                        .env("INFINIDYSK_EXPERIMENTS", flags)
                        .output()
                        .unwrap();
                    assert!(
                        output.status.success(),
                        "flags={flags:?}\n{}\n{}",
                        String::from_utf8_lossy(&output.stdout),
                        String::from_utf8_lossy(&output.stderr),
                    );
                }
            })
            .await
            .unwrap();
            return;
        }
        let enabled = std::env::var(CHILD).unwrap() == "win-floor";
        assert_eq!(infinidysk_core::experiment("win-floor"), enabled);

        let corpus = Corpus::generate(1025, 40, ARTICLE);
        let server = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let pool = Pool::new(
            endpoint,
            PoolConfig {
                max_connections: 8,
                pipeline_depth: 4,
                idle_timeout: Duration::from_secs(5),
                min_connections: 0,
            },
            Downloads::new(PERMITS),
        )
        .unwrap();
        let client = Arc::new(Client::new([Provider {
            pool,
            key: String::new(),
            name: String::new(),
            priority: 0,
            backbone: None,
        }]));
        let meta = FileMeta::Nzb(NzbFile {
            segments: Segments {
                items: corpus
                    .articles
                    .iter()
                    .map(|article| MetaSegment {
                        id: article.message_id.clone(),
                        size: u32::try_from(ARTICLE).unwrap(),
                        fallbacks: Vec::new(),
                    })
                    .collect(),
                ..Segments::default()
            },
            proof: None,
        });
        let capacity = 4 * ARTICLE;
        let budget = Budget::new(capacity);
        let open = |read_ahead, trace: &Arc<Trace>| {
            Reader::new(
                &meta,
                None,
                &client,
                &budget,
                None,
                read_ahead,
                None,
                infinidysk_stream::DEFAULT_READ_AHEAD_HEDGES,
                0,
                Some(trace),
                None,
            )
            .unwrap()
        };
        let released = || async {
            tokio::time::timeout(Duration::from_secs(10), async {
                while budget.available() != capacity || client.free_permits() != Some(PERMITS) {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("dropped readers release their byte budget and download permits");
        };
        let trace = Arc::new(Trace::new(10_000));
        let read_ahead = u64::try_from(8 * ARTICLE).unwrap();
        let mut reader = open(read_ahead, &trace);
        std::future::poll_fn(|context| {
            let mut first = [0; 1];
            let mut buffer = ReadBuf::new(&mut first);
            assert!(
                Pin::new(&mut reader)
                    .poll_read(context, &mut buffer)
                    .is_pending()
            );
            Poll::Ready(())
        })
        .await;
        assert_eq!(queued(&trace), (0..8).collect::<Vec<_>>(), "opening window");

        // Read far enough that the delivered-byte ramp (2.5x) grows past the 8-segment
        // opening floor, so the win-floor ceiling shows in the window size.
        let mut head = vec![0; 7 * ARTICLE + 1];
        reader.read_exact(&mut head).await.unwrap();
        assert_eq!(head, corpus.data[..head.len()]);
        let count = queued(&trace).len();
        if enabled {
            // The win-floor ceiling (16) lets the ramp widen past the stock prefetch (8).
            assert!(
                (17..=24).contains(&count),
                "win-floor widens the ramped window: {count}"
            );
        } else {
            // The stock prefetch caps the window at 8 ahead of the head (head = 8 here).
            assert!(
                (10..=16).contains(&count),
                "the stock prefetch caps the ramped window: {count}"
            );
        }

        // Both seeks land outside the window (head = 8, next <= 24): a forward seek past
        // the window end and a backward seek before the head, each opening a new window.
        for offset in [30 * ARTICLE + 13, 3 * ARTICLE + 11] {
            let before = queued(&trace).len();
            reader.seek(SeekFrom::Start(offset as u64)).await.unwrap();
            let mut bytes = [0; 64];
            reader.read_exact(&mut bytes).await.unwrap();
            assert_eq!(bytes, corpus.data[offset..offset + bytes.len()]);
            assert_eq!(
                queued(&trace)[before],
                u32::try_from(offset / ARTICLE).unwrap()
            );
        }

        let bounded_trace = Arc::new(Trace::new(10_000));
        let mut bounded = open(read_ahead, &bounded_trace);
        let start = 8 * ARTICLE + 7;
        let mut bytes = [0; 9];
        bounded.set_end((start + bytes.len()) as u64);
        bounded.seek(SeekFrom::Start(start as u64)).await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), bounded.read_exact(&mut bytes))
            .await
            .expect("a reader holding the shared budget does not freeze another")
            .unwrap();
        assert_eq!(bytes, corpus.data[start..start + bytes.len()]);
        assert_eq!(
            queued(&bounded_trace),
            [8],
            "a bounded read queues only its requested segment"
        );
        drop(bounded);
        drop(reader);
        released().await;

        let analysis_trace = Arc::new(Trace::new(10_000));
        let mut analysis = open(0, &analysis_trace).into_strict();
        analysis.set_end((10 * ARTICLE) as u64);
        let mut first = [0; 1];
        analysis.read_exact(&mut first).await.unwrap();
        assert_eq!(first, corpus.data[..1]);
        assert_eq!(
            queued(&analysis_trace),
            [0, 1, 2],
            "analysis keeps a small window"
        );
        drop(analysis);
        released().await;
    }

    const SLICED: usize = 4096;

    /// One posted volume: its articles, its bytes, and the ciphertext range it holds.
    struct Posted {
        articles: Vec<infinidysk_testkit::Article>,
        len: usize,
        cipher: Range<usize>,
    }

    /// Posts `bytes` as a volume of [`SLICED`]-byte articles.
    fn posted(name: &str, bytes: &[u8], cipher: Range<usize>) -> Posted {
        Posted {
            articles: infinidysk_testkit::post(name, name, bytes, SLICED),
            len: bytes.len(),
            cipher,
        }
    }

    fn volume_segments(v: &Posted) -> Segments {
        Segments {
            items: v
                .articles
                .iter()
                .enumerate()
                .map(|(i, a)| MetaSegment {
                    id: a.message_id.clone(),
                    size: u32::try_from(SLICED.min(v.len - i * SLICED)).unwrap(),
                    fallbacks: Vec::new(),
                })
                .collect(),
            sizes_trusted: true,
            ..Segments::default()
        }
    }

    /// The slice for plaintext `s..e` of a member whose ciphertext `cipher` is spread
    /// over `vols`, cut the way the importer cuts it.
    fn slice_of(
        key: &infinidysk_core::crypt::Key,
        iv: [u8; BLOCK],
        cipher: &[u8],
        vols: &[&Posted],
        s: usize,
        e: usize,
    ) -> infinidysk_core::Slice {
        let b = s - s % BLOCK;
        let end = e.next_multiple_of(BLOCK);
        let iv = if b == 0 {
            iv
        } else {
            cipher[b - BLOCK..b].try_into().unwrap()
        };
        let (mut parts, mut at) = (Vec::new(), 0);
        for v in vols {
            let len = v.cipher.len();
            let (lo, hi) = (b.max(at), end.min(at + len));
            if lo < hi {
                parts.push(infinidysk_core::FilePart {
                    segments: volume_segments(v),
                    offset: 0,
                    data: infinidysk_core::ByteRange {
                        start: (v.cipher.start + lo - at) as u64,
                        end: (v.cipher.start + hi - at) as u64,
                    },
                    split_after: false,
                    proof: None,
                });
            }
            at += len;
        }
        infinidysk_core::Slice {
            parts,
            crypt: infinidysk_core::crypt::Crypt {
                key: key.clone(),
                iv,
                size: (e - b) as u64,
            },
            skip: u8::try_from(s - b).unwrap(),
        }
    }

    struct SlicedFixture {
        meta: FileMeta,
        expected: Vec<u8>,
        articles: Vec<infinidysk_testkit::Article>,
        /// File offset where each slice starts.
        starts: Vec<usize>,
        /// Layout index of each slice's first segment.
        first_segments: Vec<u32>,
    }

    /// Three members with their own IVs and two keys. Their plaintext slices start at
    /// 37 (seeded from the ciphertext), 5 (the member IV) and 16 (block aligned); the
    /// second member crosses a volume boundary off the block grid. The ciphertext is
    /// random, so the expected plaintext is what it decrypts to.
    fn sliced_fixture() -> SlicedFixture {
        use infinidysk_core::crypt::Key;
        let random = |seed, len: usize| {
            Corpus::generate(seed, len.div_ceil(SLICED), SLICED).data[..len].to_vec()
        };
        let keys = [
            Key::Aes256([1; 32]),
            Key::Aes256([2; 32]),
            Key::Aes256([1; 32]),
        ];
        let ivs = [[7; BLOCK], [8; BLOCK], [9; BLOCK]];
        let ciphers = [
            random(11, 12 * SLICED),
            random(12, 3 * SLICED + 160),
            random(13, 2 * SLICED),
        ];
        // (start, end) of the file's bytes in each member's plaintext.
        let spans = [
            (37, 12 * SLICED - 40),
            (5, 3 * SLICED + 157),
            (16, 2 * SLICED - 9),
        ];

        let c0 = &ciphers[0];
        let v0 = posted(
            "v0",
            &[random(20, 50), c0.clone(), random(21, 30)].concat(),
            50..50 + c0.len(),
        );
        let c1 = &ciphers[1];
        let cut = 5007;
        let v1a = posted(
            "v1a",
            &[random(22, 11), c1[..cut].to_vec()].concat(),
            11..11 + cut,
        );
        let v1b = posted(
            "v1b",
            &[c1[cut..].to_vec(), random(23, 20)].concat(),
            0..c1.len() - cut,
        );
        let v2 = posted("v2", &ciphers[2], 0..ciphers[2].len());
        let vols: [Vec<&Posted>; 3] = [vec![&v0], vec![&v1a, &v1b], vec![&v2]];

        let (mut slices, mut expected, mut starts, mut first_segments) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut segments = 0;
        for i in 0..3 {
            let (s, e) = spans[i];
            let mut plain = ciphers[i].clone();
            Cipher::new(&keys[i]).decrypt(&mut ivs[i].clone(), &mut plain);
            starts.push(expected.len());
            expected.extend_from_slice(&plain[s..e]);
            first_segments.push(segments);
            for v in &vols[i] {
                segments += u32::try_from(v.articles.len()).unwrap();
            }
            slices.push(slice_of(&keys[i], ivs[i], &ciphers[i], &vols[i], s, e));
        }
        let articles = [v0, v1a, v1b, v2]
            .into_iter()
            .flat_map(|v| v.articles)
            .collect();
        SlicedFixture {
            meta: FileMeta::Sliced(infinidysk_core::SlicedFile { slices }),
            expected,
            articles,
            starts,
            first_segments,
        }
    }

    async fn loopback(articles: Vec<infinidysk_testkit::Article>) -> (LoopbackServer, Arc<Client>) {
        let server = LoopbackServer::start(articles).await.unwrap();
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let pool = Pool::new(
            endpoint,
            PoolConfig {
                max_connections: 4,
                pipeline_depth: 4,
                idle_timeout: Duration::from_secs(5),
                min_connections: 0,
            },
            Downloads::new(32),
        )
        .unwrap();
        let client = Arc::new(Client::new([Provider {
            pool,
            key: String::new(),
            name: String::new(),
            priority: 0,
            backbone: None,
        }]));
        (server, client)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sliced_files_read_the_plaintext_of_every_chain() {
        let fx = sliced_fixture();
        let (_server, client) = loopback(fx.articles.clone()).await;
        let budget = Budget::new(1 << 20);
        let open = || {
            Reader::new(
                &fx.meta,
                None,
                &client,
                &budget,
                None,
                8 * SLICED as u64,
                None,
                infinidysk_stream::DEFAULT_READ_AHEAD_HEDGES,
                0,
                None,
                None,
            )
            .unwrap()
        };
        let len = fx.expected.len();
        assert_eq!(fx.meta.size(), len as u64);

        let mut all = Vec::new();
        open().read_to_end(&mut all).await.unwrap();
        assert!(all == fx.expected, "sequential read");

        // Odd read sizes from starts around every chain boundary.
        let (b1, b2) = (fx.starts[1], fx.starts[2]);
        for start in [
            0,
            1,
            4095,
            b1 - 1,
            b1,
            b1 + 3,
            b1 + 5000,
            b2 - 17,
            b2,
            len - 1,
            len,
        ] {
            let mut reader = open();
            reader.seek(SeekFrom::Start(start as u64)).await.unwrap();
            let mut got = Vec::new();
            for size in [1, 7, 4095, 16, 4097, 33, 15].into_iter().cycle() {
                let mut buf = vec![0; size];
                let n = reader.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&buf[..n]);
            }
            assert!(got == fx.expected[start..], "odd reads from {start}");
        }

        // Seeks forward and back on one handle, and single reads across boundaries.
        let mut reader = open();
        for (at, n) in [
            (b2 + 100, 64),
            (10, 64),
            (b1 - 7, 30),
            (b2 - 1, 2),
            (b1 + 1, 9),
            (b1 - 20, 40),
        ] {
            reader.seek(SeekFrom::Start(at as u64)).await.unwrap();
            let mut buf = vec![0; n];
            reader.read_exact(&mut buf).await.unwrap();
            assert!(buf == fx.expected[at..at + n], "read {n} at {at}");
        }
        reader.seek(SeekFrom::End(-3)).await.unwrap();
        let mut tail = Vec::new();
        reader.read_to_end(&mut tail).await.unwrap();
        assert_eq!(tail, fx.expected[len - 3..]);
        assert_eq!(reader.read(&mut [0; 8]).await.unwrap(), 0, "EOF");

        // A bounded reader still serves a read across the boundary it ends past.
        let mut bounded = open();
        bounded.set_end((b1 + 10) as u64);
        bounded
            .seek(SeekFrom::Start((b1 - 10) as u64))
            .await
            .unwrap();
        let mut buf = [0; 20];
        bounded.read_exact(&mut buf).await.unwrap();
        assert_eq!(buf, fx.expected[b1 - 10..b1 + 10]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn read_ahead_runs_into_the_next_slice_before_the_read_does() {
        let fx = sliced_fixture();
        let (_server, client) = loopback(fx.articles.clone()).await;
        let budget = Budget::new(1 << 20);
        let trace = Arc::new(Trace::new(10_000));
        let mut reader = Reader::new(
            &fx.meta,
            None,
            &client,
            &budget,
            None,
            4 * SLICED as u64,
            None,
            infinidysk_stream::DEFAULT_READ_AHEAD_HEDGES,
            0,
            Some(&trace),
            None,
        )
        .unwrap();
        let next = fx.first_segments[1];
        // Stop one byte before the second slice; no cache, so a queued segment is a fetch.
        let mut head = vec![0; fx.starts[1] - 1];
        reader.read_exact(&mut head).await.unwrap();
        assert!(head == fx.expected[..head.len()]);
        let queued = queued(&trace);
        assert!(
            queued.contains(&next),
            "segment {next} of the next slice is queued before the read reaches it: {queued:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_empty_encrypted_file_opens_and_reads_nothing() {
        let (_server, client) = loopback(Vec::new()).await;
        let budget = Budget::new(1 << 20);
        let meta = FileMeta::Multipart(infinidysk_core::MultipartFile {
            unverified: None,
            parts: Vec::new(),
            crypt: Some(infinidysk_core::crypt::Crypt {
                key: infinidysk_core::crypt::Key::Aes256([1; 32]),
                iv: [2; BLOCK],
                size: 0,
            }),
        });
        let mut reader = Reader::new(
            &meta,
            None,
            &client,
            &budget,
            None,
            0,
            None,
            infinidysk_stream::DEFAULT_READ_AHEAD_HEDGES,
            0,
            None,
            None,
        )
        .unwrap();
        reader.set_end(10);
        let mut all = Vec::new();
        reader.read_to_end(&mut all).await.unwrap();
        assert_eq!(all, Vec::<u8>::new());
        reader.seek(SeekFrom::Start(5)).await.unwrap();
        assert_eq!(reader.read(&mut [0; 4]).await.unwrap(), 0);
    }

    fn segments_of(articles: &[Article], len: usize, article: usize) -> Segments {
        Segments {
            items: articles
                .iter()
                .enumerate()
                .map(|(i, a)| MetaSegment {
                    id: a.message_id.clone(),
                    size: u32::try_from(article.min(len - i * article)).unwrap(),
                    fallbacks: Vec::new(),
                })
                .collect(),
            sizes_trusted: true,
            ..Segments::default()
        }
    }

    #[tokio::test]
    async fn a_stored_ts_member_fills_a_hole_on_the_members_grid() {
        const ARTICLE: usize = 4096;
        let vol1 = Corpus::generate(11, 3, ARTICLE);
        let vol2 = Corpus::generate(12, 3, ARTICLE);
        // The member starts 100 bytes into the first volume and ends 50 bytes before
        // the second; the second volume's second article is gone.
        let a_vol1 = post("vol1", "v1.rar", &vol1.data, ARTICLE);
        let a_vol2 = post("vol2", "v2.rar", &vol2.data, ARTICLE);
        let mut holed = segments_of(&a_vol2, vol2.data.len(), ARTICLE);
        holed.items[1].id = "gone@test".into();
        let server = LoopbackServer::start([a_vol1.clone(), a_vol2.clone()].concat())
            .await
            .unwrap();
        let meta = FileMeta::Multipart(MultipartFile {
            unverified: None,
            parts: vec![
                FilePart {
                    segments: segments_of(&a_vol1, vol1.data.len(), ARTICLE),
                    offset: 0,
                    data: ByteRange {
                        start: 100,
                        end: vol1.data.len() as u64,
                    },
                    split_after: true,
                    proof: None,
                },
                FilePart {
                    segments: holed,
                    offset: 0,
                    data: ByteRange {
                        start: 0,
                        end: vol2.data.len() as u64 - 50,
                    },
                    split_after: false,
                    proof: None,
                },
            ],
            crypt: None,
        });
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let pool = Pool::new(
            endpoint,
            PoolConfig {
                max_connections: 4,
                pipeline_depth: 4,
                idle_timeout: Duration::from_secs(5),
                min_connections: 0,
            },
            Downloads::new(32),
        )
        .unwrap();
        let client = Arc::new(Client::new([Provider {
            pool,
            key: String::new(),
            name: String::new(),
            priority: 0,
            backbone: None,
        }]));
        let budget = Budget::new(1 << 20);
        let mut reader = Reader::new(
            &meta,
            None,
            &client,
            &budget,
            None,
            1 << 20,
            None,
            infinidysk_stream::DEFAULT_READ_AHEAD_HEDGES,
            0,
            None,
            None,
        )
        .unwrap()
        .with_filler(&meta, "x.ts");
        let mut all = Vec::new();
        reader.read_to_end(&mut all).await.unwrap();
        let mut expected = [
            vol1.data[100..].to_vec(),
            vol2.data[..vol2.data.len() - 50].to_vec(),
        ]
        .concat();
        // The hole is the second volume's second article: layout offset 4 * ARTICLE,
        // member offset 3 * ARTICLE - 100 + ARTICLE.
        let at = 3 * ARTICLE - 100 + ARTICLE;
        let fill = Filler::Ts188.fill(at as u64, ARTICLE);
        expected[at..at + ARTICLE].copy_from_slice(&fill);
        assert_eq!(all, expected, "null packets on the member's packet grid");
    }

    #[tokio::test]
    async fn a_deflate_member_decodes_on_read_and_seeks_by_decoding_from_the_start() {
        use infinidysk_core::{ArchiveFile, Codec};
        const ARTICLE: usize = 4096;
        // Patterned plaintext compresses poorly on purpose, so sizes differ clearly.
        let plain: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let mut compressed = Vec::new();
        {
            use std::io::Write as _;
            let mut enc =
                flate2::write::DeflateEncoder::new(&mut compressed, flate2::Compression::fast());
            enc.write_all(&plain).unwrap();
            enc.finish().unwrap();
        }
        let articles = post("vol", "a.zip", &compressed, ARTICLE);
        let server = LoopbackServer::start(articles.clone()).await.unwrap();
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let pool = Pool::new(
            endpoint,
            PoolConfig {
                max_connections: 4,
                pipeline_depth: 4,
                idle_timeout: Duration::from_secs(5),
                min_connections: 0,
            },
            Downloads::new(32),
        )
        .unwrap();
        let client = Arc::new(Client::new([Provider {
            pool,
            key: String::new(),
            name: String::new(),
            priority: 0,
            backbone: None,
        }]));
        let meta = FileMeta::Archive(ArchiveFile {
            parts: vec![FilePart {
                segments: segments_of(&articles, compressed.len(), ARTICLE),
                offset: 0,
                data: ByteRange {
                    start: 0,
                    end: compressed.len() as u64,
                },
                split_after: false,
                proof: None,
            }],
            codec: Codec::Deflate,
            plain: plain.len() as u64,
        });
        let budget = Budget::new(1 << 20);
        let mut reader = Reader::new(
            &meta,
            None,
            &client,
            &budget,
            None,
            1 << 20,
            None,
            infinidysk_stream::DEFAULT_READ_AHEAD_HEDGES,
            0,
            None,
            None,
        )
        .unwrap();
        assert_eq!(meta.size(), plain.len() as u64);
        let mut all = Vec::new();
        reader.read_to_end(&mut all).await.unwrap();
        assert_eq!(all, plain, "deflate member decodes to its plaintext");

        // A backward seek decodes from the member start; a forward read continues.
        let at = 40_000usize;
        reader.seek(SeekFrom::Start(at as u64)).await.unwrap();
        let mut bytes = vec![0; 1_000];
        reader.read_exact(&mut bytes).await.unwrap();
        assert_eq!(bytes, plain[at..at + 1_000]);
        let mut rest = Vec::new();
        reader.read_to_end(&mut rest).await.unwrap();
        assert_eq!(rest, plain[at + 1_000..]);
    }

    /// Pushes `packed` through `decoder` the way `decode_some` does: in `feed`-byte pieces
    /// of compressed input, into `out_len`-byte output buffers.
    fn push_through(
        mut decoder: Decoder,
        packed: &[u8],
        plain: u64,
        feed: usize,
        out_len: usize,
    ) -> Vec<u8> {
        let (mut comp, mut comp_pos, mut eof) = (Vec::new(), 0, false);
        let (mut fed, mut out, mut decoded) = (0, vec![0; out_len], Vec::new());
        while (decoded.len() as u64) < plain {
            if comp_pos >= comp.len() && !decoder.has_output() {
                assert!(!eof, "the member ended before its plaintext size");
                comp.drain(..comp_pos);
                comp_pos = 0;
                let end = (fed + feed).min(packed.len());
                comp.extend_from_slice(&packed[fed..end]);
                eof = end == packed.len();
                fed = end;
            }
            let room = out
                .len()
                .min(usize::try_from(plain - decoded.len() as u64).unwrap());
            let action = if eof {
                lzma_rust2::Action::Finish
            } else {
                lzma_rust2::Action::Run
            };
            let n = match &mut decoder {
                Decoder::Lzma2(stream) => lzma_step(
                    "LZMA2",
                    |input, buf, action| stream.process(input, buf, action),
                    &comp,
                    &mut comp_pos,
                    &mut out[..room],
                    action,
                ),
                Decoder::Lzma(stream) => lzma_step(
                    "LZMA",
                    |input, buf, action| stream.process(input, buf, action),
                    &comp,
                    &mut comp_pos,
                    &mut out[..room],
                    action,
                ),
                _ => panic!("not an LZMA decoder"),
            }
            .unwrap();
            decoded.extend_from_slice(&out[..n]);
        }
        decoded
    }

    #[test]
    fn a_corrupt_lzma2_member_fails_instead_of_stalling() {
        use infinidysk_core::Codec;
        // A control byte no LZMA2 chunk starts with.
        let packed = [0x7f_u8; 64];
        let Decoder::Lzma2(mut stream) = DecodeReader::new_decoder(&Codec::Lzma2Dict(20), 1000)
        else {
            panic!("an LZMA2 decoder");
        };
        let (mut at, mut out) = (0, [0; 100]);
        let result = lzma_step(
            "LZMA2",
            |input, buf, action| stream.process(input, buf, action),
            &packed,
            &mut at,
            &mut out,
            lzma_rust2::Action::Finish,
        );
        assert_eq!(
            result.map_err(|e| e.kind()),
            Err(io::ErrorKind::InvalidData)
        );
    }

    #[test]
    fn lzma_decoders_stream_in_small_pieces_and_never_need_the_whole_member() {
        use infinidysk_core::Codec;
        use std::io::Write as _;
        let plain: Vec<u8> = (0..300_000u32)
            .map(|i| (i.wrapping_mul(i) / 7 % 251) as u8)
            .collect();
        let mut writer =
            lzma_rust2::Lzma2Writer::new(Vec::new(), lzma_rust2::Lzma2Options::with_preset(1));
        writer.write_all(&plain).unwrap();
        let packed = writer.finish().unwrap();
        let size = plain.len() as u64;
        // Legacy members (no recorded dictionary) and members with the 4 MiB property.
        for codec in [Codec::Lzma2, Codec::Lzma2Dict(20)] {
            let decoder = DecodeReader::new_decoder(&codec, size);
            let out = push_through(decoder, &packed, size, 997, 4093);
            assert_eq!(out, plain, "{codec:?}");
        }

        // Raw LZMA with the 7z coder's five property bytes, no end marker needed.
        let options = lzma_rust2::LzmaOptions::with_preset(1);
        let mut writer =
            lzma_rust2::LzmaWriter::new_no_header(Vec::new(), &options, false).unwrap();
        writer.write_all(&plain).unwrap();
        let mut props = vec![writer.props()];
        props.extend_from_slice(&options.dict_size.to_le_bytes());
        let packed = writer.finish().unwrap();
        let decoder = DecodeReader::new_decoder(&Codec::Lzma(props), size);
        assert_eq!(push_through(decoder, &packed, size, 1013, 3001), plain);
    }

    #[tokio::test]
    async fn an_lzma2_member_decodes_on_read_and_seeks_by_decoding_from_the_start() {
        use infinidysk_core::{ArchiveFile, Codec};
        const ARTICLE: usize = 4096;
        let plain: Vec<u8> = (0..100_000u32).map(|i| (i % 253) as u8).collect();
        let compressed = {
            use std::io::Write as _;
            let mut writer =
                lzma_rust2::Lzma2Writer::new(Vec::new(), lzma_rust2::Lzma2Options::with_preset(1));
            writer.write_all(&plain).unwrap();
            writer.finish().unwrap()
        };
        let articles = post("vol", "a.7z", &compressed, ARTICLE);
        let server = LoopbackServer::start(articles.clone()).await.unwrap();
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let pool = Pool::new(
            endpoint,
            PoolConfig {
                max_connections: 4,
                pipeline_depth: 4,
                idle_timeout: Duration::from_secs(5),
                min_connections: 0,
            },
            Downloads::new(32),
        )
        .unwrap();
        let client = Arc::new(Client::new([Provider {
            pool,
            key: String::new(),
            name: String::new(),
            priority: 0,
            backbone: None,
        }]));
        let meta = FileMeta::Archive(ArchiveFile {
            parts: vec![FilePart {
                segments: segments_of(&articles, compressed.len(), ARTICLE),
                offset: 0,
                data: ByteRange {
                    start: 0,
                    end: compressed.len() as u64,
                },
                split_after: false,
                proof: None,
            }],
            codec: Codec::Lzma2,
            plain: plain.len() as u64,
        });
        let budget = Budget::new(1 << 20);
        let mut reader = Reader::new(
            &meta,
            None,
            &client,
            &budget,
            None,
            1 << 20,
            None,
            infinidysk_stream::DEFAULT_READ_AHEAD_HEDGES,
            0,
            None,
            None,
        )
        .unwrap();
        let mut all = Vec::new();
        reader.read_to_end(&mut all).await.unwrap();
        assert_eq!(all, plain, "LZMA2 member decodes to its plaintext");

        let at = 40_000usize;
        reader.seek(SeekFrom::Start(at as u64)).await.unwrap();
        let mut bytes = vec![0; 1_000];
        reader.read_exact(&mut bytes).await.unwrap();
        assert_eq!(bytes, plain[at..at + 1_000]);
    }

    #[tokio::test]
    async fn a_rar_packed_member_decodes_on_read_and_seeks_by_decoding_from_the_start() {
        use infinidysk_core::{ArchiveFile, Codec};
        const ARTICLE: usize = 4096;
        let archive = std::fs::read(format!(
            "{}/../archive/tests/fixtures/Rar4.packed.rar",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap();
        // The reference plaintext of the fixture's packed member, via unrar-rs.
        let plain = {
            let mut rar = unrar_rs::RarArchive::open(Cursor::new(archive.clone())).unwrap();
            let index = rar.find_member_sanitized("BoatModernEnglish.wav").unwrap();
            let mut out = Vec::new();
            rar.by_index(index).unwrap().copy_to(&mut out).unwrap();
            out
        };
        let articles = post("vol", "a.rar", &archive, ARTICLE);
        let server = LoopbackServer::start(articles.clone()).await.unwrap();
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let pool = Pool::new(
            endpoint,
            PoolConfig {
                max_connections: 4,
                pipeline_depth: 4,
                idle_timeout: Duration::from_secs(5),
                min_connections: 0,
            },
            Downloads::new(32),
        )
        .unwrap();
        let client = Arc::new(Client::new([Provider {
            pool,
            key: String::new(),
            name: String::new(),
            priority: 0,
            backbone: None,
        }]));
        let meta = FileMeta::Archive(ArchiveFile {
            parts: vec![FilePart {
                segments: segments_of(&articles, archive.len(), ARTICLE),
                offset: 0,
                data: ByteRange {
                    start: 0,
                    end: archive.len() as u64,
                },
                split_after: false,
                proof: None,
            }],
            codec: Codec::Rar {
                name: "BoatModernEnglish.wav".to_owned(),
                password: None,
            },
            plain: plain.len() as u64,
        });
        let budget = Budget::new(1 << 20);
        let mut reader = Reader::new(
            &meta,
            None,
            &client,
            &budget,
            None,
            1 << 20,
            None,
            infinidysk_stream::DEFAULT_READ_AHEAD_HEDGES,
            0,
            None,
            None,
        )
        .unwrap();
        assert_eq!(meta.size(), plain.len() as u64);
        let mut all = Vec::new();
        reader.read_to_end(&mut all).await.unwrap();
        assert_eq!(all, plain, "RAR member decodes to its plaintext");

        // A backward seek restarts the decoder and decodes forward to the target.
        let at = 30_000usize;
        reader.seek(SeekFrom::Start(at as u64)).await.unwrap();
        let mut bytes = vec![0; 1_000];
        reader.read_exact(&mut bytes).await.unwrap();
        assert_eq!(bytes, plain[at..at + 1_000]);
        let mut rest = Vec::new();
        reader.read_to_end(&mut rest).await.unwrap();
        assert_eq!(rest, plain[at + 1_000..]);
    }

    /// An open-ended read over a stored archive member whose volume layout holds trailing
    /// bytes (a header before and a footer after the member) must stay on the progressive
    /// ramp: the member's logical end is the file's end, even though the inner layout
    /// continues past it. A bounded range still opens the full prefetch at once.
    #[tokio::test]
    async fn open_ended_archive_set_end_preserves_progressive_ramp() {
        const SEG: usize = 750_000;
        const SEG_COUNT: usize = 100;
        let corpus = Corpus::generate(1025, SEG_COUNT, SEG);
        let (_server, client) = loopback(corpus.articles.clone()).await;
        let volume_len = u64::try_from(SEG_COUNT * SEG).unwrap();
        // A stored member with a 128-byte header and a 512-byte trailer inside the volume,
        // so the inner layout continues past the member's logical end.
        let file_len = volume_len - 640;
        let meta = FileMeta::Multipart(MultipartFile {
            unverified: None,
            parts: vec![FilePart {
                segments: Segments {
                    items: corpus
                        .articles
                        .iter()
                        .map(|article| MetaSegment {
                            id: article.message_id.clone(),
                            size: u32::try_from(SEG).unwrap(),
                            fallbacks: Vec::new(),
                        })
                        .collect(),
                    ..Segments::default()
                },
                offset: 0,
                data: ByteRange {
                    start: 128,
                    end: volume_len - 512,
                },
                split_after: false,
                proof: None,
            }],
            crypt: None,
        });
        let budget = Budget::new(128 * 1024 * 1024);
        let open = |trace: &Arc<Trace>| {
            Reader::new(
                &meta,
                None,
                &client,
                &budget,
                None,
                60_000_000,
                None,
                infinidysk_stream::DEFAULT_READ_AHEAD_HEDGES,
                0,
                Some(trace),
                None,
            )
            .unwrap()
            .with_whole_articles()
        };

        // An open-ended GET calls set_end(file_len): the read must stay on the progressive
        // ramp, opening at the 8 MB floor (11 segments of 750 KB), not the full 60 MB.
        let open_trace = Arc::new(Trace::new(10_000));
        let mut open_reader = open(&open_trace);
        open_reader.set_end(file_len);
        open_reader.read_exact(&mut [0; 1]).await.unwrap();
        assert_eq!(
            queued(&open_trace).into_iter().max().unwrap(),
            11,
            "an open-ended archive read must stay on the progressive ramp"
        );
        drop(open_reader);

        // A bounded range (end < file_len) bypasses the ramp and opens the full prefetch.
        let bounded_trace = Arc::new(Trace::new(10_000));
        let mut bounded = open(&bounded_trace);
        bounded.set_end(file_len - 1);
        bounded.read_exact(&mut [0; 1]).await.unwrap();
        assert_eq!(
            queued(&bounded_trace).into_iter().max().unwrap(),
            80,
            "a bounded archive read must open the full prefetch (60 MB / 750 KB)"
        );
    }

    #[tokio::test]
    async fn paced_bounded_read_reaches_parts_and_crypt_readers_without_changing_bytes() {
        const SEG: usize = 750_000;
        const COUNT: usize = 100;
        let corpus = Corpus::generate(1025, COUNT, SEG);
        let (_server, client) = loopback(corpus.articles.clone()).await;
        let articles = corpus.articles.clone();
        let segments = segments_of(&articles, corpus.data.len(), SEG);
        let plain = FilePart {
            segments: segments.clone(),
            offset: 0,
            data: ByteRange {
                start: 0,
                end: corpus.data.len() as u64,
            },
            split_after: false,
            proof: None,
        };
        let key = infinidysk_core::crypt::Key::Aes256([7; 32]);
        let iv = [9; BLOCK];
        let expected = corpus.data.clone();
        let mut encrypted = expected.clone();
        encrypted.resize(encrypted.len().next_multiple_of(BLOCK), 0);
        // CBC-encrypt the fixture so the reader's decrypted bytes are known independently.
        {
            use aes::cipher::{Array, BlockCipherEncrypt as _, KeyInit as _};
            let cipher = aes::Aes256::new(&Array([7; 32]));
            let mut previous = iv;
            for block in encrypted.as_chunks_mut::<BLOCK>().0 {
                for (byte, prior) in block.iter_mut().zip(previous) {
                    *byte ^= prior;
                }
                let block: &mut Array<u8, aes::cipher::consts::U16> = block.into();
                cipher.encrypt_block(block);
                previous.copy_from_slice(block);
            }
        }
        let encrypted_articles = post("paced-crypt", "member.bin", &encrypted, SEG);
        let (_encrypted_server, encrypted_client) = loopback(encrypted_articles.clone()).await;
        let encrypted_meta = FileMeta::Multipart(MultipartFile {
            unverified: None,
            parts: vec![FilePart {
                segments: segments_of(&encrypted_articles, encrypted.len(), SEG),
                offset: 0,
                data: ByteRange {
                    start: 0,
                    end: encrypted.len() as u64,
                },
                split_after: false,
                proof: None,
            }],
            crypt: Some(infinidysk_core::crypt::Crypt {
                key,
                iv,
                size: corpus.data.len() as u64,
            }),
        });
        let plain_meta = FileMeta::Multipart(MultipartFile {
            unverified: None,
            parts: vec![plain],
            crypt: None,
        });
        let budget = Budget::new(128 * 1024 * 1024);
        let open =
            |meta: &FileMeta, client: &Arc<Client>, trace: &Arc<Trace>, pace: Option<&Pace>| {
                let reader = Reader::new(
                    meta,
                    None,
                    client,
                    &budget,
                    None,
                    60_000_000,
                    None,
                    infinidysk_stream::DEFAULT_READ_AHEAD_HEDGES,
                    0,
                    Some(trace),
                    None,
                )
                .unwrap()
                .with_whole_articles();
                match pace {
                    Some(pace) => reader.with_paced_read_ahead(Some(pace)),
                    None => reader,
                }
            };

        for (meta, client, expected_bytes, posted_len) in [
            (
                &plain_meta,
                &client,
                corpus.data.as_slice(),
                corpus.data.len(),
            ),
            (
                &encrypted_meta,
                &encrypted_client,
                expected.as_slice(),
                encrypted.len(),
            ),
        ] {
            let plain_len = expected_bytes.len();
            let mut served = Vec::new();
            let mut windows = Vec::new();
            for paced in [false, true] {
                let pace = Pace::default();
                let trace = Arc::new(Trace::new(10_000));
                let mut reader = open(meta, client, &trace, paced.then_some(&pace));
                reader.set_end(plain_len.saturating_sub(1) as u64);
                let mut bytes = vec![0; 4096];
                reader.read_exact(&mut bytes).await.unwrap();
                served.push(bytes);
                windows.push(queued_unique(&trace).len());
            }
            assert_eq!(served[0], served[1]);
            assert_eq!(served[0], expected_bytes[..4096]);
            let full = (60_000_000 / SEG).max(2).min(posted_len.div_ceil(SEG));
            assert_eq!(windows[0], full + 1, "the default opens the full window");
            let floor = 8_000_000_usize.div_ceil(SEG);
            assert_eq!(windows[1], floor + 1, "the paced window opens at the floor");

            // The next range keeps the grown window although the wrapper's offsets are
            // not the posted layout's. The cut is inside an AES block on purpose.
            let cut = 40 * SEG + 5;
            let pace = Pace::default();
            let range = async |from: usize, take: usize| {
                let trace = Arc::new(Trace::new(10_000));
                let mut reader = open(meta, client, &trace, Some(&pace));
                reader.set_end(plain_len.saturating_sub(1) as u64);
                reader.seek(SeekFrom::Start(from as u64)).await.unwrap();
                let mut bytes = vec![0; take];
                reader.read_exact(&mut bytes).await.unwrap();
                assert_eq!(bytes, expected_bytes[from..from + take]);
                queued_unique(&trace).len()
            };
            range(0, cut).await;
            let next = range(cut, 4096).await;
            assert!(
                next >= (posted_len / SEG) - 40,
                "a consecutive range lost its window: {next}"
            );
            let gap = range(10 * SEG, 4096).await;
            assert!(
                gap <= floor + 2,
                "a range with a gap opens at the floor: {gap}"
            );
        }
    }
}
