//! Best-practice recommendations for the settings. [`analyze`] is a pure, read-only
//! function of the current [`Settings`]: it never writes config itself. The UI renders
//! the recommendations and applies one only through the revision-checked
//! `PATCH /api/v1/settings`, so enabling is always a deliberate user click.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use utoipa::ToSchema;

use crate::config::{ImportStrategy, Provider, Settings};

/// How strongly a recommendation asks for attention.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// A best practice that is off or unusual, not a problem.
    Info,
    /// A value likely to cause an incident, such as memory exhaustion.
    Warning,
}

/// One recommendation: a stable rule `id` the UI maps to translated text, the `params`
/// that text interpolates, and the exact `changes` a `PATCH /api/v1/settings` applies.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct Recommendation {
    pub id: &'static str,
    pub severity: Severity,
    pub params: Map<String, Value>,
    pub changes: Map<String, Value>,
}

/// A numeric setting at least this many times its default is a memory/throughput risk.
const TOO_HIGH_FACTOR: f64 = 5.0;
/// Per-provider connections more than this many times the default hold too much article
/// memory at once (connections x pipeline depth articles in flight).
const PROVIDER_CONNECTIONS_FACTOR: u16 = 2;
/// With more total provider connections than this, a missing global cap is worth a note.
const NETWORK_CAP_TOTAL: u32 = 20;

/// Runs every rule over `settings` (pass the masked settings, so `changes` never carry
/// secrets) and returns the recommendations, curated rules first. A default or auto
/// value never produces a recommendation.
#[must_use]
pub fn analyze(settings: &Settings) -> Vec<Recommendation> {
    let mut out = Vec::new();
    provider_connections(settings, &mut out);
    network_cap(settings, &mut out);
    recommended_toggles(settings, &mut out);
    numeric_thresholds(settings, &mut out);
    out
}

/// Per enabled provider: `max_connections` far above the default of 10 holds
/// `connections x pipeline_depth` articles in memory at once.
fn provider_connections(settings: &Settings, out: &mut Vec<Recommendation>) {
    let default = Provider::default().max_connections;
    let threshold = default.saturating_mul(PROVIDER_CONNECTIONS_FACTOR);
    for p in &settings.providers {
        if !p.enabled || p.max_connections <= threshold {
            continue;
        }
        let mut providers = serde_json::to_value(&settings.providers).expect("providers serialize");
        if let Some(list) = providers.as_array_mut()
            && let Some(entry) = list.iter_mut().find(|e| e["id"] == json!(p.id))
        {
            entry["max_connections"] = json!(default);
        }
        out.push(Recommendation {
            id: "provider.max_connections.high",
            severity: Severity::Warning,
            params: Map::from_iter([
                ("name".to_owned(), json!(display_name(p))),
                ("connections".to_owned(), json!(p.max_connections)),
                ("depth".to_owned(), json!(p.pipeline_depth)),
                ("recommended".to_owned(), json!(default)),
            ]),
            changes: Map::from_iter([("providers".to_owned(), providers)]),
        });
    }
}

/// The global connection cap: unset while many connections are configured, or set above
/// what the providers can use at all.
fn network_cap(settings: &Settings, out: &mut Vec<Recommendation>) {
    let total = settings
        .providers
        .iter()
        .filter(|p| p.enabled)
        .map(|p| u32::from(p.max_connections))
        .sum::<u32>();
    if total <= NETWORK_CAP_TOTAL {
        return;
    }
    let (id, severity) = match settings.network.max_connections {
        None => ("network.max_connections.unset", Severity::Info),
        Some(cap) if u32::from(cap) > total => ("network.max_connections.high", Severity::Warning),
        Some(_) => return,
    };
    out.push(Recommendation {
        id,
        severity,
        params: Map::from_iter([
            ("total".to_owned(), json!(total)),
            ("cap".to_owned(), json!(settings.network.max_connections)),
        ]),
        changes: Map::from_iter([("network".to_owned(), json!({ "max_connections": total }))]),
    });
}

/// Toggles that are off by default but recommended for typical installs.
fn recommended_toggles(settings: &Settings, out: &mut Vec<Recommendation>) {
    if !settings.arr.remove_unimportable {
        out.push(Recommendation {
            id: "arr.remove_unimportable.off",
            severity: Severity::Info,
            params: Map::new(),
            changes: Map::from_iter([("arr".to_owned(), json!({ "remove_unimportable": true }))]),
        });
    }
    if !settings.imports.strm_probe && settings.imports.strategy == ImportStrategy::Strm {
        out.push(Recommendation {
            id: "imports.strm_probe.off",
            severity: Severity::Info,
            params: Map::new(),
            changes: Map::from_iter([("imports".to_owned(), json!({ "strm_probe": true }))]),
        });
    }
}

/// Generic pass: every numeric setting with a numeric default that is far above it
/// (more than [`TOO_HIGH_FACTOR`]x) or below it warns and offers the default back.
/// Auto values (`None`), lists and non-numeric fields are not flagged.
fn numeric_thresholds(settings: &Settings, out: &mut Vec<Recommendation>) {
    let current = serde_json::to_value(settings).expect("settings serialize");
    let default = serde_json::to_value(Settings::default()).expect("defaults serialize");
    walk(&current, &default, &mut Vec::new(), out);
}

fn walk(current: &Value, default: &Value, path: &mut Vec<String>, out: &mut Vec<Recommendation>) {
    match (current, default) {
        (Value::Object(now), Value::Object(was)) => {
            for (key, value) in now {
                // Provider lists are arrays; the curated rules cover them.
                if path.is_empty() && key == "providers" {
                    continue;
                }
                path.push(key.clone());
                walk(value, was.get(key).unwrap_or(&Value::Null), path, out);
                path.pop();
            }
        }
        (Value::Number(_), Value::Number(_)) => {
            if current == default {
                return;
            }
            let (Some(now), Some(was)) = (current.as_f64(), default.as_f64()) else {
                return;
            };
            if was <= 0.0 {
                return;
            }
            let (id, severity) = if now > was * TOO_HIGH_FACTOR {
                ("numeric.value_too_high", Severity::Warning)
            } else if now < was {
                ("numeric.value_below_default", Severity::Warning)
            } else {
                return;
            };
            out.push(Recommendation {
                id,
                severity,
                params: Map::from_iter([
                    ("path".to_owned(), json!(path.join("."))),
                    ("value".to_owned(), current.clone()),
                    ("default".to_owned(), default.clone()),
                ]),
                changes: nested_change(path, default.clone()),
            });
        }
        _ => {}
    }
}

/// The `changes` object for a dotted path, like `{"queue": {"concurrency": 2}}`.
fn nested_change(path: &[String], value: Value) -> Map<String, Value> {
    let (last, parents) = path.split_last().expect("a dotted path has a leaf");
    let mut changes = Map::new();
    let mut slot = &mut changes;
    for key in parents.iter().rev() {
        slot = slot
            .entry(key.clone())
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .expect("built as an object above");
    }
    slot.insert(last.clone(), value);
    changes
}

fn display_name(p: &Provider) -> &str {
    if p.name.is_empty() {
        &p.hostname
    } else {
        &p.name
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Network, Queue};
    use uuid::Uuid;

    fn ids(recs: &[Recommendation]) -> Vec<&'static str> {
        recs.iter().map(|r| r.id).collect()
    }

    fn find<'a>(recs: &'a [Recommendation], id: &'static str) -> &'a Recommendation {
        recs.iter().find(|r| r.id == id).expect("rule present")
    }

    #[test]
    fn default_settings_flag_only_the_recommended_but_off_toggle() {
        let recs = analyze(&Settings::default());
        assert_eq!(ids(&recs), ["arr.remove_unimportable.off"]);
        assert_eq!(recs[0].severity, Severity::Info);
        assert_eq!(
            recs[0].changes,
            Map::from_iter([("arr".to_owned(), json!({ "remove_unimportable": true }))])
        );
    }

    #[test]
    fn provider_far_above_default_warns_with_memory_multiplier_and_default_patch() {
        let mut settings = Settings::default();
        settings.providers.push(Provider {
            id: Uuid::now_v7(),
            name: "fast".to_owned(),
            hostname: "news.example.com".to_owned(),
            max_connections: 50,
            pipeline_depth: 8,
            ..Provider::default()
        });
        let recs = analyze(&settings);
        let rec = find(&recs, "provider.max_connections.high");
        assert_eq!(rec.severity, Severity::Warning);
        assert_eq!(rec.params["name"], json!("fast"));
        assert_eq!(rec.params["connections"], json!(50));
        assert_eq!(rec.params["depth"], json!(8));
        assert_eq!(rec.params["recommended"], json!(10));
        let providers = rec.changes["providers"].as_array().expect("providers list");
        assert_eq!(providers[0]["max_connections"], json!(10));
        assert_eq!(providers[0]["id"], json!(settings.providers[0].id));
        // The global cap follows the same total.
        assert!(ids(&recs).contains(&"network.max_connections.unset"));
        // A default-valued provider is not flagged.
        settings.providers[0].max_connections = 10;
        assert!(!ids(&analyze(&settings)).contains(&"provider.max_connections.high"));
    }

    #[test]
    fn numeric_values_far_above_or_below_default_warn_with_the_default_as_change() {
        let settings = Settings {
            queue: Queue {
                concurrency: 1,
                ..Queue::default()
            },
            network: Network {
                download_limit_mb_per_s: Some(600),
                ..Network::default()
            },
            ..Settings::default()
        };
        let recs = analyze(&settings);
        let below = find(&recs, "numeric.value_below_default");
        assert_eq!(below.params["path"], json!("queue.concurrency"));
        assert_eq!(below.params["value"], json!(1));
        assert_eq!(below.params["default"], json!(2));
        assert_eq!(
            below.changes,
            Map::from_iter([("queue".to_owned(), json!({ "concurrency": 2 }))])
        );
        // `download_limit_mb_per_s` is auto (`None`) by default, so a set value is not flagged.
        assert!(!ids(&recs).contains(&"numeric.value_too_high"));

        let settings = Settings {
            maintenance: crate::config::Maintenance {
                unread_days: 1000,
                ..crate::config::Maintenance::default()
            },
            ..Settings::default()
        };
        let recs = analyze(&settings);
        let high = find(&recs, "numeric.value_too_high");
        assert_eq!(high.params["path"], json!("maintenance.unread_days"));
        assert_eq!(high.params["value"], json!(1000));
        assert_eq!(high.params["default"], json!(30));
        assert_eq!(
            high.changes,
            Map::from_iter([("maintenance".to_owned(), json!({ "unread_days": 30 }))])
        );
    }

    #[test]
    fn strm_probe_is_recommended_only_in_strm_mode() {
        let mut settings = Settings::default();
        assert!(!ids(&analyze(&settings)).contains(&"imports.strm_probe.off"));
        settings.imports.strategy = ImportStrategy::Strm;
        let recs = analyze(&settings);
        let rec = find(&recs, "imports.strm_probe.off");
        assert_eq!(
            rec.changes,
            Map::from_iter([("imports".to_owned(), json!({ "strm_probe": true }))])
        );
    }

    #[test]
    fn a_cap_above_the_provider_total_is_flagged() {
        let mut settings = Settings::default();
        settings.providers.push(Provider {
            max_connections: 30,
            ..Provider::default()
        });
        settings.network.max_connections = Some(500);
        let recs = analyze(&settings);
        let rec = find(&recs, "network.max_connections.high");
        assert_eq!(rec.severity, Severity::Warning);
        assert_eq!(
            rec.changes,
            Map::from_iter([("network".to_owned(), json!({ "max_connections": 30 }))])
        );
    }
}
