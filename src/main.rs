// Copyright AI-Catalog Contributors (https://github.com/Agent-Card/ai-catalog-explorer)
// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

mod directory;
mod fetch;
mod import;
mod index;
mod inspect;

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ai_catalog::AiCatalog;
use ai_catalog_discover::{Discovery, Error, Fetcher, discover_with};
use ai_catalog_validate::{Diagnostic, Options, Outcome, Verification, validate, verify};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Query, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use directory::{DirApi, Directory as _};
use fetch::{Evidence, Guarded, Hop, Tracing};
use index::{Index, Query as IndexQuery, Record};
use inspect::Inspection;

const INDEX: &str = include_str!("../static/index.html");
const DISCOVER: &str = include_str!("../static/discover.html");
const CATALOGS: &str = include_str!("../static/catalogs.html");
const CATALOGS_SCRIPT: &str = include_str!("../static/catalogs.js");
const SEEDS: &str = include_str!("../data/seeds.txt");
const PUBLISH: &str = include_str!("../static/publish.html");
const STYLE: &str = include_str!("../static/style.css");
const SCRIPT: &str = include_str!("../static/discover.js");
const PUBLISH_SCRIPT: &str = include_str!("../static/publish.js");
const THEME: &str = include_str!("../static/theme.js");
const LOGO: &[u8] = include_bytes!("../static/logo.png");
const MAX_INPUT: usize = 300;
const MAX_URL: usize = 2048;
const MAX_CONCURRENT: usize = 8;
const MAX_EVIDENCE_FETCHES: usize = 12;
const MAX_RAW_BYTES: usize = 512 * 1024;
const MAX_DRAFT_BYTES: usize = 256 * 1024;
/// Defaults of `EXPLORER_REFRESH_SECONDS` and `EXPLORER_CRAWL_SECONDS`.
const REFRESH_AFTER: u64 = 24 * 60 * 60;
const CRAWL_PAUSE: u64 = 60 * 60;
/// A catalog that was not found is checked again this soon, or at the refresh if that is sooner.
const RETRY_AFTER: u64 = 60 * 60;
/// Scan reports the index page reads from Directory at once.
const MAX_SCAN_PULLS: usize = 8;

struct App {
    fetcher: Guarded,
    slots: Semaphore,
    index: Index,
    /// Set when `DIRECTORY_GATEWAY_URL` names a Directory.
    directory_configured: bool,
    /// `None` when Directory is off, or its URL could not be used.
    directory: Option<DirApi>,
    pages: Pages,
}

/// The pages, pointing to the host's own catalog when `HOST_CATALOG_URL` is set. They are
/// `Bytes`, so a response shares the page instead of copying it.
struct Pages {
    index: Bytes,
    discover: Bytes,
    publish: Bytes,
    catalogs: Bytes,
    /// The `Link` header sent with every page.
    link: Option<HeaderValue>,
}

impl Pages {
    fn new(host_catalog: Option<&str>) -> Self {
        let element = host_catalog.map(|url| {
            format!(
                "<link rel=\"ai-catalog\" href=\"{}\" type=\"application/ai-catalog+json\">\n</head>",
                url.replace('&', "&amp;")
            )
        });
        let page = |html: &'static str| match &element {
            Some(element) => Bytes::from(html.replacen("</head>", element, 1)),
            None => Bytes::from_static(html.as_bytes()),
        };
        Self {
            index: page(INDEX),
            discover: page(DISCOVER),
            publish: page(PUBLISH),
            catalogs: page(CATALOGS),
            link: host_catalog.map(|url| {
                HeaderValue::from_str(&format!(
                    "<{url}>; rel=\"ai-catalog\"; type=\"application/ai-catalog+json\""
                ))
                .expect("checked by host_catalog_url")
            }),
        }
    }

    fn respond(&self, html: &Bytes) -> Response {
        let mut response = Html(html.clone()).into_response();
        if let Some(link) = &self.link {
            response.headers_mut().insert(header::LINK, link.clone());
        }
        response
    }
}

/// Where the explorer serves its own AI Catalog.
const OWN_CATALOG_PATH: &str = "/.well-known/ai-catalog.json";

/// The explorer's own AI Catalog: each catalog the index found, as an entry that links it.
fn own_catalog(index: &Index) -> serde_json::Value {
    let entries: Vec<serde_json::Value> = index
        .found_catalogs()
        .into_iter()
        .map(|(name, url)| {
            serde_json::json!({
                "identifier": url,
                "displayName": name,
                "type": index::CATALOG_TYPE,
                "url": url,
            })
        })
        .collect();
    serde_json::json!({
        "specVersion": "0.9",
        "host": { "displayName": "AI Catalog Explorer" },
        "entries": entries,
    })
}

/// `HOST_CATALOG_URL`, if set: a path on this host or an `https` URL that is safe to put
/// in a header and an attribute.
fn host_catalog_url(value: Option<&str>) -> Result<Option<&str>, String> {
    let Some(url) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let path = url.starts_with('/') && !url.starts_with("//");
    let safe = url
        .chars()
        .all(|c| c.is_ascii_graphic() && !matches!(c, '<' | '>' | '"' | '\'' | '\\' | '`'));
    if (path || url.starts_with("https://")) && safe {
        Ok(Some(url))
    } else {
        Err(format!(
            "HOST_CATALOG_URL must be a path such as /.well-known/ai-catalog.json or an https URL, without spaces, quotes or angle brackets: {url}"
        ))
    }
}

#[derive(Deserialize)]
struct Params {
    domain: String,
}

#[derive(Deserialize)]
struct InspectParams {
    url: String,
    #[serde(rename = "type", default)]
    media_type: String,
    digest: Option<String>,
}

#[derive(Serialize)]
struct Report {
    input: String,
    found: bool,
    outcome: String,
    method: Option<&'static str>,
    url: Option<String>,
    spec_version: Option<String>,
    host: Option<String>,
    entries: Vec<EntryView>,
    trust: Option<TrustView>,
    hints: Vec<String>,
    /// The document as served, cut at `MAX_RAW_BYTES`.
    raw: Option<String>,
    raw_truncated: bool,
    trace: Vec<Hop>,
    /// What the index adds for a catalog it holds.
    #[serde(skip_serializing_if = "Option::is_none")]
    summary: Option<Summary>,
}

/// A catalog the index holds: the sub-catalogs it links, and Directory's scan
/// of its entries and theirs, rolled up as on the catalogs page.
#[derive(Serialize)]
struct Summary {
    /// How many sub-catalogs this catalog links. Directory scans their entries with it.
    sub_catalogs: usize,
    /// The artifact entries of this catalog.
    artifacts: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    scan: Option<directory::CatalogScan>,
}

#[derive(Serialize)]
struct EntryView {
    identifier: String,
    display_name: Option<String>,
    entry_type: String,
    url: Option<String>,
    inline: bool,
    nested: bool,
    digest: Option<String>,
    /// What an inline artifact is, summarized without a fetch.
    inspection: Option<Inspection>,
    publisher_endorsed: bool,
    manifests: Vec<ManifestView>,
    artifact: Option<Check>,
    /// Directory security scan for this entry. Absent when Directory is off,
    /// the record has no scan, or the reports could not be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    scan: Option<directory::ScanView>,
    /// For a catalog the explorer has not indexed: the indexed catalog in
    /// which Directory scanned this same entry.
    #[serde(skip_serializing_if = "Option::is_none")]
    scan_via: Option<String>,
    /// The entry's version, to match a scan by.
    #[serde(skip)]
    version: Option<String>,
}

#[derive(Serialize)]
struct TrustView {
    level: String,
    valid: bool,
    errors: Vec<Issue>,
    warnings: Vec<Issue>,
    catalog_signature: Option<Check>,
    catalog_authorized: bool,
}

#[derive(Serialize)]
struct Issue {
    code: String,
    path: String,
    message: String,
}

#[derive(Serialize)]
struct ManifestView {
    contributor: String,
    signer: Option<String>,
    publisher: bool,
    signature: Option<Check>,
    release: Option<Check>,
}

/// `status` is `verified`, `failed` or `unverifiable`.
#[derive(Serialize)]
struct Check {
    status: &'static str,
    reason: Option<String>,
}

impl From<&Outcome> for Check {
    fn from(outcome: &Outcome) -> Self {
        let (status, reason) = match outcome {
            Outcome::Verified => ("verified", None),
            Outcome::Failed(reason) => ("failed", Some(reason.clone())),
            Outcome::Unverifiable(reason) => ("unverifiable", Some(reason.clone())),
        };
        Self { status, reason }
    }
}

impl From<&Diagnostic> for Issue {
    fn from(d: &Diagnostic) -> Self {
        Self {
            code: d.code.to_string(),
            path: d.path.clone(),
            message: d.message.clone(),
        }
    }
}

/// The blocking client must be created and dropped outside the async runtime.
fn main() {
    let fetcher = Guarded::new().expect("cannot create the HTTP client");
    let index = Index::load(std::env::var("INDEX_FILE").unwrap_or_else(|_| "index.json".into()));
    // Unset, the pages point to the explorer's own catalog.
    let host_catalog =
        std::env::var("HOST_CATALOG_URL").unwrap_or_else(|_| OWN_CATALOG_PATH.to_string());
    let pages = Pages::new(host_catalog_url(Some(&host_catalog)).unwrap_or_else(|e| panic!("{e}")));

    tokio::runtime::Runtime::new()
        .expect("cannot start the runtime")
        .block_on(async move {
            let (directory_configured, directory) = DirApi::from_env();
            let app = Arc::new(App {
                fetcher,
                slots: Semaphore::new(MAX_CONCURRENT),
                index,
                directory_configured,
                directory,
                pages,
            });
            let crawler = Arc::clone(&app);
            std::thread::spawn(move || crawl(&crawler));
            serve(app).await;
        });
}

async fn serve(app: Arc<App>) {
    let router = Router::new()
        .route(
            "/",
            get(|State(app): State<Arc<App>>| async move { app.pages.respond(&app.pages.index) }),
        )
        .route(
            "/discover",
            get(
                |State(app): State<Arc<App>>| async move { app.pages.respond(&app.pages.discover) },
            ),
        )
        .route(
            "/publish",
            get(|State(app): State<Arc<App>>| async move { app.pages.respond(&app.pages.publish) }),
        )
        .route(
            "/catalogs",
            get(
                |State(app): State<Arc<App>>| async move { app.pages.respond(&app.pages.catalogs) },
            ),
        )
        .route(
            "/style.css",
            get(|| async { ([(header::CONTENT_TYPE, "text/css")], STYLE) }),
        )
        .route(
            "/discover.js",
            get(|| async { ([(header::CONTENT_TYPE, "text/javascript")], SCRIPT) }),
        )
        .route(
            "/catalogs.js",
            get(|| async { ([(header::CONTENT_TYPE, "text/javascript")], CATALOGS_SCRIPT) }),
        )
        .route(
            "/publish.js",
            get(|| async { ([(header::CONTENT_TYPE, "text/javascript")], PUBLISH_SCRIPT) }),
        )
        .route(
            "/theme.js",
            get(|| async { ([(header::CONTENT_TYPE, "text/javascript")], THEME) }),
        )
        .route(
            "/favicon.ico",
            get(|| async {
                (
                    [
                        (header::CONTENT_TYPE, "image/png"),
                        (header::CACHE_CONTROL, "no-cache"),
                    ],
                    LOGO,
                )
            }),
        )
        .route(
            "/logo.png",
            get(|| async {
                (
                    [
                        (header::CONTENT_TYPE, "image/png"),
                        (header::CACHE_CONTROL, "no-cache"),
                    ],
                    LOGO,
                )
            }),
        )
        .route(
            OWN_CATALOG_PATH,
            get(|State(app): State<Arc<App>>| async move {
                (
                    [
                        (header::CONTENT_TYPE, "application/ai-catalog+json"),
                        (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
                    ],
                    own_catalog(&app.index).to_string(),
                )
            }),
        )
        .route("/api/discover", get(discover))
        .route("/api/inspect", get(inspect_entry))
        .route("/api/index", get(search_index))
        .route("/api/index/submit", post(submit_catalog))
        .route(
            "/api/validate",
            post(check_draft).layer(DefaultBodyLimit::max(MAX_DRAFT_BYTES)),
        )
        .layer(middleware::from_fn(security_headers))
        .with_state(app);
    let bind = std::env::var("BIND").unwrap_or_else(|_| "127.0.0.1:8080".into());
    let listener = tokio::net::TcpListener::bind(&bind)
        .await
        .unwrap_or_else(|e| panic!("cannot listen on {bind}: {e}"));
    println!("AI Catalog Explorer on http://{bind}");
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .unwrap();
}

/// Resolves on SIGINT or SIGTERM, so a stop does not wait for the kill.
///
/// As PID 1 in a container the process gets no default action for SIGTERM:
/// without a handler the signal is ignored. Requests in progress finish first.
/// The index is saved by rename, so stopping between saves loses nothing.
async fn shutdown_signal() {
    let interrupt = async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            eprintln!("warning: cannot listen for SIGINT: {error}");
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut terminate) => {
                terminate.recv().await;
            }
            Err(error) => {
                eprintln!("warning: cannot listen for SIGTERM: {error}");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = interrupt => {}
        () = terminate => {}
    }
    println!("Shutting down");
}

async fn security_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; style-src 'self'; script-src 'self'; connect-src 'self'; img-src 'self'",
        ),
    );
    response
}

async fn discover(
    State(app): State<Arc<App>>,
    Query(params): Query<Params>,
) -> Result<Json<Report>, (StatusCode, &'static str)> {
    // A nested catalog is opened by its URL, which can be longer than a domain.
    if params.domain.len() > MAX_URL {
        return Err((StatusCode::BAD_REQUEST, "that input is too long"));
    }
    let permit = app.slots.try_acquire().map_err(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "busy, try again in a moment",
        )
    })?;
    let input = params.domain;
    let report = if let Some(stored) = app.index.stored(&input) {
        from_directory(Arc::clone(&app), input, stored).await
    } else {
        let input_for_run = input.clone();
        let fetcher_app = Arc::clone(&app);
        let mut report =
            tokio::task::spawn_blocking(move || run(&fetcher_app.fetcher, &input_for_run).0)
                .await
                .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "discovery failed"))?;
        scans_from_index(&app, &mut report).await;
        report
    };
    drop(permit);
    Ok(Json(report))
}

/// Gives each entry of a catalog the explorer has not indexed the scan
/// Directory made of the same entry (identifier, version and digest) in a
/// catalog it has indexed, naming that catalog. Only this explorer's Directory scans
/// count: nothing the catalog itself claims.
async fn scans_from_index(app: &App, report: &mut Report) {
    let Some(dir) = &app.directory else { return };
    if !report.entries.iter().any(|e| e.scan.is_none() && !e.nested) {
        return;
    }
    let stored = app.index.stored_catalogs();
    let (labels, cids): (Vec<String>, Vec<String>) = stored.into_iter().unzip();
    let mut pulls = tokio::task::JoinSet::new();
    let slots = Arc::new(Semaphore::new(MAX_SCAN_PULLS));
    for (position, cid) in cids.into_iter().enumerate() {
        let (dir, slots) = (dir.clone(), Arc::clone(&slots));
        pulls.spawn(async move {
            let _slot = slots.acquire_owned().await;
            (position, dir.scans(&cid).await)
        });
    }
    let mut pulled = Vec::new();
    while let Some(joined) = pulls.join_next().await {
        if let Ok(found) = joined {
            pulled.push(found);
        }
    }
    pulled.sort_by_key(|(position, _)| *position);
    for entry in report
        .entries
        .iter_mut()
        .filter(|e| e.scan.is_none() && !e.nested)
    {
        for (position, scans) in &pulled {
            if let Some(view) = directory::scan_for_pinned(
                &entry.identifier,
                entry.version.as_deref(),
                entry.digest.as_deref(),
                &scans.entries,
            ) {
                entry.scan = Some(view);
                entry.scan_via = labels.get(*position).cloned();
                break;
            }
        }
    }
}

/// The catalog document comes from Directory. When Directory does not answer,
/// or it has no record for the stored CID, the catalog is requested from its
/// URL. With Directory off, that request is a normal lookup and does not
/// mention Directory.
async fn from_directory(app: Arc<App>, input: String, stored: index::StoredCatalog) -> Report {
    // The scans are read with the document, so a slow Directory does not add a
    // second wait. A failed read is an empty list, and the page shows no scan.
    let (pulled, scans) = match &app.directory {
        Some(dir) => tokio::join!(dir.catalog(&stored.cid), dir.scans(&stored.cid)),
        None => (
            Err(directory::PullFailure::Unavailable),
            directory::Scans::default(),
        ),
    };
    let summary = Summary {
        sub_catalogs: index::sub_catalogs(&stored.items),
        artifacts: index::artifacts(&stored.items),
        scan: directory::catalog_scan(&scans, &stored.items),
    };
    let mut report = match pulled {
        Ok(bytes) => {
            directory_found(
                Arc::clone(&app),
                input,
                stored.catalog_url.as_deref(),
                bytes,
                scans,
            )
            .await
        }
        Err(directory::PullFailure::Rejected(outcome)) => Report {
            outcome,
            ..empty(input, Vec::new())
        },
        Err(directory::PullFailure::Unavailable) => {
            http_fallback(app, input, stored, "Directory is not available", scans).await
        }
        Err(directory::PullFailure::Missing) => {
            http_fallback(
                app,
                input,
                stored,
                "Directory has no record for this catalog",
                scans,
            )
            .await
        }
    };
    if report.found {
        report.summary = Some(summary);
    }
    report
}

/// Requests the catalog from its URL after Directory could not supply it.
async fn http_fallback(
    app: Arc<App>,
    input: String,
    stored: index::StoredCatalog,
    reason: &str,
    scans: directory::Scans,
) -> Report {
    let target = http_input(stored.catalog_url.as_deref(), &input);
    let configured = app.directory_configured;
    if configured {
        eprintln!(
            "warning: {reason}, requesting {}",
            directory::one_line(&target)
        );
    }
    let app = Arc::clone(&app);
    let target_for_fetch = target.clone();
    let report =
        tokio::task::spawn_blocking(move || run_scanned(&app.fetcher, &target_for_fetch, &scans).0)
            .await
            .unwrap_or_else(|_| Report {
                outcome: "discovery failed".into(),
                ..empty(target, Vec::new())
            });
    if configured {
        note_fallback(report, reason)
    } else {
        report
    }
}

async fn directory_found(
    app: Arc<App>,
    input: String,
    catalog_url: Option<&str>,
    bytes: Vec<u8>,
    scans: directory::Scans,
) -> Report {
    let url = catalog_base(catalog_url);
    let shown = input.clone();
    tokio::task::spawn_blocking(move || {
        directory_report(&app.fetcher, &shown, url.as_deref(), &bytes, &scans)
    })
    .await
    .unwrap_or_else(|_| Report {
        outcome: "discovery failed".into(),
        ..empty(input, Vec::new())
    })
}

/// The catalog address when it is a plain https URL, otherwise what was opened.
fn http_input(catalog_url: Option<&str>, input: &str) -> String {
    catalog_base(catalog_url).unwrap_or_else(|| input.to_string())
}

fn note_fallback(mut report: Report, reason: &str) -> Report {
    report.hints.insert(
        0,
        format!("{reason}, so the catalog was requested from its URL."),
    );
    if !report.outcome.is_empty() {
        report.outcome = format!("{reason}. {}", report.outcome);
    }
    report
}

/// An https address with a host and no credentials, used to resolve relative
/// references. With `EXPLORER_ALLOW_HTTP`, an http address as well.
fn catalog_base(url: Option<&str>) -> Option<String> {
    let url = url::Url::parse(url?).ok()?;
    if (url.scheme() == "https" || (url.scheme() == "http" && fetch::ALLOW.http))
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
    {
        Some(url.to_string())
    } else {
        None
    }
}

/// The index, with each catalog's scan when Directory holds it: its entries'
/// verdicts, and those of the entries of the sub-catalogs it links.
async fn search_index(
    State(app): State<Arc<App>>,
    Query(query): Query<IndexQuery>,
) -> Json<index::Answer> {
    let mut answer = app.index.query(&query);
    if let Some(dir) = &app.directory {
        let mut pulls = tokio::task::JoinSet::new();
        let slots = Arc::new(Semaphore::new(MAX_SCAN_PULLS));
        for (position, cid, items) in answer.stored() {
            let dir = dir.clone();
            let slots = Arc::clone(&slots);
            pulls.spawn(async move {
                let _slot = slots.acquire_owned().await;
                let scans = dir.scans(&cid).await;
                (position, directory::catalog_scan(&scans, &items))
            });
        }
        while let Some(pulled) = pulls.join_next().await {
            if let Ok((position, scan)) = pulled {
                answer.set_scan(position, scan);
            }
        }
    }
    Json(answer)
}

#[derive(Serialize)]
struct Submitted {
    added: bool,
    message: String,
}

async fn submit_catalog(
    State(app): State<Arc<App>>,
    Query(params): Query<Params>,
) -> Result<Json<Submitted>, (StatusCode, &'static str)> {
    if params.domain.len() > MAX_INPUT {
        return Err((StatusCode::BAD_REQUEST, "that input is too long"));
    }
    let permit = app.slots.try_acquire().map_err(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "busy, try again in a moment",
        )
    })?;
    let input = params.domain;
    let outcome = {
        let app = Arc::clone(&app);
        tokio::task::spawn_blocking(move || {
            let (report, document) = run(&app.fetcher, &input);
            let mut record = record_from(&report, &input);
            // Adding a catalog again keeps its Directory copy. A changed
            // document keeps the CID without a digest: the crawler imports it
            // again on its next pass, and only then deletes the old copy.
            let previous = app.index.imported(&input);
            if let Some((cid, _)) = &previous {
                record.owned = app.index.owns(cid);
                record.cid = Some(cid.clone());
            }
            record.imported_digest =
                index::unchanged_import(previous, document.as_deref()).map(|(_, digest)| digest);
            if !report.found {
                return Ok(Submitted {
                    added: false,
                    message: report.outcome,
                });
            }
            if app.index.len() >= index::MAX_RECORDS && !app.index.contains(&record) {
                return Err((StatusCode::SERVICE_UNAVAILABLE, "the index is full"));
            }
            app.index.upsert(record);
            Ok(Submitted {
                added: true,
                message: format!("Added {}.", report.url.unwrap_or(report.input)),
            })
        })
        .await
    };
    drop(permit);
    outcome
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "the check failed"))?
        .map(Json)
}

/// Checks the seed list and everything submitted, again once a record is a day old.
///
/// A catalog that was fetched is imported with `dirctl`, one catalog per run,
/// when `DIRCTL_PATH` names an executable newer than v1.9.2. The file is
/// removed after the import. The CID from that import is stored on the index
/// record. An import that returns no CID is logged and skipped. v1.9.2 and
/// older are logged and left unused.
///
/// At the end of each pass Directory loses the records the index no longer
/// holds, see [`retire`].
fn crawl(app: &App) {
    let dirctl = match import::locate() {
        Ok(bin) => bin,
        Err(warning) => {
            eprintln!("{warning}");
            None
        }
    };
    let cadence = Cadence::from_env();
    let import_on = dirctl.is_some();
    // The CIDs of records this explorer created, as the index held them at the
    // end of the last pass, with any it could not delete then.
    let mut known = app.index.owned_cids();
    loop {
        let mut inputs = seeds(std::env::var("EXPLORER_SEEDS").ok().as_deref());
        for known in app.index.inputs() {
            if !inputs.iter().any(|i| index::same_input(i, &known)) {
                inputs.push(known);
            }
        }
        for input in inputs {
            if node_due(
                app.index.record(&input).as_ref(),
                import_on,
                cadence.refresh,
            ) {
                app.index
                    .upsert(check_catalog(app, dirctl.as_deref(), &known, &input));
            }
        }
        known = retire(
            dirctl.as_deref(),
            &known,
            &app.index.cids(),
            app.index.owned_cids(),
        );
        std::thread::sleep(cadence.pause);
    }
}

/// The catalogs the crawler checks on every pass: `EXPLORER_SEEDS`, comma or
/// space separated, when set, else the built-in list.
fn seeds(configured: Option<&str>) -> Vec<String> {
    let list = configured.unwrap_or(SEEDS);
    list.split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

/// How often the crawler runs, read once when it starts.
struct Cadence {
    /// `EXPLORER_CRAWL_SECONDS`: the pause between two passes.
    pause: Duration,
    /// `EXPLORER_REFRESH_SECONDS`: how old a found catalog's check may get.
    refresh: u64,
}

impl Cadence {
    fn from_env() -> Self {
        Self {
            pause: Duration::from_secs(setting("EXPLORER_CRAWL_SECONDS", CRAWL_PAUSE).max(1)),
            refresh: setting("EXPLORER_REFRESH_SECONDS", REFRESH_AFTER),
        }
    }
}

/// A whole number from the environment. Unset or blank is `default`, and so
/// is anything else, with a warning.
fn setting<T: std::str::FromStr + std::fmt::Display + Copy>(name: &str, default: T) -> T {
    let Ok(value) = std::env::var(name) else {
        return default;
    };
    if value.trim().is_empty() {
        return default;
    }
    value.trim().parse().unwrap_or_else(|_| {
        eprintln!("warning: {name} is not a whole number, using {default}");
        default
    })
}

/// Fetches and imports one catalog, and returns its record. `known` are CIDs
/// of records this explorer created in an earlier pass.
fn check_catalog(
    app: &App,
    dirctl: Option<&Path>,
    known: &BTreeSet<String>,
    input: &str,
) -> Record {
    let (mut report, mut document) = run(&app.fetcher, input);
    if !report.found {
        std::thread::sleep(Duration::from_secs(2));
        (report, document) = run(&app.fetcher, input);
    }
    let mut record = record_from(&report, input);
    // Keep a CID from an earlier import, the digest of that document and
    // whether this explorer created it, when this pass does not produce a new one.
    if let Some(previous) = app.index.record(input) {
        record.cid = previous.cid;
        record.imported_digest = previous.imported_digest;
        record.owned = previous.owned;
    }
    if let (Some(bin), Some(bytes)) = (dirctl, document) {
        match import::import_document(bin, app.index.catalog_file(input), &bytes) {
            Ok(imported) => {
                // The importer finds a record this explorer created before
                // again as `skipped`: it stays this explorer's.
                record.owned = imported.created
                    || known.contains(&imported.cid)
                    || app.index.owns(&imported.cid);
                record.cid = Some(imported.cid);
                record.imported_digest = Some(index::document_digest(&bytes));
            }
            Err(error) => eprintln!("warning: skipping import of {input}: {error}"),
        }
    }
    record
}

/// Whether one catalog should be checked again. `None` was never checked. A
/// CID without a digest holds a document that changed since: it is imported again.
fn node_due(record: Option<&Record>, import_on: bool, refresh: u64) -> bool {
    let Some(r) = record else {
        return true;
    };
    due_for_check(
        !import_on || (r.cid.is_some() && r.imported_digest.is_some()),
        Some((r.checked, r.status == "ok")),
        index::now(),
        refresh,
    )
}

/// Deletes the Directory records of the CIDs in `known` that the index no
/// longer holds, and returns the CIDs to know on the next pass: those of
/// `owned`, and those that could not be deleted, to try again.
///
/// `known` holds only CIDs of records this explorer's imports created, such
/// as one replaced by a new import of a changed document. A CID any catalog
/// still holds stays. A failed delete is logged.
fn retire(
    dirctl: Option<&Path>,
    known: &BTreeSet<String>,
    held: &BTreeSet<String>,
    owned: BTreeSet<String>,
) -> BTreeSet<String> {
    let gone = retired(known, held);
    let Some(bin) = dirctl.filter(|_| !gone.is_empty()) else {
        return owned;
    };
    match import::delete_records(bin, &gone) {
        Ok(()) => {
            println!("Deleted from Directory: {}", gone.join(" "));
            owned
        }
        Err(error) => {
            eprintln!("warning: cannot delete {}: {error}", gone.join(" "));
            owned.into_iter().chain(gone).collect()
        }
    }
}

/// The CIDs the index held and no longer holds. Directory records the index
/// never held are not among them.
fn retired(known: &BTreeSet<String>, held: &BTreeSet<String>) -> Vec<String> {
    known.difference(held).cloned().collect()
}

/// Whether this input should be fetched and imported.
///
/// `imported` is true when import is off, or when its Directory CID is already
/// stored. A recent check does not skip a found catalog that still has no CID.
/// A catalog that was not found has nothing to import, so it waits for the retry.
fn due_for_check(imported: bool, checked: Option<(u64, bool)>, now: u64, refresh: u64) -> bool {
    let Some((at, found)) = checked else {
        return true;
    };
    if found && !imported {
        return true;
    }
    let limit = if found {
        refresh
    } else {
        RETRY_AFTER.min(refresh)
    };
    now.saturating_sub(at) >= limit
}

/// The media type without parameters, so `text/markdown; profile=…` counts as `text/markdown`.
fn base_type(media_type: &str) -> String {
    media_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

fn record_from(report: &Report, input: &str) -> Record {
    let mut record = Record::new(input);
    if !report.found {
        let hops: Vec<String> = report
            .trace
            .iter()
            .map(|h| {
                let result = h.error.clone().unwrap_or_else(|| {
                    h.status
                        .map_or_else(|| "no response".into(), |s| s.to_string())
                });
                format!("{} {result}", h.url)
            })
            .collect();
        record.reason = Some(format!("{} ({})", report.outcome, hops.join("; ")));
        return record;
    }
    record.status = "ok".into();
    record.catalog_url = report.url.clone();
    record.method = report.method.map(String::from);
    record.host = report.host.clone();
    if let Some(trust) = &report.trust {
        record.level = Some(trust.level.clone());
        record.valid = trust.valid;
    }
    record.items = report
        .entries
        .iter()
        .map(|e| index::Item {
            identifier: e.identifier.clone(),
            name: e.display_name.clone(),
            entry_type: base_type(&e.entry_type),
            endorsed: e.publisher_endorsed,
        })
        .collect();
    record
}

#[derive(Serialize)]
struct Draft {
    valid: bool,
    level: String,
    errors: Vec<Issue>,
    warnings: Vec<Issue>,
}

/// Offline check of a catalog being written: nothing is fetched.
async fn check_draft(body: String) -> Json<Draft> {
    let issue = |message: String| Issue {
        code: "parse".into(),
        path: String::new(),
        message,
    };
    Json(match ai_catalog::parse_str(&body) {
        Err(error) => Draft {
            valid: false,
            level: String::new(),
            errors: vec![issue(error.to_string())],
            warnings: Vec::new(),
        },
        Ok(catalog) => {
            let result = validate(&catalog);
            Draft {
                valid: result.is_valid,
                level: result.conformance_level.to_string(),
                errors: result.errors.iter().map(Issue::from).collect(),
                warnings: result.warnings.iter().map(Issue::from).collect(),
            }
        }
    })
}

async fn inspect_entry(
    State(app): State<Arc<App>>,
    Query(params): Query<InspectParams>,
) -> Result<Json<Inspection>, (StatusCode, &'static str)> {
    if params.url.len() > MAX_URL {
        return Err((StatusCode::BAD_REQUEST, "that address is too long"));
    }
    let url = url::Url::parse(&params.url)
        .map_err(|_| (StatusCode::BAD_REQUEST, "that is not a valid address"))?;
    let permit = app.slots.try_acquire().map_err(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "busy, try again in a moment",
        )
    })?;
    let result = {
        let app = Arc::clone(&app);
        tokio::task::spawn_blocking(move || {
            inspect::inspect(
                &app.fetcher,
                &url,
                &params.media_type,
                params.digest.as_deref(),
            )
        })
        .await
    };
    drop(permit);
    result
        .map(Json)
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "inspection failed"))
}

fn run(fetcher: &dyn Fetcher, input: &str) -> (Report, Option<Vec<u8>>) {
    run_scanned(fetcher, input, &directory::Scans::default())
}

fn run_scanned(
    fetcher: &dyn Fetcher,
    input: &str,
    scans: &directory::Scans,
) -> (Report, Option<Vec<u8>>) {
    run_with(fetcher, input, scans, find_catalog)
}

fn run_with(
    fetcher: &dyn Fetcher,
    input: &str,
    scans: &directory::Scans,
    find: fn(&dyn Fetcher, &str) -> Result<Discovery, Error>,
) -> (Report, Option<Vec<u8>>) {
    let tracing = Tracing::new(fetcher);
    let result = find(&tracing, input);
    let mut trace = tracing.into_hops();
    let input = input.trim().to_string();
    match result {
        Ok(found) => {
            if let Some(last) = trace.last_mut() {
                last.note = Some(format!("catalog found ({})", found.method));
            }
            let document = found.bytes.clone();
            (
                found_report(input, found, trace, fetcher, scans),
                Some(document),
            )
        }
        Err(Error::NotFound { attempts, .. }) => {
            for hop in &mut trace {
                let reached = hop.final_url.as_ref().unwrap_or(&hop.url);
                if let Some(attempt) = attempts.iter().find(|a| &a.url == reached) {
                    hop.note = Some(format!("{}: {}", attempt.method, attempt.reason));
                }
            }
            (
                Report {
                    outcome: format!("No AI Catalog found for {input}."),
                    ..empty(input, trace)
                },
                None,
            )
        }
        Err(error) => (
            Report {
                outcome: error.to_string(),
                ..empty(input, trace)
            },
            None,
        ),
    }
}

/// `discover_with` requests only https. With `EXPLORER_ALLOW_HTTP`, an `http://` address
/// is requested as given, and a bare host that has no https catalog is tried over http.
fn find_catalog(fetcher: &dyn Fetcher, input: &str) -> Result<Discovery, Error> {
    let input = input.trim();
    if !fetch::ALLOW.http {
        return discover_with(fetcher, input);
    }
    if input.starts_with("http://") {
        return fetch::discover_http(fetcher, input);
    }
    match discover_with(fetcher, input) {
        Err(Error::NotFound { .. }) if !input.contains("://") => {
            fetch::discover_http(fetcher, &format!("http://{input}"))
        }
        result => result,
    }
}

fn empty(input: String, trace: Vec<Hop>) -> Report {
    Report {
        input,
        found: false,
        outcome: String::new(),
        method: None,
        url: None,
        spec_version: None,
        host: None,
        entries: Vec::new(),
        trust: None,
        hints: Vec::new(),
        raw: None,
        raw_truncated: false,
        trace,
        summary: None,
    }
}

fn found_report(
    input: String,
    found: Discovery,
    trace: Vec<Hop>,
    fetcher: &dyn Fetcher,
    scans: &directory::Scans,
) -> Report {
    let served = trace
        .iter()
        .rev()
        .find(|hop| hop.final_url.as_ref().unwrap_or(&hop.url) == &found.url)
        .and_then(|hop| hop.content_type.clone());
    let count = found.catalog.entries.len();
    let outcome = format!(
        "Found via {} at {}: {count} {}.",
        found.method,
        found.url,
        if count == 1 { "entry" } else { "entries" }
    );
    checked_report(
        Shown {
            input,
            url: Some(found.url),
            method: found.method.as_str(),
            content_type: served.as_deref(),
            outcome,
            trace,
        },
        &found.catalog,
        &found.bytes,
        fetcher,
        scans,
    )
}

/// The document pulled from Directory, checked the same way as a fetched one.
fn directory_report(
    fetcher: &dyn Fetcher,
    input: &str,
    url: Option<&str>,
    bytes: &[u8],
    scans: &directory::Scans,
) -> Report {
    let catalog = match ai_catalog::parse_slice(bytes) {
        Ok(catalog) => catalog,
        Err(error) => {
            eprintln!(
                "warning: Directory catalog did not parse: {}",
                directory::one_line(&error.to_string())
            );
            return Report {
                outcome: "The Directory record is not an AI Catalog document.".into(),
                ..empty(input.to_string(), Vec::new())
            };
        }
    };
    let count = catalog.entries.len();
    let word = if count == 1 { "entry" } else { "entries" };
    let outcome = match url {
        Some(url) => format!("Fetched from Directory at {url}: {count} {word}."),
        None => format!("Fetched from Directory: {count} {word}."),
    };
    checked_report(
        Shown {
            input: input.to_string(),
            url: url.map(str::to_string),
            method: "directory",
            content_type: Some("application/ai-catalog+json"),
            outcome,
            trace: Vec::new(),
        },
        &catalog,
        bytes,
        fetcher,
        scans,
    )
}

struct Shown<'a> {
    input: String,
    url: Option<String>,
    method: &'static str,
    content_type: Option<&'a str>,
    outcome: String,
    trace: Vec<Hop>,
}

fn checked_report(
    shown: Shown<'_>,
    catalog: &AiCatalog,
    bytes: &[u8],
    fetcher: &dyn Fetcher,
    scans: &directory::Scans,
) -> Report {
    let mut options = Options::default();
    if let Some(url) = &shown.url {
        options = options.with_base_url(url.clone());
    }
    let (raw, raw_truncated) = excerpt(bytes);
    let evidence = Evidence::new(fetcher, MAX_EVIDENCE_FETCHES);
    let verification = verify(bytes, &options, &evidence).ok();
    let mut entries: Vec<EntryView> = catalog
        .entries
        .iter()
        .map(|e| EntryView {
            identifier: e.identifier.clone(),
            display_name: e.display_name.clone(),
            entry_type: e.entry_type.clone(),
            url: e.url.clone(),
            inline: e.data.is_some(),
            nested: e.is_nested_catalog(),
            digest: e.digest.clone(),
            inspection: e
                .data
                .as_ref()
                .map(|data| inspect::inspect_data(&e.entry_type, e.digest.as_deref(), data)),
            publisher_endorsed: false,
            manifests: Vec::new(),
            artifact: None,
            scan: directory::scan_for(&e.identifier, e.version.as_deref(), &scans.entries),
            scan_via: None,
            version: e.version.clone(),
        })
        .collect();
    if let Some(verification) = &verification {
        for trust in &verification.entries {
            if let Some(view) = entries.get_mut(trust.index) {
                view.publisher_endorsed = trust.publisher_endorsed;
                view.artifact = trust.artifact.as_ref().map(Check::from);
                view.manifests = trust
                    .manifests
                    .iter()
                    .map(|m| ManifestView {
                        contributor: m.contributor.clone(),
                        signer: m.signer.clone(),
                        publisher: m.publisher,
                        signature: m.signature.as_ref().map(Check::from),
                        release: m.release.as_ref().map(Check::from),
                    })
                    .collect();
            }
        }
    }
    let endorsed: Vec<bool> = entries.iter().map(|e| e.publisher_endorsed).collect();
    let hints = hints(catalog, shown.url.as_deref(), shown.content_type, &endorsed);
    Report {
        found: true,
        outcome: shown.outcome,
        method: Some(shown.method),
        url: shown.url,
        spec_version: Some(catalog.spec_version.clone()),
        host: catalog.host.as_ref().map(|h| h.display_name.clone()),
        entries,
        trust: verification.as_ref().map(trust_view),
        hints,
        raw: Some(raw),
        raw_truncated,
        ..empty(shown.input, shown.trace)
    }
}

fn trust_view(v: &Verification) -> TrustView {
    TrustView {
        level: v.conformance_level.to_string(),
        valid: v.validation.is_valid,
        errors: v.validation.errors.iter().map(Issue::from).collect(),
        warnings: v.validation.warnings.iter().map(Issue::from).collect(),
        catalog_signature: v.catalog_signature.as_ref().map(Check::from),
        catalog_authorized: v.catalog_authorized,
    }
}

/// Legal but probably unintended things in the catalog. `endorsed[i]` says whether its
/// publisher endorses entry i.
fn hints(
    catalog: &AiCatalog,
    url: Option<&str>,
    media_type: Option<&str>,
    endorsed: &[bool],
) -> Vec<String> {
    let mut hints = Vec::new();
    if catalog.host.is_none() {
        hints.push("No host, so the catalog stays at Minimal.".into());
    }
    if catalog.entries.is_empty() {
        hints.push("The catalog lists no entries.".into());
    }
    if !catalog.extra_fields.is_empty() {
        let names: Vec<&str> = catalog.extra_fields.keys().map(String::as_str).collect();
        hints.push(format!(
            "Members the specification does not define: {}. Consumers ignore them.",
            names.join(", ")
        ));
    }
    let carriers: Vec<_> = catalog
        .entries
        .iter()
        .filter(|e| !e.extra_fields.is_empty())
        .collect();
    if !carriers.is_empty() {
        let names: std::collections::BTreeSet<&str> = carriers
            .iter()
            .flat_map(|e| e.extra_fields.keys().map(String::as_str))
            .collect();
        let which = match (carriers.len(), catalog.entries.len()) {
            (1, 1) => "The entry carries".to_owned(),
            (n, total) if n == total => format!("All {total} entries carry"),
            (n, total) => format!("{n} of {total} entries carry"),
        };
        let mut hint = format!(
            "{which} members the specification does not define: {}. Consumers ignore them.",
            names.iter().copied().collect::<Vec<_>>().join(", ")
        );
        if names.contains("trustManifest") {
            hint.push_str(" Spec 0.9 replaced trustManifest with trustManifests, which is a list.");
        }
        hints.push(hint);
    }
    hints.extend(data_hints(catalog));
    if let Some(url) = url {
        hints.extend(trust_hints(catalog, url, media_type, endorsed));
    }
    hints
}

/// Entries whose inline `data` is not what their type says, one hint per type.
fn data_hints(catalog: &AiCatalog) -> Vec<String> {
    let mut mismatched: Vec<(String, &'static str, Vec<&str>)> = Vec::new();
    for entry in &catalog.entries {
        let Some(data) = &entry.data else { continue };
        let entry_type = base_type(&entry.entry_type);
        let Some(expected) = expected_data(&entry_type, data) else {
            continue;
        };
        match mismatched.iter_mut().find(|(t, _, _)| *t == entry_type) {
            Some((_, _, ids)) => ids.push(&entry.identifier),
            None => mismatched.push((entry_type, expected, vec![&entry.identifier])),
        }
    }
    let total = catalog.entries.len();
    mismatched
        .into_iter()
        .map(|(entry_type, expected, ids)| {
            let example = ids[0];
            let (which, their) = match (ids.len(), total) {
                (1, 1) => (format!("The entry {example} is"), "its"),
                (1, _) => (format!("1 of {total} entries, {example}, is"), "its"),
                (n, _) if n == total => (format!("All {n} entries, for example {example}, are"), "their"),
                (n, _) => (format!("{n} of {total} entries, for example {example}, are"), "their"),
            };
            format!(
                "{which} typed {entry_type} but {their} inline data isn't {expected}, so clients can't use it."
            )
        })
        .collect()
}

/// What inline `data` of this type must be, when it isn't: `None` for a match or a type
/// the explorer doesn't check.
fn expected_data(entry_type: &str, data: &serde_json::Value) -> Option<&'static str> {
    let has = |key: &str| data.get(key).is_some_and(|v| !v.is_null());
    let (fits, expected) = match entry_type {
        "application/mcp-server-card+json" => (
            ["$schema", "name", "version", "description"]
                .into_iter()
                .all(has),
            "an MCP Server Card ($schema, name, version and description)",
        ),
        "application/a2a-agent-card+json" => (
            data.get("supportedInterfaces")
                .is_some_and(|v| v.is_array())
                || data.get("url").is_some_and(|v| v.is_string()),
            "an A2A Agent Card (supportedInterfaces for 1.0, url for 0.3)",
        ),
        "application/agent-skills+md" => (data.is_string(), "Markdown text"),
        t if t.ends_with("+zip") || t.ends_with("+gzip") => {
            (false, "an archive, which can only be linked with url")
        }
        _ => return None,
    };
    (!fits).then_some(expected)
}

/// What stands between the catalog and the Trusted level, for things the specification allows.
/// An entry of another publisher that this publisher endorses blocks nothing.
fn trust_hints(
    catalog: &AiCatalog,
    url: &str,
    media_type: Option<&str>,
    endorsed: &[bool],
) -> Vec<String> {
    let mut hints = Vec::new();
    let domain = url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .unwrap_or_default();
    let total = catalog.entries.len();
    let mut foreign: Vec<&str> = Vec::new();
    let mut not_urn: Vec<&str> = Vec::new();
    for (i, entry) in catalog.entries.iter().enumerate() {
        match entry.identifier.strip_prefix("urn:air:") {
            Some(rest) => {
                let publisher = rest.split(':').next().unwrap_or_default();
                if publisher != domain && !endorsed.get(i).copied().unwrap_or(false) {
                    foreign.push(&entry.identifier);
                }
            }
            None => not_urn.push(&entry.identifier),
        }
    }
    if let Some(example) = foreign.first() {
        hints.push(format!(
            "{} of {total} entries name a publisher other than {domain} (for example {example}). That is allowed, but to be Trusted each publisher must sign its own entries.",
            foreign.len()
        ));
    }
    if let Some(example) = not_urn.first() {
        hints.push(format!(
            "{} of {total} entries are not in the urn:air format (for example {example}), so a publisher cannot sign for them.",
            not_urn.len()
        ));
    }
    let undigested = catalog
        .entries
        .iter()
        .filter(|e| e.digest.is_none())
        .count();
    if undigested > 0 {
        hints.push(format!(
            "{undigested} of {total} entries have no digest, so they cannot be endorsed or checked."
        ));
    }
    if let Some(served) = media_type.map(base_type)
        && served != "application/ai-catalog+json"
    {
        hints.push(format!(
            "Served as {served}. The preferred type is application/ai-catalog+json."
        ));
    }
    hints
}

/// The served bytes as text, cut at a character boundary when over the limit.
fn excerpt(bytes: &[u8]) -> (String, bool) {
    let text = String::from_utf8_lossy(bytes);
    if text.len() <= MAX_RAW_BYTES {
        return (text.into_owned(), false);
    }
    let mut end = MAX_RAW_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_owned(), true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(json: &str) -> AiCatalog {
        ai_catalog::parse_str(json).expect("valid catalog")
    }

    #[test]
    fn trust_hints_name_what_blocks_the_trusted_level() {
        let catalog = parsed(
            r#"{"specVersion":"1.0","host":{"displayName":"Dir"},"entries":[
                {"identifier":"urn:air:org.agntcy:catalog:a2a","type":"application/ai-catalog+json","url":"https://dir.example/a"},
                {"identifier":"https://dir.example/card","type":"application/a2a-agent-card+json","url":"https://dir.example/card"}]}"#,
        );
        let hints = hints(
            &catalog,
            Some("https://dir.example/.well-known/ai-catalog.json"),
            Some("application/json; charset=utf-8"),
            &[],
        );

        assert_eq!(hints.len(), 4, "{hints:?}");
        assert!(hints[0].contains("1 of 2 entries name a publisher other than dir.example"));
        assert!(hints[1].contains("not in the urn:air format"));
        assert!(hints[2].contains("2 of 2 entries have no digest"));
        assert!(hints[3].contains("Served as application/json"));
    }

    #[test]
    fn a_catalog_that_can_be_trusted_gets_no_trust_hints() {
        let catalog = parsed(
            r#"{"specVersion":"1.0","host":{"displayName":"Example","identifier":"did:web:example.com"},"entries":[
                {"identifier":"urn:air:example.com:mcp:x","type":"application/mcp-server-card+json","url":"https://example.com/x","digest":"sha256:00"}]}"#,
        );

        assert!(
            hints(
                &catalog,
                Some("https://example.com/.well-known/ai-catalog.json"),
                Some("application/ai-catalog+json"),
                &[]
            )
            .is_empty()
        );
    }

    #[test]
    fn entries_their_own_publisher_endorses_need_no_hint() {
        // Directory serving Acme's signed catalog: acme.test entries at registry.test.
        let catalog = parsed(
            r#"{"specVersion":"0.9","host":{"displayName":"Acme","identifier":"did:web:acme.test"},"entries":[
                {"identifier":"urn:air:acme.test:a:skill","type":"application/agent-skills+md","url":"https://acme.test/a","digest":"sha256:00"},
                {"identifier":"urn:air:acme.test:b:skill","type":"application/agent-skills+md","url":"https://acme.test/b","digest":"sha256:01"}]}"#,
        );
        let url = Some("https://registry.test/v1/agents/x/export?format=ai-catalog");
        let ct = Some("application/ai-catalog+json");

        assert!(hints(&catalog, url, ct, &[true, true]).is_empty());
        assert_eq!(
            hints(&catalog, url, ct, &[true, false]),
            [
                "1 of 2 entries name a publisher other than registry.test (for example urn:air:acme.test:b:skill). That is allowed, but to be Trusted each publisher must sign its own entries."
            ]
        );
    }

    #[test]
    fn undefined_members_on_entries_are_named_and_counted() {
        let catalog = parsed(
            r#"{"specVersion":"1.0","host":{"displayName":"Dir"},"entries":[
                {"identifier":"a","type":"application/mcp-server-card+json","url":"https://dir.example/a","trustManifest":{}},
                {"identifier":"b","type":"application/mcp-server-card+json","url":"https://dir.example/b","trustManifest":{},"cid":"x"},
                {"identifier":"c","type":"application/mcp-server-card+json","url":"https://dir.example/c","extensions":{"org.example":{}}}]}"#,
        );

        assert_eq!(
            hints(&catalog, None, None, &[]),
            [
                "2 of 3 entries carry members the specification does not define: cid, trustManifest. Consumers ignore them. Spec 0.9 replaced trustManifest with trustManifests, which is a list."
            ]
        );
    }

    #[test]
    fn undefined_members_on_every_entry_are_not_counted_as_a_fraction() {
        let one = parsed(
            r#"{"specVersion":"1.0","host":{"displayName":"Dir"},"entries":[
                {"identifier":"a","type":"application/mcp-server-card+json","url":"https://dir.example/a","cid":"x"}]}"#,
        );
        let all = parsed(
            r#"{"specVersion":"1.0","host":{"displayName":"Dir"},"entries":[
                {"identifier":"a","type":"application/mcp-server-card+json","url":"https://dir.example/a","cid":"x"},
                {"identifier":"b","type":"application/mcp-server-card+json","url":"https://dir.example/b","cid":"y"}]}"#,
        );

        assert_eq!(
            hints(&one, None, None, &[]),
            [
                "The entry carries members the specification does not define: cid. Consumers ignore them."
            ]
        );
        assert_eq!(
            hints(&all, None, None, &[]),
            [
                "All 2 entries carry members the specification does not define: cid. Consumers ignore them."
            ]
        );
    }

    #[test]
    fn inline_data_that_does_not_match_its_type_is_named() {
        let catalog = parsed(
            r##"{"specVersion":"0.9","host":{"displayName":"Dir"},"entries":[
                {"identifier":"mcp-1","type":"application/mcp-server-card+json","data":{"name":"x","mcp_data":{}}},
                {"identifier":"mcp-2","type":"application/mcp-server-card+json","data":{"name":"y","connections":[]}},
                {"identifier":"mcp-ok","type":"application/mcp-server-card+json","data":{"$schema":"https://s","name":"z","version":"1","description":"d"}},
                {"identifier":"a2a-1","type":"application/a2a-agent-card+json","data":{"card_data":{},"card_schema_version":"v1.0.0"}},
                {"identifier":"a2a-ok","type":"application/a2a-agent-card+json; charset=utf-8","data":{"supportedInterfaces":[]}},
                {"identifier":"a2a-03","type":"application/a2a-agent-card+json","data":{"url":"https://a.example/a2a"}},
                {"identifier":"skill-1","type":"application/agent-skills+md","data":{"skill_file":"SKILL.md"}},
                {"identifier":"skill-ok","type":"application/agent-skills+md","data":"---\nname: s\n---\n"},
                {"identifier":"bundle-1","type":"application/agent-skills+gzip","data":{"artifacts":[]}},
                {"identifier":"bundle-ok","type":"application/agent-skills+gzip","url":"https://a.example/s.tar.gz"},
                {"identifier":"other","type":"application/agent-card+json","data":{"tools":[]}}]}"##,
        );

        assert_eq!(
            hints(&catalog, None, None, &[]),
            [
                "2 of 11 entries, for example mcp-1, are typed application/mcp-server-card+json but their inline data isn't an MCP Server Card ($schema, name, version and description), so clients can't use it.",
                "1 of 11 entries, a2a-1, is typed application/a2a-agent-card+json but its inline data isn't an A2A Agent Card (supportedInterfaces for 1.0, url for 0.3), so clients can't use it.",
                "1 of 11 entries, skill-1, is typed application/agent-skills+md but its inline data isn't Markdown text, so clients can't use it.",
                "1 of 11 entries, bundle-1, is typed application/agent-skills+gzip but its inline data isn't an archive, which can only be linked with url, so clients can't use it.",
            ]
        );
    }

    #[test]
    fn inline_data_on_every_entry_is_not_counted_as_a_fraction() {
        let one = parsed(
            r#"{"specVersion":"0.9","host":{"displayName":"Dir"},"entries":[
                {"identifier":"skill-1","type":"application/agent-skills+md","data":{}}]}"#,
        );
        let all = parsed(
            r#"{"specVersion":"0.9","host":{"displayName":"Dir"},"entries":[
                {"identifier":"skill-1","type":"application/agent-skills+md","data":{}},
                {"identifier":"skill-2","type":"application/agent-skills+md","data":{}}]}"#,
        );

        assert_eq!(
            data_hints(&one),
            [
                "The entry skill-1 is typed application/agent-skills+md but its inline data isn't Markdown text, so clients can't use it."
            ]
        );
        assert_eq!(
            data_hints(&all),
            [
                "All 2 entries, for example skill-1, are typed application/agent-skills+md but their inline data isn't Markdown text, so clients can't use it."
            ]
        );
    }

    #[test]
    fn a_catalog_without_a_cid_is_checked_again() {
        let recent = index::now();
        let refresh = REFRESH_AFTER;
        assert!(due_for_check(false, Some((recent, true)), recent, refresh));
        assert!(!due_for_check(true, Some((recent, true)), recent, refresh));
        assert!(due_for_check(true, None, recent, refresh));
        assert!(due_for_check(
            true,
            Some((recent.saturating_sub(REFRESH_AFTER), true)),
            recent,
            refresh
        ));
    }

    #[test]
    fn a_short_refresh_also_shortens_the_retry() {
        let now = 10_000;
        assert!(!due_for_check(true, Some((now - 10, true)), now, 30));
        assert!(due_for_check(true, Some((now - 30, true)), now, 30));
        assert!(due_for_check(true, Some((now - 30, false)), now, 30));
        assert!(!due_for_check(
            true,
            Some((now - 30, false)),
            now,
            REFRESH_AFTER
        ));
        assert!(due_for_check(
            true,
            Some((now - RETRY_AFTER, false)),
            now,
            REFRESH_AFTER
        ));
    }

    #[test]
    fn the_explorer_serves_its_own_catalog_of_the_catalogs_it_found() {
        let index = Index::load("");
        index.upsert(Record {
            status: "ok".into(),
            host: Some("Acme".into()),
            catalog_url: Some("https://acme.example/.well-known/ai-catalog.json".into()),
            ..Record::new("acme.example")
        });
        index.upsert(Record::new("missing.example"));

        let document = own_catalog(&index).to_string();
        let catalog = ai_catalog::parse_slice(document.as_bytes()).unwrap();
        assert!(validate(&catalog).is_valid);
        assert_eq!(catalog.entries.len(), 1);
        assert_eq!(
            catalog.entries[0].url.as_deref(),
            Some("https://acme.example/.well-known/ai-catalog.json")
        );
    }

    #[test]
    fn a_catalog_is_found_by_the_address_a_page_links() {
        let index = Index::load("");
        index.upsert(Record {
            cid: Some("bafystored".into()),
            ..Record::new("https://example.com/catalogs/pages/2.json")
        });
        let stored = index
            .stored("https://example.com/catalogs/pages/2.json")
            .unwrap();
        assert_eq!(stored.cid, "bafystored");
        assert!(
            index
                .stored("https://EXAMPLE.com:443/catalogs/pages/2.json")
                .is_some()
        );
    }

    #[test]
    fn configured_seeds_replace_the_built_in_ones() {
        assert_eq!(
            seeds(Some("https://registry.test, https://acme.test")),
            ["https://registry.test", "https://acme.test"]
        );
        assert!(seeds(Some("")).is_empty());
        assert!(!seeds(None).is_empty());
    }

    #[test]
    fn deleted_cids_are_the_superseded_and_never_foreign() {
        // a.example was imported again as bafya2; x.example still holds bafyshared.
        let known: BTreeSet<String> = ["bafya1", "bafyshared"].map(String::from).into();
        let held: BTreeSet<String> = ["bafya2", "bafyshared"].map(String::from).into();
        assert_eq!(retired(&known, &held), ["bafya1"]);
        // A record the explorer never stored is not in what it knew, so it is never deleted.
        assert!(!retired(&known, &held).contains(&"bafyforeign".to_string()));
        // The same documents again delete nothing.
        assert!(retired(&held, &held).is_empty());
    }

    /// Serves `page` at https://example.com/ and an empty catalog at /.well-known/ai-catalog.json.
    struct Host<'a> {
        page: &'a str,
        link: Option<&'a HeaderValue>,
    }

    impl Fetcher for Host<'_> {
        fn get(&self, url: &url::Url) -> Result<ai_catalog_discover::Response, String> {
            let (content_type, link_headers, body) = match url.path() {
                "/" => (
                    "text/html; charset=utf-8",
                    self.link
                        .iter()
                        .map(|l| l.to_str().unwrap().to_owned())
                        .collect(),
                    self.page.as_bytes().to_vec(),
                ),
                "/.well-known/ai-catalog.json" => (
                    "application/ai-catalog+json",
                    Vec::new(),
                    br#"{"specVersion":"0.9","host":{"displayName":"Example"},"entries":[]}"#
                        .to_vec(),
                ),
                _ => return Err(format!("unexpected request for {url}")),
            };
            Ok(ai_catalog_discover::Response {
                url: url.clone(),
                status: 200,
                content_type: Some(content_type.into()),
                link_headers,
                body,
            })
        }
    }

    #[test]
    fn pages_point_to_the_host_catalog_when_it_is_set() {
        let text = |page: &Bytes| std::str::from_utf8(page).unwrap().to_owned();
        let pages = Pages::new(Some("/.well-known/ai-catalog.json"));
        let link = pages.link.as_ref();
        assert_eq!(
            link.unwrap(),
            "</.well-known/ai-catalog.json>; rel=\"ai-catalog\"; type=\"application/ai-catalog+json\""
        );
        for page in [
            &pages.index,
            &pages.discover,
            &pages.publish,
            &pages.catalogs,
        ] {
            assert_eq!(text(page).matches(r#"<link rel="ai-catalog""#).count(), 1);
        }

        let found =
            |page, link| discover_with(&Host { page, link }, "https://example.com/").unwrap();
        let index = text(&pages.index);
        let by_header = found(&index, link);
        assert_eq!(by_header.method.as_str(), "link-header");
        assert_eq!(
            by_header.url.as_str(),
            "https://example.com/.well-known/ai-catalog.json"
        );
        assert_eq!(found(&index, None).method.as_str(), "html-link");

        let plain = Pages::new(None);
        assert!(plain.link.is_none());
        assert_eq!(plain.index, INDEX.as_bytes());
        assert_eq!(found(INDEX, None).method.as_str(), "well-known");
    }

    #[test]
    fn a_page_is_served_as_html_with_the_link_header() {
        let pages = Pages::new(Some("/.well-known/ai-catalog.json"));
        let response = pages.respond(&pages.index);

        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "text/html; charset=utf-8"
        );
        assert_eq!(response.headers().get(header::LINK), pages.link.as_ref());
    }

    #[test]
    fn host_catalog_url_takes_a_path_or_an_https_url() {
        assert_eq!(host_catalog_url(None), Ok(None));
        assert_eq!(host_catalog_url(Some(" ")), Ok(None));
        assert_eq!(
            host_catalog_url(Some(" /.well-known/ai-catalog.json ")),
            Ok(Some("/.well-known/ai-catalog.json"))
        );
        assert_eq!(
            host_catalog_url(Some("https://example.com/c.json?a=1&b=2")),
            Ok(Some("https://example.com/c.json?a=1&b=2"))
        );
        for bad in [
            "http://example.com/c.json",
            "//evil.example/c.json",
            "/c.json\"><script>",
            "/a b.json",
            "c.json",
        ] {
            assert!(host_catalog_url(Some(bad)).is_err(), "{bad}");
        }
    }

    struct Refuse;

    impl Fetcher for Refuse {
        fn get(&self, url: &url::Url) -> Result<ai_catalog_discover::Response, String> {
            Err(format!("fetched {url}"))
        }
    }

    #[test]
    fn a_directory_catalog_is_shown_without_fetching_the_publisher() {
        let bytes = br#"{"specVersion":"1.0","host":{"displayName":"Example"},"entries":[]}"#;
        let report = directory_report(
            &Refuse,
            "example.com",
            Some("https://example.com/.well-known/ai-catalog.json"),
            bytes,
            &directory::Scans::default(),
        );

        assert!(report.found);
        assert_eq!(report.method, Some("directory"));
        assert_eq!(
            report.url.as_deref(),
            Some("https://example.com/.well-known/ai-catalog.json")
        );
        assert!(report.outcome.starts_with("Fetched from Directory"));
        assert!(report.trace.is_empty());
        assert_eq!(report.host.as_deref(), Some("Example"));
        assert!(
            directory_report(
                &Refuse,
                "example.com",
                None,
                b"[]",
                &directory::Scans::default()
            )
            .outcome
            .contains("not an AI Catalog")
        );
    }

    #[test]
    fn a_scan_is_shown_only_on_the_entry_it_names() {
        let bytes = br#"{"specVersion":"1.0","host":{"displayName":"Example"},"entries":[
            {"identifier":"urn:air:example.com:one","type":"application/mcp-server-card+json","url":"https://example.com/one","version":"1"},
            {"identifier":"urn:air:example.com:two","type":"application/mcp-server-card+json","url":"https://example.com/two"}
        ]}"#;
        let scans = directory::Scans {
            entries: vec![directory::EntryScan {
                identifier: "urn:air:example.com:one".into(),
                version: "1".into(),
                digest: String::new(),
                scanner: "MCP",
                status: "completed",
                safe: false,
                severity: "high",
                findings: 2,
                details: Vec::new(),
                scanned_at: String::new(),
            }],
        };
        let report = directory_report(&Refuse, "example.com", None, bytes, &scans);

        let scan = report.entries[0].scan.as_ref().unwrap();
        assert!(!scan.safe);
        assert_eq!(scan.severity, "high");
        assert_eq!(scan.findings, 2);
        assert!(report.entries[1].scan.is_none());
        let listed = serde_json::to_value(&report.entries[1]).unwrap();
        assert!(listed.get("scan").is_none());
    }

    #[test]
    fn only_a_plain_https_address_is_a_catalog_base() {
        assert_eq!(
            catalog_base(Some("https://example.com/a")),
            Some("https://example.com/a".into())
        );
        assert!(catalog_base(Some("http://example.com/a")).is_none());
        assert!(catalog_base(Some("https://user:secret@example.com/a")).is_none());
        assert!(catalog_base(None).is_none());
    }

    #[test]
    fn a_directory_fallback_requests_the_catalog_url() {
        assert_eq!(
            http_input(
                Some("https://example.com/.well-known/ai-catalog.json"),
                "example.com"
            ),
            "https://example.com/.well-known/ai-catalog.json"
        );
        assert_eq!(
            http_input(Some("http://example.com/a"), "example.com"),
            "example.com"
        );
        let report = note_fallback(
            Report {
                outcome: "No AI Catalog found for example.com.".into(),
                ..empty("example.com".into(), Vec::new())
            },
            "Directory is not available",
        );
        assert!(report.outcome.starts_with("Directory is not available."));
        assert!(report.hints[0].contains("requested from its URL"));

        let missing = note_fallback(
            Report {
                outcome: "Found the catalog.".into(),
                ..empty("example.com".into(), Vec::new())
            },
            "Directory has no record for this catalog",
        );
        assert!(
            missing
                .outcome
                .starts_with("Directory has no record for this catalog.")
        );
        assert!(missing.hints[0].contains("requested from its URL"));
    }

    #[test]
    fn the_excerpt_is_cut_on_a_character_boundary() {
        let bytes = "é".repeat(MAX_RAW_BYTES);
        let (text, truncated) = excerpt(bytes.as_bytes());

        assert!(truncated);
        assert!(text.len() <= MAX_RAW_BYTES);
        assert_eq!(excerpt(b"{}"), ("{}".to_owned(), false));
    }
}
