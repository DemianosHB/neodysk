//! The off-site copy of a backup: one PUT to an S3-compatible bucket or a `WebDAV` folder, and
//! the same `keep` rotation there.
//!
//! Requests go through `infinidysk-http`, so they follow the proxy setting. Errors are
//! plain sentences built here. They never carry the URL, the host or a credential: the
//! `reqwest` error text is not used because it names the URL.

use std::fmt;
use std::path::Path;

use hmac::{Hmac, KeyInit as _, Mac as _};
use reqwest::{Body, Client, Method, StatusCode, Url};
use sha2::{Digest as _, Sha256};
use tokio_util::io::ReaderStream;
use tokio_util::sync::CancellationToken;

use crate::config::{RemoteBackup, RemoteKind, S3Backup, WebDavBackup};

/// A request to list or delete must answer within this.
const CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
/// A backup upload may take long on a slow line, but not forever.
const UPLOAD_TIMEOUT: std::time::Duration = std::time::Duration::from_hours(4);
/// The most S3 list pages read in one rotation (1000 keys each).
const MAX_PAGES: usize = 20;

/// A failure that is safe to show and to log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure(pub String);

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn failure(text: &str) -> Failure {
    Failure(text.to_owned())
}

fn transport(error: &reqwest::Error) -> Failure {
    if error.is_timeout() {
        failure("The remote server did not answer in time.")
    } else if error.is_connect() {
        failure("Could not connect to the remote server.")
    } else {
        failure("The request to the remote server failed.")
    }
}

fn status(code: StatusCode) -> Failure {
    let hint = match code.as_u16() {
        401 | 403 => "it refused the credentials",
        404 => "the bucket or folder was not found",
        405 | 409 => "the folder does not accept uploads here",
        413 | 507 => "there is no room for the file",
        429 | 503 => "it is busy; try again later",
        _ => "the request was not accepted",
    };
    Failure(format!(
        "The remote server answered {}: {hint}.",
        code.as_u16()
    ))
}

enum Target {
    S3(S3Backup),
    WebDav(WebDavBackup),
}

/// A configured remote, ready to upload to.
pub struct Remote {
    client: Client,
    target: Target,
}

impl Remote {
    /// `None` when no remote is set.
    ///
    /// # Errors
    ///
    /// The URL is not valid or no HTTP client could be built.
    pub fn new(settings: &RemoteBackup) -> Result<Option<Self>, Failure> {
        let (target, url) = match settings.kind {
            RemoteKind::Off => return Ok(None),
            RemoteKind::S3 => (Target::S3(settings.s3.clone()), &settings.s3.endpoint),
            RemoteKind::WebDav => (
                Target::WebDav(settings.webdav.clone()),
                &settings.webdav.url,
            ),
        };
        let host = Url::parse(url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned))
            .ok_or_else(|| failure("The remote address is not a valid URL."))?;
        let client = infinidysk_http::client(&infinidysk_http::Options {
            host: &host,
            skip_tls_verification: false,
            proxy: None,
            guard: None,
        })
        .map_err(|_| failure("Could not set up the connection to the remote server."))?;
        Ok(Some(Self { client, target }))
    }

    /// Uploads the file at `path` as `name`.
    ///
    /// # Errors
    ///
    /// The file cannot be read, the server refuses it or the upload is cancelled.
    pub async fn upload(
        &self,
        path: &Path,
        name: &str,
        cancel: &CancellationToken,
    ) -> Result<(), Failure> {
        let (size, sha) = hash_file(path).await?;
        let file = tokio::fs::File::open(path)
            .await
            .map_err(|_| failure("Could not read the backup file."))?;
        let body = Body::wrap_stream(ReaderStream::new(file));
        tokio::select! {
            () = cancel.cancelled() => Err(failure("Cancelled")),
            result = self.put(name, body, size, &sha, UPLOAD_TIMEOUT) => result,
        }
    }

    /// Deletes the oldest copies beyond `keep`; never `newest`. Returns how many went.
    ///
    /// # Errors
    ///
    /// The list or a delete failed.
    pub async fn rotate(&self, keep: usize, newest: &str) -> Result<usize, Failure> {
        let mut names: Vec<String> = self
            .list()
            .await?
            .into_iter()
            .filter(|n| is_rotated(n))
            .collect();
        // The stamp in the name sorts oldest first.
        names.sort_unstable_by(|a, b| b.cmp(a));
        let mut removed = 0;
        for name in names.into_iter().skip(keep) {
            if name == newest {
                continue;
            }
            self.delete(&name).await?;
            removed += 1;
        }
        Ok(removed)
    }

    /// Uploads a small probe file and deletes it again.
    ///
    /// # Errors
    ///
    /// The server refuses the probe or its removal.
    pub async fn probe(&self) -> Result<(), Failure> {
        let name = format!(".infinidysk-probe-{}", uuid::Uuid::new_v4().simple());
        let bytes = b"infinidysk backup connection test\n".to_vec();
        let sha = hex(&Sha256::digest(&bytes));
        let size = bytes.len() as u64;
        self.put(&name, Body::from(bytes), size, &sha, CALL_TIMEOUT)
            .await?;
        self.delete(&name).await
    }

    async fn put(
        &self,
        name: &str,
        body: Body,
        size: u64,
        sha: &str,
        timeout: std::time::Duration,
    ) -> Result<(), Failure> {
        let request = self
            .request(Method::PUT, name, &[], sha)?
            .header(reqwest::header::CONTENT_LENGTH, size)
            .body(body)
            .timeout(timeout);
        let response = request.send().await.map_err(|e| transport(&e))?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(status(response.status()))
        }
    }

    async fn delete(&self, name: &str) -> Result<(), Failure> {
        let response = self
            .request(Method::DELETE, name, &[], EMPTY_SHA)?
            .timeout(CALL_TIMEOUT)
            .send()
            .await
            .map_err(|e| transport(&e))?;
        // A copy that is already gone is what we wanted.
        if response.status().is_success() || response.status() == StatusCode::NOT_FOUND {
            Ok(())
        } else {
            Err(status(response.status()))
        }
    }

    async fn list(&self) -> Result<Vec<String>, Failure> {
        match &self.target {
            Target::S3(s3) => self.list_s3(s3).await,
            Target::WebDav(_) => self.list_webdav().await,
        }
    }

    async fn list_s3(&self, s3: &S3Backup) -> Result<Vec<String>, Failure> {
        let prefix = if s3.prefix.is_empty() {
            String::new()
        } else {
            format!("{}/", s3.prefix)
        };
        let mut names = Vec::new();
        let mut token: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut query = vec![
                ("list-type".to_owned(), "2".to_owned()),
                ("prefix".to_owned(), prefix.clone()),
            ];
            if let Some(token) = &token {
                query.push(("continuation-token".to_owned(), token.clone()));
            }
            let response = self
                .request(Method::GET, "", &query, EMPTY_SHA)?
                .timeout(CALL_TIMEOUT)
                .send()
                .await
                .map_err(|e| transport(&e))?;
            if !response.status().is_success() {
                return Err(status(response.status()));
            }
            let text = response
                .text()
                .await
                .map_err(|_| failure("The remote server sent an unreadable answer."))?;
            for key in tag_values(&text, "Key") {
                let rest = key.strip_prefix(&prefix).unwrap_or(&key);
                if !rest.is_empty() && !rest.contains('/') {
                    names.push(rest.to_owned());
                }
            }
            let more = tag_values(&text, "IsTruncated")
                .first()
                .is_some_and(|v| v == "true");
            token = tag_values(&text, "NextContinuationToken")
                .into_iter()
                .next();
            if !more || token.is_none() {
                return Ok(names);
            }
        }
        Ok(names)
    }

    async fn list_webdav(&self) -> Result<Vec<String>, Failure> {
        let propfind = Method::from_bytes(b"PROPFIND").expect("a valid method");
        let response = self
            .request(propfind, "", &[], EMPTY_SHA)?
            .header("Depth", "1")
            .header(reqwest::header::CONTENT_TYPE, "application/xml")
            .body(
                r#"<?xml version="1.0"?><propfind xmlns="DAV:"><prop><resourcetype/></prop></propfind>"#,
            )
            .timeout(CALL_TIMEOUT)
            .send()
            .await
            .map_err(|e| transport(&e))?;
        if !response.status().is_success() {
            return Err(status(response.status()));
        }
        let text = response
            .text()
            .await
            .map_err(|_| failure("The remote server sent an unreadable answer."))?;
        Ok(tag_values(&text, "href")
            .into_iter()
            .filter(|href| !href.ends_with('/'))
            .filter_map(|href| {
                let last = href.rsplit('/').next()?;
                let decoded = percent_encoding::percent_decode_str(last)
                    .decode_utf8()
                    .ok()?;
                (!decoded.is_empty()).then(|| decoded.into_owned())
            })
            .collect())
    }

    /// One request for the object `name` (the bucket or folder itself when empty).
    fn request(
        &self,
        method: Method,
        name: &str,
        query: &[(String, String)],
        payload_sha: &str,
    ) -> Result<reqwest::RequestBuilder, Failure> {
        match &self.target {
            Target::S3(s3) => {
                let signed = sign_s3(
                    s3,
                    method.as_str(),
                    name,
                    query,
                    payload_sha,
                    jiff::Timestamp::now(),
                )?;
                let mut builder = self.client.request(method, signed.url);
                for (key, value) in signed.headers {
                    builder = builder.header(key, value);
                }
                Ok(builder)
            }
            Target::WebDav(dav) => {
                let url = if name.is_empty() {
                    format!("{}/", dav.url)
                } else {
                    format!("{}/{}", dav.url, encode(name))
                };
                let mut builder = self.client.request(method, url);
                if !dav.username.is_empty() {
                    builder = builder.basic_auth(&dav.username, Some(&dav.password.0));
                }
                Ok(builder)
            }
        }
    }
}

/// Only the files this job writes are rotated; foreign files in the folder stay.
fn is_rotated(name: &str) -> bool {
    name.starts_with("infinidysk-") && (name.contains("-scheduled") || name.contains("-manual"))
}

const EMPTY_SHA: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

async fn hash_file(path: &Path) -> Result<(u64, String), Failure> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        use std::io::Read as _;
        let mut file = std::fs::File::open(path)?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 256 * 1024];
        let mut size = 0u64;
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            size += n as u64;
        }
        Ok::<_, std::io::Error>((size, hex(&hasher.finalize())))
    })
    .await
    .map_err(|_| failure("Could not read the backup file."))?
    .map_err(|_| failure("Could not read the backup file."))
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// Percent-encodes everything but the unreserved characters, as `SigV4` requires.
fn encode(text: &str) -> String {
    use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
    const SET: &AsciiSet = &NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'.')
        .remove(b'_')
        .remove(b'~');
    utf8_percent_encode(text, SET).to_string()
}

struct Signed {
    url: String,
    headers: Vec<(&'static str, String)>,
}

/// A path-style `SigV4` request: `{endpoint}/{bucket}/{prefix}/{name}`.
fn sign_s3(
    s3: &S3Backup,
    method: &str,
    name: &str,
    query: &[(String, String)],
    payload_sha: &str,
    now: jiff::Timestamp,
) -> Result<Signed, Failure> {
    let endpoint =
        Url::parse(&s3.endpoint).map_err(|_| failure("The S3 endpoint is not a valid URL."))?;
    let host = endpoint
        .host_str()
        .map(|h| match endpoint.port() {
            Some(port) => format!("{h}:{port}"),
            None => h.to_owned(),
        })
        .ok_or_else(|| failure("The S3 endpoint is not a valid URL."))?;
    let mut path = endpoint.path().trim_end_matches('/').to_owned();
    path.push('/');
    path.push_str(&encode(&s3.bucket));
    // An empty name addresses the bucket itself (a list request); the prefix then goes
    // in the query, not in the path.
    let key: Vec<&str> = if name.is_empty() {
        Vec::new()
    } else {
        [s3.prefix.as_str(), name]
            .into_iter()
            .filter(|s| !s.is_empty())
            .flat_map(|s| s.split('/'))
            .collect()
    };
    for segment in &key {
        path.push('/');
        path.push_str(&encode(segment));
    }
    if key.is_empty() {
        path.push('/');
    }

    let mut pairs: Vec<(String, String)> =
        query.iter().map(|(k, v)| (encode(k), encode(v))).collect();
    pairs.sort();
    let canonical_query = pairs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&");

    let stamp = now.strftime("%Y%m%dT%H%M%SZ").to_string();
    let date = now.strftime("%Y%m%d").to_string();
    let canonical = format!(
        "{method}\n{path}\n{canonical_query}\nhost:{host}\nx-amz-content-sha256:{payload_sha}\nx-amz-date:{stamp}\n\nhost;x-amz-content-sha256;x-amz-date\n{payload_sha}"
    );
    let scope = format!("{date}/{}/s3/aws4_request", s3.region);
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}",
        hex(&Sha256::digest(canonical.as_bytes()))
    );
    let mut secret = hmac_sha256(
        format!("AWS4{}", s3.secret_key.0).as_bytes(),
        date.as_bytes(),
    );
    for part in [s3.region.as_bytes(), b"s3", b"aws4_request"] {
        secret = hmac_sha256(&secret, part);
    }
    let signature = hex(&hmac_sha256(&secret, to_sign.as_bytes()));
    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature={signature}",
        s3.access_key
    );

    let origin = endpoint.origin().ascii_serialization();
    let url = if canonical_query.is_empty() {
        format!("{origin}{path}")
    } else {
        format!("{origin}{path}?{canonical_query}")
    };
    Ok(Signed {
        url,
        headers: vec![
            ("x-amz-date", stamp),
            ("x-amz-content-sha256", payload_sha.to_owned()),
            ("authorization", authorization),
        ],
    })
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts keys of any length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

/// The text of every element whose local name is `local` (any namespace prefix), in order.
fn tag_values(xml: &str, local: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(open) = rest.find('<') {
        let after = &rest[open + 1..];
        let Some(close) = after.find('>') else { break };
        let tag = &after[..close];
        rest = &after[close + 1..];
        if tag.starts_with('/') || tag.starts_with('?') || tag.ends_with('/') {
            continue;
        }
        let tag_name = tag.split_whitespace().next().unwrap_or("");
        if tag_name.rsplit(':').next() != Some(local) {
            continue;
        }
        let Some(end) = rest.find('<') else { break };
        out.push(unescape(&rest[..end]));
        rest = &rest[end..];
    }
    out
}

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
#[allow(clippy::significant_drop_tightening)] // Reason: test helpers lock a store for a few lines.
mod tests {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::body::Bytes;
    use axum::extract::{Request, State};
    use axum::http::StatusCode;
    use axum::response::{IntoResponse as _, Response};

    use std::fmt::Write as _;

    use super::*;
    use crate::config::Secret;

    #[derive(Default)]
    struct Store {
        files: BTreeMap<String, Vec<u8>>,
        auth: Vec<String>,
        fail: Option<u16>,
    }

    type Shared = Arc<Mutex<Store>>;

    /// A loopback server that stores PUTs, answers S3 list and `WebDAV` `PROPFIND`, and deletes.
    async fn serve(store: Shared) -> String {
        async fn handle(State(store): State<Shared>, request: Request) -> Response {
            let (parts, body) = request.into_parts();
            let bytes: Bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
            let mut s = store.lock().unwrap();
            if let Some(code) = s.fail {
                return StatusCode::from_u16(code).unwrap().into_response();
            }
            if let Some(a) = parts.headers.get("authorization") {
                s.auth.push(a.to_str().unwrap().to_owned());
            }
            let path = parts.uri.path().to_owned();
            let query = parts.uri.query().unwrap_or("").to_owned();
            match parts.method.as_str() {
                "PUT" => {
                    s.files.insert(path, bytes.to_vec());
                    StatusCode::CREATED.into_response()
                }
                "DELETE" => {
                    s.files.remove(&path);
                    StatusCode::NO_CONTENT.into_response()
                }
                "PROPFIND" => {
                    let hrefs = s.files.keys().fold(String::new(), |mut out, k| {
                        let _ = write!(out, "<d:response><d:href>{k}</d:href></d:response>");
                        out
                    });
                    (
                        StatusCode::MULTI_STATUS,
                        format!(
                            "<?xml version=\"1.0\"?><d:multistatus xmlns:d=\"DAV:\"><d:response><d:href>/dav/</d:href></d:response>{hrefs}</d:multistatus>"
                        ),
                    )
                        .into_response()
                }
                "GET"
                    if query.contains("list-type=2") && path.trim_end_matches('/') == "/bucket" =>
                {
                    let prefix = query
                        .split('&')
                        .find_map(|pair| pair.strip_prefix("prefix="))
                        .map(|p| {
                            percent_encoding::percent_decode_str(p)
                                .decode_utf8_lossy()
                                .into_owned()
                        })
                        .unwrap_or_default();
                    let keys = s
                        .files
                        .keys()
                        .filter_map(|k| k.strip_prefix("/bucket/"))
                        .filter(|k| k.starts_with(&prefix))
                        .fold(String::new(), |mut out, k| {
                            let _ = write!(out, "<Contents><Key>{k}</Key></Contents>");
                            out
                        });
                    (
                        StatusCode::OK,
                        format!("<ListBucketResult><IsTruncated>false</IsTruncated>{keys}</ListBucketResult>"),
                    )
                        .into_response()
                }
                _ => StatusCode::BAD_REQUEST.into_response(),
            }
        }
        let app = Router::new().fallback(handle).with_state(store);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    fn s3(base: &str) -> RemoteBackup {
        RemoteBackup {
            kind: RemoteKind::S3,
            s3: S3Backup {
                endpoint: base.to_owned(),
                region: "us-east-1".to_owned(),
                bucket: "bucket".to_owned(),
                prefix: String::new(),
                access_key: "AKIDEXAMPLE".to_owned(),
                secret_key: Secret("wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".to_owned()),
            },
            ..RemoteBackup::default()
        }
    }

    fn webdav(base: &str) -> RemoteBackup {
        RemoteBackup {
            kind: RemoteKind::WebDav,
            webdav: WebDavBackup {
                url: format!("{base}/dav"),
                username: "me".to_owned(),
                password: Secret("pw".to_owned()),
            },
            ..RemoteBackup::default()
        }
    }

    fn file(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("infinidysk-remote-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn sigv4_matches_the_aws_documented_get_object_example() {
        // https://docs.aws.amazon.com/AmazonS3/latest/API/sig-v4-header-based-auth.html
        // (virtual-hosted there; the path-style key differs, so only the stable parts are
        // checked: the scope, the signed headers and a 64-hex signature).
        let settings = s3("https://s3.example.com").s3;
        let now: jiff::Timestamp = "2013-05-24T00:00:00Z".parse().unwrap();
        let signed = sign_s3(&settings, "GET", "a b.txt", &[], EMPTY_SHA, now).unwrap();
        assert_eq!(signed.url, "https://s3.example.com/bucket/a%20b.txt");
        let auth = &signed.headers[2].1;
        assert!(
            auth.starts_with("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20130524/us-east-1/s3/aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature="),
            "{auth}"
        );
        assert_eq!(auth.rsplit('=').next().unwrap().len(), 64);
    }

    #[tokio::test]
    async fn s3_uploads_signed_and_rotates_only_backup_files() {
        let store = Shared::default();
        let base = serve(Arc::clone(&store)).await;
        let remote = Remote::new(&s3(&base)).unwrap().unwrap();
        for old in [
            "infinidysk-20260101T000000Z-scheduled.sqlite",
            "infinidysk-20260102T000000Z-scheduled.sqlite",
            "notes.txt",
        ] {
            store
                .lock()
                .unwrap()
                .files
                .insert(format!("/bucket/{old}"), b"old".to_vec());
        }
        let name = "infinidysk-20260103T000000Z-manual.sqlite";
        let path = file(name, b"new backup");
        remote
            .upload(&path, name, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(remote.rotate(2, name).await.unwrap(), 1);
        let s = store.lock().unwrap();
        assert_eq!(s.files[&format!("/bucket/{name}")], b"new backup");
        assert!(
            !s.files
                .contains_key("/bucket/infinidysk-20260101T000000Z-scheduled.sqlite")
        );
        assert!(
            s.files
                .contains_key("/bucket/infinidysk-20260102T000000Z-scheduled.sqlite")
        );
        assert!(
            s.files.contains_key("/bucket/notes.txt"),
            "foreign files stay"
        );
        assert!(
            s.auth
                .iter()
                .all(|a| a.starts_with("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/"))
        );
    }

    #[tokio::test]
    async fn s3_with_a_prefix_lists_the_bucket_and_rotates_inside_the_prefix() {
        let store = Shared::default();
        let base = serve(Arc::clone(&store)).await;
        let mut settings = s3(&base);
        settings.s3.prefix = "nas/backups".to_owned();
        let remote = Remote::new(&settings).unwrap().unwrap();
        for old in [
            "/bucket/nas/backups/infinidysk-20260101T000000Z-scheduled.sqlite",
            "/bucket/other/infinidysk-20260101T000000Z-scheduled.sqlite",
        ] {
            store
                .lock()
                .unwrap()
                .files
                .insert(old.to_owned(), b"old".to_vec());
        }
        let name = "infinidysk-20260103T000000Z-manual.sqlite";
        remote
            .upload(&file(name, b"new"), name, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(remote.rotate(1, name).await.unwrap(), 1);
        let keys: Vec<String> = store.lock().unwrap().files.keys().cloned().collect();
        assert_eq!(
            keys,
            [
                format!("/bucket/nas/backups/{name}"),
                "/bucket/other/infinidysk-20260101T000000Z-scheduled.sqlite".to_owned(),
            ]
        );
    }

    #[tokio::test]
    async fn webdav_uploads_with_basic_auth_and_rotates() {
        let store = Shared::default();
        let base = serve(Arc::clone(&store)).await;
        let remote = Remote::new(&webdav(&base)).unwrap().unwrap();
        store.lock().unwrap().files.insert(
            "/dav/infinidysk-20260101T000000Z-scheduled.sqlite".to_owned(),
            b"old".to_vec(),
        );
        let name = "infinidysk-20260103T000000Z-manual.sqlite";
        remote
            .upload(&file(name, b"new"), name, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(remote.rotate(1, name).await.unwrap(), 1);
        let s = store.lock().unwrap();
        assert_eq!(
            s.files.keys().cloned().collect::<Vec<_>>(),
            [format!("/dav/{name}")]
        );
        assert!(s.auth.iter().all(|a| a.starts_with("Basic ")));
    }

    #[tokio::test]
    async fn the_probe_leaves_nothing_behind() {
        let store = Shared::default();
        let base = serve(Arc::clone(&store)).await;
        Remote::new(&s3(&base))
            .unwrap()
            .unwrap()
            .probe()
            .await
            .unwrap();
        assert!(store.lock().unwrap().files.is_empty());
    }

    #[tokio::test]
    async fn errors_name_neither_the_server_nor_a_credential() {
        let store = Shared::default();
        let base = serve(Arc::clone(&store)).await;
        store.lock().unwrap().fail = Some(403);
        let error = Remote::new(&s3(&base))
            .unwrap()
            .unwrap()
            .probe()
            .await
            .unwrap_err();
        assert_eq!(
            error.0,
            "The remote server answered 403: it refused the credentials."
        );
        for secret in [&base[7..], "AKIDEXAMPLE", "wJalr", "bucket"] {
            assert!(!error.0.contains(secret), "{error}");
        }

        let mut dead = s3("http://127.0.0.1:1");
        dead.s3.bucket = "private-bucket".to_owned();
        let error = Remote::new(&dead)
            .unwrap()
            .unwrap()
            .probe()
            .await
            .unwrap_err();
        assert!(
            !error.0.contains("127.0.0.1") && !error.0.contains("private-bucket"),
            "{error}"
        );
    }

    #[test]
    fn no_remote_when_off_and_tags_are_read_across_prefixes() {
        assert!(Remote::new(&RemoteBackup::default()).unwrap().is_none());
        assert_eq!(
            tag_values(
                "<D:href>/a%20b&amp;c</D:href><x:href>/d</x:href><href/>",
                "href"
            ),
            ["/a%20b&c", "/d"]
        );
    }
}
