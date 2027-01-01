//! The `preflight.*`, `play.*` and `watchtower.*` accessors: which strings pass through
//! unchanged, which fall back to a default, and where each clamp sits.

use infinidysk_settings::{EventKind, Play, Preflight, Watchtower};

#[test]
fn every_event_kind_has_a_notification_title() {
    for kind in EventKind::ALL {
        assert!(!kind.title().is_empty(), "{} has no title", kind.as_str());
    }
}

#[test]
fn preflight_mode_passes_the_three_documented_modes_and_falls_back_to_off() {
    let mut preflight = Preflight::default();
    assert_eq!(preflight.mode(), "off");
    for mode in ["light", "standard", "full"] {
        preflight.mode = mode.to_owned();
        assert_eq!(preflight.mode(), mode);
    }
    for mode in ["", "Full", "auto", " light", "light "] {
        preflight.mode = mode.to_owned();
        assert_eq!(preflight.mode(), "off", "{mode:?}");
    }
}

#[test]
fn preflight_accessors_clamp_to_the_documented_bounds() {
    let mut preflight = Preflight::default();
    for (raw, want) in [(0, 1), (1, 1), (20, 20), (50, 50), (51, 50), (u32::MAX, 50)] {
        preflight.max_attempts = raw;
        assert_eq!(preflight.max_attempts(), want, "max_attempts {raw}");
    }
    for (raw, want) in [
        (0, 10),
        (10, 10),
        (120, 120),
        (1800, 1800),
        (1801, 1800),
        (u32::MAX, 1800),
    ] {
        preflight.ttl_seconds = raw;
        assert_eq!(preflight.ttl_seconds(), want, "ttl_seconds {raw}");
    }
    for (raw, want) in [(0, 0), (5, 5), (120, 120), (121, 120), (u32::MAX, 120)] {
        preflight.indexer_max_wait_seconds = raw;
        assert_eq!(
            preflight.indexer_max_wait_seconds(),
            want,
            "indexer_max_wait_seconds {raw}"
        );
    }
    for (raw, want) in [(0, 1), (1, 1), (3, 3), (10, 10), (11, 10), (u32::MAX, 10)] {
        preflight.parallel_checks = raw;
        assert_eq!(preflight.parallel_checks(), want, "parallel_checks {raw}");
    }
    for (raw, want) in [
        (0, 0),
        (2000, 2000),
        (5000, 5000),
        (5001, 5000),
        (u32::MAX, 5000),
    ] {
        preflight.stream_wait_ms = raw;
        assert_eq!(preflight.stream_wait_ms(), want, "stream_wait_ms {raw}");
    }
    for (raw, want) in [
        (0, 1000),
        (1000, 1000),
        (4000, 4000),
        (5500, 5500),
        (5501, 5500),
        (u32::MAX, 5500),
    ] {
        preflight.stream_deadline_ms = raw;
        assert_eq!(
            preflight.stream_deadline_ms(),
            want,
            "stream_deadline_ms {raw}"
        );
    }
}

#[test]
fn play_mode_accessors_only_pass_their_documented_values() {
    let mut play = Play::default();
    assert_eq!(play.stream_mode(), "direct");
    play.stream_mode = "queue".to_owned();
    assert_eq!(play.stream_mode(), "queue");
    for mode in ["", "direct", "Queue", "stream"] {
        play.stream_mode = mode.to_owned();
        assert_eq!(play.stream_mode(), "direct", "{mode:?}");
    }

    assert_eq!(play.verify_mode(), "none");
    for mode in ["body", "stat", "none"] {
        play.verify_mode = mode.to_owned();
        assert_eq!(play.verify_mode(), mode);
    }
    for mode in ["", "Body", "head"] {
        play.verify_mode = mode.to_owned();
        assert_eq!(play.verify_mode(), "none", "{mode:?}");
    }

    assert_eq!(play.nzb_url_source(), "server");
    play.nzb_url_source = "indexer".to_owned();
    assert_eq!(play.nzb_url_source(), "indexer");
    for source in ["", "Indexer", "client", "server "] {
        play.nzb_url_source = source.to_owned();
        assert_eq!(play.nzb_url_source(), "server", "{source:?}");
    }

    assert_eq!(play.binge_group(), "resolution");
    for mode in ["release_group", "indexer", "resolution"] {
        play.binge_group = mode.to_owned();
        assert_eq!(play.binge_group(), mode);
    }
    for mode in ["", "Indexer", "group"] {
        play.binge_group = mode.to_owned();
        assert_eq!(play.binge_group(), "resolution", "{mode:?}");
    }
}

#[test]
fn play_accessors_clamp_to_the_documented_bounds() {
    let mut play = Play::default();
    for (raw, want) in [(0, 1), (1, 1), (3, 3), (10, 10), (11, 10)] {
        play.verify_sample_count = raw;
        assert_eq!(
            play.verify_sample_count(),
            want,
            "verify_sample_count {raw}"
        );
    }
    for (raw, want) in [(0, 3), (3, 3), (30, 30), (180, 180), (181, 180)] {
        play.total_budget_seconds = raw;
        assert_eq!(
            play.total_budget_seconds(),
            want,
            "total_budget_seconds {raw}"
        );
    }
    for (raw, want) in [(0, 5), (5, 5), (20, 20), (600, 600), (601, 600)] {
        play.archive_inspect_timeout_seconds = raw;
        assert_eq!(
            play.archive_inspect_timeout_seconds(),
            want,
            "archive_inspect_timeout_seconds {raw}"
        );
    }
    for (raw, want) in [(0, 0), (2, 2), (60, 60), (61, 60)] {
        play.archive_inspect_timeout_seconds_per_gb = raw;
        assert_eq!(
            play.archive_inspect_timeout_seconds_per_gb(),
            want,
            "archive_inspect_timeout_seconds_per_gb {raw}"
        );
    }
    for (raw, want) in [(0, 1), (1, 1), (3, 3), (30, 30), (31, 30)] {
        play.hedge_delay_seconds = raw;
        assert_eq!(
            play.hedge_delay_seconds(),
            want,
            "hedge_delay_seconds {raw}"
        );
    }
    for (raw, want) in [(0, 1), (1, 1), (3, 3), (10, 10), (11, 10)] {
        play.max_candidates = raw;
        assert_eq!(play.max_candidates(), want, "max_candidates {raw}");
    }
    for (raw, want) in [(0, 1), (10, 10), (200, 200), (201, 200)] {
        play.max_attempts = raw;
        assert_eq!(play.max_attempts(), want, "max_attempts {raw}");
    }
    for (raw, want) in [(0, 1), (15, 15), (1440, 1440), (1441, 1440)] {
        play.stall_negative_marking_minutes = raw;
        assert_eq!(
            play.stall_negative_marking_ttl_minutes(),
            want,
            "stall_negative_marking_minutes {raw}"
        );
    }
    for (raw, want) in [(0, 1), (5, 5), (1440, 1440), (1441, 1440)] {
        play.candidate_negative_cache_minutes = raw;
        assert_eq!(
            play.candidate_negative_cache_ttl_minutes(),
            want,
            "candidate_negative_cache_minutes {raw}"
        );
    }
    for (raw, want) in [(0, 1), (168, 168), (720, 720), (721, 720)] {
        play.resolution_cache_ttl_hours = raw;
        assert_eq!(
            play.resolution_cache_ttl_hours(),
            want,
            "resolution_cache_ttl_hours {raw}"
        );
    }
    // 0 is unlimited and stays 0; every other value is kept as set (#569).
    for raw in [0, 1, 8, 1000] {
        play.max_connections_per_stream = raw;
        assert_eq!(play.max_connections_per_stream(), raw);
    }
    for (raw, want) in [(0, 3), (3, 3), (30, 30), (120, 120), (121, 120)] {
        play.nzb_fetch_timeout_seconds = raw;
        assert_eq!(
            play.nzb_fetch_timeout_seconds(),
            want,
            "nzb_fetch_timeout_seconds {raw}"
        );
    }
    for (raw, want) in [
        (0, 60),
        (60, 60),
        (3600, 3600),
        (86_400, 86_400),
        (86_401, 86_400),
    ] {
        play.geometry_cache_ttl_seconds = raw;
        assert_eq!(
            play.geometry_cache_ttl_seconds(),
            want,
            "geometry_cache_ttl_seconds {raw}"
        );
    }
}

#[test]
fn watchtower_choice_accessors_fall_back_to_their_default() {
    let mut watchtower = Watchtower::default();
    assert_eq!(watchtower.ranking(), "watchdog");
    watchtower.ranking = "largest".to_owned();
    assert_eq!(watchtower.ranking(), "largest");
    for ranking in ["", "Largest", "random"] {
        watchtower.ranking = ranking.to_owned();
        assert_eq!(watchtower.ranking(), "watchdog", "{ranking:?}");
    }

    assert_eq!(watchtower.series_cap_keep(), "newest");
    watchtower.series_cap_keep = "oldest".to_owned();
    assert_eq!(watchtower.series_cap_keep(), "oldest");
    for keep in ["", "Newest", "first"] {
        watchtower.series_cap_keep = keep.to_owned();
        assert_eq!(watchtower.series_cap_keep(), "newest", "{keep:?}");
    }

    assert_eq!(watchtower.series_scope(), "latest-season");
    for scope in [
        "all-aired",
        "first-season",
        "recent",
        "latest-season",
        "off",
    ] {
        watchtower.series_scope = scope.to_owned();
        assert_eq!(watchtower.series_scope(), scope);
    }
    for scope in ["", "season", "airing"] {
        watchtower.series_scope = scope.to_owned();
        assert_eq!(watchtower.series_scope(), "latest-season", "{scope:?}");
    }

    assert_eq!(watchtower.season_bundle_fallback_scope(), "recent");
    for scope in ["all", "recent", "unwatched"] {
        watchtower.season_bundle_fallback_scope = scope.to_owned();
        assert_eq!(watchtower.season_bundle_fallback_scope(), scope);
    }
    for scope in ["", "All", "none"] {
        watchtower.season_bundle_fallback_scope = scope.to_owned();
        assert_eq!(
            watchtower.season_bundle_fallback_scope(),
            "recent",
            "{scope:?}"
        );
    }
}

#[test]
fn watchtower_accessors_clamp_to_the_documented_bounds() {
    let mut watchtower = Watchtower::default();
    for (raw, want) in [(0, 1), (2, 2), (5, 5), (6, 5)] {
        watchtower.shortlist_depth = raw;
        assert_eq!(watchtower.shortlist_depth(), want, "shortlist_depth {raw}");
    }
    for (raw, want) in [(0, 1), (3, 3), (10, 10), (11, 10)] {
        watchtower.grab_cap_per_resolve = raw;
        assert_eq!(
            watchtower.grab_cap_per_resolve(),
            want,
            "grab_cap_per_resolve {raw}"
        );
    }
    for (raw, want) in [(0, 1), (3, 3), (20, 20), (21, 20)] {
        watchtower.verify_sample_count = raw;
        assert_eq!(
            watchtower.verify_sample_count(),
            want,
            "verify_sample_count {raw}"
        );
    }
    for (raw, want) in [(0, 2), (2, 2), (10, 10), (120, 120), (121, 120)] {
        watchtower.verify_timeout_seconds = raw;
        assert_eq!(
            watchtower.verify_timeout_seconds(),
            want,
            "verify_timeout_seconds {raw}"
        );
    }
    for (raw, want) in [(0, 1), (100, 100), (100_000, 100_000), (100_001, 100_000)] {
        watchtower.active_set_cap = raw;
        assert_eq!(watchtower.active_set_cap(), want, "active_set_cap {raw}");
    }
    for (raw, want) in [(0, 1), (3, 3), (16, 16), (17, 16)] {
        watchtower.resolve_concurrency = raw;
        assert_eq!(
            watchtower.resolve_concurrency(),
            want,
            "resolve_concurrency {raw}"
        );
    }
    for (raw, want) in [
        (0, 60),
        (60, 60),
        (3600, 3600),
        (86_400, 86_400),
        (86_401, 86_400),
    ] {
        watchtower.sync_interval_seconds = raw;
        assert_eq!(
            watchtower.sync_interval_seconds(),
            want,
            "sync_interval_seconds {raw}"
        );
    }
    for (raw, want) in [(0, 1), (3, 3), (100, 100), (101, 100)] {
        watchtower.series_recent_count = raw;
        assert_eq!(
            watchtower.series_recent_count(),
            want,
            "series_recent_count {raw}"
        );
    }
    for (raw, want) in [(0, 0), (50, 50), (1000, 1000), (1001, 1000)] {
        watchtower.series_max_episodes = raw;
        assert_eq!(
            watchtower.series_max_episodes(),
            want,
            "series_max_episodes {raw}"
        );
    }
    for (raw, want) in [(0, 1), (2, 2), (100, 100), (101, 100)] {
        watchtower.season_bundle_fallback_recent_count = raw;
        assert_eq!(
            watchtower.season_bundle_fallback_recent_count(),
            want,
            "season_bundle_fallback_recent_count {raw}"
        );
    }
    for (raw, want) in [(0, 1), (50, 50), (1000, 1000), (1001, 1000)] {
        watchtower.season_bundle_fallback_max_episodes = raw;
        assert_eq!(
            watchtower.season_bundle_fallback_max_episodes(),
            want,
            "season_bundle_fallback_max_episodes {raw}"
        );
    }
    for (raw, want) in [
        (0, 600),
        (600, 600),
        (21_600, 21_600),
        (604_800, 604_800),
        (604_801, 604_800),
    ] {
        watchtower.unavailable_retry_seconds = raw;
        assert_eq!(
            watchtower.unavailable_retry_seconds(),
            want,
            "unavailable_retry_seconds {raw}"
        );
    }
}

#[test]
fn defaults_are_the_documented_v1_values() {
    let preflight = Preflight::default();
    assert_eq!(preflight.mode(), "off");
    assert_eq!(preflight.max_attempts(), 20);
    assert_eq!(preflight.ttl_seconds(), 120);
    assert_eq!(preflight.indexer_max_wait_seconds(), 5);
    assert_eq!(preflight.parallel_checks(), 3);
    assert_eq!(preflight.stream_wait_ms(), 2000);
    assert_eq!(preflight.stream_deadline_ms(), 4000);

    let play = Play::default();
    assert_eq!(play.stream_mode(), "direct");
    assert_eq!(play.verify_mode(), "none");
    assert_eq!(play.verify_sample_count(), 3);
    assert_eq!(play.total_budget_seconds(), 30);
    assert_eq!(play.archive_inspect_timeout_seconds(), 20);
    assert_eq!(play.archive_inspect_timeout_seconds_per_gb(), 2);
    assert_eq!(play.hedge_delay_seconds(), 3);
    assert_eq!(play.max_candidates(), 3);
    assert_eq!(play.max_attempts(), 10);
    assert!(play.prefer_subtitles);
    assert!(play.watchdog_enabled);
    assert!(!play.stall_negative_marking_enabled);
    assert!(play.abandon_marking_enabled);
    assert_eq!(play.stall_negative_marking_ttl_minutes(), 15);
    assert_eq!(play.candidate_negative_cache_ttl_minutes(), 5);
    assert_eq!(play.resolution_cache_ttl_hours(), 168);
    assert_eq!(play.geometry_cache_ttl_seconds(), 3600);
    assert_eq!(play.nzb_fetch_timeout_seconds(), 30);
    assert_eq!(play.max_connections_per_stream(), 0);
    assert_eq!(play.exclude_patterns, "");
    assert_eq!(play.base_url, "");
    assert!(!play.emit_nzb_url);
    assert_eq!(play.nzb_url_source(), "server");

    let watchtower = Watchtower::default();
    assert!(!watchtower.enabled);
    assert_eq!(watchtower.profile_token, "");
    assert_eq!(watchtower.ranking(), "watchdog");
    assert_eq!(watchtower.size_floor_bytes, 524_288_000);
    assert_eq!(watchtower.size_ceiling_bytes, 0);
    assert_eq!(watchtower.min_grabs, 0);
    assert_eq!(watchtower.shortlist_depth(), 2);
    assert_eq!(watchtower.grab_cap_per_resolve(), 3);
    assert_eq!(watchtower.verify_sample_count(), 3);
    assert_eq!(watchtower.verify_timeout_seconds(), 10);
    assert_eq!(watchtower.active_set_cap(), 100);
    assert_eq!(watchtower.resolve_concurrency(), 3);
    assert_eq!(watchtower.daily_resolve_budget, 60);
    assert_eq!(watchtower.sync_interval_seconds(), 3600);
    assert_eq!(watchtower.list_source_max_response_bytes, 16 * 1024 * 1024);
    assert_eq!(watchtower.keepfresh_base_seconds, 3600);
    assert_eq!(watchtower.keepfresh_max_seconds, 86_400);
    assert_eq!(watchtower.series_recent_count(), 3);
    assert_eq!(watchtower.series_max_episodes(), 50);
    assert_eq!(watchtower.series_cap_keep(), "newest");
    assert!(watchtower.season_bundles);
    assert!(!watchtower.season_bundle_fallback);
    assert_eq!(watchtower.season_bundle_fallback_scope(), "recent");
    assert_eq!(watchtower.season_bundle_fallback_recent_count(), 2);
    assert_eq!(watchtower.season_bundle_fallback_max_episodes(), 50);
    assert!(!watchtower.auto_throughput);
    assert!(!watchtower.verbose_logging);
    assert_eq!(watchtower.series_scope(), "latest-season");
    assert_eq!(watchtower.unavailable_retry_seconds(), 21_600);
}
