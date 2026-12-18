# Contributing

Contributions are accepted through pull requests.

## Workflow

1. Create a feature branch from `main`.
2. Make focused changes with tests and documentation updates when relevant.
3. Run the local checks before opening a pull request.
4. Sign off every commit (`git commit -s`) to certify the
   [Developer Certificate of Origin](https://developercertificate.org/).
5. Open a pull request for review; do not push directly to `main`. The title
   must follow [Conventional Commits](https://www.conventionalcommits.org/),
   for example `feat: add a filter to the index`.

## Local Checks

Run the baseline checks before requesting review:

```sh
just build
just lint
just test
```

The pages and scripts in `static/` are embedded in the binary, so rebuild and
hard-reload the browser to see a change.

## Local Stack with Directory

`just dev` runs the explorer next to an [AGNTCY Directory](https://github.com/agntcy/dir)
server and an OASF server, on localhost (`dev/compose.yaml`): the explorer imports what it
crawls into Directory, Directory scans the entries, and the explorer shows the verdicts.

```sh
just dev        # explorer http://localhost:38080, Directory http://localhost:38889
just dev-down   # rm -rf dev/.state to start empty
```

- The explorer runs from its image, built by `just dev`, read-only and as you, like the
  README's `docker run`.
- The settings and their defaults are in `dev/.env.example`; put your changes in
  `dev/.env`. Both are read by bash, so `$(...)` and `~` work there.
- `DIRCTL` (default: the `dirctl` on `PATH`) is `dirctl` v1.10, statically linked for
  Linux. It is not only a client: it runs Directory (`dirctl daemon start` with
  [`dev/v1.10-dir.daemon.yaml`](dev/v1.10-dir.daemon.yaml)), the explorer's imports,
  and `dirctl init` for the OASF extractor.
- The OASF schema Directory validates against is downloaded once from
  `OASF_SCHEMA_URL` (the [OASF v1.2.0 release](https://github.com/agntcy/oasf/releases/tag/v1.2.0)
  by default), unless `OASF_SCHEMA_DIR` names a local schema folder.
- `just dev` provisions the OASF extractor `dirctl import` enriches with from the dev
  OASF server, copying the model `dirctl init` already downloaded (`EXTRACTOR_MODEL_DIR`),
  with `HOME` in `dev/.state`.
- `ALLOW_LOCAL=true` lets the explorer and Directory's scans reach catalogs on
  localhost and over plain `http`.

## Change Expectations

- Keep changes scoped to a single concern when possible.
- Add or update tests for behavior changes.
- Update `README.md` when the user-facing workflow changes.
- Preserve the repository license headers on source and script files.
- Keep dependency lockfile updates in their own pull request.

## Review and Merge

- Pull requests should describe the motivation, implementation approach, and validation performed.
- Changes land through reviewed pull requests.
