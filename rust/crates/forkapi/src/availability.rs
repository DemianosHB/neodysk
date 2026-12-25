//! The shared availability service `AvailNZB` (#1258), off by default.
//!
//! Reading asks, with the service key, for one title by its `IMDb` id and only reorders a stream list: a local
//! check still decides before playback. Reporting is a second switch. Neither ever
//! sends an indexer download URL, a file name, an account name or a key of anything but
//! the service itself, and a provider host leaves only when the service's own public
//! backbone list already names it, so a private host never does.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::json;

use infinidysk_profiles::SearchOutcome;
use infinidysk_profiles::cache::Candidate;

/// The settings of one request (`search.availability_*`).
#[derive(Clone, Default)]
pub struct View {
    pub read: bool,
    pub report: bool,
    pub api_key: String,
    pub url: String,
}

impl std::fmt::Debug for View {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("View")
            .field("read", &self.read)
            .field("report", &self.report)
            .finish_non_exhaustive()
    }
}

const TIMEOUT: Duration = Duration::from_secs(5);
const MAX_BODY: u64 = 4 << 20;
const LIST_TTL: Duration = Duration::from_secs(600);
const HOSTS_TTL: Duration = Duration::from_secs(3600);
const MAX_LISTS: usize = 256;
const MAX_REPORTED: usize = 4096;

#[derive(Deserialize)]
struct NewKey {
    #[serde(default)]
    token: String,
}

/// Asks the service at `base` for a new key. It learns the name `neodysk` and the address
/// the request comes from. `None` when it cannot be reached or answers without a key.
pub async fn create_key(base: &str) -> Option<String> {
    let base = base.trim().trim_end_matches('/');
    let url = format!("{base}/api/v1/keys/roll_key");
    let response = client(&url)?
        .post(&url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(json!({ "name": "neodysk" }).to_string())
        .timeout(TIMEOUT)
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body = infinidysk_http::read_bounded(response, MAX_BODY)
        .await
        .ok()?;
    let key: NewKey = serde_json::from_slice(&body).ok()?;
    Some(key.token.trim().to_owned()).filter(|k| !k.is_empty())
}

/// Provider host → the backbone the service counts it under.
type Hosts = HashMap<String, String>;
/// Title id → when the service was asked and what it knew.
type Lists = HashMap<String, (Instant, Arc<Vec<Known>>)>;

struct Known {
    name: String,
    size: i64,
    /// Backbone → whether its last report found the release complete.
    backbones: HashMap<String, bool>,
}

#[derive(Default)]
pub(crate) struct Availability {
    lists: Mutex<Lists>,
    fetching: Mutex<HashSet<String>>,
    hosts: Mutex<Option<(Instant, Arc<Hosts>)>>,
    /// Details pages already reported, with their verdict: one report per release.
    reported: Mutex<HashSet<(String, bool)>>,
}

#[derive(Deserialize)]
struct Releases {
    #[serde(default)]
    releases: Vec<Release>,
}

#[derive(Deserialize)]
struct Release {
    #[serde(default, rename = "release_name")]
    name: String,
    #[serde(default)]
    size: i64,
    #[serde(default)]
    summary: HashMap<String, Status>,
}

#[derive(Deserialize)]
struct Status {
    #[serde(default)]
    healthy: bool,
}

#[derive(Deserialize)]
struct Backbones {
    #[serde(default)]
    provider_hostnames: HashMap<String, Vec<String>>,
}

/// The `tt…` id inside a content id such as `tt1:1:2` or `series:tt1:1:2`.
pub(crate) fn imdb_id(id: &str) -> Option<&str> {
    id.split(':').find(|p| {
        p.strip_prefix("tt")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    })
}

fn normalized(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Indexer sizes of one post differ a little, so within 5% counts as the same.
fn same_release(known: &Known, name: &str, size: i64) -> bool {
    known.name == name && known.size.abs_diff(size) <= size.unsigned_abs() / 20
}

fn client(url: &str) -> Option<reqwest::Client> {
    let host = reqwest::Url::parse(url).ok()?.host_str()?.to_owned();
    infinidysk_http::client(&infinidysk_http::Options {
        host: &host,
        skip_tls_verification: false,
        proxy: None,
        // No redirects: the service key must not follow one to another host.
        guard: Some(true),
    })
    .ok()
}

async fn get<T: serde::de::DeserializeOwned>(
    base: &str,
    path: &str,
    key: Option<&str>,
) -> Option<T> {
    let url = format!("{base}/api/v1{path}");
    let mut request = client(&url)?.get(&url).timeout(TIMEOUT);
    if let Some(key) = key {
        request = request.header("X-API-Key", key);
    }
    let response = request.send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body = infinidysk_http::read_complete(response, MAX_BODY)
        .await
        .ok()?;
    serde_json::from_slice(&body).ok()
}

impl Availability {
    async fn hosts(&self, base: &str) -> Option<Arc<Hosts>> {
        if let Some((at, hosts)) = self
            .hosts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            && at.elapsed() < HOSTS_TTL
        {
            return Some(Arc::clone(hosts));
        }
        let listed: Backbones = get(base, "/backbones", None).await?;
        let hosts: Arc<Hosts> = Arc::new(
            listed
                .provider_hostnames
                .into_iter()
                .flat_map(|(backbone, hosts)| {
                    hosts
                        .into_iter()
                        .map(move |h| (h.trim().to_ascii_lowercase(), backbone.clone()))
                })
                .collect(),
        );
        *self.hosts.lock().unwrap_or_else(PoisonError::into_inner) =
            Some((Instant::now(), Arc::clone(&hosts)));
        Some(hosts)
    }

    /// Fetches what the service knows about a title, in the background: a stream list
    /// never waits for it, so the answer counts from the next list on.
    pub(crate) fn refresh(self: &Arc<Self>, view: &View, imdb: &str) {
        let fresh = self
            .lists
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(imdb)
            .is_some_and(|(at, _)| at.elapsed() < LIST_TTL);
        // The service answers a title only with a key.
        if view.api_key.is_empty()
            || fresh
            || !self
                .fetching
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(imdb.to_owned())
        {
            return;
        }
        let (this, base, imdb) = (Arc::clone(self), view.url.clone(), imdb.to_owned());
        let key = view.api_key.clone();
        tokio::spawn(async move {
            this.hosts(&base).await;
            let listed: Option<Releases> =
                get(&base, &format!("/status/imdb/{imdb}"), Some(&key)).await;
            // A failed lookup is kept as empty, so a service that is down is not asked
            // again for every list.
            let known = listed
                .map_or_else(Vec::new, |l| l.releases)
                .into_iter()
                .map(|r| Known {
                    name: normalized(&r.name),
                    size: r.size,
                    backbones: r.summary.into_iter().map(|(b, s)| (b, s.healthy)).collect(),
                })
                .collect();
            let mut lists = this.lists.lock().unwrap_or_else(PoisonError::into_inner);
            if lists.len() >= MAX_LISTS {
                lists.clear();
            }
            lists.insert(imdb.clone(), (Instant::now(), Arc::new(known)));
            drop(lists);
            this.fetching
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&imdb);
        });
    }

    /// Moves releases the service found incomplete on every backbone of ours behind the
    /// others, and confirmed ones ahead within their resolution. Never drops one.
    pub(crate) fn order(&self, imdb: &str, providers: &[String], result: &mut SearchOutcome) {
        let Some((_, known)) = self
            .lists
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(imdb)
            .cloned()
        else {
            return;
        };
        let Some((_, hosts)) = self
            .hosts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        else {
            return;
        };
        let ours: HashSet<&str> = providers
            .iter()
            .filter_map(|p| hosts.get(&p.trim().to_ascii_lowercase()))
            .map(String::as_str)
            .collect();
        if ours.is_empty() {
            return;
        }
        let verdict = |c: &Candidate| {
            let name = normalized(&c.title);
            let release = known.iter().find(|k| same_release(k, &name, c.size))?;
            let mut of_ours = release
                .backbones
                .iter()
                .filter(|(b, _)| ours.contains(b.as_str()))
                .map(|(_, healthy)| *healthy)
                .peekable();
            of_ours.peek()?;
            Some(of_ours.any(|healthy| healthy))
        };
        let resolutions: Vec<_> = result
            .candidates
            .iter()
            .map(|c| infinidysk_search::quality::parse(Some(&c.title)).resolution)
            .collect();
        let keys: Vec<(bool, usize, bool)> = result
            .candidates
            .iter()
            .zip(&resolutions)
            .map(|(c, resolution)| {
                let verdict = verdict(c);
                let tier = resolutions
                    .iter()
                    .position(|r| r == resolution)
                    .unwrap_or(0);
                (verdict == Some(false), tier, verdict != Some(true))
            })
            .collect();
        let mut order: Vec<usize> = (0..keys.len()).collect();
        order.sort_by_key(|&i| keys[i]);
        if order.len() == result.play_tokens.len() {
            result.candidates = order
                .iter()
                .map(|&i| result.candidates[i].clone())
                .collect();
            result.play_tokens = order
                .iter()
                .map(|&i| result.play_tokens[i].clone())
                .collect();
        }
    }

    /// Tells the service whether a release was complete. Sends nothing for a release
    /// without a public details page or a title id, or when none of `providers` is in the
    /// service's public host list.
    pub(crate) fn report(
        self: &Arc<Self>,
        view: &View,
        candidate: &Candidate,
        content_id: &str,
        providers: Vec<String>,
        complete: bool,
    ) {
        let (Some(details), Some(imdb)) = (candidate.details_url.clone(), imdb_id(content_id))
        else {
            return;
        };
        if view.api_key.is_empty() {
            return;
        }
        let this = Arc::clone(self);
        let view = view.clone();
        let mut body = json!({
            "url": details,
            "release_name": candidate.title,
            "size": candidate.size,
            "status": complete,
            "imdb_id": imdb,
        });
        // With the size these make the service's release fingerprint; one alone does not.
        if let (Some(poster), Some(date)) = (&candidate.poster, candidate.usenet_date) {
            body["poster"] = json!(poster);
            body["usenet_date"] = json!(date.as_second());
        }
        tokio::spawn(async move {
            let Some(hosts) = this.hosts(&view.url).await else {
                return;
            };
            let known: Vec<String> = providers
                .iter()
                .map(|p| p.trim().to_ascii_lowercase())
                .filter(|p| hosts.contains_key(p))
                .collect();
            if known.is_empty() {
                return;
            }
            {
                let mut reported = this.reported.lock().unwrap_or_else(PoisonError::into_inner);
                if reported.len() >= MAX_REPORTED {
                    reported.clear();
                }
                if !reported.insert((details, complete)) {
                    return;
                }
            }
            body["provider_url"] = json!(known.join(","));
            let url = format!("{}/api/v1/report", view.url);
            let Some(client) = client(&url) else { return };
            let sent = client
                .post(&url)
                .header("X-API-Key", &view.api_key)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body.to_string())
                .timeout(TIMEOUT)
                .send()
                .await;
            match sent {
                Ok(r) if r.status().is_success() => {}
                Ok(r) => tracing::warn!(status = %r.status(), "availability report refused"),
                // Without the error itself: it can carry the configured address.
                Err(_) => tracing::warn!("availability report not delivered"),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_title_id_is_found_in_every_content_id_shape() {
        assert_eq!(imdb_id("tt1:1:2"), Some("tt1"));
        assert_eq!(imdb_id("movie:tt123"), Some("tt123"));
        assert_eq!(imdb_id("search:something"), None);
        assert_eq!(imdb_id("tt"), None);
    }
}
