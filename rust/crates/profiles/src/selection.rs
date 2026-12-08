//! #316: the search profile a Stremio addon installation searches with. Stremio's install
//! flow shows the addon's `/configure` page while the addon is installed, so the user picks
//! a profile there instead of copying another profile's token URL.
//!
//! The pick is stored per addon token (the token in the addon URL) in
//! `addon_profile_selections` (migration 0033); [`AddonSelections::hydrate`] reloads the
//! rows after a restart. A missing row \u2014 or one naming a profile that no longer exists \u2014
//! means the installation searches with its own profile, so the addon keeps working when
//! a profile is removed.

use std::collections::HashMap;
use std::sync::{PoisonError, RwLock};

use infinidysk_db::Db;

#[derive(Debug, Default)]
pub struct AddonSelections {
    /// Addon token \u2192 the profile token it searches with.
    selections: RwLock<HashMap<String, String>>,
    /// Persisted store; `None` keeps the selections in memory only (tests).
    db: RwLock<Option<Db>>,
}

impl AddonSelections {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Installs the database handle: [`AddonSelections::set`] then persists each pick and
    /// [`AddonSelections::hydrate`] reloads them after a restart.
    pub fn set_db(&self, db: Db) {
        *self.db.write().unwrap_or_else(PoisonError::into_inner) = Some(db);
    }

    fn db(&self) -> Option<Db> {
        self.db
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The profile token this addon installation searches with, if it was configured.
    pub fn get(&self, addon_token: &str) -> Option<String> {
        self.selections
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(addon_token)
            .cloned()
    }

    /// Stores the pick (`Some`) or drops it, so the installation searches with its own
    /// profile again (`None`). A failed write also skips the in-memory change, so the page
    /// never reports a selection the next request would not see.
    pub async fn set(&self, addon_token: &str, selected: Option<&str>) -> Result<(), String> {
        if let Some(db) = self.db() {
            let stored = match selected {
                Some(profile_token) => {
                    db.set_addon_profile_selection(
                        addon_token,
                        profile_token,
                        jiff::Timestamp::now().as_millisecond(),
                    )
                    .await
                }
                None => db.clear_addon_profile_selection(addon_token).await,
            };
            stored.map_err(|e| {
                tracing::warn!(
                    reason = %e,
                    "could not persist the addon's profile selection"
                );
                e.to_string()
            })?;
        }
        match selected {
            Some(profile_token) => {
                self.selections
                    .write()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(addon_token.to_owned(), profile_token.to_owned());
            }
            None => {
                self.selections
                    .write()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(addon_token);
            }
        }
        Ok(())
    }

    /// Loads the stored selections into memory. `keep` holds the addon tokens that are
    /// still configured: a row for a removed profile is deleted, because its token cannot
    /// be installed again. Returns how many rows were loaded, 0 without a database; a
    /// failed load is logged and yields 0, the store still works in memory.
    pub async fn hydrate(&self, keep: &[String]) -> usize {
        let Some(db) = self.db() else { return 0 };
        let rows = match db.addon_profile_selections().await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(reason = %e, "could not load the addon profile selections");
                return 0;
            }
        };
        let mut loaded = 0;
        for row in rows {
            if !keep.contains(&row.profile_token) {
                if let Err(e) = db.clear_addon_profile_selection(&row.profile_token).await {
                    tracing::warn!(
                        reason = %e,
                        "could not delete an addon profile selection for a removed profile"
                    );
                }
                continue;
            }
            self.selections
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(row.profile_token, row.selected_profile_token);
            loaded += 1;
        }
        loaded
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_pick_is_stored_and_dropped_without_a_database() {
        let selections = AddonSelections::new();
        assert_eq!(selections.get("addon"), None);

        selections.set("addon", Some("other")).await.unwrap();
        assert_eq!(selections.get("addon").as_deref(), Some("other"));

        selections.set("addon", None).await.unwrap();
        assert_eq!(selections.get("addon"), None);
    }

    #[tokio::test]
    async fn hydrate_loads_stored_picks_and_forgets_removed_profiles() {
        let path = std::env::temp_dir().join(format!(
            "infinidysk-addon-selections-{}.sqlite",
            uuid::Uuid::new_v4()
        ));
        let db = Db::connect(&format!("sqlite:{}", path.display()))
            .await
            .expect("sqlite db");
        db.set_addon_profile_selection("kept", "other", 1)
            .await
            .expect("insert");
        db.set_addon_profile_selection("gone", "other", 2)
            .await
            .expect("insert");

        let selections = AddonSelections::new();
        selections.set_db(db.clone());
        let loaded = selections.hydrate(&["kept".to_owned()]).await;
        assert_eq!(loaded, 1);
        assert_eq!(selections.get("kept").as_deref(), Some("other"));
        assert_eq!(selections.get("gone"), None);
        // The row of the removed profile is gone too, so it cannot come back.
        let rows = db.addon_profile_selections().await.expect("read");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].profile_token, "kept");
    }

    #[tokio::test]
    async fn a_stored_pick_survives_a_restart() {
        let path = std::env::temp_dir().join(format!(
            "infinidysk-addon-selections-{}.sqlite",
            uuid::Uuid::new_v4()
        ));
        let url = format!("sqlite:{}", path.display());
        let db = Db::connect(&url).await.expect("sqlite db");
        let first = AddonSelections::new();
        first.set_db(db.clone());
        first.set("addon", Some("other")).await.unwrap();

        let second = AddonSelections::new();
        second.set_db(db);
        assert_eq!(second.hydrate(&["addon".to_owned()]).await, 1);
        assert_eq!(second.get("addon").as_deref(), Some("other"));
    }
}
