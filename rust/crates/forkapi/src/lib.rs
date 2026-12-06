//! v1-fork API routes split out of the `infinidysk` binary crate.
//!
//! Each fork-phase router (search, play, Prowlarr sync, warden, watchdog,
//! watchtower) lives here as a module; the binary merges them in `app.rs`.
//! Dependencies point downward only, so these modules cannot import the
//! binary's `auth`/`config` internals — they work through the narrow
//! [`ForkContext`] seam instead, implemented by the binary until `auth` and
//! `config` move into their own downstream crates.

use std::collections::HashMap;
use std::future::Future;

use axum::http::{Extensions, HeaderMap};

pub mod watchdog;

/// Narrow seam between the fork API routes and the binary's `Auth`/`ConfigStore`.
///
/// One instance backs all forkapi routers the binary mounts; every method is
/// per-request state so routes stay byte-identical to their binary-crate originals.
pub trait ForkContext: Send + Sync + 'static {
    /// v1 `ApiKeyValidator` gate for one request: exempt paths, session cookie,
    /// admin key, or the SAB-style `apikey` query param / `X-Api-Key` header.
    fn api_key_allowed(
        &self,
        headers: &HeaderMap,
        extensions: &Extensions,
        query: Option<&str>,
    ) -> impl Future<Output = bool> + Send;

    /// Provider host (lowercased) to nickname map from the current settings.
    fn provider_nicknames(&self) -> impl Future<Output = HashMap<String, String>> + Send;
}
