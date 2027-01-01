//! Best-practice recommendations for the settings. [`analyze`] is a pure, read-only
//! function of the current [`Settings`] and a few [`Probes`] of live state: it never
//! writes config itself. The UI renders the recommendations and applies one only through
//! the revision-checked `PATCH /api/v1/settings`, so enabling is always a deliberate click.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::config::{AuthMode, Provider, SecurityHeaders, Settings};
use crate::metrics::MemoryBudgetWarning;

/// How strongly a recommendation asks for attention.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// A best practice that is off or unusual, not a problem.
    Info,
    /// A value likely to cause an incident, such as memory exhaustion.
    Warning,
}

/// What the button of a recommendation does, so the UI can name it truthfully.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// Switch a setting on.
    Enable,
    /// Put a setting back to its default.
    Reset,
    /// Set a setting to the value in `params.recommended`.
    Set,
    /// Nothing can be applied in one click; the finding links to the setting instead.
    Open,
}

/// The part of the product a recommendation belongs to; the page groups by it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Area {
    /// First-run checks: is the setup complete.
    Setup,
    Security,
    Providers,
    Performance,
    Other,
}

/// One recommendation: a stable rule `id` the UI maps to translated text, the `params`
/// that text interpolates, and the exact `changes` a `PATCH /api/v1/settings` applies.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct Recommendation {
    pub id: &'static str,
    /// Unique and stable across refetches: the rule id, plus the provider or setting it is
    /// about when one rule reports several findings.
    pub key: String,
    pub severity: Severity,
    pub area: Area,
    pub action: Action,
    /// A first-run check that passes. It stays on the page as a done item, has no
    /// `changes`, and does not count as an open finding.
    pub satisfied: bool,
    /// The settings category (`/settings/<section>`) the finding is about, when there is one.
    pub section: Option<&'static str>,
    pub params: Map<String, Value>,
    pub changes: Map<String, Value>,
    /// What `changes` does to the saved settings, as before and after values.
    pub preview: Vec<Change>,
    /// `changes` that put the current values back, for an undo.
    pub undo: Map<String, Value>,
    /// Applying it restores a default or switches on a recommended toggle, so it is part
    /// of "apply all safe ones". A change that needs the user's judgment is not.
    pub safe: bool,
    /// The user chose to ignore it; it stays listed but does not count as open.
    pub ignored: bool,
}

/// One setting a recommendation would change.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct Change {
    /// Dotted path; a provider's setting reads `providers[<name>].<field>`.
    pub path: String,
    pub before: Value,
    pub after: Value,
}

impl Recommendation {
    fn new(id: &'static str, severity: Severity, area: Area) -> Self {
        Self {
            id,
            key: id.to_owned(),
            severity,
            area,
            action: Action::Open,
            satisfied: false,
            section: None,
            params: Map::new(),
            changes: Map::new(),
            preview: Vec::new(),
            undo: Map::new(),
            safe: false,
            ignored: false,
        }
    }

    fn keyed(mut self, suffix: impl std::fmt::Display) -> Self {
        self.key = format!("{}:{suffix}", self.id);
        self
    }

    fn section(mut self, section: &'static str) -> Self {
        self.section = Some(section);
        self
    }

    fn param(mut self, name: &str, value: Value) -> Self {
        self.params.insert(name.to_owned(), value);
        self
    }

    /// Makes the button apply `changes`.
    fn apply(mut self, action: Action, changes: Map<String, Value>) -> Self {
        self.safe = matches!(action, Action::Enable | Action::Reset);
        self.action = action;
        self.changes = changes;
        self
    }

    /// A change that needs the user's judgment, so "apply all safe ones" skips it.
    fn unsafe_(mut self) -> Self {
        self.safe = false;
        self
    }

    fn done(mut self) -> Self {
        self.satisfied = true;
        self.severity = Severity::Info;
        self.action = Action::Open;
        self.changes = Map::new();
        self.safe = false;
        self
    }
}

/// What the server knows about one provider's connection right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reach {
    Connected,
    /// Nothing has needed a connection yet, so there is nothing to report.
    Unchecked,
    /// The provider cannot connect, or its login was refused; carries the reason.
    Failing(String),
}

/// Live state the analyzer cannot read from the settings. A default value means "not
/// known", and a rule that needs it stays silent.
#[derive(Clone, Debug, Default)]
pub struct Probes {
    pub providers: HashMap<Uuid, Reach>,
    /// The disk cache folder and whether a file can be written there; `None` while the
    /// disk cache is off.
    pub cache: Option<CacheProbe>,
    /// Set when the performance settings need more memory than the host or container has.
    pub memory: Option<MemoryBudgetWarning>,
    /// Bytes used and the cap in bytes, for each provider that has a quota.
    pub usage: HashMap<Uuid, (u64, u64)>,
    /// Keys of the findings the user chose to ignore, and whose snooze has not ended.
    pub ignored: HashSet<String>,
    /// At least one usable per-person addon access token exists (#794).
    pub access_tokens: bool,
    /// The admin signs in with a local password and has no two-factor sign-in (#795).
    pub admin_without_totp: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheProbe {
    pub dir: String,
    pub writable: bool,
}

/// Per-provider connections more than this many times the default hold too much article
/// memory at once (connections x pipeline depth articles in flight).
const PROVIDER_CONNECTIONS_FACTOR: u16 = 2;
/// A pipeline deeper than this many times the default holds many articles per connection.
const PIPELINE_DEPTH_FACTOR: u8 = 2;
/// With more total provider connections than this, a missing global cap is worth a note.
const NETWORK_CAP_TOTAL: u32 = 20;
/// The plain-text NNTP port; the TLS one is [`NNTP_TLS_PORT`].
const NNTP_PLAIN_PORT: u16 = 119;
const NNTP_TLS_PORT: u16 = 563;
/// A provider quota used up to this percent is worth a note: once it is gone, requests
/// go to the other providers until it resets.
const QUOTA_WARN_PERCENT: u64 = 90;

/// Runs every rule over `settings` (pass the masked settings, so `changes` never carry
/// secrets) and the live `probes`, and returns the recommendations: warnings first, then
/// tips, then the checks that pass. A default or auto value never produces a recommendation.
#[must_use]
pub fn analyze(settings: &Settings, probes: &Probes) -> Vec<Recommendation> {
    let mut out = Vec::new();
    first_run(settings, probes, &mut out);
    security(settings, probes, &mut out);
    memory_budget(probes, &mut out);
    provider_connections(settings, &mut out);
    provider_health(settings, probes, &mut out);
    network_cap(settings, &mut out);
    media_servers(settings, &mut out);
    webhooks(settings, &mut out);
    recommended_toggles(settings, &mut out);
    watchlist_rules(settings, &mut out);
    numeric_thresholds(settings, &mut out);
    let current = serde_json::to_value(settings).expect("settings serialize");
    for rec in &mut out {
        rec.ignored = !rec.satisfied && probes.ignored.contains(&rec.key);
        rec.preview = preview(&current, &rec.changes);
        rec.undo = undo(&current, &rec.changes);
    }
    // Stable sort: the rule order above stays inside each group.
    out.sort_by_key(|r| (r.ignored, r.satisfied, r.severity == Severity::Info));
    out
}

/// Whether the local-sign-in bypass reaches Docker bridge networks: no networks pinned, or a
/// pinned range that overlaps `172.16.0.0/12`, where Docker puts the default bridge and the
/// networks Compose creates (or that matches every address). A LAN inside that range gets the
/// finding too: it cannot be told apart from a bridge by its address alone.
fn covers_docker_bridge(pinned: &[String]) -> bool {
    let pool = infinidysk_core::proxy::parse_proxy("172.16.0.0/12").expect("literal CIDR range");
    pinned.is_empty()
        || pinned
            .iter()
            .filter_map(|n| infinidysk_core::proxy::parse_proxy(n))
            .any(|net| net.prefix_len() == 0 || net.contains(&pool) || pool.contains(&net))
}

/// The settings `changes` would alter, with their saved and new values. A list of objects
/// with ids (the providers) is compared entry by entry.
fn preview(current: &Value, changes: &Map<String, Value>) -> Vec<Change> {
    fn walk(now: &Value, change: &Value, path: &str, out: &mut Vec<Change>) {
        match (now, change) {
            (Value::Object(now), Value::Object(change)) => {
                for (key, value) in change {
                    let path = if path.is_empty() {
                        key.clone()
                    } else {
                        format!("{path}.{key}")
                    };
                    walk(now.get(key).unwrap_or(&Value::Null), value, &path, out);
                }
            }
            (Value::Array(now), Value::Array(change)) => {
                for entry in change {
                    let Some(saved) = now.iter().find(|e| e.get("id") == entry.get("id")) else {
                        continue;
                    };
                    let name = [saved["name"].as_str(), saved["hostname"].as_str()]
                        .into_iter()
                        .flatten()
                        .find(|n| !n.is_empty())
                        .unwrap_or_default();
                    walk(saved, entry, &format!("{path}[{name}]"), out);
                }
            }
            (before, after) if before != after => out.push(Change {
                path: path.to_owned(),
                before: before.clone(),
                after: after.clone(),
            }),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(current, &Value::Object(changes.clone()), "", &mut out);
    out
}

/// `changes` with every value the saved settings already hold: applying it puts back what
/// the recommendation replaced.
fn undo(current: &Value, changes: &Map<String, Value>) -> Map<String, Value> {
    changes
        .iter()
        .map(|(key, value)| {
            let now = current.get(key).cloned().unwrap_or(Value::Null);
            let back = match (value, &now) {
                (Value::Object(inner), Value::Object(_)) => Value::Object(undo(&now, inner)),
                _ => now,
            };
            (key.clone(), back)
        })
        .collect()
}

/// The open warnings in `recs` that `seen` does not hold yet, and `seen` brought up to
/// date. The first call (`seen` is `None`) only records what is open, so a restart does
/// not announce every old finding again. A finding that closes and returns is new again.
#[allow(clippy::implicit_hasher)] // The set is this function's own state; the default hasher is the only one used.
pub fn new_warnings<'a>(
    seen: &mut Option<HashSet<String>>,
    recs: &'a [Recommendation],
) -> Vec<&'a Recommendation> {
    let open: Vec<&Recommendation> = recs
        .iter()
        .filter(|r| !r.satisfied && !r.ignored && r.severity == Severity::Warning)
        .collect();
    let fresh = match seen {
        Some(before) => open
            .iter()
            .copied()
            .filter(|r| !before.contains(&r.key))
            .collect(),
        None => Vec::new(),
    };
    *seen = Some(open.iter().map(|r| r.key.clone()).collect());
    fresh
}

fn enabled(settings: &Settings) -> impl Iterator<Item = &Provider> {
    settings.providers.iter().filter(|p| p.enabled)
}

/// The checks of a fresh install: provider, indexer, cache, addon URL, profile. A passing
/// check is reported as `satisfied` so the page can show what is done.
fn first_run(settings: &Settings, probes: &Probes, out: &mut Vec<Recommendation>) {
    let rule = |id, severity, ok: bool, section| {
        let rec = Recommendation::new(id, severity, Area::Setup).section(section);
        if ok { rec.done() } else { rec }
    };

    let has_provider = enabled(settings).any(|p| !p.hostname.trim().is_empty());
    out.push(rule(
        "setup.provider_configured",
        Severity::Warning,
        has_provider,
        "providers",
    ));

    let failing: Vec<(&Provider, &String)> = enabled(settings)
        .filter_map(|p| match probes.providers.get(&p.id) {
            Some(Reach::Failing(reason)) => Some((p, reason)),
            _ => None,
        })
        .collect();
    for (p, reason) in &failing {
        out.push(
            Recommendation::new("setup.provider_reachable", Severity::Warning, Area::Setup)
                .keyed(p.id)
                .section("providers")
                .param("name", json!(display_name(p)))
                .param("error", json!(reason)),
        );
    }
    let connected =
        enabled(settings).any(|p| probes.providers.get(&p.id) == Some(&Reach::Connected));
    if failing.is_empty() && connected {
        out.push(rule(
            "setup.provider_reachable",
            Severity::Warning,
            true,
            "providers",
        ));
    }

    let has_indexer = settings
        .indexers
        .indexers
        .iter()
        .any(|i| i.enabled && !i.url.trim().is_empty());
    // Someone who only uses Arrs needs neither an indexer nor a profile here.
    if has_indexer || !arr_configured(settings) {
        out.push(rule(
            "setup.indexer_configured",
            Severity::Warning,
            has_indexer,
            "indexers",
        ));
    }

    if let Some(cache) = &probes.cache {
        out.push(
            rule(
                "setup.cache_writable",
                Severity::Warning,
                cache.writable,
                "performance",
            )
            .param("dir", json!(cache.dir)),
        );
    }

    let has_profile = !settings.profiles.profiles.is_empty();
    // Addon stream URLs are built from `network.public_url`, else `play.base_url`.
    if has_profile {
        let url_set = !settings.network.public_url.trim().is_empty()
            || !settings.play.base_url.trim().is_empty();
        out.push(rule(
            "setup.addon_url_set",
            Severity::Warning,
            url_set,
            "network",
        ));
    }
    if has_profile || !arr_configured(settings) {
        out.push(rule(
            "setup.profile_chosen",
            Severity::Warning,
            has_profile,
            "profiles",
        ));
    }
}

/// Which way of using the server a checklist step belongs to. One finished way is enough.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UsePath {
    /// Sonarr, Radarr and friends send their downloads here.
    Arr,
    /// The addon and search clients find releases through indexers and a profile.
    Streaming,
}

/// One step of the getting-started list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct ChecklistStep {
    pub id: &'static str,
    pub done: bool,
    /// `None` for a step both ways need.
    pub path: Option<UsePath>,
    /// The settings category (`/settings/<section>`) that completes the step, if one does.
    pub section: Option<&'static str>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct Checklist {
    /// Something has been imported or played: the install is in use and needs no list.
    pub used: bool,
    /// Something was imported: playback alone does not count.
    pub imported: bool,
    pub items: Vec<ChecklistStep>,
}

fn arr_configured(settings: &Settings) -> bool {
    settings.arr_instances.iter().any(|a| a.enabled)
}

/// The getting-started list, built from the first-run checks. `mounted` is `None` when
/// this process serves no built-in mount. Once one way of using the server is complete,
/// the other one's steps are left out.
#[must_use]
pub fn checklist(
    settings: &Settings,
    probes: &Probes,
    mounted: Option<bool>,
    used: bool,
) -> Checklist {
    let mut checks = Vec::new();
    first_run(settings, probes, &mut checks);
    let find = |id: &str| checks.iter().find(|r| r.id == id);
    let done = |id: &str| find(id).is_some_and(|r| r.satisfied);
    let step = |id, done, path, section| ChecklistStep {
        id,
        done,
        path,
        section,
    };
    let common = |id, done| step(id, done, None, Some("providers"));

    let provider = done("setup.provider_configured");
    let failing = checks
        .iter()
        .any(|r| r.id == "setup.provider_reachable" && !r.satisfied);
    let mut items = vec![
        common("setup.provider_configured", provider),
        common("setup.provider_reachable", provider && !failing),
    ];
    if find("setup.cache_writable").is_some_and(|r| !r.satisfied) {
        items.push(step(
            "setup.cache_writable",
            false,
            None,
            Some("performance"),
        ));
    }
    let arr = arr_configured(settings);
    let streaming: Vec<ChecklistStep> = [
        ("setup.indexer_configured", "indexers"),
        ("setup.profile_chosen", "profiles"),
        ("setup.addon_url_set", "network"),
    ]
    .into_iter()
    .filter(|(id, _)| find(id).is_some())
    .map(|(id, section)| step(id, done(id), Some(UsePath::Streaming), Some(section)))
    .collect();
    // The addon URL is only checked once a profile exists.
    // Every check by name: one that is left out for Arr users is still not done.
    let streaming_complete = done("setup.indexer_configured")
        && done("setup.profile_chosen")
        && done("setup.addon_url_set");
    if arr || !streaming_complete {
        // Only the Arrs read the library through the mount.
        if let Some(mounted) = mounted {
            items.push(step("setup.mount", mounted, Some(UsePath::Arr), None));
        }
        items.push(step(
            "setup.arr_connected",
            arr,
            Some(UsePath::Arr),
            Some("arr"),
        ));
    }
    if !arr || streaming_complete {
        items.extend(streaming);
    }
    items.push(step("setup.first_success", used, None, None));
    Checklist {
        used,
        imported: false,
        items,
    }
}

/// Keys, logins and sign-in. An empty key is a warning because anything that can reach the
/// port can use the API it guards.
fn security(settings: &Settings, probes: &Probes, out: &mut Vec<Recommendation>) {
    let backup = &settings.maintenance.backup;
    if backup.remote.kind != crate::config::RemoteKind::Off && backup.passphrase.0.is_empty() {
        // A backup holds provider logins and API keys. Off-site copies leave this machine, so
        // they must not be readable there.
        out.push(
            Recommendation::new(
                "security.backup_remote.unencrypted",
                Severity::Warning,
                Area::Security,
            )
            .section("maintenance"),
        );
    }
    let empty_secret = |id, area_section, secret_empty: bool| {
        secret_empty.then(|| {
            Recommendation::new(id, Severity::Warning, Area::Security).section(area_section)
        })
    };
    out.extend(empty_secret(
        "security.sab_api_key.empty",
        "download-client",
        settings.sab.api_key.0.is_empty(),
    ));
    out.extend(empty_secret(
        "security.auth_api_key.empty",
        "access",
        settings.auth.api_key.0.is_empty(),
    ));
    out.extend(empty_secret(
        "security.webdav_password.empty",
        "webdav",
        settings.webdav.password.0.is_empty(),
    ));
    if settings.auth.mode == AuthMode::Disabled {
        out.push(
            Recommendation::new("security.auth_mode.open", Severity::Warning, Area::Security)
                .section("access")
                .apply(
                    Action::Set,
                    Map::from_iter([("auth".to_owned(), json!({ "mode": AuthMode::Required }))]),
                )
                .param("recommended", json!(AuthMode::Required)),
        );
    }
    if settings.auth.mode == AuthMode::Local && covers_docker_bridge(&settings.auth.local_networks)
    {
        // In Docker the peers come from the bridge network, so every sibling container is
        // admin without signing in (#732). Pinned networks that still take in the default
        // bridge do not fix that.
        out.push(
            Recommendation::new(
                "security.auth_mode.local",
                Severity::Warning,
                Area::Security,
            )
            .section("access")
            .apply(
                Action::Set,
                Map::from_iter([("auth".to_owned(), json!({ "mode": AuthMode::Required }))]),
            )
            .param("recommended", json!(AuthMode::Required)),
        );
    }
    if probes.admin_without_totp
        && (!settings.network.public_url.trim().is_empty() || settings.tls.https_enabled)
    {
        // The interface is meant to be reached from outside the host, and the admin account
        // holds the provider logins and API keys. A second factor is the cheap defence.
        out.push(
            Recommendation::new("security.admin_totp.off", Severity::Warning, Area::Security)
                .section("access"),
        );
    }
    if probes.access_tokens && !settings.addon.require_access_tokens {
        // A profile token is shared by everyone who installed that profile, so it cannot be
        // revoked for one person. Once access tokens exist, turning the profile tokens off
        // closes that way in (#794).
        out.push(
            Recommendation::new(
                "security.addon_profile_tokens.shared",
                Severity::Info,
                Area::Security,
            )
            .section("profiles")
            .apply(
                Action::Enable,
                Map::from_iter([("addon".to_owned(), json!({ "require_access_tokens": true }))]),
            ),
        );
    }
    let oidc = &settings.auth.oidc;
    if oidc.enabled() && !oidc.admin_role.is_empty() && oidc.user_role == oidc.admin_role {
        // The admin match wins, so nobody could ever sign in as a plain user.
        out.push(
            Recommendation::new(
                "security.oidc_user_role.same",
                Severity::Warning,
                Area::Security,
            )
            .section("access"),
        );
    }
    if !settings.auth.local_login && !settings.auth.oidc.enabled() {
        // Accepted by the server, but password sign-in stays on without SSO.
        out.push(
            Recommendation::new("security.local_login.off", Severity::Info, Area::Security)
                .section("access")
                .apply(
                    Action::Enable,
                    Map::from_iter([("auth".to_owned(), json!({ "local_login": true }))]),
                ),
        );
    }
    if settings.network.security_headers == SecurityHeaders::Off {
        // No headers from the server; fine behind a hardened proxy, unsafe without one (#829).
        out.push(
            Recommendation::new("security.headers.off", Severity::Info, Area::Security)
                .section("network")
                .apply(
                    Action::Enable,
                    Map::from_iter([(
                        "network".to_owned(),
                        json!({ "security_headers": "baseline" }),
                    )]),
                ),
        );
    }
    if !settings.auth.ip_block.enabled && settings.auth.mode != AuthMode::Disabled {
        // Without the block list, guessing slowly never ends in a ban (#828).
        out.push(
            Recommendation::new("security.ip_block.off", Severity::Info, Area::Security)
                .section("access")
                .apply(
                    Action::Enable,
                    Map::from_iter([(
                        "auth".to_owned(),
                        json!({ "ip_block": { "enabled": true } }),
                    )]),
                ),
        );
    }
    if !settings.auth.login_alert.enabled && settings.auth.mode != AuthMode::Disabled {
        // Without the alert, a stolen password is only noticed when its owner looks (#830).
        out.push(
            Recommendation::new("security.login_alert.off", Severity::Info, Area::Security)
                .section("access")
                .apply(
                    Action::Enable,
                    Map::from_iter([(
                        "auth".to_owned(),
                        json!({ "login_alert": { "enabled": true } }),
                    )]),
                ),
        );
    }
    if settings.nntp_listener.enabled && settings.nntp_listener.allow_plaintext {
        // The token crosses the network in clear text on a plain connection.
        out.push(
            Recommendation::new(
                "security.nntp_plaintext.on",
                Severity::Warning,
                Area::Security,
            )
            .section("nntp")
            .apply(
                Action::Reset,
                Map::from_iter([(
                    "nntp_listener".to_owned(),
                    json!({ "allow_plaintext": false }),
                )]),
            ),
        );
    }
}

/// The performance settings need more memory than the host or container has: offer the
/// preset that fits, keeping every override the user pinned.
fn memory_budget(probes: &Probes, out: &mut Vec<Recommendation>) {
    let Some(warning) = &probes.memory else {
        return;
    };
    let mut rec = Recommendation::new(
        "performance.memory_budget",
        Severity::Warning,
        Area::Performance,
    )
    .section("performance")
    .param("estimated_mb", json!(warning.estimated_bytes / 1_000_000))
    .param("limit_mb", json!(warning.limit_bytes / 1_000_000))
    .param("container", json!(warning.container_limited));
    if let Some(preset) = warning.recommended_preset {
        rec = rec.param("preset", json!(preset)).apply(
            Action::Set,
            Map::from_iter([("performance".to_owned(), json!({ "preset": preset }))]),
        );
    }
    out.push(rec);
}

/// Per enabled provider: `max_connections` far above the default of 10 holds
/// `connections x pipeline_depth` articles in memory at once.
fn provider_connections(settings: &Settings, out: &mut Vec<Recommendation>) {
    let default = Provider::default().max_connections;
    let threshold = default.saturating_mul(PROVIDER_CONNECTIONS_FACTOR);
    for p in enabled(settings).filter(|p| p.max_connections > threshold) {
        out.push(
            Recommendation::new(
                "provider.max_connections.high",
                Severity::Warning,
                Area::Providers,
            )
            .keyed(p.id)
            .section("providers")
            .apply(
                Action::Reset,
                provider_change(settings, p.id, "max_connections", json!(default)),
            )
            .param("name", json!(display_name(p)))
            .param("connections", json!(p.max_connections))
            .param("depth", json!(p.pipeline_depth))
            .param("recommended", json!(default)),
        );
    }
}

/// Provider settings the generic numeric walk cannot reach (it skips lists): TLS off,
/// a very deep pipeline, and how the providers back each other up.
fn provider_health(settings: &Settings, probes: &Probes, out: &mut Vec<Recommendation>) {
    let default_depth = Provider::default().pipeline_depth;
    for p in enabled(settings) {
        if !p.tls {
            let mut changes = provider_change(settings, p.id, "tls", json!(true));
            if p.port == NNTP_PLAIN_PORT {
                // The plain port speaks no TLS; the usual TLS port goes with it.
                changes = provider_change_many(
                    settings,
                    p.id,
                    &[("tls", json!(true)), ("port", json!(NNTP_TLS_PORT))],
                );
            }
            out.push(
                Recommendation::new("provider.tls.off", Severity::Warning, Area::Providers)
                    .keyed(p.id)
                    .section("providers")
                    .apply(Action::Enable, changes)
                    // A server that speaks no TLS on 563 would stop connecting.
                    .unsafe_()
                    .param("name", json!(display_name(p))),
            );
        }
        if p.pipeline_depth > default_depth.saturating_mul(PIPELINE_DEPTH_FACTOR) {
            out.push(
                Recommendation::new(
                    "provider.pipeline_depth.high",
                    Severity::Info,
                    Area::Providers,
                )
                .keyed(p.id)
                .section("providers")
                .apply(
                    Action::Reset,
                    provider_change(settings, p.id, "pipeline_depth", json!(default_depth)),
                )
                .param("name", json!(display_name(p)))
                .param("depth", json!(p.pipeline_depth))
                .param("recommended", json!(default_depth)),
            );
        }
    }

    for p in enabled(settings) {
        let Some(&(used, cap)) = probes.usage.get(&p.id) else {
            continue;
        };
        if cap > 0 && used.saturating_mul(100) >= cap.saturating_mul(QUOTA_WARN_PERCENT) {
            out.push(
                Recommendation::new("provider.quota.low", Severity::Warning, Area::Providers)
                    .keyed(p.id)
                    .section("providers")
                    .param("name", json!(display_name(p)))
                    .param("percent", json!(used.saturating_mul(100) / cap))
                    .param("used_gb", json!(used / 1_000_000_000))
                    .param("cap_gb", json!(cap / 1_000_000_000)),
            );
        }
    }

    let active: Vec<&Provider> = enabled(settings).collect();
    if active.len() == 1 {
        out.push(
            Recommendation::new("providers.no_backup", Severity::Info, Area::Providers)
                .section("providers"),
        );
    } else if active.len() > 1 {
        let backbone = active[0].backbone.as_ref();
        if backbone.is_some() && active.iter().all(|p| p.backbone.as_ref() == backbone) {
            out.push(
                Recommendation::new("providers.same_backbone", Severity::Info, Area::Providers)
                    .section("providers"),
            );
        }
        if active.iter().all(|p| p.priority == active[0].priority) {
            out.push(
                Recommendation::new("providers.same_priority", Severity::Info, Area::Providers)
                    .section("providers"),
            );
        }
    }
}

/// `changes` for the provider list with `fields` of provider `id` replaced. The whole list
/// is sent because a `PATCH` replaces arrays; the revision check keeps it from clobbering.
fn provider_change_many(
    settings: &Settings,
    id: Uuid,
    fields: &[(&str, Value)],
) -> Map<String, Value> {
    let mut providers = serde_json::to_value(&settings.providers).expect("providers serialize");
    if let Some(list) = providers.as_array_mut()
        && let Some(entry) = list.iter_mut().find(|e| e["id"] == json!(id))
    {
        for (name, value) in fields {
            entry[*name] = value.clone();
        }
    }
    Map::from_iter([("providers".to_owned(), providers)])
}

fn provider_change(settings: &Settings, id: Uuid, field: &str, value: Value) -> Map<String, Value> {
    provider_change_many(settings, id, &[(field, value)])
}

/// The global connection cap: unset while many connections are configured, or set above
/// what the providers can use at all. While a provider is itself over the limit the cap
/// waits: applying that fix changes the total this rule would name.
fn network_cap(settings: &Settings, out: &mut Vec<Recommendation>) {
    if out.iter().any(|r| r.id == "provider.max_connections.high") {
        return;
    }
    let total = enabled(settings)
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
    out.push(
        Recommendation::new(id, severity, Area::Performance)
            .section("network")
            .apply(
                Action::Set,
                Map::from_iter([("network".to_owned(), json!({ "max_connections": total }))]),
            )
            .param("total", json!(total))
            .param("cap", json!(settings.network.max_connections))
            .param("recommended", json!(total)),
    );
}

/// A media server entry without a URL or token cannot be scanned, so the import never reaches
/// it. The fix is the user's to make: there is nothing to apply.
fn media_servers(settings: &Settings, out: &mut Vec<Recommendation>) {
    let incomplete = settings
        .notifications
        .media_servers
        .iter()
        .any(|m| m.url.trim().is_empty() || m.token.0.is_empty());
    if incomplete {
        out.push(
            Recommendation::new("media_servers.incomplete", Severity::Warning, Area::Other)
                .section("notifications"),
        );
    }
    // With an Arr, its import webhook names the folder that changed, so a scan of everything
    // is more work than the media server needs (#801).
    let full = settings
        .notifications
        .media_servers
        .iter()
        .any(|m| m.scan_mode == crate::config::ScanMode::Full);
    if full && settings.arr_instances.iter().any(|a| a.enabled) {
        out.push(
            Recommendation::new("media_servers.full_scan", Severity::Info, Area::Other)
                .section("notifications"),
        );
    }
}

/// A webhook that cannot deliver: Telegram needs a chat id, Pushover an application token and a
/// user key, and every format needs a URL. Each shows its own `{format, missing}`; the fix is the
/// user's to make, so there is nothing to apply.
fn webhooks(settings: &Settings, out: &mut Vec<Recommendation>) {
    use crate::config::WebhookFormat;
    for w in settings.notifications.webhooks.iter().filter(|w| w.enabled) {
        let mut missing = Vec::new();
        // The mask is what a switched format is left with when its secret URL was not retyped.
        if w.url.trim().is_empty() || w.url == crate::config::MASK {
            missing.push("URL");
        }
        match w.format {
            WebhookFormat::Telegram
                if w.recipient.trim().is_empty() || w.recipient == crate::config::MASK =>
            {
                missing.push("chat id");
            }
            WebhookFormat::Pushover => {
                if w.secret
                    .as_ref()
                    .is_none_or(|s| s.0.is_empty() || s.0 == crate::config::MASK)
                {
                    missing.push("application token");
                }
                if w.recipient.trim().is_empty() || w.recipient == crate::config::MASK {
                    missing.push("user key");
                }
            }
            _ => {}
        }
        if !missing.is_empty() {
            let format = serde_json::to_value(w.format)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default();
            let name = if w.name.is_empty() { &w.id } else { &w.name };
            out.push(
                Recommendation::new(
                    "notifications.webhook_incomplete",
                    Severity::Warning,
                    Area::Other,
                )
                .section("notifications")
                .param("name", json!(name))
                .param("format", json!(format))
                .param("missing", json!(missing.join(", "))),
            );
        }
    }
}

/// Toggles that are off by default but recommended for typical installs.
fn recommended_toggles(settings: &Settings, out: &mut Vec<Recommendation>) {
    if !settings.arr.remove_unimportable {
        out.push(
            Recommendation::new("arr.remove_unimportable.off", Severity::Info, Area::Other)
                .section("arr")
                .apply(
                    Action::Enable,
                    Map::from_iter([("arr".to_owned(), json!({ "remove_unimportable": true }))]),
                ),
        );
    }
    if !settings.imports.strm_probe && settings.imports.strategy.writes_strm() {
        out.push(
            Recommendation::new("imports.strm_probe.off", Severity::Info, Area::Other)
                .section("imports")
                .apply(
                    Action::Enable,
                    Map::from_iter([("imports".to_owned(), json!({ "strm_probe": true }))]),
                ),
        );
    }
    if !settings.search.merge_identical_releases {
        out.push(
            Recommendation::new(
                "search.merge_identical_releases.off",
                Severity::Info,
                Area::Other,
            )
            .section("search")
            .apply(
                Action::Enable,
                Map::from_iter([(
                    "search".to_owned(),
                    json!({ "merge_identical_releases": true }),
                )]),
            ),
        );
    }
}

/// A watchlist that prepares titles does nothing while preflight is off (#800).
fn watchlist_rules(settings: &Settings, out: &mut Vec<Recommendation>) {
    let waiting = settings
        .watchlists
        .iter()
        .any(|w| w.enabled && w.action == crate::config::WatchlistAction::Preflight);
    if waiting && settings.preflight.mode() == "off" {
        out.push(
            Recommendation::new("watchlists.preflight.off", Severity::Warning, Area::Other)
                .section("preflight")
                .apply(
                    Action::Set,
                    Map::from_iter([("preflight".to_owned(), json!({ "mode": "standard" }))]),
                ),
        );
    }
    // A user mapped to a profile that is gone: the request would fail every run (#909).
    if settings.watchlists.iter().any(|w| {
        w.enabled
            && w.seerr_user_profiles.iter().any(|m| {
                !settings
                    .profiles
                    .profiles
                    .iter()
                    .any(|p| p.token == m.profile_token)
            })
    }) {
        out.push(Recommendation::new(
            "watchlists.user_profile.missing",
            Severity::Warning,
            Area::Other,
        ));
    }
    // A source that declines on its own tells requesters "no" without an admin looking at
    // each request, and neodysk cannot undo a decline (#907).
    if settings
        .watchlists
        .iter()
        .any(|w| w.enabled && w.decline_given_up)
    {
        out.push(Recommendation::new(
            "watchlists.decline_given_up.on",
            Severity::Info,
            Area::Other,
        ));
    }
    // A 4K profile that is the normal profile gives a 4K request the same search, so a
    // normal copy could be queued for it (#906).
    if settings.watchlists.iter().any(|w| {
        w.enabled && !w.profile_token_4k.is_empty() && w.profile_token_4k == w.profile_token
    }) {
        out.push(Recommendation::new(
            "watchlists.profile_4k.same",
            Severity::Warning,
            Area::Other,
        ));
    }
}

/// A numeric setting with a range that makes sense. Anything outside it gets a finding
/// that offers the default back; a setting that is not listed gets none.
struct Limit {
    /// Dotted path in the settings JSON.
    path: &'static str,
    min: Option<f64>,
    max: Option<f64>,
}

const fn limit(path: &'static str, min: Option<f64>, max: Option<f64>) -> Limit {
    Limit { path, min, max }
}

/// The curated numeric table. Each default lies inside its range (a test checks it).
const LIMITS: &[Limit] = &[
    // Work running at once: more than this starves playback or hammers the providers.
    limit("queue.concurrency", None, Some(10.0)),
    limit("play.maxAttempts", None, Some(30.0)),
    limit("play.maxCandidates", None, Some(10.0)),
    limit("play.totalBudgetSeconds", None, Some(300.0)),
    limit("play.verifySampleCount", None, Some(20.0)),
    // A cap above this is no cap for any real provider total; 0 (unlimited) is inside.
    limit("play.maxConnectionsPerStream", None, Some(100.0)),
    limit("preflight.maxAttempts", None, Some(100.0)),
    // Each parallel check downloads an NZB: more than this burns the indexers' limits.
    limit("preflight.parallelChecks", None, Some(5.0)),
    // A stream list that answers later than this misses the 6 s limit of addon hosts
    // such as AIOStreams once the network and the host's own work are added.
    limit("preflight.streamWaitMs", None, Some(3000.0)),
    limit("preflight.streamDeadlineMs", None, Some(5000.0)),
    limit("watchtower.resolveConcurrency", None, Some(10.0)),
    limit("watchtower.dailyResolveBudget", None, Some(600.0)),
    limit("watchtower.activeSetCap", None, Some(1000.0)),
    limit("health.check_percent", None, Some(50.0)),
    limit("health.import_check_percent", None, Some(50.0)),
    limit("repair.readahead_window_seconds", None, Some(300.0)),
    // Polling the external SABnzbd too often hammers it; too rarely delays the import.
    limit("sab_fallback.poll_interval_s", Some(15.0), Some(120.0)),
    // Too low: players that pause with a full buffer get cut off, one source marks a
    // release dead, a sync loop runs hot, or no backup is kept.
    limit("webdav.idle_timeout_seconds", Some(60.0), None),
    limit("warden.quorum", Some(2.0), None),
    limit("watchtower.syncIntervalSeconds", Some(300.0), None),
    limit("maintenance.backup.keep", Some(1.0), None),
];

fn numeric_thresholds(settings: &Settings, out: &mut Vec<Recommendation>) {
    let current = serde_json::to_value(settings).expect("settings serialize");
    let default = serde_json::to_value(Settings::default()).expect("defaults serialize");
    for limit in LIMITS {
        let pointer = format!("/{}", limit.path.replace('.', "/"));
        let (Some(value), Some(was)) = (current.pointer(&pointer), default.pointer(&pointer))
        else {
            continue;
        };
        let Some(now) = value.as_f64() else {
            continue;
        };
        let id = if limit.max.is_some_and(|max| now > max) {
            "numeric.value_too_high"
        } else if limit.min.is_some_and(|min| now < min) {
            "numeric.value_too_low"
        } else {
            continue;
        };
        let path: Vec<String> = limit.path.split('.').map(str::to_owned).collect();
        let mut rec = Recommendation::new(id, Severity::Warning, Area::Other)
            .keyed(limit.path)
            .apply(Action::Reset, nested_change(&path, was.clone()))
            .param("path", json!(limit.path))
            .param("value", value.clone())
            .param("default", was.clone());
        rec.section = section_of(&path[0]);
        out.push(rec);
    }
}

/// The settings category a top-level config key is edited in.
fn section_of(key: &str) -> Option<&'static str> {
    Some(match key {
        "sab" | "sab_fallback" => "download-client",
        "auth" => "access",
        "webdav" => "webdav",
        "mount" => "mount",
        "performance" => "performance",
        "providers" => "providers",
        "arr" | "arr_instances" => "arr",
        "health" => "health",
        "queue" | "imports" => "imports",
        "library" => "library",
        "network" => "network",
        "repair" => "repair",
        "maintenance" => "maintenance",
        "search" => "search",
        "indexers" => "indexers",
        "profiles" => "profiles",
        "prowlarr" => "prowlarr",
        "preflight" => "preflight",
        "play" => "play",
        "grab" => "grab",
        "warden" => "warden",
        "watchtower" => "watchtower",
        "notifications" => "notifications",
        _ => return None,
    })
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
    use crate::config::ImportStrategy;
    use infinidysk_indexer::models::ConnectionDetails;

    fn ids(recs: &[Recommendation]) -> Vec<&'static str> {
        recs.iter().map(|r| r.id).collect()
    }

    fn find<'a>(recs: &'a [Recommendation], id: &'static str) -> &'a Recommendation {
        recs.iter().find(|r| r.id == id).expect("rule present")
    }

    fn has(recs: &[Recommendation], id: &'static str) -> bool {
        recs.iter().any(|r| r.id == id)
    }

    fn open(recs: &[Recommendation]) -> Vec<&'static str> {
        recs.iter().filter(|r| !r.satisfied).map(|r| r.id).collect()
    }

    fn provider(name: &str, connections: u16) -> Provider {
        Provider {
            id: Uuid::now_v7(),
            name: name.to_owned(),
            hostname: format!("{name}.example.com"),
            max_connections: connections,
            ..Provider::default()
        }
    }

    /// Settings with every first-run check and key in place, so one rule shows alone.
    fn complete() -> Settings {
        let mut s = Settings::default();
        s.providers.push(provider("a", 10));
        s.providers.push(Provider {
            priority: 1,
            backbone: None,
            ..provider("b", 10)
        });
        for p in &mut s.providers {
            p.tls = true;
        }
        s.indexers.indexers.push(ConnectionDetails {
            name: "idx".to_owned(),
            url: "https://idx.example.com".to_owned(),
            enabled: true,
            ..ConnectionDetails::default()
        });
        s.profiles
            .profiles
            .push(infinidysk_search::profile::Profile::default());
        s.network.public_url = "https://nd.example.com".to_owned();
        s.sab.api_key.0 = "k".to_owned();
        s.auth.api_key.0 = "k".to_owned();
        s.webdav.password.0 = "p".to_owned();
        s.arr.remove_unimportable = true;
        s
    }

    fn arr_only() -> Settings {
        let mut s = Settings::default();
        s.providers.push(provider("a", 10));
        s.arr_instances = vec![crate::config::ArrInstance {
            id: Uuid::now_v7(),
            name: "arr".to_owned(),
            profile: crate::config::ArrProfile::Sonarr,
            url: "http://arr.example.com".to_owned(),
            api_key: crate::config::Secret("k".to_owned()),
            enabled: true,
        }];
        s
    }

    fn steps(list: &Checklist) -> Vec<(&str, bool, Option<UsePath>)> {
        list.items.iter().map(|i| (i.id, i.done, i.path)).collect()
    }

    #[test]
    fn an_empty_install_lists_both_ways_of_using_it() {
        let list = checklist(&Settings::default(), &Probes::default(), None, false);
        assert!(!list.used);
        assert_eq!(
            steps(&list),
            [
                ("setup.provider_configured", false, None),
                ("setup.provider_reachable", false, None),
                ("setup.arr_connected", false, Some(UsePath::Arr)),
                ("setup.indexer_configured", false, Some(UsePath::Streaming)),
                ("setup.profile_chosen", false, Some(UsePath::Streaming)),
                ("setup.first_success", false, None),
            ]
        );
    }

    #[test]
    fn an_arr_only_install_completes_the_list_without_indexer_or_profile() {
        let s = arr_only();
        let probes = Probes {
            providers: s
                .providers
                .iter()
                .map(|p| (p.id, Reach::Connected))
                .collect(),
            ..Probes::default()
        };
        let list = checklist(&s, &probes, Some(false), true);
        assert!(list.used);
        assert_eq!(
            steps(&list),
            [
                ("setup.provider_configured", true, None),
                ("setup.provider_reachable", true, None),
                ("setup.mount", false, Some(UsePath::Arr)),
                ("setup.arr_connected", true, Some(UsePath::Arr)),
                ("setup.first_success", true, None),
            ]
        );
        let recs = analyze(&s, &probes);
        assert!(!has(&recs, "setup.indexer_configured"));
        assert!(!has(&recs, "setup.profile_chosen"));
    }

    #[test]
    fn a_streaming_path_without_an_indexer_is_not_complete_beside_an_arr() {
        let mut s = complete();
        s.arr_instances = arr_only().arr_instances;
        s.indexers.indexers.clear();
        let list = checklist(&s, &Probes::default(), None, false);
        assert!(
            !list
                .items
                .iter()
                .any(|i| i.path == Some(UsePath::Streaming)),
            "{:?}",
            steps(&list)
        );
    }

    #[test]
    fn a_complete_streaming_path_asks_for_no_mount() {
        let list = checklist(&complete(), &Probes::default(), Some(false), false);
        assert!(
            !list.items.iter().any(|i| i.id == "setup.mount"),
            "{:?}",
            steps(&list)
        );
    }

    #[test]
    fn a_streaming_only_install_completes_the_list_without_an_arr() {
        let s = complete();
        let list = checklist(&s, &Probes::default(), None, false);
        assert_eq!(
            steps(&list),
            [
                ("setup.provider_configured", true, None),
                ("setup.provider_reachable", true, None),
                ("setup.indexer_configured", true, Some(UsePath::Streaming)),
                ("setup.profile_chosen", true, Some(UsePath::Streaming)),
                ("setup.addon_url_set", true, Some(UsePath::Streaming)),
                ("setup.first_success", false, None),
            ]
        );
    }

    #[test]
    fn an_unreachable_provider_leaves_the_reachable_step_open() {
        let s = arr_only();
        let probes = Probes {
            providers: s
                .providers
                .iter()
                .map(|p| (p.id, Reach::Failing("refused".to_owned())))
                .collect(),
            ..Probes::default()
        };
        let list = checklist(&s, &probes, None, false);
        assert_eq!(steps(&list)[1], ("setup.provider_reachable", false, None));
    }

    #[test]
    fn a_fresh_install_reports_the_missing_first_run_pieces_as_warnings() {
        let recs = analyze(&Settings::default(), &Probes::default());
        for id in [
            "setup.provider_configured",
            "setup.indexer_configured",
            "setup.profile_chosen",
        ] {
            let rec = find(&recs, id);
            assert_eq!(rec.severity, Severity::Warning, "{id}");
            assert!(!rec.satisfied, "{id}");
            assert!(rec.changes.is_empty(), "{id}");
        }
        // Without a profile there is no addon URL to check; without a probe, nothing live.
        assert!(!has(&recs, "setup.addon_url_set"));
        assert!(!has(&recs, "setup.provider_reachable"));
        assert!(!has(&recs, "setup.cache_writable"));
        assert!(has(&recs, "arr.remove_unimportable.off"));
    }

    #[test]
    fn a_complete_setup_reports_every_first_run_check_as_satisfied_info() {
        let s = complete();
        let probes = Probes {
            providers: s
                .providers
                .iter()
                .map(|p| (p.id, Reach::Connected))
                .collect(),
            cache: Some(CacheProbe {
                dir: "/config/cache".to_owned(),
                writable: true,
            }),
            ..Probes::default()
        };
        let recs = analyze(&s, &probes);
        assert!(open(&recs).is_empty(), "{:?}", open(&recs));
        let done: Vec<_> = recs.iter().filter(|r| r.satisfied).collect();
        assert_eq!(
            ids_of(&done),
            [
                "setup.provider_configured",
                "setup.provider_reachable",
                "setup.indexer_configured",
                "setup.cache_writable",
                "setup.addon_url_set",
                "setup.profile_chosen",
            ]
        );
        assert!(
            done.iter()
                .all(|r| r.severity == Severity::Info && r.changes.is_empty())
        );
    }

    fn ids_of(recs: &[&Recommendation]) -> Vec<&'static str> {
        recs.iter().map(|r| r.id).collect()
    }

    #[test]
    fn an_unreachable_provider_is_one_finding_per_provider_with_the_reason() {
        let s = complete();
        let probes = Probes {
            providers: HashMap::from([
                (
                    s.providers[0].id,
                    Reach::Failing("login refused".to_owned()),
                ),
                (s.providers[1].id, Reach::Connected),
            ]),
            ..Probes::default()
        };
        let recs = analyze(&s, &probes);
        let failing: Vec<_> = recs
            .iter()
            .filter(|r| r.id == "setup.provider_reachable")
            .collect();
        assert_eq!(failing.len(), 1);
        assert!(!failing[0].satisfied);
        assert_eq!(failing[0].severity, Severity::Warning);
        assert_eq!(failing[0].params["error"], json!("login refused"));
        assert_eq!(
            failing[0].key,
            format!("setup.provider_reachable:{}", s.providers[0].id)
        );
        // A provider nothing has connected to yet is not reported either way.
        let probes = Probes {
            providers: s
                .providers
                .iter()
                .map(|p| (p.id, Reach::Unchecked))
                .collect(),
            ..Probes::default()
        };
        assert!(!has(&analyze(&s, &probes), "setup.provider_reachable"));
    }

    #[test]
    fn a_disabled_provider_or_indexer_does_not_satisfy_the_first_run_checks() {
        let mut s = complete();
        for p in &mut s.providers {
            p.enabled = false;
        }
        s.indexers.indexers[0].enabled = false;
        let recs = analyze(&s, &Probes::default());
        assert!(open(&recs).contains(&"setup.provider_configured"));
        assert!(open(&recs).contains(&"setup.indexer_configured"));
        // A disabled provider is not checked for TLS or backups either.
        s.providers[0].tls = false;
        assert!(!has(&analyze(&s, &Probes::default()), "provider.tls.off"));
    }

    #[test]
    fn the_addon_url_is_checked_once_a_profile_exists_and_either_url_counts() {
        let mut s = complete();
        s.network.public_url.clear();
        let rec = analyze(&s, &Probes::default());
        assert!(open(&rec).contains(&"setup.addon_url_set"));
        s.play.base_url = "https://addon.example.com".to_owned();
        let rec = analyze(&s, &Probes::default());
        assert!(find(&rec, "setup.addon_url_set").satisfied);
    }

    #[test]
    fn an_unwritable_cache_folder_warns_and_names_the_folder() {
        let probes = Probes {
            cache: Some(CacheProbe {
                dir: "/nope".to_owned(),
                writable: false,
            }),
            ..Probes::default()
        };
        let recs = analyze(&complete(), &probes);
        let rec = find(&recs, "setup.cache_writable");
        assert!(!rec.satisfied);
        assert_eq!(rec.severity, Severity::Warning);
        assert_eq!(rec.params["dir"], json!("/nope"));
    }

    #[test]
    fn a_media_server_without_url_or_token_is_a_warning_with_a_link() {
        use crate::config::MediaServer;
        let server = |url: &str, token: &str| MediaServer {
            id: "m".to_owned(),
            url: url.to_owned(),
            token: crate::config::Secret(token.to_owned()),
            ..MediaServer::default()
        };
        let mut s = complete();
        assert!(!ids(&analyze(&s, &Probes::default())).contains(&"media_servers.incomplete"));
        for (url, token) in [("", "t"), ("http://plex:32400", ""), ("  ", "t")] {
            s.notifications.media_servers = vec![server(url, token)];
            let recs = analyze(&s, &Probes::default());
            let rec = find(&recs, "media_servers.incomplete");
            assert_eq!(rec.severity, Severity::Warning);
            assert_eq!(rec.section, Some("notifications"));
            assert!(rec.changes.is_empty());
        }
        s.notifications.media_servers = vec![server("http://plex:32400", "t")];
        assert!(!ids(&analyze(&s, &Probes::default())).contains(&"media_servers.incomplete"));
    }

    #[test]
    fn a_webhook_missing_what_its_format_needs_is_a_warning() {
        use crate::config::{Webhook, WebhookFormat};
        let hook = |format, url: &str, secret: Option<&str>, recipient: &str| Webhook {
            id: "w".to_owned(),
            name: "Phone".to_owned(),
            url: url.to_owned(),
            format,
            secret: secret.map(|s| crate::config::Secret(s.to_owned())),
            recipient: recipient.to_owned(),
            ..Webhook::default()
        };
        let missing = |w: Webhook| {
            let mut s = complete();
            s.notifications.webhooks = vec![w];
            let recs = analyze(&s, &Probes::default());
            recs.iter()
                .find(|r| r.id == "notifications.webhook_incomplete")
                .map(|r| (r.severity, r.params["missing"].as_str().unwrap().to_owned()))
        };
        let url = "https://example.test/hook";
        assert_eq!(missing(hook(WebhookFormat::Generic, url, None, "")), None);
        assert_eq!(
            missing(hook(WebhookFormat::Discord, " ", None, "")),
            Some((Severity::Warning, "URL".to_owned()))
        );
        assert_eq!(
            missing(hook(WebhookFormat::Telegram, url, None, "")),
            Some((Severity::Warning, "chat id".to_owned()))
        );
        assert_eq!(
            missing(hook(WebhookFormat::Telegram, url, None, "-100")),
            None
        );
        assert_eq!(
            missing(hook(WebhookFormat::Pushover, url, None, "")),
            Some((Severity::Warning, "application token, user key".to_owned()))
        );
        assert_eq!(
            missing(hook(WebhookFormat::Pushover, url, Some("t"), "u")),
            None
        );
        assert_eq!(
            missing(hook(WebhookFormat::Slack, crate::config::MASK, None, "")),
            Some((Severity::Warning, "URL".to_owned())),
            "a URL that is only the mask cannot deliver"
        );
        assert_eq!(
            missing(hook(
                WebhookFormat::Pushover,
                url,
                Some(crate::config::MASK),
                "u"
            )),
            Some((Severity::Warning, "application token".to_owned())),
            "a token that is only the mask cannot deliver"
        );
        let mut off = hook(WebhookFormat::Telegram, url, None, "");
        off.enabled = false;
        assert_eq!(
            missing(off),
            None,
            "a switched-off webhook is not nagged about"
        );
    }

    #[test]
    fn a_full_scan_with_an_arr_suggests_scanning_only_the_folder() {
        use crate::config::{MediaServer, ScanMode};
        let mut s = complete();
        let full = MediaServer {
            id: "m".to_owned(),
            url: "http://plex:32400".to_owned(),
            token: crate::config::Secret("t".to_owned()),
            ..MediaServer::default()
        };
        s.notifications.media_servers = vec![full.clone()];
        assert!(
            !ids(&analyze(&s, &Probes::default())).contains(&"media_servers.full_scan"),
            "without an Arr there is no folder to name"
        );
        s.arr_instances = vec![crate::config::ArrInstance {
            id: uuid::Uuid::now_v7(),
            name: "tv".to_owned(),
            profile: crate::config::ArrProfile::Sonarr,
            url: "http://sonarr:8989".to_owned(),
            api_key: crate::config::Secret("k".to_owned()),
            enabled: true,
        }];
        let recs = analyze(&s, &Probes::default());
        let rec = find(&recs, "media_servers.full_scan");
        assert_eq!(rec.severity, Severity::Info);
        assert_eq!(rec.section, Some("notifications"));
        assert!(rec.changes.is_empty());
        s.notifications.media_servers = vec![MediaServer {
            scan_mode: ScanMode::Paths,
            ..full
        }];
        assert!(!ids(&analyze(&s, &Probes::default())).contains(&"media_servers.full_scan"));
    }

    #[test]
    fn local_sign_in_bypass_is_flagged_until_its_networks_are_pinned() {
        let mut s = complete();
        assert!(!ids(&analyze(&s, &Probes::default())).contains(&"security.auth_mode.local"));
        s.auth.mode = AuthMode::Local;
        let recs = analyze(&s, &Probes::default());
        let rec = find(&recs, "security.auth_mode.local");
        assert_eq!(rec.severity, Severity::Warning);
        assert_eq!(rec.area, Area::Security);
        assert_eq!(rec.section, Some("access"));
        assert_eq!(
            rec.changes,
            Map::from_iter([("auth".to_owned(), json!({ "mode": "required" }))])
        );
        // Pinning a range that still takes in the Docker bridge keeps the finding.
        for covering in [
            "172.16.0.0/12",
            "0.0.0.0/0",
            "::/0",
            "172.17.0.1",
            "172.18.0.0/16",
            "172.16.0.0/13",
        ] {
            s.auth.local_networks = vec![covering.into()];
            assert!(
                ids(&analyze(&s, &Probes::default())).contains(&"security.auth_mode.local"),
                "{covering}"
            );
        }
        s.auth.local_networks = vec!["192.168.1.0/24".into(), "::1".into()];
        assert!(!ids(&analyze(&s, &Probes::default())).contains(&"security.auth_mode.local"));
    }

    #[test]
    fn empty_keys_and_open_sign_in_are_security_warnings_with_a_link() {
        let mut s = complete();
        s.sab.api_key.0.clear();
        s.auth.api_key.0.clear();
        s.webdav.password.0.clear();
        s.auth.mode = AuthMode::Disabled;
        let recs = analyze(&s, &Probes::default());
        for (id, section) in [
            ("security.sab_api_key.empty", "download-client"),
            ("security.auth_api_key.empty", "access"),
            ("security.webdav_password.empty", "webdav"),
            ("security.auth_mode.open", "access"),
        ] {
            let rec = find(&recs, id);
            assert_eq!(rec.severity, Severity::Warning, "{id}");
            assert_eq!(rec.area, Area::Security, "{id}");
            assert_eq!(rec.section, Some(section), "{id}");
        }
        assert_eq!(
            find(&recs, "security.auth_mode.open").changes,
            Map::from_iter([("auth".to_owned(), json!({ "mode": "required" }))])
        );
        // Complete settings carry none of them.
        assert!(
            !ids(&analyze(&complete(), &Probes::default()))
                .iter()
                .any(|i| i.starts_with("security."))
        );
    }

    #[test]
    fn plain_text_nntp_sign_in_warns_only_while_the_listener_is_on() {
        let mut s = complete();
        s.nntp_listener.allow_plaintext = true;
        assert!(!has(
            &analyze(&s, &Probes::default()),
            "security.nntp_plaintext.on"
        ));
        s.nntp_listener.enabled = true;
        let recs = analyze(&s, &Probes::default());
        let rec = find(&recs, "security.nntp_plaintext.on");
        assert_eq!(rec.severity, Severity::Warning);
        assert_eq!(rec.area, Area::Security);
        assert_eq!(
            rec.changes["nntp_listener"]["allow_plaintext"],
            json!(false)
        );
        s.nntp_listener.allow_plaintext = false;
        assert!(!has(
            &analyze(&s, &Probes::default()),
            "security.nntp_plaintext.on"
        ));
    }

    #[test]
    fn security_headers_off_is_a_tip_that_turns_the_baseline_on() {
        let mut s = complete();
        assert!(
            !analyze(&s, &Probes::default())
                .iter()
                .any(|r| r.id == "security.headers.off")
        );
        s.network.security_headers = SecurityHeaders::Off;
        let recs = analyze(&s, &Probes::default());
        let rec = find(&recs, "security.headers.off");
        assert_eq!(rec.severity, Severity::Info);
        assert_eq!(
            rec.changes,
            Map::from_iter([(
                "network".to_owned(),
                json!({ "security_headers": "baseline" })
            )])
        );
    }

    #[test]
    fn the_address_block_list_off_is_a_tip_that_turns_it_back_on() {
        let mut s = complete();
        assert!(
            !analyze(&s, &Probes::default())
                .iter()
                .any(|r| r.id == "security.ip_block.off")
        );
        s.auth.ip_block.enabled = false;
        let recs = analyze(&s, &Probes::default());
        let rec = find(&recs, "security.ip_block.off");
        assert_eq!(rec.severity, Severity::Info);
        assert_eq!(
            rec.changes,
            Map::from_iter([(
                "auth".to_owned(),
                json!({ "ip_block": { "enabled": true } })
            )])
        );
    }

    #[test]
    fn the_new_device_alert_off_is_a_tip_that_turns_it_back_on() {
        let mut s = complete();
        assert!(
            !analyze(&s, &Probes::default())
                .iter()
                .any(|r| r.id == "security.login_alert.off")
        );
        s.auth.login_alert.enabled = false;
        let recs = analyze(&s, &Probes::default());
        let rec = find(&recs, "security.login_alert.off");
        assert_eq!(rec.severity, Severity::Info);
        assert_eq!(
            rec.changes,
            Map::from_iter([(
                "auth".to_owned(),
                json!({ "login_alert": { "enabled": true } })
            )])
        );
        s.auth.mode = AuthMode::Disabled;
        assert!(
            !analyze(&s, &Probes::default())
                .iter()
                .any(|r| r.id == "security.login_alert.off"),
            "there is no sign-in to watch"
        );
    }

    #[test]
    fn local_login_off_is_only_a_tip_while_sso_is_not_set_up() {
        let mut s = complete();
        s.auth.local_login = false;
        let recs = analyze(&s, &Probes::default());
        let rec = find(&recs, "security.local_login.off");
        assert_eq!(rec.severity, Severity::Info);
        assert_eq!(
            rec.changes,
            Map::from_iter([("auth".to_owned(), json!({ "local_login": true }))])
        );
    }

    #[test]
    fn profile_tokens_are_a_tip_once_access_tokens_exist_and_still_open_the_addon() {
        let id = "security.addon_profile_tokens.shared";
        let mut s = complete();
        let none = Probes::default();
        let some = Probes {
            access_tokens: true,
            ..Probes::default()
        };
        // No access token yet: nothing to recommend.
        assert!(!analyze(&s, &none).iter().any(|r| r.id == id));
        let recs = analyze(&s, &some);
        let rec = find(&recs, id);
        assert_eq!(rec.severity, Severity::Info);
        assert_eq!(
            rec.changes,
            Map::from_iter([("addon".to_owned(), json!({ "require_access_tokens": true }))])
        );
        // Already required: the tip is gone.
        s.addon.require_access_tokens = true;
        assert!(!analyze(&s, &some).iter().any(|r| r.id == id));
    }

    #[test]
    fn an_off_site_backup_without_a_passphrase_is_flagged() {
        let id = "security.backup_remote.unencrypted";
        let mut s = complete();
        assert!(!analyze(&s, &Probes::default()).iter().any(|r| r.id == id));
        s.maintenance.backup.remote.kind = crate::config::RemoteKind::S3;
        let recs = analyze(&s, &Probes::default());
        let rec = find(&recs, id);
        assert_eq!((rec.severity, rec.satisfied), (Severity::Warning, false));
        s.maintenance.backup.passphrase = crate::config::Secret("long enough".to_owned());
        assert!(!analyze(&s, &Probes::default()).iter().any(|r| r.id == id));
    }

    #[test]
    fn an_admin_without_two_factor_is_flagged_once_the_interface_is_public() {
        let id = "security.admin_totp.off";
        let mut s = complete();
        let none = Probes::default();
        let open = Probes {
            admin_without_totp: true,
            ..Probes::default()
        };
        // `complete()` has a public URL: the warning needs the probe, and not otherwise.
        assert!(!analyze(&s, &none).iter().any(|r| r.id == id));
        let recs = analyze(&s, &open);
        let rec = find(&recs, id);
        assert_eq!((rec.severity, rec.satisfied), (Severity::Warning, false));
        // Neither a public URL nor HTTPS: a LAN-only install is not nagged.
        s.network.public_url.clear();
        assert!(!analyze(&s, &open).iter().any(|r| r.id == id));
        // HTTPS alone is enough.
        s.tls.https_enabled = true;
        assert!(analyze(&s, &open).iter().any(|r| r.id == id));
    }

    #[test]
    fn a_preparing_watchlist_needs_preflight_on() {
        let id = "watchlists.preflight.off";
        let mut s = complete();
        let source = crate::config::WatchlistSource::default();
        assert_eq!(source.action, crate::config::WatchlistAction::Preflight);
        // No watchlist: nothing to say.
        assert!(!analyze(&s, &Probes::default()).iter().any(|r| r.id == id));
        s.watchlists.push(source);
        let recs = analyze(&s, &Probes::default());
        let rec = find(&recs, id);
        assert_eq!(
            (rec.severity, rec.section),
            (Severity::Warning, Some("preflight"))
        );
        assert_eq!(rec.changes["preflight"]["mode"], json!("standard"));
        // Preflight on, or the source paused or queueing: nothing to fix.
        s.preflight.mode = "light".to_owned();
        assert!(!analyze(&s, &Probes::default()).iter().any(|r| r.id == id));
        s.preflight.mode = "off".to_owned();
        s.watchlists[0].enabled = false;
        assert!(!analyze(&s, &Probes::default()).iter().any(|r| r.id == id));
        s.watchlists[0].enabled = true;
        s.watchlists[0].action = crate::config::WatchlistAction::Enqueue;
        assert!(!analyze(&s, &Probes::default()).iter().any(|r| r.id == id));
        // An Overseerr/Jellyseerr source that prepares requests needs it too (#901).
        s.watchlists[0] = crate::config::WatchlistSource {
            kind: crate::config::WatchlistKind::Seerr,
            ..crate::config::WatchlistSource::default()
        };
        assert!(analyze(&s, &Probes::default()).iter().any(|r| r.id == id));
    }

    #[test]
    fn a_user_mapped_to_a_missing_profile_is_a_warning() {
        let id = "watchlists.user_profile.missing";
        let mut s = complete();
        let known = "known".to_owned();
        s.profiles
            .profiles
            .push(infinidysk_search::profile::Profile {
                token: known.clone(),
                ..Default::default()
            });
        let mut source = crate::config::WatchlistSource {
            kind: crate::config::WatchlistKind::Seerr,
            ..crate::config::WatchlistSource::default()
        };
        source.seerr_user_profiles = vec![crate::config::SeerrUserProfile {
            user_id: 3,
            profile_token: known,
        }];
        s.watchlists.push(source);
        assert!(!analyze(&s, &Probes::default()).iter().any(|r| r.id == id));
        s.watchlists[0].seerr_user_profiles[0].profile_token = "gone".to_owned();
        let recs = analyze(&s, &Probes::default());
        assert_eq!(find(&recs, id).severity, Severity::Warning);
        s.watchlists[0].enabled = false;
        assert!(!analyze(&s, &Probes::default()).iter().any(|r| r.id == id));
    }

    #[test]
    fn automatic_declining_is_explained_while_a_source_uses_it() {
        let id = "watchlists.decline_given_up.on";
        let mut s = complete();
        s.watchlists.push(crate::config::WatchlistSource {
            kind: crate::config::WatchlistKind::Seerr,
            ..crate::config::WatchlistSource::default()
        });
        assert!(!analyze(&s, &Probes::default()).iter().any(|r| r.id == id));
        s.watchlists[0].decline_given_up = true;
        let recs = analyze(&s, &Probes::default());
        assert_eq!(find(&recs, id).severity, Severity::Info);
        s.watchlists[0].enabled = false;
        assert!(!analyze(&s, &Probes::default()).iter().any(|r| r.id == id));
    }

    #[test]
    fn a_4k_profile_equal_to_the_normal_one_is_a_warning() {
        let id = "watchlists.profile_4k.same";
        let mut s = complete();
        s.watchlists.push(crate::config::WatchlistSource {
            kind: crate::config::WatchlistKind::Seerr,
            profile_token: "p".to_owned(),
            ..crate::config::WatchlistSource::default()
        });
        // No 4K profile: 4K requests are skipped, nothing to say.
        assert!(!analyze(&s, &Probes::default()).iter().any(|r| r.id == id));
        s.watchlists[0].profile_token_4k = "uhd".to_owned();
        assert!(!analyze(&s, &Probes::default()).iter().any(|r| r.id == id));
        s.watchlists[0].profile_token_4k = "p".to_owned();
        let recs = analyze(&s, &Probes::default());
        assert_eq!(find(&recs, id).severity, Severity::Warning);
        // A paused source is not in use.
        s.watchlists[0].enabled = false;
        assert!(!analyze(&s, &Probes::default()).iter().any(|r| r.id == id));
    }

    #[test]
    fn an_sso_user_role_equal_to_the_admin_role_is_a_warning() {
        let mut s = complete();
        s.auth.oidc.issuer = "https://id.example".to_owned();
        s.auth.oidc.admin_role = "admins".to_owned();
        let id = "security.oidc_user_role.same";
        assert!(!analyze(&s, &Probes::default()).iter().any(|r| r.id == id));
        s.auth.oidc.user_role = "family".to_owned();
        assert!(!analyze(&s, &Probes::default()).iter().any(|r| r.id == id));
        s.auth.oidc.user_role = "admins".to_owned();
        let recs = analyze(&s, &Probes::default());
        let rec = find(&recs, id);
        assert_eq!(rec.severity, Severity::Warning);
        // SSO off: the mapping is not in use.
        s.auth.oidc.issuer.clear();
        assert!(!analyze(&s, &Probes::default()).iter().any(|r| r.id == id));
    }

    #[test]
    fn the_memory_budget_becomes_a_finding_with_a_preset_change() {
        let probes = Probes {
            memory: Some(MemoryBudgetWarning {
                estimated_bytes: 9_000_000_000,
                limit_bytes: 4_000_000_000,
                container_limited: true,
                recommended_preset: Some(crate::config::Preset::LowResources),
            }),
            ..Probes::default()
        };
        let recs = analyze(&complete(), &probes);
        let rec = find(&recs, "performance.memory_budget");
        assert_eq!(rec.severity, Severity::Warning);
        assert_eq!(rec.action, Action::Set);
        assert_eq!(rec.params["limit_mb"], json!(4000));
        assert_eq!(
            rec.changes,
            Map::from_iter([(
                "performance".to_owned(),
                json!({ "preset": "low_resources" })
            )])
        );
        // No preset fits: the finding stays, with nothing to apply.
        let probes = Probes {
            memory: Some(MemoryBudgetWarning {
                recommended_preset: None,
                ..probes.memory.expect("set above")
            }),
            ..Probes::default()
        };
        let rec = analyze(&complete(), &probes);
        let rec = find(&rec, "performance.memory_budget");
        assert_eq!(rec.action, Action::Open);
        assert!(rec.changes.is_empty());
    }

    #[test]
    fn default_settings_with_a_complete_setup_flag_nothing() {
        let mut s = complete();
        s.arr.remove_unimportable = true;
        assert_eq!(open(&analyze(&s, &Probes::default())), Vec::<&str>::new());
    }

    #[test]
    fn masking_keeps_an_empty_secret_empty_so_the_security_rules_still_fire() {
        // `get_recommendations` analyzes the masked settings.
        let mut s = complete();
        s.sab.api_key.0.clear();
        let recs = analyze(&s.masked(), &Probes::default());
        assert!(has(&recs, "security.sab_api_key.empty"));
        assert!(!has(&recs, "security.auth_api_key.empty"));
    }

    #[test]
    fn provider_far_above_default_warns_with_memory_multiplier_and_default_patch() {
        let mut settings = Settings::default();
        settings.providers.push(Provider {
            name: "fast".to_owned(),
            hostname: "news.example.com".to_owned(),
            max_connections: 50,
            pipeline_depth: 8,
            ..provider("fast", 50)
        });
        settings.providers[0].tls = true;
        let recs = analyze(&settings, &Probes::default());
        let rec = find(&recs, "provider.max_connections.high");
        assert_eq!(rec.severity, Severity::Warning);
        assert_eq!(rec.action, Action::Reset);
        assert_eq!(rec.params["name"], json!("fast"));
        assert_eq!(rec.params["connections"], json!(50));
        assert_eq!(rec.params["depth"], json!(8));
        assert_eq!(rec.params["recommended"], json!(10));
        let providers = rec.changes["providers"].as_array().expect("providers list");
        assert_eq!(providers[0]["max_connections"], json!(10));
        assert_eq!(providers[0]["id"], json!(settings.providers[0].id));
        // The cap waits until the provider is fixed, so applying one row never
        // leaves the other stale.
        assert!(!has(&recs, "network.max_connections.unset"));
        settings.providers[0].max_connections = 20;
        settings.providers.push(provider("other", 10));
        let recs = analyze(&settings, &Probes::default());
        assert!(!has(&recs, "provider.max_connections.high"));
        assert!(has(&recs, "network.max_connections.unset"));
    }

    #[test]
    fn two_providers_above_the_limit_get_distinct_keys_and_no_cap_row() {
        let mut s = complete();
        s.providers[0].max_connections = 40;
        s.providers[1].max_connections = 60;
        let recs = analyze(&s, &Probes::default());
        let rows: Vec<_> = recs
            .iter()
            .filter(|r| r.id == "provider.max_connections.high")
            .collect();
        assert_eq!(rows.len(), 2);
        assert_ne!(rows[0].key, rows[1].key);
        assert!(!has(&recs, "network.max_connections.unset"));
    }

    #[test]
    fn the_cap_boundary_is_inclusive_at_twenty_connections() {
        let mut s = complete();
        s.providers[0].max_connections = 10;
        s.providers[1].max_connections = 10;
        assert!(!has(
            &analyze(&s, &Probes::default()),
            "network.max_connections.unset"
        ));
        s.providers[1].max_connections = 11;
        let recs = analyze(&s, &Probes::default());
        let rec = find(&recs, "network.max_connections.unset");
        assert_eq!(rec.params["total"], json!(21));
        assert_eq!(rec.action, Action::Set);
        // A disabled provider adds no connections.
        s.providers[1].enabled = false;
        assert!(!has(
            &analyze(&s, &Probes::default()),
            "network.max_connections.unset"
        ));
    }

    #[test]
    fn a_cap_above_the_provider_total_is_flagged() {
        let mut settings = Settings::default();
        settings.providers.push(provider("a", 15));
        settings.providers.push(provider("b", 15));
        settings.network.max_connections = Some(500);
        let recs = analyze(&settings, &Probes::default());
        let rec = find(&recs, "network.max_connections.high");
        assert_eq!(rec.severity, Severity::Warning);
        assert_eq!(
            rec.changes,
            Map::from_iter([("network".to_owned(), json!({ "max_connections": 30 }))])
        );
    }

    #[test]
    fn provider_tls_off_warns_and_moves_the_plain_port_to_the_tls_one() {
        let mut s = complete();
        s.providers[0].tls = false;
        s.providers[0].port = 119;
        let recs = analyze(&s, &Probes::default());
        let rec = find(&recs, "provider.tls.off");
        assert_eq!(rec.severity, Severity::Warning);
        let providers = rec.changes["providers"].as_array().expect("providers list");
        assert_eq!(providers[0]["tls"], json!(true));
        assert_eq!(providers[0]["port"], json!(563));
        assert_eq!(providers[1]["tls"], json!(true));
        // Another port is kept: only the user knows which one the server uses.
        s.providers[0].port = 8563;
        let recs = analyze(&s, &Probes::default());
        let providers = find(&recs, "provider.tls.off").changes["providers"].clone();
        assert_eq!(providers[0]["port"], json!(8563));
    }

    #[test]
    fn a_deep_pipeline_is_a_tip_that_offers_the_default_depth() {
        let mut s = complete();
        s.providers[0].pipeline_depth = 8;
        assert!(!has(
            &analyze(&s, &Probes::default()),
            "provider.pipeline_depth.high"
        ));
        s.providers[0].pipeline_depth = 16;
        let recs = analyze(&s, &Probes::default());
        let rec = find(&recs, "provider.pipeline_depth.high");
        assert_eq!(rec.severity, Severity::Info);
        assert_eq!(rec.changes["providers"][0]["pipeline_depth"], json!(4));
    }

    #[test]
    fn provider_layout_findings_cover_a_single_provider_and_one_backbone_or_priority() {
        let mut s = complete();
        s.providers.truncate(1);
        assert!(has(&analyze(&s, &Probes::default()), "providers.no_backup"));

        let mut s = complete();
        for p in &mut s.providers {
            p.backbone = Some("same".to_owned());
            p.priority = 0;
        }
        let recs = analyze(&s, &Probes::default());
        assert!(has(&recs, "providers.same_backbone"));
        assert!(has(&recs, "providers.same_priority"));
        assert!(!has(&recs, "providers.no_backup"));

        // Custom providers without a backbone are their own groups.
        for p in &mut s.providers {
            p.backbone = None;
        }
        s.providers[1].priority = 1;
        let recs = analyze(&s, &Probes::default());
        assert!(!has(&recs, "providers.same_backbone"));
        assert!(!has(&recs, "providers.same_priority"));
    }

    #[test]
    fn the_numeric_table_flags_only_listed_settings_outside_their_range() {
        let mut s = complete();
        s.queue.concurrency = 40;
        s.webdav.idle_timeout_seconds = 10;
        // Not in the table: far from its default but no finding.
        s.maintenance.unread_days = 1000;
        s.watchtower.shortlist_depth = 99;
        let recs = analyze(&s, &Probes::default());
        let high = find(&recs, "numeric.value_too_high");
        assert_eq!(high.severity, Severity::Warning);
        assert_eq!(high.key, "numeric.value_too_high:queue.concurrency");
        assert_eq!(high.section, Some("imports"));
        assert_eq!(high.params["value"], json!(40));
        assert_eq!(high.params["default"], json!(2));
        assert_eq!(
            high.changes,
            Map::from_iter([("queue".to_owned(), json!({ "concurrency": 2 }))])
        );
        let low = find(&recs, "numeric.value_too_low");
        assert_eq!(low.params["path"], json!("webdav.idle_timeout_seconds"));
        assert_eq!(low.changes["webdav"]["idle_timeout_seconds"], json!(300));
        assert_eq!(
            recs.iter().filter(|r| r.id.starts_with("numeric.")).count(),
            2
        );
        // A lowered value inside the range, like one on a small host, is left alone.
        let mut s = complete();
        s.queue.concurrency = 1;
        assert_eq!(open(&analyze(&s, &Probes::default())), Vec::<&str>::new());
    }

    #[test]
    fn the_per_stream_connection_cap_is_flagged_above_a_hundred_and_unlimited_is_not() {
        let mut s = complete();
        s.play.max_connections_per_stream = 250;
        let recs = analyze(&s, &Probes::default());
        let rec = find(&recs, "numeric.value_too_high");
        assert_eq!(rec.params["path"], json!("play.maxConnectionsPerStream"));
        assert_eq!(rec.section, Some("play"));
        assert_eq!(rec.changes["play"]["maxConnectionsPerStream"], json!(0));
        for ok in [0, 1, 8, 100] {
            let mut s = complete();
            s.play.max_connections_per_stream = ok;
            assert_eq!(open(&analyze(&s, &Probes::default())), Vec::<&str>::new());
        }
    }

    #[test]
    fn preflight_stream_wait_settings_are_flagged_past_the_addon_host_limit() {
        let mut s = complete();
        s.preflight.stream_deadline_ms = 5500;
        let recs = analyze(&s, &Probes::default());
        let rec = find(&recs, "numeric.value_too_high");
        assert_eq!(rec.params["path"], json!("preflight.streamDeadlineMs"));
        assert_eq!(rec.section, Some("preflight"));
        assert_eq!(rec.changes["preflight"]["streamDeadlineMs"], json!(4000));

        let mut s = complete();
        s.preflight.stream_wait_ms = 5000;
        let recs = analyze(&s, &Probes::default());
        let rec = find(&recs, "numeric.value_too_high");
        assert_eq!(rec.params["path"], json!("preflight.streamWaitMs"));
        assert_eq!(rec.changes["preflight"]["streamWaitMs"], json!(2000));

        let mut s = complete();
        s.preflight.parallel_checks = 8;
        let recs = analyze(&s, &Probes::default());
        let rec = find(&recs, "numeric.value_too_high");
        assert_eq!(rec.params["path"], json!("preflight.parallelChecks"));
        assert_eq!(rec.changes["preflight"]["parallelChecks"], json!(3));

        let mut s = complete();
        s.preflight.stream_wait_ms = 0;
        s.preflight.stream_deadline_ms = 5000;
        s.preflight.parallel_checks = 5;
        assert_eq!(open(&analyze(&s, &Probes::default())), Vec::<&str>::new());
    }

    #[test]
    fn the_sab_fallback_poll_interval_is_flagged_outside_fifteen_to_one_twenty_seconds() {
        for (seconds, id) in [
            (10, "numeric.value_too_low"),
            (300, "numeric.value_too_high"),
        ] {
            let mut s = complete();
            s.sab_fallback.poll_interval_s = seconds;
            let recs = analyze(&s, &Probes::default());
            let rec = find(&recs, id);
            assert_eq!(rec.params["path"], json!("sab_fallback.poll_interval_s"));
            assert_eq!(rec.section, Some("download-client"));
            assert_eq!(rec.changes["sab_fallback"]["poll_interval_s"], json!(30));
        }
        let mut s = complete();
        s.sab_fallback.poll_interval_s = 60;
        assert_eq!(open(&analyze(&s, &Probes::default())), Vec::<&str>::new());
    }

    #[test]
    fn every_table_entry_names_a_number_whose_default_is_inside_its_range() {
        let default = serde_json::to_value(Settings::default()).expect("defaults serialize");
        for limit in LIMITS {
            let pointer = format!("/{}", limit.path.replace('.', "/"));
            let value = default
                .pointer(&pointer)
                .and_then(Value::as_f64)
                .unwrap_or_else(|| panic!("{} is a number setting", limit.path));
            assert!(limit.min.is_none_or(|min| value >= min), "{}", limit.path);
            assert!(limit.max.is_none_or(|max| value <= max), "{}", limit.path);
        }
    }

    #[test]
    fn a_nearly_used_up_quota_warns_per_provider() {
        let mut s = complete();
        let id = s.providers[0].id;
        let probes = |used: u64| Probes {
            usage: HashMap::from([(id, (used, 1_000_000_000_000))]),
            ..Probes::default()
        };
        assert!(!has(
            &analyze(&s, &probes(899_000_000_000)),
            "provider.quota.low"
        ));
        let recs = analyze(&s, &probes(900_000_000_000));
        let rec = find(&recs, "provider.quota.low");
        assert_eq!(rec.severity, Severity::Warning);
        assert_eq!(rec.params["percent"], json!(90));
        assert_eq!(rec.params["cap_gb"], json!(1000));
        assert_eq!(rec.key, format!("provider.quota.low:{id}"));
        // A disabled provider is not reported.
        s.providers[0].enabled = false;
        assert!(!has(
            &analyze(&s, &probes(900_000_000_000)),
            "provider.quota.low"
        ));
    }

    #[test]
    fn an_ignored_finding_stays_listed_after_the_open_ones_and_is_not_open() {
        let s = Settings {
            arr: crate::config::ArrOptions {
                remove_unimportable: false,
                ..complete().arr
            },
            ..complete()
        };
        let probes = Probes {
            ignored: HashSet::from(["arr.remove_unimportable.off".to_owned()]),
            ..Probes::default()
        };
        let recs = analyze(&s, &probes);
        let rec = find(&recs, "arr.remove_unimportable.off");
        assert!(rec.ignored);
        assert_eq!(recs.last().expect("a finding").id, rec.id);
        // A passing check cannot be ignored.
        let probes = Probes {
            ignored: HashSet::from(["setup.profile_chosen".to_owned()]),
            ..Probes::default()
        };
        assert!(!find(&analyze(&complete(), &probes), "setup.profile_chosen").ignored);
    }

    #[test]
    fn a_finding_carries_a_before_after_preview_and_an_undo() {
        let mut s = complete();
        s.providers[0].max_connections = 50;
        s.providers[0].name = "fast".to_owned();
        let recs = analyze(&s, &Probes::default());
        let rec = find(&recs, "provider.max_connections.high");
        assert_eq!(
            rec.preview,
            [Change {
                path: "providers[fast].max_connections".to_owned(),
                before: json!(50),
                after: json!(10),
            }]
        );
        // The undo is the same change shape holding the saved values.
        assert_eq!(rec.undo["providers"][0]["max_connections"], json!(50));

        let mut s = complete();
        s.queue.concurrency = 40;
        let recs = analyze(&s, &Probes::default());
        let rec = find(&recs, "numeric.value_too_high");
        assert_eq!(rec.preview[0].path, "queue.concurrency");
        assert_eq!(rec.preview[0].before, json!(40));
        assert_eq!(
            rec.undo,
            Map::from_iter([("queue".to_owned(), json!({ "concurrency": 40 }))])
        );
    }

    #[test]
    fn only_a_warning_that_was_not_open_before_is_new() {
        fn fresh_ids<'a>(
            seen: &mut Option<HashSet<String>>,
            recs: &'a [Recommendation],
        ) -> Vec<&'a str> {
            new_warnings(seen, recs).iter().map(|r| r.id).collect()
        }
        let mut s = complete();
        let mut seen = None;
        s.sab.api_key.0.clear();
        // The first look only records what is open.
        assert_eq!(
            fresh_ids(&mut seen, &analyze(&s, &Probes::default())),
            Vec::<&str>::new()
        );
        // Nothing changed.
        assert_eq!(
            fresh_ids(&mut seen, &analyze(&s, &Probes::default())),
            Vec::<&str>::new()
        );
        // A new warning is reported once; a tip never is.
        s.auth.api_key.0.clear();
        s.arr.remove_unimportable = false;
        let recs = analyze(&s, &Probes::default());
        let fresh = new_warnings(&mut seen, &recs);
        assert_eq!(
            fresh.iter().map(|r| r.id).collect::<Vec<_>>(),
            ["security.auth_api_key.empty"]
        );
        assert_eq!(fresh_ids(&mut seen, &recs), Vec::<&str>::new());
        // Fixed and broken again: new again. An ignored warning stays quiet.
        s.auth.api_key.0 = "k".to_owned();
        fresh_ids(&mut seen, &analyze(&s, &Probes::default()));
        s.auth.api_key.0.clear();
        let probes = Probes {
            ignored: HashSet::from(["security.auth_api_key.empty".to_owned()]),
            ..Probes::default()
        };
        assert_eq!(
            fresh_ids(&mut seen, &analyze(&s, &probes)),
            Vec::<&str>::new()
        );
    }

    #[test]
    fn only_restoring_defaults_and_toggles_are_safe_to_apply_together() {
        let mut s = complete();
        s.providers[0].tls = false;
        s.providers[0].max_connections = 50;
        s.arr.remove_unimportable = false;
        s.network.max_connections = Some(500);
        let recs = analyze(&s, &Probes::default());
        assert!(find(&recs, "provider.max_connections.high").safe);
        assert!(find(&recs, "arr.remove_unimportable.off").safe);
        assert!(!find(&recs, "provider.tls.off").safe);
        assert!(
            recs.iter()
                .filter(|r| r.safe)
                .all(|r| !r.changes.is_empty())
        );
        assert!(
            !find(
                &analyze(&complete(), &Probes::default()),
                "setup.profile_chosen"
            )
            .safe
        );
    }

    #[test]
    fn strm_probe_is_recommended_only_when_strm_files_are_written() {
        let mut settings = complete();
        assert!(!has(
            &analyze(&settings, &Probes::default()),
            "imports.strm_probe.off"
        ));
        for strategy in [ImportStrategy::Strm, ImportStrategy::Both] {
            settings.imports.strategy = strategy;
            let recs = analyze(&settings, &Probes::default());
            let rec = find(&recs, "imports.strm_probe.off");
            assert_eq!(
                rec.changes,
                Map::from_iter([("imports".to_owned(), json!({ "strm_probe": true }))])
            );
        }
    }

    #[test]
    fn findings_sort_warnings_first_then_tips_then_satisfied_and_keys_stay_unique() {
        let mut s = complete();
        s.providers.truncate(1);
        s.providers[0].tls = false;
        s.arr.remove_unimportable = false;
        let recs = analyze(&s, &Probes::default());
        let rank = |r: &Recommendation| (r.satisfied, r.severity == Severity::Info);
        assert!(recs.windows(2).all(|w| rank(&w[0]) <= rank(&w[1])));
        let mut keys: Vec<_> = recs.iter().map(|r| &r.key).collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), recs.len());
    }

    #[test]
    fn listing_copies_apart_is_pointed_out() {
        let mut s = complete();
        let probes = Probes::default();
        assert!(!has(
            &analyze(&s, &probes),
            "search.merge_identical_releases.off"
        ));
        s.search.merge_identical_releases = false;
        assert!(has(
            &analyze(&s, &probes),
            "search.merge_identical_releases.off"
        ));
    }

    #[test]
    fn every_rule_id_has_a_message_in_the_ui() {
        // The UI keeps one message per rule id in `rules` (ui/src/pages/recommendations.tsx);
        // a backend rule without one shows the "unknown" text. Keep both lists in step.
        let page = include_str!("../../../ui/src/pages/recommendations.tsx");
        let source = include_str!("recommendations.rs");
        let body = source.split("#[cfg(test)]").next().expect("source");
        let mut missing = Vec::new();
        for part in body
            .split("Recommendation::new(")
            .skip(1)
            .chain(body.split("rule(").skip(1))
        {
            let part = part.trim_start_matches(['\n', ' ']);
            let Some(rest) = part.strip_prefix('"') else {
                continue;
            };
            let id = rest.split('"').next().expect("id");
            if id.contains('.') && !page.contains(&format!("\"{id}\"")) {
                missing.push(id.to_owned());
            }
        }
        for id in [
            "numeric.value_too_high",
            "numeric.value_too_low",
            "network.max_connections.unset",
            "network.max_connections.high",
            "security.sab_api_key.empty",
            "security.auth_api_key.empty",
            "security.webdav_password.empty",
        ] {
            assert!(page.contains(&format!("\"{id}\"")), "{id}");
        }
        assert!(missing.is_empty(), "no UI message for {missing:?}");
    }
}
