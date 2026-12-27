#!/usr/bin/env bash
# Release-train drift check (terraphim/terraphim-ai#3720): this repo against
# terraphim/terraphim-release-train's release-train.toml at a pinned revision.
# main passes --release: no [patch] for train crates is allowed there.
set -euo pipefail
REPO_NAME="terraphim-clients"
RT_REV="${TRAIN_REV:-d23135d771e49f00f1fedc0aea29e8616ec3fc6b}"
dir="$(mktemp -d "${TMPDIR:-/tmp}/release-train.XXXXXX")"
trap 'rm -rf "$dir"' EXIT
git clone -q https://git.terraphim.cloud/terraphim/terraphim-release-train.git "$dir"
git -C "$dir" checkout -q "$RT_REV"
cargo run --quiet --locked --manifest-path "$dir/train-check/Cargo.toml" --bin train-check -- \
  --train "$dir/release-train.toml" --repo "$REPO_NAME" --workspace . "$@"
