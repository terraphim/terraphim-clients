# Recorded real agent sessions

These two files are minimised recordings of real agent sessions, used as the
known-answer input for `tests/producer.rs` (terraphim-clients#580). They were
prepared by the orchestrator; nothing here was copied from a personal session
store by the implementing agent.

Both files were regenerated from an explicit allow-list of the fields the
connectors read, plus the tool-result fields the producer needs to confirm a
write. Every field not on the allow-list was dropped: usage and token counts,
cache usage, model, version and request identifiers other than those listed,
account and billing fields (such as `service_tier`, `fallback_credit` and
`fallback_token_limit_override`), permission mode and decisions, and
environment fields such as the git branch. Records the connectors do not read
(system, attachment, context, developer, tool-list, memory, world-state,
task start and end, and event records) were dropped whole. The local working
roots were replaced with `/work/cc-repo` and `/work/codex-repo`, so no
home-directory path remains.

## `claude-code-write-edit.jsonl`

- sha256 `0cc02d010298a5bd1ce7e2eddb3e5358fcac7fdffe5981879cdc16ce33cc2ee6`
- A real Claude Code session recorded on 2026-12-02 in a throwaway
  repository, reduced to its six conversation records. The working
  directory is `/work/cc-repo`.
- Allow-list. Top-level fields: `type`, `sessionId`, `cwd`, `timestamp`,
  `uuid`, `parentUuid`, `message {role, content}`. Content items: `text`,
  `tool_use {id, name, input}` and `tool_result {tool_use_id, content,
  is_error}` (`is_error` only where the session recorded it).
- Known answer: two `FileWrite` effects on `hello.py`
  (`/work/cc-repo/hello.py`): `Write` `toolu_01RUbEaWZH8Sr8V8SnNh7nw1`,
  then `Edit` `toolu_0167y1Jt8uCEVAPvD5zx4iNV`, each confirmed by its
  `tool_result`.

## `codex-apply-patch.jsonl`

- sha256 `61f9c9c8475130bb8ec5b19acdf11b749a9a5d1d8b45a03d02a029e3d9529f70`
- A real Codex 0.172.0 session recorded on 2026-12-02 in a throwaway
  repository, reduced to six records: session metadata, the user and
  assistant messages, and the edit call with its output. The working
  directory is `/work/codex-repo`.
- Allow-list. `session_meta {id, timestamp, cwd, cli_version, originator}`;
  `response_item` payloads `message {type, role, content[{type, text}]}`,
  `custom_tool_call {type, id, call_id, name, input, status}` and
  `custom_tool_call_output {type, call_id, output}`.
- Codex 0.172 issues the edit as a `custom_tool_call` named `exec` whose
  input embeds `tools.apply_patch("*** Begin Patch\n*** Add File: greet.py ...")`.
- Known answer: one `FileWrite` effect on `greet.py`, tool-call id
  `call_2fa13a52a6ad4b48bee4680e124f1ef8`, confirmed by the
  `custom_tool_call_output` with the same `call_id`.

Do not regenerate or edit these files: the tests pin their sha256 values.

## `pre-export-claude-prefix.jsonl`

Upgrade regression ledger generated with the real native connector,
`records_from_session` and `FileRecordLog` from
`89e0867b0aa6ace4ed8459128864ed823e0514d5`. The input was the first four
entries of the recorded Claude session above, with one controlled thinking
block added to its first assistant entry. That version skipped the whole
mixed thinking/tool entry. The test reopens the old bytes, verifies duplicate
prefixes and then appends the newly available result from the recording.
