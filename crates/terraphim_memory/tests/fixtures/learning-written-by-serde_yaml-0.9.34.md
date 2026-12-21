---
id: learning-yaml-fixture-0001
title: 'yes: keep 0755 as text # not a comment'
agent_id: yaml-fixture-agent
captured_at: 2026-12-01T09:30:00+00:00
updated_at: 2026-12-02T10:45:30.125+00:00
promoted_at: 2026-12-03T11:00:00+00:00
trust_level: L2
suggestion_status: approved
source: bash_hook
applicable_agents:
- security-audit
- code-review
keywords:
- yes
- no
- on
- off
- y
- n
- 'true'
- '~'
- 'null'
- '0755'
- '0o17'
- '0x1A'
- '1e3'
- '.inf'
- 1_000
- 12:30
- 2026-12-12
- '@at'
- '!tag'
- '- item'
- café 日本
- ''
verify_pattern: ^cargo (build|test) --locked$
quality:
  applied_count: 4
  effective_count: 3
  agent_count: 2
  agent_names:
  - alpha
  - beta
  last_applied_at: 2026-12-04T12:15:00Z
  success_rate: 0.75
original_command: 'cargo build --release && echo ''done: ok'''
error_context: "error[E0432]: unresolved import `pin_utils`\n  --> src/main.rs:1:5\n\ttab-indented line\n# hash at line start"
correction: use std::pin::pin! instead of "pin-utils"
wiki_page_name: Learning-0755
---

Use `cargo build --locked`.

If it fails with 'no: matching package', run `cargo update -p <crate>`; on: off.