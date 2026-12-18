# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project adheres to
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- **Directory backend**: the explorer reads the catalogs it imported, and Directory's
  scan of each entry, through Directory's DIR API at `DIRECTORY_GATEWAY_URL`
  (`/v1/agents/{cid}/export?format=ai-catalog` and `/v1/agents/{cid}`).
- **Security scans**: an entry's Inspect panel shows Directory's latest verdict per
  scanner and its reasons, highest severity first, one per issue with a count when it
  repeats across tools. An index card and an indexed catalog's page show the
  catalog's scan summary (how many entries are unsafe, the highest severity, how many
  have no verdict) and how many sub-catalogs it links.
- **Sub-catalogs**: a catalog the explorer has not indexed, such as a sub-catalog
  opened from its catalog's page, gets Directory's verdict on each entry an indexed
  catalog lists with the same identifier, version and digest.
- **Well-known**: the explorer serves its own AI Catalog at
  `/.well-known/ai-catalog.json`, linking every catalog it found, and every page
  points to it.
- **Crawler settings**: `EXPLORER_SEEDS`, `EXPLORER_CRAWL_SECONDS` and
  `EXPLORER_REFRESH_SECONDS`.
- **Extractor**: `EXTRACTOR_DIR` names the OASF extractor `dirctl import` enriches
  with, such as a mounted `~/.agntcy/oasf-sdk/extractor`, so a container needs no
  `dirctl` config.
- **Development**: `EXPLORER_ALLOW_PRIVATE` and `EXPLORER_ALLOW_HTTP` allow private
  addresses and plain `http`. `just dev` runs the explorer's image, read-only, with a
  Directory server and an OASF server on localhost (`dev/`): Directory runs with
  `dev/v1.10-dir.daemon.yaml`, the OASF schema is downloaded from a release, and
  the settings' defaults are in `dev/.env.example` (`DIRCTL` is the `dirctl` on
  `PATH`), with changes in `dev/.env`.

### Changed

- **BREAKING**: Directory is read through its HTTP gateway (`DIRECTORY_GATEWAY_URL`)
  instead of the Dir SDK over gRPC; `DIRECTORY_CLIENT_SERVER_ADDRESS` is now only
  for `dirctl import`. The `agntcy-dir` crate is no longer a dependency.
- **Directory**: the explorer keeps Directory to what the index lists. When a
  changed catalog is imported again, it deletes the record of the previous version
  with `dirctl delete`, and never a record it did not create.
- **Index**: a URL input is compared as the URL parser writes it, so its path and
  query keep their case. A catalog that was not found is retried after an hour, or
  after `EXPLORER_REFRESH_SECONDS` if that is shorter.
- `HOST_CATALOG_URL` defaults to the explorer's own `/.well-known/ai-catalog.json`.
- **Container**: the image sets `HOME=/data`, so a mounted `dirctl` can keep its
  state under `--read-only`.

### Fixed

- An entry of another publisher that this publisher endorses no longer gets the hint
  that it keeps the catalog from Trusted.
- Verification requests each URL once per catalog, so a publisher's DID document
  no longer uses up the request budget of a catalog whose entries it endorses.
