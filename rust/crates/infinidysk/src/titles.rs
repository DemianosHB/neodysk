//! Title search (#1140): TMDB turns a name into movies and series with an `IMDb` id, which
//! the addon's own search then resolves to releases. Off without the user's key. Requests
//! are bounded and cached, and no error carries a URL or the key.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use utoipa::ToSchema;

pub mod api;
pub mod catalog;

/// The largest answer read from the metadata service.
const MAX_BODY: u64 = 1024 * 1024;
/// The largest poster.
const MAX_POSTER: u64 = 2 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(10);
/// How long an answer is reused, and how many are kept.
const CACHE_TTL: Duration = Duration::from_secs(600);
const CACHE_ENTRIES: usize = 128;
/// How long a title's `IMDb` id is remembered, which does not change, and for how many.
const ID_TTL: Duration = Duration::from_hours(7 * 24);
const ID_ENTRIES: usize = 4096;
const MAX_TITLES: usize = 20;
/// The longest name that is searched for.
pub const MAX_QUERY: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum TitleKind {
    Movie,
    Series,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct Title {
    /// The metadata service's id, used to ask for the releases.
    pub id: u64,
    pub kind: TitleKind,
    pub name: String,
    pub year: Option<i32>,
    /// The poster's file name, served by `/api/v1/titles/poster/{file}`.
    pub poster: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TitleError {
    /// The service did not answer in time or not at all.
    Unreachable,
    /// The service refused the key.
    Key,
    /// The service answered something unusable.
    Answer,
    /// The service's rate limit is reached.
    Busy,
    /// The service answered with an error.
    Failed,
}

impl TitleError {
    #[must_use]
    pub fn message(self) -> &'static str {
        match self {
            Self::Unreachable => "TMDB could not be reached",
            Self::Key => "TMDB refused the key",
            Self::Answer => "TMDB sent an answer that could not be read",
            Self::Busy => "TMDB is limiting requests; try again in a moment",
            Self::Failed => "TMDB answered with an error",
        }
    }
}

#[derive(Deserialize)]
struct Found {
    #[serde(default)]
    results: Vec<Hit>,
}

#[derive(Deserialize)]
struct Hit {
    #[serde(default)]
    id: u64,
    #[serde(default)]
    media_type: String,
    title: Option<String>,
    name: Option<String>,
    release_date: Option<String>,
    first_air_date: Option<String>,
    poster_path: Option<String>,
}

#[derive(Deserialize)]
struct ExternalIds {
    imdb_id: Option<String>,
}

/// A poster file name as the service gives it: letters, digits and one image suffix.
#[must_use]
pub fn poster_file(path: &str) -> Option<&str> {
    let file = path.strip_prefix('/').unwrap_or(path);
    let (stem, suffix) = file.rsplit_once('.')?;
    let plain = !stem.is_empty()
        && stem.len() <= 64
        && stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    (plain && matches!(suffix, "jpg" | "jpeg" | "png")).then_some(file)
}

/// A title's `IMDb` id and when it was read.
type Ids = HashMap<(TitleKind, u64), (Instant, Option<String>)>;

pub struct Titles {
    api: String,
    images: String,
    timeout: Duration,
    cache: Mutex<HashMap<String, (Instant, Vec<u8>)>>,
    ids: Mutex<Ids>,
}

impl Titles {
    /// TMDB, unless another base is given.
    #[must_use]
    pub fn from_bases(api: Option<String>, images: Option<String>) -> Self {
        Self::new(
            api.unwrap_or_else(|| "https://api.themoviedb.org/3".to_owned()),
            images.unwrap_or_else(|| "https://image.tmdb.org/t/p/w185".to_owned()),
        )
    }

    #[must_use]
    pub fn new(api: String, images: String) -> Self {
        Self {
            api,
            images,
            timeout: TIMEOUT,
            cache: Mutex::default(),
            ids: Mutex::default(),
        }
    }

    /// The movies and series whose name matches `query`, in the service's order.
    ///
    /// # Errors
    ///
    /// [`TitleError`] when the service fails.
    pub async fn search(
        &self,
        key: &str,
        query: &str,
        language: Option<&str>,
    ) -> Result<Vec<Title>, TitleError> {
        let mut params = vec![("query", query), ("include_adult", "false")];
        if let Some(language) = language {
            params.push(("language", language));
        }
        let found: Found = self.get(key, "/search/multi", &params).await?;
        Ok(found
            .results
            .into_iter()
            .filter_map(|hit| {
                let kind = match hit.media_type.as_str() {
                    "movie" => TitleKind::Movie,
                    "tv" => TitleKind::Series,
                    _ => return None,
                };
                let name = hit.title.or(hit.name).filter(|n| !n.is_empty())?;
                let year = hit
                    .release_date
                    .or(hit.first_air_date)
                    .and_then(|date| date.get(..4)?.parse().ok());
                Some(Title {
                    id: hit.id,
                    kind,
                    name,
                    year,
                    poster: hit
                        .poster_path
                        .as_deref()
                        .and_then(poster_file)
                        .map(str::to_owned),
                })
            })
            .take(MAX_TITLES)
            .collect())
    }

    /// The `IMDb` id of a title, `None` when the service knows none.
    ///
    /// # Errors
    ///
    /// [`TitleError`] when the service fails.
    pub async fn imdb_id(
        &self,
        key: &str,
        kind: TitleKind,
        id: u64,
    ) -> Result<Option<String>, TitleError> {
        let held = (kind, id);
        if let Some((at, imdb)) = self.ids.lock().await.get(&held)
            && at.elapsed() < ID_TTL
        {
            return Ok(imdb.clone());
        }
        let kind = match kind {
            TitleKind::Movie => "movie",
            TitleKind::Series => "tv",
        };
        let ids: ExternalIds = self
            .get(key, &format!("/{kind}/{id}/external_ids"), &[])
            .await?;
        let imdb = ids.imdb_id.filter(|imdb| {
            imdb.strip_prefix("tt")
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        });
        // A title without an id may get one: that answer lasts only as long as any other.
        if imdb.is_some() {
            let mut ids = self.ids.lock().await;
            if ids.len() >= ID_ENTRIES {
                ids.clear();
            }
            ids.insert(held, (Instant::now(), imdb.clone()));
        }
        Ok(imdb)
    }

    /// A poster's bytes. `file` is a name [`poster_file`] accepts.
    ///
    /// # Errors
    ///
    /// [`TitleError`] when the service fails.
    pub async fn poster(&self, file: &str) -> Result<Vec<u8>, TitleError> {
        self.fetch(&format!("{}/{file}", self.images), &[], None, MAX_POSTER)
            .await
    }

    async fn get<T: DeserializeOwned>(
        &self,
        key: &str,
        path: &str,
        params: &[(&str, &str)],
    ) -> Result<T, TitleError> {
        // The path and the parameters name the answer; the key does not change it.
        let cached_as = format!("{path}?{params:?}");
        let held = self
            .cache
            .lock()
            .await
            .get(&cached_as)
            .filter(|(at, _)| at.elapsed() < CACHE_TTL)
            .map(|(_, body)| body.clone());
        let body = if let Some(body) = held {
            body
        } else {
            let url = format!("{}{path}", self.api);
            // A read access token is a JWT and goes in a header; an API key is a query
            // parameter.
            let mut params = params.to_vec();
            let bearer = key.contains('.').then_some(key);
            if bearer.is_none() {
                params.push(("api_key", key));
            }
            let body = self.fetch(&url, &params, bearer, MAX_BODY).await?;
            self.keep(cached_as, body.clone()).await;
            body
        };
        serde_json::from_slice(&body).map_err(|_| TitleError::Answer)
    }

    async fn keep(&self, name: String, body: Vec<u8>) {
        let mut cache = self.cache.lock().await;
        cache.retain(|_, (at, _)| at.elapsed() < CACHE_TTL);
        if cache.len() >= CACHE_ENTRIES
            && let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(name, _)| name.clone())
        {
            cache.remove(&oldest);
        }
        cache.insert(name, (Instant::now(), body));
    }

    async fn fetch(
        &self,
        url: &str,
        params: &[(&str, &str)],
        bearer: Option<&str>,
        limit: u64,
    ) -> Result<Vec<u8>, TitleError> {
        let url = reqwest::Url::parse(url).map_err(|_| TitleError::Unreachable)?;
        let client = infinidysk_http::client(&infinidysk_http::Options {
            host: url.host_str().unwrap_or_default(),
            skip_tls_verification: false,
            proxy: None,
            guard: None,
        })
        .map_err(|_| TitleError::Unreachable)?;
        let mut request = client.get(url).timeout(self.timeout);
        if !params.is_empty() {
            request = request.query(params);
        }
        if let Some(token) = bearer {
            request = request.bearer_auth(token);
        }
        let response = request.send().await.map_err(|_| TitleError::Unreachable)?;
        match response.status().as_u16() {
            200..=299 => infinidysk_http::read_bounded(response, limit)
                .await
                .map_err(|_| TitleError::Answer),
            401 | 403 => Err(TitleError::Key),
            429 => Err(TitleError::Busy),
            _ => Err(TitleError::Failed),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::extract::RawQuery;
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::get;

    use super::*;

    async fn serve(app: axum::Router) -> Titles {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Titles::new(format!("http://{addr}/3"), format!("http://{addr}/img"))
    }

    const HITS: &str = r#"{"results":[
        {"id":7,"media_type":"movie","title":"Paper Harbor","release_date":"2031-05-02","poster_path":"/abc123.jpg"},
        {"id":8,"media_type":"person","name":"Somebody"},
        {"id":9,"media_type":"tv","name":"Glass Meridian","first_air_date":"","poster_path":"/../x.jpg"}]}"#;

    #[tokio::test]
    async fn hits_keep_movies_and_series_and_are_cached() {
        let asked = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&asked);
        let titles = serve(axum::Router::new().route(
            "/3/search/multi",
            get(move |RawQuery(query): RawQuery| {
                count.fetch_add(1, Ordering::SeqCst);
                let query = query.unwrap_or_default();
                assert!(query.contains("api_key=k3y"), "{query}");
                async { HITS }
            }),
        ))
        .await;
        let found = titles.search("k3y", "paper", None).await.unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].name, "Paper Harbor");
        assert_eq!(found[0].year, Some(2031));
        assert_eq!(found[0].poster.as_deref(), Some("abc123.jpg"));
        assert_eq!(found[1].kind, TitleKind::Series);
        assert_eq!((found[1].year, found[1].poster.clone()), (None, None));
        titles.search("k3y", "paper", None).await.unwrap();
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_read_access_token_goes_in_a_header() {
        let titles = serve(axum::Router::new().route(
            "/3/tv/9/external_ids",
            get(|headers: HeaderMap, RawQuery(query): RawQuery| async move {
                assert_eq!(headers["authorization"], "Bearer aaa.bbb.ccc");
                assert!(query.is_none(), "{query:?}");
                r#"{"imdb_id":"tt0000009"}"#
            }),
        ))
        .await;
        let imdb = titles.imdb_id("aaa.bbb.ccc", TitleKind::Series, 9).await;
        assert_eq!(imdb.unwrap().as_deref(), Some("tt0000009"));
    }

    #[tokio::test]
    async fn no_hits_a_refused_key_a_timeout_and_an_oversized_answer() {
        let mut titles = serve(
            axum::Router::new()
                .route("/3/search/multi", get(|| async { r#"{"results":[]}"# }))
                .route(
                    "/3/movie/1/external_ids",
                    get(|| async { (StatusCode::UNAUTHORIZED, "") }),
                )
                .route(
                    "/3/movie/2/external_ids",
                    get(|| async {
                        tokio::time::sleep(Duration::from_secs(5)).await;
                        "{}"
                    }),
                )
                .route(
                    "/3/movie/3/external_ids",
                    get(|| async { "x".repeat(2 * 1024 * 1024) }),
                )
                .route(
                    "/3/movie/4/external_ids",
                    get(|| async { (StatusCode::TOO_MANY_REQUESTS, "") }),
                )
                .route(
                    "/3/movie/5/external_ids",
                    get(|| async { (StatusCode::BAD_GATEWAY, "") }),
                ),
        )
        .await;
        titles.timeout = Duration::from_millis(200);
        assert_eq!(titles.search("k", "none", None).await, Ok(Vec::new()));
        let imdb = |id| titles.imdb_id("k", TitleKind::Movie, id);
        assert_eq!(imdb(1).await, Err(TitleError::Key));
        assert_eq!(imdb(2).await, Err(TitleError::Unreachable));
        assert_eq!(imdb(3).await, Err(TitleError::Answer));
        assert_eq!(imdb(4).await, Err(TitleError::Busy));
        assert_eq!(imdb(5).await, Err(TitleError::Failed));
    }

    #[test]
    fn only_a_plain_image_name_is_a_poster() {
        assert_eq!(poster_file("/a1_B-2.png"), Some("a1_B-2.png"));
        for bad in [
            "", "/", "/a.svg", "/a/b.jpg", "/..jpg", "/a.jpg?x", "%2e.jpg",
        ] {
            assert_eq!(poster_file(bad), None, "{bad}");
        }
    }
}
