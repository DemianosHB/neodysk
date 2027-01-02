//! Admin API for the UI under `/api/v1`, behind [`auth::require`]. `/api/v1/openapi.json`
//! describes it.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use axum::extract::{DefaultBodyLimit, Form, Multipart, Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, delete, get, post, put};
use axum::{Json, Router};
use futures_util::stream;
use infinidysk_core::gate::BenchmarkGate;
use infinidysk_core::trace::Summary;
use infinidysk_core::{ItemId, JobId};
use infinidysk_db::{
    Change, Guarded, HealthCheck, HealthFilter, HealthResult, HealthState, HistoryQuery, JobStatus,
    Recheck, Repair, UserAction, UserRequest,
};
use infinidysk_forkapi::healthcheck::{ProbeError, bounded};
use infinidysk_health::Health;
use infinidysk_nntp::{Client, catalog};
use infinidysk_profiles::SearchService;
use infinidysk_queue::SubmissionName;
use infinidysk_queue::{Queue, Submission, service};
use infinidysk_vfs::{Delivery, Session, Tracing, Vfs};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{RwLock, watch};
use tokio_util::sync::CancellationToken;
use utoipa::openapi::security::{ApiKey, ApiKeyValue, SecurityScheme};
use utoipa::{IntoParams, Modify, OpenApi, ToSchema};
use uuid::Uuid;

use crate::app::Live;
use crate::arr;
use crate::auth::{self, Auth};
use crate::backup;
use crate::config::{self, ConfigStore, ImportStrategy, Settings};
use crate::database;
use crate::files;
use crate::library;
use crate::logs::{self, Entry, Level};
use crate::maintenance;
use crate::metrics::{self, Metrics, unix_ms};
use crate::provider_status;
use crate::provider_test;
use crate::quota;
use crate::recommendations;
use crate::release_notes;
use crate::upgrade;
use infinidysk_forkapi::sab;

mod docs;
mod indexer_test;
mod inspect;
mod preview;
mod support;

const DEFAULT_PAGE: usize = 500;
const MAX_PAGE: usize = 10_000;

pub struct Admin {
    /// TMDB, for the title search.
    pub titles: Arc<crate::titles::Titles>,
    pub config: Arc<RwLock<ConfigStore>>,
    pub queue: Arc<Queue>,
    pub client: Arc<Client>,
    pub vfs: Arc<Vfs>,
    /// Direct play, for the cold starts it has running (#915).
    pub play: Arc<infinidysk_forkapi::play::Play>,
    pub health: Arc<Health>,
    /// The one manual library-wide availability scan that may run at a time.
    pub scanner: Arc<crate::health_scan::Scanner>,
    /// The search service shared with the search routes; its hit tracker feeds the
    /// overview's indexer statistics.
    pub search: Arc<SearchService>,
    pub repairs: Arc<crate::repair::Repairs>,
    pub live: Live,
    pub(crate) space_preview: SpacePreview,
    pub metrics: Arc<Metrics>,
    pub arr: Arc<arr::Discovery>,
    pub tests: provider_test::Tests,
    /// Pauses queue, health and watchtower work while a provider test holds it.
    pub benchmark: BenchmarkGate,
    /// `Ok` while FUSE is mounted, otherwise why not.
    pub mount: watch::Receiver<Result<infinidysk_vfs::Kernel, String>>,
    pub library: Arc<crate::library::Library>,
    pub maintenance: Arc<crate::maintenance::Maintenance>,
    pub backups: Arc<crate::backup::Backups>,
    /// Delivers outbound notification webhooks; emitters publish on its bus.
    pub notifier: Arc<crate::notifications::Notifier>,
    /// The indexer feed poller and its latest results (#580).
    pub feeds: Arc<crate::feeds::Feeds>,
    /// The watchlist sync scheduler (#800).
    pub watchlists: Arc<crate::watchlists::Watchlists>,
    /// The scrobble logins of access tokens (#1381).
    pub scrobble: Arc<crate::scrobble::accounts::Accounts>,
    pub updates: Arc<crate::update::Updates>,
    pub database: Arc<crate::database::Migrator>,
    /// `INFINIDYSK_API_DOCS`: serve the API browser at `/api/v1/docs`.
    pub api_docs: bool,
    pub leftovers: Arc<upgrade::leftovers::Leftovers>,
    /// Ends event streams at shutdown.
    pub cancel: CancellationToken,
    /// Set before `cancel` when the process should start again.
    pub restart: Arc<AtomicBool>,
}

#[derive(OpenApi)]
#[openapi(
    info(title = "infinidysk admin API"),
    paths(
        get_settings,
        put_settings,
        patch_settings,
        get_recommendations,
        get_checklist,
        post_ignore_recommendation,
        post_unignore_recommendation,
        get_key,
        get_catalog,
        provider_status::post_provider_check,
        provider_status::get_provider_status,
        provider_status::post_provider_retry,
        provider_test::post_speed_test,
        provider_test::post_tune_pipeline,
        provider_test::post_tune_connections,
        provider_test::get_provider_tests,
        provider_test::delete_provider_tests,
        provider_test::delete_provider_test,
        quota::get_provider_usage,
        quota::post_reset_usage,
        get_queue,
        get_forward_deletes,
        post_queue,
        post_queue_from_url,
        get_queue_paused,
        put_queue_paused,
        put_queue_job_paused,
        delete_queue_job,
        get_queue_nzb,
        inspect::post_nzb_inspect,
        preview::post_nzb_preview,
        get_history,
        post_queue_actions,
        post_history_remove,
        delete_history_job,
        get_history_nzb,
        post_retry,
        get_health,
        get_health_summary,
        get_health_schedule,
        get_rejected_releases,
        get_action_needed,
        get_action_needed_ids,
        post_action_needed,
        crate::health_scan::get_scan,
        crate::health_scan::post_scan,
        crate::health_scan::delete_scan,
        crate::monitoring::get_monitoring,
        files::get_files,
        files::get_file,
        files::post_check,
        files::post_repair,
        files::post_pin,
        files::delete_pin,
        files::post_pin_folder,
        files::delete_pin_folder,
        crate::repair::api::get_par2_status,
        crate::repair::api::post_par2_repair,
        crate::repair::api::post_par2_verify,
        crate::repair::api::delete_par2_repair,
        crate::repair::api::delete_par2_verify,
        crate::repair::api::get_par2_jobs,
        crate::repair::bucket::api::get_bucket,
        crate::repair::bucket::api::put_bucket_uploads,
        crate::repair::bucket::api::post_bucket_check,
        crate::repair::bucket::detach::post_bucket_detach,
        crate::repair::bucket::estimate::get_bucket_estimate,
        crate::repair::api::delete_par2_job,
        files::post_analyze,
        files::get_nzb,
        files::get_removal,
        files::delete_file,
        files::post_link,
        get_events,
        crate::tls::get_certificate,
        crate::tls::get_certificate_pem,
        crate::feeds::get_feeds,
        crate::feeds::get_matches,
        crate::feeds::post_enqueue,
        crate::titles::api::get_titles,
        crate::titles::api::get_releases,
        crate::titles::api::get_poster,
        crate::watchlists::get_watchlists,
        crate::watchlists::post_watchlist_test,
        crate::watchlists::post_watchlist_seerr_users,
        crate::watchlists::post_watchlist_run,
        crate::watchlists::get_watchlist_items,
        crate::watchlists::post_watchlist_retry,
        crate::watchlists::post_watchlist_decline,
        crate::watchlists::post_watchlist_connect,
        crate::watchlists::post_watchlist_connect_poll,
        crate::watchlists::delete_watchlist_connect,
        crate::watchlists::post_watchlist_hook,
        crate::addon_tokens::get_addon_tokens,
        crate::addon_tokens::post_addon_token,
        crate::addon_tokens::put_addon_token,
        crate::addon_tokens::post_revoke_addon_token,
        crate::addon_tokens::delete_addon_token,
        crate::scrobble::api::post_scrobble_connect,
        crate::scrobble::api::post_scrobble_connect_poll,
        crate::scrobble::api::post_scrobble_key,
        crate::scrobble::api::put_scrobble,
        crate::scrobble::api::delete_scrobble,
        crate::nntp_tokens::get_tokens,
        crate::nntp_tokens::post_token,
        crate::nntp_tokens::put_token,
        crate::nntp_tokens::post_revoke,
        crate::nntp_tokens::delete_token,
        crate::notifications::get_notifications,
        crate::notifications::post_notification_test,
        crate::notifications::post_media_server_test,
        get_status,
        release_notes::get_release_notes,
        post_restart,
        get_arr_status,
        post_arr_discover,
        post_arr_test,
        post_arr_download_client,
        indexer_test::post_indexer_test,
        get_indexer_health,
        post_availability_key,
        post_remove_unimportable,
        get_reconcile,
        post_reconcile_confirm,
        delete_reconcile,
        get_performance,
        get_logs,
        support::post_support_pack,
        get_reads,
        get_sessions,
        get_cold_starts,
        get_playback,
        get_session,
        get_tracing,
        put_tracing,
        get_traces,
        get_trace,
        export_trace,
        metrics::get_overview,
        metrics::get_file_reads,
        metrics::get_plays,
        metrics::get_live,
        metrics::get_prometheus,
        auth::status,
        auth::setup,
        auth::login,
        auth::logout,
        auth::change_password,
        auth::list_users,
        auth::list_ip_blocks,
        auth::delete_ip_block,
        auth::create_user,
        auth::delete_user,
        auth::reset_user_password,
        auth::login_totp,
        auth::totp_status,
        auth::totp_setup,
        auth::totp_confirm,
        auth::totp_disable,
        auth::reset_user_totp,
        auth::passkey::list,
        auth::passkey::register_start,
        auth::passkey::register_finish,
        auth::passkey::remove,
        auth::passkey::login_start,
        auth::passkey::login_finish,
        upgrade::get_upgrade_status,
        upgrade::get_upgrade_report,
        upgrade::post_upgrade_report_seen,
        upgrade::post_upgrade_retry,
        upgrade::leftovers::get_leftovers,
        upgrade::leftovers::post_leftovers_scan,
        upgrade::leftovers::post_leftovers_dismiss,
        library::get_library,
        library::post_library_preview,
        library::delete_library_preview,
        library::post_library_confirm,
        library::post_library_cancel,
        library::post_library_check,
        library::post_library_revoke_keys,
        library::post_library_legacy_stop,
        library::post_library_altmount_paths_stop,
        library::post_library_decypharr_paths_stop,
        library::post_library_altmount_strm_stop,
        library::post_library_decypharr_strm_stop,
        maintenance::get_maintenance,
        maintenance::post_run,
        maintenance::post_cancel,
        maintenance::get_report,
        maintenance::post_confirm,
        maintenance::post_search,
        maintenance::delete_report,
        database::get_database,
        database::delete_rollback,
        database::post_database_check,
        database::post_migration,
        database::delete_migration,
        database::post_cutover,
        database::get_cutover_none,
        backup::api::get_backups,
        backup::api::get_file,
        backup::api::patch_backup,
        backup::api::delete_backup,
        backup::api::post_verify,
        backup::api::post_remote_test,
        backup::api::delete_legacy,
        backup::api::post_restore,
        backup::api::post_undo,
        backup::api::delete_undo,
        backup::api::delete_last_restore,
        backup::api::put_upload,
    ),
    modifiers(&Security),
    security(("session" = []), ("api_key" = []))
)]
struct ApiDoc;

struct Security;

impl Modify for Security {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let components = openapi.components.get_or_insert_with(Default::default);
        components.add_security_scheme(
            "session",
            SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::new(auth::COOKIE))),
        );
        components.add_security_scheme(
            "api_key",
            SecurityScheme::ApiKey(ApiKey::Header(ApiKeyValue::new("X-Api-Key"))),
        );
    }
}

fn provider_test_job_route() -> Router<Arc<Admin>> {
    Router::new().route(
        "/api/v1/provider-tests/{id}",
        delete(provider_test::delete_provider_test),
    )
}

pub fn router(admin: Arc<Admin>, auth: Arc<Auth>) -> Router {
    let docs = docs::router(&auth, admin.api_docs);
    Router::new()
        .route(
            "/api/v1/settings",
            get(get_settings).put(put_settings).patch(patch_settings),
        )
        .route("/api/v1/settings/recommendations", get(get_recommendations))
        .route("/api/v1/settings/checklist", get(get_checklist))
        .route(
            "/api/v1/settings/recommendations/ignore",
            post(post_ignore_recommendation),
        )
        .route(
            "/api/v1/settings/recommendations/unignore",
            post(post_unignore_recommendation),
        )
        .route("/api/v1/settings/keys/{name}", get(get_key))
        .route("/api/v1/catalog", get(get_catalog))
        .route(
            "/api/v1/providers/check",
            post(provider_status::post_provider_check),
        )
        .route(
            "/api/v1/providers/status",
            get(provider_status::get_provider_status),
        )
        .route(
            "/api/v1/providers/{id}/retry",
            post(provider_status::post_provider_retry),
        )
        .route(
            "/api/v1/providers/{id}/speed-test",
            post(provider_test::post_speed_test),
        )
        .route(
            "/api/v1/providers/tune-pipeline",
            post(provider_test::post_tune_pipeline),
        )
        .route(
            "/api/v1/providers/{id}/tune-connections",
            post(provider_test::post_tune_connections),
        )
        .route(
            "/api/v1/provider-tests",
            get(provider_test::get_provider_tests).delete(provider_test::delete_provider_tests),
        )
        .merge(provider_test_job_route())
        .route("/api/v1/provider-usage", get(quota::get_provider_usage))
        .route(
            "/api/v1/providers/{id}/usage/reset",
            post(quota::post_reset_usage),
        )
        .route(
            "/api/v1/queue",
            get(get_queue)
                .post(post_queue)
                .layer(DefaultBodyLimit::max(sab::MAX_NZB)),
        )
        .route("/api/v1/queue/from-url", post(post_queue_from_url))
        .route("/api/v1/queue/forward-deletes", get(get_forward_deletes))
        .route(
            "/api/v1/queue/paused",
            get(get_queue_paused).put(put_queue_paused),
        )
        .route("/api/v1/queue/actions", post(post_queue_actions))
        .route("/api/v1/queue/{id}", delete(delete_queue_job))
        .route("/api/v1/queue/{id}/paused", put(put_queue_job_paused))
        .route("/api/v1/queue/{id}/nzb", get(get_queue_nzb))
        .route(
            "/api/v1/nzb/inspect",
            post(inspect::post_nzb_inspect).layer(DefaultBodyLimit::max(sab::MAX_NZB)),
        )
        .route(
            "/api/v1/nzb/preview",
            post(preview::post_nzb_preview).layer(DefaultBodyLimit::max(sab::MAX_NZB)),
        )
        .route("/api/v1/history", get(get_history))
        .route("/api/v1/history/plays", get(metrics::get_plays))
        .route("/api/v1/history/remove", post(post_history_remove))
        .route("/api/v1/history/{id}", delete(delete_history_job))
        .route("/api/v1/history/{id}/nzb", get(get_history_nzb))
        .route("/api/v1/history/{id}/retry", post(post_retry))
        .route("/api/v1/health", get(get_health))
        .route("/api/v1/health/summary", get(get_health_summary))
        .route(
            "/api/v1/health/par2",
            get(crate::repair::api::get_par2_jobs),
        )
        .route(
            "/api/v1/health/par2/bucket",
            get(crate::repair::bucket::api::get_bucket),
        )
        .route(
            "/api/v1/health/par2/bucket/uploads",
            put(crate::repair::bucket::api::put_bucket_uploads),
        )
        .route(
            "/api/v1/health/par2/bucket/check",
            post(crate::repair::bucket::api::post_bucket_check),
        )
        .route(
            "/api/v1/health/par2/bucket/detach",
            post(crate::repair::bucket::detach::post_bucket_detach),
        )
        .route(
            "/api/v1/health/par2/bucket/estimate",
            get(crate::repair::bucket::estimate::get_bucket_estimate),
        )
        .route(
            "/api/v1/files/{id}/par2",
            get(crate::repair::api::get_par2_status)
                .post(crate::repair::api::post_par2_repair)
                .delete(crate::repair::api::delete_par2_repair),
        )
        .route(
            "/api/v1/files/{id}/verify",
            post(crate::repair::api::post_par2_verify)
                .delete(crate::repair::api::delete_par2_verify),
        )
        .route("/api/v1/health/schedule", get(get_health_schedule))
        .route("/api/v1/health/rejected", get(get_rejected_releases))
        .route(
            "/api/v1/health/action-needed",
            get(get_action_needed).post(post_action_needed),
        )
        .route(
            "/api/v1/health/action-needed/ids",
            get(get_action_needed_ids),
        )
        .route(
            "/api/v1/health/scan",
            get(crate::health_scan::get_scan)
                .post(crate::health_scan::post_scan)
                .delete(crate::health_scan::delete_scan),
        )
        .route("/api/v1/files", get(files::get_files))
        .route(
            "/api/v1/files/{id}",
            get(files::get_file).delete(files::delete_file),
        )
        .route("/api/v1/files/{id}/check", post(files::post_check))
        .route("/api/v1/files/{id}/repair", post(files::post_repair))
        .route(
            "/api/v1/files/{id}/pin",
            post(files::post_pin).delete(files::delete_pin),
        )
        .route(
            "/api/v1/files/{id}/pin-folder",
            post(files::post_pin_folder).delete(files::delete_pin_folder),
        )
        .route(
            "/api/v1/health/par2-jobs/{id}",
            delete(crate::repair::api::delete_par2_job),
        )
        .route("/api/v1/files/{id}/analyze", post(files::post_analyze))
        .route("/api/v1/files/{id}/nzb", get(files::get_nzb))
        .route("/api/v1/files/{id}/removal", get(files::get_removal))
        .route("/api/v1/files/{id}/reads", get(metrics::get_file_reads))
        .route("/api/v1/links", post(files::post_link))
        .route("/api/v1/events", get(get_events))
        .merge(crate::notifications::router())
        .merge(crate::feeds::router())
        .merge(crate::watchlists::router())
        .merge(crate::addon_tokens::router())
        .merge(crate::scrobble::api::router())
        .merge(crate::nntp_tokens::router())
        .merge(crate::tls::router())
        .route("/api/v1/status", get(get_status))
        .route("/api/v1/monitoring", get(crate::monitoring::get_monitoring))
        .route(
            "/api/v1/release-notes",
            get(release_notes::get_release_notes),
        )
        .route("/api/v1/restart", post(post_restart))
        .route("/api/v1/arr/status", get(get_arr_status))
        .route("/api/v1/arr/discover", post(post_arr_discover))
        .route("/api/v1/arr/test", post(post_arr_test))
        .route(
            "/api/v1/arr/{id}/download-client",
            post(post_arr_download_client),
        )
        .route(
            "/api/v1/search/availability-key",
            post(post_availability_key),
        )
        .route("/api/v1/indexers/health", get(get_indexer_health))
        .route(
            "/api/v1/indexers/test",
            post(indexer_test::post_indexer_test),
        )
        .route(
            "/api/v1/arr/queue/remove-unimportable",
            post(post_remove_unimportable),
        )
        .route("/api/v1/arr/reconcile", get(get_reconcile))
        .route(
            "/api/v1/arr/reconcile/{instance}/{at}",
            delete(delete_reconcile),
        )
        .route(
            "/api/v1/arr/reconcile/{instance}/{at}/confirm",
            post(post_reconcile_confirm),
        )
        .route("/api/v1/performance", get(get_performance))
        .route("/api/v1/logs", get(get_logs))
        .route("/api/v1/support-pack", post(support::post_support_pack))
        .route("/api/v1/reads", get(get_reads))
        .route("/api/v1/sessions", get(get_sessions))
        .route("/api/v1/cold-starts", get(get_cold_starts))
        .route("/api/v1/playback", get(get_playback))
        .route("/api/v1/sessions/{id}", get(get_session))
        .route("/api/v1/tracing", get(get_tracing).put(put_tracing))
        .route("/api/v1/traces", get(get_traces))
        .route("/api/v1/traces/{id}", get(get_trace))
        .route("/api/v1/traces/{id}/export", get(export_trace))
        .route("/api/v1/overview", get(metrics::get_overview))
        .route("/api/v1/live", get(metrics::get_live))
        .route("/metrics", get(metrics::get_prometheus))
        .route("/api/v1/upgrade/report", get(upgrade::get_upgrade_report))
        .route(
            "/api/v1/upgrade/report/seen",
            post(upgrade::post_upgrade_report_seen),
        )
        .route(
            "/api/v1/upgrade/leftovers",
            get(upgrade::leftovers::get_leftovers),
        )
        .route(
            "/api/v1/upgrade/leftovers/scan",
            post(upgrade::leftovers::post_leftovers_scan),
        )
        .route(
            "/api/v1/upgrade/leftovers/dismiss",
            post(upgrade::leftovers::post_leftovers_dismiss),
        )
        .route("/api/v1/library", get(library::get_library))
        .route(
            "/api/v1/library/preview",
            post(library::post_library_preview).delete(library::delete_library_preview),
        )
        .route(
            "/api/v1/library/confirm",
            post(library::post_library_confirm),
        )
        .route("/api/v1/library/cancel", post(library::post_library_cancel))
        .route("/api/v1/library/check", post(library::post_library_check))
        .route(
            "/api/v1/library/keys/revoke",
            post(library::post_library_revoke_keys),
        )
        .route(
            "/api/v1/library/legacy/stop",
            post(library::post_library_legacy_stop),
        )
        .route(
            "/api/v1/library/decypharr/paths/stop",
            post(library::post_library_decypharr_paths_stop),
        )
        .route(
            "/api/v1/library/altmount/paths/stop",
            post(library::post_library_altmount_paths_stop),
        )
        .route(
            "/api/v1/library/altmount/strm/stop",
            post(library::post_library_altmount_strm_stop),
        )
        .route(
            "/api/v1/library/decypharr/strm/stop",
            post(library::post_library_decypharr_strm_stop),
        )
        .route("/api/v1/maintenance", get(maintenance::get_maintenance))
        .route("/api/v1/maintenance/cancel", post(maintenance::post_cancel))
        .route("/api/v1/maintenance/{job}/run", post(maintenance::post_run))
        .route(
            "/api/v1/maintenance/{job}/report",
            get(maintenance::get_report).delete(maintenance::delete_report),
        )
        .route(
            "/api/v1/maintenance/{job}/report/confirm",
            post(maintenance::post_confirm),
        )
        .route(
            "/api/v1/maintenance/{job}/report/search",
            post(maintenance::post_search),
        )
        .route("/api/v1/titles", get(crate::titles::api::get_titles))
        .route(
            "/api/v1/titles/releases",
            get(crate::titles::api::get_releases),
        )
        .route(
            "/api/v1/titles/poster/{file}",
            get(crate::titles::api::get_poster),
        )
        .route("/api/v1/database", get(database::get_database))
        .route(
            "/api/v1/database/rollback/{revision}",
            delete(database::delete_rollback),
        )
        .route(
            "/api/v1/database/check",
            post(database::post_database_check),
        )
        .route(
            "/api/v1/database/migration",
            post(database::post_migration).delete(database::delete_migration),
        )
        .route("/api/v1/database/cutover", post(database::post_cutover))
        .route("/api/v1/backups", get(backup::api::get_backups))
        .route("/api/v1/backups/legacy", delete(backup::api::delete_legacy))
        .route(
            "/api/v1/backups/remote/test",
            post(backup::api::post_remote_test),
        )
        .route(
            "/api/v1/backups/undo",
            post(backup::api::post_undo).delete(backup::api::delete_undo),
        )
        .route(
            "/api/v1/backups/last-restore",
            delete(backup::api::delete_last_restore),
        )
        .route(
            "/api/v1/backups/upload",
            put(backup::api::put_upload).layer(DefaultBodyLimit::disable()),
        )
        .route(
            "/api/v1/backups/{name}",
            axum::routing::patch(backup::api::patch_backup).delete(backup::api::delete_backup),
        )
        .route("/api/v1/backups/{name}/file", get(backup::api::get_file))
        .route(
            "/api/v1/backups/{name}/verify",
            post(backup::api::post_verify),
        )
        .route(
            "/api/v1/backups/{name}/restore",
            post(backup::api::post_restore),
        )
        // Keep unmatched `/api/v1` paths off the WebDAV fallback and its Basic challenge.
        // `{*path}` needs a non-empty tail, so `/api/v1` and `/api/v1/` get their own routes.
        .route("/api/v1", any(not_found))
        .route("/api/v1/", any(not_found))
        .route("/api/v1/{*path}", any(not_found))
        .route_layer(axum::middleware::from_fn_with_state(auth, auth::require))
        .route("/api/v1/upgrade/status", get(upgrade::get_upgrade_status))
        .route("/api/v1/database/cutover", get(database::get_cutover_none))
        .route("/api/v1/openapi.json", get(openapi))
        .merge(docs)
        .with_state(admin)
}

async fn not_found() -> Fail {
    Fail::NotFound
}

async fn openapi() -> Json<utoipa::openapi::OpenApi> {
    Json(ApiDoc::openapi())
}

/// The admin API spec as pretty JSON, for generating the UI client.
///
/// # Errors
///
/// Fails only if the spec does not serialize.
pub fn openapi_json() -> Result<String, serde_json::Error> {
    ApiDoc::openapi().to_pretty_json()
}

pub enum Fail {
    Bad(String),
    /// A bad request about the setting at a dotted path.
    Setting(String, String),
    NotFound,
    /// The account's role does not allow this action.
    Forbidden,
    Conflict(String),
    Unavailable(String),
    /// A server-side failure the caller should read.
    Failed(String),
    Internal,
}

impl From<config::Error> for Fail {
    fn from(error: config::Error) -> Self {
        if let Some(path) = error.path() {
            Self::Setting(path.to_owned(), error.to_string())
        } else {
            tracing::warn!(reason = %error, "could not save settings");
            Self::Internal
        }
    }
}

impl From<infinidysk_db::Error> for Fail {
    fn from(error: infinidysk_db::Error) -> Self {
        tracing::warn!(reason = %error, "admin API request failed");
        Self::Internal
    }
}

impl From<service::Error> for Fail {
    fn from(error: service::Error) -> Self {
        tracing::warn!(reason = %error, "admin API queue request failed");
        Self::Internal
    }
}

impl IntoResponse for Fail {
    fn into_response(self) -> Response {
        let (code, error) = match self {
            Self::Bad(msg) => (StatusCode::BAD_REQUEST, msg),
            Self::Setting(path, error) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": error, "path": path })),
                )
                    .into_response();
            }
            Self::NotFound => (StatusCode::NOT_FOUND, "not found".to_owned()),
            Self::Forbidden => (
                StatusCode::FORBIDDEN,
                "this needs an admin account".to_owned(),
            ),
            Self::Conflict(msg) => (StatusCode::CONFLICT, msg),
            Self::Unavailable(msg) => (StatusCode::SERVICE_UNAVAILABLE, msg),
            Self::Failed(msg) => (StatusCode::INTERNAL_SERVER_ERROR, msg),
            Self::Internal => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal error".to_owned(),
            ),
        };
        (code, Json(json!({ "error": error }))).into_response()
    }
}

/// Every API error body; the auth handlers answer with it too, so it lives with them.
pub use infinidysk_auth::ApiError;

#[derive(Serialize, ToSchema)]
struct SettingsView {
    /// Secrets are masked; send the mask back to keep them.
    settings: Settings,
    /// Changes with every save; a `PATCH` based on a stale revision is refused with 409.
    revision: Uuid,
    /// Dotted paths fixed by environment variables.
    locked: Vec<String>,
    /// Saved changes that apply only after a restart (mount directory, built-in FUSE
    /// mount on or off, read-ahead memory, FUSE tuning, experiments, remote rclone mount).
    restart_required: bool,
    /// What `settings.experiments` may name.
    experiments: &'static [config::Experiment],
    /// Experiments `INFINIDYSK_EXPERIMENTS` switches on whatever the settings say.
    env_experiments: Vec<String>,
}

fn view(admin: &Admin, store: &ConfigStore) -> SettingsView {
    SettingsView {
        settings: store.settings().masked(),
        revision: store.revision(),
        locked: store.locked().collect(),
        restart_required: admin.live.restart_required(store.settings()),
        experiments: &config::EXPERIMENTS,
        env_experiments: infinidysk_core::env_experiments()
            .into_iter()
            .filter(|name| !config::promoted_experiment(name))
            .collect(),
    }
}

#[utoipa::path(get, path = "/api/v1/settings", tag = "settings",
    responses((status = 200, body = SettingsView)))]
async fn get_settings(State(admin): State<Arc<Admin>>) -> Json<SettingsView> {
    let store = admin.config.read().await;
    Json(view(&admin, &store))
}

/// The STRM dir that a save newly points at an absolute path, so it can be probed.
fn wanted_strm_dir(current: &config::Imports, next: &config::Imports) -> Option<String> {
    let dir = next.strm_dir.trim();
    (next.strategy == ImportStrategy::Strm
        && dir.starts_with('/')
        && (current.strategy != next.strategy || current.strm_dir != dir))
        .then(|| dir.to_owned())
}

/// Saves `settings` under the already-held write lock and applies them; `probed` is the
/// STRM dir checked before the lock.
async fn save_settings(
    admin: &Arc<Admin>,
    store: &mut ConfigStore,
    settings: Settings,
    probed: Option<String>,
) -> Result<(SettingsView, Option<Fail>), Fail> {
    if let Some(dir) = wanted_strm_dir(&store.settings().imports, &settings.imports)
        && probed.as_ref() != Some(&dir)
    {
        return Err(Fail::Setting(
            "imports.strm_dir".to_owned(),
            "Settings changed while the STRM folder was checked; save again".to_owned(),
        ));
    }
    store.save(settings).await?;
    store.generate_missing_secrets().await?;
    // The save is committed: a bucket change commits with it even if applying fails.
    let applied = admin
        .live
        .apply(store.settings())
        .await
        .err()
        .map(|error| Fail::Bad(format!("saved, but could not apply: {error:#}")));
    Ok((view(admin, store), applied))
}

/// Saves `settings` and commits the bucket change it makes, if any. The bucket does its
/// network I/O here, before any lock, and commits only if no other save came between.
/// `probed` is the STRM dir checked before the lock; `expected` the settings revision the
/// caller built on.
async fn save_with_bucket(
    admin: Arc<Admin>,
    settings: Settings,
    probed: Option<String>,
    expected: Option<Uuid>,
) -> Result<SettingsView, Fail> {
    let (saved_bucket, revision) = {
        let store = admin.config.read().await;
        (store.settings().par2_bucket.clone(), store.revision())
    };
    let bucket = admin.repairs.bucket();
    let planned = bucket
        .prepare(&saved_bucket, &settings.par2_bucket, revision)
        .await?;
    let changing = planned.is_some();
    let save = async move {
        let bucket = admin.repairs.bucket();
        let transition = match &planned {
            Some(_) => Some(bucket.lock().await),
            None => None,
        };
        let mut store = admin.config.write().await;
        if store.settings().par2_bucket != saved_bucket
            || expected.is_some_and(|revision| revision != store.revision())
            || planned
                .as_ref()
                .is_some_and(|planned| planned.revision() != store.revision())
        {
            return Err(Fail::Conflict(STALE_REVISION.to_owned()));
        }
        let (view, applied) = Box::pin(save_settings(&admin, &mut store, settings, probed)).await?;
        let saved_bucket = store.settings().par2_bucket.clone();
        drop(store);
        // Outside the settings lock: the commit waits for staging.
        if let Some(planned) = planned {
            bucket.commit(planned, &saved_bucket).await?;
        }
        drop(transition);
        applied.map_or(Ok(view), Err)
    };
    // After the first durable write a disconnected caller must not leave the old bucket
    // running with settings that have already changed.
    if changing {
        tokio::spawn(save).await.map_err(|_| Fail::Internal)?
    } else {
        save.await
    }
}

/// Asks `AvailNZB` for a key and saves it. A key that is already set is never replaced.
#[utoipa::path(post, path = "/api/v1/search/availability-key", tag = "settings",
    responses(
        (status = 200, body = SettingsView),
        (status = 400, body = ApiError, description = "A key is set, or the service gave none"),
    ))]
async fn post_availability_key(
    State(admin): State<Arc<Admin>>,
) -> Result<Json<SettingsView>, Fail> {
    // Held across the request, so two clicks cannot create two keys.
    static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one = ONE_AT_A_TIME.lock().await;
    let store = admin.config.read().await;
    let locked = store.availability_key_is_locked();
    let search = store.settings().search.clone();
    drop(store);
    if locked || !search.availability_api_key.0.trim().is_empty() {
        return Err(Fail::Bad("A key is already set".to_owned()));
    }
    let key = infinidysk_forkapi::availability::create_key(&search.availability_url)
        .await
        .ok_or_else(|| Fail::Bad("The service gave no key".to_owned()))?;
    let mut store = admin.config.write().await;
    let mut settings = store.settings().clone();
    // A save may have set one while the service was asked.
    if !settings.search.availability_api_key.0.trim().is_empty() {
        drop(store);
        return Err(Fail::Bad("A key is already set".to_owned()));
    }
    settings.search.availability_api_key = config::Secret(key);
    let saved = Box::pin(save_settings(&admin, &mut store, settings, None)).await;
    drop(store);
    let (view, applied) = saved?;
    applied.map_or(Ok(Json(view)), Err)
}

/// Replaces every setting; provider, `WebDAV` and Arr changes apply at once. A document
/// without `queue.history_retention_days` or `webdav.client_delete`, such as one from an
/// older client, keeps the saved values; send `null` to keep history forever.
#[utoipa::path(put, path = "/api/v1/settings", tag = "settings", request_body = Settings,
    responses(
        (status = 200, body = SettingsView),
        (status = 400, body = ApiError, description = "Invalid or locked by the environment"),
    ))]
async fn put_settings(
    State(admin): State<Arc<Admin>>,
    Json(body): Json<Value>,
) -> Result<Json<SettingsView>, Fail> {
    let keep_history = body
        .get("queue")
        .is_none_or(|queue| queue.get("history_retention_days").is_none());
    let keep_client_delete = body
        .get("webdav")
        .is_none_or(|webdav| webdav.get("client_delete").is_none());
    let mut settings: Settings = serde_json::from_value(body)
        .map_err(|error| Fail::Bad(format!("invalid settings: {error}")))?;
    let mut expected = None;
    if keep_history || keep_client_delete {
        let store = admin.config.read().await;
        if keep_history {
            settings.queue.history_retention_days = store.settings().queue.history_retention_days;
        }
        if keep_client_delete {
            settings.webdav.client_delete = store.settings().webdav.client_delete;
        }
        // A save in between may have changed an omitted value.
        expected = Some(store.revision());
    }
    // A mode the write cannot parse would make the probed folder with the default one.
    settings.imports.check_modes()?;
    // The probe can hang on a dead share, so it runs before the settings lock.
    let probed = wanted_strm_dir(
        &admin.config.read().await.settings().imports,
        &settings.imports,
    );
    if let Some(dir) = &probed
        && let Err(reason) = admin.live.probe_strm_dir(dir, &settings.imports).await
    {
        return Err(Fail::Setting(
            "imports.strm_dir".to_owned(),
            format!("Cannot write STRM files in {dir:?}: {reason}"),
        ));
    }
    let view = Box::pin(save_with_bucket(admin, settings, probed, expected)).await?;
    Ok(Json(view))
}

/// A `PATCH /api/v1/settings` built on a revision the store no longer holds.
const STALE_REVISION: &str =
    "The settings changed since this revision was read; reload them and retry";

/// A partial settings change based on a `revision` from [`SettingsView`].
#[derive(Deserialize, ToSchema)]
struct SettingsPatch {
    /// The revision the changes build on; a stale one is refused with 409.
    revision: Uuid,
    /// The changed sections, merged key by key onto the current settings.
    changes: Map<String, Value>,
}

/// Applies only `changes` on top of the settings at `revision`, so a stale page cannot
/// revert what someone else saved meanwhile.
#[utoipa::path(patch, path = "/api/v1/settings", tag = "settings", request_body = SettingsPatch,
    responses(
        (status = 200, body = SettingsView),
        (status = 400, body = ApiError, description = "Invalid or locked by the environment"),
        (status = 409, body = ApiError, description = "The revision is stale; reload the settings and retry"),
    ))]
async fn patch_settings(
    State(admin): State<Arc<Admin>>,
    Json(patch): Json<SettingsPatch>,
) -> Result<Json<SettingsView>, Fail> {
    // The probe can hang on a dead share, so it runs before the settings lock.
    let (probed, mut imports, merged) = {
        let store = admin.config.read().await;
        // A stale patch is refused before its probe creates the folder with modes nobody
        // will save; the check below stays for a save that lands during the probe.
        if store.revision() != patch.revision {
            return Err(Fail::Conflict(STALE_REVISION.to_owned()));
        }
        let merged = store
            .merged(&patch.changes)
            .map_err(|error| Fail::Bad(format!("invalid changes: {error}")))?;
        let probed = wanted_strm_dir(&store.settings().imports, &merged.imports);
        let imports = merged.imports.clone();
        drop(store);
        (probed, imports, merged)
    };
    // A mode the write cannot parse would make the probed folder with the default one.
    imports.check_modes()?;
    if let Some(dir) = &probed
        && let Err(reason) = admin.live.probe_strm_dir(dir, &imports).await
    {
        return Err(Fail::Setting(
            "imports.strm_dir".to_owned(),
            format!("Cannot write STRM files in {dir:?}: {reason}"),
        ));
    }
    // `merged` was built on `patch.revision`, which the save checks again under the lock.
    let view = Box::pin(save_with_bucket(
        admin,
        merged,
        probed,
        Some(patch.revision),
    ))
    .await?;
    Ok(Json(view))
}

/// An indexer that is failing now.
#[derive(Serialize, ToSchema)]
struct IndexerFailingView {
    name: String,
    /// Why, in words that never hold the URL, the key or what the indexer sent.
    reason: String,
    since_ms: i64,
}

#[utoipa::path(get, path = "/api/v1/indexers/health", tag = "settings",
    responses((status = 200, body = Vec<IndexerFailingView>)))]
async fn get_indexer_health(State(admin): State<Arc<Admin>>) -> Json<Vec<IndexerFailingView>> {
    let failing = admin.search.indexer_health().failing();
    Json(
        failing
            .into_iter()
            .map(|f| IndexerFailingView {
                name: f.indexer,
                reason: f.reason,
                since_ms: f.since.as_millisecond(),
            })
            .collect(),
    )
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
struct RecommendationsQuery {
    /// Only recommendations of this severity: `warning` or `info`.
    severity: Option<recommendations::Severity>,
}

/// Best-practice recommendations computed read-only from the current settings and the live
/// provider connections; applying one is a deliberate `PATCH /api/v1/settings` with its
/// `changes`, never automatic.
#[utoipa::path(get, path = "/api/v1/settings/recommendations", tag = "settings",
    params(RecommendationsQuery),
    responses((status = 200, body = Vec<recommendations::Recommendation>)))]
async fn get_recommendations(
    State(admin): State<Arc<Admin>>,
    Query(query): Query<RecommendationsQuery>,
) -> Json<Vec<recommendations::Recommendation>> {
    let mut recs = analyze_now(&admin).await;
    if let Some(severity) = query.severity {
        recs.retain(|r| r.severity == severity);
    }
    Json(recs)
}

/// The getting-started list: the first-run checks, an Arr or addon setup, the mount and
/// whether anything has been imported or played.
#[utoipa::path(get, path = "/api/v1/settings/checklist", tag = "settings",
    responses((status = 200, body = recommendations::Checklist)))]
async fn get_checklist(
    State(admin): State<Arc<Admin>>,
) -> Result<Json<recommendations::Checklist>, Fail> {
    let settings = admin.config.read().await.settings().masked();
    let default_cache_dir = admin.live.default_cache_dir().to_owned();
    let probes = recommendations_probes(&admin, &settings, &default_cache_dir).await;
    let mounted = admin
        .live
        .fuse_enabled()
        .then(|| admin.mount.borrow().is_ok());
    let imported = admin.queue.db().catalogue(0).await?.files > 0;
    let used = imported || admin.metrics.has_served().await?;
    let mut list = recommendations::checklist(&settings, &probes, mounted, used);
    list.imported = imported;
    Ok(Json(list))
}

/// The recommendations for the settings saved now.
async fn analyze_now(admin: &Admin) -> Vec<recommendations::Recommendation> {
    // Masked settings, so a recommendation's `changes` never carry secrets; a `PATCH`
    // sent back with the mask keeps them.
    let settings = admin.config.read().await.settings().masked();
    let default_cache_dir = admin.live.default_cache_dir().to_owned();
    let probes = recommendations_probes(admin, &settings, &default_cache_dir).await;
    recommendations::analyze(&settings, &probes)
}

/// How often the recommendations are checked for a warning that was not open before.
const WARNING_WATCH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(600);

/// Sends a `recommendation.warning` event for each warning that turns up between checks.
/// Runs until `admin.cancel` fires.
pub async fn watch_recommendation_warnings(admin: Arc<Admin>) {
    let mut seen = None;
    loop {
        for rec in recommendations::new_warnings(&mut seen, &analyze_now(&admin).await) {
            admin.notifier.emit(
                crate::notifications::EventKind::RecommendationWarning,
                format!("New recommendation warning: {}", rec.id),
                Some(rec.key.clone()),
            );
        }
        tokio::select! {
            () = admin.cancel.cancelled() => return,
            () = tokio::time::sleep(WARNING_WATCH_INTERVAL) => {}
        }
    }
}

/// The live state the analyzer needs: each provider's connection (already tracked by the
/// pools, so no new login), whether the disk cache folder takes a file, and the memory budget.
async fn recommendations_probes(
    admin: &Admin,
    settings: &config::Settings,
    default_cache_dir: &str,
) -> recommendations::Probes {
    use recommendations::{CacheProbe, Probes, Reach};
    let providers = admin
        .client
        .stats()
        .into_iter()
        .filter_map(|p| {
            let id = p.key.parse().ok()?;
            let reach = match provider_status::connection_state(
                p.paused.as_ref(),
                p.connect_error.as_deref(),
                p.open_for.is_some(),
                p.connected,
            ) {
                (provider_status::ConnectionState::Connected, _) => Reach::Connected,
                (provider_status::ConnectionState::Waiting, _) => Reach::Unchecked,
                (_, error) => Reach::Failing(error.unwrap_or_default()),
            };
            Some((id, reach))
        })
        .collect();
    let tuning = crate::app::effective_tuning(&settings.performance, default_cache_dir);
    let cache = if tuning.disk_cache_enabled {
        let dir = tuning.disk_cache_dir;
        let probe_dir = dir.clone();
        let writable = tokio::task::spawn_blocking(move || folder_is_writable(&probe_dir))
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(reason = %error, "the disk cache folder check did not finish");
                false
            });
        Some(CacheProbe { dir, writable })
    } else {
        None
    };
    let memory = crate::metrics::cgroup_memory_limit().and_then(|(limit, container)| {
        crate::metrics::check_memory_budget(&settings.performance, limit, container)
    });
    let usage = admin
        .live
        .quotas()
        .view()
        .into_iter()
        .filter_map(|(id, u)| Some((id, (u.used, u.cap?))))
        .collect();
    let ignored = ignored_keys(admin).await.into_keys().collect();
    let admin_without_totp = admin_without_totp(admin).await;
    Probes {
        providers,
        cache,
        memory,
        usage,
        ignored,
        access_tokens: admin.search.access().any(),
        admin_without_totp,
    }
}

/// Whether a local admin account exists that has neither an authenticator app nor a
/// passkey. A failed read counts as no, so a database hiccup never produces a warning.
async fn admin_without_totp(admin: &Admin) -> bool {
    let db = admin.queue.db();
    let (accounts, totp, passkeys) = (
        db.accounts().await,
        db.totp_secrets().await,
        db.passkey_counts().await,
    );
    let (Ok(accounts), Ok(totp), Ok(passkeys)) = (accounts, totp, passkeys) else {
        return false;
    };
    accounts.iter().any(|(name, _, role)| {
        *role == infinidysk_db::Role::Admin
            && !totp.iter().any(|(user, _)| user == name)
            && !passkeys.iter().any(|(user, _)| user == name)
    })
}

/// Config key of the findings the user ignored: finding key to the Unix ms the snooze ends
/// (0 = until un-ignored). Not part of [`config::Settings`], so changing it never
/// rebuilds anything.
const IGNORED_KEY: &str = "recommendation_ignored";

/// The ignored findings whose snooze has not ended.
async fn ignored_keys(admin: &Admin) -> std::collections::HashMap<String, i64> {
    let now = crate::metrics::unix_ms(std::time::SystemTime::now());
    let rows = match admin.queue.db().config().await {
        Ok(rows) => rows,
        Err(error) => {
            // Ignored findings show as open until the database answers again.
            tracing::warn!(reason = %error, "could not read the ignored recommendations");
            Vec::new()
        }
    };
    let stored = rows
        .into_iter()
        .find(|(key, _)| key == IGNORED_KEY)
        .and_then(|(_, value)| {
            serde_json::from_str::<std::collections::HashMap<String, i64>>(&value).ok()
        })
        .unwrap_or_default();
    stored
        .into_iter()
        .filter(|&(_, until)| until == 0 || until > now)
        .collect()
}

#[derive(Deserialize, ToSchema)]
struct IgnoreFinding {
    /// The `key` of the recommendation.
    key: String,
    /// Snooze for this many days; absent ignores it until it is brought back.
    days: Option<u32>,
}

/// Ignores a recommendation, for some days or until it is brought back. It stays listed
/// but no longer counts as open.
#[utoipa::path(post, path = "/api/v1/settings/recommendations/ignore", tag = "settings",
    request_body = IgnoreFinding,
    responses((status = 204), (status = 400, body = ApiError)))]
async fn post_ignore_recommendation(
    State(admin): State<Arc<Admin>>,
    Json(body): Json<IgnoreFinding>,
) -> Result<StatusCode, Fail> {
    if body.key.is_empty() || body.key.len() > 200 {
        return Err(Fail::Bad("invalid recommendation key".to_owned()));
    }
    let now = crate::metrics::unix_ms(std::time::SystemTime::now());
    let until = body
        .days
        .map_or(0, |days| now + i64::from(days.clamp(1, 365)) * 86_400_000);
    let mut ignored = ignored_keys(&admin).await;
    ignored.insert(body.key, until);
    store_ignored(&admin, &ignored).await
}

#[derive(Deserialize, ToSchema)]
struct UnignoreFinding {
    key: String,
}

/// Brings an ignored recommendation back among the open ones.
#[utoipa::path(post, path = "/api/v1/settings/recommendations/unignore", tag = "settings",
    request_body = UnignoreFinding, responses((status = 204)))]
async fn post_unignore_recommendation(
    State(admin): State<Arc<Admin>>,
    Json(body): Json<UnignoreFinding>,
) -> Result<StatusCode, Fail> {
    let mut ignored = ignored_keys(&admin).await;
    ignored.remove(&body.key);
    store_ignored(&admin, &ignored).await
}

async fn store_ignored(
    admin: &Admin,
    ignored: &std::collections::HashMap<String, i64>,
) -> Result<StatusCode, Fail> {
    let json = serde_json::to_string(ignored).map_err(|e| Fail::Bad(e.to_string()))?;
    admin
        .queue
        .db()
        .write_config(&[(IGNORED_KEY, &json)], &[])
        .await
        .map_err(|e| Fail::Bad(e.to_string()))?;
    Ok(StatusCode::NO_CONTENT)
}

/// Whether a file can be created in `dir`: the test file is removed again at once.
fn folder_is_writable(dir: &str) -> bool {
    // Unique per call: two requests at once must not collide on one probe file.
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let probe = std::path::Path::new(dir).join(format!(
        ".infinidysk-write-check-{}-{unique}",
        std::process::id()
    ));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(error) => {
            tracing::warn!(dir, reason = %error, "the disk cache folder is not writable");
            false
        }
    }
}

#[derive(Serialize, ToSchema)]
struct RevealedKey {
    value: String,
}

/// A stored key in plain text, so it can be copied. Passwords are never revealed.
#[utoipa::path(get, path = "/api/v1/settings/keys/{name}", tag = "settings",
    params(("name" = String, Path, description = "`sab.api_key`, `sab.unread_api_key`, `auth.api_key`, `webdav.download_key`, `imports.strm_key` or `watchlists.{id}.hook_token`")),
    responses((status = 200, body = RevealedKey), (status = 404, body = ApiError)))]
async fn get_key(
    State(admin): State<Arc<Admin>>,
    Path(name): Path<String>,
) -> Result<Json<RevealedKey>, Fail> {
    let settings = admin.config.read().await.settings().clone();
    let key = match name.as_str() {
        "sab.api_key" => settings.sab.api_key,
        "sab.unread_api_key" => settings.sab.unread_api_key,
        "auth.api_key" => settings.auth.api_key,
        "webdav.download_key" => settings.webdav.download_key,
        "imports.strm_key" => settings.imports.strm_key,
        other => {
            // The webhook token of an Overseerr/Jellyseerr watchlist, to paste into Seerr.
            let id = other
                .strip_prefix("watchlists.")
                .and_then(|rest| rest.strip_suffix(".hook_token"))
                .ok_or(Fail::NotFound)?;
            settings
                .watchlists
                .into_iter()
                .find(|w| w.id == id && !w.hook_token.0.is_empty())
                .ok_or(Fail::NotFound)?
                .hook_token
        }
    };
    Ok(Json(RevealedKey { value: key.0 }))
}

#[derive(Serialize, ToSchema)]
struct Catalog {
    backbones: Vec<CatalogBackbone>,
    profiles: Vec<CatalogProfile>,
}

#[derive(Serialize, ToSchema)]
struct CatalogBackbone {
    id: &'static str,
    name: &'static str,
}

#[derive(Serialize, ToSchema)]
struct CatalogProfile {
    id: &'static str,
    name: &'static str,
    website: &'static str,
    /// The first is the default.
    servers: Vec<CatalogServer>,
}

#[derive(Serialize, ToSchema)]
struct CatalogServer {
    hostname: &'static str,
    /// ISO 3166 alpha-2; absent for geo-balanced hostnames.
    region: Option<&'static str>,
    port: u16,
    backbone: &'static str,
}

/// Known providers to pick from.
#[utoipa::path(get, path = "/api/v1/catalog", tag = "settings",
    responses((status = 200, body = Catalog)))]
async fn get_catalog() -> Json<Catalog> {
    Json(Catalog {
        backbones: catalog::BACKBONES
            .iter()
            .map(|b| CatalogBackbone {
                id: b.id,
                name: b.name,
            })
            .collect(),
        profiles: catalog::PROFILES
            .iter()
            .map(|p| CatalogProfile {
                id: p.id,
                name: p.name,
                website: p.website,
                servers: p
                    .servers
                    .iter()
                    .map(|s| CatalogServer {
                        hostname: s.hostname,
                        region: s.region,
                        port: s.port,
                        backbone: s.backbone,
                    })
                    .collect(),
            })
            .collect(),
    })
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum QueueStatus {
    Importing,
    Queued,
    /// Held until resumed.
    Paused,
    /// Waiting to retry until `retry_at`, for `last_error`.
    Waiting,
    /// Moved to the external SABnzbd because it cannot be streamed; see `forward`.
    Forwarded,
}

/// Where a job forwarded to the external SABnzbd stands.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum ForwardPhase {
    /// The NZB is not at the external SABnzbd yet.
    Sending,
    /// The external SABnzbd has it: queued or downloading, see `external_status`.
    Sent,
    /// The external SABnzbd finished; the result is being recorded.
    Importing,
}

#[derive(Serialize, ToSchema)]
struct QueueForward {
    phase: ForwardPhase,
    /// Why the import could not stream the job.
    reason: String,
    /// The last status the external SABnzbd reported, like `Queued` or `Downloading`.
    external_status: Option<String>,
    /// Download progress `0..=1000`.
    progress_permille: Option<i32>,
    /// Failed attempts to reach the external SABnzbd since the last answer.
    attempts: u32,
    /// Unix milliseconds the next attempt waits for after a failure.
    next_attempt_at: Option<i64>,
    last_error: Option<String>,
}

#[derive(Serialize, ToSchema)]
struct QueueJob {
    id: Uuid,
    name: String,
    file_name: String,
    category: String,
    priority: i16,
    status: QueueStatus,
    total_bytes: u64,
    /// Unix milliseconds.
    created_at: i64,
    /// Unix milliseconds.
    retry_at: Option<i64>,
    /// Failed attempts so far.
    attempts: u32,
    /// Times the import stopped making progress and was put back.
    stuck_count: u32,
    last_error: Option<String>,
    /// Set while the job is forwarded to the external SABnzbd.
    forward: Option<QueueForward>,
}

/// Jobs in import order; importing ones first.
#[utoipa::path(get, path = "/api/v1/queue", tag = "queue",
    responses((status = 200, body = [QueueJob])))]
async fn get_queue(State(admin): State<Arc<Admin>>) -> Result<Json<Vec<QueueJob>>, Fail> {
    let active = admin.queue.active();
    let now = infinidysk_db::now_ms();
    let mut forwards: HashMap<JobId, infinidysk_db::Forward> = admin
        .queue
        .db()
        .forwards()
        .await?
        .into_iter()
        .map(|f| (f.job, f))
        .collect();
    let mut jobs: Vec<QueueJob> = admin
        .queue
        .db()
        .queue()
        .await?
        .into_iter()
        .map(|j| {
            let forward = forwards.remove(&j.id).map(|f| QueueForward {
                phase: match f.state {
                    infinidysk_db::ForwardState::Sending => ForwardPhase::Sending,
                    infinidysk_db::ForwardState::Sent => ForwardPhase::Sent,
                    infinidysk_db::ForwardState::Importing => ForwardPhase::Importing,
                },
                reason: f.reason,
                external_status: f.external_status,
                progress_permille: f.progress_permille,
                attempts: f.attempts,
                next_attempt_at: f.next_attempt_at,
                last_error: f.last_error,
            });
            (j, forward)
        })
        .map(|(j, forward)| QueueJob {
            status: if forward.is_some() {
                QueueStatus::Forwarded
            } else if active.contains(&j.id) {
                QueueStatus::Importing
            } else if j.paused {
                QueueStatus::Paused
            } else if j.retry_at.is_some_and(|t| t > now) {
                QueueStatus::Waiting
            } else {
                QueueStatus::Queued
            },
            id: j.id.0,
            name: j.job_name,
            file_name: j.file_name,
            category: j.category,
            priority: j.priority,
            total_bytes: j.total_bytes,
            created_at: j.created_at,
            retry_at: j.retry_at,
            attempts: j.attempts,
            stuck_count: j.stuck_count,
            last_error: j.last_error,
            forward,
        })
        .collect();
    jobs.sort_by_key(|j| !matches!(j.status, QueueStatus::Importing));
    Ok(Json(jobs))
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum ForwardDeleteTarget {
    Queue,
    History,
}

/// A delete the external SABnzbd has not confirmed yet.
#[derive(Serialize, ToSchema)]
struct ForwardDelete {
    /// The job's id at the external SABnzbd.
    external_id: String,
    target: ForwardDeleteTarget,
    /// Whether the external SABnzbd also deletes the files.
    del_files: bool,
    /// Unix milliseconds.
    created_at: i64,
    attempts: u32,
    /// Unix milliseconds the next attempt waits for after a failure.
    next_attempt_at: Option<i64>,
    last_error: Option<String>,
}

/// Deletes that the external SABnzbd has not confirmed. They are retried until it does.
#[utoipa::path(get, path = "/api/v1/queue/forward-deletes", tag = "queue",
    responses((status = 200, body = [ForwardDelete])))]
async fn get_forward_deletes(
    State(admin): State<Arc<Admin>>,
) -> Result<Json<Vec<ForwardDelete>>, Fail> {
    Ok(Json(
        admin
            .queue
            .db()
            .forward_deletes()
            .await?
            .into_iter()
            .map(|d| ForwardDelete {
                external_id: d.external_id,
                target: match d.target {
                    infinidysk_db::DeleteTarget::Queue => ForwardDeleteTarget::Queue,
                    infinidysk_db::DeleteTarget::History => ForwardDeleteTarget::History,
                },
                del_files: d.del_files,
                created_at: d.created_at,
                attempts: d.attempts,
                next_attempt_at: d.next_attempt_at,
                last_error: d.last_error,
            })
            .collect(),
    ))
}

/// One NZB to queue, or an archive holding several.
#[derive(ToSchema)]
#[allow(dead_code)] // OpenAPI shape only; `post_queue` reads the form fields itself.
struct Upload {
    #[schema(value_type = String, format = Binary)]
    nzb: Vec<u8>,
    /// One of the configured categories; the manual category when absent.
    category: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct Queued {
    /// The jobs the upload queued: one per NZB it carried, so an archive holding several queues several.
    pub ids: Vec<Uuid>,
    /// The members the upload carried that were recorded as failed instead of queued.
    rejected: Vec<Uuid>,
    /// Why the upload stopped before it was done, when it did: the ids above still queued.
    error: Option<String>,
}

/// Queues an uploaded NZB, like a download client's `addfile`; an archive holding NZBs queues one job per NZB.
#[utoipa::path(post, path = "/api/v1/queue", tag = "queue",
    request_body(content = Upload, content_type = "multipart/form-data"),
    responses((status = 201, body = Queued), (status = 400, body = ApiError)))]
async fn post_queue(
    State(admin): State<Arc<Admin>>,
    mut form: Multipart,
) -> Result<(StatusCode, Json<Queued>), Fail> {
    let mut nzb = None;
    let mut category = None;
    while let Some(field) = form
        .next_field()
        .await
        .map_err(|e| Fail::Bad(e.body_text()))?
    {
        match field.name() {
            Some("nzb") => {
                let name = field.file_name().unwrap_or_default().to_owned();
                let data = field.bytes().await.map_err(|e| Fail::Bad(e.body_text()))?;
                nzb = Some((name, data));
            }
            Some("category") => {
                category = Some(field.text().await.map_err(|e| Fail::Bad(e.body_text()))?);
            }
            _ => {}
        }
    }
    let Some((name, data)) = nzb else {
        return Err(Fail::Bad("no NZB file was sent".to_owned()));
    };
    let file_name = sab::nzb_file_name(&name).map_err(|e| Fail::Bad(e.to_owned()))?;
    let sab_settings = admin.config.read().await.settings().sab.clone();
    let category = match category.filter(|c| !c.is_empty()) {
        None => sab_settings.manual_category,
        Some(c) if sab_settings.categories().any(|known| known == c) => c,
        Some(c) => return Err(Fail::Bad(format!("unknown category {c:?}"))),
    };
    let job = Submission {
        file_name: &file_name,
        category: &category,
        priority: 0,
        post_processing: 0,
        indexer_name: None,
    };
    match admin.queue.enqueue_all(&job, Vec::from(data)).await {
        Ok(enqueued) => Ok((
            StatusCode::CREATED,
            Json(Queued {
                ids: enqueued.queued.iter().map(|id| id.0).collect(),
                rejected: enqueued.rejected.iter().map(|id| id.0).collect(),
                error: None,
            }),
        )),
        // Nothing queued: the upload is refused as a whole.
        Err(stopped) if stopped.queued.queued.is_empty() => match *stopped.error {
            error @ (service::Error::Nzb(_) | service::Error::Invalid { .. }) => {
                Err(Fail::Bad(error.to_string()))
            }
            error => {
                tracing::warn!(reason = %error, "could not queue an uploaded NZB");
                Err(Fail::Internal)
            }
        },
        // Part of the upload queued; its ids go out with the reason it stopped.
        Err(stopped) => {
            tracing::warn!(reason = %stopped.error, "an uploaded NZB stopped part-way");
            Ok((
                StatusCode::CREATED,
                Json(Queued {
                    ids: stopped.queued.queued.iter().map(|id| id.0).collect(),
                    rejected: stopped.queued.rejected.iter().map(|id| id.0).collect(),
                    error: Some(stopped.error.to_string()),
                }),
            ))
        }
    }
}

#[derive(Deserialize, ToSchema)]
#[allow(dead_code)] // OpenAPI shape only; the handler reads the form fields itself.
struct FromUrl {
    /// The NZB URL to fetch and queue.
    url: String,
    /// Display name; falls back to the fetched file name, then a timestamp.
    nzbname: Option<String>,
    /// One of the configured categories; the manual category when absent.
    category: Option<String>,
}

/// Queues an NZB fetched from a URL, like a download client's `addurl` (v1 search page "Mount").
#[utoipa::path(post, path = "/api/v1/queue/from-url", tag = "queue",
    request_body(content = FromUrl, content_type = "application/x-www-form-urlencoded"),
    responses((status = 201, body = Queued), (status = 400, body = ApiError)))]
async fn post_queue_from_url(
    State(admin): State<Arc<Admin>>,
    Form(form): Form<FromUrl>,
) -> Result<(StatusCode, Json<Queued>), Fail> {
    let queued = queue_from_url(&admin, &form.url, form.nzbname, form.category, true).await?;
    Ok((StatusCode::CREATED, Json(queued)))
}

/// The host of the enabled indexer `url` belongs to, which its download may trust.
fn indexer_host(indexers: &infinidysk_indexer::models::IndexerConfig, url: &str) -> Option<String> {
    let indexer = indexers.match_enabled_by_host(url)?;
    reqwest::Url::parse(&indexer.url)
        .ok()?
        .host_str()
        .map(str::to_owned)
}

/// Fetches an NZB from `url` and queues it: the import path behind `POST /api/v1/queue/from-url`,
/// shared with the feed list (#580), so an enqueue from a feed gets the same network safety
/// rules, indexer attribution and queue checks as any other URL. When the NZB cannot be
/// fetched, `record_failure` decides: the job is recorded as failed, as `addurl` does, or
/// nothing is recorded and the call fails, so a retry from a list adds no failed jobs.
pub(crate) async fn queue_from_url(
    admin: &Admin,
    url: &str,
    nzbname: Option<String>,
    category: Option<String>,
    record_failure: bool,
) -> Result<Queued, Fail> {
    let url = url.trim();
    if url.is_empty() || !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(Fail::Bad("A http(s) NZB URL is required".to_owned()));
    }
    let (sab, agent, fetch_policy, indexers) = {
        let store = admin.config.read().await;
        let settings = store.settings();
        let out = (
            settings.sab.clone(),
            crate::fetch::user_agent(&settings.search.user_agent),
            crate::fetch::policy_from_settings(settings),
            settings.indexers.clone(),
        );
        drop(store);
        out
    };
    let category = match category.filter(|c| !c.trim().is_empty()) {
        None => sab.manual_category,
        Some(c) if sab.categories().any(|known| known == c) => c,
        Some(c) => return Err(Fail::Bad(format!("unknown category {c:?}"))),
    };
    let fetcher = crate::fetch::Fetcher::new().map_err(|_| Fail::Internal)?;
    let trusted = indexer_host(&indexers, url);
    let fetched = fetcher
        .fetch(url, &agent, &fetch_policy, trusted.as_deref())
        .await;
    if !record_failure && fetched.is_err() {
        return Err(Fail::Failed(
            "The NZB could not be fetched from the indexer".to_owned(),
        ));
    }
    let fallback = format!(
        "Unnamed NZB {}",
        SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|d| i64::try_from(d.as_millis()).ok())
            .unwrap_or(0)
    );
    let (name, source) = nzbname
        .filter(|n| !n.trim().is_empty())
        .map(|name| (name, SubmissionName::Original))
        .or_else(|| {
            let fetched = fetched.as_ref().ok()?;
            Some((fetched.names.first()?.clone(), fetched.name_source))
        })
        .unwrap_or((fallback, SubmissionName::Unverified));
    let file_name = sab::nzb_file_name(&name).map_err(|e| Fail::Bad(e.to_owned()))?;
    // v1 attributes an addurl grab to the indexer whose host serves the NZB URL.
    let indexer_name = indexers.match_enabled_by_host(url).map(|x| x.name.clone());
    if let Some(name) = &indexer_name {
        admin
            .search
            .hit_tracker()
            .record(
                name,
                infinidysk_profiles::hits::HitType::Download,
                jiff::Timestamp::now(),
            )
            .await;
    }
    let job = Submission {
        file_name: &file_name,
        category: &category,
        priority: 0,
        post_processing: 0,
        indexer_name: indexer_name.as_deref(),
    };
    let writing = admin.queue.db().write_permit().await;
    let mut refused = None;
    let queued = match fetched {
        Ok(fetched) => {
            admin
                .queue
                .enqueue_with_unread_consent(&job, fetched.body, false, source)
                .await
        }
        Err(reason) => {
            refused = Some(reason.clone());
            admin.queue.refuse(&job, 0, reason).await
        }
    };
    drop(writing);
    match queued {
        // Recorded as failed is not queued: the caller must be able to tell the two apart.
        Ok(id) if refused.is_some() => Ok(Queued {
            ids: Vec::new(),
            rejected: vec![id.0],
            error: refused,
        }),
        Ok(id) => Ok(Queued {
            ids: vec![id.0],
            rejected: Vec::new(),
            error: None,
        }),
        Err(error @ (service::Error::Nzb(_) | service::Error::Invalid { .. })) => {
            Err(Fail::Bad(error.to_string()))
        }
        Err(error) => {
            tracing::warn!(reason = %error, "could not queue an NZB from URL");
            Err(Fail::Internal)
        }
    }
}

/// The most entries one bulk action takes.
const MAX_BULK: usize = 1000;

#[derive(Clone, Copy, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum QueueAction {
    /// Failed history entries, queued again.
    Retry,
    /// Waiting jobs.
    Pause,
    Resume,
    /// Queue jobs only: one that finished meanwhile is not removed from the history.
    RemoveQueued,
}

#[derive(Deserialize, ToSchema)]
struct QueueActions {
    action: QueueAction,
    ids: Vec<Uuid>,
}

#[derive(Deserialize, ToSchema)]
struct HistoryRemove {
    ids: Vec<Uuid>,
}

#[derive(Serialize, ToSchema)]
struct QueueActionFailure {
    id: Uuid,
    error: String,
}

#[derive(Serialize, ToSchema)]
struct QueueActionResult {
    applied: usize,
    failed: Vec<QueueActionFailure>,
}

/// One action on several entries, each with the rules of its single route. Repeated ids
/// count once.
#[utoipa::path(post, path = "/api/v1/queue/actions", tag = "queue",
    request_body = QueueActions,
    responses((status = 200, body = QueueActionResult), (status = 400, body = ApiError)))]
async fn post_queue_actions(
    State(admin): State<Arc<Admin>>,
    Json(body): Json<QueueActions>,
) -> Result<Json<QueueActionResult>, Fail> {
    let action = body.action;
    each_id(body.ids, |id| {
        let admin = Arc::clone(&admin);
        async move {
            match action {
                QueueAction::Retry => post_retry(State(admin), Path(id)).await.map(drop),
                QueueAction::Pause | QueueAction::Resume => {
                    let paused = Paused {
                        paused: matches!(action, QueueAction::Pause),
                    };
                    put_queue_job_paused(State(admin), Path(id), Json(paused))
                        .await
                        .map(drop)
                }
                QueueAction::RemoveQueued => {
                    delete_queue_job(State(admin), Path(id)).await.map(drop)
                }
            }
        }
    })
    .await
}

/// Removes several history entries, like the single route. Admins only.
#[utoipa::path(post, path = "/api/v1/history/remove", tag = "queue",
    request_body = HistoryRemove,
    responses((status = 200, body = QueueActionResult), (status = 400, body = ApiError)))]
async fn post_history_remove(
    State(admin): State<Arc<Admin>>,
    Json(body): Json<HistoryRemove>,
) -> Result<Json<QueueActionResult>, Fail> {
    each_id(body.ids, |id| {
        let admin = Arc::clone(&admin);
        async move { delete_history_job(State(admin), Path(id)).await.map(drop) }
    })
    .await
}

/// Runs `act` on each id once and reports what it refused.
async fn each_id<F: Future<Output = Result<(), Fail>> + Send>(
    ids: Vec<Uuid>,
    act: impl Fn(Uuid) -> F + Send,
) -> Result<Json<QueueActionResult>, Fail> {
    if ids.len() > MAX_BULK {
        return Err(Fail::Bad(format!("at most {MAX_BULK} entries at once")));
    }
    let mut seen = std::collections::HashSet::new();
    let mut result = QueueActionResult {
        applied: 0,
        failed: Vec::new(),
    };
    for id in ids.into_iter().filter(|id| seen.insert(*id)) {
        match act(id).await {
            Ok(()) => result.applied += 1,
            Err(fail) => result.failed.push(QueueActionFailure {
                id,
                error: match fail {
                    Fail::Bad(reason) => reason,
                    Fail::NotFound => "no such entry, or it has moved on".to_owned(),
                    _ => "the server could not do it".to_owned(),
                },
            }),
        }
    }
    Ok(Json(result))
}

#[derive(Serialize, Deserialize, ToSchema)]
struct Paused {
    paused: bool,
}

/// Whether new imports are held.
#[utoipa::path(get, path = "/api/v1/queue/paused", tag = "queue",
    responses((status = 200, body = Paused)))]
async fn get_queue_paused(State(admin): State<Arc<Admin>>) -> Json<Paused> {
    Json(Paused {
        paused: admin.queue.is_paused(),
    })
}

/// Holds or releases the whole queue; imports already running finish.
#[utoipa::path(put, path = "/api/v1/queue/paused", tag = "queue",
    request_body = Paused, responses((status = 200, body = Paused)))]
async fn put_queue_paused(
    State(admin): State<Arc<Admin>>,
    Json(body): Json<Paused>,
) -> Result<Json<Paused>, Fail> {
    admin.queue.set_paused(body.paused).await?;
    Ok(Json(body))
}

/// Holds or releases one queued job; a job already importing finishes.
#[utoipa::path(put, path = "/api/v1/queue/{id}/paused", tag = "queue",
    params(("id" = Uuid, Path)), request_body = Paused,
    responses((status = 204), (status = 404, body = ApiError)))]
async fn put_queue_job_paused(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<Uuid>,
    Json(body): Json<Paused>,
) -> Result<StatusCode, Fail> {
    if admin.queue.pause_jobs(&[JobId(id)], body.paused).await? == 0 {
        return Err(Fail::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(delete, path = "/api/v1/queue/{id}", tag = "queue",
    params(("id" = Uuid, Path)),
    responses((status = 204), (status = 404, body = ApiError)))]
async fn delete_queue_job(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, Fail> {
    if admin.queue.remove_job(JobId(id)).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(Fail::NotFound)
    }
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct Page {
    /// Default 500, at most 10000.
    limit: Option<usize>,
    offset: Option<usize>,
}

impl Page {
    fn apply<T>(&self, items: Vec<T>) -> Vec<T> {
        items
            .into_iter()
            .skip(self.offset.unwrap_or(0))
            .take(self.limit.unwrap_or(DEFAULT_PAGE).min(MAX_PAGE))
            .collect()
    }
}

#[derive(Serialize, Deserialize, ToSchema, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum HistoryStatus {
    Completed,
    Failed,
}

#[derive(Deserialize, IntoParams, Default)]
#[into_params(parameter_in = Query)]
struct HistoryFilter {
    /// Case-insensitive part of the job or file name.
    search: Option<String>,
    status: Option<HistoryStatus>,
    /// Hides old stored failures without deleting them; missing-folder completed jobs still match `status=failed` at any age but return `completed`.
    failed_max_age_ms: Option<u64>,
    /// Hide finished jobs at or before this finish time (Unix milliseconds).
    finished_after_ms: Option<i64>,
}

#[derive(Serialize, ToSchema)]
struct HistoryJob {
    id: Uuid,
    name: String,
    file_name: String,
    category: String,
    status: HistoryStatus,
    fail_message: Option<String>,
    total_bytes: u64,
    download_seconds: i32,
    /// Unix milliseconds.
    created_at: i64,
    /// The job's directory under `/content`, while it exists.
    path: Option<String>,
    /// The external SABnzbd downloaded it (#571); its files are in `storage`.
    forwarded: bool,
    /// The folder with the files of a forwarded job, as this host sees it.
    storage: Option<String>,
}

/// Finished jobs, newest first.
#[utoipa::path(get, path = "/api/v1/history", tag = "history", params(Page, HistoryFilter),
    responses((status = 200, body = [HistoryJob])))]
async fn get_history(
    State(admin): State<Arc<Admin>>,
    Query(page): Query<Page>,
    Query(filter): Query<HistoryFilter>,
) -> Result<Json<Vec<HistoryJob>>, Fail> {
    let query = HistoryQuery {
        search: filter.search.as_deref().filter(|s| !s.is_empty()),
        status: filter.status.map(|s| match s {
            HistoryStatus::Completed => JobStatus::Completed,
            HistoryStatus::Failed => JobStatus::Failed,
        }),
        failed_since: filter.failed_max_age_ms.map(|age| {
            infinidysk_db::now_ms().saturating_sub(i64::try_from(age).unwrap_or(i64::MAX))
        }),
        finished_after: filter.finished_after_ms,
        offset: page.offset.unwrap_or(0),
        limit: Some(page.limit.unwrap_or(DEFAULT_PAGE).min(MAX_PAGE)),
        ..HistoryQuery::default()
    };
    let (rows, _) = admin.queue.db().history_page(&query).await?;
    Ok(Json(
        rows.into_iter()
            .map(|(h, path)| HistoryJob {
                id: h.id.0,
                name: h.job_name,
                file_name: h.file_name,
                category: h.category,
                status: match h.status {
                    JobStatus::Completed => HistoryStatus::Completed,
                    JobStatus::Failed => HistoryStatus::Failed,
                },
                fail_message: h.fail_message,
                total_bytes: h.total_bytes,
                download_seconds: h.download_seconds,
                created_at: h.created_at,
                path,
                forwarded: h.external_id.is_some(),
                storage: h.external_id.as_ref().and(h.storage),
            })
            .collect(),
    ))
}

/// Forgets a finished job; its files stay.
#[utoipa::path(delete, path = "/api/v1/history/{id}", tag = "history",
    params(("id" = Uuid, Path)),
    responses((status = 204), (status = 404, body = ApiError)))]
async fn delete_history_job(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, Fail> {
    if admin.queue.db().delete_history(&[JobId(id)]).await? == 1 {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(Fail::NotFound)
    }
}

/// The NZB a queued job was submitted with.
#[utoipa::path(get, path = "/api/v1/queue/{id}/nzb", tag = "queue",
    params(("id" = Uuid, Path)),
    responses((status = 200, content_type = "application/x-nzb", body = String),
        (status = 404, body = ApiError)))]
async fn get_queue_nzb(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<Uuid>,
) -> Result<Response, Fail> {
    let db = admin.queue.db();
    let job = db.queue().await?.into_iter().find(|j| j.id.0 == id);
    let job = job.ok_or(Fail::NotFound)?;
    files::nzb_download(db, job.nzb_blob, &job.file_name).await
}

/// The NZB a finished job was submitted with.
#[utoipa::path(get, path = "/api/v1/history/{id}/nzb", tag = "history",
    params(("id" = Uuid, Path)),
    responses((status = 200, content_type = "application/x-nzb", body = String),
        (status = 404, body = ApiError)))]
async fn get_history_nzb(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<Uuid>,
) -> Result<Response, Fail> {
    let db = admin.queue.db();
    let job = db.history_entry(JobId(id)).await?.ok_or(Fail::NotFound)?;
    let blob = job.nzb_blob.ok_or(Fail::NotFound)?;
    files::nzb_download(db, blob, &job.file_name).await
}

/// Queues a failed job again from its stored NZB, as a new job.
#[utoipa::path(post, path = "/api/v1/history/{id}/retry", tag = "history",
    params(("id" = Uuid, Path)),
    responses((status = 201, body = Queued), (status = 400, body = ApiError),
        (status = 404, body = ApiError)))]
async fn post_retry(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<Uuid>,
) -> Result<(StatusCode, Json<Queued>), Fail> {
    match admin.queue.retry(JobId(id)).await {
        Ok(id) => Ok((
            StatusCode::CREATED,
            Json(Queued {
                ids: vec![id.0],
                rejected: Vec::new(),
                error: None,
            }),
        )),
        Err(service::Error::NotInHistory) => Err(Fail::NotFound),
        Err(
            error @ (service::Error::Nzb(_) | service::Error::NotFailed | service::Error::NoNzb),
        ) => Err(Fail::Bad(error.to_string())),
        Err(error) => {
            tracing::warn!(reason = %error, "could not retry a failed job");
            Err(Fail::Internal)
        }
    }
}

#[derive(Serialize, Deserialize, ToSchema, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum CheckResult {
    Healthy,
    /// Confirmed damage too large to play through.
    Missing,
    /// Confirmed damage small enough to play through.
    Degraded,
    /// A provider failed, so the check proved nothing.
    Inconclusive,
    /// The articles are there but the container structure is broken.
    Damaged,
}

impl From<HealthResult> for CheckResult {
    fn from(result: HealthResult) -> Self {
        match result {
            HealthResult::Healthy => Self::Healthy,
            HealthResult::Missing => Self::Missing,
            HealthResult::Degraded => Self::Degraded,
            HealthResult::Inconclusive => Self::Inconclusive,
            HealthResult::Damaged => Self::Damaged,
        }
    }
}

impl From<CheckResult> for HealthResult {
    fn from(result: CheckResult) -> Self {
        match result {
            CheckResult::Healthy => Self::Healthy,
            CheckResult::Missing => Self::Missing,
            CheckResult::Degraded => Self::Degraded,
            CheckResult::Inconclusive => Self::Inconclusive,
            CheckResult::Damaged => Self::Damaged,
        }
    }
}

#[derive(Serialize, Deserialize, ToSchema, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum CheckRepair {
    None,
    /// An Arr is searching for a replacement; the file is hidden meanwhile.
    ReplacementRequested,
    /// The replacement arrived and the broken file was deleted.
    Replaced,
    ActionNeeded,
    /// No Arr could replace it, so it was deleted.
    Deleted,
}

impl From<Repair> for CheckRepair {
    fn from(repair: Repair) -> Self {
        match repair {
            Repair::None => Self::None,
            Repair::ReplacementRequested => Self::ReplacementRequested,
            Repair::Replaced => Self::Replaced,
            Repair::ActionNeeded => Self::ActionNeeded,
            Repair::Deleted => Self::Deleted,
        }
    }
}

impl From<CheckRepair> for Repair {
    fn from(repair: CheckRepair) -> Self {
        match repair {
            CheckRepair::None => Self::None,
            CheckRepair::ReplacementRequested => Self::ReplacementRequested,
            CheckRepair::Replaced => Self::Replaced,
            CheckRepair::ActionNeeded => Self::ActionNeeded,
            CheckRepair::Deleted => Self::Deleted,
        }
    }
}

/// Where a file is in the health state machine.
#[derive(Serialize, Deserialize, ToSchema, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum ItemHealth {
    Unchecked,
    Healthy,
    Degraded,
    /// One confirmed miss, awaiting the confirming re-check.
    Suspect,
    Repairing,
    /// An Arr is replacing it; not served.
    Hidden,
    ActionNeeded,
    /// Not media; never checked.
    Ignored,
}

impl From<HealthState> for ItemHealth {
    fn from(state: HealthState) -> Self {
        match state {
            HealthState::Unchecked => Self::Unchecked,
            HealthState::Healthy => Self::Healthy,
            HealthState::Degraded => Self::Degraded,
            HealthState::Suspect => Self::Suspect,
            HealthState::Repairing => Self::Repairing,
            HealthState::Hidden => Self::Hidden,
            HealthState::ActionNeeded => Self::ActionNeeded,
            HealthState::Ignored => Self::Ignored,
        }
    }
}

impl From<ItemHealth> for HealthState {
    fn from(state: ItemHealth) -> Self {
        match state {
            ItemHealth::Unchecked => Self::Unchecked,
            ItemHealth::Healthy => Self::Healthy,
            ItemHealth::Degraded => Self::Degraded,
            ItemHealth::Suspect => Self::Suspect,
            ItemHealth::Repairing => Self::Repairing,
            ItemHealth::Hidden => Self::Hidden,
            ItemHealth::ActionNeeded => Self::ActionNeeded,
            ItemHealth::Ignored => Self::Ignored,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct StateCount {
    state: ItemHealth,
    files: u64,
}

/// What the library-wide health view covers: files per health state, and the direct-play
/// reads, which are streamed and never imported, so no health check reaches them (#519).
#[derive(Serialize, ToSchema)]
pub struct HealthSummary {
    /// Files per health state; states without files are left out.
    states: Vec<StateCount>,
    adhoc: AdhocSummary,
}

/// Direct-play reads and what they did. They have no health check, so their stream is all
/// the summary can report: how much they served, and whether they stalled (#519).
#[derive(Serialize, ToSchema)]
pub struct AdhocSummary {
    /// Reads open now.
    open: u64,
    /// Reads that ended and are still kept for inspection.
    recent: u64,
    /// Bytes these reads served to players.
    served_bytes: u64,
    /// Reads that stalled at least once: a wait for data of a second or more.
    stalled: u64,
    /// Stall time of those reads, summed.
    stall_ms: u64,
    /// The newest reads, newest first; the counts above cover every kept read.
    reads: Vec<SessionView>,
}

/// Direct-play reads listed in the health summary.
const MAX_ADHOC_READS: usize = 20;

/// Files per health state, plus the direct-play reads the state counts cannot see.
#[utoipa::path(get, path = "/api/v1/health/summary", tag = "health",
    responses((status = 200, body = HealthSummary)))]
async fn get_health_summary(State(admin): State<Arc<Admin>>) -> Result<Json<HealthSummary>, Fail> {
    let summary = admin.queue.db().health_summary().await?;
    Ok(Json(HealthSummary {
        states: summary
            .into_iter()
            .map(|(state, files)| StateCount {
                state: state.into(),
                files,
            })
            .collect(),
        adhoc: adhoc_summary(&admin.vfs.sessions().adhoc()),
    }))
}

fn adhoc_summary(reads: &[Arc<Session>]) -> AdhocSummary {
    let now = Instant::now();
    let n = |count: usize| u64::try_from(count).unwrap_or(u64::MAX);
    let open = reads.iter().filter(|s| s.closed_at().is_none()).count();
    let stalled = reads.iter().filter(|s| s.stalls().0 > 0).count();
    let stall: Duration = reads.iter().map(|s| s.stalls().1).sum();
    AdhocSummary {
        open: n(open),
        recent: n(reads.len() - open),
        served_bytes: reads.iter().map(|s| s.served()).sum(),
        stalled: n(stalled),
        stall_ms: u64::try_from(stall.as_millis()).unwrap_or(u64::MAX),
        reads: reads
            .iter()
            .take(MAX_ADHOC_READS)
            .map(|s| session_view(s, now))
            .collect(),
    }
}

#[derive(Serialize, ToSchema)]
pub struct HealthCheckView {
    /// Unix milliseconds.
    created_at: i64,
    item_id: Uuid,
    path: String,
    result: CheckResult,
    repair: CheckRepair,
    message: Option<String>,
}

impl From<HealthCheck> for HealthCheckView {
    fn from(c: HealthCheck) -> Self {
        Self {
            created_at: c.created_at,
            item_id: c.item_id.0,
            path: c.path,
            result: c.result.into(),
            repair: c.repair.into(),
            message: c.message,
        }
    }
}

/// A health check result in the history.
#[derive(Serialize, ToSchema)]
pub struct HealthHistoryEntry {
    #[serde(flatten)]
    check: HealthCheckView,
    /// The checked file is still in the library.
    in_library: bool,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct HealthHistoryFilter {
    /// Case-insensitive part of the checked path.
    search: Option<String>,
    result: Option<CheckResult>,
}

/// Recent health check results, newest first; kept for 30 days.
#[utoipa::path(get, path = "/api/v1/health", tag = "health", params(Page, HealthHistoryFilter),
    responses((status = 200, body = [HealthHistoryEntry])))]
async fn get_health(
    State(admin): State<Arc<Admin>>,
    Query(page): Query<Page>,
    Query(filter): Query<HealthHistoryFilter>,
) -> Result<Json<Vec<HealthHistoryEntry>>, Fail> {
    let offset = page.offset.unwrap_or(0);
    let limit = page.limit.unwrap_or(DEFAULT_PAGE).min(MAX_PAGE);
    let wanted = i64::try_from(offset.saturating_add(limit)).unwrap_or(i64::MAX);
    let filter = HealthFilter {
        search: filter.search.as_deref().filter(|s| !s.is_empty()),
        result: filter.result.map(HealthResult::from),
    };
    let checks = admin.queue.db().health_checks(filter, wanted).await?;
    Ok(Json(
        page.apply(checks)
            .into_iter()
            .map(|(check, in_library)| HealthHistoryEntry {
                check: check.into(),
                in_library,
            })
            .collect(),
    ))
}

/// A file waiting for health work.
#[derive(Serialize, ToSchema)]
pub struct ScheduledCheck {
    item_id: Uuid,
    name: String,
    category: Option<String>,
    state: ItemHealth,
    /// Unix milliseconds; absent when due now.
    due: Option<i64>,
}

/// The next files with health work, most urgent first.
#[utoipa::path(get, path = "/api/v1/health/schedule", tag = "health",
    responses((status = 200, body = [ScheduledCheck])))]
async fn get_health_schedule(
    State(admin): State<Arc<Admin>>,
) -> Result<Json<Vec<ScheduledCheck>>, Fail> {
    let due = admin.health.schedule(10).await?;
    Ok(Json(
        due.into_iter()
            .map(|(item, status)| ScheduledCheck {
                item_id: item.id.0,
                category: files::category(&item.path),
                name: item.name,
                state: status.state.into(),
                due: status
                    .next_check
                    .filter(|_| status.recheck == Recheck::None),
            })
            .collect(),
    ))
}

/// A release health asked an Arr to replace. Until it expires, an NZB fails to import if
/// a single file's first article id matches one of its remembered ids; other article
/// positions are not compared. An NZB matching only its name imports with a full 100%
/// availability check of the files it keeps, never during an inspection.
#[derive(Serialize, ToSchema)]
struct RejectedRelease {
    name: String,
    /// Unix milliseconds.
    rejected_at: i64,
    /// Unix milliseconds.
    expires_at: i64,
}

/// Rejected releases that have not expired, newest first.
#[utoipa::path(get, path = "/api/v1/health/rejected", tag = "health",
    responses((status = 200, body = [RejectedRelease])))]
async fn get_rejected_releases(
    State(admin): State<Arc<Admin>>,
) -> Result<Json<Vec<RejectedRelease>>, Fail> {
    let rows = admin
        .queue
        .db()
        .rejected_releases(infinidysk_db::now_ms())
        .await?;
    Ok(Json(
        rows.into_iter()
            .map(|r| RejectedRelease {
                name: r.name,
                rejected_at: r.rejected_at,
                expires_at: r.expires_at,
            })
            .collect(),
    ))
}

/// Rows per page of files that need action, unless asked otherwise.
const ACTION_NEEDED_PAGE: u32 = 50;
/// The most rows one page lists, and the most ids one request acts on.
const ACTION_NEEDED_MAX: u32 = 1000;

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct ActionNeededQuery {
    /// Default 50, at most 1000.
    limit: Option<u32>,
    offset: Option<u32>,
}

/// A file that automatic repair gave up on.
#[derive(Serialize, ToSchema)]
pub struct ActionNeededFile {
    item_id: Uuid,
    name: String,
    path: String,
    category: Option<String>,
    size_bytes: u64,
    /// Unix milliseconds.
    added: i64,
    /// Why automatic repair gave up: the message of the newest check that moved the file
    /// here. `null` once that check is older than the 30 days history keeps.
    reason: Option<String>,
    /// The newest check, which may be a later routine one.
    latest: Option<HealthCheckView>,
    /// What you last asked for this file from the Health page, when the file came back
    /// after it. `null` when nothing was asked, or the file worked again since.
    requested: Option<UserRequestView>,
}

/// A re-check or replacement asked for from the Health page.
#[derive(Serialize, ToSchema, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UserRequestAction {
    Check,
    Repair,
}

#[derive(Serialize, ToSchema)]
pub struct UserRequestView {
    action: UserRequestAction,
    /// When it was asked, Unix milliseconds.
    at: i64,
}

impl From<UserRequest> for UserRequestView {
    fn from(r: UserRequest) -> Self {
        Self {
            action: match r.action {
                UserAction::Recheck => UserRequestAction::Check,
                UserAction::Replacement => UserRequestAction::Repair,
            },
            at: r.at,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct ActionNeededPage {
    /// Newest first.
    files: Vec<ActionNeededFile>,
    /// Files that need action, across all pages.
    total: u64,
    /// Files still being re-checked or replaced after a request from the Health page. They
    /// are not in `files`; one that needs action again comes back with `requested` set.
    in_progress: u64,
}

/// Files that need action, newest first.
#[utoipa::path(get, path = "/api/v1/health/action-needed", tag = "health",
    params(ActionNeededQuery),
    responses((status = 200, body = ActionNeededPage)))]
async fn get_action_needed(
    State(admin): State<Arc<Admin>>,
    Query(q): Query<ActionNeededQuery>,
) -> Result<Json<ActionNeededPage>, Fail> {
    let limit = q.limit.unwrap_or(ACTION_NEEDED_PAGE).min(ACTION_NEEDED_MAX);
    let offset = q.offset.unwrap_or(0);
    let list = admin
        .queue
        .db()
        .action_needed(i64::from(limit), i64::from(offset))
        .await?;
    Ok(Json(ActionNeededPage {
        files: list
            .files
            .into_iter()
            .map(|f| ActionNeededFile {
                item_id: f.item.id.0,
                category: files::category(&f.item.path),
                size_bytes: f.item.size.unwrap_or(0),
                added: f.item.created_at,
                reason: f.reason,
                latest: f.latest.map(Into::into),
                requested: f.requested.map(Into::into),
                name: f.item.name,
                path: f.item.path,
            })
            .collect(),
        total: list.total,
        in_progress: list.in_progress,
    }))
}

#[derive(Serialize, ToSchema)]
pub struct ActionNeededIds {
    /// Every file that needs action, newest first, in the order of the list.
    pub ids: Vec<Uuid>,
}

/// The ids of every file that needs action, read at once for "Select all".
///
/// One query reads them all. Paging through the list would miss a file when another one
/// leaves the state between two pages.
#[utoipa::path(get, path = "/api/v1/health/action-needed/ids", tag = "health",
    responses((status = 200, body = ActionNeededIds)))]
async fn get_action_needed_ids(
    State(admin): State<Arc<Admin>>,
) -> Result<Json<ActionNeededIds>, Fail> {
    let ids = admin.queue.db().action_needed_ids().await?;
    Ok(Json(ActionNeededIds {
        ids: ids.into_iter().map(|id| id.0).collect(),
    }))
}

/// What to do with files that need action.
#[derive(Deserialize, ToSchema, Clone, Copy, Debug)]
#[serde(rename_all = "snake_case")]
pub enum ActionNeededAction {
    /// Start over: unchecked, with the repair budget reset and a check due soon.
    Check,
    /// Ask the Arr that imported the file for a different release now.
    Repair,
    /// Delete the file from the library.
    Remove,
}

#[derive(Deserialize, ToSchema)]
pub struct ActionNeededRequest {
    action: ActionNeededAction,
    /// The files the user confirmed, 1 to 1000. Each one is acted on only while it still
    /// needs action; the others are skipped and counted.
    pub ids: Vec<Uuid>,
}

/// Why a file was left alone.
#[derive(Serialize, ToSchema, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// It is no longer in the library.
    NotFound,
    /// It no longer needs action.
    LeftState,
}

#[derive(Serialize, ToSchema)]
pub struct Skipped {
    reason: SkipReason,
    files: u64,
}

#[derive(Serialize, ToSchema)]
pub struct ActionNeededResult {
    /// Files the action was applied to; each one's write committed.
    applied: u64,
    /// Files left alone, per reason; reasons without files are left out.
    skipped: Vec<Skipped>,
    /// Files not attempted because a write failed; send them again to retry.
    unfinished: Vec<Uuid>,
    /// Why the request stopped before the end; `null` when every file was attempted.
    error: Option<String>,
}

/// Re-checks, replaces or removes files that need action.
///
/// Files are handled in order, one write each. A file that no longer needs action is not
/// touched. A failed write stops the request: the files done so far stay done, and the
/// rest come back in `unfinished`. A 4xx answer means the request was rejected before any
/// file was touched.
#[utoipa::path(post, path = "/api/v1/health/action-needed", tag = "health",
    request_body = ActionNeededRequest,
    responses((status = 200, body = ActionNeededResult), (status = 400, body = ApiError)))]
async fn post_action_needed(
    State(admin): State<Arc<Admin>>,
    role: Option<axum::Extension<auth::Role>>,
    Json(req): Json<ActionNeededRequest>,
) -> Result<Json<ActionNeededResult>, Fail> {
    // A `user` account re-checks or replaces; deleting from the library is for admins.
    if matches!(req.action, ActionNeededAction::Remove)
        && role.is_some_and(|axum::Extension(r)| r != auth::Role::Admin)
    {
        return Err(Fail::Forbidden);
    }
    if req.ids.is_empty() || req.ids.len() > ACTION_NEEDED_MAX as usize {
        return Err(Fail::Bad(format!("send 1 to {ACTION_NEEDED_MAX} file ids")));
    }
    let mut seen = HashSet::new();
    let ids: Vec<Uuid> = req.ids.into_iter().filter(|id| seen.insert(*id)).collect();
    let db = admin.queue.db();
    let (mut applied, mut gone, mut moved) = (0, 0, 0);
    let mut stopped = None;
    for (n, &id) in ids.iter().enumerate() {
        let item = ItemId(id);
        let done = match req.action {
            ActionNeededAction::Check => admin.health.recheck_action_needed(item).await,
            ActionNeededAction::Repair => admin.health.repair_action_needed(item).await,
            ActionNeededAction::Remove => db
                .delete_item_in_state(item, HealthState::ActionNeeded)
                .await
                .map_err(Into::into),
        };
        match done {
            Ok(Guarded::Applied) => applied += 1,
            Ok(Guarded::NotFound) => gone += 1,
            Ok(Guarded::LeftState) => moved += 1,
            Err(error) => {
                let reason = chain(&error);
                tracing::warn!(action = ?req.action, done = applied, reason = %reason, "stopped acting on files that need action");
                stopped = Some((n, reason));
                break;
            }
        }
    }
    if matches!(req.action, ActionNeededAction::Remove) && applied > 0 {
        tracing::info!(files = applied, "removed files that needed action");
    }
    let skipped = [(SkipReason::LeftState, moved), (SkipReason::NotFound, gone)]
        .into_iter()
        .filter(|&(_, files)| files > 0)
        .map(|(reason, files)| Skipped { reason, files })
        .collect();
    let (unfinished, error) = match stopped {
        Some((n, reason)) => (
            ids[n..].to_vec(),
            Some(format!("a database write failed: {reason}")),
        ),
        None => (Vec::new(), None),
    };
    Ok(Json(ActionNeededResult {
        applied,
        skipped,
        unfinished,
        error,
    }))
}

/// `error` and its causes, outermost first.
fn chain(error: &infinidysk_health::Error) -> String {
    std::iter::successors(Some(error as &dyn std::error::Error), |e| e.source())
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(": ")
}

/// Server-sent events naming what changed: `queue`, `history` or `health`; refetch that
/// list. `resync` means notices were dropped: refetch everything. `live` carries a
/// [`metrics::LiveView`] as JSON every 2 s.
#[utoipa::path(get, path = "/api/v1/events", tag = "events",
    responses((status = 200, content_type = "text/event-stream", body = String)))]
async fn get_events(State(admin): State<Arc<Admin>>) -> impl IntoResponse {
    let state = (
        admin.queue.db().subscribe(),
        admin.metrics.subscribe(),
        admin.cancel.clone(),
    );
    let events = stream::unfold(state, |(mut changes, mut live, cancel)| async move {
        let name = tokio::select! {
            () = cancel.cancelled() => return None,
            changed = live.changed() => {
                changed.ok()?;
                let data = serde_json::to_string(&*live.borrow_and_update()).ok()?;
                let event = Event::default().event("live").data(data);
                return Some((Ok::<_, Infallible>(event), (changes, live, cancel)));
            }
            change = changes.recv() => match change {
                Ok(Change::Queue) => "queue",
                Ok(Change::History) => "history",
                Ok(Change::Health) => "health",
                Err(RecvError::Lagged(_)) => "resync",
                Err(RecvError::Closed) => return None,
            },
        };
        // Browsers drop events with empty data.
        let event = Event::default().event(name).data(name);
        Some((Ok(event), (changes, live, cancel)))
    });
    // nginx-style proxies otherwise hold events back until their buffer fills.
    (
        [("x-accel-buffering", "no")],
        Sse::new(events).keep_alive(KeepAlive::default()),
    )
}

#[derive(Serialize, ToSchema)]
struct Status {
    version: &'static str,
    /// The full commit this build came from, when known.
    commit: Option<&'static str>,
    /// The entry script of the UI this server serves; tabs running another one are stale.
    ui_entry: Option<&'static str>,
    /// Set when a newer release is out.
    update: Option<crate::update::Update>,
    mount: MountStatus,
    /// The segment cache's disk tier; none while it is off.
    disk_cache: Option<DiskCacheStatus>,
    /// Unix milliseconds this process started; changes after a restart.
    started_ms: i64,
    /// Why scheduled backups need a look; absent when they are fine or off.
    backup_warning: Option<String>,
    /// The API browser is served at `/api/v1/docs` (`INFINIDYSK_API_DOCS=true`).
    api_docs: bool,
}

#[derive(Serialize, ToSchema)]
struct MountStatus {
    dir: String,
    /// This process serves the built-in FUSE mount (on in the settings it started with,
    /// and Linux). Off means nothing to warn about.
    enabled: bool,
    mounted: bool,
    /// Why it is not mounted.
    reason: Option<String>,
}

/// Sizes are bytes; counters are since the disk cache started.
#[derive(Default, Serialize, ToSchema)]
struct DiskCacheStatus {
    dir: String,
    /// Why it is enabled but not running; the rest is 0 then.
    reason: Option<String>,
    /// Still indexing files an earlier run left; the sizes grow meanwhile.
    indexing: bool,
    used_bytes: u64,
    segments: u64,
    /// The size limit, lowered so the volume keeps 1 GB free.
    capacity_bytes: u64,
    /// The configured size limit.
    limit_bytes: u64,
    /// Free space on the cache's volume.
    free_bytes: Option<u64>,
    /// Segments not read for this long are deleted.
    max_age_hours: u64,
    hits: u64,
    written_bytes: u64,
    /// Deleted to stay under the size limit or because they were not read in time.
    evicted_bytes: u64,
    /// Segments not cached because the disk fell behind.
    skipped_writes: u64,
    failed_writes: u64,
    /// Segments pinned against eviction, and the bytes they hold.
    pinned_segments: u64,
    pinned_bytes: u64,
    /// Starts and ends of files the edge cache holds, and their bytes (#1379).
    edge_segments: u64,
    edge_bytes: u64,
    /// `performance.edge_cache_gb` in bytes; `0` while it is off.
    edge_limit_bytes: u64,
}

/// What discovery found in each enabled Arr instance: its SAB download clients, whether
/// they are this installation, and the categories they own.
#[utoipa::path(get, path = "/api/v1/arr/status", tag = "arr",
    responses((status = 200, body = arr::ArrStatus)))]
async fn get_arr_status(State(admin): State<Arc<Admin>>) -> Json<arr::ArrStatus> {
    Json(admin.arr.status())
}

/// Checks every enabled Arr instance again now; the results show in the Arr status.
#[utoipa::path(post, path = "/api/v1/arr/discover", tag = "arr",
    responses((status = 202, description = "Discovery started")))]
async fn post_arr_discover(State(admin): State<Arc<Admin>>) -> StatusCode {
    admin.arr.rediscover();
    StatusCode::ACCEPTED
}

#[derive(Serialize, ToSchema)]
struct ArrTest {
    /// The Arr's version when it answered with this key and type.
    version: Option<String>,
    /// Why it did not.
    error: Option<String>,
}

/// Checks that an Arr instance, saved or not, answers with its key and type. A masked
/// key is the saved key of the instance with the same id.
#[utoipa::path(post, path = "/api/v1/arr/test", tag = "arr", request_body = config::ArrInstance,
    responses((status = 200, body = ArrTest), (status = 400, body = ApiError)))]
async fn post_arr_test(
    State(admin): State<Arc<Admin>>,
    Json(mut instance): Json<config::ArrInstance>,
) -> Result<Json<ArrTest>, Fail> {
    let store = admin.config.read().await;
    if let Some(saved) = store
        .settings()
        .arr_instances
        .iter()
        .find(|a| a.id == instance.id)
    {
        instance
            .check_edit(saved)
            .map_err(|error| Fail::Bad(error.to_string()))?;
        instance.api_key.restore(&saved.api_key);
    } else if instance.api_key.0 == config::MASK {
        return Err(Fail::Bad("no saved API key for this instance".to_owned()));
    }
    drop(store);
    if instance.name.trim().is_empty() {
        instance.name = format!("{:?}", instance.profile);
    }
    instance
        .validate()
        .map_err(|error| Fail::Bad(error.to_string()))?;
    let arr = crate::app::to_arr(&instance);
    Ok(Json(
        match infinidysk_arr::version(admin.arr.http(), &arr).await {
            Ok(version) => ArrTest {
                version: (arr.profile != infinidysk_arr::Profile::HolyArrs).then_some(version),
                error: None,
            },
            Err(error) => {
                tracing::warn!(arr = %arr.name, reason = %error, "Arr connection test failed");
                ArrTest {
                    version: None,
                    error: Some(error.to_string()),
                }
            }
        },
    ))
}

#[derive(Deserialize, ToSchema)]
struct ArrDownloadClient {
    /// Where the Arr reaches this server.
    host: String,
    port: u16,
    use_ssl: bool,
    #[serde(default)]
    url_base: String,
    /// One of `sab.categories`.
    category: String,
}

#[derive(Serialize, ToSchema)]
struct ArrDownloadClientAdded {
    /// `false` when the Arr already had a download client for this install.
    created: bool,
    name: String,
}

/// Adds this install to a saved Arr instance as a SABnzbd download client. The Arr tests
/// the connection first; its refusal is the error. Existing clients are left unchanged.
#[utoipa::path(post, path = "/api/v1/arr/{id}/download-client", tag = "arr",
    params(("id" = Uuid, Path, description = "The Arr instance")),
    request_body = ArrDownloadClient,
    responses((status = 200, body = ArrDownloadClientAdded), (status = 400, body = ApiError),
        (status = 404, body = ApiError)))]
async fn post_arr_download_client(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<Uuid>,
    Json(body): Json<ArrDownloadClient>,
) -> Result<Json<ArrDownloadClientAdded>, Fail> {
    let settings = admin.config.read().await.settings().clone();
    let instance = settings
        .arr_instances
        .iter()
        .find(|a| a.id == id)
        .ok_or(Fail::NotFound)?;
    if settings.sab.api_key.0.is_empty() {
        return Err(Fail::Bad("set a SABnzbd API key first".to_owned()));
    }
    let host = body.host.trim();
    if host.is_empty() || host.contains(['/', ' ']) || body.port == 0 {
        return Err(Fail::Bad(
            "give a host name or address without http://, and a port".to_owned(),
        ));
    }
    if !settings.sab.categories.contains(&body.category) {
        return Err(Fail::Bad(format!(
            "there is no download category {:?}",
            body.category
        )));
    }
    let client = infinidysk_arr::NewSabClient {
        host: host.to_owned(),
        port: body.port,
        use_ssl: body.use_ssl,
        url_base: body.url_base.trim().to_owned(),
        api_key: settings.sab.api_key.0.clone(),
        category: body.category,
    };
    let arr = crate::app::to_arr(instance);
    let (name, created) = admin.arr.add_client(&arr, &client).await.map_err(|error| {
        tracing::warn!(arr = %arr.name, reason = %error, "adding the download client failed");
        Fail::Bad(error.to_string())
    })?;
    Ok(Json(ArrDownloadClientAdded { created, name }))
}

#[derive(Deserialize, ToSchema)]
struct ArrQueueRequest {
    /// The Arr instance to clear, as `GET /api/v1/arr/status` lists it.
    instance: Uuid,
}

#[derive(Serialize, ToSchema)]
struct ArrQueueRemoved {
    /// Downloads removed from that Arr's queue.
    removed: usize,
}

/// Removes one Arr's queue entries that it will never import by itself, such as a release
/// it cannot match to a series or a download path it cannot reach. Works whatever
/// `arr.remove_unimportable` says, and removes only: nothing is blocklisted and no search
/// is started.
#[utoipa::path(post, path = "/api/v1/arr/queue/remove-unimportable", tag = "arr",
    request_body = ArrQueueRequest,
    responses((status = 200, body = ArrQueueRemoved), (status = 404, body = ApiError),
        (status = 503, body = ApiError)))]
async fn post_remove_unimportable(
    State(admin): State<Arc<Admin>>,
    Json(body): Json<ArrQueueRequest>,
) -> Result<Json<ArrQueueRemoved>, Fail> {
    match admin.arr.remove_unimportable(body.instance).await {
        Ok(Some(removed)) => Ok(Json(ArrQueueRemoved { removed })),
        Ok(None) => Err(Fail::NotFound),
        Err(error) => {
            tracing::warn!(reason = %error, "reading an Arr queue failed");
            Err(Fail::Unavailable(format!(
                "could not read the Arr queue: {error}"
            )))
        }
    }
}

/// Daily reconciliations held for deleting more than 5 % of an Arr's items.
#[utoipa::path(get, path = "/api/v1/arr/reconcile", tag = "arr",
    responses((status = 200, body = Vec<arr::HeldReconcile>)))]
async fn get_reconcile(State(admin): State<Arc<Admin>>) -> Json<Vec<arr::HeldReconcile>> {
    Json(admin.arr.held().await)
}

#[derive(Serialize, ToSchema)]
struct Reconciled {
    /// Items deleted; reviewed files the Arr has again, or whose item changed, stay.
    deleted: usize,
}

/// Deletes the reviewed files of a held reconciliation that the Arr still lacks.
#[utoipa::path(post, path = "/api/v1/arr/reconcile/{instance}/{at}/confirm", tag = "arr",
    params(("instance" = Uuid, Path), ("at" = i64, Path, description = "`at_ms` of the held run")),
    responses((status = 200, body = Reconciled), (status = 404, body = ApiError),
        (status = 503, body = ApiError)))]
async fn post_reconcile_confirm(
    State(admin): State<Arc<Admin>>,
    Path((instance, at)): Path<(Uuid, i64)>,
) -> Result<Json<Reconciled>, Fail> {
    match admin.arr.confirm_held(instance, at).await {
        Ok(Some(deleted)) => Ok(Json(Reconciled { deleted })),
        Ok(None) => Err(Fail::NotFound),
        Err(error) => Err(Fail::Unavailable(format!(
            "could not check the Arr: {error}"
        ))),
    }
}

/// Forgets a held reconciliation without deleting anything.
#[utoipa::path(delete, path = "/api/v1/arr/reconcile/{instance}/{at}", tag = "arr",
    params(("instance" = Uuid, Path), ("at" = i64, Path, description = "`at_ms` of the held run")),
    responses((status = 204), (status = 500, body = ApiError)))]
async fn delete_reconcile(
    State(admin): State<Arc<Admin>>,
    Path((instance, at)): Path<(Uuid, i64)>,
) -> Result<StatusCode, Fail> {
    admin.arr.drop_held(instance, at).await.map_err(|error| {
        tracing::warn!(reason = %error, "forgetting a held reconciliation failed");
        Fail::Internal
    })?;
    Ok(StatusCode::NO_CONTENT)
}

/// Server version, whether a newer build exists, FUSE mount and disk cache state.
#[utoipa::path(get, path = "/api/v1/status", tag = "status",
    responses((status = 200, body = Status)))]
async fn get_status(State(admin): State<Arc<Admin>>) -> Json<Status> {
    let mount = admin.mount.borrow().clone();
    let cache = admin.live.cache().stats();
    let disk_cache = match (cache.disk, cache.disk_failure) {
        (Some(d), _) => Some(DiskCacheStatus {
            dir: d.dir.display().to_string(),
            reason: None,
            indexing: d.indexing,
            used_bytes: d.bytes,
            segments: d.items,
            capacity_bytes: d.capacity,
            limit_bytes: d.limit,
            free_bytes: d.free,
            max_age_hours: d.max_age.as_secs() / 3600,
            hits: cache.disk_hits,
            written_bytes: d.written,
            evicted_bytes: d.evicted,
            skipped_writes: d.skipped,
            failed_writes: d.failed,
            pinned_segments: d.pinned_items,
            pinned_bytes: d.pinned_bytes,
            edge_segments: d.edge_items,
            edge_bytes: d.edge_bytes,
            edge_limit_bytes: d.edge_limit,
        }),
        (None, Some((dir, reason))) => Some(DiskCacheStatus {
            dir: dir.display().to_string(),
            reason: Some(reason),
            ..DiskCacheStatus::default()
        }),
        (None, None) => None,
    };
    let backup_warning = admin
        .backups
        .warning(
            admin.config.read().await.settings(),
            admin
                .maintenance
                .last_run(config::MaintenanceJob::BackupDatabase)
                .as_ref(),
        )
        .await;
    Json(Status {
        version: crate::update::VERSION,
        commit: crate::update::COMMIT,
        ui_entry: crate::ui::entry(),
        update: admin.updates.get(),
        mount: MountStatus {
            dir: admin.live.mount_dir().to_owned(),
            enabled: admin.live.fuse_enabled(),
            mounted: mount.is_ok(),
            reason: mount.err(),
        },
        disk_cache,
        started_ms: logs::started_ms(),
        backup_warning,
        api_docs: admin.api_docs,
    })
}

/// Stops gracefully and starts again in the same process, to apply settings read only at
/// startup. Open files and running imports are interrupted.
#[utoipa::path(post, path = "/api/v1/restart", tag = "status",
    responses((status = 202, description = "Restarting")))]
async fn post_restart(State(admin): State<Arc<Admin>>) -> StatusCode {
    tracing::info!("restarting to apply settings");
    admin.restart.store(true, Ordering::Relaxed);
    admin.cancel.cancel();
    StatusCode::ACCEPTED
}

#[derive(Serialize, ToSchema)]
struct PerformanceView {
    /// Every preset's values, to show what picking one changes.
    presets: Vec<PresetView>,
    /// Saved settings with overrides applied.
    effective: config::Tuning,
    cache: CacheView,
    /// Requests that skipped a provider because it recently lacked the article.
    missing_hits: u64,
    /// Free bytes on the volume of `dir` (default: the effective disk cache directory).
    free_bytes: Option<u64>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct PerformanceQuery {
    /// Directory to report free space for, before it is saved.
    dir: Option<String>,
}

#[derive(Serialize, ToSchema)]
struct PresetView {
    preset: config::Preset,
    tuning: config::Tuning,
}

/// Counters since start; sizes are bytes.
#[derive(Serialize, ToSchema)]
struct CacheView {
    memory_enabled: bool,
    memory_bytes: u64,
    memory_capacity: u64,
    memory_items: u64,
    memory_hits: u64,
    /// Whether the disk tier is running (enabled and its directory writable).
    disk_enabled: bool,
    disk_bytes: u64,
    disk_capacity: u64,
    disk_items: u64,
    disk_hits: u64,
    /// Segments taken from a fetch another reader already had in flight.
    joined: u64,
    /// Segments fetched from providers.
    misses: u64,
    /// Bytes served without a provider request of their own.
    bytes_served: u64,
}

/// Overlapping edits wait their turn. If a request goes away, only the worker
/// keeps its slot, so a stuck filesystem cannot collect more blocked threads.
#[derive(Default)]
pub(crate) struct SpacePreview {
    serial: tokio::sync::Mutex<()>,
    asking: Arc<AtomicBool>,
}

impl SpacePreview {
    async fn probe(
        &self,
        deadline: tokio::time::Instant,
        call: impl FnOnce() -> Option<u64> + Send + 'static,
    ) -> Option<u64> {
        let turn = tokio::time::timeout_at(deadline, self.serial.lock())
            .await
            .ok()?;
        // Tokio can return a ready lock or reply even after the deadline.
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        let result = bounded(&self.asking, "free-space", deadline, call).await;
        drop(turn);
        let reason = match result {
            Ok(bytes) if tokio::time::Instant::now() < deadline => return bytes,
            Err(ProbeError::Busy) => return None,
            Ok(_) | Err(ProbeError::TimedOut) => "the check timed out".to_owned(),
            Err(ProbeError::Spawn(error)) => format!("could not start the check: {error}"),
            Err(ProbeError::Panicked) => "the check panicked".to_owned(),
        };
        tracing::warn!(%reason, "could not preview free disk space");
        None
    }
}

/// Presets, effective tuning and live cache counters.
#[utoipa::path(get, path = "/api/v1/performance", tag = "settings", params(PerformanceQuery),
    responses((status = 200, body = PerformanceView)))]
async fn get_performance(
    State(admin): State<Arc<Admin>>,
    Query(query): Query<PerformanceQuery>,
) -> Json<PerformanceView> {
    let default_cache_dir = admin.live.default_cache_dir();
    let effective = crate::app::effective_tuning(
        &admin.config.read().await.settings().performance,
        default_cache_dir,
    );
    let dir = query
        .dir
        .unwrap_or_else(|| effective.disk_cache_dir.clone());
    let s = admin.live.cache().stats();
    let missing_hits = admin.client.missing_hits();
    let mount = admin.live.mount_dir();
    let path = std::path::Path::new(&dir);
    let free_bytes = if !path.is_absolute() || (!mount.is_empty() && path.starts_with(mount)) {
        None
    } else {
        // Even a path outside the mount can resolve through FUSE. The same runtime
        // serves the mount, so every lookup, including parent fallback, runs off it.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        admin
            .space_preview
            .probe(deadline, move || {
                infinidysk_stream::free_space(dir.as_ref())
            })
            .await
    };
    let disk = s.disk.as_ref();
    Json(PerformanceView {
        presets: config::Preset::ALL
            .into_iter()
            .map(|preset| PresetView {
                preset,
                tuning: config::Tuning {
                    disk_cache_dir: default_cache_dir.to_owned(),
                    ..preset.tuning()
                },
            })
            .collect(),
        effective,
        cache: CacheView {
            memory_enabled: s.memory_enabled,
            memory_bytes: s.memory_bytes,
            memory_capacity: s.memory_capacity,
            memory_items: s.memory_items,
            memory_hits: s.memory_hits,
            disk_enabled: disk.is_some(),
            disk_bytes: disk.map_or(0, |d| d.bytes),
            disk_capacity: disk.map_or(0, |d| d.capacity),
            disk_items: disk.map_or(0, |d| d.items),
            disk_hits: s.disk_hits,
            joined: s.joined,
            misses: s.misses,
            bytes_served: s.bytes_served,
        },
        missing_hits,
        free_bytes,
    })
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct LogQuery {
    /// Least severe level to include; default `info`.
    level: Option<Level>,
    /// Only events logged for this task (a maintenance job id); the server keeps the
    /// last 1000 per task.
    task: Option<String>,
}

/// Recent log events, oldest first; the server keeps the last 2000.
#[utoipa::path(get, path = "/api/v1/logs", tag = "status", params(LogQuery),
    responses((status = 200, body = [Entry])))]
async fn get_logs(Query(query): Query<LogQuery>) -> Json<Vec<Entry>> {
    Json(logs::LOGS.snapshot(query.level.unwrap_or(Level::Info), query.task.as_deref()))
}

/// Events a trace keeps unless the request says otherwise (a few MB).
pub const TRACE_CAPACITY: usize = 100_000;
const MAX_TRACE_CAPACITY: usize = 1_000_000;
const MAX_TRACE_MINUTES: u32 = 24 * 60;

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum DeliveryView {
    Fuse,
    Webdav,
    Play,
}

#[derive(Serialize, ToSchema)]
struct ReadView {
    id: u64,
    item_id: Uuid,
    path: String,
    delivery: DeliveryView,
    /// Process, pid and uid/gid (FUSE), or user agent and address (`WebDAV`). Best effort.
    client: String,
    /// Unix milliseconds.
    opened_at: i64,
    closed_at: Option<i64>,
    size: u64,
    /// Bytes returned to the reader.
    served: u64,
    position: u64,
    traced: bool,
    /// Player id from a signed `/view` link.
    player: Option<String>,
    /// Stream wait of the first read that returned bytes: from its first pending poll to
    /// its bytes, 0 when they were ready. Excludes FUSE ordering and handle-lock waits
    /// and time before that read; not click-to-play time.
    first_byte_ms: Option<u64>,
    /// Waits for data of at least 1 s, other than for the first byte and the first byte
    /// after a seek.
    stalls: u64,
    stall_ms: u64,
    seeks: u64,
    /// FUSE file handle, once the open replied.
    handle: Option<u64>,
    /// FUSE read requests in the daemon and not answered yet, oldest first.
    pending: Vec<PendingView>,
    /// A finished read that served less than 10 MB or 1 % of the file, whichever is
    /// smaller (a probe). An open read is never short: every playback starts small.
    short: bool,
}

/// A FUSE read request in the daemon, as of the response.
#[derive(Serialize, ToSchema)]
struct PendingView {
    /// FUSE request id, as in trace `request` events.
    request: u64,
    offset: u64,
    size: u32,
    /// Since it reached the daemon.
    age_ms: u64,
    /// `order` (behind earlier reads of the handle), `handle_lock` or `read`.
    stage: &'static str,
    /// Time in `stage`.
    stage_ms: u64,
}

/// Whether a read is shown as a probe: only a closed one can be.
fn read_is_short(closed: bool, size: u64, served: u64) -> bool {
    closed && metrics::short_read(size, served)
}

fn read_view(session: &Session, now: Instant) -> ReadView {
    let (stalls, stalled) = session.stalls();
    let ms = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
    ReadView {
        id: session.id,
        item_id: session.item.0,
        path: session.path.clone(),
        delivery: match session.delivery {
            Delivery::Fuse => DeliveryView::Fuse,
            Delivery::WebDav => DeliveryView::Webdav,
            Delivery::Play => DeliveryView::Play,
        },
        client: session.client.clone(),
        opened_at: unix_ms(session.opened_at),
        closed_at: session.closed_at().map(unix_ms),
        size: session.size,
        served: session.served(),
        position: session.pos(),
        traced: session.trace.is_some(),
        player: session.player.clone(),
        first_byte_ms: session.first_byte().map(ms),
        stalls,
        stall_ms: ms(stalled),
        seeks: session.seeks(),
        handle: session.handle(),
        short: read_is_short(
            session.closed_at().is_some(),
            session.size,
            session.served(),
        ),
        pending: session
            .requests_at(now)
            .into_iter()
            .map(|r| PendingView {
                request: r.request,
                offset: r.offset,
                size: r.size,
                age_ms: ms(r.age),
                stage: r.stage.label(),
                stage_ms: ms(r.stage_age),
            })
            .collect(),
    }
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct ReadsQuery {
    /// Only reads opened through a `/view` link with this player id.
    player: Option<String>,
}

/// Files open through FUSE or `WebDAV` now, oldest first.
#[utoipa::path(get, path = "/api/v1/reads", tag = "tracing", params(ReadsQuery),
    responses((status = 200, body = [ReadView])))]
async fn get_reads(
    State(admin): State<Arc<Admin>>,
    Query(query): Query<ReadsQuery>,
) -> Json<Vec<ReadView>> {
    Json(
        admin
            .vfs
            .sessions()
            .open()
            .iter()
            .filter(|s| query.player.is_none() || s.player == query.player)
            .map(|s| read_view(s, Instant::now()))
            .collect(),
    )
}

#[derive(Serialize, ToSchema)]
struct SessionView {
    #[serde(flatten)]
    read: ReadView,
    /// Stall totals and their causes; present when the read was traced.
    #[schema(value_type = Object)]
    summary: Option<Summary>,
}

/// A live or recent read session, newest first (#193). `player` limits to reads opened
/// through a `/view` link with that player id.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct SessionsQuery {
    player: Option<String>,
}

fn session_view(session: &Session, now: Instant) -> SessionView {
    SessionView {
        read: read_view(session, now),
        summary: session.trace.as_ref().map(|t| t.summary()),
    }
}

/// At most this many sessions are listed.
const MAX_SESSIONS: usize = 500;

/// Live and recent read sessions (open first by recency), newest first (#193).
#[utoipa::path(get, path = "/api/v1/sessions", tag = "sessions", params(SessionsQuery),
    responses((status = 200, body = [SessionView])))]
async fn get_sessions(
    State(admin): State<Arc<Admin>>,
    Query(query): Query<SessionsQuery>,
) -> Json<Vec<SessionView>> {
    let now = Instant::now();
    Json(
        admin
            .vfs
            .sessions()
            .list()
            .iter()
            .filter(|s| query.player.is_none() || s.player == query.player)
            .take(MAX_SESSIONS)
            .map(|s| session_view(s, now))
            .collect(),
    )
}

#[derive(Serialize, ToSchema)]
struct ColdStartView {
    /// The release being prepared.
    title: String,
    /// `inspecting-archive`: the archive set is read before the first byte can be served.
    phase: String,
    /// What the NZB declares for the release, in bytes.
    declared_bytes: u64,
    /// Seconds since the phase began.
    elapsed_secs: u64,
}

/// Direct-play cold starts in progress, longest first: a packed release is inspected before
/// its first byte, which can take over a minute and goes on after a player has given up
/// (#915). Empty when nothing is being prepared.
#[utoipa::path(get, path = "/api/v1/cold-starts", tag = "sessions",
    responses((status = 200, body = [ColdStartView])))]
async fn get_cold_starts(State(admin): State<Arc<Admin>>) -> Json<Vec<ColdStartView>> {
    Json(
        admin
            .play
            .cold_starts()
            .into_iter()
            .map(|c| ColdStartView {
                title: c.title,
                phase: c.phase.to_owned(),
                declared_bytes: c.declared_bytes,
                elapsed_secs: c.elapsed_secs,
            })
            .collect(),
    )
}

/// One viewer on a media server (#792).
#[derive(Serialize, ToSchema)]
struct PlaybackView {
    /// Id of the configured media server.
    server_id: String,
    /// Its display name.
    server: String,
    state: crate::playback::PlayState,
    /// The viewer's account name on the media server.
    user: String,
    /// The player's device name.
    device: String,
    /// Where the viewer is, in milliseconds.
    position_ms: u64,
    /// Length of the item; 0 when the server does not say.
    duration_ms: u64,
    /// The open read session on the same file, when one matches by the end of its path.
    read_session: Option<u64>,
}

/// A media server that could not be asked.
#[derive(Serialize, ToSchema)]
struct PlaybackUnknown {
    server_id: String,
    server: String,
    /// Why, without URL or token.
    reason: String,
}

#[derive(Serialize, ToSchema)]
struct PlaybackReport {
    sessions: Vec<PlaybackView>,
    /// Servers whose sessions are unknown right now.
    unknown: Vec<PlaybackUnknown>,
}

/// Who is watching now, as the configured Plex, Jellyfin and Emby servers report it: user,
/// device, playing or paused, and the viewer's position (#792). Asked on request and reused
/// for 10 seconds; with no media server configured nothing is sent and the lists are empty.
#[utoipa::path(get, path = "/api/v1/playback", tag = "sessions",
    responses((status = 200, body = PlaybackReport)))]
async fn get_playback(State(admin): State<Arc<Admin>>) -> Json<PlaybackReport> {
    let snapshot = admin.notifier.playback().snapshot().await;
    let open = admin.vfs.sessions().open();
    let reads: Vec<(u64, &str)> = open.iter().map(|s| (s.id, s.path.as_str())).collect();
    Json(PlaybackReport {
        sessions: snapshot
            .sessions
            .iter()
            .map(|s| PlaybackView {
                server_id: s.server_id.clone(),
                server: s.server.clone(),
                state: s.playing.state,
                user: s.playing.user.clone(),
                device: s.playing.device.clone(),
                position_ms: s.playing.position_ms,
                duration_ms: s.playing.duration_ms,
                read_session: s
                    .playing
                    .path
                    .as_deref()
                    .and_then(|p| crate::playback::best_read(p, reads.iter().copied())),
            })
            .collect(),
        unknown: snapshot
            .unknown
            .into_iter()
            .map(|u| PlaybackUnknown {
                server_id: u.server_id,
                server: u.server,
                reason: u.reason,
            })
            .collect(),
    })
}

#[derive(Serialize, ToSchema)]
struct SessionDetailView {
    #[serde(flatten)]
    read: ReadView,
    /// Stall totals and their causes; present when the read was traced.
    #[schema(value_type = Object)]
    summary: Option<Summary>,
    /// Trace events dropped because the trace was full; present when traced.
    dropped: Option<u64>,
}

/// One read session: who opened which file through which delivery, how much was served,
/// stalls, seeks and — when the read was traced — the provider attempt summary (#193).
#[utoipa::path(get, path = "/api/v1/sessions/{id}", tag = "sessions",
    params(("id" = u64, Path)),
    responses((status = 200, body = SessionDetailView), (status = 404, body = ApiError)))]
async fn get_session(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<u64>,
) -> Result<Json<SessionDetailView>, Fail> {
    let session = admin.vfs.sessions().find(id).ok_or(Fail::NotFound)?;
    Ok(Json(SessionDetailView {
        read: read_view(&session, Instant::now()),
        summary: session.trace.as_ref().map(|t| t.summary()),
        dropped: session.trace.as_ref().map(|t| t.records().1),
    }))
}

#[derive(Serialize, ToSchema)]
struct TracingView {
    /// Unix milliseconds; absent while tracing is off.
    until: Option<i64>,
    /// Events kept per trace.
    capacity: usize,
}

fn tracing_view(tracing: Option<Tracing>) -> TracingView {
    let now = Instant::now();
    TracingView {
        until: tracing.map(|t| unix_ms(SystemTime::now() + t.until.saturating_duration_since(now))),
        capacity: tracing.map_or(TRACE_CAPACITY, |t| t.capacity),
    }
}

/// Whether new reads are being traced.
#[utoipa::path(get, path = "/api/v1/tracing", tag = "tracing",
    responses((status = 200, body = TracingView)))]
async fn get_tracing(State(admin): State<Arc<Admin>>) -> Json<TracingView> {
    Json(tracing_view(admin.vfs.sessions().tracing()))
}

#[derive(Deserialize, ToSchema)]
struct TracingRequest {
    /// Trace reads opened in the next this many minutes (at most 1440); 0 stops.
    minutes: u32,
    /// Events kept per trace; default 100000, at most 1000000.
    capacity: Option<usize>,
}

/// Starts or stops tracing new reads. Reads already open are not affected.
#[utoipa::path(put, path = "/api/v1/tracing", tag = "tracing", request_body = TracingRequest,
    responses((status = 200, body = TracingView), (status = 400, body = ApiError)))]
async fn put_tracing(
    State(admin): State<Arc<Admin>>,
    Json(request): Json<TracingRequest>,
) -> Result<Json<TracingView>, Fail> {
    if request.minutes > MAX_TRACE_MINUTES {
        return Err(Fail::Bad(format!(
            "minutes must be at most {MAX_TRACE_MINUTES}"
        )));
    }
    let capacity = request.capacity.unwrap_or(TRACE_CAPACITY);
    if !(1000..=MAX_TRACE_CAPACITY).contains(&capacity) {
        return Err(Fail::Bad(format!(
            "capacity must be 1000-{MAX_TRACE_CAPACITY}"
        )));
    }
    let tracing = (request.minutes > 0).then(|| Tracing {
        until: Instant::now() + Duration::from_secs(u64::from(request.minutes) * 60),
        capacity,
    });
    admin.vfs.sessions().set_tracing(tracing);
    Ok(Json(tracing_view(tracing)))
}

#[derive(Serialize, ToSchema)]
struct TraceView {
    #[serde(flatten)]
    read: ReadView,
    /// Stall totals and their causes; see the trace viewer.
    #[schema(value_type = Object)]
    summary: Summary,
}

/// Traced reads, open and the last 20 finished, newest first.
#[utoipa::path(get, path = "/api/v1/traces", tag = "tracing",
    responses((status = 200, body = [TraceView])))]
async fn get_traces(State(admin): State<Arc<Admin>>) -> Json<Vec<TraceView>> {
    Json(
        admin
            .vfs
            .sessions()
            .traced()
            .iter()
            .filter_map(|s| {
                Some(TraceView {
                    summary: s.trace.as_ref()?.summary(),
                    read: read_view(s, Instant::now()),
                })
            })
            .collect(),
    )
}

/// One trace as JSON lines: a header (`read`, `providers` by id, `summary`, `dropped`,
/// `clock`, `limits`, `coverage`), then one event per line in time order.
#[utoipa::path(get, path = "/api/v1/traces/{id}", tag = "tracing",
    params(("id" = u64, Path)),
    responses((status = 200, content_type = "application/x-ndjson", body = String),
        (status = 404, body = ApiError)))]
async fn get_trace(State(admin): State<Arc<Admin>>, Path(id): Path<u64>) -> Result<Response, Fail> {
    let body = trace_body(&admin, id, false).await?;
    Ok(([(header::CONTENT_TYPE, "application/x-ndjson")], body).into_response())
}

/// One trace to share in a bug report: as [`get_trace`], with the server version and
/// tuning in the header, the path cut to its extension, and providers named
/// `provider-N`.
#[utoipa::path(get, path = "/api/v1/traces/{id}/export", tag = "tracing",
    params(("id" = u64, Path)),
    responses((status = 200, content_type = "application/x-ndjson", body = String),
        (status = 404, body = ApiError)))]
async fn export_trace(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<u64>,
) -> Result<Response, Fail> {
    let body = trace_body(&admin, id, true).await?;
    let file = format!("attachment; filename=\"trace-{id}.ndjson\"");
    Ok((
        [
            (header::CONTENT_TYPE, "application/x-ndjson".to_owned()),
            (header::CONTENT_DISPOSITION, file),
        ],
        body,
    )
        .into_response())
}

async fn trace_body(admin: &Admin, id: u64, redact: bool) -> Result<String, Fail> {
    let session = admin.vfs.sessions().get(id).ok_or(Fail::NotFound)?;
    let trace = session.trace.as_ref().ok_or(Fail::NotFound)?;
    let (records, dropped) = trace.records();
    // Taken after the records, so no exported event or pending arrival is past it.
    let exported = Instant::now();
    let exported_unix_ns = infinidysk_core::trace::unix_ns(SystemTime::now());
    let mut read = read_view(&session, exported);
    let mut providers = admin.client.provider_names();
    let mut header = json!({});
    if redact {
        read.path = std::path::Path::new(&read.path).extension().map_or_else(
            || "file".to_owned(),
            |e| format!("file.{}", e.to_string_lossy()),
        );
        read.item_id = Uuid::nil();
        for (i, name) in providers.iter_mut().enumerate() {
            *name = format!("provider-{}", i + 1);
        }
        header["version"] = json!(crate::update::VERSION);
        let default_cache_dir = admin.live.default_cache_dir();
        let mut tuning = crate::app::effective_tuning(
            &admin.config.read().await.settings().performance,
            default_cache_dir,
        );
        // Folder names can carry a user name; whether it is the default is what helps.
        let shown = if tuning.disk_cache_dir == default_cache_dir {
            "<config>/cache"
        } else {
            "<custom>"
        };
        shown.clone_into(&mut tuning.disk_cache_dir);
        header["tuning"] = json!(tuning);
    }
    header["read"] = json!(read);
    header["providers"] = json!(providers);
    let summary = Summary::until(&records, dropped, Some(trace.at_ns(exported)));
    let events = summary.events;
    header["summary"] = json!(summary);
    header["dropped"] = json!(dropped);
    header["clock"] = json!({
        "started_unix_ns": trace.started_unix_ns(),
        "exported_unix_ns": exported_unix_ns,
        "exported_at_ns": trace.at_ns(exported),
        "note": TRACE_CLOCK_NOTE,
    });
    header["limits"] = json!({
        "capacity": trace.capacity(),
        "events": events,
        "dropped": dropped,
        "min_idle_ms": 50,
    });
    header["coverage"] = json!(trace_coverage(&session, dropped));
    let mut body = header.to_string();
    for record in &records {
        body.push('\n');
        body.push_str(&serde_json::to_string(record).map_err(|_| Fail::Internal)?);
    }
    body.push('\n');
    Ok(body)
}

const TRACE_CLOCK_NOTE: &str = "at_ns counts from the trace start on a monotonic clock. Wall \
    time of an event is started_unix_ns + at_ns; the wall clock is read once, so a later \
    clock step does not bend durations. exported_at_ns is the export on the same scale: a \
    pending request's age runs to it.";

/// What this trace cannot show, so a reader does not take a gap for an answer.
fn trace_coverage(session: &Session, dropped: u64) -> Vec<&'static str> {
    let mut notes = Vec::new();
    match session.delivery {
        Delivery::Fuse => {
            notes.push(
                "FUSE requests are timed from their arrival in the daemon. Time in the \
                 kernel before that (its queue, page cache hits, readahead decisions) and \
                 player behaviour are not visible.",
            );
            if session.handle().is_none() {
                notes.push("No open reply was recorded: the open failed, or is still running.");
            }
        }
        Delivery::WebDav | Delivery::Play => {
            notes.push(
                "WebDAV and play reads are not timed per request; only stream events are recorded.",
            );
        }
    }
    if dropped > 0 {
        notes.push(
            "Events between the kept start and the kept end were dropped, marked by a \
             dropped event: request counts, gaps and stage totals cover the kept events \
             only. Time across the dropped part counts as neither a gap nor a stage.",
        );
    }
    if session.closed_at().is_none() {
        notes.push("The read is still open: totals run to the export, not to the end.");
    }
    notes
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn previews_queue_until_the_caller_leaves_but_never_stack_workers() {
        use futures_util::FutureExt as _;

        let preview = SpacePreview::default();
        let by = tokio::time::Instant::now() + Duration::from_secs(5);
        // An already expired request can acquire a free mutex on the first poll.
        let (started, called) = tokio::sync::oneshot::channel();
        let expired = preview.probe(tokio::time::Instant::now(), move || {
            let _ = started.send(());
            Some(0)
        });
        assert_eq!(expired.await, None);
        assert!(tokio::time::timeout_at(by, called).await.unwrap().is_err());

        let (release, held) = std::sync::mpsc::channel();
        let mut first = std::pin::pin!(preview.probe(by, move || {
            held.recv_timeout(Duration::from_secs(5)).ok()
        }));
        assert!(first.as_mut().now_or_never().is_none());
        let mut next = std::pin::pin!(preview.probe(by, || Some(2)));
        assert!(next.as_mut().now_or_never().is_none());
        release.send(1).unwrap();
        assert_eq!(first.await, Some(1));
        assert_eq!(next.await, Some(2));

        let (release, held) = std::sync::mpsc::channel();
        let mut cancelled =
            Box::pin(preview.probe(by, move || held.recv_timeout(Duration::from_secs(5)).ok()));
        assert!(cancelled.as_mut().now_or_never().is_none());
        let mut queued = std::pin::pin!(preview.probe(by, || Some(4)));
        assert!(queued.as_mut().now_or_never().is_none());
        drop(cancelled);
        // The caller released its turn, but the worker is still in the syscall.
        assert_eq!(queued.now_or_never(), Some(None));
        release.send(3).unwrap();
    }

    #[test]
    fn the_provider_test_job_route_is_registered() {
        let routes = format!("{:?}", super::provider_test_job_route());
        assert!(routes.contains("/api/v1/provider-tests/{id}"), "{routes}");
    }

    #[test]
    fn an_open_read_is_never_short() {
        // The same 500 KB of a 2 GB file: a probe once closed, a starting playback while open.
        assert!(!super::read_is_short(false, 2_000_000_000, 500_000));
        assert!(super::read_is_short(true, 2_000_000_000, 500_000));
        assert!(!super::read_is_short(true, 2_000_000_000, 100_000_000));
    }

    use infinidysk_core::{FileMeta, ItemId, NzbFile, Segment, Segments};
    use infinidysk_db::Db;
    use infinidysk_nntp::Client;
    use infinidysk_stream::Budget;
    use infinidysk_vfs::Origin;

    use super::*;

    /// A vfs over a fresh database and no provider: the opens below list their reads but
    /// never ask a provider for a byte.
    async fn vfs() -> Vfs {
        let path = std::env::temp_dir().join(format!("infinidysk-admin-{}.sqlite", ItemId::new()));
        let db = Db::connect(&format!("sqlite:{}", path.display()))
            .await
            .expect("database");
        Vfs::new(
            db,
            Arc::new(Client::new([])),
            Budget::new(1 << 20),
            1 << 20,
            "/mnt/dysk/",
        )
    }

    /// One streamable file: an 8-byte video in a single article.
    fn meta() -> Arc<FileMeta> {
        Arc::new(FileMeta::Nzb(NzbFile {
            segments: Segments {
                items: vec![Segment {
                    id: "adhoc@loopback".to_owned(),
                    size: 8,
                    fallbacks: Vec::new(),
                }],
                sizes_trusted: true,
                ..Segments::default()
            },
            proof: None,
        }))
    }

    fn play_origin() -> Origin {
        Origin {
            delivery: Delivery::Play,
            client: "player".into(),
            player: None,
        }
    }

    /// The health summary reports direct-play reads, which no state count can see, and
    /// keeps counting a read after it ends (#519).
    #[tokio::test]
    async fn the_adhoc_section_reports_open_and_finished_direct_play_reads() {
        let vfs = vfs().await;
        let running = vfs
            .open_adhoc(&meta(), "running.mkv", play_origin(), None, None)
            .expect("open");
        let ended = vfs
            .open_adhoc(&meta(), "ended.mkv", play_origin(), None, None)
            .expect("open");
        drop(ended);

        let summary = adhoc_summary(&vfs.sessions().adhoc());
        assert_eq!((summary.open, summary.recent), (1, 1));
        assert_eq!(summary.served_bytes, 0);
        assert_eq!(summary.stalled, 0);
        let paths: Vec<&str> = summary.reads.iter().map(|r| r.read.path.as_str()).collect();
        assert_eq!(paths, ["/adhoc/ended.mkv", "/adhoc/running.mkv"]);
        drop(running);
    }

    /// The counts cover every kept read; the list is capped, newest first.
    #[tokio::test]
    async fn the_adhoc_section_lists_the_newest_reads_only() {
        let vfs = vfs().await;
        let mut handles = Vec::new();
        for i in 0..MAX_ADHOC_READS + 3 {
            let name = format!("{i}.mkv");
            handles.push(
                vfs.open_adhoc(&meta(), &name, play_origin(), None, None)
                    .expect("open"),
            );
        }

        let summary = adhoc_summary(&vfs.sessions().adhoc());
        assert_eq!(summary.open, u64::try_from(MAX_ADHOC_READS + 3).unwrap());
        assert_eq!(summary.reads.len(), MAX_ADHOC_READS);
        assert_eq!(
            summary.reads[0].read.path,
            format!("/adhoc/{}.mkv", MAX_ADHOC_READS + 2)
        );
        drop(handles);
    }
}
