//! `POST /api/v1/nzb/preview`: what an NZB holds, read the way an import reads it, for the
//! overlay on upload and on indexer search results.
//!
//! It builds on the inspection handler and reuses its report, so both answer with the same
//! file and archive shapes. Nothing is queued, published or kept: the report exists for the
//! length of the request. Article availability is only sampled when the request asks for it
//! (`?probe=1`), because a sample costs provider traffic and time.

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Multipart, Query, State};
use futures_util::StreamExt as _;
use futures_util::stream;
use infinidysk_forkapi::sab;
use infinidysk_nntp::{Client, Workload};
use infinidysk_queue::names;
use infinidysk_queue::nzb::{self, Nzb};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use utoipa::{IntoParams, ToSchema};

use super::inspect::{InspectDiagnostics, InspectedArchive, InspectedFile, view};
use super::{Admin, ApiError, Fail};

/// Files one sample reads availability for.
const SAMPLE_FILES: usize = 100;
/// Articles one sample may ask about, across every file.
const SAMPLE_ARTICLES: usize = 300;
/// Article requests a sample keeps in flight.
const SAMPLE_CONCURRENCY: usize = 8;
/// Wall-clock budget of one sample.
const SAMPLE_TIMEOUT: Duration = Duration::from_secs(30);

/// One NZB to preview: an uploaded file, or a URL to fetch it from.
#[derive(ToSchema)]
#[allow(dead_code)] // OpenAPI shape only; `post_nzb_preview` reads the form fields itself.
pub(super) struct PreviewUpload {
    /// Plain, gzip or bzip2, with the size limit of a queue upload. One of `nzb` and `url`
    /// is required.
    #[schema(value_type = Option<String>, format = Binary)]
    nzb: Option<Vec<u8>>,
    /// An http(s) URL to fetch the NZB from, as `addurl` would, with the same size and
    /// address rules. One of `nzb` and `url` is required.
    url: Option<String>,
    /// Archive password for the files this NZB posts. It wins over one in `name` and over
    /// the NZB's own.
    password: Option<String>,
    /// The NZB file name an import would get, such as `Release{{password}}.nzb`: the
    /// release name and a password come from it. The uploaded file's name when absent.
    name: Option<String>,
}

/// Options of one preview.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(super) struct PreviewOptions {
    /// `1` samples article availability over the configured providers. Off by default: a
    /// sample costs provider requests and time.
    probe: Option<String>,
}

/// What an import of the NZB would publish, without queueing or publishing it. Unlike an
/// inspection it names the release and carries the sampled availability, and it follows no
/// NZB file inside the download.
#[derive(Serialize, ToSchema)]
pub(super) struct NzbPreview {
    /// The release name an import would give this NZB.
    name: String,
    /// Bytes the NZB declares for the reported files; one whose size no source states
    /// does not count.
    declared_bytes: u64,
    /// Whether the inner file list is complete, as `POST /api/v1/nzb/inspect` reports it.
    manifest_complete: bool,
    files: Vec<InspectedFile>,
    archives: Vec<InspectedArchive>,
    diagnostics: InspectDiagnostics,
    /// Null unless the request asked for it (`?probe=1`).
    #[schema(required = true)]
    availability: Option<PreviewAvailability>,
}

/// A bounded STAT sample over the configured providers. It downloads no article and says
/// nothing about the articles it did not sample.
#[derive(Serialize, ToSchema)]
#[allow(
    clippy::struct_field_names,
    reason = "API fields name what they count and what they are about"
)]
struct PreviewAvailability {
    /// Articles whose existence was asked of the providers.
    articles: u64,
    /// Files whose every sampled article answered.
    complete_files: usize,
    /// Files with at least one sampled article that every provider reported missing, by the
    /// name the NZB posts.
    missing_files: Vec<String>,
    /// Files whose sample no provider answered, so the sample says nothing about them.
    unanswered_files: Vec<String>,
    /// The sample stopped before it read every file: a limit or the time budget ended it.
    truncated: bool,
}

#[derive(Clone, Default)]
struct Tally {
    missing: u32,
    unanswered: u32,
}

fn is_on(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Fetches the NZB at `url` the way queue-from-URL does: http(s) only, under the configured
/// private-address policy, which an enabled indexer's own host is exempt from. The error never contains the URL, which may carry an indexer key.
async fn fetched(admin: &Admin, url: &str) -> Result<crate::fetch::Fetched, Fail> {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(Fail::Bad("A http(s) NZB URL is required".to_owned()));
    }
    let store = admin.config.read().await;
    let policy = crate::fetch::policy_from_settings(store.settings());
    let agent = crate::fetch::user_agent(&store.settings().search.user_agent);
    let trusted = super::indexer_host(&store.settings().indexers, url);
    drop(store);
    let fetcher = crate::fetch::Fetcher::new().map_err(|_| Fail::Internal)?;
    fetcher
        .fetch(url, &agent, &policy, trusted.as_deref())
        .await
        .map_err(Fail::Bad)
}

/// Samples article availability: the first, middle and last article of each of at most
/// [`SAMPLE_FILES`] files, at most [`SAMPLE_ARTICLES`] articles in total, a handful in flight
/// and never longer than [`SAMPLE_TIMEOUT`]. A missing article costs one request per
/// configured provider, since every provider is asked before it counts as missing.
async fn sample(client: &Client, parsed: &Nzb) -> PreviewAvailability {
    let mut picks: Vec<(usize, String)> = Vec::new();
    let mut truncated = parsed.files.len() > SAMPLE_FILES;
    for (index, file) in parsed.files.iter().take(SAMPLE_FILES).enumerate() {
        if file.segments.is_empty() {
            continue;
        }
        let last = file.segments.len() - 1;
        let mut chosen = [0, last / 2, last];
        chosen.sort_unstable();
        for pick in chosen {
            if picks.len() >= SAMPLE_ARTICLES {
                truncated = true;
                break;
            }
            let id = &file.segments[pick].id;
            if picks.iter().any(|(seen, yes)| *seen == index && yes == id) {
                continue;
            }
            picks.push((index, id.clone()));
        }
    }
    let mut answers = Vec::with_capacity(picks.len());
    let mut pending = stream::iter(picks.into_iter().map(
        |(index, id): (usize, String)| async move {
            (index, client.stat(&id, Workload::Health, None).await)
        },
    ))
    .buffer_unordered(SAMPLE_CONCURRENCY);
    let deadline = Instant::now() + SAMPLE_TIMEOUT;
    loop {
        match tokio::time::timeout_at(deadline, pending.next()).await {
            Ok(Some(answer)) => answers.push(answer),
            Ok(None) => break,
            Err(_) => {
                truncated = true;
                break;
            }
        }
    }
    let articles = u64::try_from(answers.len()).unwrap_or(u64::MAX);
    let mut tallies = vec![Tally::default(); parsed.files.len()];
    for (index, answer) in answers {
        let tally = &mut tallies[index];
        match answer {
            Ok(()) => {}
            Err(infinidysk_nntp::Error::NotFound | infinidysk_nntp::Error::InvalidArgument(_)) => {
                tally.missing += 1;
            }
            Err(_) => tally.unanswered += 1,
        }
    }
    let (mut complete_files, mut missing_files, mut unanswered_files) = (0, Vec::new(), Vec::new());
    for (file, tally) in parsed.files.iter().take(SAMPLE_FILES).zip(&tallies) {
        if tally.missing > 0 {
            missing_files.push(file.name().to_owned());
        } else if tally.unanswered > 0 {
            unanswered_files.push(file.name().to_owned());
        } else {
            complete_files += 1;
        }
    }
    PreviewAvailability {
        articles,
        complete_files,
        missing_files,
        unanswered_files,
        truncated,
    }
}

/// Reports what an import of an NZB would publish, without queueing or publishing it.
///
/// Takes the uploaded NZB or fetches it from `url`, then reads first articles, the PAR2 index
/// and archive headers through the providers, as `POST /api/v1/nzb/inspect` does, so it shows
/// in provider statistics. It does not check that every article exists. Nothing is stored,
/// queued or published, and one preview or inspection runs at a time. With `?probe=1` it
/// additionally samples article availability: up to three articles of each of at most 100
/// files, 300 articles in total, at most 30 seconds.
#[utoipa::path(post, path = "/api/v1/nzb/preview", tag = "queue",
    params(PreviewOptions),
    request_body(content = PreviewUpload, content_type = "multipart/form-data"),
    responses(
        (status = 200, body = NzbPreview),
        (status = 400, body = ApiError, description = "No NZB or URL, an NZB that does not parse, or a URL that could not be fetched"),
        (status = 409, body = ApiError, description = "A preview or inspection is already running"),
    ))]
pub(super) async fn post_nzb_preview(
    State(admin): State<Arc<Admin>>,
    Query(options): Query<PreviewOptions>,
    mut form: Multipart,
) -> Result<Json<NzbPreview>, Fail> {
    // Taken before the body is read, so a refused request buffers nothing.
    let Some(slot) = admin.queue.start_inspection() else {
        return Err(Fail::Conflict(
            "a preview or inspection is already running".to_owned(),
        ));
    };
    let probe = options.probe.as_deref().is_some_and(is_on);
    let (mut uploaded, mut url, mut password, mut name) = (None, None, None, None);
    while let Some(field) = form
        .next_field()
        .await
        .map_err(|e| Fail::Bad(e.body_text()))?
    {
        match field.name() {
            Some("nzb") => {
                let sent = field.file_name().unwrap_or_default().to_owned();
                let data = field.bytes().await.map_err(|e| Fail::Bad(e.body_text()))?;
                uploaded = Some((sent, data));
            }
            Some("url") => {
                url = Some(field.text().await.map_err(|e| Fail::Bad(e.body_text()))?);
            }
            Some("password") => {
                password = Some(field.text().await.map_err(|e| Fail::Bad(e.body_text()))?);
            }
            Some("name") => {
                name = Some(field.text().await.map_err(|e| Fail::Bad(e.body_text()))?);
            }
            _ => {}
        }
    }
    let named = name.filter(|n| !n.trim().is_empty());
    let (data, name) = if let Some((sent, data)) = uploaded {
        (data, named.unwrap_or(sent))
    } else if let Some(url) = url.filter(|u| !u.trim().is_empty()) {
        let fetched = fetched(&admin, url.trim()).await?;
        let name = named
            .or_else(|| fetched.names.first().cloned())
            .unwrap_or_else(|| "Previewed NZB".to_owned());
        (axum::body::Bytes::from(fetched.body), name)
    } else {
        return Err(Fail::Bad("no NZB file or URL was sent".to_owned()));
    };
    let file_name = sab::nzb_file_name(&name).map_err(|e| Fail::Bad(e.to_owned()))?;
    let password = password.filter(|p| !p.is_empty());
    let parsed = if probe {
        Some(
            nzb::decompress(&data)
                .and_then(|xml| nzb::parse(&xml))
                .map_err(|e| Fail::Bad(e.to_string()))?,
        )
    } else {
        None
    };
    let report = match slot.inspect(&file_name, &data, password.as_deref()).await {
        Ok(report) => report,
        Err(error @ infinidysk_queue::service::Error::Nzb(_)) => {
            return Err(Fail::Bad(error.to_string()));
        }
        Err(error) => {
            tracing::warn!(reason = %error, "could not preview an NZB");
            return Err(Fail::Internal);
        }
    };
    let declared_bytes = report.files.iter().filter_map(|file| file.size).sum();
    let inspected = view(report);
    let availability = match &parsed {
        Some(parsed) => Some(sample(&admin.client, parsed).await),
        None => None,
    };
    drop(slot);
    tracing::info!(
        files = inspected.files.len(),
        archives = inspected.archives.len(),
        complete = inspected.manifest_complete,
        probed = availability.is_some(),
        "previewed an NZB"
    );
    Ok(Json(NzbPreview {
        name: names::job_name(&file_name),
        declared_bytes,
        manifest_complete: inspected.manifest_complete,
        files: inspected.files,
        archives: inspected.archives,
        diagnostics: inspected.diagnostics,
        availability,
    }))
}
