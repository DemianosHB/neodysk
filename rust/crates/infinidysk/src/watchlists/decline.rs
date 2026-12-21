//! Declining the Overseerr/Jellyseerr requests neodysk gave up on (#907).
//!
//! A request whose titles were all given up stays approved in Overseerr, so the person who
//! asked never learns that nothing will come. Declining is visible to them and cannot be
//! undone from here. It happens when an admin asks for it on the Watchlists page, or on its
//! own for a source with `decline_given_up` on. A request that was split into seasons is
//! declined only when every season gave up.

use std::collections::HashSet;

use infinidysk_db::{WatchlistItemRow, now_ms};

use super::item::SourceError;
use super::seerr::Seerr;
use super::{NO_RELEASE, Watchlists, db_error};
use crate::config::{WatchlistKind, WatchlistSource};

/// The state of an item whose request was declined.
pub const DECLINED: &str = "declined";
const DECLINED_DETAIL: &str = "Declined in Overseerr/Jellyseerr";

/// Why a decline did not happen.
#[derive(Debug, PartialEq, Eq)]
pub enum DeclineError {
    /// The source is not an Overseerr/Jellyseerr one.
    NotSeerr,
    /// The source has no such item.
    Unknown,
    /// The request still has titles that did not give up, in words.
    NotGivenUp(String),
    /// Overseerr/Jellyseerr or the database refused.
    Source(SourceError),
}

/// The request id in an item key: `seerr:{id}` or `seerr:{id}:s{season}`.
#[must_use]
pub fn request_of(key: &str) -> Option<u64> {
    let rest = key.strip_prefix("seerr:")?;
    let id = rest.split_once(':').map_or(rest, |(id, _)| id);
    id.parse().ok()
}

/// The items of one request: the request's own, or one per season.
fn of_request(rows: &[WatchlistItemRow], request: u64) -> Vec<&WatchlistItemRow> {
    rows.iter()
        .filter(|row| request_of(&row.item_key) == Some(request))
        .collect()
}

impl Watchlists {
    /// Declines the request behind the item `key`, when every title of that request gave up,
    /// and marks those titles declined.
    pub async fn decline(&self, source: &WatchlistSource, key: &str) -> Result<(), DeclineError> {
        if source.kind != WatchlistKind::Seerr {
            return Err(DeclineError::NotSeerr);
        }
        let request = request_of(key).ok_or(DeclineError::Unknown)?;
        let rows = self
            .db
            .watchlist_items(&source.id, i64::MAX)
            .await
            .map_err(|e| DeclineError::Source(db_error(&e)))?;
        let items = of_request(&rows, request);
        if !items.iter().any(|row| row.item_key == key) {
            return Err(DeclineError::Unknown);
        }
        if items.iter().any(|row| row.state == DECLINED) {
            // Seerr already declined it; a write that failed midway left some titles
            // unmarked, so finish marking those.
            let unmarked: Vec<&WatchlistItemRow> = items
                .iter()
                .copied()
                .filter(|row| row.state == "gave_up")
                .collect();
            return self
                .mark_declined(source, &unmarked)
                .await
                .map_err(DeclineError::Source);
        }
        if items.iter().any(|row| row.state != "gave_up") {
            return Err(DeclineError::NotGivenUp(
                "Only a request whose titles all gave up can be declined".to_owned(),
            ));
        }
        self.decline_request(source, request, &items)
            .await
            .map_err(DeclineError::Source)
    }

    /// Declines the requests of an opted-in source whose titles all gave up for lack of a
    /// release. A failure is logged and left for the next run.
    pub(super) async fn decline_given_up(
        &self,
        source: &WatchlistSource,
        on_list: &HashSet<String>,
    ) {
        if !source.decline_given_up || source.kind != WatchlistKind::Seerr {
            return;
        }
        let rows = match self.db.watchlist_items(&source.id, i64::MAX).await {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(reason = %error, "could not read the watchlist to decline requests");
                return;
            }
        };
        let mut done = HashSet::new();
        for row in rows.iter().filter(|r| on_list.contains(&r.item_key)) {
            let Some(request) = request_of(&row.item_key) else {
                continue;
            };
            if !done.insert(request) {
                continue;
            }
            let items = of_request(&rows, request);
            if !items
                .iter()
                .all(|r| r.state == "gave_up" && r.detail.starts_with(NO_RELEASE))
            {
                continue;
            }
            if let Err(error) = self.decline_request(source, request, &items).await {
                tracing::warn!(source = %source.name, request, reason = %error, "could not decline a given-up request");
            }
        }
    }

    async fn decline_request(
        &self,
        source: &WatchlistSource,
        request: u64,
        items: &[&WatchlistItemRow],
    ) -> Result<(), SourceError> {
        Seerr {
            base: &source.seerr_url,
            api_key: &source.seerr_api_key.0,
            keep_4k: false,
        }
        .decline(request)
        .await?;
        self.mark_declined(source, items).await
    }

    async fn mark_declined(
        &self,
        source: &WatchlistSource,
        items: &[&WatchlistItemRow],
    ) -> Result<(), SourceError> {
        let at = now_ms();
        for row in items {
            self.db
                .watchlist_outcome(
                    &source.id,
                    &row.item_key,
                    DECLINED,
                    DECLINED_DETAIL,
                    row.attempts,
                    at,
                )
                .await
                .map_err(|e| db_error(&e))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_request_is_read_from_an_item_key() {
        assert_eq!(request_of("seerr:7"), Some(7));
        assert_eq!(request_of("seerr:7:s2"), Some(7));
        assert_eq!(request_of("imdb:tt1"), None);
        assert_eq!(request_of("seerr:x"), None);
        assert_eq!(request_of("tmdb:movie:7"), None);
    }
}
