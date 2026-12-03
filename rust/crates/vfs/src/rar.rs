//! Streams one RAR-packed member out of an archive set through unrar-rs.
//!
//! unrar-rs decodes on a blocking thread over `Read + Seek` volume readers. Those
//! readers forward every byte request to the async side, which serves them from the
//! posted segments of the set's volumes; decoded plaintext comes back as chunks. A
//! backward seek just restarts the decoder thread and decodes forward again.

use std::io::{self, Read, Seek, SeekFrom, Write};
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use tokio::io::ReadBuf;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::task::JoinHandle;
use unrar_rs::{RarArchive, ReadSeek, VolumeProvider, VolumeProviderError};

/// Which member of the set to decode, and the archive password when the NZB carried one.
#[derive(Debug, Clone)]
pub struct RarSpec {
    pub name: String,
    pub password: Option<String>,
}

/// A byte request from the decoder thread to the async side. `resp` answers on a
/// blocking channel, so each request carries its own. A request being serviced stays
/// in [`RarState::in_flight`] across polls; its `data` accumulates what was read so far.
pub enum Req {
    Read {
        volume: usize,
        pos: u64,
        len: usize,
        data: Vec<u8>,
        resp: std::sync::mpsc::Sender<io::Result<Vec<u8>>>,
    },
    Seek {
        volume: usize,
        pos: u64,
        resp: std::sync::mpsc::Sender<io::Result<()>>,
    },
}

/// Decoder thread output.
pub enum Chunk {
    Data(Vec<u8>),
    Done,
    Failed(String),
}

/// Sync `Read + Seek` over one volume, forwarding to the async side.
struct VolReader {
    volume: usize,
    len: u64,
    pos: u64,
    req: UnboundedSender<Req>,
}

impl VolReader {
    fn ask(&self, req: Req) -> io::Result<()> {
        self.req
            .send(req)
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "rar reader dropped"))
    }
}

impl Read for VolReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let (resp, rx) = std::sync::mpsc::channel();
        self.ask(Req::Read {
            volume: self.volume,
            pos: self.pos,
            len: buf.len(),
            data: Vec::new(),
            resp,
        })?;
        let data = rx
            .recv()
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "rar reader dropped"))??;
        let n = data.len().min(buf.len());
        buf[..n].copy_from_slice(&data[..n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for VolReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let base: i128 = match from {
            SeekFrom::Start(p) => i128::from(p),
            SeekFrom::End(d) => i128::from(self.len) + i128::from(d),
            SeekFrom::Current(d) => i128::from(self.pos) + i128::from(d),
        };
        let pos = u64::try_from(base).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "seek before start of volume")
        })?;
        let (resp, rx) = std::sync::mpsc::channel();
        self.ask(Req::Seek {
            volume: self.volume,
            pos,
            resp,
        })?;
        rx.recv()
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "rar reader dropped"))??;
        self.pos = pos;
        Ok(pos)
    }
}

struct Provider {
    req: UnboundedSender<Req>,
    lens: Vec<u64>,
}

impl VolumeProvider for Provider {
    fn get_volume(&self, index: usize) -> Result<Box<dyn ReadSeek>, VolumeProviderError> {
        let Some(&len) = self.lens.get(index) else {
            return Err(VolumeProviderError::Unavailable {
                volume: index,
                reason: "volume is not part of the set".to_owned(),
            });
        };
        Ok(Box::new(VolReader {
            volume: index,
            len,
            pos: 0,
            req: self.req.clone(),
        }))
    }
}

/// Sends decoded plaintext chunks to the async side.
struct ChunkWriter {
    tx: UnboundedSender<Chunk>,
}

impl Write for ChunkWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.tx
            .send(Chunk::Data(data.to_vec()))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "rar reader dropped"))?;
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The decoder thread's channels plus its handle. Dropping aborts the thread.
pub struct RarState {
    out: UnboundedReceiver<Chunk>,
    req: UnboundedReceiver<Req>,
    task: JoinHandle<()>,
    pending: Vec<u8>,
    pending_pos: usize,
    /// The request currently being serviced; kept across polls so an in-flight
    /// segment read is driven to completion.
    in_flight: Option<Req>,
    /// Set when the member's plaintext ended.
    pub done: bool,
}

impl RarState {
    /// Starts the decoder thread for `spec`; `lens[v]` is the byte length of volume `v`.
    pub fn start(spec: RarSpec, lens: Vec<u64>) -> Self {
        let (out_tx, out_rx) = unbounded_channel();
        let (req_tx, req_rx) = unbounded_channel();
        let task = tokio::task::spawn_blocking(move || {
            let result = (|| {
                let provider = Provider {
                    req: req_tx.clone(),
                    lens,
                };
                let first = VolReader {
                    volume: 0,
                    len: provider.lens.first().copied().unwrap_or(0),
                    pos: 0,
                    req: req_tx.clone(),
                };
                let mut archive = match &spec.password {
                    Some(password) => RarArchive::open_with_password(first, password),
                    None => RarArchive::open(first),
                }
                .map_err(|e| e.to_string())?;
                let index = archive
                    .find_member_sanitized(&spec.name)
                    .ok_or_else(|| format!("member {:?} not found in the archive", spec.name))?;
                let entry = archive
                    .by_index_via(index, &provider)
                    .map_err(|e| e.to_string())?;
                let mut writer = ChunkWriter { tx: out_tx.clone() };
                entry.copy_to(&mut writer).map_err(|e| e.to_string())?;
                Ok::<_, String>(())
            })();
            match result {
                Ok(()) => {
                    let _ = out_tx.send(Chunk::Done);
                }
                Err(e) => {
                    let _ = out_tx.send(Chunk::Failed(e));
                }
            }
        });
        Self {
            out: out_rx,
            req: req_rx,
            task,
            pending: Vec::new(),
            pending_pos: 0,
            in_flight: None,
            done: false,
        }
    }

    /// Restarts decoding from the archive start (a backward seek).
    pub fn reset(&mut self, spec: RarSpec, lens: Vec<u64>) {
        self.task.abort();
        *self = Self::start(spec, lens);
    }
}

impl Drop for RarState {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The async byte source the decoder thread's requests are served from. Positions are
/// offsets in the concatenated volume stream.
pub trait RarSource {
    fn poll_seek(&mut self, cx: &mut Context<'_>, pos: u64) -> Poll<io::Result<()>>;
    fn poll_read(&mut self, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>>;
}

/// Drives the in-flight request to its next step from `src`; `vol_at[v]` is volume
/// `v`'s offset in the concatenated stream. The request stays in the state, so a
/// pending segment read is polled again when it completes. Returns `Ok(true)` when
/// the response was sent.
fn service<S: RarSource + ?Sized>(
    src: &mut S,
    vol_at: &[u64],
    req: &mut Req,
    cx: &mut Context<'_>,
) -> Poll<io::Result<bool>> {
    match req {
        Req::Read {
            volume,
            pos,
            len,
            data,
            resp,
        } => {
            let Some(&base) = vol_at.get(*volume) else {
                let _ = resp.send(Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "volume is not part of the set",
                )));
                return Poll::Ready(Ok(true));
            };
            // Seek only before the first byte: on a re-driven request the source is
            // already positioned and `data` holds what was read since.
            if data.is_empty() {
                ready!(src.poll_seek(cx, base + *pos))?;
            }
            let mut scratch = vec![0u8; (*len - data.len()).clamp(1, 64 * 1024)];
            while data.len() < *len {
                let want = (*len - data.len()).min(scratch.len());
                let mut buf = ReadBuf::new(&mut scratch[..want]);
                ready!(src.poll_read(cx, &mut buf))?;
                let filled = buf.filled().len();
                if filled == 0 {
                    break; // end of the posted bytes
                }
                data.extend_from_slice(buf.filled());
            }
            let data = std::mem::take(data);
            let _ = resp.send(Ok(data));
            Poll::Ready(Ok(true))
        }
        Req::Seek { volume, pos, resp } => {
            let Some(&base) = vol_at.get(*volume) else {
                let _ = resp.send(Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "volume is not part of the set",
                )));
                return Poll::Ready(Ok(true));
            };
            ready!(src.poll_seek(cx, base + *pos))?;
            let _ = resp.send(Ok(()));
            Poll::Ready(Ok(true))
        }
    }
}

/// Pumps decoded plaintext into `buf` and services the decoder thread's byte requests
/// from `src`. `pos` counts plaintext handed out. Returns `Ok(true)` once the member
/// is fully decoded.
pub fn poll_pump<S: RarSource + ?Sized>(
    src: &mut S,
    vol_at: &[u64],
    st: &mut RarState,
    pos: &mut u64,
    cx: &mut Context<'_>,
    buf: &mut ReadBuf<'_>,
) -> Poll<io::Result<bool>> {
    let start = *pos;
    loop {
        if buf.remaining() == 0 {
            return Poll::Ready(Ok(false));
        }
        if st.pending_pos < st.pending.len() {
            let n = (st.pending.len() - st.pending_pos).min(buf.remaining());
            buf.put_slice(&st.pending[st.pending_pos..st.pending_pos + n]);
            st.pending_pos += n;
            *pos += n as u64;
            if st.pending_pos == st.pending.len() {
                st.pending.clear();
                st.pending_pos = 0;
            }
            continue;
        }
        match st.out.poll_recv(cx) {
            Poll::Ready(Some(Chunk::Data(data))) => {
                let n = data.len().min(buf.remaining());
                buf.put_slice(&data[..n]);
                *pos += n as u64;
                if n < data.len() {
                    st.pending = data[n..].to_vec();
                    st.pending_pos = 0;
                }
            }
            Poll::Ready(Some(Chunk::Done)) => {
                st.done = true;
                return Poll::Ready(Ok(true));
            }
            Poll::Ready(Some(Chunk::Failed(e))) => {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("RAR member: {e}"),
                )));
            }
            Poll::Ready(None) => {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "rar decoder thread ended",
                )));
            }
            Poll::Pending => {
                if st.in_flight.is_none() {
                    match st.req.poll_recv(cx) {
                        Poll::Ready(Some(req)) => st.in_flight = Some(req),
                        Poll::Ready(None) => {
                            return Poll::Ready(Err(io::Error::new(
                                io::ErrorKind::UnexpectedEof,
                                "rar decoder thread ended",
                            )));
                        }
                        Poll::Pending => {
                            // Nothing more available right now: report any progress
                            // made this poll, else wait.
                            if *pos > start {
                                return Poll::Ready(Ok(false));
                            }
                            return Poll::Pending;
                        }
                    }
                }
                let in_flight = st.in_flight.as_mut().expect("set above");
                if ready!(service(src, vol_at, in_flight, cx))? {
                    st.in_flight = None;
                }
            }
        }
    }
}

/// Implements [`RarSource`] for a reader with `AsyncRead + AsyncSeek`.
pub struct AsyncSource<R>(pub R);

impl<R: tokio::io::AsyncRead + tokio::io::AsyncSeek + Unpin> RarSource for AsyncSource<R> {
    fn poll_seek(&mut self, cx: &mut Context<'_>, pos: u64) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).start_seek(SeekFrom::Start(pos))?;
        Pin::new(&mut self.0)
            .poll_complete(cx)
            .map(|r| r.map(|_| ()))
    }

    fn poll_read(&mut self, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}
