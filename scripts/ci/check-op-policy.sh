#!/usr/bin/env bash
# Scan skills, agent instructions and scripts for 1Password usage the guard
# forbids (docs/engineering/1password-secrets.md), with this checkout's agent.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
status=0
for path in skills .codex/skills AGENTS.md CLAUDE.md scripts; do
  [[ -e $path ]] || continue
  cargo run --locked --quiet -p terraphim_agent --bin terraphim-agent -- \
    guard --skill "$path" || status=1
done
exit "$status"
