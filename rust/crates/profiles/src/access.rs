//! #794: per-person access tokens. The `{token}` segment of an addon, Newznab or play URL
//! is either a search profile's token (shared by everyone who installed that profile) or an
//! access token that stands for one person on one profile. Revoking an access token ends
//! that person's installs and leaves the profile and every other token alone.
//!
//! The rows live in `addon_tokens` (migration 0040); [`AccessTokens::hydrate`] loads the
//! usable ones into memory so a request resolves without a database read, and a revocation
//! drops the entry at once.

use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use infinidysk_core::link::{Limits, LinkMeter, Slot};
use infinidysk_db::{AddonToken, Db, hash_nntp_token};
use uuid::Uuid;

/// Every raw access token starts with this, so a pasted one is recognizable in a leak scan
/// and a profile token is never mistaken for one.
pub const PREFIX: &str = "ndaddon_";

/// How often a token's `last_used_at` is written at most.
const TOUCH_EVERY: Duration = Duration::from_secs(60);

/// What a usable access token stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Access {
    pub id: Uuid,
    /// Who it is for; shown in Sessions and the Watchdog log.
    pub label: String,
    /// The `token` of the search profile it searches with.
    pub profile_token: String,
}

/// A fresh raw token: 256 random bits as hex behind [`PREFIX`].
fn new_secret() -> String {
    format!(
        "{PREFIX}{}{}",
        Uuid::new_v4().simple(),
        Uuid::new_v4().simple()
    )
}

/// The calendar month in the server's time zone, as `year * 100 + month`.
fn current_month() -> i32 {
    let today = jiff::tz::TimeZone::system().to_datetime(jiff::Timestamp::now());
    i32::from(today.year()) * 100 + i32::from(today.month())
}

pub struct AccessTokens {
    /// Limits and use of the links (#1383); shared with what serves their bytes.
    meter: Arc<LinkMeter>,
    /// Usable tokens by the hash of their raw value.
    by_hash: RwLock<HashMap<String, Access>>,
    /// When each token's use was last written, to cap the writes.
    touched: RwLock<HashMap<Uuid, Instant>>,
    /// Persisted store; `None` keeps the tokens in memory only (tests).
    db: RwLock<Option<Db>>,
}

impl Default for AccessTokens {
    fn default() -> Self {
        Self::with_meter(Arc::new(LinkMeter::new(current_month)))
    }
}

impl AccessTokens {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn with_meter(meter: Arc<LinkMeter>) -> Self {
        Self {
            meter,
            by_hash: RwLock::default(),
            touched: RwLock::default(),
            db: RwLock::default(),
        }
    }

    #[must_use]
    pub const fn meter(&self) -> &Arc<LinkMeter> {
        &self.meter
    }

    pub fn set_db(&self, db: Db) {
        *self.db.write().unwrap_or_else(PoisonError::into_inner) = Some(db);
    }

    fn db(&self) -> Option<Db> {
        self.db
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn insert(&self, hash: String, access: Access) {
        self.by_hash
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(hash, access);
    }

    /// Loads the usable tokens from the database. Returns how many; a failed load is logged
    /// and yields 0, which leaves every access token refused until the next start.
    pub async fn hydrate(&self) -> usize {
        let Some(db) = self.db() else { return 0 };
        let rows = match db.addon_tokens().await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(reason = %e, "could not load the addon access tokens");
                return 0;
            }
        };
        let mut loaded = 0;
        for row in rows.into_iter().filter(AddonToken::usable) {
            self.meter.set_limits(row.id, row.limits());
            self.insert(
                row.token_hash,
                Access {
                    id: row.id,
                    label: row.label,
                    profile_token: row.profile_token,
                },
            );
            loaded += 1;
        }
        let month = self.meter.month();
        match db.addon_usage(month).await {
            Ok(usage) => {
                for (id, bytes) in usage {
                    self.meter.load_usage(id, month, bytes);
                }
            }
            Err(e) => tracing::warn!(reason = %e, "could not load what the access links used"),
        }
        loaded
    }

    /// The access token a raw URL segment is, if it is one and it is not revoked.
    #[must_use]
    pub fn resolve(&self, raw: &str) -> Option<Access> {
        if !raw.starts_with(PREFIX) {
            return None;
        }
        let access = self
            .by_hash
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&hash_nntp_token(raw))
            .cloned()?;
        // Past its end date a link answers like a revoked one.
        let expires_at = self.meter.limits(access.id)?.expires_at;
        expires_at
            .is_none_or(|at| jiff::Timestamp::now().as_millisecond() < at)
            .then_some(access)
    }

    /// Whether any usable access token exists, for the recommendation.
    #[must_use]
    pub fn any(&self) -> bool {
        !self
            .by_hash
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
    }

    /// Creates a token for `profile_token` and returns its row and its raw value, which is
    /// not stored and cannot be shown again.
    pub async fn create(
        &self,
        label: &str,
        profile_token: &str,
        now_ms: i64,
    ) -> Result<(AddonToken, String), infinidysk_db::Error> {
        let (id, secret) = (Uuid::new_v4(), new_secret());
        let hash = hash_nntp_token(&secret);
        if let Some(db) = self.db() {
            db.create_addon_token(id, label, profile_token, &hash, now_ms)
                .await?;
        }
        self.meter.set_limits(id, Limits::default());
        self.insert(
            hash.clone(),
            Access {
                id,
                label: label.to_owned(),
                profile_token: profile_token.to_owned(),
            },
        );
        let row = AddonToken {
            id,
            label: label.to_owned(),
            profile_token: profile_token.to_owned(),
            token_hash: hash,
            created_at: now_ms,
            last_used_at: None,
            revoked_at: None,
            max_streams: 0,
            max_bytes_per_sec: 0,
            monthly_bytes: 0,
            expires_at: None,
        };
        Ok((row, secret))
    }

    /// Changes a usable link's label and limits; they apply to its next request. `false`
    /// when there is no such link.
    pub async fn update(
        &self,
        id: Uuid,
        label: &str,
        limits: Limits,
    ) -> Result<bool, infinidysk_db::Error> {
        let stored = match self.db() {
            Some(db) => db.update_addon_token(id, label, limits).await?,
            None => self.meter.limits(id).is_some(),
        };
        if !stored {
            return Ok(false);
        }
        self.meter.set_limits(id, limits);
        for access in self
            .by_hash
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .values_mut()
            .filter(|a| a.id == id)
        {
            label.clone_into(&mut access.label);
        }
        Ok(true)
    }

    /// A place for one request of `content` on a link; see [`LinkMeter::acquire`].
    pub fn acquire(&self, id: Uuid, content: &str) -> Result<Slot, infinidysk_core::link::Refused> {
        self.meter.acquire(
            id,
            &infinidysk_core::link::stream_id(content),
            jiff::Timestamp::now().as_millisecond(),
            std::time::Instant::now(),
        )
    }

    /// Writes what the links used since the last call. What cannot be written is kept for
    /// the next one.
    pub async fn flush_usage(&self) {
        let Some(db) = self.db() else { return };
        for unsaved in self.meter.take_unsaved() {
            if let Err(e) = db
                .add_addon_usage(unsaved.link, unsaved.month, unsaved.bytes)
                .await
            {
                tracing::warn!(reason = %e, "could not save what an access link used");
                self.meter.give_back(unsaved);
            }
        }
    }

    fn forget(&self, id: Uuid) {
        self.meter.remove(id);
        self.by_hash
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|_, a| a.id != id);
        self.touched
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id);
    }

    /// Revokes a token: its next request answers like an unknown token. `false` when there
    /// is no such usable token.
    pub async fn revoke(&self, id: Uuid, now_ms: i64) -> Result<bool, infinidysk_db::Error> {
        let stored = match self.db() {
            Some(db) => db.revoke_addon_token(id, now_ms).await?,
            None => false,
        };
        let live = self
            .by_hash
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .any(|a| a.id == id);
        self.forget(id);
        Ok(stored || live)
    }

    /// Deletes a token's row, usable or not; a usable one stops working at once.
    pub async fn delete(&self, id: Uuid) -> Result<bool, infinidysk_db::Error> {
        let stored = match self.db() {
            Some(db) => db.delete_addon_token(id).await?,
            None => false,
        };
        self.forget(id);
        Ok(stored)
    }

    /// Records that a token opened the addon, at most once a minute per token.
    pub fn touch(&self, id: Uuid) {
        let Some(db) = self.db() else { return };
        {
            let mut touched = self.touched.write().unwrap_or_else(PoisonError::into_inner);
            let now = Instant::now();
            if touched
                .get(&id)
                .is_some_and(|at| now.duration_since(*at) < TOUCH_EVERY)
            {
                return;
            }
            touched.insert(id, now);
        }
        tokio::spawn(async move {
            let now_ms = jiff::Timestamp::now().as_millisecond();
            if let Err(e) = db.touch_addon_token(id, now_ms).await {
                tracing::debug!(reason = %e, "could not record an addon token's use");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_created_token_resolves_until_it_is_revoked() {
        let tokens = AccessTokens::new();
        assert!(tokens.resolve("ndaddon_nothing").is_none());
        let (row, secret) = tokens.create("Anna", "prof", 1).await.unwrap();
        assert!(secret.starts_with(PREFIX) && secret.len() == PREFIX.len() + 64);
        let found = tokens.resolve(&secret).expect("usable");
        assert_eq!(
            (found.id, found.label.as_str(), found.profile_token.as_str()),
            (row.id, "Anna", "prof")
        );
        // A profile token, or a near miss, is not an access token.
        assert!(tokens.resolve("prof").is_none());
        assert!(tokens.resolve(&format!("{secret}x")).is_none());
        assert!(tokens.any());
        assert!(tokens.revoke(row.id, 2).await.unwrap());
        assert!(tokens.resolve(&secret).is_none());
        assert!(!tokens.any());
        assert!(!tokens.revoke(row.id, 3).await.unwrap(), "only once");
    }

    #[tokio::test]
    async fn revoking_one_token_leaves_the_others_of_the_profile_working() {
        let tokens = AccessTokens::new();
        let (anna, a) = tokens.create("Anna", "prof", 1).await.unwrap();
        let (_, b) = tokens.create("Ben", "prof", 2).await.unwrap();
        assert_ne!(a, b);
        assert!(tokens.revoke(anna.id, 3).await.unwrap());
        assert!(tokens.resolve(&a).is_none());
        assert_eq!(tokens.resolve(&b).expect("still usable").label, "Ben");
    }

    #[tokio::test]
    async fn tokens_survive_a_restart_but_revoked_ones_do_not() {
        let db = Db::connect(&format!(
            "sqlite:{}",
            std::env::temp_dir()
                .join(format!("infinidysk-access-{}.sqlite", Uuid::new_v4()))
                .display()
        ))
        .await
        .unwrap();
        let first = AccessTokens::new();
        first.set_db(db.clone());
        let (anna, a) = first.create("Anna", "prof", 1).await.unwrap();
        let (_, b) = first.create("Ben", "prof", 2).await.unwrap();
        assert!(first.revoke(anna.id, 3).await.unwrap());

        let (cat, c) = first.create("Cat", "prof", 3).await.unwrap();
        let limits = Limits {
            max_streams: 2,
            ..Limits::default()
        };
        assert!(first.update(cat.id, "Cat's TV", limits).await.unwrap());
        assert_eq!(first.resolve(&c).unwrap().label, "Cat's TV");
        first.meter().take(cat.id, 5, std::time::Instant::now());
        first.flush_usage().await;
        let ended = Limits {
            expires_at: Some(1),
            ..limits
        };
        assert!(first.update(cat.id, "Cat's TV", ended).await.unwrap());
        assert!(first.resolve(&c).is_none(), "ended like a revoked one");

        let restarted = AccessTokens::new();
        restarted.set_db(db);
        assert_eq!(restarted.hydrate().await, 2);
        assert!(restarted.resolve(&c).is_none());
        assert_eq!(restarted.meter().limits(cat.id).unwrap().max_streams, 2);
        assert_eq!(restarted.meter().used(cat.id), 5);
        assert!(restarted.resolve(&a).is_none());
        assert!(restarted.resolve(&b).is_some());
    }
}
