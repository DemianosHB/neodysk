//! The title search routes (#1140). Both lists are reads, so every signed-in account may
//! call them; the releases come from [`Play::stream_list`], the addon's own path.
//!
//! [`Play::stream_list`]: infinidysk_forkapi::play::Play::stream_list

use std::sync::Arc;
use std::time::Instant;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use utoipa::ToSchema;

use super::{MAX_QUERY, Title, TitleError, TitleKind, poster_file};
use crate::admin::{Admin, Fail};

#[derive(Debug, Deserialize)]
pub struct TitlesQuery {
    q: Option<String>,
    language: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TitlesAnswer {
    pub titles: Vec<Title>,
}

#[derive(Debug, Deserialize)]
pub struct ReleasesQuery {
    kind: TitleKind,
    id: u64,
    profile: String,
    season: Option<u32>,
    episode: Option<u32>,
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Release {
    pub indexer: String,
    pub title: String,
    pub nzb_url: String,
    pub size: i64,
    #[schema(value_type = Option<String>, format = DateTime)]
    pub posted: Option<Timestamp>,
    pub language: Option<String>,
    pub subs: Option<String>,
    /// `available` when the preflight verifier recently confirmed the NZB.
    pub availability: Option<String>,
    /// The resolution the release name states.
    pub resolution: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ReleasesAnswer {
    pub results: Vec<Release>,
}

async fn key(admin: &Admin) -> Result<String, Fail> {
    let key = admin
        .config
        .read()
        .await
        .settings()
        .search
        .tmdb_api_key
        .0
        .trim()
        .to_owned();
    if key.is_empty() {
        return Err(Fail::Conflict(
            "The title search is off: no TMDB key is set".to_owned(),
        ));
    }
    Ok(key)
}

fn unavailable(error: TitleError) -> Fail {
    Fail::Unavailable(error.message().to_owned())
}

#[utoipa::path(get, path = "/api/v1/titles", tag = "titles",
    params(("q" = String, Query), ("language" = Option<String>, Query)),
    responses((status = 200, body = TitlesAnswer), (status = 409), (status = 503)))]
pub async fn get_titles(
    State(admin): State<Arc<Admin>>,
    Query(query): Query<TitlesQuery>,
) -> Result<Json<TitlesAnswer>, Fail> {
    let name = query.q.as_deref().map_or("", str::trim);
    if name.is_empty() || name.chars().count() > MAX_QUERY {
        return Err(Fail::Bad(format!(
            "q must hold 1 to {MAX_QUERY} characters"
        )));
    }
    let language = query
        .language
        .as_deref()
        .filter(|l| l.len() <= 5 && l.bytes().all(|b| b.is_ascii_alphabetic() || b == b'-'));
    let key = key(&admin).await?;
    let titles = admin
        .titles
        .search(&key, name, language)
        .await
        .map_err(unavailable)?;
    Ok(Json(TitlesAnswer { titles }))
}

#[utoipa::path(get, path = "/api/v1/titles/releases", tag = "titles",
    params(("kind" = TitleKind, Query), ("id" = u64, Query), ("profile" = String, Query),
        ("season" = Option<u32>, Query), ("episode" = Option<u32>, Query)),
    responses((status = 200, body = ReleasesAnswer), (status = 400), (status = 404),
        (status = 409), (status = 503)))]
pub async fn get_releases(
    State(admin): State<Arc<Admin>>,
    Query(query): Query<ReleasesQuery>,
) -> Result<Json<ReleasesAnswer>, Fail> {
    let arrived = Instant::now();
    if query.kind == TitleKind::Series && query.season.is_none() {
        return Err(Fail::Bad("A series needs a season".to_owned()));
    }
    let key = key(&admin).await?;
    let imdb = admin
        .titles
        .imdb_id(&key, query.kind, query.id)
        .await
        .map_err(unavailable)?
        .ok_or_else(|| Fail::Failed("TMDB knows no IMDb id for this title".to_owned()))?;
    let (r#type, id) = match (query.kind, query.season, query.episode) {
        (TitleKind::Movie, ..) => ("movie", imdb),
        (TitleKind::Series, Some(season), Some(episode)) => {
            ("series", format!("{imdb}:{season}:{episode}"))
        }
        (TitleKind::Series, season, _) => {
            ("season", format!("{imdb}:{}", season.unwrap_or_default()))
        }
    };
    let found = admin
        .play
        .stream_list(
            &query.profile,
            r#type,
            &id,
            arrived,
            &CancellationToken::new(),
        )
        .await
        .ok_or(Fail::NotFound)?;
    let results = found
        .candidates
        .iter()
        .map(|c| Release {
            indexer: c.indexer_name.clone(),
            title: c.title.clone(),
            nzb_url: c.nzb_url.clone(),
            size: c.size,
            posted: c.posted,
            language: c.language.clone(),
            subs: c.subs.clone(),
            availability: c.verified_available.then(|| "available".to_owned()),
            resolution: infinidysk_forkapi::search::resolution_name(&c.title).map(str::to_owned),
        })
        .collect();
    Ok(Json(ReleasesAnswer { results }))
}

#[utoipa::path(get, path = "/api/v1/titles/poster/{file}", tag = "titles",
    params(("file" = String, Path)),
    responses((status = 200, content_type = "image/jpeg"), (status = 404), (status = 503)))]
pub async fn get_poster(
    State(admin): State<Arc<Admin>>,
    Path(file): Path<String>,
) -> Result<Response, Fail> {
    let file = poster_file(&file).ok_or(Fail::NotFound)?;
    // Only while the feature is on: off means nothing is sent to TMDB.
    key(&admin).await?;
    let bytes = admin.titles.poster(file).await.map_err(unavailable)?;
    let kind = if std::path::Path::new(file)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("png"))
    {
        "image/png"
    } else {
        "image/jpeg"
    };
    Ok((
        [
            (header::CONTENT_TYPE, kind),
            (header::CACHE_CONTROL, "private, max-age=86400"),
        ],
        bytes,
    )
        .into_response())
}
