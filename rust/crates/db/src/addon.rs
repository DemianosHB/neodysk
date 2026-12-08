//! #316: the search profile a Stremio addon installation searches with (migration 0033).
//! One row per addon token \u2014 the token in the addon URL \u2014 naming the profile whose
//! indexers and ordering that installation searches with. No row means the installation
//! searches with its own profile, so an installation nobody configured keeps working.

use crate::{Db, Error, Pool, on};

/// One addon installation's selected profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddonSelectionRow {
    /// The token in the addon URL.
    pub profile_token: String,
    /// The profile the installation searches with.
    pub selected_profile_token: String,
    /// Unix milliseconds.
    pub updated_at: i64,
}

impl Db {
    /// Every stored selection, oldest first \u2014 the hydration read after a restart.
    pub async fn addon_profile_selections(&self) -> Result<Vec<AddonSelectionRow>, Error> {
        let rows = on!(self, pool => {
            sqlx::query_as::<_, (String, String, i64)>(
                "SELECT profile_token, selected_profile_token, updated_at \
                 FROM addon_profile_selections ORDER BY updated_at",
            )
            .fetch_all(pool)
            .await
        })?;
        Ok(rows
            .into_iter()
            .map(
                |(profile_token, selected_profile_token, updated_at)| AddonSelectionRow {
                    profile_token,
                    selected_profile_token,
                    updated_at,
                },
            )
            .collect())
    }

    /// Stores one installation's selection, replacing an earlier one.
    pub async fn set_addon_profile_selection(
        &self,
        profile_token: &str,
        selected_profile_token: &str,
        updated_at_ms: i64,
    ) -> Result<(), Error> {
        on!(self, pool => {
            sqlx::query(
                "INSERT INTO addon_profile_selections \
                 (profile_token, selected_profile_token, updated_at) VALUES ($1, $2, $3) \
                 ON CONFLICT (profile_token) DO UPDATE SET \
                 selected_profile_token = $2, updated_at = $3",
            )
            .bind(profile_token)
            .bind(selected_profile_token)
            .bind(updated_at_ms)
            .execute(pool)
            .await?;
            Ok::<_, Error>(())
        })
    }

    /// Drops one installation's selection, so it searches with its own profile again.
    pub async fn clear_addon_profile_selection(&self, profile_token: &str) -> Result<(), Error> {
        on!(self, pool => {
            sqlx::query("DELETE FROM addon_profile_selections WHERE profile_token = $1")
                .bind(profile_token)
                .execute(pool)
                .await?;
            Ok::<_, Error>(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn db() -> Db {
        Db::connect(&format!(
            "sqlite:{}",
            std::env::temp_dir()
                .join(format!(
                    "infinidysk-addon-selection-{}.sqlite",
                    uuid::Uuid::new_v4()
                ))
                .display()
        ))
        .await
        .expect("sqlite db")
    }

    #[tokio::test]
    async fn a_selection_is_stored_replaced_and_cleared() {
        let db = db().await;
        assert_eq!(
            db.addon_profile_selections().await.expect("read"),
            Vec::new()
        );

        db.set_addon_profile_selection("addon", "one", 1)
            .await
            .expect("insert");
        let rows = db.addon_profile_selections().await.expect("read");
        assert_eq!(
            rows,
            vec![AddonSelectionRow {
                profile_token: "addon".into(),
                selected_profile_token: "one".into(),
                updated_at: 1,
            }]
        );

        // The same installation again replaces its row instead of adding one.
        db.set_addon_profile_selection("addon", "two", 2)
            .await
            .expect("upsert");
        let rows = db.addon_profile_selections().await.expect("read");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].selected_profile_token, "two");

        db.clear_addon_profile_selection("addon")
            .await
            .expect("clear");
        assert_eq!(
            db.addon_profile_selections().await.expect("read"),
            Vec::new()
        );
        // Clearing a missing row is not an error.
        db.clear_addon_profile_selection("addon")
            .await
            .expect("clear again");
    }
}
