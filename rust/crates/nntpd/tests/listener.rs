#![allow(
    clippy::unwrap_used,
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    clippy::assert_is_empty
)] // Test helpers outside `#[test]` fns; panics are the assertions.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bytes::Bytes;
use infinidysk_nntpd::{Backend, Body, Config, Fetch, Principal, Server};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

const TOKEN: &str = "ndnntp_good";
const LIMITED: &str = "ndnntp_limited";

struct Fake {
    revoked: Arc<AtomicBool>,
}

impl Backend for Fake {
    async fn login(&self, secret: &str) -> Option<Principal> {
        let (id, max_connections) = match secret {
            TOKEN => (1, 0),
            LIMITED => (2, 1),
            _ => return None,
        };
        (!self.revoked.load(Ordering::SeqCst)).then(|| Principal {
            id,
            name: secret.into(),
            max_connections,
        })
    }

    async fn valid(&self, _: &Principal) -> bool {
        !self.revoked.load(Ordering::SeqCst)
    }

    async fn article(&self, id: &str) -> Result<Body, Fetch> {
        match id {
            "<a@b>" => Ok(Body {
                data: Bytes::from_static(b"hello world"),
                offset: 0,
                file_size: 11,
                part: None,
                total: None,
                announced: 11,
            }),
            "<down@b>" => Err(Fetch::Unavailable),
            _ => Err(Fetch::Missing),
        }
    }

    async fn exists(&self, id: &str) -> Result<(), Fetch> {
        self.article(id).await.map(drop)
    }
}

struct Rig {
    addr: SocketAddr,
    server: Arc<Server<Fake>>,
    revoked: Arc<AtomicBool>,
    cancel: CancellationToken,
}

impl Rig {
    async fn start(config: Config) -> Self {
        let revoked = Arc::new(AtomicBool::new(false));
        let server = Server::new(
            Fake {
                revoked: Arc::clone(&revoked),
            },
            None,
            config,
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let cancel = CancellationToken::new();
        tokio::spawn(Arc::clone(&server).serve(listener, false, cancel.clone()));
        Self {
            addr,
            server,
            revoked,
            cancel,
        }
    }

    async fn plain() -> Self {
        Self::start(Config {
            allow_plaintext: true,
            ..Config::default()
        })
        .await
    }

    async fn client(&self) -> Client {
        let tcp = TcpStream::connect(self.addr).await.unwrap();
        let mut client = Client(BufReader::new(tcp));
        assert!(client.line().await.starts_with("201 "));
        client
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

struct Client(BufReader<TcpStream>);

impl Client {
    async fn line(&mut self) -> String {
        let mut line = Vec::new();
        let read =
            tokio::time::timeout(Duration::from_secs(5), self.0.read_until(b'\n', &mut line))
                .await
                .unwrap()
                .unwrap();
        assert!(read > 0, "connection closed");
        String::from_utf8_lossy(&line).trim_end().to_owned()
    }

    async fn send(&mut self, line: &str) {
        self.0
            .get_mut()
            .write_all(format!("{line}\r\n").as_bytes())
            .await
            .unwrap();
    }

    async fn ask(&mut self, line: &str) -> String {
        self.send(line).await;
        self.line().await
    }

    /// The lines of a multi-line reply up to the lone dot.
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
        assert!(self.ask("AUTHINFO USER anyone").await.starts_with("381"));
        self.ask(&format!("AUTHINFO PASS {token}")).await
    }

    async fn closed(&mut self) -> bool {
        let mut line = Vec::new();
        matches!(
            tokio::time::timeout(Duration::from_secs(5), self.0.read_until(b'\n', &mut line)).await,
            Ok(Ok(0) | Err(_))
        )
    }
}

#[tokio::test]
async fn commands_need_a_token_and_a_token_is_accepted_as_password_or_user() {
    let rig = Rig::plain().await;
    let mut c = rig.client().await;
    assert!(c.ask("BODY <a@b>").await.starts_with("480"));
    assert!(c.ask("GROUP alt.binaries.x").await.starts_with("480"));
    assert!(c.ask("AUTHINFO PASS x").await.starts_with("482"));
    assert!(c.sign_in("wrong").await.starts_with("481"));
    assert!(c.sign_in(TOKEN).await.starts_with("281"));
    assert!(c.ask("AUTHINFO USER x").await.starts_with("502"));

    let mut d = rig.client().await;
    assert!(
        d.ask(&format!("AUTHINFO USER {TOKEN}"))
            .await
            .starts_with("381")
    );
    assert!(d.ask("AUTHINFO PASS ignored").await.starts_with("281"));
}

#[tokio::test]
async fn an_article_is_served_as_yenc_by_message_id() {
    let rig = Rig::plain().await;
    let mut c = rig.client().await;
    assert!(c.sign_in(TOKEN).await.starts_with("281"));
    assert_eq!(c.ask("STAT <a@b>").await, "223 0 <a@b>");
    assert!(c.ask("BODY <a@b>").await.starts_with("222 0 <a@b>"));
    let body = c.block().await;
    assert!(body[0].starts_with("=ybegin line=128 size=11"));
    assert!(body.last().unwrap().starts_with("=yend size=11 crc32="));
    assert!(c.ask("HEAD <a@b>").await.starts_with("221"));
    assert!(c.block().await.contains(&"Message-ID: <a@b>".to_owned()));
    assert!(c.ask("ARTICLE <a@b>").await.starts_with("220"));
    let article = c.block().await;
    assert!(article.contains(&String::new()));
    assert!(article.iter().any(|l| l.starts_with("=ybegin")));
    assert!(c.ask("BODY <none@b>").await.starts_with("430"));
    assert!(c.ask("STAT <down@b>").await.starts_with("403"));
}

#[tokio::test]
async fn group_and_list_answer_an_empty_server_and_numbers_never_match() {
    let rig = Rig::plain().await;
    let mut c = rig.client().await;
    assert!(c.sign_in(TOKEN).await.starts_with("281"));
    assert!(c.ask("BODY 1").await.starts_with("412"));
    assert!(
        c.ask("GROUP alt.binaries.x")
            .await
            .starts_with("211 0 1 0 alt.binaries.x")
    );
    assert!(c.ask("BODY 1").await.starts_with("423"));
    assert!(c.ask("NEXT").await.starts_with("420"));
    assert!(c.ask("LISTGROUP").await.starts_with("211"));
    assert!(c.block().await.is_empty());
    assert!(c.ask("LIST").await.starts_with("215"));
    assert!(c.block().await.is_empty());
    assert!(c.ask("CAPABILITIES").await.starts_with("101"));
    let caps = c.block().await;
    assert!(caps.contains(&"READER".to_owned()));
    assert!(!caps.iter().any(|l| l.contains("POST")));
    assert!(c.ask("MODE READER").await.starts_with("201"));
}

#[tokio::test]
async fn the_listener_does_not_post_or_accept_garbage() {
    let rig = Rig::plain().await;
    let mut c = rig.client().await;
    assert!(c.ask("POST").await.starts_with("502"));
    assert!(c.ask("FROB").await.starts_with("500"));
    assert!(c.ask("BODY <a b>").await.starts_with("501"));
    assert!(c.ask("QUIT").await.starts_with("205"));
    assert!(c.closed().await);

    let mut long = rig.client().await;
    long.send(&"A".repeat(2000)).await;
    assert!(long.line().await.starts_with("501"));
    assert!(long.closed().await);
}

#[tokio::test]
async fn sign_in_needs_encryption_unless_plaintext_is_allowed() {
    let rig = Rig::start(Config::default()).await;
    let mut c = rig.client().await;
    assert!(c.ask("AUTHINFO USER x").await.starts_with("483"));
    assert!(c.ask("AUTHINFO PASS x").await.starts_with("483"));
    assert!(c.ask("CAPABILITIES").await.starts_with("101"));
    let caps = c.block().await;
    assert!(!caps.iter().any(|l| l.starts_with("AUTHINFO")));
    // No certificate is configured here, so STARTTLS is not offered either.
    assert!(!caps.contains(&"STARTTLS".to_owned()));
    assert!(c.ask("STARTTLS").await.starts_with("502"));
}

#[tokio::test(start_paused = true)]
async fn a_revoked_token_ends_its_open_sessions() {
    let rig = Rig::plain().await;
    let mut c = rig.client().await;
    assert!(c.sign_in(TOKEN).await.starts_with("281"));
    assert!(c.ask("STAT <a@b>").await.starts_with("223"));
    rig.revoked.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(c.ask("STAT <a@b>").await.starts_with("400"));
    assert!(c.closed().await);
    // And it cannot sign in again.
    let mut d = rig.client().await;
    assert!(d.sign_in(TOKEN).await.starts_with("481"));
}

#[tokio::test]
async fn a_token_holds_no_more_connections_than_its_limit() {
    let rig = Rig::plain().await;
    let mut first = rig.client().await;
    assert!(first.sign_in(LIMITED).await.starts_with("281"));
    assert_eq!(rig.server.connections(2), 1);
    let mut second = rig.client().await;
    assert!(second.sign_in(LIMITED).await.starts_with("502"));
    // Other tokens are not held back.
    assert!(second.sign_in(TOKEN).await.starts_with("281"));
    assert!(first.ask("QUIT").await.starts_with("205"));
    assert!(first.closed().await);
    for _ in 0..50 {
        if rig.server.connections(2) == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(rig.server.connections(2), 0);
    let mut third = rig.client().await;
    assert!(third.sign_in(LIMITED).await.starts_with("281"));
}

#[tokio::test]
async fn the_listener_has_its_own_connection_budget() {
    let rig = Rig::start(Config {
        allow_plaintext: true,
        max_connections: 1,
        ..Config::default()
    })
    .await;
    let _held = rig.client().await;
    let tcp = TcpStream::connect(rig.addr).await.unwrap();
    let mut over = Client(BufReader::new(tcp));
    assert!(over.line().await.starts_with("400"));
    assert!(over.closed().await);
}

#[tokio::test]
async fn an_idle_connection_is_closed() {
    let rig = Rig::start(Config {
        allow_plaintext: true,
        idle: Duration::from_millis(200),
        ..Config::default()
    })
    .await;
    let mut c = rig.client().await;
    assert!(c.line().await.starts_with("400"));
    assert!(c.closed().await);
}
