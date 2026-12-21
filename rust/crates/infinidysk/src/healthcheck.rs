//! The `infinidysk healthcheck` client: asks a running server for `GET /healthz`, so
//! Docker's `HEALTHCHECK` judges the container from inside it. The route, the report and
//! the checking state live in [`infinidysk_forkapi::healthcheck`] (#394); this module is
//! the CLI edge that stays in the binary, with `anyhow` and its own HTTP client.
//!
//! The probe never touches the mount itself, so a hung FUSE request cannot hang it.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

pub use infinidysk_forkapi::healthcheck::{
    Check, Healthcheck, MOUNTING, PATH, Report, Status, router,
};

/// Below Docker's `--timeout=10s`, so a slow answer still prints why.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Where a client in the same network namespace reaches a server listening on `listen`.
pub fn local(listen: SocketAddr) -> SocketAddr {
    let ip = match listen.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip => ip,
    };
    SocketAddr::new(ip, listen.port())
}

/// Asks the server listening on `listen` for its health; the body when healthy.
pub async fn probe(listen: SocketAddr) -> anyhow::Result<String> {
    anyhow::ensure!(
        listen.port() != 0,
        "INFINIDYSK_LISTEN uses port 0, so the port is not known"
    );
    let url = format!("http://{}{PATH}", local(listen));
    #[allow(clippy::disallowed_methods)]
    // A one-shot probe of the local listener; it must never use a proxy (#630).
    let http = reqwest::Client::builder()
        // The S3 client turns on reqwest's HTTP/2; this one stays on HTTP/1.1.
        .http1_only()
        .no_proxy()
        .timeout(PROBE_TIMEOUT)
        .build()?;
    let response = http
        .get(&url)
        .send()
        .await
        .map_err(|error| anyhow::anyhow!("no answer from {url}: {error}"))?;
    let code = response.status();
    let body = response
        .text()
        .await
        .map_err(|error| anyhow::anyhow!("{code} without a full answer from {url}: {error}"))?;
    anyhow::ensure!(code == reqwest::StatusCode::OK, "{code}: {body}");
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unspecified_listen_addresses_are_probed_on_loopback() {
        for (listen, probed) in [
            ("0.0.0.0:3000", "127.0.0.1:3000"),
            ("[::]:3000", "[::1]:3000"),
            ("192.0.2.7:8080", "192.0.2.7:8080"),
            ("127.0.0.1:4000", "127.0.0.1:4000"),
        ] {
            assert_eq!(local(listen.parse().unwrap()).to_string(), probed);
        }
    }

    #[tokio::test]
    async fn a_200_without_its_full_body_is_not_healthy() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = socket.read(&mut [0; 1024]).await;
            let head = "HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n{";
            socket.write_all(head.as_bytes()).await.unwrap();
        });
        let error = probe(addr).await.unwrap_err().to_string();
        assert!(error.contains("without a full answer"), "{error}");
    }
}
