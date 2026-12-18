// Copyright AI-Catalog Contributors (https://github.com/Agent-Card/ai-catalog-explorer)
// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

//! The Directory the explorer imports catalogs into, read through its DIR API.
//!
//! [`Directory`] is all the explorer needs from it: the catalog document stored
//! for a CID, and Directory's scan of each entry of that catalog and of the
//! sub-catalogs it links. [`DirApi`] implements it over Directory's HTTP API at
//! `DIRECTORY_GATEWAY_URL`: `GET /v1/agents/{cid}/export?format=ai-catalog` for the
//! document, `GET /v1/agents/{cid}` for the scans. When Directory does not
//! answer, or has no record for the CID, the catalog is requested from its URL
//! instead; when the scans cannot be read, nothing is added.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::time::Duration;

use serde::Serialize;
use url::Url;

use crate::index::{self, Item};

/// Same ceiling as an HTTP catalog body.
const MAX_CATALOG_BYTES: usize = 10 * 1024 * 1024;
const PULL_TIMEOUT: Duration = Duration::from_secs(10);
/// The extension of a Directory entry that holds its scan.
const SCAN_RESULT: &str = "org.agntcy.dir.security.v1.ScanResult";
const MAX_SCAN_ROWS: usize = 1024;
const MAX_IDENTIFIER: usize = 2048;
const MAX_VERSION: usize = 128;
const MAX_DIGEST: usize = 256;
/// Finding details shown per entry once grouped, and the longest message.
const MAX_DETAILS: usize = 20;
const MAX_MESSAGE_CHARS: usize = 300;

/// What the explorer needs from Directory to show a catalog it imported.
pub trait Directory {
    /// The catalog document stored for `cid`, as it was imported.
    fn catalog(&self, cid: &str) -> impl Future<Output = Result<Vec<u8>, PullFailure>> + Send;

    /// Directory's latest verdict on each entry, one per scanner, with the
    /// findings that name the entry. Empty when there is none or it cannot be read.
    fn scans(&self, cid: &str) -> impl Future<Output = Scans> + Send;
}

/// Directory's DIR API, at `DIRECTORY_GATEWAY_URL`.
#[derive(Clone)]
pub struct DirApi {
    base: Url,
    http: reqwest::Client,
}

impl DirApi {
    /// Whether `DIRECTORY_GATEWAY_URL` is set, and the API at it. Unset or blank leaves
    /// Directory off. A set value that is not an http(s) URL is logged, and the
    /// flag stays true so a lookup can say Directory did not answer.
    pub fn from_env() -> (bool, Option<Self>) {
        let value = std::env::var("DIRECTORY_GATEWAY_URL").unwrap_or_default();
        if value.trim().is_empty() {
            return (false, None);
        }
        match Self::new(value.trim()) {
            Ok(api) => (true, Some(api)),
            Err(error) => {
                eprintln!("warning: DIRECTORY_GATEWAY_URL is not used: {error}");
                (true, None)
            }
        }
    }

    pub fn new(url: &str) -> Result<Self, String> {
        let mut base = Url::parse(url).map_err(|error| error.to_string())?;
        if !matches!(base.scheme(), "http" | "https") {
            return Err("not an http or https URL".into());
        }
        // Paths are joined onto it, so it ends in a slash.
        if !base.path().ends_with('/') {
            base.set_path(&format!("{}/", base.path()));
        }
        let http = reqwest::Client::builder()
            .user_agent("ai-catalog-explorer")
            .timeout(PULL_TIMEOUT)
            .build()
            .map_err(|error| error.to_string())?;
        Ok(Self { base, http })
    }

    /// The body Directory answers `path` with, at most `MAX_CATALOG_BYTES`.
    async fn get(&self, path: &str) -> Result<Vec<u8>, PullFailure> {
        let url = self
            .base
            .join(path)
            .map_err(|error| PullFailure::Rejected(error.to_string()))?;
        let response = self.http.get(url).send().await.map_err(|error| {
            eprintln!(
                "warning: Directory did not answer: {}",
                one_line(&error.to_string())
            );
            PullFailure::Unavailable
        })?;
        match response.status().as_u16() {
            200 => {}
            404 => return Err(PullFailure::Missing),
            status => {
                return Err(PullFailure::Rejected(format!(
                    "Directory answered HTTP {status}"
                )));
            }
        }
        let body = response
            .bytes()
            .await
            .map_err(|_| PullFailure::Unavailable)?;
        if body.len() > MAX_CATALOG_BYTES {
            return Err(PullFailure::Rejected("the answer is too large".into()));
        }
        Ok(body.to_vec())
    }
}

impl Directory for DirApi {
    async fn catalog(&self, cid: &str) -> Result<Vec<u8>, PullFailure> {
        if !is_cid(cid) {
            return Err(PullFailure::Rejected(
                "the stored Directory identifier is not a CID".into(),
            ));
        }
        self.get(&format!("v1/agents/{cid}/export?format=ai-catalog"))
            .await
    }

    async fn scans(&self, cid: &str) -> Scans {
        if !is_cid(cid) {
            return Scans::default();
        }
        match self.get(&format!("v1/agents/{cid}")).await {
            Ok(body) => serde_json::from_slice(&body)
                .map(|agent| scans_from_agent(&agent))
                .unwrap_or_default(),
            Err(_) => Scans::default(),
        }
    }
}

/// Why a catalog document was not returned.
pub enum PullFailure {
    /// Directory did not answer. The catalog can be requested from its URL.
    Unavailable,
    /// Directory has no record for this CID. The catalog can be requested from its URL.
    Missing,
    /// Directory answered, and the catalog was not returned for another reason.
    Rejected(String),
}

/// A Directory CID is one short ASCII token. Anything else is not requested.
fn is_cid(value: &str) -> bool {
    (1..=128).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// One log line, with control characters turned into spaces.
pub fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// One scanner's verdict on one catalog entry.
#[derive(Clone)]
pub struct EntryScan {
    pub identifier: String,
    pub version: String,
    /// The digest the entry pins, as `<algorithm>:<hex>`; empty when it pins none.
    pub digest: String,
    /// `MCP`, `Skill`, or `A2A`.
    pub scanner: &'static str,
    /// `completed`, `partial`, or `failed`.
    pub status: &'static str,
    pub safe: bool,
    /// `none`, `info`, `low`, `medium`, `high`, or `critical`.
    pub severity: &'static str,
    pub findings: u32,
    /// The findings Directory names this entry in.
    pub details: Vec<FindingView>,
    /// When Directory last scanned it.
    pub scanned_at: String,
}

/// Directory's scan of one catalog's entries.
#[derive(Clone, Default)]
pub struct Scans {
    pub entries: Vec<EntryScan>,
}

/// One finding, cut to size.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FindingView {
    pub scanner: String,
    pub severity: String,
    pub message: String,
    /// How many findings this one stands for: the same issue, reported once per tool or file.
    pub count: u32,
}

/// What the discover page shows for one entry.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScanView {
    /// `completed`, `partial`, or `failed`.
    pub status: String,
    pub safe: bool,
    pub severity: String,
    pub findings: u32,
    pub scanners: Vec<ScannerView>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub details: Vec<FindingView>,
    /// The latest of the scans behind it.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub scanned_at: String,
}

/// One scanner inside [`ScanView`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScannerView {
    pub name: String,
    pub status: String,
    pub safe: bool,
    pub severity: String,
    pub findings: u32,
}

/// The entry scans in Directory's answer for one record (`GET /v1/agents/{cid}`):
/// each scanner's verdict on each entry, with the findings whose `location`
/// names that entry, or all of them when the scanner checked one entry.
pub fn scans_from_agent(agent: &serde_json::Value) -> Scans {
    let mut scans = Scans::default();
    let reports = agent["extensions"][SCAN_RESULT]["reports"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    for report in reports {
        let Some(scanner) = report["scannerType"].as_str().and_then(scanner_name) else {
            continue;
        };
        let scanned_at = text(&report["updatedAt"], 40);
        let entries = report["entries"].as_array().map_or(&[][..], Vec::as_slice);
        let findings: Vec<(&str, FindingView)> = report["findings"]
            .as_array()
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .filter_map(|finding| {
                let message = short_text(finding["message"].as_str()?)?;
                let view = FindingView {
                    scanner: scanner.to_string(),
                    severity: severity_name(&finding["severity"]).to_string(),
                    message,
                    count: 1,
                };
                Some((finding["location"].as_str().unwrap_or_default(), view))
            })
            .collect();
        for entry in entries {
            if scans.entries.len() >= MAX_SCAN_ROWS {
                break;
            }
            let identifier = text(&entry["identifier"], MAX_IDENTIFIER);
            if identifier.is_empty() {
                continue;
            }
            let details = findings
                .iter()
                .filter(|(location, _)| entries.len() == 1 || *location == identifier)
                .map(|(_, finding)| finding.clone())
                .collect();
            let severity = severity_name(&entry["maxSeverity"]);
            scans.entries.push(EntryScan {
                version: text(&entry["version"], MAX_VERSION),
                digest: text(&entry["digest"], MAX_DIGEST),
                scanner,
                status: status_name(&entry["status"]),
                // A verdict without isSafe is unsafe when it names a severity.
                safe: entry["isSafe"]
                    .as_bool()
                    .unwrap_or(severity_rank(severity) == 0),
                severity,
                findings: entry["findingCount"]
                    .as_u64()
                    .map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX)),
                details,
                scanned_at: scanned_at.clone(),
                identifier,
            });
        }
    }
    scans
}

/// A string value, empty when absent, not a string, or longer than `max`.
fn text(value: &serde_json::Value, max: usize) -> String {
    value
        .as_str()
        .filter(|s| s.len() <= max)
        .unwrap_or_default()
        .to_string()
}

fn scanner_name(value: &str) -> Option<&'static str> {
    match value.to_ascii_uppercase().as_str() {
        "MCP" => Some("MCP"),
        "SKILL" => Some("Skill"),
        "A2A" => Some("A2A"),
        _ => None,
    }
}

fn status_name(value: &serde_json::Value) -> &'static str {
    match value.as_str().map(str::to_ascii_lowercase).as_deref() {
        Some("failed") => "failed",
        Some("partial") => "partial",
        _ => "completed",
    }
}

fn severity_name(value: &serde_json::Value) -> &'static str {
    match value.as_str().map(str::to_ascii_lowercase).as_deref() {
        Some("info") => "info",
        Some("low") => "low",
        Some("medium") => "medium",
        Some("high") => "high",
        Some("critical") => "critical",
        _ => "none",
    }
}

fn severity_rank(name: &str) -> u8 {
    match name {
        "info" => 1,
        "low" => 2,
        "medium" => 3,
        "high" => 4,
        "critical" => 5,
        _ => 0,
    }
}

/// Control characters become spaces and the text is cut to
/// `MAX_MESSAGE_CHARS`. Text with nothing left is refused.
fn short_text(text: &str) -> Option<String> {
    let flat: String = one_line(&text.chars().take(MAX_MESSAGE_CHARS).collect::<String>());
    let flat = flat.trim().to_string();
    (!flat.is_empty()).then_some(flat)
}

/// The scan to show for the entry named by `identifier` and `version`.
///
/// `version` is the catalog entry's version. A scan with a different version
/// is a different artifact, so it is not shown. `None` matches a scan that
/// did not record a version.
pub fn scan_for(identifier: &str, version: Option<&str>, scans: &[EntryScan]) -> Option<ScanView> {
    if scans.is_empty() || identifier.is_empty() {
        return None;
    }
    let version = version.unwrap_or("");
    let mut by_scanner: BTreeMap<&str, Rollup> = BTreeMap::new();
    let mut details = Vec::new();
    let mut scanned_at = "";
    for scan in scans {
        if scan.identifier == identifier && scan.version == version {
            by_scanner.entry(scan.scanner).or_default().add(scan);
            details.extend(scan.details.iter().cloned());
            scanned_at = scanned_at.max(scan.scanned_at.as_str());
        }
    }
    if by_scanner.is_empty() {
        return None;
    }
    let mut details = group_findings(details);
    details.sort_by_key(|finding| std::cmp::Reverse(severity_rank(&finding.severity)));
    details.truncate(MAX_DETAILS);
    let mut overall = Rollup::default();
    let scanners = by_scanner
        .iter()
        .map(|(name, roll)| {
            overall.contribute(roll);
            roll.view(name)
        })
        .collect();
    let mut view = overall.view_all(scanners);
    view.details = details;
    view.scanned_at = scanned_at.to_string();
    Some(view)
}

/// The scan of the same entry made in another catalog: as [`scan_for`], but
/// only from scans that pin the digest this entry pins. Identifier and version
/// are the publisher's choice, so another catalog can reuse them for other
/// bytes; the digest names the bytes. An entry with no digest gets no scan.
pub fn scan_for_pinned(
    identifier: &str,
    version: Option<&str>,
    digest: Option<&str>,
    scans: &[EntryScan],
) -> Option<ScanView> {
    let digest = digest.filter(|digest| !digest.is_empty())?;
    let pinned: Vec<EntryScan> = scans
        .iter()
        .filter(|scan| scan.digest.eq_ignore_ascii_case(digest))
        .cloned()
        .collect();
    scan_for(identifier, version, &pinned)
}

/// Merges findings that report one issue several times, such as the same check
/// failing on each tool of a server: same scanner and severity, and the same
/// message once its subject and quoted names are set aside. The first of each
/// group stays, in order, with the group's count.
fn group_findings(findings: Vec<FindingView>) -> Vec<FindingView> {
    let mut groups: Vec<(String, FindingView)> = Vec::new();
    for finding in findings {
        let key = format!(
            "{}\0{}\0{}",
            finding.scanner,
            finding.severity,
            finding_key(&finding.message)
        );
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, first)) => first.count = first.count.saturating_add(finding.count),
            None => groups.push((key, finding)),
        }
    }
    groups.into_iter().map(|(_, finding)| finding).collect()
}

/// A message's leading `[tags]`, then its text without a leading subject (as in
/// `send_email: `) and with each 'quoted' name emptied.
fn finding_key(message: &str) -> String {
    let mut rest = message.trim_start();
    let mut key = String::new();
    while rest.starts_with('[') {
        let Some(end) = rest.find(']') else { break };
        key.push_str(&rest[..=end]);
        rest = rest[end + 1..].trim_start();
    }
    if let Some((subject, text)) = rest.split_once(": ")
        && !subject.contains(char::is_whitespace)
    {
        rest = text;
    }
    let mut quoted = false;
    for c in rest.chars() {
        if c == '\'' {
            quoted = !quoted;
            key.push(c);
        } else if !quoted {
            key.push(c);
        }
    }
    key
}

/// What the catalogs page shows for one catalog: its entries' scans, rolled up.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CatalogScan {
    /// Entries with a verdict.
    pub scanned: u32,
    /// Of those, the entries that are not safe.
    pub unsafe_entries: u32,
    /// The highest severity among the entries with a verdict.
    pub severity: String,
    /// Entries whose scans could not run.
    pub failed: u32,
    /// The catalog's own artifact entries Directory has no verdict on.
    pub unscanned: u32,
}

/// The entry scans of one catalog, rolled up as [`scan_for`] shows each entry:
/// those of its entries, and of the entries of the sub-catalogs it links,
/// which Directory scans with it. A sub-catalog's own entry, the verdict on
/// what it lists, is not counted again. `items` are the catalog's entries.
/// `None` when no entry was scanned.
pub fn catalog_scan(scans: &Scans, items: &[Item]) -> Option<CatalogScan> {
    let rollups: Vec<&str> = items
        .iter()
        .filter(|i| i.entry_type == index::CATALOG_TYPE)
        .map(|i| i.identifier.as_str())
        .collect();
    let mut keys: Vec<(&str, &str)> = scans
        .entries
        .iter()
        .filter(|scan| !rollups.contains(&scan.identifier.as_str()))
        .map(|scan| (scan.identifier.as_str(), scan.version.as_str()))
        .collect();
    keys.sort_unstable();
    keys.dedup();
    let mut summary = CatalogScan {
        scanned: 0,
        unsafe_entries: 0,
        severity: "none".to_string(),
        failed: 0,
        unscanned: 0,
    };
    let artifacts: BTreeSet<&str> = items
        .iter()
        .filter(|i| i.entry_type != index::CATALOG_TYPE)
        .map(|i| i.identifier.as_str())
        .collect();
    summary.unscanned = artifacts
        .iter()
        .filter(|id| !scans.entries.iter().any(|scan| scan.identifier == **id))
        .count()
        .try_into()
        .unwrap_or(u32::MAX);
    for (identifier, version) in keys {
        let Some(view) = scan_for(identifier, Some(version), &scans.entries) else {
            continue;
        };
        if view.status == "failed" {
            summary.failed += 1;
            continue;
        }
        summary.scanned += 1;
        summary.unsafe_entries += u32::from(!view.safe);
        if severity_rank(&view.severity) > severity_rank(&summary.severity) {
            summary.severity = view.severity;
        }
    }
    (summary.scanned + summary.failed > 0).then_some(summary)
}

/// Combines every verdict from one scanner, then those scanners into one entry.
///
/// `safe` starts true so the first real verdict can clear it. A scanner that
/// reached no verdict never reads that flag.
struct Rollup {
    verdicts: u32,
    failures: u32,
    safe: bool,
    severity: &'static str,
    findings: u32,
}

impl Default for Rollup {
    fn default() -> Self {
        Self {
            verdicts: 0,
            failures: 0,
            safe: true,
            severity: "none",
            findings: 0,
        }
    }
}

impl Rollup {
    fn add(&mut self, scan: &EntryScan) {
        match scan.status {
            "failed" => self.failures += 1,
            "partial" => {
                self.failures += 1;
                self.record(scan);
            }
            _ => self.record(scan),
        }
    }

    fn record(&mut self, scan: &EntryScan) {
        self.verdicts += 1;
        self.safe &= scan.safe;
        if severity_rank(scan.severity) > severity_rank(self.severity) {
            self.severity = scan.severity;
        }
        self.findings = self.findings.saturating_add(scan.findings);
    }

    /// Folds one scanner into the entry. A scanner that reached no verdict
    /// does not make the entry unsafe.
    fn contribute(&mut self, other: &Rollup) {
        if other.verdicts > 0 {
            self.verdicts += 1;
            self.safe &= other.safe;
            if severity_rank(other.severity) > severity_rank(self.severity) {
                self.severity = other.severity;
            }
            self.findings = self.findings.saturating_add(other.findings);
        }
        if other.failures > 0 {
            self.failures += 1;
        }
    }

    fn status(&self) -> &'static str {
        if self.failures == 0 {
            "completed"
        } else if self.verdicts == 0 {
            "failed"
        } else {
            "partial"
        }
    }

    fn view(&self, name: &str) -> ScannerView {
        let failed = self.verdicts == 0;
        ScannerView {
            name: name.to_string(),
            status: self.status().to_string(),
            safe: !failed && self.safe,
            severity: if failed { "none" } else { self.severity }.to_string(),
            findings: if failed { 0 } else { self.findings },
        }
    }

    fn view_all(&self, scanners: Vec<ScannerView>) -> ScanView {
        let failed = self.verdicts == 0;
        ScanView {
            status: self.status().to_string(),
            safe: !failed && self.safe,
            severity: if failed { "none" } else { self.severity }.to_string(),
            findings: if failed { 0 } else { self.findings },
            scanners,
            details: Vec::new(),
            scanned_at: String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Directory's answer for one record whose scanners checked `reports`.
    fn agent(reports: serde_json::Value) -> serde_json::Value {
        json!({ "extensions": { SCAN_RESULT: { "isSafe": false, "reports": reports } } })
    }

    #[test]
    fn each_scanner_gives_its_verdict_on_each_entry() {
        let scans = scans_from_agent(&agent(json!([
            {"scannerType": "MCP", "updatedAt": "2026-12-18T15:43:23Z", "entries": [
                {"identifier": "urn:air:a:mcp", "version": "1.0.0", "digest": "sha256:aa", "isSafe": false, "maxSeverity": "HIGH", "findingCount": 3, "status": "completed"}
            ]},
            {"scannerType": "A2A", "entries": [
                {"identifier": "urn:air:a:mcp", "version": "1.0.0", "status": "failed"}
            ]},
            {"scannerType": "OTHER", "entries": [{"identifier": "urn:air:a:mcp"}]}
        ])));

        assert_eq!(scans.entries.len(), 2);
        let shown = scan_for("urn:air:a:mcp", Some("1.0.0"), &scans.entries).unwrap();
        assert!(!shown.safe);
        assert_eq!(shown.status, "partial");
        assert_eq!(shown.severity, "high");
        assert_eq!(shown.findings, 3);
        assert_eq!(shown.scanned_at, "2026-12-18T15:43:23Z");
        assert_eq!(
            shown
                .scanners
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>(),
            ["A2A", "MCP"]
        );
        // Another version is another artifact.
        assert!(scan_for("urn:air:a:mcp", None, &scans.entries).is_none());
    }

    #[test]
    fn a_finding_goes_to_the_entry_its_location_names() {
        let scans = scans_from_agent(&agent(json!([
            {"scannerType": "SKILL", "findings": [
                {"severity": "HIGH", "message": "exfiltrates data", "location": "urn:air:a:one"},
                {"severity": "LOW", "message": "no license", "location": "urn:air:a:two"},
                {"severity": "LOW", "message": "about the whole catalog"}
            ], "entries": [
                {"identifier": "urn:air:a:one", "isSafe": false, "maxSeverity": "HIGH", "findingCount": 1},
                {"identifier": "urn:air:a:two", "isSafe": true, "maxSeverity": "LOW", "findingCount": 1}
            ]}
        ])));

        let one = scan_for("urn:air:a:one", None, &scans.entries).unwrap();
        assert_eq!(one.details.len(), 1);
        assert_eq!(one.details[0].message, "exfiltrates data");
        assert_eq!(
            scan_for("urn:air:a:two", None, &scans.entries)
                .unwrap()
                .details[0]
                .severity,
            "low"
        );
    }

    #[test]
    fn a_scanner_of_one_entry_gives_it_every_finding_and_repeats_are_one_reason() {
        let scans = scans_from_agent(&agent(json!([
            {"scannerType": "MCP", "findings": [
                {"severity": "HIGH", "message": "[remote https://a.example/mcp] [readiness] send: Tool 'send' does not specify a timeout."},
                {"severity": "HIGH", "message": "[remote https://a.example/mcp] [readiness] read: Tool 'read' does not specify a timeout."},
                {"severity": "MEDIUM", "message": "line\nbreak"}
            ], "entries": [
                {"identifier": "urn:air:a:mcp", "isSafe": false, "maxSeverity": "HIGH", "findingCount": 3}
            ]}
        ])));

        let shown = scan_for("urn:air:a:mcp", None, &scans.entries).unwrap();
        assert_eq!(shown.details.len(), 2);
        assert_eq!(shown.details[0].count, 2);
        assert_eq!(shown.details[1].message, "line break");
    }

    #[test]
    fn a_scan_from_another_catalog_must_pin_the_same_digest() {
        let scans = scans_from_agent(&agent(json!([
            {"scannerType": "MCP", "entries": [
                {"identifier": "urn:air:a:mailer", "digest": "sha256:aa", "isSafe": true, "maxSeverity": "NONE"}
            ]}
        ])));
        let id = "urn:air:a:mailer";

        assert!(scan_for_pinned(id, None, Some("sha256:aa"), &scans.entries).is_some());
        assert!(scan_for_pinned(id, None, Some("SHA256:AA"), &scans.entries).is_some());
        // The same name for other bytes, or for bytes no digest names, borrows nothing.
        assert!(scan_for_pinned(id, None, Some("sha256:bb"), &scans.entries).is_none());
        assert!(scan_for_pinned(id, None, None, &scans.entries).is_none());
    }

    #[test]
    fn a_record_without_a_scan_has_no_entry_scans() {
        assert!(scans_from_agent(&json!({})).entries.is_empty());
        assert!(
            scans_from_agent(&json!({"extensions": {SCAN_RESULT: {"reports": "?"}}}))
                .entries
                .is_empty()
        );
    }

    #[test]
    fn a_catalog_scan_counts_its_sub_catalogs_entries_once() {
        let entry = |id: &str, safe: bool, severity: &str| json!({"identifier": id, "status": "completed", "isSafe": safe, "maxSeverity": severity});
        let item = |id: &str, entry_type: &str| Item {
            identifier: id.into(),
            name: None,
            entry_type: entry_type.into(),
            endorsed: false,
        };
        // Directory scans a sub-catalog's entries with the catalog, and gives the
        // sub-catalog's entry the verdict on them.
        let scans = scans_from_agent(&agent(json!([{
            "scannerType": "SKILL",
            "entries": [
                entry("urn:a:own", true, "INFO"),
                entry("urn:a:tools", false, "HIGH"),
                entry("urn:a:sub-safe", true, "NONE"),
                entry("urn:a:sub-unsafe", false, "HIGH"),
            ]
        }])));
        let items = [
            item("urn:a:own", "application/agent-skills+md"),
            item("urn:a:local", "application/mcp-server+json"),
            item("urn:a:tools", index::CATALOG_TYPE),
        ];

        assert_eq!(
            catalog_scan(&scans, &items),
            Some(CatalogScan {
                scanned: 3,
                unsafe_entries: 1,
                severity: "high".to_string(),
                failed: 0,
                unscanned: 1,
            })
        );
    }

    #[test]
    fn a_catalog_scan_rolls_up_its_entries() {
        let entry = |id: &str, status: &str, safe: bool, severity: &str| json!({"identifier": id, "status": status, "isSafe": safe, "maxSeverity": severity});
        let scans = scans_from_agent(&agent(json!([
            {
                "scannerType": "SKILL",
                "entries": [
                    entry("urn:air:example.com:a", "completed", true, "INFO"),
                    entry("urn:air:example.com:b", "completed", false, "HIGH"),
                    entry("urn:air:example.com:c", "failed", false, "NONE"),
                ]
            },
            {
                "scannerType": "MCP",
                "entries": [entry("urn:air:example.com:a", "completed", false, "MEDIUM")]
            },
        ])));

        assert_eq!(
            catalog_scan(&scans, &[]),
            Some(CatalogScan {
                scanned: 2,
                unsafe_entries: 2,
                severity: "high".to_string(),
                failed: 1,
                unscanned: 0,
            })
        );
        assert_eq!(catalog_scan(&Scans::default(), &[]), None);
    }

    #[test]
    fn a_cid_is_one_short_token() {
        assert!(is_cid(
            "baeareiclasbu6m227y7lj66ngsojzp2mo4ni63mq7zezjrbc64s5pg24su"
        ));
        assert!(!is_cid(""));
        assert!(!is_cid("../v1/agents"));
        assert!(!is_cid(&"a".repeat(129)));
    }

    #[test]
    fn directory_url_must_be_http() {
        assert!(DirApi::new("http://localhost:38889").is_ok());
        assert_eq!(
            DirApi::new("https://dir.example/api")
                .unwrap()
                .base
                .as_str(),
            "https://dir.example/api/"
        );
        assert!(DirApi::new("ftp://dir.example").is_err());
        assert!(DirApi::new("not a url").is_err());
    }

    /// Serves Directory's DIR API for one CID on a local port.
    async fn serve(catalog: &'static str, agent: serde_json::Value) -> DirApi {
        use axum::{Json, Router, routing::get};
        let app = Router::new()
            .route(
                "/v1/agents/bafyone/export",
                get(move || async move { catalog }),
            )
            .route(
                "/v1/agents/bafyone",
                get(move || async move { Json(agent) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        DirApi::new(&format!("http://{address}")).unwrap()
    }

    #[tokio::test]
    async fn the_dir_api_gives_the_catalog_and_its_scans() {
        let api = serve(
            r#"{"specVersion":"1.0","entries":[]}"#,
            agent(json!([{"scannerType": "SKILL", "entries": [{"identifier": "urn:air:a:s", "isSafe": true}]}])),
        )
        .await;

        assert_eq!(
            api.catalog("bafyone").await.ok().unwrap(),
            br#"{"specVersion":"1.0","entries":[]}"#
        );
        assert_eq!(api.scans("bafyone").await.entries.len(), 1);
        assert!(matches!(
            api.catalog("bafytwo").await,
            Err(PullFailure::Missing)
        ));
        assert!(api.scans("bafytwo").await.entries.is_empty());
        assert!(matches!(
            api.catalog("../x").await,
            Err(PullFailure::Rejected(_))
        ));
    }
}
