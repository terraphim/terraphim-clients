# Review an agent decision

The decision commands read the Terraphim Gitea fork’s decision API. Set `GITEA_URL` and `GITEA_TOKEN` to the forge and the reviewer’s access token. Desktop launches the same helper and can use `~/.config/terraphim/gitea.env` with those two settings. Restrict that file to your account. A saved token without a URL belongs to `https://git.terraphim.cloud`.

```sh
terraphim-agent decisions --repo team/planning list
terraphim-agent decisions --repo team/planning show 12
```

The list groups requests addressed to you by agent and shows the requested action and waiting time. Open a request to read its complete proposal and follow its source link to the conversation. Use the full SHA-256, expiry and source URL printed by `show` to prepare your response.

```sh
terraphim-agent decisions --repo team/planning prepare 12 approve \
  --sha256 "$proposal_sha256" --expires "$expires_unix" --source-url "$source_url"
```

Choose `decline` to prepare a refusal. Sign in to the linked conversation as the named approver and submit the printed command as a comment. Gitea validates the account, action, proposal revision, state and expiry. Use `show` to read the recorded outcome. The forge returns at most 100 requests per page. If it reaches that limit, the list says so. Pass `--issue-id` before the subcommand with the internal issue ID from the list to narrow the query. Each command supports `--robot` for the structured response Desktop uses.

## Disposable workflow test

The test uses a loopback instance of the Terraphim Gitea fork with `[issue_graph] DECISIONS_ENABLED = true`. Create a private repository named `decision-reviewer/decision-qa`. Give the two fixture accounts `atlas-agent` and `birch-agent` write access. Create a local, owner-only JSON file keyed by these three logins containing each account’s `password` and `token`. Use disposable values. Install Python Playwright and Chrome for the web-session checks.

```sh
GITEA_URL=http://127.0.0.1:3000 TERRAPHIM_GITEA_REPO=decision-reviewer/decision-qa \
  python3 scripts/check-decision-flow.py --users "$fixture_users" --agent "$built_agent"
```

The script creates fresh inert requests and operates Gitea’s ordinary issue-comment form with dedicated test users. Pass `--desktop /path/to/desktop` and run the Desktop `.native-tests/AgentDecisionTransitions.test.tsx` when the script reports readiness to observe the same response in an open native card.
