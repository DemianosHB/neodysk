//! Search-execution integration tests against a loopback Newznab indexer, characterizing
//! the v1 `SearchProfileService` behavior (paging, per-indexer limits, hit budgets, exclude
//! patterns, dedupe, category overrides, strict matching, fallback queries, play tokens).

mod common;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use common::{items, lit, query_param, rss, serve_newznab};
use futures_util::future::BoxFuture;
use infinidysk_indexer::models::{ConnectionDetails, IndexerConfig, ResultFilter};
use infinidysk_profiles::cache::Candidate;
use infinidysk_profiles::hits::HitType;
use infinidysk_profiles::resolvers::ResolverConfig;
use infinidysk_profiles::{IndexerHit, Resolvers, SearchService, SearchSettings, WarmerHook};
use infinidysk_search::profile::{FallbackMode, Profile, ProfileConfig};
use infinidysk_search::result::SearchResult;
use tokio_util::sync::CancellationToken;

fn indexer(name: &str, url: String) -> ConnectionDetails {
    ConnectionDetails {
        name: name.to_owned(),
        url,
        api_key: "key".into(),
        ..Default::default()
    }
}

fn profile(token: &str, indexer_names: Vec<String>) -> Profile {
    Profile {
        token: token.to_owned(),
        indexer_names,
        ..Default::default()
    }
}

fn service(profiles: ProfileConfig, indexers: IndexerConfig, exclude_raw: &str) -> SearchService {
    let cfg = ResolverConfig {
        enabled: false,
        ..Default::default()
    };
    let settings = SearchSettings {
        profiles,
        indexers,
        exclude_patterns_raw: exclude_raw.to_owned(),
        ..Default::default()
    };
    SearchService::new(settings, Resolvers::new(cfg))
}

fn query(params: &[(&str, &str)]) -> Vec<(String, String)> {
    params
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[tokio::test]
async fn search_pages_in_100_chunks_and_truncates_to_target() {
    // target 150 -> two pages (offset 0 and 100), result truncated to 150.
    let (addr, requests) = serve_newznab(Arc::new(|target| {
        let offset = query_param(target, "offset").unwrap_or_else(|| "0".into());
        assert_eq!(query_param(target, "limit").as_deref(), Some("100"));
        if offset == "0" {
            rss(&items("Show", 100))
        } else {
            rss(&items("Show2", 100))
        }
    }))
    .await;
    let svc = service(
        ProfileConfig {
            profiles: vec![profile("tok", vec![])],
        },
        IndexerConfig {
            search_result_limit: Some(150),
            indexers: vec![indexer("a", format!("http://{addr}/api"))],
            ..Default::default()
        },
        "",
    );
    let out = svc
        .search(
            "tok",
            "series",
            "tt1:1:1",
            &query(&[("t", "tvsearch"), ("q", "Show")]),
            &CancellationToken::new(),
            None,
            false,
            false,
        )
        .await
        .expect("outcome");
    assert_eq!(out.candidates.len(), 150);
    assert_eq!(out.play_tokens.len(), 150);
    let targets = requests.targets();
    assert_eq!(targets.len(), 2);
    assert_eq!(query_param(&targets[0], "offset").as_deref(), Some("0"));
    assert_eq!(query_param(&targets[1], "offset").as_deref(), Some("100"));
    // apikey/extended are prepended by the client.
    assert_eq!(query_param(&targets[0], "apikey").as_deref(), Some("key"));
    assert_eq!(query_param(&targets[0], "extended").as_deref(), Some("1"));
    // Play tokens resolve back to the candidate list.
    let entry = svc.cache().get(&out.play_tokens[0]).expect("entry");
    assert_eq!(entry.candidates.len(), 150);
    assert_eq!(entry.primary().nzb_url, out.candidates[0].nzb_url);
}

#[tokio::test]
async fn search_stops_on_short_page_without_extra_request() {
    let (addr, requests) = serve_newznab(Arc::new(|_| rss(&items("Show", 3)))).await;
    let svc = service(
        ProfileConfig {
            profiles: vec![profile("tok", vec![])],
        },
        IndexerConfig {
            search_result_limit: Some(500),
            indexers: vec![indexer("a", format!("http://{addr}/api"))],
            ..Default::default()
        },
        "",
    );
    let out = svc
        .search(
            "tok",
            "series",
            "tt1:1:1",
            &query(&[("t", "tvsearch")]),
            &CancellationToken::new(),
            None,
            false,
            false,
        )
        .await
        .expect("outcome");
    assert_eq!(out.candidates.len(), 3);
    assert_eq!(requests.count(), 1, "short page ends paging");
}

#[tokio::test]
async fn hit_limit_skips_the_indexer_on_the_next_search() {
    let (addr, requests) = serve_newznab(Arc::new(|_| rss(&items("Show", 2)))).await;
    let mut idx = indexer("a", format!("http://{addr}/api"));
    idx.hit_limit = Some(1);
    let svc = service(
        ProfileConfig {
            profiles: vec![profile("tok", vec![])],
        },
        IndexerConfig {
            indexers: vec![idx],
            ..Default::default()
        },
        "",
    );
    let ct = CancellationToken::new();
    let first = svc
        .search(
            "tok",
            "series",
            "tt1:1:1",
            &query(&[("t", "tvsearch")]),
            &ct,
            None,
            false,
            false,
        )
        .await
        .expect("outcome");
    assert_eq!(first.candidates.len(), 2);
    assert_eq!(requests.count(), 1);
    // The single recorded search hit exhausts the limit of 1.
    assert!(!svc.has_resolve_headroom("tok", &ct).await);
    let second = svc
        .search(
            "tok",
            "series",
            "tt1:1:1",
            &query(&[("t", "tvsearch")]),
            &ct,
            None,
            false,
            false,
        )
        .await
        .expect("outcome");
    assert_eq!(second.candidates.len(), 0);
    assert_eq!(requests.count(), 1, "indexer skipped, no new request");
}

#[tokio::test]
async fn exclude_patterns_drop_matching_titles() {
    let (addr, _requests) = serve_newznab(Arc::new(|_| {
        rss(&lit(&[
            ("Good.Show.1080p.WEB-DL", "http://nzb.example/good.nzb", 1),
            ("Bad.Show.ISO", "http://nzb.example/bad.nzb", 2),
        ]))
    }))
    .await;
    let svc = service(
        ProfileConfig {
            profiles: vec![profile("tok", vec![])],
        },
        IndexerConfig {
            indexers: vec![indexer("a", format!("http://{addr}/api"))],
            ..Default::default()
        },
        r"\.iso$",
    );
    let out = svc
        .search(
            "tok",
            "movie",
            "tt1",
            &query(&[("t", "movie"), ("imdbid", "1")]),
            &CancellationToken::new(),
            None,
            false,
            false,
        )
        .await
        .expect("outcome");
    assert_eq!(out.candidates.len(), 1);
    assert_eq!(out.candidates[0].title, "Good.Show.1080p.WEB-DL");
}

#[tokio::test]
async fn dedupe_by_nzb_url_keeps_first_indexer_and_profile_filters_indexers() {
    let (addr_a, _ra) = serve_newznab(Arc::new(|_| {
        rss(&lit(&[
            ("Dup.Show.1080p", "http://nzb.example/dup.nzb", 1),
            ("Only.A.1080p", "http://nzb.example/a.nzb", 2),
        ]))
    }))
    .await;
    let (addr_b, _rb) = serve_newznab(Arc::new(|_| {
        rss(&lit(&[
            ("Dup.Show.2160p", "http://nzb.example/dup.nzb", 9),
            ("Only.B.1080p", "http://nzb.example/b.nzb", 3),
        ]))
    }))
    .await;
    // Profile selects only indexer "b".
    let svc = service(
        ProfileConfig {
            profiles: vec![profile("tok", vec!["b".into()])],
        },
        IndexerConfig {
            indexers: vec![
                indexer("a", format!("http://{addr_a}/api")),
                indexer("b", format!("http://{addr_b}/api")),
            ],
            ..Default::default()
        },
        "",
    );
    let out = svc
        .search(
            "tok",
            "movie",
            "tt1",
            &query(&[("t", "movie")]),
            &CancellationToken::new(),
            None,
            false,
            false,
        )
        .await
        .expect("outcome");
    let titles: Vec<&str> = out.candidates.iter().map(|c| c.title.as_str()).collect();
    assert_eq!(titles, ["Dup.Show.2160p", "Only.B.1080p"]);

    // Without a filter, the duplicate nzb_url keeps the first indexer's item.
    let svc_all = service(
        ProfileConfig {
            profiles: vec![profile("tok", vec![])],
        },
        IndexerConfig {
            indexers: vec![
                indexer("a", format!("http://{addr_a}/api")),
                indexer("b", format!("http://{addr_b}/api")),
            ],
            ..Default::default()
        },
        "",
    );
    let out_all = svc_all
        .search(
            "tok",
            "movie",
            "tt1",
            &query(&[("t", "movie")]),
            &CancellationToken::new(),
            None,
            false,
            false,
        )
        .await
        .expect("outcome");
    assert_eq!(out_all.candidates.len(), 3);
    let dup = out_all
        .candidates
        .iter()
        .find(|c| c.nzb_url == "http://nzb.example/dup.nzb")
        .expect("dup");
    assert_eq!(dup.title, "Dup.Show.1080p", "first indexer wins the dedupe");
}

#[tokio::test]
async fn category_overrides_merge_extras_and_ignore_drops_cat() {
    let (addr, requests) = serve_newznab(Arc::new(|_| rss(&items("Show", 1)))).await;
    let mut idx = indexer("a", format!("http://{addr}/api"));
    idx.extra_tv_categories = Some("5070,5030".into());
    let svc = service(
        ProfileConfig {
            profiles: vec![profile("tok", vec![])],
        },
        IndexerConfig {
            indexers: vec![idx],
            ..Default::default()
        },
        "",
    );
    svc.search(
        "tok",
        "series",
        "tt1:1:1",
        &query(&[("t", "tvsearch"), ("cat", "5000")]),
        &CancellationToken::new(),
        None,
        false,
        false,
    )
    .await;
    let t = &requests.targets()[0];
    assert_eq!(query_param(t, "cat").as_deref(), Some("5000,5070,5030"));

    let (addr2, requests2) = serve_newznab(Arc::new(|_| rss(&items("Show", 1)))).await;
    let mut idx2 = indexer("a", format!("http://{addr2}/api"));
    idx2.ignore_category_filter = true;
    let svc2 = service(
        ProfileConfig {
            profiles: vec![profile("tok", vec![])],
        },
        IndexerConfig {
            indexers: vec![idx2],
            ..Default::default()
        },
        "",
    );
    svc2.search(
        "tok",
        "series",
        "tt1:1:1",
        &query(&[("t", "tvsearch"), ("cat", "5000")]),
        &CancellationToken::new(),
        None,
        false,
        false,
    )
    .await;
    let t2 = &requests2.targets()[0];
    assert!(query_param(t2, "cat").is_none(), "cat removed: {t2}");
}

#[tokio::test]
async fn strict_matching_consensus_drops_outlier_from_strict_indexer() {
    // No canonical identity resolvable offline -> consensus fallback (needs >= 2 results
    // sharing a head). Two "Dup..." heads from the strict indexer form the consensus.
    let (addr, _requests) = serve_newznab(Arc::new(|_| {
        rss(&lit(&[
            ("Dup.Show.2024.1080p.WEB", "http://nzb.example/d1.nzb", 1),
            ("Dup.Show.2024.2160p.BluRay", "http://nzb.example/d2.nzb", 2),
            ("Something.Else.2020.1080p", "http://nzb.example/x.nzb", 3),
        ]))
    }))
    .await;
    let mut idx = indexer("strict", format!("http://{addr}/api"));
    idx.enable_strict_matching = true;
    let svc = service(
        ProfileConfig {
            profiles: vec![profile("tok", vec![])],
        },
        IndexerConfig {
            indexers: vec![idx],
            ..Default::default()
        },
        "",
    );
    let out = svc
        .search(
            "tok",
            "movie",
            "tt1",
            &query(&[("t", "movie"), ("imdbid", "1")]),
            &CancellationToken::new(),
            None,
            false,
            false,
        )
        .await
        .expect("outcome");
    assert_eq!(
        out.candidates.len(),
        2,
        "consensus drops the outlier: {:?}",
        out.candidates
            .iter()
            .map(|c| c.title.as_str())
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn per_indexer_result_filter_applies_before_merge() {
    let (addr, _requests) = serve_newznab(Arc::new(|_| {
        rss(&lit(&[
            ("Show.S01E01.1080p", "http://nzb.example/fresh.nzb", 1),
            ("Show.S01E01.1080p.OLD", "http://nzb.example/old.nzb", 2),
        ]))
    }))
    .await;
    let mut idx = indexer("a", format!("http://{addr}/api"));
    idx.filter = Some(ResultFilter {
        enabled: true,
        min_grabs: 5,
        grabs_grace_hours: 0,
        ..Default::default()
    });
    let svc = service(
        ProfileConfig {
            profiles: vec![profile("tok", vec![])],
        },
        IndexerConfig {
            indexers: vec![idx],
            ..Default::default()
        },
        "",
    );
    let out = svc
        .search(
            "tok",
            "series",
            "tt1:1:1",
            &query(&[("t", "tvsearch")]),
            &CancellationToken::new(),
            None,
            false,
            false,
        )
        .await
        .expect("outcome");
    // grabs grace 0 -> both items (grabs 0 and 1) are below min_grabs 5 and dropped.
    assert_eq!(out.candidates.len(), 0);
}

#[tokio::test]
async fn fallback_runs_title_variants_until_threshold() {
    // Primary tvsearch returns 1 result; fallback (client_query given, resolvers offline)
    // must run targeted then broad title queries and stop once >= 3 distinct results.
    let (addr, requests) = serve_newznab(Arc::new(|target| {
        let q = query_param(target, "q").unwrap_or_default();
        let season = query_param(target, "season");
        if q.is_empty() {
            rss(&items("Show.S01E01", 1))
        } else if season.is_some() {
            rss(&items("Show.Targeted", 1))
        } else {
            rss(&items("Show.Broad", 3))
        }
    }))
    .await;
    let mut p = profile("tok", vec![]);
    p.tv_fallback = FallbackMode::Broad;
    p.tv_fallback_min_results = 3;
    let svc = service(
        ProfileConfig { profiles: vec![p] },
        IndexerConfig {
            indexers: vec![indexer("a", format!("http://{addr}/api"))],
            ..Default::default()
        },
        "",
    );
    let out = svc
        .search(
            "tok",
            "series",
            "tt1:1:1",
            &query(&[("t", "tvsearch"), ("season", "1"), ("ep", "1")]),
            &CancellationToken::new(),
            Some("Show"),
            false,
            false,
        )
        .await
        .expect("outcome");
    assert!(
        out.candidates.len() >= 3,
        "fallback lifted results: {}",
        out.candidates.len()
    );
    let targets = requests.targets();
    let with_q: Vec<&String> = targets
        .iter()
        .filter(|t| query_param(t, "q").is_some())
        .collect();
    assert!(
        with_q.len() >= 2,
        "targeted + broad variants ran: {targets:?}"
    );
    let broad_ran = targets.iter().any(|t| {
        query_param(t, "q").as_deref() == Some("Show") && query_param(t, "season").is_none()
    });
    assert!(broad_ran, "broad variant without season ran: {targets:?}");
}

#[tokio::test]
async fn unknown_profile_returns_none_and_empty_indexers_give_empty_outcome() {
    let svc = service(ProfileConfig::default(), IndexerConfig::default(), "");
    assert!(
        svc.search(
            "nope",
            "movie",
            "tt1",
            &query(&[("t", "movie")]),
            &CancellationToken::new(),
            None,
            false,
            false
        )
        .await
        .is_none()
    );

    let svc2 = service(
        ProfileConfig {
            profiles: vec![profile("tok", vec!["missing".into()])],
        },
        IndexerConfig::default(),
        "",
    );
    let out = svc2
        .search(
            "tok",
            "movie",
            "tt1",
            &query(&[("t", "movie")]),
            &CancellationToken::new(),
            None,
            false,
            false,
        )
        .await
        .expect("outcome");
    assert_eq!(out.candidates.len(), 0);
    assert_eq!(out.play_tokens.len(), 0);
}

#[tokio::test]
async fn build_imdb_query_shapes() {
    let svc = service(ProfileConfig::default(), IndexerConfig::default(), "");
    let ct = CancellationToken::new();

    let movie = svc
        .build_imdb_query("movie", "tt0133093", &ct)
        .await
        .expect("movie");
    assert_eq!(
        movie,
        query(&[("t", "movie"), ("imdbid", "0133093"), ("cat", "2000")])
    );

    // Non-tt ids are rejected for plain movie queries.
    assert!(svc.build_imdb_query("movie", "abc", &ct).await.is_none());

    // Season: imdb:season (tvdb resolution disabled offline -> imdbid fallback).
    let season = svc
        .build_imdb_query("season", "tt0133093:2", &ct)
        .await
        .expect("season");
    assert_eq!(
        season,
        query(&[
            ("t", "tvsearch"),
            ("season", "2"),
            ("cat", "5000"),
            ("imdbid", "0133093")
        ])
    );

    // Series: imdb:season:episode.
    let series = svc
        .build_imdb_query("series", "tt0133093:2:5", &ct)
        .await
        .expect("series");
    assert_eq!(
        series,
        query(&[
            ("t", "tvsearch"),
            ("season", "2"),
            ("ep", "5"),
            ("cat", "5000"),
            ("imdbid", "0133093")
        ])
    );

    // tvdb- ids anchor on tvdbid directly.
    let tvdb = svc
        .build_imdb_query("series", "tvdb-81189:1:1", &ct)
        .await
        .expect("tvdb");
    assert_eq!(
        tvdb,
        query(&[
            ("t", "tvsearch"),
            ("tvdbid", "81189"),
            ("season", "1"),
            ("ep", "1"),
            ("cat", "5000")
        ])
    );
    // tvdb- is series-only.
    assert!(
        svc.build_imdb_query("movie", "tvdb-81189:1:1", &ct)
            .await
            .is_none()
    );

    // search_by_imdb with an unbuildable query yields an empty (not missing) outcome.
    let svc2 = service(
        ProfileConfig {
            profiles: vec![profile("tok", vec![])],
        },
        IndexerConfig::default(),
        "",
    );
    let out = svc2
        .search_by_imdb("tok", "movie", "not-an-id", &ct, None, false, false)
        .await
        .expect("outcome");
    assert_eq!(out.candidates.len(), 0);
}

#[tokio::test]
async fn external_kitsu_id_resolves_through_loopback_kitsu() {
    // kitsu:42 -> kitsu anime 42 with an imdb mapping; series endpoint builds a movie query.
    let (addr, requests) = serve_newznab(Arc::new(|target| {
        if target.contains("/anime/42") {
            br#"{"data":{"attributes":{"subtype":"movie","canonicalTitle":"Some Film"}},"included":[{"type":"mappings","attributes":{"externalSite":"imdb","externalId":"0111111"}}]}"#.to_vec()
        } else {
            rss(&items("Some.Film", 2))
        }
    }))
    .await;
    let cfg = ResolverConfig {
        enabled: true,
        kitsu_base: format!("http://{addr}"),
        anime_lists_url: format!("http://{addr}/nonexistent-dataset.json"),
        ..Default::default()
    };
    let settings = SearchSettings {
        profiles: ProfileConfig {
            profiles: vec![profile("tok", vec![])],
        },
        indexers: IndexerConfig {
            indexers: vec![indexer("a", format!("http://{addr}/api"))],
            ..Default::default()
        },
        ..Default::default()
    };
    let svc = SearchService::new(settings, Resolvers::new(cfg));
    let ct = CancellationToken::new();
    let q = svc
        .build_imdb_query("series", "kitsu:42:1:2", &ct)
        .await
        .expect("external query");
    // The kitsu entry is a movie with an imdb id -> movie query with cat 2000,2070.
    assert_eq!(
        q,
        query(&[("t", "movie"), ("imdbid", "0111111"), ("cat", "2000,2070")])
    );
    let targets = requests.targets();
    assert!(
        targets.iter().any(|t| t.contains("/anime/42?")),
        "{targets:?}"
    );
}

fn warm_candidate(nzb_url: &str) -> Candidate {
    Candidate {
        indexer_name: "watchtower".into(),
        indexer_user_agent: "ua".into(),
        nzb_url: nzb_url.into(),
        title: "Warm.Pick.2026.1080p.WEB-DL-GRP".into(),
        size: 5_000_000,
        posted: None,
        usenet_date: None,
        poster: None,
        grabs: Some(9),
        password: None,
        proxy_url: None,
        source_indexer_name: None,
        language: None,
        subs: None,
        info_hash: None,
        verified_available: false,
        details_url: None,
        copy_of: None,
    }
}

fn warmer(picks: HashMap<String, Vec<Candidate>>) -> WarmerHook {
    Arc::new(
        move |key: &str, _ct: &CancellationToken| -> BoxFuture<'_, Vec<Candidate>> {
            let picks = picks.clone();
            let key = key.to_owned();
            Box::pin(async move { picks.get(&key).cloned().unwrap_or_default() })
        },
    )
}

fn watchtower_service(addr: SocketAddr, enabled: bool) -> SearchService {
    let mut settings = SearchSettings {
        profiles: ProfileConfig {
            profiles: vec![profile("tok", vec![])],
        },
        indexers: IndexerConfig {
            indexers: vec![indexer("a", format!("http://{addr}/api"))],
            ..Default::default()
        },
        ..Default::default()
    };
    settings.watchtower_enabled = enabled;
    SearchService::new(
        settings,
        Resolvers::new(ResolverConfig {
            enabled: false,
            ..Default::default()
        }),
    )
}

#[tokio::test]
async fn watchtower_warming_boosts_verified_picks_to_top() {
    // Indexer returns a (small) and b (large); the watchtower pick matches a and adds a new
    // one, so both verified picks must lead the list (v1 AddWarmedExactAsync).
    let (addr, _requests) = serve_newznab(Arc::new(|_| {
        rss(&lit(&[
            (
                "Movie.2026.1080p.WEB-DL.A",
                "http://nzb.example/a.nzb",
                1_000_000,
            ),
            (
                "Movie.2026.1080p.WEB-DL.B",
                "http://nzb.example/b.nzb",
                9_000_000,
            ),
        ]))
    }))
    .await;
    let svc = watchtower_service(addr, true);
    let mut picks = HashMap::new();
    picks.insert(
        "movie:tt123".to_owned(),
        vec![
            warm_candidate("http://nzb.example/a.nzb"),
            warm_candidate("http://nzb.example/warm.nzb"),
        ],
    );
    svc.install_warmer(Some(warmer(picks)));
    let out = svc
        .search(
            "tok",
            "movie",
            "tt123",
            &query(&[("t", "movie"), ("q", "Movie")]),
            &CancellationToken::new(),
            None,
            false,
            false,
        )
        .await
        .expect("outcome");
    assert_eq!(out.candidates.len(), 3);
    assert_eq!(out.play_tokens.len(), 3);
    assert_eq!(out.candidates[0].nzb_url, "http://nzb.example/a.nzb");
    assert!(out.candidates[0].verified_available);
    assert_eq!(out.candidates[1].nzb_url, "http://nzb.example/warm.nzb");
    assert!(out.candidates[1].verified_available);
    assert_eq!(out.candidates[2].nzb_url, "http://nzb.example/b.nzb");
    assert!(!out.candidates[2].verified_available);
}

#[tokio::test]
async fn watchtower_warming_marks_season_bundle_picks() {
    // Series episode search tt1:2:3 also warms from the season bundle key season:tt1:2;
    // matching picks are flagged in place, unknown ones appended (v1
    // AddWarmedSeasonBundleAsync, no reordering).
    let (addr, _requests) = serve_newznab(Arc::new(|_| {
        rss(&lit(&[(
            "Show.S02E03.1080p.WEB-DL",
            "http://nzb.example/s.nzb",
            1_000_000,
        )]))
    }))
    .await;
    let svc = watchtower_service(addr, true);
    let mut picks = HashMap::new();
    picks.insert(
        "season:tt1:2".to_owned(),
        vec![
            warm_candidate("http://nzb.example/s.nzb"),
            warm_candidate("http://nzb.example/bundle.nzb"),
        ],
    );
    svc.install_warmer(Some(warmer(picks)));
    let out = svc
        .search(
            "tok",
            "series",
            "tt1:2:3",
            &query(&[
                ("t", "tvsearch"),
                ("q", "Show"),
                ("season", "2"),
                ("ep", "3"),
            ]),
            &CancellationToken::new(),
            None,
            false,
            false,
        )
        .await
        .expect("outcome");
    assert_eq!(out.candidates.len(), 2);
    assert_eq!(out.candidates[0].nzb_url, "http://nzb.example/s.nzb");
    assert!(out.candidates[0].verified_available);
    assert_eq!(out.candidates[1].nzb_url, "http://nzb.example/bundle.nzb");
    assert!(out.candidates[1].verified_available);
}

#[tokio::test]
async fn watchtower_warming_injects_picks_into_empty_results() {
    // No indexer hits at all: the warm pick still becomes the (only) candidate.
    let (addr, _requests) = serve_newznab(Arc::new(|_| rss(&[]))).await;
    let svc = watchtower_service(addr, true);
    let mut picks = HashMap::new();
    picks.insert(
        "movie:tt123".to_owned(),
        vec![warm_candidate("http://nzb.example/warm.nzb")],
    );
    svc.install_warmer(Some(warmer(picks)));
    let out = svc
        .search(
            "tok",
            "movie",
            "tt123",
            &query(&[("t", "movie"), ("q", "Movie")]),
            &CancellationToken::new(),
            None,
            false,
            false,
        )
        .await
        .expect("outcome");
    assert_eq!(out.candidates.len(), 1);
    assert!(out.candidates[0].verified_available);
    assert_eq!(out.candidates[0].nzb_url, "http://nzb.example/warm.nzb");
}

#[tokio::test]
async fn watchtower_warming_skipped_when_disabled_or_hookless() {
    let (addr, _requests) = serve_newznab(Arc::new(|_| {
        rss(&lit(&[(
            "Movie.2026.1080p.WEB-DL.A",
            "http://nzb.example/a.nzb",
            1_000_000,
        )]))
    }))
    .await;
    let mut picks = HashMap::new();
    picks.insert(
        "movie:tt123".to_owned(),
        vec![warm_candidate("http://nzb.example/a.nzb")],
    );
    // Disabled: hook installed but gated off by the setting.
    let svc = watchtower_service(addr, false);
    svc.install_warmer(Some(warmer(picks.clone())));
    let out = svc
        .search(
            "tok",
            "movie",
            "tt123",
            &query(&[("t", "movie"), ("q", "Movie")]),
            &CancellationToken::new(),
            None,
            false,
            false,
        )
        .await
        .expect("outcome");
    assert_eq!(out.candidates.len(), 1);
    assert!(!out.candidates[0].verified_available);
    // Enabled but no hook installed: no-op, no panic.
    let svc = watchtower_service(addr, true);
    let out = svc
        .search(
            "tok",
            "movie",
            "tt123",
            &query(&[("t", "movie"), ("q", "Movie")]),
            &CancellationToken::new(),
            None,
            false,
            false,
        )
        .await
        .expect("outcome");
    assert_eq!(out.candidates.len(), 1);
    assert!(!out.candidates[0].verified_available);
}

/// A service whose search results are cached for `cache_seconds` (#761).
fn cached_service(addr: SocketAddr, cache_seconds: u32) -> SearchService {
    let settings = SearchSettings {
        profiles: ProfileConfig {
            profiles: vec![profile("tok", vec![])],
        },
        indexers: IndexerConfig {
            indexers: vec![indexer("a", format!("http://{addr}/api"))],
            ..Default::default()
        },
        result_cache_seconds: cache_seconds,
        ..Default::default()
    };
    SearchService::new(
        settings,
        Resolvers::new(ResolverConfig {
            enabled: false,
            ..Default::default()
        }),
    )
}

async fn cached_search(svc: &SearchService, id: &str) -> infinidysk_profiles::SearchOutcome {
    svc.search(
        "tok",
        "series",
        id,
        &query(&[("t", "tvsearch"), ("q", "Show")]),
        &CancellationToken::new(),
        None,
        false,
        false,
    )
    .await
    .expect("outcome")
}

#[tokio::test]
async fn repeated_search_within_the_ttl_reuses_the_result_and_its_play_tokens() {
    let (addr, requests) = serve_newznab(Arc::new(|_| rss(&items("Show", 3)))).await;
    let svc = cached_service(addr, 30);
    let first = cached_search(&svc, "tt1:1:1").await;
    let second = cached_search(&svc, "tt1:1:1").await;
    assert_eq!(
        requests.targets().len(),
        1,
        "second call must not query the indexer"
    );
    assert_eq!(first.play_tokens, second.play_tokens);
    assert_eq!(first.candidates, second.candidates);
    // A different id is a different key.
    cached_search(&svc, "tt1:1:2").await;
    assert_eq!(requests.targets().len(), 2);
}

#[tokio::test]
async fn search_queries_again_after_the_ttl_expired() {
    let (addr, requests) = serve_newznab(Arc::new(|_| rss(&items("Show", 3)))).await;
    let svc = cached_service(addr, 1);
    cached_search(&svc, "tt1:1:1").await;
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    cached_search(&svc, "tt1:1:1").await;
    assert_eq!(requests.targets().len(), 2);
}

#[tokio::test]
async fn zero_ttl_turns_the_search_cache_off() {
    let (addr, requests) = serve_newznab(Arc::new(|_| rss(&items("Show", 3)))).await;
    let svc = cached_service(addr, 0);
    cached_search(&svc, "tt1:1:1").await;
    cached_search(&svc, "tt1:1:1").await;
    assert_eq!(requests.targets().len(), 2);
}

/// #1256: the profile's rules decide what a search lists and in which order.
#[tokio::test]
async fn profile_rules_filter_and_order_the_results() {
    let (addr, _requests) = serve_newznab(Arc::new(|_| {
        rss(&lit(&[
            (
                "Title.2024.2160p.DV.HEVC-a",
                "http://nzb.example/dv.nzb",
                9_000_000_000,
            ),
            (
                "Title.2024.720p.x264-b",
                "http://nzb.example/720.nzb",
                2_000_000_000,
            ),
            (
                "Title.2024.1080p.x264-c",
                "http://nzb.example/1080.nzb",
                4_000_000_000,
            ),
            (
                "Title.2024.1080p.x265-d",
                "http://nzb.example/hevc.nzb",
                3_000_000_000,
            ),
        ]))
    }))
    .await;
    let mut p = profile("tok", vec![]);
    p.rules = serde_json::from_str(
        r#"{"hdr":{"exclude":["dv"]},"videoCodec":{"prefer":["hevc"]},"sortOrder":["resolution"]}"#,
    )
    .expect("rules");
    let svc = service(
        ProfileConfig { profiles: vec![p] },
        IndexerConfig {
            indexers: vec![indexer("a", format!("http://{addr}/api"))],
            ..Default::default()
        },
        "",
    );
    let out = svc
        .search(
            "tok",
            "movie",
            "tt1",
            &query(&[("t", "movie"), ("imdbid", "1")]),
            &CancellationToken::new(),
            None,
            false,
            false,
        )
        .await
        .expect("outcome");
    let titles: Vec<&str> = out.candidates.iter().map(|c| c.title.as_str()).collect();
    assert_eq!(
        titles,
        [
            "Title.2024.1080p.x265-d",
            "Title.2024.1080p.x264-c",
            "Title.2024.720p.x264-b",
        ]
    );
}

/// #1256: results the rules leave out do not count towards the fallback threshold.
#[tokio::test]
async fn rules_that_leave_too_little_run_the_fallback_query() {
    let (addr, requests) = serve_newznab(Arc::new(|target| {
        if query_param(target, "q").is_none() {
            rss(&items("Show.S01E01.720p", 5))
        } else {
            rss(&items("Show.S01E01.1080p", 3))
        }
    }))
    .await;
    let mut p = profile("tok", vec![]);
    p.tv_fallback = FallbackMode::Broad;
    p.tv_fallback_min_results = 3;
    p.rules = serde_json::from_str(r#"{"resolution":{"require":["1080p"]}}"#).expect("rules");
    let svc = service(
        ProfileConfig { profiles: vec![p] },
        IndexerConfig {
            indexers: vec![indexer("a", format!("http://{addr}/api"))],
            ..Default::default()
        },
        "",
    );
    let out = svc
        .search(
            "tok",
            "series",
            "tt1:1:1",
            &query(&[("t", "tvsearch"), ("season", "1"), ("ep", "1")]),
            &CancellationToken::new(),
            Some("Show"),
            false,
            false,
        )
        .await
        .expect("outcome");
    assert!(
        requests
            .targets()
            .iter()
            .any(|t| query_param(t, "q").is_some())
    );
    assert_eq!(out.candidates.len(), 3);
}

/// #1256: results over the cap per resolution do not count towards the fallback threshold.
#[tokio::test]
async fn capped_results_do_not_satisfy_the_fallback_threshold() {
    let (addr, requests) = serve_newznab(Arc::new(|_| rss(&items("Show.S01E01.1080p", 5)))).await;
    let mut p = profile("tok", vec![]);
    p.tv_fallback = FallbackMode::Broad;
    p.tv_fallback_min_results = 3;
    p.rules = serde_json::from_str(r#"{"maxPerResolution":1}"#).expect("rules");
    let svc = service(
        ProfileConfig { profiles: vec![p] },
        IndexerConfig {
            indexers: vec![indexer("a", format!("http://{addr}/api"))],
            ..Default::default()
        },
        "",
    );
    let out = svc
        .search(
            "tok",
            "series",
            "tt1:1:1",
            &query(&[("t", "tvsearch"), ("season", "1"), ("ep", "1")]),
            &CancellationToken::new(),
            Some("Show"),
            false,
            false,
        )
        .await
        .expect("outcome");
    assert!(
        requests
            .targets()
            .iter()
            .any(|t| query_param(t, "q").is_some())
    );
    assert_eq!(out.candidates.len(), 1);
}

#[tokio::test]
async fn too_few_episode_results_are_filled_with_season_packs() {
    let (addr, requests) = serve_newznab(Arc::new(|target| {
        let season_only =
            query_param(target, "season").is_some() && query_param(target, "ep").is_none();
        if season_only {
            rss(&lit(&[
                ("Show.S01.1080p.WEB", "http://nzb.example/pack.nzb", 10),
                ("Show.S01E02.1080p", "http://nzb.example/other.nzb", 1),
                ("Show.Extras.1080p", "http://nzb.example/extras.nzb", 2),
                ("Show.S02.1080p", "http://nzb.example/s2.nzb", 3),
            ]))
        } else {
            rss(&lit(&[(
                "Show.S01E05.1080p",
                "http://nzb.example/e5.nzb",
                1,
            )]))
        }
    }))
    .await;
    let search = |minimum| {
        let mut p = profile("tok", vec![]);
        p.tv_fallback = FallbackMode::Title;
        p.tv_fallback_min_results = minimum;
        let svc = service(
            ProfileConfig { profiles: vec![p] },
            IndexerConfig {
                indexers: vec![indexer("a", format!("http://{addr}/api"))],
                ..Default::default()
            },
            "",
        );
        async move {
            let out = svc
                .search(
                    "tok",
                    "series",
                    "tt1:1:5",
                    &query(&[
                        ("t", "tvsearch"),
                        ("imdbid", "1"),
                        ("season", "1"),
                        ("ep", "5"),
                    ]),
                    &CancellationToken::new(),
                    Some("Show"),
                    false,
                    false,
                )
                .await
                .expect("outcome");
            let mut titles: Vec<String> = out.candidates.iter().map(|c| c.title.clone()).collect();
            titles.sort();
            titles
        }
    };

    assert_eq!(search(1).await, ["Show.S01E05.1080p"]);
    assert_eq!(
        requests.targets().len(),
        1,
        "enough results: no extra request"
    );

    assert_eq!(search(2).await, ["Show.S01.1080p.WEB", "Show.S01E05.1080p"]);
    let targets = requests.targets();
    let season = targets.last().expect("a request");
    assert_eq!(
        query_param(season, "imdbid").as_deref(),
        Some("1"),
        "{season}"
    );
    assert_eq!(query_param(season, "ep"), None, "{season}");
}

#[tokio::test]
async fn the_listed_hit_of_a_release_is_from_an_indexer_with_downloads_left() {
    let mut used_up = indexer("a", "http://127.0.0.1:1/api".into());
    used_up.download_limit = Some(1);
    let svc = service(
        ProfileConfig::default(),
        IndexerConfig {
            indexers: vec![used_up, indexer("b", "http://127.0.0.1:1/api".into())],
            ..Default::default()
        },
        "",
    );
    svc.hit_tracker()
        .record("a", HitType::Download, jiff::Timestamp::now())
        .await;
    let hit = |name: &str| IndexerHit {
        indexer_name: name.to_owned(),
        indexer_user_agent: String::new(),
        indexer_proxy_url: None,
        item: SearchResult {
            title: "Show.S01E01".into(),
            size: 1000,
            nzb_url: format!("http://{name}/x.nzb"),
            guid: String::new(),
            posted: None,
            usenet_date: None,
            grabs: None,
            comments: None,
            password: None,
            files: None,
            group: None,
            poster: None,
            source_indexer_name: None,
            language: None,
            subs: None,
            info_hash: None,
        },
    };
    let (merged, indexers) = svc.merge_hits(vec![hit("a"), hit("b")]).await;
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].indexer_name, "b");
    assert_eq!(indexers.get("http://b/x.nzb"), Some(&2));
}

/// A service whose `TVmaze` lookups are answered by the same stub as its indexer.
fn service_with_metadata(addr: SocketAddr) -> SearchService {
    let mut p = profile("tok", vec![]);
    p.tv_fallback = FallbackMode::Title;
    p.tv_fallback_min_results = 5;
    let cfg = ResolverConfig {
        tvmaze_base: format!("http://{addr}"),
        wikidata_base: format!("http://{addr}/sparql"),
        ..Default::default()
    };
    let settings = SearchSettings {
        profiles: ProfileConfig { profiles: vec![p] },
        indexers: IndexerConfig {
            indexers: vec![indexer("a", format!("http://{addr}/api"))],
            ..Default::default()
        },
        ..Default::default()
    };
    SearchService::new(settings, Resolvers::new(cfg))
}

async fn episode_titles(svc: &SearchService, id: &str, season: &str, ep: &str) -> Vec<String> {
    let out = svc
        .search(
            "tok",
            "series",
            id,
            &query(&[
                ("t", "tvsearch"),
                ("imdbid", "tt1"),
                ("season", season),
                ("ep", ep),
            ]),
            &CancellationToken::new(),
            Some("Show"),
            false,
            false,
        )
        .await
        .expect("outcome");
    let mut titles: Vec<String> = out.candidates.iter().map(|c| c.title.clone()).collect();
    titles.sort();
    titles
}

/// Season 1 with twelve episodes and three of season 2, aired on 2026-01-01 onwards.
fn episode_list() -> Vec<u8> {
    let episodes: Vec<String> = (1..=12)
        .map(|n| (1, n))
        .chain((1..=3).map(|n| (2, n)))
        .enumerate()
        .map(|(i, (season, number))| {
            format!(
                r#"{{"season":{season},"number":{number},"airdate":"2026-01-{:02}"}}"#,
                i + 1
            )
        })
        .collect();
    format!("[{}]", episodes.join(",")).into_bytes()
}

#[tokio::test]
async fn an_anime_episode_is_also_found_by_its_absolute_number() {
    let (addr, _requests) = serve_newznab(Arc::new(|target| {
        if target.starts_with("/lookup/shows") {
            return br#"{"id":7,"type":"Animation","genres":["Anime"]}"#.to_vec();
        }
        if target.starts_with("/sparql") {
            return br#"{"results":{"bindings":[{"imdb":{"value":"tt1"}}]}}"#.to_vec();
        }
        if target.starts_with("/shows/7/episodes") {
            return episode_list();
        }
        if query_param(target, "q").as_deref() == Some("Show 13") {
            rss(&lit(&[
                ("[Grp] Show - 13 (1080p)", "http://nzb.example/13.nzb", 1),
                ("[Grp] Show - 14 (1080p)", "http://nzb.example/14.nzb", 2),
                ("Show.Extras.1080p", "http://nzb.example/x.nzb", 3),
            ]))
        } else if query_param(target, "q").as_deref() == Some("Show") {
            rss(&lit(&[(
                "[Grp] Show - 06 (1080p)",
                "http://nzb.example/06.nzb",
                4,
            )]))
        } else {
            rss(&[])
        }
    }))
    .await;
    let svc = service_with_metadata(addr);
    assert_eq!(
        episode_titles(&svc, "tt1:2:1", "2", "1").await,
        ["[Grp] Show - 13 (1080p)"]
    );
    // Direct play asks for the same numbers, also for a `tmdb:` id.
    let ct = CancellationToken::new();
    let wanted = svc.wanted("tmdb:5:2:1", &ct).await.expect("episode");
    assert_eq!(wanted.absolute, Some(13));
    let wanted = svc.wanted("tt1:2:1", &ct).await.expect("episode");
    assert_eq!((wanted.absolute, wanted.air_date), (Some(13), None));
    // An anime id's last number is the episode; the number before it is the show.
    let wanted = svc.wanted("kitsu:123:5", &ct).await.expect("episode");
    assert_eq!(
        (wanted.season, wanted.episode, wanted.absolute),
        (1, 5, Some(5))
    );
}

#[tokio::test]
async fn a_daily_show_episode_is_also_found_by_its_air_date() {
    let (addr, requests) = serve_newznab(Arc::new(|target| {
        if target.starts_with("/lookup/shows") {
            return br#"{"id":7,"type":"Talk Show","genres":[]}"#.to_vec();
        }
        if target.starts_with("/shows/7/episodes") {
            return episode_list();
        }
        if query_param(target, "season").as_deref() == Some("2026") {
            rss(&lit(&[
                ("Show.2026.01.14.1080p", "http://nzb.example/14.nzb", 1),
                ("Show.2026.01.15.1080p", "http://nzb.example/15.nzb", 2),
            ]))
        } else {
            rss(&[])
        }
    }))
    .await;
    let svc = service_with_metadata(addr);
    assert_eq!(
        episode_titles(&svc, "tt1:2:2", "2", "2").await,
        ["Show.2026.01.14.1080p"]
    );
    let targets = requests.targets();
    let by_id = targets
        .iter()
        .find(|t| query_param(t, "season").as_deref() == Some("2026"))
        .expect("a search by date");
    assert_eq!(
        query_param(by_id, "ep").as_deref(),
        Some("01/14"),
        "{by_id}"
    );
    assert!(
        targets
            .iter()
            .any(|t| query_param(t, "q").as_deref() == Some("Show 2026 01 14")),
        "{targets:?}"
    );
}

#[tokio::test]
async fn an_anime_id_is_searched_by_its_own_number_as_the_absolute_one() {
    let (addr, requests) = serve_newznab(Arc::new(|target| {
        if target.starts_with("/dataset.json") {
            return br#"[{"type":"TV","kitsu_id":9,"tvdb_id":5,"season":{"tvdb":2}}]"#.to_vec();
        }
        match query_param(target, "q").as_deref() {
            Some("Show 13") => rss(&lit(&[(
                "[Grp] Show - 13 (1080p)",
                "http://nzb.example/13.nzb",
                1,
            )])),
            _ => rss(&[]),
        }
    }))
    .await;
    let mut p = profile("tok", vec![]);
    p.tv_fallback = FallbackMode::Title;
    let settings = SearchSettings {
        profiles: ProfileConfig { profiles: vec![p] },
        indexers: IndexerConfig {
            indexers: vec![indexer("a", format!("http://{addr}/api"))],
            ..Default::default()
        },
        ..Default::default()
    };
    let cfg = ResolverConfig {
        tvmaze_base: format!("http://{addr}"),
        wikidata_base: format!("http://{addr}/sparql"),
        kitsu_base: format!("http://{addr}/kitsu"),
        anime_lists_url: format!("http://{addr}/dataset.json"),
        ..Default::default()
    };
    let svc = SearchService::new(settings, Resolvers::new(cfg));
    let ct = CancellationToken::new();
    let params = svc
        .build_imdb_query("series", "kitsu:9:13", &ct)
        .await
        .expect("query");
    let out = svc
        .search(
            "tok",
            "series",
            "kitsu:9:13",
            &params,
            &ct,
            Some("Show"),
            false,
            false,
        )
        .await
        .expect("outcome");
    assert_eq!(
        out.candidates
            .iter()
            .map(|c| c.title.as_str())
            .collect::<Vec<_>>(),
        ["[Grp] Show - 13 (1080p)"],
        "{:?}",
        requests.targets()
    );
}

#[tokio::test]
async fn a_release_under_another_title_is_searched_for_and_passes_strict_matching() {
    let (addr, requests) = serve_newznab(Arc::new(|target| {
        if target.starts_with("/lookup/shows") {
            return br#"{"id":7,"type":"Scripted","name":"Original"}"#.to_vec();
        }
        if target.starts_with("/shows/7/akas") {
            return br#"[{"name":"SHOW","country":null},
                {"name":"Die Serie","country":{"code":"DE"}},
                {"name":"La Serie","country":{"code":"ES"}},
                {"name":"Show","country":{"code":"DE"}},
                {"name":"My Query","country":{"code":"DE"}},
                {"name":"The Program","country":null},
                {"name":"Third Name","country":null}]"#
                .to_vec();
        }
        match query_param(target, "q").as_deref() {
            Some("Die Serie") => rss(&lit(&[(
                "Die.Serie.S01E02.1080p",
                "http://nzb.example/de.nzb",
                1,
            )])),
            _ => rss(&[]),
        }
    }))
    .await;
    let mut p = profile("tok", vec![]);
    p.tv_fallback = FallbackMode::Title;
    p.preferred_audio_languages = Some(vec!["de".to_owned()]);
    let mut strict = indexer("a", format!("http://{addr}/api"));
    strict.enable_strict_matching = true;
    let settings = SearchSettings {
        profiles: ProfileConfig { profiles: vec![p] },
        indexers: IndexerConfig {
            indexers: vec![strict],
            ..Default::default()
        },
        ..Default::default()
    };
    let cfg = ResolverConfig {
        tvmaze_base: format!("http://{addr}"),
        wikidata_base: format!("http://{addr}/sparql"),
        ..Default::default()
    };
    let svc = SearchService::new(settings, Resolvers::new(cfg));

    // The client asks for "Show"; the alias of that name is not asked for twice, so both
    // places go to other names.
    assert_eq!(
        episode_titles(&svc, "tt1:1:2", "1", "2").await,
        ["Die.Serie.S01E02.1080p"]
    );
    let asked: std::collections::BTreeSet<String> = requests
        .targets()
        .iter()
        .filter(|t| t.starts_with("/api"))
        .filter_map(|t| query_param(t, "q"))
        .collect();
    // Two aliases at most, the show's own title not among them.
    assert!(asked.contains("My Query"), "{asked:?}");
    assert!(!asked.contains("The Program"), "{asked:?}");
    assert!(!asked.contains("La Serie"), "{asked:?}");
    assert!(!asked.contains("SHOW"), "{asked:?}");
}
