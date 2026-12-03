//! Bound publication waits to the HTTP chunks still owned by the transport.

use std::io;
use std::sync::{Arc, Mutex, PoisonError};

use bytes::{Bytes, BytesMut};
use infinidysk_vfs::{ReadFence, ReadLease};
use tokio::io::{AsyncRead, AsyncReadExt};

/// Chunk buffers kept per response, at most; a buffer goes back when its chunk is
/// dropped, so a response the transport consumes one chunk at a time allocates nothing
/// after the first few.
const MAX_BUFFERS: usize = 4;

/// Owns a chunk's buffer while the transport holds the chunk; the buffer returns to the
/// response's pool when the last slice of the chunk is dropped.
struct Chunk {
    buf: BytesMut,
    len: usize,
    home: Arc<Mutex<Vec<BytesMut>>>,
    _lease: Option<ReadLease>,
}

impl AsRef<[u8]> for Chunk {
    fn as_ref(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

impl Drop for Chunk {
    fn drop(&mut self) {
        let mut home = self.home.lock().unwrap_or_else(PoisonError::into_inner);
        if home.len() < MAX_BUFFERS {
            home.push(std::mem::take(&mut self.buf));
        }
    }
}

/// Gives a buffer back to the response's pool.
fn return_buf(home: &Arc<Mutex<Vec<BytesMut>>>, buf: BytesMut) {
    let mut pool = home.lock().unwrap_or_else(PoisonError::into_inner);
    if pool.len() < MAX_BUFFERS {
        pool.push(buf);
    }
}

pub(crate) async fn chunk<R: AsyncRead + Unpin>(
    reader: &mut R,
    fence: Option<&ReadFence>,
    home: &Arc<Mutex<Vec<BytesMut>>>,
) -> io::Result<Option<Bytes>> {
    let lease = match fence {
        Some(fence) => Some(fence.read().await?),
        None => None,
    };
    let mut buf = home
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .pop()
        .unwrap_or_else(|| BytesMut::with_capacity(super::CHUNK));
    buf.clear();
    buf.reserve(super::CHUNK);
    if reader.read_buf(&mut buf).await? == 0 {
        return_buf(home, buf);
        return Ok(None);
    }
    let len = buf.len();
    Ok(Some(Bytes::from_owner(Chunk {
        buf,
        len,
        home: Arc::clone(home),
        _lease: lease,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use infinidysk_core::ItemId;
    use infinidysk_db::Db;
    use infinidysk_nntp::Client;
    use infinidysk_stream::Budget;
    use infinidysk_vfs::Vfs;
    use std::io::Cursor;
    use std::sync::Arc;
    use std::time::Duration;

    #[tokio::test]
    async fn chunk_slices_hold_admission_but_the_http_stream_does_not() {
        let vfs = Vfs::new(
            Db::connect("sqlite::memory:").await.unwrap(),
            Arc::new(Client::new([])),
            Budget::new(1),
            0,
            "/mnt",
        );
        let fence = vfs.read_fence(ItemId::new());
        let pool = Arc::new(Mutex::new(Vec::new()));
        let mut reader = Cursor::new(vec![7; 2 * super::super::CHUNK]);
        let data = chunk(&mut reader, Some(&fence), &pool)
            .await
            .unwrap()
            .unwrap();
        let slice = data.slice(1..3);
        drop(data);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), fence.write())
                .await
                .is_err()
        );
        drop(slice);
        let mut publication = fence.write().await;
        publication
            .retire()
            .unwrap()
            .acknowledge_after(async { Ok(()) })
            .await
            .unwrap();
        drop(publication);
        assert!(
            chunk(&mut reader, Some(&fence), &pool)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            chunk(&mut reader, Some(&fence), &pool)
                .await
                .unwrap()
                .is_none()
        );
        drop(fence.write().await);
    }
}
