//! Forwards NZBs that cannot be streamed to an external SABnzbd and takes the finished
//! download back (#571).
//!
//! The queue marks a job as forwarded (a `sab_forwards` row). This service sends its NZB to
//! the external SABnzbd, follows the download and, when it completes, records a `Completed`
//! history entry whose `storage` is the external completed folder as this host sees it, so
//! the Arr imports the real files like it does from any SABnzbd. It also carries deletes
//! to the external SABnzbd until that confirms them. Everything it needs survives a restart
//! in the database. A job is never dropped: when the external SABnzbd cannot be reached the
//! row backs off and stays visible with its last error.
//!
//! Only the forwarder talks to the external SABnzbd, and it never logs the URL or the key.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use infinidysk_config::SabFallback;
use infinidysk_core::JobId;
use infinidysk_db::{
    Db, DeleteTarget, Forward, ForwardDelete, ForwardState, HistoryEntry, JobStatus, QueueEntry,
    now_ms,
};
use infinidysk_queue::{Queue, QueueEvent};
use reqwest::{Client, RequestBuilder, StatusCode};
use serde_json::Value;
use tokio::sync::{Notify, watch};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

/// Longest a request to the external SABnzbd may take.
const TIMEOUT: Duration = Duration::from_secs(30);
/// Largest answer read from the external SABnzbd.
const MAX_BODY: u64 = 8 << 20;
/// Longest wait between two attempts while the external SABnzbd is unreachable, in minutes.
const BACKOFF_MINUTES: [u64; 6] = [1, 2, 4, 8, 15, 30];
/// The status the forwarder stores while the external SABnzbd does not know a job. The
/// second answer in a row ends the job: a job that just moved from its queue to its
/// history can be missing from both for a moment.
const UNKNOWN: &str = "Unknown";
/// Longest SABnzbd error text kept in `last_error`.
const MAX_ERROR: usize = 200;

/// Why one step could not finish. The text is safe to store and show: it names neither the
/// URL nor the key.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Problem(String);

impl Problem {
    fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }
}

/// How a request to the external SABnzbd failed.
enum CallError {
    /// No answer, or a server error: the request may or may not have been processed.
    Unreachable(String),
    /// The key was refused.
    Denied,
    /// The external SABnzbd answered and said no.
    Rejected(String),
}

impl From<CallError> for Problem {
    fn from(error: CallError) -> Self {
        Self(match error {
            CallError::Unreachable(reason) | CallError::Rejected(reason) => reason,
            CallError::Denied => "SABnzbd refused the API key.".to_owned(),
        })
    }
}

impl From<infinidysk_db::Error> for Problem {
    fn from(error: infinidysk_db::Error) -> Self {
        Self(format!("Could not record the result: {error}"))
    }
}

/// Milliseconds to wait after the failed attempt following `attempts` earlier ones.
fn backoff_ms(attempts: u32) -> i64 {
    let step = usize::try_from(attempts)
        .unwrap_or(usize::MAX)
        .min(BACKOFF_MINUTES.len() - 1);
    i64::try_from(Duration::from_mins(BACKOFF_MINUTES[step]).as_millis()).unwrap_or(i64::MAX)
}

/// The external SABnzbd.
struct Remote {
    client: Client,
    url: String,
    key: String,
}

impl Remote {
    fn new(settings: &SabFallback) -> Result<Self, Problem> {
        let host = reqwest::Url::parse(&settings.url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_owned))
            .ok_or_else(|| Problem::new("The SABnzbd URL is not valid."))?;
        let client = infinidysk_http::client(&infinidysk_http::Options {
            host: &host,
            skip_tls_verification: false,
            proxy: None,
            guard: None,
        })
        .map_err(|error| Problem::new(error.to_string()))?;
        Ok(Self {
            client,
            url: format!("{}/api", settings.url.trim_end_matches('/')),
            key: settings.api_key.0.clone(),
        })
    }

    fn request(&self, post: bool, mode: &str) -> RequestBuilder {
        let builder = if post {
            self.client.post(&self.url)
        } else {
            self.client.get(&self.url)
        };
        builder.query(&[("mode", mode), ("output", "json"), ("apikey", &self.key)])
    }

    async fn get(&self, mode: &str, params: &[(&str, &str)]) -> Result<Value, CallError> {
        Self::send(self.request(false, mode).query(params)).await
    }

    /// Adds `nzb` as `file_name`. Returns the new `nzo_id`.
    async fn add(
        &self,
        job: &QueueEntry,
        file_name: &str,
        nzb: &[u8],
    ) -> Result<String, CallError> {
        let boundary = format!("neodysk-{}", uuid::Uuid::now_v7().simple());
        let file_name: String = file_name
            .chars()
            .filter(|c| !c.is_control() && *c != '"' && *c != '\\')
            .collect();
        let mut body = Vec::with_capacity(nzb.len() + 256);
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"name\"; \
                 filename=\"{file_name}\"\r\nContent-Type: application/x-nzb\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(nzb);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let priority = match job.priority {
            -1 => "-1",
            1 => "1",
            2 => "2",
            _ => "0",
        };
        let answer = Self::send(
            self.request(true, "addfile")
                .query(&[
                    ("cat", job.category.as_str()),
                    ("nzbname", job.job_name.as_str()),
                    ("priority", priority),
                ])
                .header(
                    reqwest::header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(body),
        )
        .await?;
        answer
            .get("nzo_ids")
            .and_then(Value::as_array)
            .and_then(|ids| ids.first())
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| CallError::Rejected("SABnzbd did not accept the NZB.".to_owned()))
    }

    async fn send(request: RequestBuilder) -> Result<Value, CallError> {
        let response = request.timeout(TIMEOUT).send().await.map_err(|error| {
            CallError::Unreachable(
                if error.is_timeout() {
                    "SABnzbd did not answer in time."
                } else if error.is_connect() {
                    "Could not connect to SABnzbd."
                } else {
                    "The request to SABnzbd failed."
                }
                .to_owned(),
            )
        })?;
        let status = response.status();
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(CallError::Denied);
        }
        if status.is_server_error() {
            return Err(CallError::Unreachable(format!(
                "SABnzbd answered with HTTP {}.",
                status.as_u16()
            )));
        }
        if !status.is_success() {
            return Err(CallError::Rejected(format!(
                "SABnzbd answered with HTTP {}.",
                status.as_u16()
            )));
        }
        let body = infinidysk_http::read_bounded(response, MAX_BODY)
            .await
            .map_err(|_| {
                CallError::Unreachable("SABnzbd's answer could not be read.".to_owned())
            })?;
        let value: Value = serde_json::from_slice(&body)
            .map_err(|_| CallError::Rejected("SABnzbd's answer is not JSON.".to_owned()))?;
        if value.get("status").and_then(Value::as_bool) == Some(false) {
            let message = value.get("error").and_then(Value::as_str).unwrap_or("");
            if message.to_lowercase().contains("api key") {
                return Err(CallError::Denied);
            }
            let message: String = message.chars().take(MAX_ERROR).collect();
            return Err(CallError::Rejected(if message.is_empty() {
                "SABnzbd refused the request.".to_owned()
            } else {
                format!("SABnzbd: {message}")
            }));
        }
        Ok(value)
    }
}

/// The slots of `answer[list]`.
fn slots<'a>(answer: &'a Value, list: &str) -> &'a [Value] {
    answer
        .get(list)
        .and_then(|l| l.get("slots"))
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn text<'a>(slot: &'a Value, key: &str) -> &'a str {
    slot.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// SABnzbd reports sizes as strings or numbers.
fn number(slot: &Value, key: &str) -> Option<f64> {
    match slot.get(key)? {
        Value::String(s) => s.trim().parse().ok(),
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

/// Download progress of a queue `slot`, `0..=1000`.
fn permille(slot: &Value) -> Option<i32> {
    let total = number(slot, "mb")?;
    let left = number(slot, "mbleft")?;
    if total <= 0.0 {
        return None;
    }
    #[allow(clippy::cast_possible_truncation)] // Clamped to 0..=1000 first.
    Some(((total - left) / total * 1000.0).clamp(0.0, 1000.0).round() as i32)
}

/// The folder the external SABnzbd reported as this host sees it. `None` when `storage` is
/// not inside the remote completed folder.
fn map_storage(storage: &str, remote: &str, local: &str) -> Option<String> {
    let remote = remote.trim_end_matches('/');
    let local = local.trim_end_matches('/');
    let rest = storage.strip_prefix(remote)?;
    if !rest.is_empty() && !rest.starts_with('/') {
        return None;
    }
    if rest.split('/').any(|part| part == "..") {
        return None;
    }
    Some(format!("{local}{rest}"))
}

/// Runs the forwarding and the deletes against the external SABnzbd.
pub struct Forwarder {
    db: Db,
    queue: Arc<Queue>,
    settings: watch::Receiver<SabFallback>,
    wake: Notify,
    /// The last warning per job or external id, so a state change logs once.
    warned: Mutex<HashMap<String, String>>,
}

impl Forwarder {
    #[must_use]
    pub fn new(db: Db, queue: Arc<Queue>, settings: watch::Receiver<SabFallback>) -> Self {
        Self {
            db,
            queue,
            settings,
            wake: Notify::new(),
            warned: Mutex::default(),
        }
    }

    /// Runs the next round now instead of when the poll interval ends.
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    /// Works until `cancel` fires: a round every `poll_interval_s`, sooner when woken or
    /// when the settings change.
    pub async fn run(&self, cancel: CancellationToken) {
        let mut changed = self.settings.clone();
        loop {
            self.tick(now_ms()).await;
            let every = Duration::from_secs(u64::from(self.settings.borrow().poll_interval_s));
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(every) => {}
                () = self.wake.notified() => {}
                _ = changed.changed() => {}
            }
        }
    }

    /// One round at `now` (Unix milliseconds): owed deletes first, then every due forward.
    pub async fn tick(&self, now: i64) {
        let settings = self.settings.borrow().clone();
        let remote = if settings.enabled() {
            Remote::new(&settings)
        } else {
            Err(Problem::new("SABnzbd fallback is not configured."))
        };
        self.deletes(&remote, now).await;
        self.forwards(&settings, &remote, now).await;
    }

    /// Logs `problem` for `key` once per change.
    fn warn(&self, key: &str, what: &str, problem: &Problem) {
        let mut warned = self.warned.lock().unwrap_or_else(PoisonError::into_inner);
        if warned.get(key) != Some(&problem.0) {
            warn!(target_id = key, reason = %problem.0, "{what}");
            warned.insert(key.to_owned(), problem.0.clone());
        }
    }

    fn recovered(&self, key: &str, what: &str) {
        let removed = self
            .warned
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key);
        if removed.is_some() {
            info!(target_id = key, "{what}");
        }
    }

    async fn deletes(&self, remote: &Result<Remote, Problem>, now: i64) {
        let due = match self.db.due_forward_deletes(now).await {
            Ok(due) => due,
            Err(error) => {
                warn!(reason = %error, "could not read the deletes owed to SABnzbd");
                return;
            }
        };
        for owed in due {
            let result = match remote {
                Ok(remote) => self.delete(remote, &owed).await,
                Err(problem) => Err(problem.clone()),
            };
            let key = format!("delete:{}", owed.external_id);
            match result {
                Ok(()) => {
                    self.recovered(&key, "SABnzbd confirmed the delete");
                    if let Err(error) = self.db.forward_delete_done(&owed.external_id).await {
                        warn!(reason = %error, "could not record a finished SABnzbd delete");
                    }
                }
                Err(problem) => {
                    self.warn(
                        &key,
                        "could not delete a forwarded job at SABnzbd; retrying",
                        &problem,
                    );
                    let next = now.saturating_add(backoff_ms(owed.attempts));
                    if let Err(error) = self
                        .db
                        .forward_delete_backoff(&owed.external_id, &problem.0, next)
                        .await
                    {
                        warn!(reason = %error, "could not record a failed SABnzbd delete");
                    }
                }
            }
        }
    }

    /// Deletes one id at the external SABnzbd. Only ids stored by `NeoDysk` reach this point.
    async fn delete(&self, remote: &Remote, owed: &ForwardDelete) -> Result<(), Problem> {
        let files = if owed.del_files { "1" } else { "0" };
        let call = |mode: &'static str, files: &'static str| {
            let id = owed.external_id.clone();
            async move {
                match remote
                    .get(
                        mode,
                        &[("name", "delete"), ("value", &id), ("del_files", files)],
                    )
                    .await
                {
                    // An id SABnzbd does not know is already gone.
                    Err(CallError::Rejected(message))
                        if message.to_lowercase().contains("not found") =>
                    {
                        Ok(())
                    }
                    other => other.map(drop),
                }
            }
        };
        if owed.target == DeleteTarget::Queue {
            call("queue", "1").await?;
        }
        // A job that finished meanwhile moved to the history; its files go too.
        let files = if owed.target == DeleteTarget::Queue {
            "1"
        } else {
            files
        };
        call("history", files).await?;
        Ok(())
    }

    async fn forwards(&self, settings: &SabFallback, remote: &Result<Remote, Problem>, now: i64) {
        let due = match self.db.due_forwards(now).await {
            Ok(due) => due,
            Err(error) => {
                warn!(reason = %error, "could not read the forwarded jobs");
                return;
            }
        };
        if due.is_empty() {
            return;
        }
        let queued: HashMap<JobId, QueueEntry> = match self.db.queue().await {
            Ok(queued) => queued.into_iter().map(|job| (job.id, job)).collect(),
            Err(error) => {
                warn!(reason = %error, "could not read the queue");
                return;
            }
        };
        for forward in due {
            let Some(job) = queued.get(&forward.job) else {
                continue;
            };
            let result = match remote {
                Ok(remote) => self.step(remote, settings, &forward, job, now).await,
                Err(problem) => Err(problem.clone()),
            };
            let key = format!("job:{}", forward.job);
            match result {
                Ok(()) => self.recovered(&key, "SABnzbd answers again"),
                Err(problem) => {
                    self.warn(
                        &key,
                        "could not reach SABnzbd for a forwarded job; retrying",
                        &problem,
                    );
                    let next = now.saturating_add(backoff_ms(forward.attempts));
                    if let Err(error) = self.db.forward_backoff(forward.job, &problem.0, next).await
                    {
                        warn!(reason = %error, "could not record a failed forward attempt");
                    }
                }
            }
        }
    }

    async fn step(
        &self,
        remote: &Remote,
        settings: &SabFallback,
        forward: &Forward,
        job: &QueueEntry,
        now: i64,
    ) -> Result<(), Problem> {
        match forward.state {
            ForwardState::Sending => self.send(remote, forward, job, now).await,
            ForwardState::Sent | ForwardState::Importing => {
                self.poll(remote, settings, forward, job).await
            }
        }
    }

    /// Sends the NZB, after looking for a copy an earlier, unanswered send left behind.
    async fn send(
        &self,
        remote: &Remote,
        forward: &Forward,
        job: &QueueEntry,
        now: i64,
    ) -> Result<(), Problem> {
        if forward.attempts > 0
            && let Some(id) = self.already_there(remote, forward, job).await?
        {
            info!(job = %job.id, external_id = %id, "SABnzbd already holds the forwarded NZB");
            self.db.forward_sent(job.id, &id, now).await?;
            return Ok(());
        }
        let raw = self
            .db
            .blob(job.nzb_blob)
            .await?
            .ok_or_else(|| Problem::new("The NZB is missing from storage."))?;
        let xml = infinidysk_core::blob::decode_nzb(&raw)
            .map_err(|error| Problem::new(format!("The stored NZB cannot be read: {error}")))?;
        // The NZB bytes go over, never the source URL: it can hold an indexer key.
        let id = remote.add(job, &job.file_name, &xml).await?;
        info!(job = %job.id, external_id = %id, "forwarded an unstreamable NZB to SABnzbd");
        self.db.forward_sent(job.id, &id, now).await?;
        Ok(())
    }

    /// The `nzo_id` of a slot an unanswered send created: same name and category, and in
    /// the history not older than the forward.
    async fn already_there(
        &self,
        remote: &Remote,
        forward: &Forward,
        job: &QueueEntry,
    ) -> Result<Option<String>, Problem> {
        #[allow(clippy::cast_precision_loss)] // Milliseconds since 1970 fit f64 exactly.
        let created = forward.created_at as f64;
        let same = |slot: &Value, name: &str, category: &str| {
            text(slot, name).eq_ignore_ascii_case(&job.job_name)
                && text(slot, category).eq_ignore_ascii_case(&job.category)
        };
        // SABnzbd versions differ in which of these hold the job name and which the
        // uploaded file name, so any of them may match either; the category must too.
        let queued = |slot: &Value| {
            text(slot, "cat").eq_ignore_ascii_case(&job.category)
                && ["filename", "nzb_name", "nzbname"].iter().any(|field| {
                    let value = text(slot, field);
                    value.eq_ignore_ascii_case(&job.job_name)
                        || value.eq_ignore_ascii_case(&job.file_name)
                })
        };
        let queue = remote.get("queue", &[("search", &job.job_name)]).await?;
        if let Some(slot) = slots(&queue, "queue").iter().find(|slot| queued(slot)) {
            return Ok(Some(text(slot, "nzo_id").to_owned()).filter(|id| !id.is_empty()));
        }
        let history = remote.get("history", &[("search", &job.job_name)]).await?;
        Ok(slots(&history, "history")
            .iter()
            .filter(|slot| same(slot, "name", "category"))
            .filter(|slot| {
                // Unix seconds against the forward's Unix milliseconds.
                number(slot, "completed").is_some_and(|secs| secs * 1000.0 >= created)
            })
            .map(|slot| text(slot, "nzo_id").to_owned())
            .find(|id| !id.is_empty()))
    }

    /// Follows a sent job: its queue slot while it downloads, its history slot after.
    async fn poll(
        &self,
        remote: &Remote,
        settings: &SabFallback,
        forward: &Forward,
        job: &QueueEntry,
    ) -> Result<(), Problem> {
        let id = forward
            .external_id
            .as_deref()
            .ok_or_else(|| Problem::new("The forwarded job has no SABnzbd id."))?;
        let queue = remote.get("queue", &[("nzo_ids", id)]).await?;
        if let Some(slot) = slots(&queue, "queue")
            .iter()
            .find(|slot| text(slot, "nzo_id") == id)
        {
            let status = text(slot, "status");
            self.db
                .forward_progress(
                    job.id,
                    if status.is_empty() { "Queued" } else { status },
                    permille(slot),
                )
                .await?;
            return Ok(());
        }
        let history = remote.get("history", &[("nzo_ids", id)]).await?;
        let Some(slot) = slots(&history, "history")
            .iter()
            .find(|slot| text(slot, "nzo_id") == id)
        else {
            if forward.external_status.as_deref() == Some(UNKNOWN) {
                return self
                    .finish(
                        job,
                        forward,
                        id,
                        Err("removed from the external SABnzbd".to_owned()),
                    )
                    .await;
            }
            self.db.forward_progress(job.id, UNKNOWN, None).await?;
            return Ok(());
        };
        match text(slot, "status") {
            "Completed" => {
                let storage = text(slot, "storage");
                let local = map_storage(
                    storage,
                    &settings.completed_dir_remote,
                    &settings.completed_dir_local,
                )
                .ok_or_else(|| {
                    Problem::new(format!(
                        "SABnzbd finished, but {storage:?} is not under the configured completed folder."
                    ))
                })?;
                if tokio::fs::metadata(&local).await.is_err() {
                    return Err(Problem::new(format!(
                        "SABnzbd finished, but {local:?} is not reachable from this host."
                    )));
                }
                self.db.forward_importing(job.id).await?;
                self.finish(job, forward, id, Ok(local)).await
            }
            "Failed" => {
                let message = text(slot, "fail_message");
                let message = if message.is_empty() {
                    "the download failed".to_owned()
                } else {
                    message.chars().take(MAX_ERROR * 2).collect()
                };
                self.finish(job, forward, id, Err(message)).await
            }
            other => {
                self.db
                    .forward_progress(
                        job.id,
                        if other.is_empty() { "Queued" } else { other },
                        Some(1000),
                    )
                    .await?;
                Ok(())
            }
        }
    }

    /// Moves the job to history: `Ok(storage)` completed, `Err(message)` failed.
    async fn finish(
        &self,
        job: &QueueEntry,
        forward: &Forward,
        external_id: &str,
        outcome: Result<String, String>,
    ) -> Result<(), Problem> {
        let now = now_ms();
        let seconds = now.saturating_sub(forward.created_at).max(0) / 1000;
        let (status, storage, fail_message) = match &outcome {
            Ok(local) => (JobStatus::Completed, Some(local.clone()), None),
            Err(message) => (JobStatus::Failed, None, Some(format!("SABnzbd: {message}"))),
        };
        let entry = HistoryEntry {
            id: job.id,
            created_at: now,
            file_name: job.file_name.clone(),
            job_name: job.job_name.clone(),
            category: job.category.clone(),
            status,
            total_bytes: job.total_bytes,
            download_seconds: i32::try_from(seconds).unwrap_or(i32::MAX),
            fail_message,
            download_dir: None,
            nzb_blob: Some(job.nzb_blob),
            storage,
            indexer_name: job.indexer_name.clone(),
            external_id: Some(external_id.to_owned()),
        };
        if self.db.finish_job(&entry, &[], &[], &[], &[]).await? {
            self.queue.emit(QueueEvent::ForwardFinished {
                job: job.id,
                ok: outcome.is_ok(),
                name: self.queue.take_report_name(job.id),
            });
            self.queue.history_changed();
            info!(job = %job.id, external_id, ok = outcome.is_ok(), "forwarded job finished");
        }
        Ok(())
    }
}
