# terraphim_agent

Terraphim AI Agent CLI — semantic search, knowledge-graph exploration, and an interactive REPL for AI coding workflows.

## Overview

`terraphim_agent` is the primary command-line interface for Terraphim. It combines offline-capable local search with optional server-backed fullscreen TUI mode, knowledge-graph validation, hook integration for AI coding assistants, and operational learning capture.

Install the binary as `terraphim-agent`.

## Features

- **Semantic search** across configured haystacks with KG-aware ranking
- **Interactive REPL** with markdown-defined commands and autocomplete
- **Knowledge graph tools** — validate, replace, extract, and visualize concepts
- **Session search** — import and query AI coding assistant session history
- **Operational learning** — capture corrections, query learnings, replay procedures
- **Safety guards** — block destructive git/filesystem commands before execution
- **Robot mode** — structured JSON output for automation and agent orchestration

## Installation

### From crates.io

```bash
cargo install terraphim_agent
```

### From source

```bash
git clone https://git.terraphim.cloud/terraphim/terraphim-clients.git
cd terraphim-clients
cargo build -p terraphim_agent --release --bin terraphim-agent
```

The release binary is at `target/release/terraphim-agent`.

### Feature Flags

| Feature | Default | Description |
|---------|---------|-------------|
| `repl-interactive` | Yes | Interactive REPL with rustyline |
| `llm` | Yes | Ollama and LLM router integration |
| `repl-sessions` | Yes | Session import and search |
| `server` | No | HTTP client for server-backed TUI |
| `repl-full` | No | All REPL sub-features (chat, MCP, web, file) |
| `shared-learning` | No | Cross-agent learning store and wiki sync |
| `enrichment` | No | Concept enrichment for session search |

Build with extra features:

```bash
cargo build -p terraphim_agent --release --features repl-full,server
```

## Quick Start

```bash
# Show available commands
terraphim-agent --help

# Semantic search (offline)
terraphim-agent search "async error handling"

# List and select roles
terraphim-agent roles list
terraphim-agent roles select "Terraphim Engineer"

# Validate text against the knowledge graph
terraphim-agent validate --connectivity "haystack service uses automata"

# Start the REPL
terraphim-agent repl

# First-time setup wizard
terraphim-agent setup
```

### Server-backed TUI

When a Terraphim server is running:

```bash
terraphim-agent --server --server-url http://127.0.0.1:8000 interactive
```

### Robot / automation output

`--robot` and `--format` are global flags defined on the top-level
`Cli` struct, so they must come **before** the subcommand:

```bash
terraphim-agent --robot --format json search "retry policy"
```

(Placing them after the subcommand — `terraphim-agent search "retry policy" --robot --format json` — fails with `error: unexpected argument '--robot' found`.)

### Safety guard

`terraphim-agent guard` checks a command against destructive patterns before
it runs. Pass `--explain` to see the per-stage evaluation trace.

**Priority order** (first match wins, then short-circuits):

| # | Stage         | Decision when matched |
|---|---------------|-----------------------|
| 1 | Allowlist     | `Allow`               |
| 2 | Destructive   | `Block`               |
| 3 | Suspicious    | `Sandbox`             |
| 4 | Default       | `Allow`               |

The allowlist contains paths that the user has explicitly opted into
(recursive delete in `/tmp/`, `/var/folders/`, etc.), so a destructive
match that *also* appears in the allowlist is still allowed.

```bash
# Show which stage matched and short-circuited
echo "rm -rf /tmp/foo" | terraphim-agent guard --explain
# # stage=allowlist    matched=true  outcome=allow term=`rm -rf /tmp/`
# # decision=Allow

echo "rm -rf /" | terraphim-agent guard --explain --fail-open
# # stage=allowlist    matched=false outcome=no_match
# # stage=destructive  matched=true  outcome=block term=`rm -rf`
# # decision=Block
```

Without `--explain`, `guard` is silent on `Allow` (suitable for shell pipelines)
and prints `BLOCKED: <reason>` to stderr with exit code 1 on `Block` (unless
`--fail-open` is set). Use `--json` for structured output.

The hook pipeline (`terraphim-agent hook --hook-type pre-tool-use`) runs the
guard by default for pre-tool-use and skips it for post-tool-use / pre-commit /
prepare-commit-msg (those hooks fire after execution or on text inputs). See
`docs/plans/research-terraphim-grep-agent-2026-08-30.md` for the rationale
and `adr/ADR-002-guard-priority-order.md` for the architectural decision
record.

## Further reading

* Full reference: [`docs/agent-reference.md`](../../docs/agent-reference.md)
* Blog posts in [`docs/blog/`](../../docs/blog/):
  * `terraphim-agent-sessions.md` — Claude Code / Cursor / Aider import
  * `terraphim-agent-setup.md` — onboarding wizard and templates
  * `terraphim-agent-robot-mode.md` — JSON output and exit codes
  * `terraphim-agent-shared-learning.md` — markdown-backed learnings
  * `terraphim-update-r2-backend.md` — R2 update backend

## Configuration

On first run, the agent reads `settings.toml` from the platform config directory
(`~/.config/terraphim/` on Linux). Point `role_config` at a JSON role definition
to bootstrap roles and haystacks:

```toml
role_config = "/path/to/terraphim_engineer_config.json"
default_data_path = "~/.local/share/terraphim"
```

Use `terraphim-agent config show` to inspect the active configuration and
`terraphim-agent config validate` to check role definitions.

## Key Commands

| Command | Purpose |
|---------|---------|
| `search` | Semantic document search |
| `graph` | ASCII knowledge-graph visualization |
| `validate` | KG connectivity and checklist validation |
| `replace` | Thesaurus-based text replacement |
| `hook` | Pre/post-tool-use hook handler for AI assistants |
| `guard` | Safety pattern check for shell commands |
| `learn` | Operational learning capture and query |
| `sessions` | Import and search AI coding sessions |

### Linked tasks

Capture a quotation in an existing Markdown note. Desktop and the agent share the capture ID, source link and optional tracker issue on the same device. The local command works with the server stopped.

```sh
terraphim-agent linked-task --workspace "$PWD" capture --destination Tasks.md \
  --title 'Confirm the release window' --context release \
  --quotation 'Can we agree on a Friday window?' \
  --source-kind message --source-url 'https://example.org/thread#reply-42'
terraphim-agent --robot linked-task --workspace "$PWD" list
terraphim-agent linked-task --workspace "$PWD" show CAPTURE_ID
```

Use `--tracker-url` to link an existing issue. Omit `--id` to start a separate capture. To retry an automated capture, supply the same ULID and draft. Receipts live in the current user's local application data directory under `terraphim/linked-tasks`. A pending receipt retains the tracker URL if the note moved or a write failed.

## Librarian

`librarian` changes a layer of terms, norms and rules only through proposals, a machine gate and recorded human decisions. The store keeps every revision. No model is called.

```bash
terraphim-agent librarian --host HOST --sources SOURCES harvest STORE RUN
terraphim-agent librarian --host HOST --sources SOURCES gate STORE PROPOSALS RUN
terraphim-agent librarian --host HOST --sources SOURCES status PROPOSALS RUN
terraphim-agent librarian --host HOST --sources SOURCES apply STORE PROPOSALS RUN
```

`HOST` is a program that holds the source text and the checks that depend on it. The agent runs `HOST host SOURCES` and exchanges one JSON value per line. The host first writes one line:

```json
{"units": {"ID": {"context": "law", "text": "..."}}, "public": ["law"], "prompt": "SHA", "prompts": {"add_norm": "SHA"}}
```

`prompt` is the hash of the current judge prompt, and `prompts` names the operations that use another one. The agent then sends `{"check": LAYER}` or `{"harvest": LAYER}`. The host answers a check with `{"alarms": [...], "unchecked": [...]}` and a harvest with a list of candidates. If the host stops, the command fails and the store is unchanged.

With `--robot` or `--format json`, each action prints one JSON envelope: the candidate counts, the gate report, the states, or the applied revision.

## Testing

```bash
# Unit tests
cargo test -p terraphim_agent --lib

# Integration tests (hermetic, no server required)
cargo test -p terraphim_agent --test offline_mode_tests
cargo test -p terraphim_agent --test exit_codes
```

## Related Crates

- [`terraphim-cli`](https://crates.io/crates/terraphim-cli) — lightweight CLI for scripted search
- [`terraphim_grep`](https://crates.io/crates/terraphim_grep) — hybrid grep with KG boost and LLM fallback
- [`terraphim_mcp_server`](https://crates.io/crates/terraphim_mcp_server) — MCP tools for editor integration

## License

Apache-2.0
## Device-local task agenda

Run `terraphim-agent agenda` to see today. Desktop's task calendar uses the same command and device-local SQLite database. The agent can work offline. A reservation carries the task's canonical issue URL or its Desktop block key, a title, an elapsed duration and an IANA time zone. Its own slot ID and revision identify each change.

```sh
terraphim-agent agenda reserve --task https://github.com/org/project/issues/42 --title 'Review notes' --start 2027-04-15T10:00 --minutes 30 --zone Europe/London
terraphim-agent --robot agenda list --day 2027-04-12 --days 7 --zone Europe/London
terraphim-agent agenda task --task https://github.com/org/project/issues/42
terraphim-agent agenda move SLOT_ID --revision 1 --start 2027-04-15T11:00 --minutes 30 --zone Europe/London
terraphim-agent agenda cancel SLOT_ID --revision 2
```

Add `--check` to preview a create or move. For overlapping slots, repeat the command with the returned `--accept-overlap` token. When retrying creates, supply a stable caller-generated `--id`. Use an explicit offset for a repeated local hour, for example `2026-10-25T01:30:00+01:00` in London. A stale revision requires a fresh read before editing. Desktop refreshes an open calendar when the agent changes a slot.

The database lives under the operating system's local data directory in `terraphim/planner/agenda.sqlite3`. Set the absolute path in `TERRAPHIM_AGENDA_DB` on both clients to use another database.

## Git session provenance

Enable provenance per repository and install the commit hook.

```sh
git config --local terraphim.sessions.push true
terraphim-agent thread hooks install
terraphim-agent thread status
```

The hook chains the existing executable `prepare-commit-msg` hook with its
original arguments. It reads the index selected by Git for the commit.
A successful recorded file write in the same worktree qualifies if the
path is staged and the write completed within the last 120 minutes. Set
`terraphim.sessions.recentMinutes` in local Git config to change the window.
The hook imports Claude Code and Codex sessions from the usual connector
locations. Set `terraphim.sessions.claudePath` or
`terraphim.sessions.codexPath` to use a specific transcript file or directory.

Each qualifying session gets one `Terraphim-Session` line using its full
connector-qualified ID. Session refs use the record log's percent-encoding
for the ID and the first two characters of that encoding as the shard
(`00` for a one-character ID). Each ref points to a commit whose tree contains redacted
`records.jsonl` and `metadata.json`. Publishing additional records advances the commit history. An identical retry keeps the same commit. Git publishes exactly one session ref when
a named remote is passed explicitly.

```sh
terraphim-agent thread export "$session" --source claude-code --path "$transcript"
terraphim-agent thread export "$session" --source claude-code --path "$transcript" --push origin
terraphim-agent thread export "$session" --source claude-code --path "$transcript" --format atif > trajectory.json
terraphim-agent thread status --entire HEAD
```

ATIF writes a redacted trajectory to stdout and can be used with Git export
disabled. ATIF includes recorded reasoning in a separate local ledger under
`terraphim-sessions/atif-records-v1` in the Git common directory. Existing
canonical logs, turn numbers and published Git session histories keep their
original record layout. `--entire` reads the checkpoint pointers on the named commit
and displays a redacted view of the existing Entire data.

Local turn checkpoints capture the current tracked and untracked,
non-ignored worktree files through a temporary Git index. The snapshot
contains the worktree's file contents, including any sensitive files Git
would add. Turn names are the opening record sequence numbers listed in
`thread status`, starting at 1. Install a source hook to capture at turn end
or take a checkpoint explicitly while that turn is current.

```sh
terraphim-agent thread checkpoint "$session" --source claude-code --path "$transcript"
terraphim-agent thread fork "$session" --turn 1 ../turn-one
```

For Claude Code, set the project `Stop` hook command to
`terraphim-agent thread hooks capture --source claude-code`. It reads
the hook's JSON and transcript pointer from stdin. For Codex, the `notify`
command is `["terraphim-agent", "thread", "hooks", "capture", "--source", "codex"]`.
It selects the transcript using the thread ID in the turn-end notification.
The commands create local checkpoint refs. The fork opens a detached worktree
at the chosen checkpoint. Keep checkpoint refs and the resulting worktree
contents local.
