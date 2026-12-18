# AI Catalog Explorer

[![CI](https://github.com/Agent-Card/ai-catalog-explorer/actions/workflows/ci.yml/badge.svg)](https://github.com/Agent-Card/ai-catalog-explorer/actions/workflows/ci.yml)
[![OpenSSF Scorecard](https://api.securityscorecards.dev/projects/github.com/agntcy/ai-catalog-explorer/badge)](https://securityscorecards.dev/viewer/?uri=github.com/agntcy/ai-catalog-explorer)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE)

> **TL;DR** Enter a domain and see its [AI Catalog](https://github.com/Agent-Card/ai-catalog): how it is found, what it lists, how far it can be trusted, and its security posture.

A small web app for publishers and consumers of AI Catalogs, built on the released [Rust SDK](https://github.com/Agent-Card/ai-catalog-rust) crates (`ai-catalog`, `-discover`, `-trust`, `-validate`). It is one binary with its pages embedded, and it keeps an index of the catalogs it has seen.

## Quick start

```sh
cargo run --release      # http://127.0.0.1:8080
```

Or the container image:

```sh
docker run --read-only -v ai-catalog-explorer:/data -p 8080:8080 ghcr.io/agntcy/ai-catalog-explorer:main
```

With [AGNTCY Directory](https://github.com/agntcy/dir) as the backend, give it `dirctl` and the OASF extractor that `dirctl init` provisions, and point it at your Directory:

```sh
mkdir -p explorer-data
docker run --read-only --user "$(id -u):$(id -g)" -v "$PWD/explorer-data":/data -p 8080:8080 \
  -v "$(command -v dirctl)":/usr/local/bin/dirctl:ro -e DIRCTL_PATH=/usr/local/bin/dirctl \
  -v ~/.agntcy/oasf-sdk/extractor:/extractor:ro -e EXTRACTOR_DIR=/extractor \
  -e DIRECTORY_CLIENT_SERVER_ADDRESS=dir.example.com:8888 \
  -e DIRECTORY_GATEWAY_URL=https://dir.example.com \
  ghcr.io/agntcy/ai-catalog-explorer:main
```

`dirctl` must be v1.10 or newer, built for Linux. It runs as you because `dirctl init` writes the extractor readable by its owner only, and it keeps its state in `/data`.
For a Directory on this machine, use `--network host -e BIND=127.0.0.1:8080` instead of `-p 8080:8080`, with the Directory's local addresses.

## Features

| | Where | What it does |
| --- | --- | --- |
| **Explore** | `/` | How a domain's catalog is discovered (`Link` header, HTML `<link>`, well-known URI), the requests made, the entries and the conformance level: Minimal, Discoverable or Trusted. Hints name what stands between the catalog and the next level. |
| **Index** | `/catalogs` | A searchable list of the catalogs the explorer knows, with their level, how they were found and the kinds of entries they list. Anyone can add one. |
| **Publish** | `/publish` | Writes a catalog from a short form, checks it as you type, and gives serving configuration for nginx, Apache, Caddy, Netlify, Cloudflare Pages and GitHub Pages. |
| **Inspect** | on an entry | A ready-to-copy command to test an A2A card in the [A2A Inspector](https://github.com/a2aproject/a2a-inspector), or an MCP server in the [MCP Inspector](https://github.com/modelcontextprotocol/inspector). |
| **Security scans** | on entries and cards | With Directory: each entry's verdict per scanner and its reasons, and each catalog's summary, sub-catalogs included. |
| **Well-known** | `/.well-known/ai-catalog.json` | The explorer's own AI Catalog: every catalog it found, linked. Every page points to it. |

## Backends

The explorer works on its own. A backend stores what it finds and scans it.

| | Built-in (default) | AGNTCY Directory |
| --- | --- | --- |
| **Discovery and validation** | In process, with the SDK | The explorer still does it |
| **Signature verification** (`did:web`) | In process | The explorer still does it, and Directory verifies record signatures |
| **Indexing** | `index.json`: a summary and a link per catalog | Each catalog is also stored as a record, by `dirctl import` |
| **Security scanning** | — | MCP, Agent Skills and A2A scanners, per entry, one level of sub-catalogs included |
| **Management** | The Index page: add a catalog | Directory's UI and `dirctl`: search, sign, verify and delete records |
| **Distribution** | The explorer's own `/.well-known/ai-catalog.json` | Directory serves the catalogs it holds (its UI, AI Catalog and DIR API) and syncs them to other Directories over OCI |
| **Turned on by** | nothing to set | `DIRCTL_PATH` to import, `DIRECTORY_GATEWAY_URL` to read |

The explorer uses Directory's public interfaces only: `dirctl import` to store a catalog, and the DIR API to read it back (`/v1/agents/{cid}/export?format=ai-catalog`) with its scans (`/v1/agents/{cid}`). It deletes only records it created. Directory v1.10 or newer serves the per-entry scans.

## Configuration

| Variable | Default | Purpose |
| --- | --- | --- |
| `BIND` | `127.0.0.1:8080` | Address to listen on. |
| `INDEX_FILE` | `index.json` | Where the index is stored. Delete it to start again from the seeds. |
| `HOST_CATALOG_URL` | `/.well-known/ai-catalog.json` | The catalog every page points to with a `Link` header and a `<link rel="ai-catalog">`: a path on this host or an `https` URL. |
| `EXPLORER_SEEDS` | [`data/seeds.txt`](data/seeds.txt) | The catalogs the crawler checks on every pass, comma or space separated, besides those added on the Index page. |
| `EXPLORER_CRAWL_SECONDS` | `3600` | Pause between two passes of the crawler. |
| `EXPLORER_REFRESH_SECONDS` | `86400` | How old a catalog's check may get before it is checked and imported again. One not found is retried after an hour, or sooner. |
| `DIRCTL_PATH` | unset | `dirctl` v1.9.3 or newer. Catalogs are imported into Directory only when this is set. |
| `DIRECTORY_GATEWAY_URL` | unset | Directory's HTTP gateway, such as `http://localhost:8889`: where catalogs and their scans are read. |
| `DIRECTORY_CLIENT_SERVER_ADDRESS` | unset | Directory's gRPC address, for `dirctl import`. Other `DIRECTORY_CLIENT_*` settings, such as authentication, are `dirctl`'s. |
| `EXTRACTOR_DIR` | unset | The OASF extractor `dirctl import` enriches with, as `dirctl init` provisions it (`~/.agntcy/oasf-sdk/extractor`). Unset, `dirctl` uses the one saved in its own config. |
| `EXPLORER_ALLOW_PRIVATE` | unset | Development only: `true` allows private and loopback addresses and any port. |
| `EXPLORER_ALLOW_HTTP` | unset | Development only: `true` allows plain `http`. |

The image runs as a non-root user (UID 65532), listens on `0.0.0.0:8080` and keeps the index in `/data/index.json`; mount a volume on `/data` to keep it. It does not include `dirctl`. Images for `linux/amd64` and `linux/arm64` are tagged `vX.Y.Z` for a release, `main` and `sha-<commit>` for the default branch.

## Best practices for publishers

What the explorer checks, as a path to **Trusted**:

1. Serve the catalog at `/.well-known/ai-catalog.json` as `application/ai-catalog+json`. A `Link` header or an HTML `<link rel="ai-catalog">` on your pages helps agents find it first.
2. Set `host`: a `displayName`, and an `identifier` that is your `did:web`.
3. Name entries `urn:air:<your domain>:<name>:<kind>` and give each a `version`.
4. Give every entry a `digest`: of the bytes at its `url`, or of the JCS form of its inline `data`.
5. Sign the catalog as your `did:web` (ES256), serve `/.well-known/did.json`, and endorse your own entries with trust manifests.
6. Link a sub-catalog by `url` and `digest`, like any other entry.

The Publish page writes such a catalog, and the Explore page's hints say which step is missing.

## Safety

Requests go only to public `https` hosts on port 443. Private, loopback and link-local addresses are refused, also after DNS resolution and redirects. Concurrent requests and fetches per lookup are capped, fetched content is shown as text, and the content security policy blocks inline scripts. The index has no per-submitter rate limit and no way to remove a catalog, so the app is not ready to be hosted publicly.

Verification trusts DNS and TLS for the publisher's domain, and supports ES256 only, as the `did:web` signer profile requires. A catalog's own signature is checked but not counted as authorized, since the explorer has no list of approved catalog operators. Only the root catalog's entries are verified: a sub-catalog is a separate catalog.

## More

- [CONTRIBUTING.md](CONTRIBUTING.md): checks, and a local stack with Directory (`just dev`), which runs this image.
- [CHANGELOG.md](CHANGELOG.md): what changed.
