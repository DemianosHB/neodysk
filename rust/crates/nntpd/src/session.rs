//! One client's conversation: greeting, STARTTLS, sign-in and article commands.

use std::time::Duration;

use tokio::time::Instant;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;

use crate::command::{Command, List, MAX_LINE, Reject, Target, parse};
use crate::conn::Conn;
use crate::encode;
use crate::{Backend, Fetch, Principal, Server, Slot};

/// How long a TLS handshake may take.
const HANDSHAKE: Duration = Duration::from_secs(10);
/// How often an open session asks whether its token is still usable.
const RECHECK: Duration = Duration::from_secs(2);
/// Failed sign-ins before the connection is closed.
const MAX_FAILURES: u32 = 5;
/// Pause after a failed sign-in.
const FAILURE_DELAY: Duration = Duration::from_millis(250);

type Io = BufReader<Conn>;

/// Ends the session.
struct Done;

enum Line {
    Text,
    TooLong,
    Closed,
}

/// Reads one line into `buf` without its line ending, at most [`MAX_LINE`] bytes.
async fn read_line(io: &mut Io, buf: &mut Vec<u8>, idle: Duration) -> Result<Line, ()> {
    buf.clear();
    loop {
        let Ok(Ok(available)) = tokio::time::timeout(idle, io.fill_buf()).await else {
            return Err(());
        };
        if available.is_empty() {
            return Ok(Line::Closed);
        }
        let (take, found) = match available.iter().position(|b| *b == b'\n') {
            Some(i) => (i + 1, true),
            None => (available.len(), false),
        };
        buf.extend_from_slice(&available[..take]);
        io.consume(take);
        if buf.len() > MAX_LINE {
            return Ok(Line::TooLong);
        }
        if found {
            while matches!(buf.last(), Some(b'\n' | b'\r')) {
                buf.pop();
            }
            return Ok(Line::Text);
        }
    }
}

async fn send(io: &mut Io, idle: Duration, bytes: &[u8]) -> Result<(), Done> {
    match tokio::time::timeout(idle, async {
        io.get_mut().write_all(bytes).await?;
        io.get_mut().flush().await
    })
    .await
    {
        Ok(Ok(())) => Ok(()),
        _ => Err(Done),
    }
}

async fn say(io: &mut Io, idle: Duration, text: &str) -> Result<(), Done> {
    send(io, idle, format!("{text}\r\n").as_bytes()).await
}

/// A multi-line reply: `status`, then `lines` (already CRLF-ended), then the terminator.
async fn multi(io: &mut Io, idle: Duration, status: &str, lines: &[u8]) -> Result<(), Done> {
    let mut out = Vec::with_capacity(lines.len() + status.len() + 8);
    out.extend_from_slice(status.as_bytes());
    out.extend_from_slice(b"\r\n");
    encode::stuff(&mut out, lines);
    out.extend_from_slice(b".\r\n");
    send(io, idle, &out).await
}

struct Auth<'a> {
    principal: Principal,
    _slot: Slot<'a>,
    checked: Instant,
}

pub async fn run<B: Backend>(
    server: &Server<B>,
    tcp: TcpStream,
    implicit_tls: bool,
    admitted: bool,
    cancel: &CancellationToken,
) {
    let idle = server.config.idle;
    let _ = tcp.set_nodelay(true);
    let conn = if implicit_tls {
        let Some(tls) = &server.tls else { return };
        match tokio::time::timeout(HANDSHAKE, TlsAcceptor::from(tls.clone()).accept(tcp)).await {
            Ok(Ok(tls)) => Conn::Tls(Box::new(tls)),
            _ => return,
        }
    } else {
        Conn::Plain(tcp)
    };
    let mut io = BufReader::new(conn);
    if !admitted {
        let _ = say(&mut io, idle, "400 Too many connections").await;
        return;
    }
    let _ = converse(server, io, cancel).await;
}

async fn converse<B: Backend>(
    server: &Server<B>,
    mut io: Io,
    cancel: &CancellationToken,
) -> Result<(), Done> {
    let idle = server.config.idle;
    say(&mut io, idle, "201 infinidysk ready, posting prohibited").await?;
    let mut auth: Option<Auth<'_>> = None;
    let mut user: Option<String> = None;
    let mut failures = 0u32;
    let mut group = false;
    let mut line = Vec::with_capacity(MAX_LINE + 2);
    loop {
        let read = tokio::select! {
            () = cancel.cancelled() => {
                let _ = say(&mut io, idle, "400 Service shutting down").await;
                return Ok(());
            }
            read = read_line(&mut io, &mut line, idle) => read,
        };
        match read {
            Err(()) => {
                let _ = say(&mut io, idle, "400 Idle timeout").await;
                return Ok(());
            }
            Ok(Line::Closed) => return Ok(()),
            Ok(Line::TooLong) => {
                say(&mut io, idle, "501 Line too long").await?;
                return Ok(());
            }
            Ok(Line::Text) => {}
        }
        let command = match parse(&line) {
            Ok(c) => c,
            Err(Reject::Unknown) => {
                say(&mut io, idle, "500 Unknown command").await?;
                continue;
            }
            Err(Reject::Syntax) => {
                say(&mut io, idle, "501 Syntax error").await?;
                continue;
            }
            Err(Reject::Forbidden) => {
                say(
                    &mut io,
                    idle,
                    "502 Command unavailable, this server is read-only",
                )
                .await?;
                continue;
            }
        };
        let secure = io.get_ref().secure();
        match command {
            Command::Quit => {
                let _ = say(&mut io, idle, "205 Bye").await;
                return Ok(());
            }
            Command::Capabilities => {
                let mut caps = String::from("VERSION 2\r\nREADER\r\nIMPLEMENTATION infinidysk\r\n");
                if auth.is_none() && (secure || server.config.allow_plaintext) {
                    caps.push_str("AUTHINFO USER\r\n");
                }
                if !secure && server.tls.is_some() {
                    caps.push_str("STARTTLS\r\n");
                }
                caps.push_str("LIST ACTIVE NEWSGROUPS OVERVIEW.FMT\r\n");
                multi(&mut io, idle, "101 Capability list:", caps.as_bytes()).await?;
            }
            Command::ModeReader => {
                say(&mut io, idle, "201 Reader mode, posting prohibited").await?;
            }
            Command::Help => {
                multi(
                    &mut io,
                    idle,
                    "100 Help text follows",
                    b"Read-only reader; see CAPABILITIES.\r\n",
                )
                .await?;
            }
            Command::StartTls => {
                let Some(config) = server.tls.as_ref().filter(|_| !secure) else {
                    say(&mut io, idle, "502 STARTTLS is not available").await?;
                    continue;
                };
                say(&mut io, idle, "382 Continue with TLS negotiation").await?;
                // Bytes the client sent behind STARTTLS were not sent through TLS.
                if !io.buffer().is_empty() {
                    return Ok(());
                }
                let Conn::Plain(tcp) = io.into_inner() else {
                    return Ok(());
                };
                let accepted =
                    tokio::time::timeout(HANDSHAKE, TlsAcceptor::from(config.clone()).accept(tcp))
                        .await;
                let Ok(Ok(tls)) = accepted else {
                    return Ok(());
                };
                io = BufReader::new(Conn::Tls(Box::new(tls)));
                // A new TLS session starts unauthenticated (RFC 4642).
                auth = None;
                user = None;
                group = false;
            }
            Command::AuthUser(name) => {
                if !secure && !server.config.allow_plaintext {
                    say(&mut io, idle, "483 Encryption required, use STARTTLS first").await?;
                } else if auth.is_some() {
                    say(&mut io, idle, "502 Already authenticated").await?;
                } else {
                    user = Some(name);
                    say(&mut io, idle, "381 Password required").await?;
                }
            }
            Command::AuthPass(pass) => {
                if !secure && !server.config.allow_plaintext {
                    say(&mut io, idle, "483 Encryption required, use STARTTLS first").await?;
                    continue;
                }
                if auth.is_some() {
                    say(&mut io, idle, "502 Already authenticated").await?;
                    continue;
                }
                let Some(name) = user.take() else {
                    say(&mut io, idle, "482 AUTHINFO USER first").await?;
                    continue;
                };
                // The token may be given as the user name or as the password.
                let mut found = server.backend.login(&pass).await;
                if found.is_none() {
                    found = server.backend.login(&name).await;
                }
                match found {
                    None => {
                        failures += 1;
                        tokio::time::sleep(FAILURE_DELAY).await;
                        say(&mut io, idle, "481 Authentication failed").await?;
                        if failures >= MAX_FAILURES {
                            return Ok(());
                        }
                    }
                    Some(principal) => match server.take_slot(&principal) {
                        None => {
                            say(&mut io, idle, "502 Too many connections for this token").await?;
                        }
                        Some(slot) => {
                            say(&mut io, idle, "281 Authentication accepted").await?;
                            auth = Some(Auth {
                                principal,
                                _slot: slot,
                                checked: Instant::now(),
                            });
                        }
                    },
                }
            }
            other => {
                let Some(current) = auth.as_mut() else {
                    say(&mut io, idle, "480 Authentication required").await?;
                    continue;
                };
                if current.checked.elapsed() >= RECHECK {
                    if !server.backend.valid(&current.principal).await {
                        let _ = say(&mut io, idle, "400 Token revoked").await;
                        return Ok(());
                    }
                    current.checked = Instant::now();
                }
                reader_command(server, &mut io, other, &mut group).await?;
            }
        }
    }
}

fn status(fetch: Fetch) -> &'static str {
    match fetch {
        Fetch::Missing => "430 No such article",
        Fetch::Unavailable => "403 Article temporarily unavailable",
    }
}

/// A command for a signed-in client.
async fn reader_command<B: Backend>(
    server: &Server<B>,
    io: &mut Io,
    command: Command,
    group: &mut bool,
) -> Result<(), Done> {
    let idle = server.config.idle;
    let kind = command_kind(&command);
    match command {
        Command::Group(name) => {
            *group = true;
            say(io, idle, &format!("211 0 1 0 {name}")).await
        }
        Command::Listgroup(name) => {
            if name.is_none() && !*group {
                return say(io, idle, "412 No newsgroup selected").await;
            }
            *group = true;
            let name = name.unwrap_or_default();
            multi(io, idle, format!("211 0 1 0 {name}").trim_end(), b"").await
        }
        Command::List(List::Active | List::Newsgroups) => {
            multi(io, idle, "215 Information follows", b"").await
        }
        Command::List(List::OverviewFmt) => {
            multi(
                io,
                idle,
                "215 Order of fields in overview database",
                b"Subject:\r\nFrom:\r\nDate:\r\nMessage-ID:\r\nReferences:\r\n:bytes\r\n:lines\r\n",
            )
            .await
        }
        Command::Last | Command::Next => {
            if *group {
                say(io, idle, "420 No current article selected").await
            } else {
                say(io, idle, "412 No newsgroup selected").await
            }
        }
        Command::Stat(target)
        | Command::Head(target)
        | Command::Body(target)
        | Command::Article(target) => {
            let Target::Id(id) = &target else {
                // Articles have no numbers here.
                return if *group {
                    let n = if matches!(target, Target::Current) {
                        "420 No current article selected"
                    } else {
                        "423 No article with that number"
                    };
                    say(io, idle, n).await
                } else {
                    say(io, idle, "412 No newsgroup selected").await
                };
            };
            article(server, io, kind, id).await
        }
        // Handled before sign-in or rejected by the parser.
        Command::Capabilities
        | Command::ModeReader
        | Command::Quit
        | Command::StartTls
        | Command::Help
        | Command::AuthUser(_)
        | Command::AuthPass(_) => say(io, idle, "500 Unknown command").await,
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Stat,
    Head,
    Body,
    Article,
}

fn command_kind(command: &Command) -> Kind {
    match command {
        Command::Stat(_) => Kind::Stat,
        Command::Head(_) => Kind::Head,
        Command::Body(_) => Kind::Body,
        _ => Kind::Article,
    }
}

async fn article<B: Backend>(
    server: &Server<B>,
    io: &mut Io,
    kind: Kind,
    id: &str,
) -> Result<(), Done> {
    let idle = server.config.idle;
    match kind {
        Kind::Stat | Kind::Head => match server.backend.exists(id).await {
            Err(fetch) => say(io, idle, status(fetch)).await,
            Ok(()) if matches!(kind, Kind::Stat) => say(io, idle, &format!("223 0 {id}")).await,
            Ok(()) => multi(io, idle, &format!("221 0 {id}"), &encode::headers(id)).await,
        },
        Kind::Body | Kind::Article => match server.backend.article(id).await {
            Err(fetch) => say(io, idle, status(fetch)).await,
            Ok(body) => {
                let wire = encode::yenc(&body);
                let mut text = Vec::new();
                if matches!(kind, Kind::Article) {
                    text.extend_from_slice(&encode::headers(id));
                    text.extend_from_slice(b"\r\n");
                }
                text.extend_from_slice(&wire);
                let code = if matches!(kind, Kind::Body) {
                    "222"
                } else {
                    "220"
                };
                multi(io, idle, &format!("{code} 0 {id}"), &text).await
            }
        },
    }
}
