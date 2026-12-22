//! The product server: config, auth, the admin API, WebDAV/FUSE wiring and the embedded
//! UI. The v1-fork routers (SABnzbd API, search, play, watchtower, …) live in
//! `infinidysk_forkapi` and reach this crate's internals through `forkctx`; the settings
//! store lives in `infinidysk_config` and is re-exported here as `config`.

mod accounts;
pub mod admin;
pub mod app;
pub mod arr;
pub use infinidysk_auth as auth;
mod backup;
mod cleanup;
mod client_delete;
pub use infinidysk_config as config;
pub mod addon_tokens;
mod confined;
pub mod database;
pub mod feeds;
mod fetch;
mod files;
pub mod forkctx;
mod handoff;
pub mod health_scan;
pub mod healthcheck;
pub mod instance;
mod library;
mod listener;
pub mod logs;
mod maintenance;
pub mod media_scan;
pub mod metrics;
mod nfo;
pub mod nntp_listener;
pub mod nntp_tokens;
pub mod notifications;
pub mod nzb_fetch;
pub mod playback;
pub use infinidysk_auth::oidc;
mod monitoring;
mod pin;
pub mod preflight;
mod probe;
mod provider_alerts;
mod provider_status;
mod provider_test;
mod quota;
mod rclone_rc;
pub mod recommendations;
mod release_notes;
pub mod repair;
pub mod sab_forward;
pub mod search;
mod security_headers;
pub mod tls;
mod ui;
pub mod update;
pub mod upgrade;
mod url_base;
pub mod watchlists;
