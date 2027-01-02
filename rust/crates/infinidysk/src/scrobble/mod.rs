//! #1381: report the playback of an access link to the account its person connected.
//!
//! Direct play tells [`Scrobbling`] about each open range; one task merges them into plays
//! ([`tracker`]) and hands what is due to another that delivers it ([`send`]). Nothing on
//! the way of a playback waits for either.

pub mod accounts;
pub mod api;
pub mod mdblist;
pub mod media;
pub mod plays;
pub mod send;
pub mod service;
pub mod simkl;
pub mod tracker;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use infinidysk_db::{Db, now_ms};
use infinidysk_forkapi::Playback;
use infinidysk_profiles::SearchService;
use infinidysk_vfs::{Session, Vfs};
use serde_json::Value;
use tokio::sync::{RwLock, mpsc};
use tokio_util::sync::CancellationToken;

use crate::config::ConfigStore;
use plays::Sample;
use send::{App, Apps, Job, Sender};
use service::{Bases, Service};
use tracker::{Key, Source, Tracker};

/// How often the plays are looked at.
const TICK: Duration = Duration::from_secs(5);
/// Opens waiting to be looked at; more than this many at once are dropped.
const QUEUE: usize = 256;
/// Reports waiting to be delivered.
const OUTBOX: usize = 100;
/// How long a shutdown waits for the stops still to be sent.
const DRAIN: Duration = Duration::from_secs(5);

/// The handle direct play reports to.
#[derive(Clone)]
pub struct Scrobbling {
    tx: mpsc::Sender<Playback>,
}

impl Scrobbling {
    /// The handle and the queue [`run`] reads.
    #[must_use]
    pub fn channel() -> (Self, mpsc::Receiver<Playback>) {
        let (tx, rx) = mpsc::channel(QUEUE);
        (Self { tx }, rx)
    }

    /// Takes note of an open without waiting.
    pub fn opened(&self, playback: Playback) {
        if self.tx.try_send(playback).is_err() {
            tracing::debug!("too many plays to follow; one was left out");
        }
    }
}

struct SessionSource(Arc<Session>);

impl Source for SessionSource {
    fn sample(&self) -> Sample {
        let ms = |t: std::time::SystemTime| {
            t.duration_since(UNIX_EPOCH)
                .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        };
        Sample {
            session: self.0.id,
            opened_ms: ms(self.0.opened_at),
            closed_ms: self.0.closed_at().map(ms),
            pos: self.0.pos(),
            served: self.0.served(),
            size: self.0.size,
        }
    }
}

/// What the runner works with.
pub struct Parts {
    pub db: Db,
    pub config: Arc<RwLock<ConfigStore>>,
    pub search: Arc<SearchService>,
    pub vfs: Arc<Vfs>,
    /// The addresses of the services' APIs.
    pub bases: Bases,
}

/// The services this link reports to, each with the login it has now.
async fn logins(
    db: &Db,
    config: &RwLock<ConfigStore>,
    access_id: uuid::Uuid,
) -> Vec<(Service, i64)> {
    let apps = apps_of(config).await;
    let mut logins = Vec::new();
    for service in Service::ALL.into_iter().filter(|s| apps.has(*s)) {
        match db.scrobble_account(access_id, service.name()).await {
            Ok(Some(a)) if a.enabled && !a.disconnected => {
                logins.push((service, a.connected_at));
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(service = service.name(), reason = %e, "could not read the scrobble account");
            }
        }
    }
    logins
}

/// The apps of the settings.
pub(crate) async fn apps_of(config: &RwLock<ConfigStore>) -> Apps {
    let addon = config.read().await.settings().addon.clone();
    Apps {
        trakt: App {
            client_id: addon.trakt_client_id.trim().to_owned(),
            client_secret: addon.trakt_client_secret.0.trim().to_owned(),
        },
        simkl_client_id: addon.simkl_client_id.trim().to_owned(),
    }
}

/// Follows the opens until `cancel`, then sends the stops of what is still playing.
pub async fn run(parts: Parts, mut rx: mpsc::Receiver<Playback>, cancel: CancellationToken) {
    let (outbox, mut due) = mpsc::channel::<Job>(OUTBOX);
    let sender = Sender::new(parts.db.clone(), &parts.bases);
    let config = Arc::clone(&parts.config);
    let delivery = tokio::spawn(async move {
        while let Some(job) = due.recv().await {
            let apps = apps_of(&config).await;
            sender.deliver(&job, &apps).await;
        }
    });

    let (durations_tx, mut durations) = mpsc::channel::<(Key, Option<u64>)>(QUEUE);
    let mut follow = Follow {
        parts,
        tracker: Tracker::default(),
        media: HashMap::new(),
        durations: durations_tx,
        outbox,
    };
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = cancel.cancelled() => break,
            Some(playback) = rx.recv() => follow.open(playback, &cancel).await,
            Some((key, duration)) = durations.recv() => follow.tracker.set_duration(&key, duration),
            _ = tick.tick() => {
                let due = follow.tracker.tick(now_ms());
                follow.send(due);
            }
        }
    }
    let due = follow.tracker.stop_all(now_ms());
    follow.send(due);
    drop(follow);
    let mut delivery = delivery;
    if tokio::time::timeout(DRAIN, &mut delivery).await.is_err() {
        delivery.abort();
        tracing::warn!(
            reason = "a service did not answer in time",
            "some playback reports were not sent before the shutdown"
        );
    }
}

struct Follow {
    parts: Parts,
    tracker: Tracker,
    /// What each play is reported as, and the logins it began under.
    media: HashMap<Key, (Value, Vec<(Service, i64)>)>,
    durations: mpsc::Sender<(Key, Option<u64>)>,
    outbox: mpsc::Sender<Job>,
}

impl Follow {
    async fn open(&mut self, playback: Playback, cancel: &CancellationToken) {
        let key = Key {
            access_id: playback.access_id,
            content: format!("{}:{}", playback.content_type, playback.content_id),
        };
        if !self.tracker.contains(&key) && !self.begin(&key, &playback, cancel).await {
            return;
        }
        self.tracker
            .open(key, Box::new(SessionSource(playback.session)));
    }

    /// Whether this is a play to follow: its person connected an account and the title has
    /// an id. Starts looking for its runtime.
    async fn begin(&mut self, key: &Key, playback: &Playback, cancel: &CancellationToken) -> bool {
        let logins = logins(&self.parts.db, &self.parts.config, key.access_id).await;
        if logins.is_empty() {
            return false;
        }
        let Some(media) = media::resolve(
            &self.parts.search,
            &playback.content_type,
            &playback.content_id,
            cancel,
        )
        .await
        else {
            tracing::debug!("no id to report this title by");
            return false;
        };
        self.media.insert(key.clone(), (media, logins));
        let (vfs, meta, name, geometry_key, size) = (
            Arc::clone(&self.parts.vfs),
            Arc::clone(&playback.meta),
            playback.name.clone(),
            playback.geometry_key.clone(),
            playback.session.size,
        );
        let (durations, key) = (self.durations.clone(), key.clone());
        tokio::spawn(async move {
            let duration = infinidysk_forkapi::play::container_duration(
                &vfs,
                &meta,
                &name,
                geometry_key.as_deref(),
                size,
            )
            .await;
            let _ = durations.send((key, duration)).await;
        });
        true
    }

    fn send(&mut self, due: Vec<tracker::Due>) {
        for due in due {
            let key = Key {
                access_id: due.access_id,
                content: due.content,
            };
            let Some((media, logins)) = self.media.get(&key) else {
                continue;
            };
            for &(service, connected_at) in logins {
                let job = Job {
                    token_id: due.access_id,
                    service,
                    connected_at,
                    action: due.action,
                    media: media.clone(),
                    progress: due.progress,
                };
                if self.outbox.try_send(job).is_err() {
                    tracing::warn!(
                        service = service.name(),
                        reason = "too many reports are waiting",
                        "a playback report was dropped"
                    );
                }
            }
        }
        let live: HashSet<Key> = self
            .media
            .keys()
            .filter(|key| self.tracker.contains(key))
            .cloned()
            .collect();
        self.media.retain(|key, _| live.contains(key));
    }
}
