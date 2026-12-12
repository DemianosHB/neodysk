use reqwest::Response;

use crate::Error;

/// Reads the body with a hard limit. A `Content-Length` above `max` is rejected before the
/// stream is read. Otherwise the running total is checked per chunk, so the read stops as
/// soon as `max` is exceeded and never buffers more than `max` bytes.
///
/// A framing or decode error (for example the server closing early) reads as end of stream:
/// fewer bytes than announced is not an error here. Garbage fails later at parse.
///
/// # Errors
///
/// [`Error::TooLarge`] when the limit is exceeded, [`Error::Transport`] on a connection
/// failure.
pub async fn read_bounded(resp: Response, max: u64) -> Result<Vec<u8>, Error> {
    read(resp, max, true).await
}

/// Like [`read_bounded`], but a body that ends early or fails to decode is an error, so a
/// truncated answer is never taken for a complete one. For documents where a missing tail
/// changes the meaning, such as a list that is synced as the full set of entries.
///
/// # Errors
///
/// [`Error::TooLarge`] when the limit is exceeded, [`Error::Transport`] on any failure
/// while the body is read.
pub async fn read_complete(resp: Response, max: u64) -> Result<Vec<u8>, Error> {
    read(resp, max, false).await
}

async fn read(mut resp: Response, max: u64, early_end_is_eof: bool) -> Result<Vec<u8>, Error> {
    let declared = resp.content_length();
    if let Some(d) = declared
        && d > max
    {
        return Err(Error::TooLarge {
            max_bytes: max,
            declared_bytes: Some(d),
        });
    }
    let mut buf = Vec::new();
    loop {
        let chunk = match resp.chunk().await {
            Ok(chunk) => chunk,
            Err(e) if early_end_is_eof && (e.is_body() || e.is_decode()) => break,
            Err(_) => return Err(Error::Transport),
        };
        let Some(chunk) = chunk else { break };
        if buf.len() as u128 + chunk.len() as u128 > u128::from(max) {
            return Err(Error::TooLarge {
                max_bytes: max,
                declared_bytes: declared,
            });
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)] // Tests talk to loopback servers directly.
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    /// Serves one response with the given raw head and body, then closes.
    async fn serve(head: &'static str, body: Vec<u8>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            let _ = sock.write_all(head.as_bytes()).await;
            let _ = sock.write_all(&body).await;
        });
        format!("http://{addr}/")
    }

    async fn get(url: &str) -> Response {
        reqwest::Client::new().get(url).send().await.unwrap()
    }

    #[tokio::test]
    async fn reads_a_body_within_the_limit() {
        let url = serve(
            "HTTP/1.1 200 OK\r\ncontent-length: 5\r\n\r\n",
            b"hello".to_vec(),
        )
        .await;
        assert_eq!(read_bounded(get(&url).await, 5).await.unwrap(), b"hello");
    }

    #[tokio::test]
    async fn an_early_close_is_eof_for_read_bounded_and_an_error_for_read_complete() {
        let head = "HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n";
        let url = serve(head, b"tt0000001\n".to_vec()).await;
        assert_eq!(
            read_bounded(get(&url).await, 1000).await.unwrap(),
            b"tt0000001\n"
        );
        let url = serve(head, b"tt0000001\n".to_vec()).await;
        assert!(matches!(
            read_complete(get(&url).await, 1000).await,
            Err(Error::Transport)
        ));
        let url = serve(
            "HTTP/1.1 200 OK\r\ncontent-length: 5\r\n\r\n",
            b"hello".to_vec(),
        )
        .await;
        assert_eq!(read_complete(get(&url).await, 5).await.unwrap(), b"hello");
    }

    #[tokio::test]
    async fn rejects_a_declared_length_over_the_limit() {
        let url = serve(
            "HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n",
            vec![b'x'; 100],
        )
        .await;
        let err = read_bounded(get(&url).await, 10).await.unwrap_err();
        assert!(matches!(
            err,
            Error::TooLarge {
                max_bytes: 10,
                declared_bytes: Some(100)
            }
        ));
    }

    #[tokio::test]
    async fn stops_a_chunked_body_that_outgrows_the_limit() {
        // No Content-Length: the running total has to catch it.
        let head = "HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n";
        let mut body = format!("{:x}\r\n", 64).into_bytes();
        body.extend(vec![b'x'; 64]);
        body.extend(b"\r\n0\r\n\r\n");
        let url = serve(head, body).await;
        let err = read_bounded(get(&url).await, 16).await.unwrap_err();
        assert!(matches!(
            err,
            Error::TooLarge {
                max_bytes: 16,
                declared_bytes: None
            }
        ));
    }
}
