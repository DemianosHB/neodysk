//! Watchtower integration test that needs the binary's wired internals (`ConfigStore`,
//! Auth, preflight orchestrator, notifier) through `AppForkContext` (#73): the cycle loop
//! pauses while the benchmark gate is held. The pure unit tests live in forkapi itself.
#![allow(clippy::unwrap_used)] // Test helpers outside `#[test]` fns; panics are the assertions.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use infinidysk::auth::Auth;
use infinidysk::config::ConfigStore;
use infinidysk_core::gate::BenchmarkGate;
use infinidysk_db::Db;
use infinidysk_stream::GeometryCache;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn cycles_pause_while_the_benchmark_gate_is_held() {
    let path = std::env::temp_dir().join(format!(
        "infinidysk-watchtower-gate-{}.sqlite",
        uuid::Uuid::new_v4()
    ));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .expect("connect");
    let config = Arc::new(RwLock::new(
        ConfigStore::load(db.clone(), std::iter::empty::<(String, String)>())
            .await
            .expect("config"),
    ));
    let mut store = config.write().await;
    let mut settings = store.settings().clone();
    settings.watchtower.enabled = true;
    store.save(settings).await.expect("save");
    drop(store);
    let auth = Arc::new(
        Auth::load(db.clone(), Arc::clone(&config))
            .await
            .expect("auth"),
    );
    let notifier = Arc::new(
        infinidysk::notifications::Notifier::new(Arc::clone(&config), db.clone())
            .expect("notifier"),
    );
    let service = Arc::new(infinidysk::search::service_from_settings(
        config.read().await.settings(),
    ));
    let fork_ctx_impl = Arc::new(infinidysk::forkctx::AppForkContext::new(
        Arc::clone(&config),
        Arc::clone(&auth),
        Arc::clone(&service),
        Arc::new(infinidysk::nzb_fetch::NzbFetchCoalescer::new()),
        Arc::clone(&notifier),
    ));
    let fork_ctx = fork_ctx_impl.clone() as Arc<dyn infinidysk_forkapi::ForkContext>;
    let search =
        infinidysk_forkapi::search::build_with_service(Arc::clone(&fork_ctx), Arc::clone(&service));
    let warden = infinidysk_forkapi::warden::build(db.clone(), Arc::clone(&fork_ctx));
    let preflight = infinidysk::preflight::Orchestrator::new(infinidysk::preflight::Parts {
        config: Arc::clone(&config),
        cache: Arc::new(infinidysk::preflight::PreflightCache::new()),
        sessions: Arc::new(infinidysk::preflight::SessionRegistry::new()),
        verifier: Arc::new(infinidysk::preflight::FastVerifier::new(Arc::new(
            infinidysk_nntp::Client::new([]),
        ))),
        coalescer: Arc::new(infinidysk::nzb_fetch::NzbFetchCoalescer::new()),
        warden: Arc::clone(&warden),
        negative: Arc::new(infinidysk::preflight::CandidateNegativeCache::new()),
        search: Arc::clone(&search.service),
    });
    let gate = BenchmarkGate::new();
    fork_ctx_impl.set_preflight(Arc::clone(&preflight));
    let watchtower = infinidysk_forkapi::watchtower::build(
        fork_ctx,
        db.clone(),
        search,
        Arc::new(GeometryCache::new(Duration::from_secs(60))),
        warden,
        gate.clone(),
    )
    .await;
    let cancel = CancellationToken::new();
    let guard = gate.enter();
    let task = tokio::spawn(Arc::clone(&watchtower).run(cancel.clone()));
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(
        watchtower.cycles.load(Ordering::Relaxed),
        0,
        "cycles ran while the benchmark gate was held"
    );
    drop(guard);
    let mut resumed = false;
    for _ in 0..50 {
        if watchtower.cycles.load(Ordering::Relaxed) > 0 {
            resumed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(resumed, "no cycle ran after the gate was released");
    cancel.cancel();
    let _ = task.await;
    db.close().await;
}
