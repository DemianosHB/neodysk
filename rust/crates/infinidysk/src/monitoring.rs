//! `GET /api/v1/monitoring`: a small, versioned status payload for Home Assistant REST
//! sensors and uptime monitors. Unlike `/api/v1/status`, which belongs to the UI and may
//! change with it, this payload is a contract: `schema_version` is 1, fields are only ever
//! added, never renamed, retyped or removed. It reads state the server already has and
//! holds none of its own.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use serde::Serialize;
use utoipa::ToSchema;

use crate::admin::{Admin, ApiError, Fail};
use crate::provider_status::{ConnectionState, connection_state};

/// The payload's version; raised only for a change that is not additive.
pub const SCHEMA_VERSION: u32 = 1;

const MB: u64 = 1_000_000;

#[derive(Serialize, ToSchema)]
pub struct Monitoring {
    /// Always 1 for this payload. Consumers pin it.
    schema_version: u32,
    /// The product version, such as `2.0.0`.
    version: &'static str,
    /// Seconds since this process started; resets on a restart.
    uptime_seconds: u64,
    /// File reads open right now (players, media servers, downloads of a file).
    active_streams: u64,
    /// Jobs waiting for or in the import queue.
    queue_depth: u64,
    cache: CacheMonitoring,
    /// Every enabled provider.
    providers: Vec<ProviderMonitoring>,
}

/// Sizes are decimal megabytes (1 MB = 1,000,000 bytes), rounded down; all 0 while the
/// disk cache is off.
#[derive(Serialize, ToSchema)]
#[expect(
    clippy::struct_field_names,
    reason = "the field names are the published payload"
)]
pub struct CacheMonitoring {
    /// Disk cache in use, pinned files included.
    used_mb: u64,
    /// Of that, held by pinned files.
    pinned_mb: u64,
    /// What pinned files may hold: `performance.pin_cache_gb`, or the whole disk cache
    /// while that is 0 (no separate limit).
    budget_mb: u64,
}

#[derive(Serialize, ToSchema)]
pub struct ProviderMonitoring {
    /// The provider's name as set in the settings.
    name: String,
    /// Not failing: connected, or idle with nothing that needed a connection yet. False
    /// while connects fail, the login is refused or the circuit breaker paused it.
    healthy: bool,
}

/// A small, stable status payload for monitoring clients (`schema_version` 1; changes are
/// additive only). Authenticated like the rest of the admin API: `X-Api-Key` or
/// `Authorization: Bearer` with the API key.
#[utoipa::path(get, path = "/api/v1/monitoring", tag = "status",
    responses((status = 200, body = Monitoring), (status = 401, body = ApiError)))]
pub async fn get_monitoring(State(admin): State<Arc<Admin>>) -> Result<Json<Monitoring>, Fail> {
    let queue_depth = admin.vfs.db().queue().await?.len() as u64;
    let cache = admin.live.cache().stats();
    let pin_gb = admin
        .config
        .read()
        .await
        .settings()
        .performance
        .effective()
        .pin_cache_gb;
    let cache = match cache.disk {
        Some(disk) => CacheMonitoring {
            used_mb: disk.bytes / MB,
            pinned_mb: disk.pinned_bytes / MB,
            budget_mb: if pin_gb > 0 {
                u64::from(pin_gb) * 1000
            } else {
                disk.capacity / MB
            },
        },
        None => CacheMonitoring {
            used_mb: 0,
            pinned_mb: 0,
            budget_mb: 0,
        },
    };
    let providers = admin
        .client
        .stats()
        .into_iter()
        .map(|p| {
            let (state, _) = connection_state(
                p.paused.as_ref(),
                p.connect_error.as_deref(),
                p.open_for.is_some(),
                p.connected,
            );
            ProviderMonitoring {
                name: p.name,
                healthy: matches!(state, ConnectionState::Connected | ConnectionState::Waiting),
            }
        })
        .collect();
    Ok(Json(Monitoring {
        schema_version: SCHEMA_VERSION,
        version: crate::update::VERSION,
        uptime_seconds: crate::logs::uptime().as_secs(),
        active_streams: admin.vfs.sessions().open().len() as u64,
        queue_depth,
        cache,
        providers,
    }))
}

#[cfg(test)]
mod tests {
    use super::{CacheMonitoring, Monitoring, ProviderMonitoring, SCHEMA_VERSION};

    /// The published shape, provider entries included: consumers pin these names, so a
    /// rename or removal must fail here (an addition updates this and the docs).
    #[test]
    fn the_payload_keeps_its_published_keys_with_providers_listed() {
        let payload = Monitoring {
            schema_version: SCHEMA_VERSION,
            version: "2.0.0",
            uptime_seconds: 1,
            active_streams: 2,
            queue_depth: 3,
            cache: CacheMonitoring {
                used_mb: 4,
                pinned_mb: 5,
                budget_mb: 6,
            },
            providers: vec![
                ProviderMonitoring {
                    name: "A".to_owned(),
                    healthy: true,
                },
                ProviderMonitoring {
                    name: "B".to_owned(),
                    healthy: false,
                },
            ],
        };
        assert_eq!(
            serde_json::to_value(&payload).expect("serialized"),
            serde_json::json!({
                "schema_version": 1,
                "version": "2.0.0",
                "uptime_seconds": 1,
                "active_streams": 2,
                "queue_depth": 3,
                "cache": { "used_mb": 4, "pinned_mb": 5, "budget_mb": 6 },
                "providers": [
                    { "name": "A", "healthy": true },
                    { "name": "B", "healthy": false }
                ]
            })
        );
    }

    /// The JSON example on the wiki page is what consumers copy: it has to carry exactly the
    /// keys the server serializes, so adding a field to one without the other fails here.
    #[test]
    fn the_documented_example_has_the_keys_of_the_payload() {
        fn keys(value: &serde_json::Value, prefix: &str, out: &mut Vec<String>) {
            match value {
                serde_json::Value::Object(map) => {
                    for (name, inner) in map {
                        keys(inner, &format!("{prefix}.{name}"), out);
                    }
                }
                // Every provider entry has the same keys; the first stands for all.
                serde_json::Value::Array(all) => {
                    if let Some(first) = all.first() {
                        keys(first, &format!("{prefix}[]"), out);
                    }
                }
                _ => out.push(prefix.to_owned()),
            }
        }
        let page = include_str!("../../../docs/Monitoring-API.md");
        let example = page
            .split("```json\n")
            .nth(1)
            .and_then(|rest| rest.split("```").next())
            .expect("the page has a json example");
        let documented: serde_json::Value =
            serde_json::from_str(example).expect("the example is valid JSON");
        let real = serde_json::to_value(Monitoring {
            schema_version: SCHEMA_VERSION,
            version: "2.0.0",
            uptime_seconds: 1,
            active_streams: 2,
            queue_depth: 3,
            cache: CacheMonitoring {
                used_mb: 4,
                pinned_mb: 5,
                budget_mb: 6,
            },
            providers: vec![ProviderMonitoring {
                name: "A".to_owned(),
                healthy: true,
            }],
        })
        .expect("serialized");
        let (mut a, mut b) = (Vec::new(), Vec::new());
        keys(&documented, "", &mut a);
        keys(&real, "", &mut b);
        a.sort();
        b.sort();
        assert_eq!(a, b);
    }
}
