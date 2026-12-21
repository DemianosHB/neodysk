//! The NNTP listener end to end (#570): a downstream client signs in with a scoped token
//! and downloads articles that the shared provider pool fetches from a loopback provider.

#![allow(clippy::unwrap_used)] // Test helpers outside `#[test]` fns; panics are the assertions.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use infinidysk::config::Settings;
use infinidysk::nntp_listener;
use infinidysk::tls::Tls;
use infinidysk_db::{Db, hash_nntp_token, now_ms};
use infinidysk_nntp::{Client, Downloads, Endpoint, Pool, PoolConfig, Provider, TlsMode, Workload};
use infinidysk_testkit::{LoopbackServer, post};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, pem::PemObject};
use tokio_rustls::rustls::{ClientConfig, RootCertStore};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const ARTICLE_SIZE: usize = 16 * 1024;

struct Rig {
    port: u16,
    tls_port: u16,
    db: Db,
    client: Arc<Client>,
    provider: LoopbackServer,
    cancel: CancellationToken,
    tls: Tls,
    data: Vec<u8>,
    _dir: tempdir::Dir,
}

/// A scratch directory removed on drop.
mod tempdir {
    pub struct Dir(pub std::path::PathBuf);
    impl Dir {
        pub fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("infinidysk-nntpd-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

async fn free_port() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    listener.local_addr().unwrap().port()
}

impl Rig {
    async fn start(enabled: bool, allow_plaintext: bool) -> Self {
        let dir = tempdir::Dir::new();
        let db = Db::connect(&format!("sqlite:{}", dir.0.join("db.sqlite").display()))
            .await
            .unwrap();
        let data: Vec<u8> = (0..=255u8).cycle().take(ARTICLE_SIZE).collect();
        let provider = LoopbackServer::start(post("listen", "file.bin", &data, ARTICLE_SIZE))
            .await
            .unwrap();
        let downloads = Downloads::new(2);
        let endpoint = Endpoint::new(
            "127.0.0.1",
            provider.addr().port(),
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let pool = Pool::new(
            endpoint,
            PoolConfig {
                max_connections: 2,
                pipeline_depth: 1,
                idle_timeout: Duration::from_secs(5),
                min_connections: 0,
            },
            downloads,
        )
        .unwrap();
        let client = Arc::new(Client::new([Provider {
            pool,
            key: "p".into(),
            name: "p".into(),
            priority: 0,
            backbone: None,
        }]));
        let (port, tls_port) = (free_port().await, free_port().await);
        let mut settings = Settings::default();
        settings.nntp_listener.enabled = enabled;
        settings.nntp_listener.port = port;
        settings.nntp_listener.tls_port = tls_port;
        settings.nntp_listener.allow_plaintext = allow_plaintext;
        let tls = Tls::new(&dir.0, &settings).unwrap();
        let cancel = CancellationToken::new();
        nntp_listener::start(
            &settings,
            &tls,
            db.clone(),
            Arc::clone(&client),
            &cancel,
            SocketAddr::from(([127, 0, 0, 1], 0)),
        )
        .await;
        Self {
            port,
            tls_port,
            db,
            client,
            provider,
            cancel,
            tls,
            data,
            _dir: dir,
        }
    }

    async fn token(&self, max_connections: u32) -> (Uuid, String) {
        let (id, secret) = (
            Uuid::new_v4(),
            format!("ndnntp_{}", Uuid::new_v4().simple()),
        );
        self.db
            .create_nntp_token(
                id,
                "sab",
                &hash_nntp_token(&secret),
                max_connections,
                now_ms(),
            )
            .await
            .unwrap();
        (id, secret)
    }

    async fn plain(&self) -> Conn<TcpStream> {
        Conn::new(TcpStream::connect(("127.0.0.1", self.port)).await.unwrap()).await
    }

    fn connector(&self) -> TlsConnector {
        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from_pem_slice(self.tls.leaf_pem().as_bytes()).unwrap())
            .unwrap();
        let config = ClientConfig::builder_with_provider(Arc::new(
            tokio_rustls::rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
        TlsConnector::from(Arc::new(config))
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

struct Conn<S>(BufReader<S>);

impl<S: AsyncRead + AsyncWrite + Unpin> Conn<S> {
    async fn new(stream: S) -> Self {
        let mut conn = Self(BufReader::new(stream));
        assert!(conn.line().await.starts_with("201 "));
        conn
    }

    async fn line(&mut self) -> String {
        let mut line = Vec::new();
        let read =
            tokio::time::timeout(Duration::from_secs(10), self.0.read_until(b'\n', &mut line))
                .await
                .unwrap()
                .unwrap();
        assert!(read > 0, "connection closed");
        String::from_utf8_lossy(&line).trim_end().to_owned()
    }

    async fn ask(&mut self, line: &str) -> String {
        self.0
            .get_mut()
            .write_all(format!("{line}\r\n").as_bytes())
            .await
            .unwrap();
        self.line().await
    }

    async fn block(&mut self) -> Vec<String> {
        let mut lines = Vec::new();
        loop {
            let line = self.line().await;
            if line == "." {
                return lines;
            }
            lines.push(line);
        }
    }

    async fn sign_in(&mut self, token: &str) -> String {
        assert!(self.ask("AUTHINFO USER sabnzbd").await.starts_with("381"));
        self.ask(&format!("AUTHINFO PASS {token}")).await
    }
}

fn crc(data: &[u8]) -> String {
    format!("{:08x}", simd_yenc::crc32(0, data))
}

#[tokio::test]
async fn a_client_signs_in_with_a_token_and_downloads_an_article_by_message_id() {
    let rig = Rig::start(true, true).await;
    let (_, token) = rig.token(0).await;
    let mut c = rig.plain().await;
    assert!(c.ask("BODY <listen-0@loopback>").await.starts_with("480"));
    assert!(c.sign_in("ndnntp_wrong").await.starts_with("481"));
    assert!(c.sign_in(&token).await.starts_with("281"));
    assert!(c.ask("GROUP alt.binaries.test").await.starts_with("211"));
    assert!(c.ask("LIST").await.starts_with("215"));
    assert_eq!(c.block().await, Vec::<String>::new());
    assert!(c.ask("STAT <listen-0@loopback>").await.starts_with("223"));
    assert!(c.ask("BODY <listen-0@loopback>").await.starts_with("222"));
    let body = c.block().await;
    assert!(body.iter().any(|l| l.starts_with("=ybegin")));
    let end = body.iter().find(|l| l.starts_with("=yend")).unwrap();
    assert!(end.contains(&format!("crc32={}", crc(&rig.data))), "{end}");
    assert!(c.ask("BODY <missing@loopback>").await.starts_with("430"));
    assert!(c.ask("POST").await.starts_with("502"));
    assert_eq!(
        rig.provider.body_commands(),
        2,
        "the article and the miss are one provider fetch each"
    );
}

#[tokio::test]
async fn a_disabled_listener_refuses_connections() {
    let rig = Rig::start(false, true).await;
    assert!(TcpStream::connect(("127.0.0.1", rig.port)).await.is_err());
}

#[tokio::test]
async fn sign_in_needs_encryption_by_default_and_works_after_starttls_with_the_shared_certificate()
{
    let rig = Rig::start(true, false).await;
    let (_, token) = rig.token(0).await;
    let mut c = rig.plain().await;
    assert!(
        c.ask(&format!("AUTHINFO USER {token}"))
            .await
            .starts_with("483")
    );
    assert!(c.ask("CAPABILITIES").await.starts_with("101"));
    assert!(c.block().await.contains(&"STARTTLS".to_owned()));
    assert!(c.ask("STARTTLS").await.starts_with("382"));
    let stream = c.0.into_inner();
    let tls = rig
        .connector()
        .connect(ServerName::try_from("localhost").unwrap(), stream)
        .await
        .unwrap();
    let mut c = Conn(BufReader::new(tls));
    assert!(c.sign_in(&token).await.starts_with("281"));
    assert!(c.ask("STAT <listen-0@loopback>").await.starts_with("223"));

    // The implicit-TLS port presents the same certificate and skips STARTTLS.
    let tcp = TcpStream::connect(("127.0.0.1", rig.tls_port))
        .await
        .unwrap();
    let tls = rig
        .connector()
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await
        .unwrap();
    let mut d = Conn::new(tls).await;
    assert!(d.sign_in(&token).await.starts_with("281"));
}

#[tokio::test]
async fn revoking_a_token_ends_a_live_session_and_blocks_new_ones() {
    let rig = Rig::start(true, true).await;
    let (id, token) = rig.token(0).await;
    let mut c = rig.plain().await;
    assert!(c.sign_in(&token).await.starts_with("281"));
    assert!(c.ask("STAT <listen-0@loopback>").await.starts_with("223"));
    assert!(rig.db.revoke_nntp_token(id, now_ms()).await.unwrap());
    tokio::time::sleep(Duration::from_millis(2200)).await;
    assert!(c.ask("STAT <listen-0@loopback>").await.starts_with("400"));
    let mut d = rig.plain().await;
    assert!(d.sign_in(&token).await.starts_with("481"));
}

#[tokio::test]
async fn a_token_is_held_to_its_connection_limit_and_downloads_stay_within_the_pool() {
    let rig = Rig::start(true, true).await;
    let (_, limited) = rig.token(1).await;
    let (_, open) = rig.token(0).await;
    let mut first = rig.plain().await;
    assert!(first.sign_in(&limited).await.starts_with("281"));
    let mut second = rig.plain().await;
    assert!(second.sign_in(&limited).await.starts_with("502"));
    assert!(second.sign_in(&open).await.starts_with("281"));
    // Many downstream readers share the pool's two provider connections.
    let mut readers = Vec::new();
    for _ in 0..6 {
        let mut c = rig.plain().await;
        assert!(c.sign_in(&open).await.starts_with("281"));
        readers.push(tokio::spawn(async move {
            let status = c.ask("BODY <listen-0@loopback>").await;
            assert!(status.starts_with("222"), "{status}");
            c.block().await.len()
        }));
    }
    for reader in readers {
        assert!(reader.await.unwrap() > 2);
    }
    let (open_connections, total) = rig.client.connections();
    assert!(
        open_connections <= total.max(2),
        "{open_connections} of {total}"
    );
    assert!(
        rig.client
            .stat("listen-0@loopback", Workload::Stream, None)
            .await
            .is_ok()
    );
}
