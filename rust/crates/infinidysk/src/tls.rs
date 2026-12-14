//! The TLS certificate shared by the HTTPS web interface and the NNTP listener (#570).
//!
//! Without `tls.cert_file` and `tls.key_file` neodysk generates a self-signed certificate
//! once and keeps it in `<config folder>/tls/`, so TLS works on the first start. It is made
//! again only when the names it must cover change or it nears its end. A certificate from a
//! CA replaces it by naming two PEM files; the files are read again whenever they change
//! (a renewal by certbot, Caddy or a script needs no restart).
//!
//! Everything that serves TLS takes its [`rustls::ServerConfig`] from [`Tls::server_config`],
//! so they all present the same certificate and all follow a reload.

use std::fs;
use std::io::Write as _;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context as _, anyhow};
use rcgen::{CertificateParams, DnType, KeyPair, SanType};
use rustls::ServerConfig;
use rustls::crypto::aws_lc_rs;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use serde::Serialize;
use sha2::{Digest as _, Sha256};
use utoipa::ToSchema;

use crate::config::Settings;

/// Days a generated certificate is valid.
const VALID_DAYS: i64 = 825;
/// A generated certificate this close to its end is made again.
const RENEW_DAYS: i64 = 30;
/// How often a handshake looks at the certificate files for a change.
const WATCH: Duration = Duration::from_secs(10);

const CERT_FILE: &str = "self-signed.pem";
const KEY_FILE: &str = "self-signed.key";
const META_FILE: &str = "self-signed.json";

/// What the generated certificate was made for, kept beside it.
#[derive(serde::Serialize, serde::Deserialize, PartialEq, Eq)]
struct Meta {
    names: Vec<String>,
    /// Unix milliseconds.
    not_after_ms: i64,
}

/// The names and files the certificate comes from.
#[derive(Clone, PartialEq, Eq)]
struct Source {
    cert_file: String,
    key_file: String,
    names: Vec<String>,
}

impl Source {
    fn of(settings: &Settings) -> Self {
        let tls = &settings.tls;
        let mut names: Vec<String> = ["localhost", "127.0.0.1", "::1"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        names.extend(public_host(&settings.network.public_url));
        names.extend(tls.names.iter().cloned());
        names.sort();
        names.dedup();
        Self {
            cert_file: tls.cert_file.clone(),
            key_file: tls.key_file.clone(),
            names,
        }
    }

    fn custom(&self) -> bool {
        !self.cert_file.is_empty()
    }
}

/// The host of `network.public_url`, if it has one.
fn public_host(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let host = rest.split(['/', '?', '#']).next()?;
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    let host = if let Some(inner) = host.strip_prefix('[') {
        inner.split(']').next()?
    } else {
        host.split(':').next()?
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// A certificate in use, and what to compare against to see a file change.
struct Loaded {
    key: Arc<CertifiedKey>,
    fingerprint: String,
    /// `None` for a certificate from files, whose end is not read.
    not_after_ms: Option<i64>,
    stamp: Vec<Option<(SystemTime, u64)>>,
    source: Source,
    /// Why the files in `source` are not in use, when the generated certificate stands in.
    error: Option<String>,
}

struct Inner {
    dir: PathBuf,
    loaded: RwLock<Loaded>,
    checked: Mutex<Instant>,
}

/// The shared certificate. Cloning shares it.
#[derive(Clone)]
pub struct Tls {
    inner: Arc<Inner>,
}

/// What the admin API reports about the certificate in use.
#[derive(Serialize, ToSchema)]
pub struct CertificateInfo {
    /// `generated` or `files`.
    pub source: String,
    /// The names a generated certificate covers; empty for one from files.
    pub names: Vec<String>,
    /// Lowercase hex SHA-256 of the leaf certificate, to compare when trusting it.
    pub fingerprint_sha256: String,
    /// Unix milliseconds a generated certificate ends; not known for one from files.
    pub not_after_ms: Option<i64>,
    /// Why the configured files are not in use and the generated certificate stands in.
    pub error: Option<String>,
}

impl Tls {
    /// Loads the configured certificate, or the generated one, which is made if missing. A
    /// configured pair that cannot be read is reported in [`Self::info`] and the generated
    /// certificate serves meanwhile, so a typo does not stop neodysk starting.
    pub fn new(config_dir: &Path, settings: &Settings) -> anyhow::Result<Self> {
        let dir = config_dir.join("tls");
        let loaded = Self::load(&dir, &Source::of(settings))?;
        Ok(Self {
            inner: Arc::new(Inner {
                dir,
                loaded: RwLock::new(loaded),
                checked: Mutex::new(Instant::now()),
            }),
        })
    }

    fn load(dir: &Path, source: &Source) -> anyhow::Result<Loaded> {
        if source.custom() {
            match from_files(source) {
                Ok(loaded) => return Ok(loaded),
                Err(error) => {
                    tracing::warn!(
                        cert = %source.cert_file,
                        reason = %format!("{error:#}"),
                        "the TLS certificate files cannot be used; serving the generated certificate"
                    );
                    let mut loaded = generated(dir, source)?;
                    loaded.error = Some(format!("{error:#}"));
                    return Ok(loaded);
                }
            }
        }
        generated(dir, source)
    }

    /// Applies saved settings: a new file pair or new names take effect for the next
    /// handshake. A pair that cannot be read leaves the certificate in use.
    pub fn configure(&self, settings: &Settings) -> anyhow::Result<()> {
        let source = Source::of(settings);
        let same = self
            .inner
            .loaded
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .source
            == source;
        if same {
            return Ok(());
        }
        let loaded = Self::load(&self.inner.dir, &source)?;
        *self
            .inner
            .loaded
            .write()
            .unwrap_or_else(PoisonError::into_inner) = loaded;
        Ok(())
    }

    /// Reads the certificate files again when they changed. Returns whether it swapped.
    pub fn reload_if_changed(&self) -> bool {
        let (source, stamp) = {
            let loaded = self
                .inner
                .loaded
                .read()
                .unwrap_or_else(PoisonError::into_inner);
            (loaded.source.clone(), loaded.stamp.clone())
        };
        if !source.custom() || stamp_of(&source) == stamp {
            return false;
        }
        match from_files(&source) {
            Ok(loaded) => {
                tracing::info!(cert = %source.cert_file, "the TLS certificate files changed; using the new certificate");
                *self
                    .inner
                    .loaded
                    .write()
                    .unwrap_or_else(PoisonError::into_inner) = loaded;
                true
            }
            Err(error) => {
                tracing::warn!(
                    cert = %source.cert_file,
                    reason = %format!("{error:#}"),
                    "the changed TLS certificate files cannot be used; keeping the current certificate"
                );
                false
            }
        }
    }

    /// The rustls configuration to serve with. `alpn` lists the protocols to offer, such as
    /// `http/1.1`; empty offers none.
    pub fn server_config(&self, alpn: &[&[u8]]) -> anyhow::Result<Arc<ServerConfig>> {
        let mut config =
            ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
                .with_safe_default_protocol_versions()
                .context("TLS protocol versions")?
                .with_no_client_auth()
                .with_cert_resolver(Arc::new(Resolver(self.clone())));
        config.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
        Ok(Arc::new(config))
    }

    /// The certificate in use, for the admin API.
    pub fn info(&self) -> CertificateInfo {
        let loaded = self
            .inner
            .loaded
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let custom = loaded.source.custom() && loaded.error.is_none();
        CertificateInfo {
            source: if custom { "files" } else { "generated" }.to_owned(),
            names: if custom {
                Vec::new()
            } else {
                // Only the names `make` put into the certificate.
                loaded
                    .source
                    .names
                    .iter()
                    .filter(|n| san(n).is_some())
                    .cloned()
                    .collect()
            },
            fingerprint_sha256: loaded.fingerprint.clone(),
            not_after_ms: loaded.not_after_ms,
            error: loaded.error.clone(),
        }
    }

    /// The leaf certificate as PEM, to trust it in a client.
    pub fn leaf_pem(&self) -> String {
        let loaded = self
            .inner
            .loaded
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        loaded
            .key
            .cert
            .first()
            .map_or_else(String::new, |der| pem("CERTIFICATE", der.as_ref()))
    }

    fn current(&self) -> Arc<CertifiedKey> {
        let due = {
            let mut checked = self
                .inner
                .checked
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let due = checked.elapsed() >= WATCH;
            if due {
                *checked = Instant::now();
            }
            due
        };
        if due {
            self.reload_if_changed();
        }
        Arc::clone(
            &self
                .inner
                .loaded
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .key,
        )
    }
}

/// The certificate the HTTPS web interface and the NNTP listener present.
#[utoipa::path(get, path = "/api/v1/tls", tag = "tls",
    responses((status = 200, body = CertificateInfo)))]
pub async fn get_certificate(
    axum::extract::State(admin): axum::extract::State<Arc<crate::admin::Admin>>,
) -> axum::Json<CertificateInfo> {
    axum::Json(admin.live.tls().info())
}

/// The certificate itself as PEM, to trust a generated one in a browser or client. The
/// private key is never served.
#[utoipa::path(get, path = "/api/v1/tls/certificate", tag = "tls",
    responses((status = 200, content_type = "application/x-pem-file", body = String)))]
pub async fn get_certificate_pem(
    axum::extract::State(admin): axum::extract::State<Arc<crate::admin::Admin>>,
) -> impl axum::response::IntoResponse {
    (
        [
            (axum::http::header::CONTENT_TYPE, "application/x-pem-file"),
            (
                axum::http::header::CONTENT_DISPOSITION,
                "attachment; filename=\"neodysk.pem\"",
            ),
        ],
        admin.live.tls().leaf_pem(),
    )
}

/// The certificate routes, merged into the admin router.
pub fn router() -> axum::Router<Arc<crate::admin::Admin>> {
    axum::Router::new()
        .route("/api/v1/tls", axum::routing::get(get_certificate))
        .route(
            "/api/v1/tls/certificate",
            axum::routing::get(get_certificate_pem),
        )
}

#[derive(Debug)]
struct Resolver(Tls);

impl std::fmt::Debug for Tls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Tls")
    }
}

impl ResolvesServerCert for Resolver {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.0.current())
    }
}

fn stamp_of(source: &Source) -> Vec<Option<(SystemTime, u64)>> {
    [&source.cert_file, &source.key_file]
        .into_iter()
        .map(|path| {
            let meta = fs::metadata(path).ok()?;
            Some((meta.modified().ok()?, meta.len()))
        })
        .collect()
}

fn from_files(source: &Source) -> anyhow::Result<Loaded> {
    let stamp = stamp_of(source);
    let cert_pem = fs::read(&source.cert_file)
        .with_context(|| format!("reading the certificate file {}", source.cert_file))?;
    let key_pem = fs::read(&source.key_file)
        .with_context(|| format!("reading the key file {}", source.key_file))?;
    let chain = CertificateDer::pem_slice_iter(&cert_pem)
        .collect::<Result<Vec<_>, _>>()
        .context("the certificate file is not PEM")?;
    if chain.is_empty() {
        return Err(anyhow!("the certificate file holds no certificate"));
    }
    let key =
        PrivateKeyDer::from_pem_slice(&key_pem).context("the key file holds no private key")?;
    let signing = aws_lc_rs::sign::any_supported_type(&key).context("the key is not supported")?;
    let certified = CertifiedKey::new(chain, signing);
    certified
        .keys_match()
        .context("the key does not belong to the certificate")?;
    Ok(Loaded {
        fingerprint: fingerprint(&certified),
        key: Arc::new(certified),
        not_after_ms: None,
        stamp,
        source: source.clone(),
        error: None,
    })
}

fn fingerprint(key: &CertifiedKey) -> String {
    use std::fmt::Write as _;
    let leaf = key.cert.first().map_or(&[][..], |der| der.as_ref());
    Sha256::digest(leaf)
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

fn pem(label: &str, der: &[u8]) -> String {
    use base64::Engine as _;
    let body = base64::engine::general_purpose::STANDARD.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for line in body.as_bytes().chunks(64) {
        out.push_str(&String::from_utf8_lossy(line));
        out.push('\n');
    }
    out.push_str("-----END ");
    out.push_str(label);
    out.push_str("-----\n");
    out
}

fn now_ms() -> i64 {
    infinidysk_db::now_ms()
}

/// The generated certificate for `source.names`: the kept one when it still fits, else a
/// new one written beside it.
fn generated(dir: &Path, source: &Source) -> anyhow::Result<Loaded> {
    let wanted = Meta {
        names: source.names.clone(),
        not_after_ms: 0,
    };
    let kept = fs::read(dir.join(META_FILE))
        .ok()
        .and_then(|raw| serde_json::from_slice::<Meta>(&raw).ok())
        .filter(|meta| {
            meta.names == wanted.names && meta.not_after_ms - now_ms() > RENEW_DAYS * 24 * 3_600_000
        });
    if let Some(meta) = kept
        && let Ok(mut loaded) = read_generated(dir, source)
    {
        loaded.not_after_ms = Some(meta.not_after_ms);
        return Ok(loaded);
    }
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let not_after_ms = now_ms() + VALID_DAYS * 24 * 3_600_000;
    let (cert_pem, key_pem) = make(&source.names)?;
    write_private(&dir.join(KEY_FILE), key_pem.as_bytes())?;
    write_private(&dir.join(CERT_FILE), cert_pem.as_bytes())?;
    write_private(
        &dir.join(META_FILE),
        &serde_json::to_vec(&Meta {
            names: source.names.clone(),
            not_after_ms,
        })?,
    )?;
    tracing::info!(names = ?source.names, dir = %dir.display(), "generated a self-signed TLS certificate");
    let mut loaded = read_generated(dir, source)?;
    loaded.not_after_ms = Some(not_after_ms);
    Ok(loaded)
}

fn read_generated(dir: &Path, source: &Source) -> anyhow::Result<Loaded> {
    let files = Source {
        cert_file: dir.join(CERT_FILE).display().to_string(),
        key_file: dir.join(KEY_FILE).display().to_string(),
        names: source.names.clone(),
    };
    let mut loaded = from_files(&files)?;
    // The source stays what the settings asked for, so a settings change is compared with it.
    loaded.source = source.clone();
    loaded.stamp = Vec::new();
    Ok(loaded)
}

/// The subject alternative name for `name`, or none when it is no address and no valid
/// DNS name.
fn san(name: &str) -> Option<SanType> {
    if let Ok(ip) = name.parse::<IpAddr>() {
        Some(SanType::IpAddress(ip))
    } else {
        name.to_owned().try_into().ok().map(SanType::DnsName)
    }
}

/// A new self-signed certificate and its key, as PEM.
fn make(names: &[String]) -> anyhow::Result<(String, String)> {
    let mut params = CertificateParams::default();
    let mut sans = Vec::new();
    for name in names {
        // A name that is no valid DNS name (a public URL host with non-ASCII characters, say)
        // is left out, so it can never stop neodysk from starting.
        if let Some(san) = san(name) {
            sans.push(san);
        } else {
            tracing::warn!(
                %name,
                "not a valid certificate name; the generated certificate leaves it out"
            );
        }
    }
    params.subject_alt_names = sans;
    params
        .distinguished_name
        .push(DnType::CommonName, "neodysk");
    let today = jiff::tz::TimeZone::UTC
        .to_datetime(jiff::Timestamp::now())
        .date();
    let end = today
        .checked_add(jiff::Span::new().days(VALID_DAYS))
        .context("computing the certificate end")?;
    let start = today
        .checked_sub(jiff::Span::new().days(1))
        .context("computing the certificate start")?;
    params.not_before = rcgen::date_time_ymd(i32::from(start.year()), month(start), day(start));
    params.not_after = rcgen::date_time_ymd(i32::from(end.year()), month(end), day(end));
    let key = KeyPair::generate().context("generating the TLS key")?;
    let cert = params
        .self_signed(&key)
        .context("signing the TLS certificate")?;
    Ok((
        pem("CERTIFICATE", cert.der().as_ref()),
        pem("PRIVATE KEY", &key.serialize_der()),
    ))
}

fn month(date: jiff::civil::Date) -> u8 {
    u8::try_from(date.month()).unwrap_or(1)
}

fn day(date: jiff::civil::Date) -> u8 {
    u8::try_from(date.day()).unwrap_or(1)
}

/// Writes `bytes` readable by the owner only, through a temporary file so a reader never
/// sees half a file.
fn write_private(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    use std::os::unix::fs::OpenOptionsExt as _;
    // One temporary name per target, so writes of the certificate, key and meta file
    // never share a file.
    let mut tmp_name = path.file_name().unwrap_or_default().to_owned();
    tmp_name.push(".tmp");
    let tmp = path.with_file_name(tmp_name);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .with_context(|| format!("writing {}", tmp.display()))?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("infinidysk-tls-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn settings(names: &[&str]) -> Settings {
        let mut s = Settings::default();
        s.tls.names = names.iter().map(|n| (*n).to_owned()).collect();
        s
    }

    #[test]
    fn a_self_signed_certificate_is_made_once_and_kept_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = dir();
        let first = Tls::new(&dir, &settings(&[])).expect("generated");
        let info = first.info();
        assert_eq!(info.source, "generated");
        assert!(info.names.contains(&"localhost".to_owned()));
        assert!(info.names.contains(&"127.0.0.1".to_owned()));
        assert_eq!(info.fingerprint_sha256.len(), 64);
        assert!(info.not_after_ms.is_some());
        let mode = fs::metadata(dir.join("tls").join(KEY_FILE))
            .expect("key file")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "the key is for the owner only");
        // A restart finds the same certificate instead of making a new one.
        let second = Tls::new(&dir, &settings(&[])).expect("kept");
        assert_eq!(second.info().fingerprint_sha256, info.fingerprint_sha256);
    }

    #[test]
    fn new_names_make_a_new_certificate_that_covers_them() {
        let dir = dir();
        let tls = Tls::new(&dir, &settings(&[])).expect("generated");
        let before = tls.info().fingerprint_sha256;
        tls.configure(&settings(&["media.example.com", "192.168.1.9"]))
            .expect("configure");
        let info = tls.info();
        assert_ne!(info.fingerprint_sha256, before);
        assert!(info.names.contains(&"media.example.com".to_owned()));
        assert!(info.names.contains(&"192.168.1.9".to_owned()));
        // The same settings again change nothing.
        tls.configure(&settings(&["media.example.com", "192.168.1.9"]))
            .expect("configure again");
        assert_eq!(tls.info().fingerprint_sha256, info.fingerprint_sha256);
    }

    #[test]
    fn the_public_url_host_is_covered() {
        let mut s = Settings::default();
        s.network.public_url = "https://Media.Example.com:8443/neodysk".to_owned();
        let names = Source::of(&s).names;
        assert!(names.contains(&"media.example.com".to_owned()));
        assert_eq!(public_host("http://[::1]:3000"), Some("::1".to_owned()));
        assert_eq!(
            public_host("https://user@host.lan/"),
            Some("host.lan".to_owned())
        );
        assert_eq!(public_host(""), None);
    }

    #[test]
    fn a_name_that_is_no_dns_name_is_left_out_instead_of_failing() {
        let (cert, _) =
            make(&["m\u{fc}nchen".to_owned(), "ok.example.com".to_owned()]).expect("pair");
        assert!(cert.contains("BEGIN CERTIFICATE"));
        assert!(make(&["m\u{fc}nchen".to_owned()]).is_ok());
    }

    #[test]
    fn the_reported_names_leave_out_the_ones_the_certificate_lacks() {
        let mut s = Settings::default();
        s.network.public_url = "https://m\u{fc}nchen.example.com/".to_owned();
        let dir = dir();
        let tls = Tls::new(&dir, &s).expect("tls");
        let names = tls.info().names;
        assert!(names.contains(&"localhost".to_owned()));
        assert!(!names.iter().any(|n| !n.is_ascii()), "{names:?}");
    }

    #[test]
    fn private_files_use_their_own_temporary_names() {
        let dir = dir();
        write_private(&dir.join("a.pem"), b"a").expect("a");
        write_private(&dir.join("a.key"), b"b").expect("b");
        assert_eq!(fs::read(dir.join("a.pem")).expect("read"), b"a");
        assert_eq!(fs::read(dir.join("a.key")).expect("read"), b"b");
        assert!(!dir.join("a.pem.tmp").exists());
    }

    #[test]
    fn a_certificate_from_files_replaces_the_generated_one_and_follows_a_change() {
        let dir = dir();
        let (cert, key) = make(&["ca.example.com".to_owned()]).expect("pair");
        let (cert_file, key_file) = (dir.join("chain.pem"), dir.join("key.pem"));
        fs::write(&cert_file, &cert).expect("cert");
        fs::write(&key_file, &key).expect("key");
        let mut s = settings(&[]);
        s.tls.cert_file = cert_file.display().to_string();
        s.tls.key_file = key_file.display().to_string();
        let tls = Tls::new(&dir, &s).expect("files");
        let info = tls.info();
        assert_eq!((info.source.as_str(), info.error), ("files", None));
        assert!(info.names.is_empty() && info.not_after_ms.is_none());
        assert!(tls.leaf_pem().starts_with("-----BEGIN CERTIFICATE-----"));
        // A renewal replaces the files; the next look picks it up without a restart.
        let (renewed, renewed_key) = make(&["ca.example.com".to_owned()]).expect("renewed");
        fs::write(&cert_file, &renewed).expect("cert");
        fs::write(&key_file, &renewed_key).expect("key");
        assert!(tls.reload_if_changed());
        assert_ne!(tls.info().fingerprint_sha256, info.fingerprint_sha256);
        assert!(!tls.reload_if_changed(), "nothing changed since");
    }

    #[test]
    fn files_that_cannot_be_used_fall_back_to_the_generated_certificate_with_the_reason() {
        let dir = dir();
        let (cert, _) = make(&["a.example.com".to_owned()]).expect("pair");
        let (_, other_key) = make(&["b.example.com".to_owned()]).expect("other");
        let (cert_file, key_file) = (dir.join("chain.pem"), dir.join("key.pem"));
        fs::write(&cert_file, &cert).expect("cert");
        fs::write(&key_file, &other_key).expect("key");
        let mut s = settings(&[]);
        s.tls.cert_file = cert_file.display().to_string();
        s.tls.key_file = key_file.display().to_string();
        let tls = Tls::new(&dir, &s).expect("falls back");
        let info = tls.info();
        assert_eq!(info.source, "generated");
        assert!(
            info.error.is_some_and(|e| e.contains("does not belong")),
            "the reason is reported"
        );
        s.tls.cert_file = dir.join("missing.pem").display().to_string();
        let missing = Tls::new(&dir, &s).expect("falls back");
        assert!(missing.info().error.is_some());
    }

    #[tokio::test]
    async fn a_client_that_trusts_the_certificate_completes_a_handshake() {
        use rustls::RootCertStore;
        use rustls::pki_types::ServerName;
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let tls = Tls::new(&dir(), &settings(&[])).expect("generated");
        let acceptor = tokio_rustls::TlsAcceptor::from(tls.server_config(&[]).expect("config"));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.expect("accept");
            let mut stream = acceptor.accept(tcp).await.expect("server handshake");
            stream.write_all(b"hello").await.expect("write");
            stream.shutdown().await.expect("shutdown");
        });
        let leaf = CertificateDer::from_pem_slice(tls.leaf_pem().as_bytes()).expect("leaf");
        let mut roots = RootCertStore::empty();
        roots.add(leaf).expect("trust the leaf");
        let client =
            rustls::ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
                .with_safe_default_protocol_versions()
                .expect("versions")
                .with_root_certificates(roots)
                .with_no_client_auth();
        let connector = tokio_rustls::TlsConnector::from(Arc::new(client));
        let tcp = tokio::net::TcpStream::connect(addr).await.expect("connect");
        let mut stream = connector
            .connect(ServerName::try_from("localhost").expect("name"), tcp)
            .await
            .expect("client handshake");
        let mut got = String::new();
        stream.read_to_string(&mut got).await.expect("read");
        assert_eq!(got, "hello");
        server.await.expect("server");
    }
}
