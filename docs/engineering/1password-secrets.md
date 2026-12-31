# 1Password secrets

Secrets are used only through `op inject`, rendered into memory and passed to a
program that consumes them.

## Running a command with secrets

```sh
bash scripts/op-inject-memory.sh my-consumer --flag < template.env
```

The consumer reads the rendered template on standard input. The helper renders
it with `op inject` into a private directory on a memory-backed filesystem,
refuses to run if it cannot get one, discards the messages from `op inject` and
removes the directory when the consumer finishes or the helper is signalled.
It does not control what the consumer does with its input: the consumer can
print or copy it. `SIGKILL` cannot be trapped; the next run removes what was
left behind. The script header documents the platforms, exit statuses and
limits. The `1password-secrets` skill's `op-mem.sh` is the alternative when
secrets must be environment variables.

## What the guard enforces

The rule is off by default, because it is a policy of this project and not of
every user. `TERRAPHIM_GUARD_OP_INJECT_ONLY=1` in the environment turns it on.
Unset, empty, `0`, `false`, `no` and `off` leave it off. Upper and lower case are
the same, and spaces around the value do not count. Any other value turns it on.

When it is on, `terraphim-agent guard` blocks the following, as does the
PreToolUse hook for Bash commands unless it is run with `--no-with-guard`:

- every `op` subcommand except `inject`;
- `op inject` printing to the terminal or transcript;
- `op inject` writing to a path that does not start with `/dev/shm/`,
  `/run/user/` or `$XDG_RUNTIME_DIR/` (`-o` or redirections);
- `op inject` piped into a shell or a listed writer such as `tee` or `cat`.

`op inject` piped into any other program is allowed, unless that program's
output is redirected to a path outside those directories.

The guard reads shell text. It is a safety net, not a security boundary:
`$(which op)`, a command name held in a variable, symlinked destinations,
programs that run `op` themselves and a consumer that stores or prints its
input are not detected.

## Checking skills

```sh
terraphim-agent guard --skill path/to/SKILL.md
terraphim-agent guard --skill path/to/skills/
```

In Markdown, instructions and examples that run a forbidden command are
reported by line number; prohibitions ("never run ...") and descriptions are
not. Shell scripts get no such exemption. A directory scan reads only `.md` and
`.sh` files and skips the two helpers, `op-inject-memory.sh` and `op-mem.sh`.
This repository has no `skills` directory; CI runs
`scripts/ci/check-op-policy.sh` over the agent instructions and scripts.

## Writing new secrets (owner decision, 29 Dec 2026 12:04 GMT)

Reads stay `op inject` into memory only. Writing a new or changed secret is the
one narrow exception:

1. It goes through a single interactive `op item create` (or `op item edit`) on
   the owner's Mac, which asks for the owner's authorisation in the 1Password app.
2. The intended write is announced in chat first: which item, which vault, and why.
3. The secret is streamed to `op` on standard input, never put in a command-line
   argument and never written to disk.
4. Service accounts stay read-only. Never write with `OP_SERVICE_ACCOUNT_TOKEN`,
   and never give a service account write access.
5. Never list or bulk-read 1Password items.

When it is on, the guard blocks `op item create` and `op item edit` like every other
subcommand except `inject`. That is deliberate: an agent does not run the write
on its own. When a write is needed, announce it and let the owner approve and
run it, or have the owner lift the block for that one announced command.
