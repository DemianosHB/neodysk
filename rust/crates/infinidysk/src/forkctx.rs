//! [`ForkContext`](infinidysk_forkapi::ForkContext) over the binary's `Auth`/`ConfigStore`.
//!
//! Seam for the fork-API split: `infinidysk-forkapi` cannot depend on this binary
//! (dependencies point downward only), so the fork routes ask through the trait.
//! Once `auth`/`config` live in their own downstream crates, this impl is replaced
//! by direct crate dependencies.

use std::collections::HashMap;
use std::sync::Arc;

use axum::http::{Extensions, HeaderMap};
use infinidysk_forkapi::ForkContext;
use tokio::sync::RwLock;

use crate::auth::Auth;
use crate::config::ConfigStore;

/// Binary-side [`ForkContext`]: the API-key gate delegates to
/// `search::api_key_allowed`; nicknames come from the current provider list.
pub struct AppForkContext {
    config: Arc<RwLock<ConfigStore>>,
    auth: Arc<Auth>,
}

impl AppForkContext {
    #[must_use]
    pub fn new(config: Arc<RwLock<ConfigStore>>, auth: Arc<Auth>) -> Self {
        Self { config, auth }
    }
}

impl ForkContext for AppForkContext {
    async fn api_key_allowed(
        &self,
        headers: &HeaderMap,
        extensions: &Extensions,
        query: Option<&str>,
    ) -> bool {
        crate::search::api_key_allowed(&self.config, &self.auth, headers, extensions, query).await
    }

    async fn provider_nicknames(&self) -> HashMap<String, String> {
        let store = self.config.read().await;
        store
            .settings()
            .providers
            .iter()
            .filter(|p| !p.name.trim().is_empty())
            .map(|p| (p.hostname.to_lowercase(), p.name.clone()))
            .collect()
    }
}
