// Copyright AI-Catalog Contributors (https://github.com/Agent-Card/ai-catalog-explorer)
// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

//! The catalogs the explorer knows about, kept in memory and saved to a JSON file.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

const MAX_ITEMS: usize = 100;
pub const MAX_RECORDS: usize = 500;

#[derive(Clone, Serialize, Deserialize)]
pub struct Item {
    pub identifier: String,
    pub name: Option<String>,
    pub entry_type: String,
    pub endorsed: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Record {
    /// What was asked for: a domain or a catalog address.
    pub input: String,
    pub catalog_url: Option<String>,
    pub method: Option<String>,
    /// `ok` or `unreachable`.
    pub status: String,
    pub reason: Option<String>,
    pub level: Option<String>,
    pub valid: bool,
    pub host: Option<String>,
    pub items: Vec<Item>,
    /// Seconds since the Unix epoch.
    pub checked: u64,
    /// CID of the OASF record in Directory that stores this catalog.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cid: Option<String>,
    /// SHA-256 of the catalog document behind `cid`, as it was imported.
    /// `None` with a CID means the document changed since: the crawler
    /// imports it again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported_digest: Option<String>,
    /// Whether this explorer's import created the record behind `cid`. Only
    /// such a record is ever deleted from Directory.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub owned: bool,
}

impl Record {
    pub fn new(input: &str) -> Self {
        Self {
            input: input.trim().to_string(),
            catalog_url: None,
            method: None,
            status: "unreachable".into(),
            reason: None,
            level: None,
            valid: false,
            host: None,
            items: Vec::new(),
            checked: now(),
            cid: None,
            imported_digest: None,
            owned: false,
        }
    }

    /// `trusted`, `discoverable`, `minimal`, `invalid` or `unreachable`.
    fn rating(&self) -> &str {
        if self.status != "ok" {
            "unreachable"
        } else if !self.valid {
            "invalid"
        } else {
            self.level.as_deref().unwrap_or("unknown")
        }
    }

    fn is(&self, other: &Record) -> bool {
        same_input(&self.input, &other.input)
            || (self.catalog_url.is_some() && self.catalog_url == other.catalog_url)
    }
}

/// Whether two inputs name the same catalog. A URL compares exactly: its path
/// and query are case-sensitive, and the URL parser already lowercases its
/// scheme and host. A bare domain ignores case.
pub fn same_input(a: &str, b: &str) -> bool {
    input_key(a) == input_key(b)
}

/// `input` in the form [`same_input`] compares, for a set of inputs.
pub fn input_key(input: &str) -> String {
    if input.contains("://") {
        // The parser lowercases the scheme and host; the path and query keep their case.
        url::Url::parse(input).map_or_else(|_| input.to_string(), String::from)
    } else {
        input.to_ascii_lowercase()
    }
}

#[derive(Default, Deserialize)]
pub struct Query {
    #[serde(default)]
    pub q: String,
    #[serde(default, rename = "type")]
    pub entry_type: String,
    #[serde(default)]
    pub level: String,
    #[serde(default)]
    pub method: String,
}

#[derive(Serialize)]
pub struct Stats {
    catalogs: usize,
    entries: usize,
    endorsed: usize,
    levels: BTreeMap<String, usize>,
    types: Vec<(String, usize)>,
    methods: BTreeMap<String, usize>,
    last_checked: u64,
}

#[derive(Serialize)]
pub struct Hit {
    #[serde(flatten)]
    record: Record,
    rating: String,
    /// How many sub-catalogs this catalog links. Directory scans their entries with it.
    sub_catalogs: usize,
    /// The artifact entries of this catalog.
    artifacts: usize,
    /// The CID Directory holds for this catalog, and all its entries.
    #[serde(skip)]
    stored: Option<(String, Vec<Item>)>,
    /// Directory's scan of the catalog's entries and of its sub-catalogs'
    /// entries, when Directory holds them.
    #[serde(skip_serializing_if = "Option::is_none")]
    scan: Option<crate::directory::CatalogScan>,
}

#[derive(Serialize)]
pub struct Answer {
    stats: Stats,
    records: Vec<Hit>,
}

impl Answer {
    /// The position of each listed catalog Directory holds, with its CID and entries.
    pub fn stored(&self) -> Vec<(usize, String, Vec<Item>)> {
        self.records
            .iter()
            .enumerate()
            .filter_map(|(position, hit)| {
                let (cid, items) = hit.stored.clone()?;
                Some((position, cid, items))
            })
            .collect()
    }

    pub fn set_scan(&mut self, position: usize, scan: Option<crate::directory::CatalogScan>) {
        if let Some(hit) = self.records.get_mut(position) {
            hit.scan = scan;
        }
    }
}

pub struct Index {
    path: PathBuf,
    records: Mutex<Vec<Record>>,
}

/// A catalog whose document lives in Directory.
pub struct StoredCatalog {
    pub cid: String,
    pub catalog_url: Option<String>,
    /// The catalog's entries, as the index keeps them.
    pub items: Vec<Item>,
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl Index {
    pub fn load(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let records = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            path,
            records: Mutex::new(records),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Record>> {
        self.records.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn inputs(&self) -> Vec<String> {
        self.lock().iter().map(|r| r.input.clone()).collect()
    }

    /// Every CID the index holds.
    pub fn cids(&self) -> BTreeSet<String> {
        self.lock().iter().filter_map(|r| r.cid.clone()).collect()
    }

    /// The CIDs whose records this explorer's imports created.
    pub fn owned_cids(&self) -> BTreeSet<String> {
        self.lock()
            .iter()
            .filter(|r| r.owned)
            .filter_map(|r| r.cid.clone())
            .collect()
    }

    /// Whether a record holds `cid` as one this explorer's import created.
    pub fn owns(&self, cid: &str) -> bool {
        self.lock()
            .iter()
            .any(|r| r.owned && r.cid.as_deref() == Some(cid))
    }

    pub fn record(&self, input: &str) -> Option<Record> {
        self.lock()
            .iter()
            .find(|r| same_input(&r.input, input))
            .cloned()
    }

    /// The CID of the catalog last imported for `input`, with the digest of that
    /// document when it is known.
    pub fn imported(&self, input: &str) -> Option<(String, Option<String>)> {
        self.lock()
            .iter()
            .find(|r| same_input(&r.input, input))
            .and_then(|r| Some((r.cid.clone()?, r.imported_digest.clone())))
    }

    /// The Directory CID for a discover query, matched on the input or the catalog address.
    ///
    /// `None` when this catalog was not imported. `url` is the address the catalog
    /// was served from, when that address is still known.
    /// A URL is also matched as the URL parser writes it, so a sub-catalog is
    /// found by the address its catalog's page links.
    pub fn stored(&self, query: &str) -> Option<StoredCatalog> {
        let query = query.trim();
        let parsed = url::Url::parse(query).map(String::from).ok();
        let same = |text: &str| {
            same_input(text, query) || parsed.as_deref().is_some_and(|p| same_input(text, p))
        };
        self.lock().iter().find_map(|r| {
            let cid = r.cid.clone()?;
            if !(same(&r.input) || r.catalog_url.as_deref().is_some_and(same)) {
                return None;
            }
            Some(StoredCatalog {
                cid,
                catalog_url: r.catalog_url.clone(),
                items: r.items.clone(),
            })
        })
    }

    /// Each catalog the index found: its host (or input), and the address it was served from.
    pub fn found_catalogs(&self) -> Vec<(String, String)> {
        self.lock()
            .iter()
            .filter(|r| r.status == "ok")
            .filter_map(|r| {
                let url = r.catalog_url.clone()?;
                Some((r.host.clone().unwrap_or_else(|| r.input.clone()), url))
            })
            .collect()
    }

    /// Each catalog Directory holds: its host (or input), and its CID.
    pub fn stored_catalogs(&self) -> Vec<(String, String)> {
        self.lock()
            .iter()
            .filter_map(|r| {
                let label = r.host.clone().unwrap_or_else(|| r.input.clone());
                r.cid.clone().map(|cid| (label, cid))
            })
            .collect()
    }

    /// Where the fetched catalog document for `input` is stored.
    ///
    /// `None` when the index itself is not stored in a file.
    pub fn catalog_file(&self, input: &str) -> Option<PathBuf> {
        if self.path.as_os_str().is_empty() {
            return None;
        }
        let parent = self
            .path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        Some(
            parent
                .join("catalogs")
                .join(format!("{}.json", catalog_name(input))),
        )
    }

    pub fn contains(&self, record: &Record) -> bool {
        self.lock().iter().any(|r| r.is(record))
    }

    /// Adds the record or replaces the one for the same catalog, then saves.
    pub fn upsert(&self, mut record: Record) {
        record.items.truncate(MAX_ITEMS);
        let mut records = self.lock();
        match records.iter().position(|r| r.is(&record)) {
            Some(i) => records[i] = record,
            None => records.push(record),
        }
        self.save(&records);
    }

    fn save(&self, records: &[Record]) {
        if self.path.as_os_str().is_empty() {
            return;
        }
        let temp = self.path.with_extension("tmp");
        let written = serde_json::to_vec_pretty(records)
            .map_err(std::io::Error::other)
            .and_then(|bytes| std::fs::write(&temp, bytes))
            .and_then(|()| std::fs::rename(&temp, &self.path));
        if let Err(error) = written {
            eprintln!("cannot save {}: {error}", self.path.display());
        }
    }

    pub fn query(&self, query: &Query) -> Answer {
        let records = self.lock();
        let q = query.q.trim().to_lowercase();
        let has = |text: &str| text.to_lowercase().contains(&q);
        let mut hits = Vec::new();
        for r in records.iter() {
            let rating = r.rating();
            let wanted = |filter: &str, value: Option<&str>| {
                filter.is_empty() || value.is_some_and(|v| v == filter)
            };
            if !wanted(&query.level, Some(rating)) || !wanted(&query.method, r.method.as_deref()) {
                continue;
            }
            let record_hit = q.is_empty()
                || has(&r.input)
                || r.catalog_url.as_deref().is_some_and(has)
                || r.host.as_deref().is_some_and(has);
            let items: Vec<Item> = r
                .items
                .iter()
                .filter(|i| query.entry_type.is_empty() || i.entry_type == query.entry_type)
                .filter(|i| record_hit || has(&i.identifier) || i.name.as_deref().is_some_and(has))
                .cloned()
                .collect();
            if (query.entry_type.is_empty() || !items.is_empty())
                && (record_hit || !items.is_empty())
            {
                hits.push(Hit {
                    record: Record { items, ..r.clone() },
                    rating: rating.to_string(),
                    sub_catalogs: sub_catalogs(&r.items),
                    artifacts: artifacts(&r.items),
                    stored: r.cid.clone().map(|cid| (cid, r.items.clone())),
                    scan: None,
                });
            }
        }
        hits.sort_by(|a, b| {
            rank(&a.rating)
                .cmp(&rank(&b.rating))
                .then_with(|| b.record.items.len().cmp(&a.record.items.len()))
                .then_with(|| a.record.input.cmp(&b.record.input))
        });
        Answer {
            stats: stats(&records),
            records: hits,
        }
    }
}

/// A file name for `input` that cannot escape the catalogs directory.
fn catalog_name(input: &str) -> String {
    let mut name = String::new();
    for c in input.trim().chars() {
        if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
            name.push(c);
        } else {
            name.push('_');
        }
    }
    let name = name.trim_matches('_');
    if name.is_empty() {
        "catalog".into()
    } else if name.len() > 120 {
        name[..120].to_string()
    } else {
        name.to_string()
    }
}

fn rank(rating: &str) -> u8 {
    match rating {
        "trusted" => 0,
        "discoverable" => 1,
        "minimal" => 2,
        "invalid" => 3,
        _ => 4,
    }
}

/// The type of an entry that is a sub-catalog.
pub const CATALOG_TYPE: &str = "application/ai-catalog+json";

/// The artifact entries of a catalog, each counted once: a sub-catalog is not an artifact.
pub fn artifacts(items: &[Item]) -> usize {
    items
        .iter()
        .filter(|i| i.entry_type != CATALOG_TYPE)
        .map(|i| i.identifier.as_str())
        .collect::<BTreeSet<_>>()
        .len()
}

/// The sub-catalogs a catalog links.
pub fn sub_catalogs(items: &[Item]) -> usize {
    items
        .iter()
        .filter(|i| i.entry_type == CATALOG_TYPE)
        .count()
}

fn stats(records: &[Record]) -> Stats {
    let mut levels = BTreeMap::new();
    let mut types: BTreeMap<String, usize> = BTreeMap::new();
    let mut methods = BTreeMap::new();
    let (mut entries, mut endorsed) = (0, 0);
    for r in records {
        *levels.entry(r.rating().to_string()).or_insert(0) += 1;
        if let Some(method) = &r.method {
            *methods.entry(method.clone()).or_insert(0) += 1;
        }
        for item in &r.items {
            entries += 1;
            endorsed += usize::from(item.endorsed);
            *types.entry(item.entry_type.clone()).or_insert(0) += 1;
        }
    }
    let mut types: Vec<_> = types.into_iter().collect();
    types.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Stats {
        catalogs: records.len(),
        entries,
        endorsed,
        levels,
        types,
        methods,
        last_checked: records.iter().map(|r| r.checked).max().unwrap_or(0),
    }
}

/// SHA-256 of a catalog document, as `sha256:<hex>`.
pub fn document_digest(bytes: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};
    use std::fmt::Write as _;
    let mut digest = String::from("sha256:");
    for byte in Sha256::digest(bytes).iter() {
        let _ = write!(digest, "{byte:02x}");
    }
    digest
}

/// The CID and digest to keep when a catalog is added again: only while the
/// document just fetched is the one imported earlier. A changed document
/// keeps nothing, so the crawler imports it again on its next pass.
pub fn unchanged_import(
    stored: Option<(String, Option<String>)>,
    document: Option<&[u8]>,
) -> Option<(String, String)> {
    let (cid, digest) = stored?;
    let digest = digest?;
    (document_digest(document?) == digest).then_some((cid, digest))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(input: &str, level: &str, items: &[(&str, &str)]) -> Record {
        Record {
            status: "ok".into(),
            valid: true,
            level: Some(level.into()),
            method: Some("well-known".into()),
            items: items
                .iter()
                .map(|(id, t)| Item {
                    identifier: (*id).into(),
                    name: None,
                    entry_type: (*t).into(),
                    endorsed: false,
                })
                .collect(),
            ..Record::new(input)
        }
    }

    fn index() -> Index {
        let index = Index::load("");
        index.upsert(record(
            "a.example",
            "trusted",
            &[("urn:a:mcp:x", "mcp"), ("urn:a:a2a:y", "a2a")],
        ));
        index.upsert(record("b.example", "minimal", &[("urn:b:mcp:z", "mcp")]));
        index
    }

    #[test]
    fn filters_by_type_and_level_and_narrows_the_entries() {
        let index = index();
        let answer = index.query(&Query {
            entry_type: "mcp".into(),
            level: "trusted".into(),
            ..Query::default()
        });
        assert_eq!(answer.records.len(), 1);
        assert_eq!(answer.records[0].record.items.len(), 1);
        assert_eq!(answer.stats.catalogs, 2);
    }

    #[test]
    fn text_matches_a_catalog_or_one_of_its_entries() {
        let index = index();
        let by_domain = index.query(&Query {
            q: "B.EXAMPLE".into(),
            ..Query::default()
        });
        assert_eq!(by_domain.records.len(), 1);
        let by_entry = index.query(&Query {
            q: "a2a:y".into(),
            ..Query::default()
        });
        assert_eq!(by_entry.records.len(), 1);
        assert_eq!(by_entry.records[0].record.items.len(), 1);
    }

    #[test]
    fn an_index_file_without_cids_still_loads() {
        let records: Vec<Record> = serde_json::from_str(
            r#"[{"input":"a.example","catalog_url":null,"method":null,"status":"ok","reason":null,"level":"minimal","valid":true,"host":null,"items":[],"checked":1}]"#,
        )
        .unwrap();

        assert_eq!(records[0].cid, None);
    }

    #[test]
    fn a_document_digest_is_sha256_in_hex() {
        assert_eq!(
            document_digest(b"abc"),
            "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn an_unchanged_document_keeps_its_import() {
        let stored = Some(("cid-1".to_owned(), Some(document_digest(b"v1"))));
        assert_eq!(
            unchanged_import(stored, Some(b"v1")),
            Some(("cid-1".to_owned(), document_digest(b"v1")))
        );
    }

    #[test]
    fn a_changed_or_unknown_document_keeps_nothing() {
        let stored = || Some(("cid-1".to_owned(), Some(document_digest(b"v1"))));
        assert_eq!(unchanged_import(stored(), Some(b"v2")), None);
        assert_eq!(unchanged_import(stored(), None), None);
        assert_eq!(
            unchanged_import(Some(("cid-1".to_owned(), None)), Some(b"v1")),
            None
        );
        assert_eq!(unchanged_import(None, Some(b"v1")), None);
    }

    #[test]
    fn the_imported_digest_is_saved_and_old_indexes_still_load() {
        let dir = std::env::temp_dir().join(format!("ace-digest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("index.json");
        let index = Index::load(&path);
        index.upsert(Record {
            cid: Some("cid-1".into()),
            imported_digest: Some(document_digest(b"v1")),
            ..Record::new("a.example")
        });
        assert_eq!(
            Index::load(&path).imported("A.example"),
            Some(("cid-1".to_owned(), Some(document_digest(b"v1"))))
        );

        std::fs::write(
            &path,
            r#"[{"input":"b.example","catalog_url":null,"method":null,"status":"ok","reason":null,"level":"minimal","valid":true,"host":null,"items":[],"checked":1,"cid":"cid-2"}]"#,
        )
        .unwrap();
        assert_eq!(
            Index::load(&path).imported("b.example"),
            Some(("cid-2".to_owned(), None))
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_catalog_file_stays_next_to_the_index() {
        let path = std::env::temp_dir().join(format!("ace-index-{}", std::process::id()));
        let index = Index::load(&path);

        assert_eq!(
            index.catalog_file("HTTPS://Example.com/a").unwrap(),
            path.parent()
                .unwrap()
                .join("catalogs")
                .join("HTTPS___Example.com_a.json")
        );
        assert!(Index::load("").catalog_file("a.example").is_none());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_stored_cid_is_found_by_the_domain_or_the_catalog_address() {
        let index = Index::load("");
        let mut record = Record::new("Example.com");
        record.catalog_url = Some("https://example.com/.well-known/ai-catalog.json".into());
        record.cid = Some("bafyexample".into());
        index.upsert(record);

        let by_input = index.stored("example.com").unwrap();
        assert_eq!(by_input.cid, "bafyexample");
        assert_eq!(
            by_input.catalog_url.as_deref(),
            Some("https://example.com/.well-known/ai-catalog.json")
        );
        assert!(
            index
                .stored("https://example.com/.well-known/ai-catalog.json")
                .is_some()
        );
        assert!(index.stored("other.example").is_none());

        index.upsert(Record::new("plain.example"));
        assert!(index.stored("plain.example").is_none());
    }

    #[test]
    fn a_catalog_counts_its_artifacts_and_the_sub_catalogs_it_links() {
        let item = |identifier: &str, entry_type: &str| Item {
            identifier: identifier.into(),
            name: None,
            entry_type: entry_type.into(),
            endorsed: false,
        };
        let items = vec![
            item("urn:a:mcp", "application/mcp-server-card+json"),
            item("urn:a:mcp", "application/mcp-server-card+json"),
            item("urn:a:skill", "application/agent-skills+md"),
            item("urn:a:tools", CATALOG_TYPE),
        ];
        assert_eq!(artifacts(&items), 2);
        assert_eq!(sub_catalogs(&items), 1);
    }

    #[test]
    fn a_new_check_replaces_the_old_record() {
        let index = index();
        index.upsert(record("a.example", "minimal", &[]));
        assert_eq!(index.len(), 2);
        assert_eq!(
            index.query(&Query::default()).stats.levels.get("trusted"),
            None
        );
    }
}
