//! Serves a Matroska file's filled gaps as EBML `Void` elements, so a strict player skips
//! the damage and plays on (#1373). The planner is [`infinidysk_core::mkv_voids`]; this
//! reader finds the gap, gives the planner the bytes around it, and remembers the answer so
//! that every read of the gap returns the same bytes.

use std::future::Future;
use std::io::{self, SeekFrom};
use std::ops::Range;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};

use infinidysk_core::{ItemId, mkv_voids};
use infinidysk_stream::{GapPlan, Gaps};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncSeek, AsyncSeekExt as _, ReadBuf};

use crate::{Error, Reader};

/// A gap longer than this is left as it was filled.
const MAX_GAP: u64 = 16 << 20;
/// How far the cluster before a gap is searched for, widening as needed.
const BEFORE: [u64; 2] = [1 << 20, 16 << 20];
/// How far the next element after a gap is searched for.
const AFTER: [u64; 3] = [256 << 10, 4 << 20, 16 << 20];

/// Opens a second reader over the same file, to read what surrounds a gap.
pub(crate) type Surroundings = Arc<dyn Fn() -> Result<Reader, Error> + Send + Sync>;

/// A settled gap: where it starts and what it is served as.
type Plan = (u64, Arc<GapPlan>);

pub struct VoidReader {
    inner: Reader,
    surroundings: Surroundings,
    gaps: Arc<Gaps>,
    len: u64,
    /// Names the file in the log.
    item: ItemId,
    pos: u64,
    /// Where `inner` stands.
    inner_pos: u64,
    planning: Option<Pin<Box<dyn Future<Output = Plan> + Send>>>,
}

impl VoidReader {
    pub(crate) fn new(
        inner: Reader,
        surroundings: Surroundings,
        gaps: Arc<Gaps>,
        len: u64,
        item: ItemId,
    ) -> Self {
        Self {
            inner,
            surroundings,
            gaps,
            len,
            item,
            pos: 0,
            inner_pos: 0,
            planning: None,
        }
    }

    pub(crate) fn set_end(&mut self, end: u64) {
        self.inner.set_end(end);
    }

    /// The measured length of the file, when the inner reader knows one.
    pub(crate) fn effective_len(&self) -> Option<u64> {
        self.inner.effective_len()
    }

    fn len(&self) -> u64 {
        self.effective_len().unwrap_or(self.len)
    }

    /// Copies what `plan` holds from the current position on.
    fn serve(&mut self, (start, plan): &Plan, buf: &mut ReadBuf<'_>, most: usize) {
        let from = self.pos - start;
        let rest = usize::try_from(plan.len().saturating_sub(from)).unwrap_or(usize::MAX);
        let n = rest.min(most).min(buf.remaining());
        plan.fill(from, buf.initialize_unfilled_to(n));
        buf.advance(n);
        self.pos += n as u64;
    }

    fn read_into(&mut self, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        if self.pos >= self.len() || buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        if self.planning.is_none() {
            if self.inner_pos != self.pos {
                Pin::new(&mut self.inner).start_seek(SeekFrom::Start(self.pos))?;
                self.inner_pos = ready!(Pin::new(&mut self.inner).poll_complete(cx))?;
            }
            // The inner read comes first: it finds the hole and counts the damage.
            let mut read = ReadBuf::new(buf.initialize_unfilled());
            ready!(Pin::new(&mut self.inner).poll_read(cx, &mut read))?;
            let n = read.filled().len();
            self.inner_pos += n as u64;
            let hole = (n > 0).then(|| self.inner.hole_at(self.pos)).flatten();
            let Some(hole) = hole else {
                buf.advance(n);
                self.pos += n as u64;
                return Poll::Ready(Ok(()));
            };
            if let Some(plan) = self.gaps.plan_at(self.pos) {
                self.serve(&plan, buf, n);
                return Poll::Ready(Ok(()));
            }
            self.planning = Some(Box::pin(plan_gap(
                Arc::clone(&self.surroundings),
                Arc::clone(&self.gaps),
                hole,
                self.len(),
                self.item,
            )));
        }
        let Some(planning) = &mut self.planning else {
            return Poll::Ready(Ok(()));
        };
        let plan = ready!(planning.as_mut().poll(cx));
        self.planning = None;
        self.serve(&plan, buf, usize::MAX);
        Poll::Ready(Ok(()))
    }
}

/// Reads `range` of the file.
async fn read(reader: &mut Reader, range: Range<u64>) -> io::Result<Vec<u8>> {
    let len = usize::try_from(range.end - range.start).map_err(io::Error::other)?;
    let mut bytes = vec![0; len];
    reader.set_end(range.end);
    reader.seek(SeekFrom::Start(range.start)).await?;
    reader.read_exact(&mut bytes).await?;
    Ok(bytes)
}

/// `hole` grown over the missing segments next to it.
async fn whole_gap(reader: &mut Reader, mut gap: Range<u64>, len: u64) -> io::Result<Range<u64>> {
    while gap.start > 0 && gap.end - gap.start <= MAX_GAP {
        // Reading a byte is what finds out whether its segment is there.
        read(reader, gap.start - 1..gap.start).await?;
        let Some(hole) = reader.hole_at(gap.start - 1) else {
            break;
        };
        gap.start = hole.start;
    }
    while gap.end < len && gap.end - gap.start <= MAX_GAP {
        read(reader, gap.end..gap.end + 1).await?;
        let Some(hole) = reader.hole_at(gap.end) else {
            break;
        };
        gap.end = hole.end;
    }
    Ok(gap)
}

/// What to serve for `gap`, or why it stays zeros.
async fn voids(reader: &mut Reader, gap: &Range<u64>, len: u64) -> Result<Vec<u8>, String> {
    let size = usize::try_from(gap.end - gap.start).map_err(|e| e.to_string())?;
    if gap.end - gap.start > MAX_GAP {
        return Err("the gap is too long".to_owned());
    }
    let mut before = None;
    for window in BEFORE {
        let from = gap.start.saturating_sub(window);
        let mut bytes = read(reader, from..gap.start)
            .await
            .map_err(|e| e.to_string())?;
        if let Some(cluster) = mkv_voids::last_cluster(&bytes) {
            before = Some(bytes.split_off(cluster));
            break;
        }
        if from == 0 {
            break;
        }
    }
    let before = before.ok_or("no cluster before the gap")?;
    for window in AFTER {
        let to = gap.end.saturating_add(window).min(len);
        let after = read(reader, gap.end..to).await.map_err(|e| e.to_string())?;
        if let Some(planned) = mkv_voids::plan(&before, size, &after) {
            return Ok(planned);
        }
        if to == len {
            break;
        }
    }
    Err("no safe rewrite".to_owned())
}

/// Finds the whole gap around `hole` and settles what it is served as. Zeros, which the
/// gap was filled with, whenever no safe rewrite can be had: playback goes on as before.
async fn plan_gap(
    surroundings: Surroundings,
    gaps: Arc<Gaps>,
    hole: Range<u64>,
    len: u64,
    item: ItemId,
) -> Plan {
    let found = async {
        let mut reader = surroundings().map_err(|e| e.to_string())?;
        let gap = whole_gap(&mut reader, hole.clone(), len)
            .await
            .map_err(|e| e.to_string())?;
        Ok::<_, String>((reader, gap))
    };
    let (mut reader, gap) = match found.await {
        Ok(found) => found,
        // Settled for the part known to be missing, so every read of it gets the same
        // bytes; a gap found to be longer is planned again.
        Err(reason) => {
            let start = hole.start;
            let (plan, first) = gaps.settle(start, GapPlan::zeros(hole.end - start));
            if first {
                tracing::warn!(%item, start, reason, "serving a gap as zeros");
            }
            return (start, plan);
        }
    };
    let size = gap.end - gap.start;
    if let Some((start, settled)) = gaps.plan_at(gap.start)
        && start + settled.len() >= gap.end
    {
        return (start, settled);
    }
    let (planned, reason) = match voids(&mut reader, &gap, len).await {
        Ok(planned) => (GapPlan::new(&planned), None),
        Err(reason) => (GapPlan::zeros(size), Some(reason)),
    };
    let (plan, first) = gaps.settle(gap.start, planned);
    if first {
        let start = gap.start;
        if let Some(reason) = reason {
            tracing::warn!(%item, start, size, reason, "serving a gap as zeros");
        } else {
            tracing::info!(%item, start, size, "serving a gap as Matroska void elements");
        }
    }
    (gap.start, plan)
}

impl VoidReader {
    /// The reader without the rewrite.
    pub(crate) fn into_inner(self) -> Reader {
        self.inner
    }
}

impl AsyncRead for VoidReader {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.get_mut().read_into(cx, buf)
    }
}

impl AsyncSeek for VoidReader {
    fn start_seek(mut self: Pin<&mut Self>, position: SeekFrom) -> io::Result<()> {
        let pos = match position {
            SeekFrom::Start(pos) => Some(pos),
            SeekFrom::End(delta) => self.len().checked_add_signed(delta),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek before start of file"))?;
        if pos != self.pos {
            // The gap being planned may not be where the read goes now.
            self.planning = None;
            self.pos = pos;
        }
        Ok(())
    }

    fn poll_complete(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<u64>> {
        Poll::Ready(Ok(self.pos))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use infinidysk_core::{
        ByteRange, FileMeta, FilePart, MultipartFile, NzbFile, Segment as MetaSegment, Segments,
    };
    use infinidysk_nntp::{Client, Downloads, Endpoint, Pool, PoolConfig, Provider, TlsMode};
    use infinidysk_stream::Budget;
    use infinidysk_testkit::{Article, LoopbackServer, post};
    use tokio::io::{AsyncReadExt, AsyncSeekExt};

    use super::*;

    const ARTICLE: usize = 4096;

    fn el(id: &[u8], payload: &[u8]) -> Vec<u8> {
        let size = u32::try_from(payload.len()).unwrap() | 0x1000_0000;
        [id, &size.to_be_bytes(), payload].concat()
    }

    /// Clusters of `SimpleBlock`s, so the file has element headers to damage.
    fn matroska() -> Vec<u8> {
        let mut file = el(&[0x1A, 0x45, 0xDF, 0xA3], &[0x55; 20]);
        for c in 0..8_u8 {
            let mut children = el(&[0xE7], &[c]);
            for b in 0..6_u8 {
                let mut block = vec![0x81, 0, b, 0x80];
                block.extend(
                    (0..700_u32).map(|i| u8::try_from((i + u32::from(c)) % 250).unwrap() + 1),
                );
                children.extend(el(&[0xA3], &block));
            }
            file.extend(el(&[0x1F, 0x43, 0xB6, 0x75], &children));
        }
        file
    }

    /// `file` as it should be served with the bytes in `gap` missing.
    fn voided(file: &[u8], gap: std::ops::Range<usize>) -> Vec<u8> {
        let cluster = mkv_voids::last_cluster(&file[..gap.start]).unwrap();
        let planned = mkv_voids::plan(&file[cluster..gap.start], gap.len(), &file[gap.end..])
            .expect("a plan");
        assert!(planned.contains(&0xEC), "the gap needs a Void");
        let mut expected = file.to_vec();
        expected[gap].copy_from_slice(&planned);
        expected
    }

    fn segments(articles: &[Article], len: usize, missing: &[usize]) -> Segments {
        Segments {
            items: articles
                .iter()
                .enumerate()
                .map(|(i, a)| MetaSegment {
                    id: if missing.contains(&i) {
                        format!("gone{i}@test")
                    } else {
                        a.message_id.clone()
                    },
                    size: u32::try_from(ARTICLE.min(len - i * ARTICLE)).unwrap(),
                    fallbacks: Vec::new(),
                })
                .collect(),
            sizes_trusted: true,
            ..Segments::default()
        }
    }

    async fn serve(articles: Vec<Article>) -> (LoopbackServer, Arc<Client>) {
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

    fn open_plain(
        meta: &Arc<FileMeta>,
        client: &Arc<Client>,
        gaps: &Arc<Gaps>,
    ) -> Result<Reader, Error> {
        Ok(Reader::new(
            meta,
            None,
            client,
            &Budget::new(1 << 20),
            None,
            1 << 16,
            None,
            infinidysk_stream::DEFAULT_READ_AHEAD_HEDGES,
            0,
            None,
            None,
        )?
        .with_filler(meta, "x.mkv")
        .with_gaps(Arc::clone(gaps)))
    }

    /// A reader as playback builds it, sharing `gaps` with the file's other readers.
    fn open(meta: &Arc<FileMeta>, client: &Arc<Client>, gaps: &Arc<Gaps>) -> Reader {
        let inner = open_plain(meta, client, gaps).unwrap();
        let (around, client, shared) = (Arc::clone(meta), Arc::clone(client), Arc::clone(gaps));
        Reader::Voids(Box::new(VoidReader::new(
            inner,
            Arc::new(move || open_plain(&around, &client, &shared).map(Reader::uncounted)),
            Arc::clone(gaps),
            meta.size(),
            ItemId::new(),
        )))
    }

    async fn all(reader: &mut Reader) -> Vec<u8> {
        let mut out = Vec::new();
        reader.read_to_end(&mut out).await.unwrap();
        out
    }

    fn plain_meta(articles: &[Article], len: usize, missing: &[usize]) -> Arc<FileMeta> {
        Arc::new(FileMeta::Nzb(NzbFile {
            segments: segments(articles, len, missing),
            proof: None,
        }))
    }

    #[tokio::test]
    async fn a_missing_article_is_served_as_void_elements_the_same_on_every_read() {
        let file = matroska();
        let articles = post("mkv", "x.mkv", &file, ARTICLE);
        let (_server, client) = serve(articles.clone()).await;
        let meta = plain_meta(&articles, file.len(), &[3]);
        let gap = 3 * ARTICLE..4 * ARTICLE;
        let expected = voided(&file, gap.clone());
        let gaps = Arc::<Gaps>::default();
        assert_eq!(all(&mut open(&meta, &client, &gaps)).await, expected);

        // Ranges that start and end inside the gap, split inside the Void's header too.
        let first = expected[gap.clone()]
            .iter()
            .position(|&b| b == 0xEC)
            .unwrap()
            + gap.start;
        for gaps in [Arc::clone(&gaps), Arc::default()] {
            let mut reader = open(&meta, &client, &gaps);
            for (from, len) in [
                (first, 2),
                (first + 2, 900),
                (gap.start + 7, ARTICLE),
                (gap.end - 3, 10),
                (first, 1),
            ] {
                reader.seek(SeekFrom::Start(from as u64)).await.unwrap();
                let mut got = vec![0; len];
                reader.read_exact(&mut got).await.unwrap();
                assert_eq!(got, expected[from..from + len], "{from}+{len}");
            }
        }
    }

    #[tokio::test]
    async fn adjacent_missing_articles_are_one_gap_from_wherever_the_read_starts() {
        let file = matroska();
        let articles = post("mkv", "x.mkv", &file, ARTICLE);
        let (_server, client) = serve(articles.clone()).await;
        let meta = plain_meta(&articles, file.len(), &[3, 4]);
        let expected = voided(&file, 3 * ARTICLE..5 * ARTICLE);
        let mut reader = open(&meta, &client, &Arc::default());
        reader
            .seek(SeekFrom::Start(4 * ARTICLE as u64 + 9))
            .await
            .unwrap();
        assert_eq!(all(&mut reader).await, expected[4 * ARTICLE + 9..]);
        assert_eq!(
            all(&mut open(&meta, &client, &Arc::default())).await,
            expected
        );
    }

    #[tokio::test]
    async fn a_stored_member_with_a_gap_at_a_volume_border_is_voided_in_member_offsets() {
        let file = matroska();
        // The member starts 100 bytes into the first volume and continues in the second.
        let split = 3 * ARTICLE - 100;
        let vol1 = [vec![9; 100], file[..split].to_vec()].concat();
        let vol2 = file[split..].to_vec();
        let a1 = post("vol1", "v1.rar", &vol1, ARTICLE);
        let a2 = post("vol2", "v2.rar", &vol2, ARTICLE);
        let (_server, client) = serve([a1.clone(), a2.clone()].concat()).await;
        let meta = Arc::new(FileMeta::Multipart(MultipartFile {
            unverified: None,
            parts: vec![
                FilePart {
                    segments: segments(&a1, vol1.len(), &[2]),
                    offset: 0,
                    data: ByteRange {
                        start: 100,
                        end: vol1.len() as u64,
                    },
                    split_after: true,
                    proof: None,
                },
                FilePart {
                    segments: segments(&a2, vol2.len(), &[0]),
                    offset: 0,
                    data: ByteRange {
                        start: 0,
                        end: vol2.len() as u64,
                    },
                    split_after: false,
                    proof: None,
                },
            ],
            crypt: None,
        }));
        // The last article of the first volume and the first of the second.
        let expected = voided(&file, 2 * ARTICLE - 100..split + ARTICLE);
        assert_eq!(
            all(&mut open(&meta, &client, &Arc::default())).await,
            expected
        );
    }

    #[tokio::test]
    async fn an_earlier_shorter_plan_never_ends_the_file_early() {
        let file = matroska();
        let articles = post("mkv", "x.mkv", &file, ARTICLE);
        let (_server, client) = serve(articles.clone()).await;
        let meta = plain_meta(&articles, file.len(), &[3, 4]);
        let gaps = Arc::<Gaps>::default();
        // Settled while only the first of the two missing articles was known to be gone.
        gaps.settle(3 * ARTICLE as u64, GapPlan::zeros(ARTICLE as u64));
        let mut reader = open(&meta, &client, &gaps);
        reader
            .seek(SeekFrom::Start(4 * ARTICLE as u64 + 9))
            .await
            .unwrap();
        assert_eq!(all(&mut reader).await.len(), file.len() - (4 * ARTICLE + 9));
    }

    #[tokio::test]
    async fn a_failure_to_read_around_a_gap_serves_zeros() {
        let file = matroska();
        let articles = post("mkv", "x.mkv", &file, ARTICLE);
        let (_server, client) = serve(articles.clone()).await;
        let meta = plain_meta(&articles, file.len(), &[3]);
        let gaps = Arc::<Gaps>::default();
        let inner = open_plain(&meta, &client, &gaps).unwrap();
        let mut reader = Reader::Voids(Box::new(VoidReader::new(
            inner,
            Arc::new(|| Err(Error::ShuttingDown)),
            Arc::clone(&gaps),
            meta.size(),
            ItemId::new(),
        )));
        let mut expected = file.clone();
        expected[3 * ARTICLE..4 * ARTICLE].fill(0);
        assert_eq!(all(&mut reader).await, expected);
        // A later reader that could plan gets the same bytes.
        let mut again = open(&meta, &client, &gaps);
        assert_eq!(all(&mut again).await, expected);
    }

    #[tokio::test]
    async fn a_strict_reader_fails_on_a_gap_instead_of_rewriting_it() {
        let file = matroska();
        let articles = post("mkv", "x.mkv", &file, ARTICLE);
        let (_server, client) = serve(articles.clone()).await;
        let meta = plain_meta(&articles, file.len(), &[3]);
        let mut reader = open(&meta, &client, &Arc::default()).into_strict();
        assert!(reader.read_to_end(&mut Vec::new()).await.is_err());
    }
}
