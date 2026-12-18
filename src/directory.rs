// Copyright AI-Catalog Contributors (https://github.com/Agent-Card/ai-catalog-explorer)
// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

//! Reads an imported AI Catalog from Directory.
//!
//! `dirctl import` stores the catalog document on the OASF record, in the
//! `integration/ai_catalog` module. Discover uses that document when the index
//! record has a CID. When Directory does not answer, or it has no record for
//! that CID, the catalog is requested from its URL instead.
//!
//! A security scan of that record is a referrer of type
//! `agntcy.dir.security.v1.ScanReport`. Each report names the catalog entries
//! one scanner checked. Discover shows that result on the matching entry.
//! When Directory is off, or the reports cannot be read, nothing is added.

use std::collections::BTreeMap;
use std::time::Duration;

use agntcy_dir::Client;
use agntcy_dir::models::core_v1::{Record, RecordRef};
use agntcy_dir::models::store_v1::{PullReferrerRequest, PullReferrerResponse};
use serde::Serialize;

/// Same ceiling as an HTTP catalog body.
const MAX_CATALOG_BYTES: usize = 10 * 1024 * 1024;
const PULL_TIMEOUT: Duration = Duration::from_secs(10);
const MODULE: &str = "integration/ai_catalog";
/// Referrer type of a security scan report. Directory stores one per scanner.
const SCAN_REPORT: &str = "agntcy.dir.security.v1.ScanReport";
/// How many reports to read. Three scanners is the usual set; the rest is spare.
const MAX_REPORTS: usize = 8;
const MAX_SCAN_ROWS: usize = 1024;
const MAX_IDENTIFIER: usize = 2048;
const MAX_VERSION: usize = 128;
/// A finding count past this is shown as this. The figure is a display cap.
const MAX_FINDINGS: u32 = 100_000;

/// Whether `DIRECTORY_CLIENT_SERVER_ADDRESS` names a server, and the client for it.
///
/// The SDK otherwise connects to `127.0.0.1:8888`. An unset or blank variable
/// leaves Directory off: the flag is false and there is no client. A set address
/// that cannot be used is logged, and the flag stays true so a later lookup can
/// say Directory did not answer.
pub async fn client_from_env() -> (bool, Option<Client>) {
    if !server_address_is_set(
        std::env::var("DIRECTORY_CLIENT_SERVER_ADDRESS")
            .ok()
            .as_deref(),
    ) {
        return (false, None);
    }
    match Client::from_env().await {
        Ok(client) => (true, Some(client)),
        Err(error) => {
            eprintln!(
                "warning: Directory client is not available: {}",
                one_line(&error.to_string())
            );
            (true, None)
        }
    }
}

/// `DIRECTORY_CLIENT_SERVER_ADDRESS` opts in. Blank is the same as unset.
fn server_address_is_set(value: Option<&str>) -> bool {
    value.is_some_and(|value| !value.trim().is_empty())
}

/// Why a catalog document was not returned.
pub enum PullFailure {
    /// Directory did not answer. The catalog can be requested from its URL.
    Unavailable,
    /// Directory answered that it has no record for this CID. The catalog can
    /// be requested from its URL.
    Missing,
    /// Directory answered, and the catalog was not returned for another reason.
    Rejected(String),
}

/// Pulls the catalog document stored for `cid`.
///
/// `cid` must be the short token this process stored. The Directory address
/// comes from the client configuration, not from the request.
pub async fn pull_catalog(client: &Client, cid: &str) -> Result<Vec<u8>, PullFailure> {
    if !is_cid(cid) {
        return Err(PullFailure::Rejected(
            "the stored Directory identifier is not a CID".into(),
        ));
    }
    let pulled = match tokio::time::timeout(
        PULL_TIMEOUT,
        client.pull(vec![RecordRef {
            cid: cid.to_string(),
        }]),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => {
            eprintln!("warning: Directory did not answer in time");
            return Err(PullFailure::Unavailable);
        }
    };
    let records = pulled.map_err(classify)?;
    let record = pulled_record(&records)?;
    catalog_bytes(record).map_err(PullFailure::Rejected)
}

/// One pulled record. None means the CID is not in Directory.
fn pulled_record(records: &[Record]) -> Result<&Record, PullFailure> {
    match records {
        [record] => Ok(record),
        [] => Err(PullFailure::Missing),
        _ => Err(PullFailure::Rejected(
            "Directory returned more than one record.".into(),
        )),
    }
}

/// A connection or authentication failure means Directory is not available.
/// A missing record is also a reason to request the catalog from its URL.
/// Any other answer is kept, so a record that cannot be read is not replaced.
fn classify(error: agntcy_dir::Error) -> PullFailure {
    let detail = one_line(&error.to_string());
    eprintln!("warning: Directory pull failed: {detail}");
    if is_unavailable(&error) {
        PullFailure::Unavailable
    } else if is_missing(&error) {
        PullFailure::Missing
    } else {
        PullFailure::Rejected("Could not read this catalog from Directory.".into())
    }
}

/// Directory said this CID is not stored. The gRPC status text is
/// "Some requested entity was not found", and the server message says
/// "not found" as well.
fn is_missing(error: &agntcy_dir::Error) -> bool {
    error.to_string().to_ascii_lowercase().contains("not found")
}

fn is_unavailable(error: &agntcy_dir::Error) -> bool {
    match error {
        agntcy_dir::Error::Transport(_)
        | agntcy_dir::Error::Auth(_)
        | agntcy_dir::Error::Config(_) => true,
        agntcy_dir::Error::Rpc { source, .. } => {
            let text = source.to_string().to_ascii_lowercase();
            text.contains("unavailable")
                || text.contains("deadline exceeded")
                || text.contains("timed out")
                || text.contains("connect")
        }
        _ => false,
    }
}

/// The AI Catalog document embedded in an imported record.
fn catalog_bytes(record: &Record) -> Result<Vec<u8>, String> {
    let value = serde_json::to_value(record).map_err(|error| {
        eprintln!(
            "warning: Directory record could not be read: {}",
            one_line(&error.to_string())
        );
        "The Directory record could not be read.".to_string()
    })?;
    let modules = value
        .pointer("/data/modules")
        .and_then(|modules| modules.as_array())
        .ok_or("The Directory record has no modules.")?;
    let document = modules
        .iter()
        .find(|module| module.get("name").and_then(|name| name.as_str()) == Some(MODULE))
        .and_then(|module| module.pointer("/artifact/json"))
        .filter(|document| document.is_object())
        .ok_or("The Directory record has no AI Catalog document.")?;
    // A protobuf Struct stores every number as a float, so an attestation
    // `size` of `4741` comes back as `4741.0`. That field is the catalog
    // model's only integer. Other numbers stay as they were.
    let mut document = document.clone();
    write_attestation_sizes_as_integers(&mut document);
    let bytes = serde_json::to_vec(&document).map_err(|error| {
        eprintln!(
            "warning: Directory catalog could not be encoded: {}",
            one_line(&error.to_string())
        );
        "The Directory record could not be read.".to_string()
    })?;
    if bytes.len() > MAX_CATALOG_BYTES {
        return Err("The catalog document is too large.".into());
    }
    Ok(bytes)
}

/// Writes each attestation `size` as an integer when the float is a whole number.
/// A fractional `size`, and every other number, stays a float.
fn write_attestation_sizes_as_integers(value: &mut serde_json::Value) {
    let serde_json::Value::Object(fields) = value else {
        if let serde_json::Value::Array(items) = value {
            for item in items {
                write_attestation_sizes_as_integers(item);
            }
        }
        return;
    };
    if let Some(serde_json::Value::Array(attestations)) = fields.get_mut("attestations") {
        for attestation in attestations {
            write_one_attestation_size(attestation);
            write_attestation_sizes_as_integers(attestation);
        }
    }
    for (key, item) in fields.iter_mut() {
        if key != "attestations" {
            write_attestation_sizes_as_integers(item);
        }
    }
}

fn write_one_attestation_size(attestation: &mut serde_json::Value) {
    let Some(fields) = attestation.as_object_mut() else {
        return;
    };
    let Some(serde_json::Value::Number(number)) = fields.get_mut("size") else {
        return;
    };
    if let Some(whole) = whole_u64(number) {
        *number = whole;
    }
}

/// The `u64` a float encodes exactly, when it is a non-negative whole number.
fn whole_u64(number: &serde_json::Number) -> Option<serde_json::Number> {
    let float = number.as_f64()?;
    if !float.is_finite() || float < 0.0 || float.fract() != 0.0 {
        return None;
    }
    let unsigned = float as u64;
    (unsigned as f64 == float).then(|| unsigned.into())
}

/// A Directory CID is one short ASCII token. Anything else is not requested.
fn is_cid(value: &str) -> bool {
    (1..=128).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// One log line, with control characters turned into spaces.
pub fn one_line(text: &str) -> String {
    let mut flat = String::new();
    for c in text.chars().take(400) {
        if c.is_control() {
            if !flat.ends_with(' ') {
                flat.push(' ');
            }
        } else {
            flat.push(c);
        }
    }
    flat
}

/// One scanner's rollup for one catalog entry, already checked for shape.
#[derive(Clone)]
pub struct EntryScan {
    pub identifier: String,
    pub version: String,
    /// `MCP`, `Skill`, or `A2A`.
    pub scanner: &'static str,
    /// `completed`, `partial`, or `failed`.
    pub status: &'static str,
    pub safe: bool,
    /// `none`, `info`, `low`, `medium`, `high`, or `critical`.
    pub severity: &'static str,
    pub findings: u32,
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

/// Pulls scan reports for `cid` and keeps the per-entry rollups.
///
/// Any failure, including Directory being unreachable, is an empty list.
/// The caller then shows the catalog without scan results.
pub async fn pull_entry_scans(client: &Client, cid: &str) -> Vec<EntryScan> {
    if !is_cid(cid) {
        return Vec::new();
    }
    let pulled = match tokio::time::timeout(
        PULL_TIMEOUT,
        client.pull_referrer(vec![PullReferrerRequest {
            record_ref: Some(RecordRef {
                cid: cid.to_string(),
            }),
            referrer_type: Some(SCAN_REPORT.to_string()),
            referrer_ref: None,
        }]),
    )
    .await
    {
        Ok(Ok(responses)) => responses,
        Ok(Err(error)) => {
            // A record with no scan is the ordinary case. Other failures are
            // logged and then treated the same way: the page omits the scan.
            if !is_missing(&error) {
                eprintln!(
                    "warning: Directory scan reports were not read: {}",
                    one_line(&error.to_string())
                );
            }
            return Vec::new();
        }
        Err(_) => {
            eprintln!("warning: Directory scan reports were not read in time");
            return Vec::new();
        }
    };
    scans_from_responses(&pulled)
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
    for scan in scans {
        if scan.identifier == identifier && scan.version == version {
            by_scanner.entry(scan.scanner).or_default().add(scan);
        }
    }
    if by_scanner.is_empty() {
        return None;
    }
    let mut overall = Rollup::default();
    let scanners = by_scanner
        .iter()
        .map(|(name, roll)| {
            overall.contribute(roll);
            roll.view(name)
        })
        .collect();
    Some(overall.view_all(scanners))
}

fn scans_from_responses(responses: &[PullReferrerResponse]) -> Vec<EntryScan> {
    let mut scans = Vec::new();
    for response in responses.iter().take(MAX_REPORTS) {
        let Some(referrer) = response.referrer.as_ref() else {
            continue;
        };
        if referrer.r#type != SCAN_REPORT {
            continue;
        }
        let Some(data) = referrer.data.as_ref() else {
            continue;
        };
        let Ok(value) = serde_json::to_value(data) else {
            continue;
        };
        scans_in_report(&value, &mut scans);
    }
    scans
}

/// Entry rollups in one report. A report with no `entries` describes the
/// record as a whole and is not applied to every catalog entry.
fn scans_in_report(data: &serde_json::Value, scans: &mut Vec<EntryScan>) {
    if scans.len() >= MAX_SCAN_ROWS {
        return;
    }
    let Some(report) = data.as_object() else {
        return;
    };
    let Some(scanner) = field(report, "scannerType", "scanner_type").and_then(scanner_name) else {
        return;
    };
    let Some(entries) = field(report, "entries", "entries").and_then(|value| value.as_array())
    else {
        return;
    };
    for entry in entries {
        if scans.len() >= MAX_SCAN_ROWS {
            return;
        }
        if let Some(scan) = parse_entry(entry, scanner) {
            scans.push(scan);
        }
    }
}

fn parse_entry(value: &serde_json::Value, scanner: &'static str) -> Option<EntryScan> {
    let entry = value.as_object()?;
    let identifier = field(entry, "identifier", "identifier")?.as_str()?;
    if !valid_token(identifier, MAX_IDENTIFIER) {
        return None;
    }
    let version = match field(entry, "version", "version") {
        None => String::new(),
        Some(value) => {
            let text = value.as_str()?;
            if text.is_empty() {
                String::new()
            } else if valid_token(text, MAX_VERSION) {
                text.to_string()
            } else {
                return None;
            }
        }
    };
    let status = status_name(field(entry, "status", "status")?)?;
    let safe = field(entry, "isSafe", "is_safe")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let severity = field(entry, "maxSeverity", "max_severity")
        .map(severity_name)
        .unwrap_or("none");
    let findings = match field(entry, "findingCount", "finding_count") {
        None => 0,
        Some(value) => whole_u32(value)?.min(MAX_FINDINGS),
    };
    Some(EntryScan {
        identifier: identifier.to_string(),
        version,
        scanner,
        status,
        safe,
        severity,
        findings,
    })
}

fn field<'a>(
    object: &'a serde_json::Map<String, serde_json::Value>,
    camel: &str,
    snake: &str,
) -> Option<&'a serde_json::Value> {
    object.get(camel).or_else(|| object.get(snake))
}

/// A short string with no control characters. An empty string is rejected,
/// so a version uses this only when it is non-empty.
fn valid_token(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}

fn scanner_name(value: &serde_json::Value) -> Option<&'static str> {
    Some(match enum_token(value)?.as_str() {
        "SCANNER_TYPE_MCP" | "MCP" | "1" => "MCP",
        "SCANNER_TYPE_SKILL" | "SKILL" | "2" => "Skill",
        "SCANNER_TYPE_A2A" | "A2A" | "3" => "A2A",
        _ => return None,
    })
}

fn status_name(value: &serde_json::Value) -> Option<&'static str> {
    Some(match enum_token(value)?.as_str() {
        "SCAN_STATUS_COMPLETED" | "COMPLETED" | "1" => "completed",
        "SCAN_STATUS_PARTIAL" | "PARTIAL" | "2" => "partial",
        "SCAN_STATUS_FAILED" | "FAILED" | "3" => "failed",
        _ => return None,
    })
}

/// An unrecognized severity is shown as none. The safe or failed verdict
/// still stands; only the rank is unknown.
fn severity_name(value: &serde_json::Value) -> &'static str {
    match enum_token(value).as_deref() {
        Some("SEVERITY_INFO" | "INFO" | "2") => "info",
        Some("SEVERITY_LOW" | "LOW" | "3") => "low",
        Some("SEVERITY_MEDIUM" | "MEDIUM" | "4") => "medium",
        Some("SEVERITY_HIGH" | "HIGH" | "5") => "high",
        Some("SEVERITY_CRITICAL" | "CRITICAL" | "6") => "critical",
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

/// The enum name, or the number Directory stored in a protobuf Struct.
fn enum_token(value: &serde_json::Value) -> Option<String> {
    if let Some(text) = value.as_str() {
        if !valid_token(text, 64)
            || !text
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            return None;
        }
        return Some(text.to_ascii_uppercase());
    }
    whole_u32(value).map(|number| number.to_string())
}

/// A non-negative whole number that fits in `u32`. A fractional number is refused.
fn whole_u32(value: &serde_json::Value) -> Option<u32> {
    let number = value.as_number()?;
    if let Some(unsigned) = number.as_u64() {
        return u32::try_from(unsigned).ok();
    }
    let float = number.as_f64()?;
    if !float.is_finite() || float < 0.0 || float.fract() != 0.0 {
        return None;
    }
    let unsigned = float as u64;
    (unsigned as f64 == float)
        .then(|| u32::try_from(unsigned).ok())
        .flatten()
}

/// Combines every report from one scanner, then those scanners into one entry.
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
            severity: if failed {
                "none".to_string()
            } else {
                self.severity.to_string()
            },
            findings: if failed { 0 } else { self.findings },
        }
    }

    fn view_all(&self, scanners: Vec<ScannerView>) -> ScanView {
        let failed = self.verdicts == 0;
        ScanView {
            status: self.status().to_string(),
            safe: !failed && self.safe,
            severity: if failed {
                "none".to_string()
            } else {
                self.severity.to_string()
            },
            findings: if failed { 0 } else { self.findings },
            scanners,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn record(data: serde_json::Value) -> Record {
        serde_json::from_value(json!({ "data": data })).expect("record")
    }

    #[test]
    fn the_catalog_document_comes_from_the_ai_catalog_module() {
        let record = record(json!({
            "name": "Example",
            "modules": [{
                "name": "integration/ai_catalog",
                "artifact": {
                    "media_type": "application/ai-catalog+json",
                    "json": {
                        "specVersion": "1.0",
                        "host": {"displayName": "Example"},
                        "entries": []
                    }
                }
            }]
        }));

        let bytes = catalog_bytes(&record).unwrap();
        let document: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(document["specVersion"], "1.0");
        assert_eq!(document["host"]["displayName"], "Example");
        assert!(document["entries"].as_array().unwrap().is_empty());
    }

    #[test]
    fn an_attestation_size_float_becomes_an_integer() {
        let record = record(json!({
            "modules": [{
                "name": "integration/ai_catalog",
                "artifact": {
                    "json": {
                        "specVersion": "1.0",
                        "host": {"displayName": "Example"},
                        "entries": [{
                            "identifier": "urn:example:a",
                            "type": "application/json",
                            "url": "https://example.invalid/a",
                            "size": 10.0,
                            "trustManifests": [{
                                "attestations": [{
                                    "type": "note",
                                    "uri": "https://example.invalid/note",
                                    "size": 4741.0,
                                    "score": 2.0
                                }]
                            }]
                        }]
                    }
                }
            }]
        }));

        let bytes = catalog_bytes(&record).unwrap();
        let text = str::from_utf8(&bytes).unwrap();
        assert!(text.contains("\"size\":4741"), "{text}");
        assert!(!text.contains("4741.0"), "{text}");
        assert!(text.contains("\"size\":10.0"), "{text}");
        assert!(text.contains("\"score\":2.0"), "{text}");

        let catalog = ai_catalog::parse_slice(&bytes).expect("catalog");
        assert_eq!(
            catalog.entries[0].trust_manifests[0].attestations[0].size,
            Some(4741)
        );
    }

    #[test]
    fn a_record_without_the_module_is_refused() {
        let record = record(json!({
            "modules": [{ "name": "runtime/a2a", "artifact": { "json": { "name": "x" } } }]
        }));

        let error = catalog_bytes(&record).unwrap_err();
        assert!(error.contains("no AI Catalog"), "{error}");
    }

    #[test]
    fn the_directory_address_must_be_set() {
        assert!(!server_address_is_set(None));
        assert!(!server_address_is_set(Some("")));
        assert!(!server_address_is_set(Some("  ")));
        assert!(server_address_is_set(Some("dir.example.com:443")));
    }

    #[test]
    fn a_connection_failure_means_directory_is_unavailable() {
        assert!(is_unavailable(&agntcy_dir::Error::Auth("no token".into())));
        assert!(is_unavailable(&agntcy_dir::Error::Config(
            "bad address".into()
        )));
    }

    #[test]
    fn a_missing_record_can_fall_back() {
        let failure = classify(agntcy_dir::Error::InvalidArgument(
            "record not found".into(),
        ));
        assert!(matches!(failure, PullFailure::Missing));
        assert!(matches!(pulled_record(&[]), Err(PullFailure::Missing)));
    }

    #[test]
    fn another_pull_error_is_kept() {
        let failure = classify(agntcy_dir::Error::InvalidArgument("bad record".into()));
        match failure {
            PullFailure::Rejected(message) => {
                assert!(message.contains("Could not read"), "{message}")
            }
            PullFailure::Unavailable | PullFailure::Missing => {
                panic!("only a missing record should fall back")
            }
        }
    }

    #[test]
    fn a_cid_is_one_short_token() {
        assert!(is_cid("bafyexample"));
        assert!(!is_cid(""));
        assert!(!is_cid("not a cid"));
        assert!(!is_cid(&"a".repeat(129)));
    }

    fn scan_referrer(data: serde_json::Value) -> PullReferrerResponse {
        PullReferrerResponse {
            referrer: Some(agntcy_dir::models::core_v1::RecordReferrer {
                r#type: SCAN_REPORT.into(),
                data: Some(serde_json::from_value(data).expect("scan data")),
                ..Default::default()
            }),
        }
    }

    #[test]
    fn a_scan_report_names_the_entry_it_checked() {
        let scans = scans_from_responses(&[scan_referrer(json!({
            "scannerType": "SCANNER_TYPE_SKILL",
            "isSafe": true,
            "entries": [{
                "identifier": "urn:air:example.com:skill",
                "version": "1.0.0",
                "isSafe": true,
                "maxSeverity": "SEVERITY_MEDIUM",
                "status": "SCAN_STATUS_COMPLETED",
                "findingCount": 2.0
            }]
        }))]);

        let shown = scan_for("urn:air:example.com:skill", Some("1.0.0"), &scans).unwrap();
        assert!(shown.safe);
        assert_eq!(shown.status, "completed");
        assert_eq!(shown.severity, "medium");
        assert_eq!(shown.findings, 2);
        assert_eq!(shown.scanners[0].name, "Skill");
        assert!(scan_for("urn:air:example.com:skill", None, &scans).is_none());
        assert!(scan_for("urn:air:example.com:other", Some("1.0.0"), &scans).is_none());
    }

    #[test]
    fn a_failed_scanner_does_not_overturn_a_safe_one() {
        let scans = scans_from_responses(&[
            scan_referrer(json!({
                "scannerType": "SCANNER_TYPE_MCP",
                "entries": [{
                    "identifier": "urn:air:example.com:card",
                    "status": "SCAN_STATUS_COMPLETED",
                    "isSafe": true,
                    "maxSeverity": "SEVERITY_NONE"
                }]
            })),
            scan_referrer(json!({
                "scannerType": "SCANNER_TYPE_A2A",
                "entries": [{
                    "identifier": "urn:air:example.com:card",
                    "status": "SCAN_STATUS_FAILED"
                }]
            })),
        ]);

        let shown = scan_for("urn:air:example.com:card", None, &scans).unwrap();
        assert!(shown.safe);
        assert_eq!(shown.status, "partial");
        assert_eq!(shown.findings, 0);
        assert_eq!(
            shown
                .scanners
                .iter()
                .map(|scanner| scanner.name.as_str())
                .collect::<Vec<_>>(),
            ["A2A", "MCP"]
        );
        assert!(!shown.scanners[0].safe);
        assert!(shown.scanners[1].safe);
    }

    #[test]
    fn an_unsafe_scan_keeps_its_severity_when_is_safe_is_omitted() {
        let scans = scans_from_responses(&[scan_referrer(json!({
            "scanner_type": "2",
            "entries": [{
                "identifier": "urn:air:example.com:skill",
                "status": "COMPLETED",
                "max_severity": "HIGH",
                "finding_count": 1
            }]
        }))]);

        let shown = scan_for("urn:air:example.com:skill", Some(""), &scans).unwrap();
        assert!(!shown.safe);
        assert_eq!(shown.severity, "high");
        assert_eq!(shown.findings, 1);
        assert_eq!(shown.scanners[0].name, "Skill");
    }

    #[test]
    fn a_report_without_entries_or_of_another_type_is_skipped() {
        let mut other = scan_referrer(json!({
            "scannerType": "SCANNER_TYPE_MCP",
            "entries": [{
                "identifier": "urn:air:example.com:card",
                "status": "SCAN_STATUS_COMPLETED",
                "isSafe": false
            }]
        }));
        other.referrer.as_mut().unwrap().r#type = "agntcy.dir.sign.v1.Signature".into();
        let scans = scans_from_responses(&[
            other,
            scan_referrer(json!({
                "scannerType": "SCANNER_TYPE_MCP",
                "isSafe": false,
                "maxSeverity": "SEVERITY_HIGH"
            })),
            scan_referrer(json!({
                "scannerType": "SCANNER_TYPE_CUSTOM",
                "entries": [{
                    "identifier": "urn:air:example.com:card",
                    "status": "SCAN_STATUS_COMPLETED",
                    "isSafe": false
                }]
            })),
            PullReferrerResponse::default(),
        ]);

        assert!(scan_for("urn:air:example.com:card", None, &scans).is_none());
    }

    #[test]
    fn reports_past_the_cap_are_not_read() {
        let extra = scan_referrer(json!({
            "scannerType": "SCANNER_TYPE_SKILL",
            "entries": [{
                "identifier": "urn:air:example.com:only-extra",
                "status": "SCAN_STATUS_COMPLETED",
                "isSafe": true
            }]
        }));
        let mut responses = vec![
            scan_referrer(json!({
                "scannerType": "SCANNER_TYPE_MCP",
                "entries": [{
                    "identifier": "urn:air:example.com:card",
                    "status": "SCAN_STATUS_COMPLETED",
                    "isSafe": true
                }]
            }));
            MAX_REPORTS
        ];
        responses.push(extra);
        let scans = scans_from_responses(&responses);

        assert!(scan_for("urn:air:example.com:card", None, &scans).is_some());
        assert!(scan_for("urn:air:example.com:only-extra", None, &scans).is_none());
    }
}
