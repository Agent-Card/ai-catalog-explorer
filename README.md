# AI Catalog Explorer

[![OpenSSF Scorecard](https://api.securityscorecards.dev/projects/github.com/agntcy/ai-catalog-explorer/badge)](https://securityscorecards.dev/viewer/?uri=github.com/agntcy/ai-catalog-explorer)

A small web app for the [AI Catalog](https://github.com/Agent-Card/ai-catalog) specification, built on the released [Rust SDK](https://github.com/Agent-Card/ai-catalog-rust) crates (`ai-catalog`, `-discover`, `-trust`, `-validate`).

- **Explore** (`/`): enter a domain and see how its catalog is discovered (the `Link` header, the HTML `<link>`, the well-known URI), the requests made, its entries and its conformance level. When the index already has a Directory CID for that catalog and `DIRECTORY_CLIENT_SERVER_ADDRESS` is set, the document is read from Directory. If Directory does not answer, or it has no record for that CID, the catalog is requested from its URL. Security scan reports stored on that record are shown on each listed entry. If Directory is off, or those reports cannot be read, the line says the scan is not available. Signatures, the publisher's `did:web` document and artifact digests are verified, so a catalog can reach **Trusted**. Hints name what stands between a catalog and the next level, such as a missing `host`, entries without a digest, or an identifier whose `urn:air` publisher is not the catalog's domain.
- **Publish** (`/publish`): writes a catalog from a short form, checks it as you type, and gives serving configuration for common hosts (nginx, Apache, Caddy, Netlify and Cloudflare Pages, GitHub Pages).
- **Index** (`/catalogs`): a searchable list of known catalogs with their level, how they were found and the kinds of entries they list. Anyone can add a domain. The index keeps only a summary and a link, never the catalog itself, and re-checks each catalog daily.
- **A2A Inspector**: An A2A card entry offers, under Inspect, a ready-to-copy command to test it in the [A2A Inspector](https://github.com/a2aproject/a2a-inspector). The explorer does not run the inspector.
- **MCP Inspector**: an MCP server card with a network remote offers, under Inspect, a ready-to-copy command to test the server in the [MCP Inspector](https://github.com/modelcontextprotocol/inspector).

## Run

```sh
cargo run --release        # http://127.0.0.1:8080
```

| Variable | Default | Purpose |
| --- | --- | --- |
| `BIND` | `127.0.0.1:8080` | Address to listen on. |
| `INDEX_FILE` | `index.json` | Where the index is stored, relative to the current directory. |
| `HOST_CATALOG_URL` | unset | The host's own catalog, as a path such as `/.well-known/ai-catalog.json` or an `https` URL. When set, every page points to it with a `Link` header and a `<link rel="ai-catalog">` element, which agents check before the well-known URI. |
| `DIRCTL_PATH` | unset | `dirctl` executable, v1.9.3 or newer. Catalogs are imported only when this is set. A bare name is resolved on `PATH`. v1.9.2 and older are refused. |
| `DIRECTORY_CLIENT_SERVER_ADDRESS` | unset | Directory server. Discover reads a catalog from here when this is set and the index record has a CID, and shows that record's security scan on each entry. Other `DIRECTORY_CLIENT_*` settings belong to the Dir SDK, including authentication. |

The index starts from the domains in [`data/seeds.txt`](data/seeds.txt), which are compiled into the binary, plus every catalog added through the page. Delete `index.json` to start again from the seeds.

## Container

```sh
docker build -t ai-catalog-explorer .
docker run --read-only -v ai-catalog-explorer:/data -p 8080:8080 ai-catalog-explorer
```

Images for `linux/amd64` and `linux/arm64` are published to `ghcr.io/agntcy/ai-catalog-explorer`: `vX.Y.Z` for a release tag, `main` and `sha-<commit>` for the default branch. The image runs as a non-root user (UID 65532), listens on `0.0.0.0:8080` and keeps the index in `/data/index.json`. Mount a volume on `/data` to keep it across restarts. The image does not include `dirctl`, so catalogs are not imported unless you add it and set `DIRCTL_PATH`. The process stops on `SIGTERM`, after the requests in progress finish.

## Safety

Requests are limited to public `https` hosts on port 443. Private, loopback and link-local addresses are refused, including after DNS resolution and redirects. Concurrent requests and the number of fetches per lookup are capped, fetched content is shown as text, and the content security policy blocks inline scripts.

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
