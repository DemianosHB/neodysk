//! Whether each indexer works, judged only by the requests neodysk makes anyway (#1376).
//!
//! A rejected key or account is an outage at once. Timeouts and server errors are one only
//! when they last: [`TEMPORARY_FAILURES`] in a row over [`TEMPORARY_SPAN`]. A used-up hit or
//! download limit is no fault and is never counted.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::sync::{Mutex, PoisonError, RwLock};

use infinidysk_indexer::Error;
use jiff::{SignedDuration, Timestamp};

/// Temporary failures in a row before an indexer is reported.
pub const TEMPORARY_FAILURES: u32 = 5;
/// How long those failures must span.
pub const TEMPORARY_SPAN: SignedDuration = SignedDuration::from_mins(15);

/// One failed request, as far as it says something about the indexer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The key or the account was refused.
    Account(String),
    /// Something that usually passes.
    Temporary(String),
}

/// What `error` says about the indexer. `None` when it says nothing: a used-up limit, a
/// cancelled request, or a fault of this side's settings. The reason never holds text the
/// indexer sent, which could repeat the key.
#[must_use]
pub fn classify(error: &Error) -> Option<Failure> {
    match error {
        Error::Indexer { code, .. } => code.and_then(by_code),
        Error::Refused { code, .. } => by_code(*code),
        Error::Status(status) => by_status(status.as_u16()),
        Error::Timeout(_) => Some(Failure::Temporary("it did not answer in time".to_owned())),
        Error::Transport => Some(Failure::Temporary("it could not be reached".to_owned())),
        Error::Format { .. } => Some(Failure::Temporary("it sent an invalid answer".to_owned())),
        _ => None,
    }
}

// A Newznab code says more than the HTTP status around it: some indexers answer 403 for a
// used-up limit.
fn by_code(code: u16) -> Option<Failure> {
    match code {
        100..=102 => Some(Failure::Account(format!(
            "it refused the API key or the account (Newznab code {code})"
        ))),
        _ => None,
    }
}

fn by_status(status: u16) -> Option<Failure> {
    match status {
        401 | 403 => Some(Failure::Account(format!("it answered HTTP {status}"))),
        500..=599 => Some(Failure::Temporary(format!("it answered HTTP {status}"))),
        _ => None,
    }
}

/// [`classify`] for an NZB download that answered with `status` and, in its body, perhaps a
/// Newznab error `code`.
#[must_use]
pub fn classify_download(status: u16, code: Option<u16>) -> Option<Failure> {
    code.map_or_else(|| by_status(status), by_code)
}

/// An indexer that started or stopped failing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    pub indexer: String,
    /// Why it fails; `None` when it works again.
    pub failing: Option<String>,
}

/// An indexer that is reported as failing now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failing {
    pub indexer: String,
    pub reason: String,
    pub since: Timestamp,
}

/// The value that changes with an indexer's URL or key, so its state starts over.
#[must_use]
pub fn fingerprint(url: &str, api_key: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    (url, api_key).hash(&mut hasher);
    hasher.finish()
}

#[derive(Default)]
struct State {
    fingerprint: Option<u64>,
    failures: u32,
    first_failure: Option<Timestamp>,
    reported: Option<(Timestamp, String)>,
}

type Sink = Box<dyn Fn(Alert) + Send + Sync>;

#[derive(Default)]
pub struct IndexerHealth {
    states: Mutex<HashMap<String, State>>,
    /// What [`IndexerHealth::retain`] last saw enabled; `None` until it ran.
    live: Mutex<Option<HashMap<String, u64>>>,
    sink: RwLock<Option<Sink>>,
}

impl std::fmt::Debug for IndexerHealth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IndexerHealth").finish_non_exhaustive()
    }
}

impl IndexerHealth {
    /// Where alerts go.
    pub fn set_sink(&self, sink: impl Fn(Alert) + Send + Sync + 'static) {
        *self.sink.write().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(sink));
    }

    /// Records a failed request. `fingerprint` is `None` for a path that only knows the
    /// indexer's name.
    pub fn failed(
        &self,
        indexer: &str,
        fingerprint: Option<u64>,
        failure: Failure,
        now: Timestamp,
    ) {
        // Sent under the lock, so alerts leave in the order the state changed.
        let mut states = self.lock();
        let Some(fingerprint) = self.current(indexer, fingerprint) else {
            return;
        };
        let state = state_of(&mut states, indexer, fingerprint);
        state.failures = state.failures.saturating_add(1);
        let first = *state.first_failure.get_or_insert(now);
        let reason = match failure {
            Failure::Account(reason) => Some(reason),
            Failure::Temporary(reason) => (state.failures >= TEMPORARY_FAILURES
                && now.duration_since(first) >= TEMPORARY_SPAN)
                .then_some(reason),
        };
        if let Some(reason) = reason
            && state.reported.is_none()
        {
            state.reported = Some((first, reason.clone()));
            self.send(indexer, Some(reason));
        }
        drop(states);
    }

    /// Records an answered search, which ends an outage.
    pub fn succeeded(&self, indexer: &str, fingerprint: u64) {
        let mut states = self.lock();
        let Some(fingerprint) = self.current(indexer, Some(fingerprint)) else {
            return;
        };
        self.recover(indexer, state_of(&mut states, indexer, fingerprint));
        drop(states);
    }

    /// The fingerprint the settings show for `indexer` now, for a request that knows only
    /// its name to take before it starts.
    #[must_use]
    pub fn shown(&self, indexer: &str) -> Option<u64> {
        let live = self.live.lock().unwrap_or_else(PoisonError::into_inner);
        live.as_ref()?.get(indexer).copied()
    }

    /// Records a delivered NZB, which ends an outage too. `of_request` is what
    /// [`Self::shown`] said when the download started.
    pub fn downloaded(&self, indexer: &str, of_request: Option<u64>) {
        let mut states = self.lock();
        if self.current(indexer, of_request).is_some()
            && let Some(state) = states.get_mut(indexer)
        {
            self.recover(indexer, state);
        }
        drop(states);
    }

    /// The fingerprint a request's state belongs to: its own, or for a path that only
    /// knows the name, the one the settings last showed. `None` when the request outlived
    /// its indexer's settings and so says nothing about the new ones.
    #[expect(clippy::option_option, reason = "stale and unknown are not the same")]
    fn current(&self, indexer: &str, of_request: Option<u64>) -> Option<Option<u64>> {
        let now = {
            let live = self.live.lock().unwrap_or_else(PoisonError::into_inner);
            match live.as_ref() {
                Some(live) => live.get(indexer).copied(),
                None => return Some(of_request),
            }
        }?;
        of_request
            .is_none_or(|of_request| of_request == now)
            .then_some(Some(now))
    }

    fn recover(&self, indexer: &str, state: &mut State) {
        state.failures = 0;
        state.first_failure = None;
        if state.reported.take().is_some() {
            self.send(indexer, None);
        }
    }

    /// Forgets, without a message, the indexers that are gone, disabled or have another URL
    /// or key. `live` holds the fingerprint of each enabled indexer; a state that only a
    /// download made takes it on.
    pub fn retain(&self, live: &HashMap<String, u64>) {
        let mut states = self.lock();
        *self.live.lock().unwrap_or_else(PoisonError::into_inner) = Some(live.clone());
        states.retain(|name, state| {
            live.get(name)
                .is_some_and(|now| *state.fingerprint.get_or_insert(*now) == *now)
        });
        drop(states);
    }

    #[must_use]
    pub fn failing(&self) -> Vec<Failing> {
        let mut out: Vec<Failing> = self
            .lock()
            .iter()
            .filter_map(|(indexer, state)| {
                let (since, reason) = state.reported.clone()?;
                Some(Failing {
                    indexer: indexer.clone(),
                    reason,
                    since,
                })
            })
            .collect();
        out.sort_by(|a, b| a.indexer.cmp(&b.indexer));
        out
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, State>> {
        self.states.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn send(&self, indexer: &str, failing: Option<String>) {
        if let Ok(sink) = self.sink.read()
            && let Some(sink) = sink.as_ref()
        {
            sink(Alert {
                indexer: indexer.to_owned(),
                failing,
            });
        }
    }
}

/// The state of `indexer`, started over when its URL or key changed.
fn state_of<'a>(
    states: &'a mut HashMap<String, State>,
    indexer: &str,
    fingerprint: Option<u64>,
) -> &'a mut State {
    let state = states.entry(indexer.to_owned()).or_default();
    if let Some(new) = fingerprint {
        if state.fingerprint.is_some_and(|old| old != new) {
            *state = State::default();
        }
        state.fingerprint = Some(new);
    }
    state
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn at(minute: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + minute * 60).unwrap()
    }

    fn watched() -> (IndexerHealth, Arc<Mutex<Vec<Alert>>>) {
        let health = IndexerHealth::default();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        health.set_sink(move |alert| sink.lock().unwrap().push(alert));
        (health, seen)
    }

    #[test]
    fn a_request_that_outlived_its_indexers_settings_says_nothing() {
        let (health, seen) = watched();
        health.retain(&HashMap::from([("a".to_owned(), 2)]));
        // Removed, then another key.
        health.failed("b", Some(1), Failure::Account("no".to_owned()), at(0));
        health.failed("a", Some(1), Failure::Account("no".to_owned()), at(0));
        assert_eq!(*seen.lock().unwrap(), []);
        assert_eq!(health.failing(), []);
        health.failed("a", None, Failure::Account("no".to_owned()), at(0));
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_late_answer_of_old_settings_changes_nothing() {
        let (health, seen) = watched();
        health.retain(&HashMap::from([("a".to_owned(), 1)]));
        // Only the name is known here, so the state takes the fingerprint shown now.
        health.failed("a", None, Failure::Account("no".to_owned()), at(0));
        health.retain(&HashMap::from([("a".to_owned(), 2)]));
        assert_eq!(health.failing(), []);
        health.failed("a", Some(2), Failure::Account("no".to_owned()), at(1));
        health.succeeded("a", 1);
        assert_eq!(health.failing().len(), 1);
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[test]
    fn a_download_counts_for_the_settings_it_started_under() {
        let (health, seen) = watched();
        health.retain(&HashMap::from([("a".to_owned(), 1)]));
        let started = health.shown("a");
        health.retain(&HashMap::from([("a".to_owned(), 2)]));
        health.failed("a", started, Failure::Account("no".to_owned()), at(0));
        assert_eq!(health.failing(), []);
        health.failed(
            "a",
            health.shown("a"),
            Failure::Account("no".to_owned()),
            at(1),
        );
        health.downloaded("a", started);
        assert_eq!(health.failing().len(), 1);
        health.downloaded("a", health.shown("a"));
        assert_eq!(health.failing(), []);
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    fn slow() -> Failure {
        Failure::Temporary("slow".to_owned())
    }

    #[test]
    fn a_refused_key_is_reported_once_and_at_once() {
        let (health, seen) = watched();
        for minute in 0..3 {
            health.failed("a", Some(1), Failure::Account("no".to_owned()), at(minute));
        }
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert_eq!(health.failing()[0].since, at(0));
        health.succeeded("a", 1);
        health.succeeded("a", 1);
        assert_eq!(seen.lock().unwrap().len(), 2);
        assert_eq!(seen.lock().unwrap()[1].failing, None);
        assert_eq!(health.failing(), []);
    }

    #[test]
    fn a_download_ends_an_outage_and_a_download_outage_follows_the_settings() {
        let (health, seen) = watched();
        health.failed("a", None, Failure::Account("no".to_owned()), at(0));
        health.downloaded("a", None);
        assert_eq!(seen.lock().unwrap().len(), 2, "failing, then recovered");
        assert_eq!(health.failing(), []);
        health.failed("a", None, Failure::Account("no".to_owned()), at(1));
        health.retain(&HashMap::from([("a".to_owned(), 1)]));
        assert_eq!(health.failing().len(), 1);
        health.retain(&HashMap::from([("a".to_owned(), 2)]));
        assert_eq!(health.failing(), [], "a changed key clears it");
        assert_eq!(seen.lock().unwrap().len(), 3);
    }

    #[test]
    fn searches_in_parallel_report_one_outage_once_and_in_order() {
        let (health, seen) = watched();
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for _ in 0..50 {
                        health.failed("a", Some(1), Failure::Account("no".to_owned()), at(0));
                        health.succeeded("a", 1);
                    }
                });
            }
        });
        let seen = seen.lock().unwrap();
        for (i, alert) in seen.iter().enumerate() {
            assert_eq!(
                alert.failing.is_some(),
                i % 2 == 0,
                "alert {i} out of order"
            );
        }
    }

    #[test]
    fn a_short_outage_stays_quiet_and_a_lasting_one_is_reported() {
        let (health, seen) = watched();
        for _ in 0..9 {
            health.failed("a", Some(1), slow(), at(0));
        }
        assert_eq!(*seen.lock().unwrap(), [], "many, but within a minute");
        health.succeeded("a", 1);
        for minute in [0, 5, 10, 14] {
            health.failed("a", Some(1), slow(), at(minute));
        }
        assert_eq!(*seen.lock().unwrap(), [], "under five and 15 minutes");
        health.failed("a", Some(1), slow(), at(15));
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_changed_key_or_a_removed_indexer_clears_the_state_silently() {
        let (health, seen) = watched();
        health.failed("a", Some(1), Failure::Account("no".to_owned()), at(0));
        health.failed("b", None, Failure::Account("no".to_owned()), at(0));
        health.retain(&HashMap::from([("a".to_owned(), 2), ("b".to_owned(), 9)]));
        let left: Vec<String> = health.failing().into_iter().map(|f| f.indexer).collect();
        assert_eq!(left, ["b"]);
        health.retain(&HashMap::new());
        assert_eq!(health.failing(), []);
        assert_eq!(seen.lock().unwrap().len(), 2, "no recovery message");
    }

    #[test]
    fn the_class_follows_the_newznab_code_before_the_status() {
        let refused = |status, code| Error::Refused {
            status: infinidysk_indexer::StatusCode::from_u16(status).unwrap(),
            code,
        };
        let status = |s| Error::Status(infinidysk_indexer::StatusCode::from_u16(s).unwrap());
        let indexer = |code| Error::Indexer {
            code,
            message: "secretkey".to_owned(),
        };
        let account = |e: &Error| matches!(classify(e), Some(Failure::Account(_)));
        let temporary = |e: &Error| matches!(classify(e), Some(Failure::Temporary(_)));
        assert!(account(&status(401)) && account(&status(403)));
        assert!(account(&indexer(Some(100))) && account(&indexer(Some(102))));
        assert!(account(&refused(200, 101)));
        assert!(temporary(&status(502)) && temporary(&Error::Timeout(3)));
        assert!(temporary(&Error::Transport));
        for quiet in [
            status(429),
            status(404),
            indexer(Some(500)),
            indexer(Some(501)),
            indexer(Some(200)),
            indexer(None),
            refused(403, 500),
            Error::Cancelled,
        ] {
            assert_eq!(classify(&quiet), None, "{quiet:?}");
        }
        assert!(!format!("{:?}", classify(&indexer(Some(100)))).contains("secretkey"));
    }
}
