#!/usr/bin/env bash
# Reject new sleeps in test code with terraphim-grep, built from this checkout.
# A script because CI and the pre-commit hook share it, and the native runner's
# command policy admits `bash <repo script>`.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
exec cargo run --locked --quiet -p terraphim_grep --bin terraphim-grep -- \
  --rule .terraphim/rules/no-test-sleeps.json "$@"
