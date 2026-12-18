// Copyright AI-Catalog Contributors (https://github.com/Agent-Card/ai-catalog-explorer)
// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

//! Imports a fetched AI Catalog document with the `dirctl` executable.
//!
//! `dirctl` is not linked into this binary. Catalogs are imported only when
//! `DIRCTL_PATH` names an executable newer than v1.9.2. That release and
//! anything older do not support the import features used here. An unset or
//! blank variable leaves import off.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde::Deserialize;

/// The `dirctl` binary named by `DIRCTL_PATH`.
///
/// `Ok(None)` means import is off. `Err` means the variable is set but that
/// executable cannot be run, or it is v1.9.2 or older.
pub fn locate() -> Result<Option<PathBuf>, String> {
    let configured = std::env::var("DIRCTL_PATH").ok();
    let path = std::env::var_os("PATH");
    locate_in(configured.as_deref(), path.as_deref())
}

/// v1.9.2 and older do not support the import features used here.
const OLDEST_REFUSED: (u64, u64, u64) = (1, 9, 2);

fn locate_in(configured: Option<&str>, path: Option<&OsStr>) -> Result<Option<PathBuf>, String> {
    let Some(value) = configured.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let candidate = PathBuf::from(value);
    let binary = if candidate.components().count() == 1 {
        search_path(path, value).ok_or_else(|| {
            format!("warning: dirctl was not found at {value}; catalogs will not be imported")
        })?
    } else if is_runnable(&candidate) {
        candidate
    } else {
        return Err(format!(
            "warning: dirctl was not found at {}; catalogs will not be imported",
            candidate.display()
        ));
    };
    supported_release(&binary)?;
    Ok(Some(binary))
}

/// Refuses a `dirctl` that is v1.9.2 or older, or that does not report a release.
///
/// `dirctl version` prints `Application Version: vX.Y.Z (commit)` on stdout.
/// A release that cannot be read is refused, so an unknown build is not
/// treated as new enough.
fn supported_release(bin: &Path) -> Result<(), String> {
    let output = Command::new(bin).arg("version").output().map_err(|error| {
        format!(
            "warning: cannot run {} version: {error}; catalogs will not be imported",
            bin.display()
        )
    })?;
    let end = output.stdout.len().min(512);
    let text = String::from_utf8_lossy(&output.stdout[..end]);
    match release_from(&text) {
        Some(release) if release > OLDEST_REFUSED => Ok(()),
        Some(release) => Err(format!(
            "warning: dirctl {} is v1.9.2 or older and does not support catalog import; catalogs will not be imported",
            show_release(release)
        )),
        None => Err(format!(
            "warning: {} did not report a dirctl version; catalogs will not be imported",
            bin.display()
        )),
    }
}

fn show_release((major, minor, patch): (u64, u64, u64)) -> String {
    format!("v{major}.{minor}.{patch}")
}

/// The release in one `dirctl version` line.
fn release_from(output: &str) -> Option<(u64, u64, u64)> {
    let token = output
        .lines()
        .next()
        .unwrap_or("")
        .split_once("Application Version:")?
        .1
        .split_whitespace()
        .next()?;
    parse_release(token)
}

/// `v1.9.3`, `1.9.3`, or the same with a prerelease or build suffix.
fn parse_release(token: &str) -> Option<(u64, u64, u64)> {
    let token = token.strip_prefix('v').unwrap_or(token);
    let numbers = token.split(['-', '+']).next().unwrap_or(token);
    let mut parts = numbers.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    parts.next().is_none().then_some((major, minor, patch))
}

/// A completed import.
#[derive(Debug, PartialEq)]
pub struct Imported {
    pub cid: String,
    /// `dirctl` reported `imported`: this run created the record. A `skipped`
    /// row names a record Directory already held, possibly someone else's.
    pub created: bool,
}

/// Writes `bytes` to `file`, imports that one catalog, and removes the file.
///
/// The returned CID is the one `dirctl` wrote. The file is removed after the
/// import finishes, whether that import returned a CID or failed.
pub fn import_document(
    bin: &Path,
    file: Option<PathBuf>,
    bytes: &[u8],
) -> Result<Imported, String> {
    let Some(file) = file else {
        return Err("the index has no directory for catalog documents".into());
    };
    let parent = file
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)
        .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    std::fs::write(&file, bytes)
        .map_err(|error| format!("cannot write {}: {error}", file.display()))?;
    let imported = run(bin, &file);
    // The CID is already known. A file that cannot be removed does not undo the import.
    if let Err(error) = std::fs::remove_file(&file)
        && imported.is_ok()
    {
        eprintln!("warning: cannot remove {}: {error}", file.display());
    }
    imported
}

/// Deletes the records of `cids` from Directory in one `dirctl delete` run.
///
/// `dirctl` finds Directory the way it does for an import. Directory counts a
/// CID it does not hold as deleted. Only CID tokens are passed.
pub fn delete_records(bin: &Path, cids: &[String]) -> Result<(), String> {
    let cids: Vec<&String> = cids.iter().filter(|cid| is_cid(cid)).collect();
    if cids.is_empty() {
        return Ok(());
    }
    let output = Command::new(bin)
        .arg("delete")
        .args(&cids)
        .output()
        .map_err(|error| format!("cannot run {}: {error}", bin.display()))?;
    if output.status.success() {
        return Ok(());
    }
    let detail = brief(&output.stderr);
    Err(format!(
        "dirctl delete exited with {}: {detail}",
        output.status
    ))
}

fn search_path(path: Option<&OsStr>, name: &str) -> Option<PathBuf> {
    let path = path?;
    std::env::split_paths(path).find_map(|dir| {
        let candidate = dir.join(name);
        is_runnable(&candidate).then_some(candidate)
    })
}

fn is_runnable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Importer config passed to `dirctl`.
///
/// Without `--config`, `dirctl` loads `~/.agntcy/dir/import.config.yaml` or its
/// built-in LLM enricher. Both require the `dir-mcp` binary, and that binary
/// is not part of this import. Extractor enrichment uses the assets from
/// `dirctl init` instead: those `EXTRACTOR_DIR` names, or else those saved in
/// `dirctl`'s own config.
fn import_config() -> String {
    import_config_for(std::env::var("EXTRACTOR_DIR").unwrap_or_default().trim())
}

/// The importer config for the extractor at `dir`, such as a mounted
/// `~/.agntcy/oasf-sdk/extractor`. Its manifest names the OASF server the assets
/// came from, which `dirctl` requires. An empty `dir` defers to `dirctl`'s config.
fn import_config_for(dir: &str) -> String {
    let mut config = String::from("type: ai-catalog\nenricher:\n  extractor:");
    if dir.is_empty() {
        config.push_str(" {}\n");
        return config;
    }
    // JSON strings are YAML strings, quoted and escaped.
    let quote = |text: &str| serde_json::Value::from(text).to_string();
    config.push_str(&format!("\n    asset_dir: {}\n", quote(dir)));
    let manifest = std::fs::read(Path::new(dir).join("manifest.json")).unwrap_or_default();
    if let Some(url) = serde_json::from_slice::<serde_json::Value>(&manifest)
        .ok()
        .and_then(|manifest| manifest["oasf_url"].as_str().map(String::from))
    {
        config.push_str(&format!("    oasf_url: {}\n", quote(&url)));
    }
    config
}

/// One JSONL row from `dirctl import --output jsonl`.
///
/// `cid` is present for an imported or skipped record. A failed record has
/// `error` and no CID.
#[derive(Deserialize)]
struct ImportRow {
    #[serde(default)]
    cid: Option<String>,
    #[serde(default, rename = "importStatus")]
    status: String,
    #[serde(default)]
    error: String,
}

/// Runs `dirctl import` on one AI Catalog JSON file and returns its CID.
///
/// One file is one catalog, so the run is one record. `--output jsonl` writes
/// that record on stdout. An imported record and a skipped record both carry
/// the catalog's CID, so an existing record does not need `--force`. No CID
/// means the import failed.
fn run(bin: &Path, catalog: &Path) -> Result<Imported, String> {
    let config = catalog.with_extension("import.yaml");
    std::fs::write(&config, import_config())
        .map_err(|error| format!("cannot write {}: {error}", config.display()))?;
    let output = Command::new(bin)
        .arg("import")
        .arg("--config")
        .arg(&config)
        .arg("--type")
        .arg("ai-catalog")
        .arg("--file-path")
        .arg(catalog)
        .arg("--output")
        .arg("jsonl")
        .output();
    let _ = std::fs::remove_file(&config);
    let output = output.map_err(|error| format!("cannot run {}: {error}", bin.display()))?;
    // A CID is a completed import. Exit status alone is not: a failed catalog
    // can still exit 0, with the reason on the console.
    let body = String::from_utf8_lossy(&output.stdout);
    cid_from_output(&body).map_err(|reason| describe_failure(&reason, &output))
}

/// The CID from one `--output jsonl` stream.
///
/// `dirctl` writes one JSON object per record. Success is exactly one row
/// whose status is `imported` or `skipped` and whose `cid` is one token. An
/// empty stream, a failed row, or more than one row is a failed import.
fn cid_from_output(body: &str) -> Result<Imported, String> {
    // One catalog is one short row. A larger stream is not that result.
    const MAX_RESULT_BYTES: usize = 64 * 1024;
    if body.len() > MAX_RESULT_BYTES {
        return Err("dirctl import wrote no CID".into());
    }
    let lines: Vec<&str> = body
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.len() != 1 {
        return Err(if lines.is_empty() {
            "dirctl import wrote no CID".into()
        } else {
            format!(
                "dirctl import wrote {} records for one catalog",
                lines.len()
            )
        });
    }
    let row: ImportRow = match serde_json::from_str(lines[0]) {
        Ok(row) => row,
        Err(_) => return Err("dirctl import wrote no CID".into()),
    };
    if matches!(row.status.as_str(), "imported" | "skipped")
        && let Some(cid) = row.cid.as_deref()
        && is_cid(cid)
    {
        return Ok(Imported {
            cid: cid.to_string(),
            created: row.status == "imported",
        });
    }
    let detail = brief(row.error.as_bytes());
    if detail.is_empty() {
        Err("dirctl import wrote no CID".into())
    } else {
        Err(format!("dirctl import failed: {detail}"))
    }
}

/// A Directory CID is one short ASCII token. Anything else is not stored.
fn is_cid(value: &str) -> bool {
    (1..=256).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

fn describe_failure(reason: &str, output: &Output) -> String {
    let mut message = reason.to_string();
    if reason.starts_with("dirctl import") {
        let stderr = brief(&output.stderr);
        let detail = if stderr.is_empty() {
            brief(&output.stdout)
        } else {
            stderr
        };
        if !detail.is_empty() {
            message = format!("{message}: {detail}");
        }
    }
    if !output.status.success() {
        message = format!("{message}; dirctl import exited with {}", output.status);
    }
    message
}

/// One log line, capped, with control characters turned into spaces.
fn brief(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut flat = String::new();
    for c in text.chars() {
        if c.is_control() {
            if !flat.ends_with(' ') {
                flat.push(' ');
            }
        } else {
            flat.push(c);
        }
    }
    let text = flat.trim();
    const MAX: usize = 400;
    if text.len() <= MAX {
        return text.to_string();
    }
    let mut end = MAX;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SCRATCH: AtomicU64 = AtomicU64::new(0);

    fn scratch() -> PathBuf {
        let n = SCRATCH.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("ace-import-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    // A child process writes the script, so this process never holds it open
    // for writing. If it did, a test running in parallel could fork at that
    // moment, its child would inherit the descriptor, and running the script
    // before that child execs fails on Linux with "Text file busy" (ETXTBSY).
    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        let status = Command::new("/bin/sh")
            .args([
                "-c",
                r#"printf '%s' "$1" > "$2" && chmod 755 "$2""#,
                "sh",
                body,
            ])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success(), "could not write {}", path.display());
        path
    }

    #[test]
    fn the_import_uses_the_extractor_in_extractor_dir() {
        assert_eq!(
            import_config_for(""),
            "type: ai-catalog\nenricher:\n  extractor: {}\n"
        );
        let dir = scratch();
        std::fs::write(
            dir.join("manifest.json"),
            r#"{"oasf_url":"https://schema.oasf.outshift.com","taxonomy_versions":["1.2.0"]}"#,
        )
        .unwrap();
        let path = dir.to_str().unwrap();
        assert_eq!(
            import_config_for(path),
            format!(
                "type: ai-catalog\nenricher:\n  extractor:\n    asset_dir: \"{path}\"\n    oasf_url: \"https://schema.oasf.outshift.com\"\n"
            )
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_missing_dirctl_is_reported() {
        let missing = locate_in(Some("/no/such/dirctl"), None).unwrap_err();
        assert!(missing.contains("/no/such/dirctl"), "{missing}");
        let unset = locate_in(None, Some(OsStr::new("/no/such/path"))).unwrap();
        assert!(unset.is_none());
    }

    #[test]
    fn import_runs_only_when_dirctl_path_is_set() {
        let dir = scratch();
        let bin = script(
            &dir,
            "dirctl",
            "#!/bin/sh\nprintf '%s' 'Application Version: v1.9.3 (abc)'\n",
        );
        let unset = locate_in(None, Some(dir.as_os_str())).unwrap();
        assert!(unset.is_none());
        let blank = locate_in(Some("  "), Some(dir.as_os_str())).unwrap();
        assert!(blank.is_none());
        let explicit = locate_in(Some(bin.to_str().unwrap()), None)
            .unwrap()
            .unwrap();
        assert_eq!(explicit, bin);
        let named = locate_in(Some("dirctl"), Some(dir.as_os_str()))
            .unwrap()
            .unwrap();
        assert_eq!(named, bin);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn dirctl_v1_9_2_and_older_are_refused() {
        let dir = scratch();
        let old = script(
            &dir,
            "dirctl",
            "#!/bin/sh\nprintf '%s' 'Application Version: v1.9.2 (abc)'\n",
        );
        let refused = locate_in(Some(old.to_str().unwrap()), None).unwrap_err();
        assert!(refused.contains("v1.9.2"), "{refused}");
        assert!(refused.contains("will not be imported"), "{refused}");

        let named = locate_in(Some("dirctl"), Some(dir.as_os_str())).unwrap_err();
        assert!(named.contains("v1.9.2"), "{named}");

        let quiet = script(&dir, "quiet", "#!/bin/sh\nexit 0\n");
        let unread = locate_in(Some(quiet.to_str().unwrap()), None).unwrap_err();
        assert!(unread.contains("did not report"), "{unread}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_release_newer_than_v1_9_2_is_accepted() {
        assert!(
            release_from("Application Version: v1.9.3 (abc)").is_some_and(|v| v > OLDEST_REFUSED)
        );
        assert!(
            release_from("Application Version: v1.9.10 (abc)").is_some_and(|v| v > OLDEST_REFUSED)
        );
        assert!(release_from("Application Version: v1.10.0").is_some_and(|v| v > OLDEST_REFUSED));
        assert!(
            release_from("Application Version: v2.0.0 (abc)").is_some_and(|v| v > OLDEST_REFUSED)
        );
        assert!(
            release_from("Application Version: v1.9.3-rc.1 (abc)")
                .is_some_and(|v| v > OLDEST_REFUSED)
        );

        assert_eq!(
            release_from("Application Version: v1.9.2 (abc)"),
            Some((1, 9, 2))
        );
        assert_eq!(release_from("Application Version: v1.9.2"), Some((1, 9, 2)));
        assert_eq!(
            release_from("Application Version: v1.0.0 (abc)"),
            Some((1, 0, 0))
        );
        assert_eq!(
            release_from("Application Version: v0.2.3 (abc)"),
            Some((0, 2, 3))
        );
        assert_eq!(
            release_from("Application Version: v1.9.2-rc.1"),
            Some((1, 9, 2))
        );

        assert!(release_from("").is_none());
        assert!(release_from("Application Version: dev (abc)").is_none());
        assert!(release_from("Application Version: ()").is_none());
        assert!(release_from("dirctl version v1.10.0").is_none());
    }

    #[test]
    fn a_new_catalog_is_imported_and_its_cid_is_kept() {
        let dir = scratch();
        let bin = script(
            &dir,
            "dirctl",
            "#!/bin/sh\n\
             prev=\n\
             force=\n\
             seen=\n\
             jsonl=\n\
             for arg in \"$@\"; do\n\
               case \"$prev\" in\n\
                 --output) test \"$arg\" = jsonl && jsonl=yes ;;\n\
                 --config) cfg=$arg ;;\n\
               esac\n\
               case \"$arg\" in\n\
                 --force) force=yes ;;\n\
                 ai-catalog) seen=yes ;;\n\
               esac\n\
               prev=$arg\n\
             done\n\
             test \"$seen\" = yes || exit 2\n\
             test -z \"$force\" || exit 2\n\
             test \"$jsonl\" = yes || exit 2\n\
             grep -q extractor \"$cfg\" || exit 2\n\
             printf '%s\\n' '{\"index\":0,\"cid\":\"bafyimported\",\"importStatus\":\"imported\"}'\n",
        );
        let file = dir.join("catalogs").join("example.com.json");

        let cid = import_document(&bin, Some(file.clone()), b"{\"specVersion\":\"1.0\"}")
            .unwrap()
            .cid;

        assert_eq!(cid, "bafyimported");
        assert!(!file.exists());
        assert!(!file.with_extension("import.yaml").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_failed_import_removes_the_catalog_file() {
        let dir = scratch();
        let bin = script(
            &dir,
            "dirctl",
            "#!/bin/sh\necho 'enricher unavailable' >&2\nexit 1\n",
        );
        let file = dir.join("catalogs").join("example.com.json");

        let error = import_document(&bin, Some(file.clone()), b"{\"new\":true}").unwrap_err();

        assert!(error.contains("enricher unavailable"), "{error}");
        assert!(!file.exists());
        assert!(!file.with_extension("import.yaml").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_record_without_a_cid_is_skipped() {
        let dir = scratch();
        let bin = script(
            &dir,
            "dirctl",
            "#!/bin/sh\necho 'missing host' >&2\nexit 0\n",
        );
        let file = dir.join("catalogs").join("example.com.json");

        let error = import_document(&bin, Some(file.clone()), b"{\"new\":true}").unwrap_err();

        assert!(error.contains("missing host"), "{error}");
        assert!(!error.contains("bafy"), "{error}");
        assert!(!file.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_written_cid_is_kept_when_dirctl_exits_after_writing_it() {
        let dir = scratch();
        let bin = script(
            &dir,
            "dirctl",
            "#!/bin/sh\n\
             printf '%s\\n' '{\"index\":0,\"cid\":\"bafyimported\",\"importStatus\":\"imported\"}'\n\
             exit 1\n",
        );
        let file = dir.join("catalogs").join("example.com.json");

        let cid = import_document(&bin, Some(file.clone()), b"{\"specVersion\":\"1.0\"}")
            .unwrap()
            .cid;

        assert_eq!(cid, "bafyimported");
        assert!(!file.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn records_are_deleted_by_cid_in_one_run() {
        let dir = scratch();
        let args = dir.join("args");
        let bin = script(
            &dir,
            "dirctl",
            &format!("#!/bin/sh\nprintf '%s\\n' \"$*\" > '{}'\n", args.display()),
        );

        delete_records(
            &bin,
            &["bafyone".into(), "--force bad".into(), "bafytwo".into()],
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(&args).unwrap(),
            "delete bafyone bafytwo\n"
        );

        let failing = script(
            &dir,
            "failing",
            "#!/bin/sh\necho 'unavailable' >&2\nexit 1\n",
        );
        let error = delete_records(&failing, &["bafyone".into()]).unwrap_err();
        assert!(error.contains("unavailable"), "{error}");
        assert!(delete_records(Path::new("/no/such/dirctl"), &[]).is_ok());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn one_jsonl_row_supplies_the_cid() {
        let imported = cid_from_output(
            "{\"index\":0,\"cid\":\"bafyimported\",\"importStatus\":\"imported\"}\n",
        )
        .unwrap();
        assert_eq!(
            imported,
            Imported {
                cid: "bafyimported".into(),
                created: true
            }
        );

        let skipped = cid_from_output(
            "  {\"index\":0,\"cid\":\"bafyskipped\",\"importStatus\":\"skipped\"}  \n",
        )
        .unwrap();
        // An existing record found by the importer is not this explorer's.
        assert_eq!(
            skipped,
            Imported {
                cid: "bafyskipped".into(),
                created: false
            }
        );

        let missing = cid_from_output("").unwrap_err();
        assert!(missing.contains("no CID"), "{missing}");

        let many = cid_from_output(
            "{\"index\":0,\"cid\":\"bafyone\",\"importStatus\":\"imported\"}\n\
             {\"index\":1,\"cid\":\"bafytwo\",\"importStatus\":\"imported\"}\n",
        )
        .unwrap_err();
        assert!(many.contains("2 records"), "{many}");

        let junk = cid_from_output("bafyimported\n").unwrap_err();
        assert!(junk.contains("no CID"), "{junk}");

        let failed = cid_from_output(
            "{\"index\":0,\"importStatus\":\"failed\",\"error\":\"missing host\"}\n",
        )
        .unwrap_err();
        assert!(failed.contains("missing host"), "{failed}");

        let preview =
            cid_from_output("{\"index\":0,\"cid\":\"bafypreview\",\"importStatus\":\"preview\"}\n")
                .unwrap_err();
        assert!(preview.contains("no CID"), "{preview}");

        let skipped_without_cid = cid_from_output(
            "{\"index\":0,\"importStatus\":\"skipped\",\"error\":\"could not calculate the CID\"}\n",
        )
        .unwrap_err();
        assert!(
            skipped_without_cid.contains("could not calculate the CID"),
            "{skipped_without_cid}"
        );
    }
}
