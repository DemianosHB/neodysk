//! The addon's title catalog (#1378): a name becomes movies or series with their `IMDb`
//! ids, which a player opens with its own metadata addon.

use std::time::Duration;

use futures_util::StreamExt as _;
use infinidysk_forkapi::TitleTile;
use tokio::time::{Instant, timeout_at};
use tracing::warn;

use super::{TitleError, TitleKind, Titles};

/// The longest a player waits for the list.
pub const DEADLINE: Duration = Duration::from_secs(5);
/// How many ids are asked for at once.
const LOOKUPS: usize = 5;
/// Where a player, which is not signed in here, loads a poster from.
const POSTERS: &str = "https://image.tmdb.org/t/p/w342";

/// The titles of `kind` whose name matches `query`, without those that have no `IMDb` id.
/// What fails or is late is left out, and logged once.
pub async fn lookup(
    titles: &Titles,
    key: &str,
    kind: TitleKind,
    query: &str,
    language: Option<&str>,
    wait: Duration,
) -> Vec<TitleTile> {
    if query.is_empty() || query.chars().count() > super::MAX_QUERY {
        return Vec::new();
    }
    let deadline = Instant::now() + wait;
    let warn_of = |error: TitleError| {
        warn!(
            reason = error.message(),
            "title catalog: TMDB search failed"
        );
    };
    let found = match timeout_at(deadline, titles.search(key, query, language)).await {
        Ok(Ok(found)) => found,
        Ok(Err(error)) => {
            warn_of(error);
            return Vec::new();
        }
        Err(_) => {
            warn_of(TitleError::Unreachable);
            return Vec::new();
        }
    };
    let resolved: Vec<_> = futures_util::stream::iter(found.into_iter().filter(|t| t.kind == kind))
        .map(|title| async move {
            let imdb = timeout_at(deadline, titles.imdb_id(key, kind, title.id))
                .await
                .unwrap_or(Err(TitleError::Unreachable));
            (title, imdb)
        })
        .buffered(LOOKUPS)
        .collect()
        .await;
    if let Some(error) = resolved.iter().find_map(|(_, imdb)| imdb.clone().err()) {
        warn_of(error);
    }
    resolved
        .into_iter()
        .filter_map(|(title, imdb)| {
            Some(TitleTile {
                imdb_id: imdb.ok()??,
                name: title.name,
                year: title.year,
                poster: title.poster.map(|file| format!("{POSTERS}/{file}")),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::routing::get;

    use super::*;

    #[tokio::test]
    async fn a_late_id_is_left_out_and_the_others_are_listed_in_order() {
        let hits = r#"{"results":[
            {"id":1,"media_type":"movie","title":"Slow Orchard"},
            {"id":2,"media_type":"movie","title":"Paper Harbor"}]}"#;
        let asked = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&asked);
        let app = axum::Router::new()
            .route("/3/search/multi", get(move || async move { hits }))
            .route(
                "/3/movie/1/external_ids",
                get(|| async {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    r#"{"imdb_id":"tt0000001"}"#
                }),
            )
            .route(
                "/3/movie/2/external_ids",
                get(move || {
                    count.fetch_add(1, Ordering::SeqCst);
                    async { r#"{"imdb_id":"tt0000002"}"# }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let titles = Titles::new(format!("http://{addr}/3"), String::new());

        let wait = Duration::from_millis(500);
        let found = lookup(&titles, "k", TitleKind::Movie, "p", None, wait).await;
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].imdb_id, "tt0000002");
        lookup(&titles, "k", TitleKind::Movie, "p", None, wait).await;
        assert_eq!(asked.load(Ordering::SeqCst), 1, "the id is remembered");
    }
}
