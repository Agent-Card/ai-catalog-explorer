# AI Catalog Explorer

[![OpenSSF Scorecard](https://api.securityscorecards.dev/projects/github.com/agntcy/ai-catalog-explorer/badge)](https://securityscorecards.dev/viewer/?uri=github.com/agntcy/ai-catalog-explorer)

A small web app for the [AI Catalog](https://github.com/Agent-Card/ai-catalog) specification, built on the released [Rust SDK](https://github.com/Agent-Card/ai-catalog-rust) crates (`ai-catalog`, `-discover`, `-trust`, `-validate`).

- **Explore** (`/`): enter a domain and see how its catalog is discovered (the `Link` header, the HTML `<link>`, the well-known URI), the requests made, its entries and its conformance level. When the index already has a Directory CID for that catalog and `DIRECTORY_GATEWAY_URL` is set, the document is read from Directory's DIR API. If Directory does not answer, or it has no record for that CID, the catalog is requested from its URL. Directory's scan of each listed entry is shown: the latest verdict and date per scanner, and the reasons, one per issue with a count when it repeats across tools. If Directory is off, or the scan cannot be read, the line says the scan is not available. Signatures, the publisher's `did:web` document and artifact digests are verified, so a catalog can reach **Trusted**. Hints name what stands between a catalog and the next level, such as a missing `host`, entries without a digest, or an identifier whose `urn:air` publisher is not the catalog's domain.
- **Publish** (`/publish`): writes a catalog from a short form, checks it as you type, and gives serving configuration for common hosts (nginx, Apache, Caddy, Netlify and Cloudflare Pages, GitHub Pages).
- **Index** (`/catalogs`): a searchable list of known catalogs with their level, how they were found and the kinds of entries they list. A catalog held in Directory also shows its scan summary: how many of its scanned entries are unsafe, and the highest severity. Anyone can add a domain. The index keeps only a summary and a link, never the catalog itself, and re-checks each catalog daily. A catalog is imported, not the sub-catalogs it links by `url`: Directory fetches those (one level down) when it scans the catalog, so its card counts them and its scan summary includes their entries. "Explore this catalog" on a sub-catalog entry opens it, with Directory's verdict on each of its entries matched by identifier, version and digest. Directory keeps only what the index lists: when a changed document is imported again, the explorer deletes the record of the previous version with `dirctl delete`, never a record it did not import.
- **A2A Inspector**: An A2A card entry offers, under Inspect, a ready-to-copy command to test it in the [A2A Inspector](https://github.com/a2aproject/a2a-inspector). The explorer does not run the inspector.
- **MCP Inspector**: an MCP server card with a network remote offers, under Inspect, a ready-to-copy command to test the server in the [MCP Inspector](https://github.com/modelcontextprotocol/inspector).
- **Well-known** (`/.well-known/ai-catalog.json`): the explorer's own AI Catalog, linking every catalog it found. Every page points to it.

## Run

```sh
cargo run --release        # http://127.0.0.1:8080
```

| Variable | Default | Purpose |
| --- | --- | --- |
| `BIND` | `127.0.0.1:8080` | Address to listen on. |
| `INDEX_FILE` | `index.json` | Where the index is stored, relative to the current directory. |
| `HOST_CATALOG_URL` | `/.well-known/ai-catalog.json` | The catalog every page points to with a `Link` header and a `<link rel="ai-catalog">` element, which agents check before the well-known URI: a path on this host or an `https` URL. By default, the explorer's own catalog. |
| `DIRCTL_PATH` | unset | `dirctl` executable, v1.9.3 or newer. Catalogs are imported only when this is set. A bare name is resolved on `PATH`. v1.9.2 and older are refused. |
| `DIRECTORY_GATEWAY_URL` | unset | Directory's HTTP gateway (`http_gateway.public_url`), such as `http://localhost:8889`. Discover reads a catalog the index holds from its DIR API (`/v1/agents/{cid}/export?format=ai-catalog`), with Directory's scan of each entry (`/v1/agents/{cid}`). |
| `DIRECTORY_CLIENT_SERVER_ADDRESS` | unset | Directory's gRPC address, for `dirctl import`. Other `DIRECTORY_CLIENT_*` settings are `dirctl`'s too, including authentication. |
| `EXTRACTOR_DIR` | unset | The OASF extractor `dirctl import` enriches with, as `dirctl init` provisions it (`~/.agntcy/oasf-sdk/extractor`). Unset, `dirctl` uses the one saved in its own config. |
| `EXPLORER_CRAWL_SECONDS` | `3600` | Pause between two passes of the crawler. |
| `EXPLORER_REFRESH_SECONDS` | `86400` | How old a found catalog's last check may get before the crawler checks and imports it again. A catalog that was not found is retried after an hour, or after this if it is shorter. |
| `EXPLORER_SEEDS` | built-in list | The catalogs checked on every pass, comma or space separated, instead of the built-in seed list (`data/seeds.txt`). Catalogs added on the Index page are checked too. |
| `EXPLORER_ALLOW_PRIVATE` | unset | For local development only. `true` allows private, loopback and link-local addresses and any port, also after DNS resolution and redirects. |
| `EXPLORER_ALLOW_HTTP` | unset | For local development only. `true` allows plain `http`: an `http://` address is requested as given, and a bare host with no https catalog is tried over http. |

The index starts from the domains in [`data/seeds.txt`](data/seeds.txt), which are compiled into the binary, plus every catalog added through the page. Delete `index.json` to start again from the seeds.

## Container

```sh
docker build -t ai-catalog-explorer .
docker run --read-only -v ai-catalog-explorer:/data -p 8080:8080 ai-catalog-explorer
```

Images for `linux/amd64` and `linux/arm64` are published to `ghcr.io/agntcy/ai-catalog-explorer`: `vX.Y.Z` for a release tag, `main` and `sha-<commit>` for the default branch. The image runs as a non-root user (UID 65532), listens on `0.0.0.0:8080` and keeps the index in `/data/index.json`. Mount a volume on `/data` to keep it across restarts. The process stops on `SIGTERM`, after the requests in progress finish.

The image does not include `dirctl`, so catalogs are not imported into Directory unless you mount one. With a Linux `dirctl` on your `PATH` and the extractor `dirctl init` provisioned:

```sh
mkdir -p explorer-data
docker run --read-only --user "$(id -u):$(id -g)" -v "$PWD/explorer-data":/data -p 8080:8080 \
  -v "$(command -v dirctl)":/usr/local/bin/dirctl:ro -e DIRCTL_PATH=/usr/local/bin/dirctl \
  -v ~/.agntcy/oasf-sdk/extractor:/extractor:ro -e EXTRACTOR_DIR=/extractor \
  -e DIRECTORY_CLIENT_SERVER_ADDRESS=dir.example.com:8888 \
  -e DIRECTORY_GATEWAY_URL=https://dir.example.com \
  ghcr.io/agntcy/ai-catalog-explorer:main
```

It runs as you because `dirctl init` writes the extractor readable by its owner only, so the data directory is yours too. `dirctl` keeps its state in `/data`, the image's `HOME`.

For a Directory on this machine, use `--network host -e BIND=127.0.0.1:8080` instead of `-p 8080:8080`, with the Directory's local addresses. `just dev` runs the image that way next to a local Directory (see [CONTRIBUTING.md](CONTRIBUTING.md)).

## Safety

Requests are limited to public `https` hosts on port 443. Private, loopback and link-local addresses are refused, including after DNS resolution and redirects. `EXPLORER_ALLOW_PRIVATE` and `EXPLORER_ALLOW_HTTP` lift these limits for local development: leave them off anywhere else. Concurrent requests and the number of fetches per lookup are capped, fetched content is shown as text, and the content security policy blocks inline scripts.

The index is a small JSON file store with no per-submitter rate limit and no way to remove a catalog, so the app is not ready to be hosted publicly.

## Verification limits

Trust rests on DNS and TLS for the publisher's domain. Only ES256 is supported, as the `did:web` signer profile requires. A catalog's own signature is checked but never counted as authorized, because the explorer has no list of approved catalog operators. Only the entries of the root catalog are verified: a nested catalog is a separate catalog.

## Develop

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

The pages and scripts in `static/` are embedded in the binary, so rebuild and hard-reload the browser to see a change.

To run the explorer with Directory as its backend on localhost, see [CONTRIBUTING.md](CONTRIBUTING.md#local-stack-with-directory).
