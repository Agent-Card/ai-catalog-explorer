# Copyright AI-Catalog Contributors (https://github.com/Agent-Card/ai-catalog-explorer)
# Copyright AGNTCY Contributors (https://github.com/agntcy)
# SPDX-License-Identifier: Apache-2.0

# renovate: datasource=github-releases depName=renovatebot/renovate versioning=semver
RENOVATE_VERSION := "44.192.2"

BIN_DIR := justfile_directory() / ".bin"
# The version is part of the path, so a bump installs fresh instead of
# reusing whatever is already there.
RENOVATE_HOME := BIN_DIR / ("renovate-" + RENOVATE_VERSION)
RENOVATE_BIN := RENOVATE_HOME / "node_modules" / ".bin" / "renovate"

default:
	@just --list

build:
	cargo build --workspace

lint:
	cargo fmt --check
	cargo clippy --workspace --all-targets --all-features -- -D warnings

test:
	cargo test --workspace

# Starts OASF, Directory and the explorer on localhost (dev/compose.yaml):
# explorer http://localhost:38080, Directory http://localhost:38889. Settings: the
# defaults in dev/.env.example, then your changes in dev/.env.
dev:
	#!/usr/bin/env bash
	set -a; . dev/.env.example; if [ -f dev/.env ]; then . dev/.env; fi; set +a
	set -euo pipefail
	[ -x "$DIRCTL" ] || { echo "DIRCTL: no dirctl at '$DIRCTL'; put dirctl v1.10 on PATH, or set DIRCTL in dev/.env" >&2; exit 1; }
	export HOST_UID=$(id -u) HOST_GID=$(id -g)
	mkdir -p dev/.state/directory dev/.state/explorer dev/.state/extractor
	# The OASF schema: OASF_SCHEMA_DIR, or else the schema/ folder of the .tar.gz at
	# OASF_SCHEMA_URL, downloaded once.
	if [ -z "$OASF_SCHEMA_DIR" ]; then
		url=$OASF_SCHEMA_URL
		if [ "$(cat dev/.state/oasf-schema/.url 2>/dev/null)" != "$url" ]; then
			rm -rf dev/.state/oasf-schema && mkdir -p dev/.state/oasf-schema
			echo "downloading the OASF schema from $url"
			curl -fsSL "$url" | tar -xz -C dev/.state/oasf-schema --strip-components=1 --wildcards '*/schema/*'
			[ -f dev/.state/oasf-schema/schema/version.json ] || { echo "no schema/version.json in $url" >&2; exit 1; }
			echo "$url" >dev/.state/oasf-schema/.url
		fi
		OASF_SCHEMA_DIR="$PWD/dev/.state/oasf-schema/schema"
	fi
	export OASF_SCHEMA_DIR
	echo "OASF schema $(jq -r .version "$OASF_SCHEMA_DIR/version.json") from $OASF_SCHEMA_DIR"
	docker compose -f dev/compose.yaml build explorer
	docker compose -f dev/compose.yaml up -d --wait --quiet-pull oasf
	# The extractor's taxonomy must come from the OASF server Directory validates against.
	# Provisioned once, with the model `dirctl init` already put in EXTRACTOR_MODEL_DIR (else it
	# downloads ~89 MB), and HOME in dev/.state so no config of yours changes.
	oasf=http://127.0.0.1:38081
	if [ "$(jq -r '.oasf_url // empty' dev/.state/extractor/manifest.json 2>/dev/null)" != "$oasf" ]; then
		models="$EXTRACTOR_MODEL_DIR/models"
		[ -d dev/.state/extractor/models ] || [ ! -d "$models" ] || cp -a "$models" dev/.state/extractor/
		HOME="$PWD/dev/.state/init-home" XDG_CONFIG_HOME="$PWD/dev/.state/init-home/.config" \
			"$DIRCTL" init --yes --oasf-url "$oasf" --asset-dir "$PWD/dev/.state/extractor" >dev/.state/extractor.log 2>&1 ||
			{ cat dev/.state/extractor.log >&2; exit 1; }
	fi
	# Recreated, so they start with the image and the dirctl just built.
	docker compose -f dev/compose.yaml up -d --wait --quiet-pull --force-recreate directory explorer
	echo "explorer http://localhost:38080  Directory http://localhost:38889  OASF http://localhost:38081"

# Stops the dev stack. `rm -rf dev/.state` to start it empty.
dev-down:
	#!/usr/bin/env bash
	set -a; . dev/.env.example; if [ -f dev/.env ]; then . dev/.env; fi; set +a
	DIRCTL=${DIRCTL:-/dev/null} OASF_SCHEMA_DIR=${OASF_SCHEMA_DIR:-/dev/null} docker compose -f dev/compose.yaml down

coverage:
	toolchain="$(awk -F'"' '/^channel = / {print $2}' rust-toolchain.toml)"; \
	host="$(rustc -vV | sed -n 's/^host: //p')"; \
	toolchain_root="$(dirname "$(dirname "$(rustup which rustc --toolchain "$toolchain")")")"; \
	LLVM_COV="$toolchain_root/lib/rustlib/$host/bin/llvm-cov" \
	LLVM_PROFDATA="$toolchain_root/lib/rustlib/$host/bin/llvm-profdata" \
	cargo llvm-cov --workspace --summary-only

# Sync dependencies with Renovate (local and analytical unless RENOVATE_PLATFORM is set)
renovate-sync *OPTS: _renovate
	"{{ RENOVATE_BIN }}" --platform "${RENOVATE_PLATFORM:-local}" {{ OPTS }}

_renovate:
	[ -x "{{ RENOVATE_BIN }}" ] || npm install --prefix "{{ RENOVATE_HOME }}" --no-audit --no-fund --loglevel=error renovate@{{ RENOVATE_VERSION }}
