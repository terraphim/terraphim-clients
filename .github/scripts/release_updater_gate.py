#!/usr/bin/env python3
"""Decide what the release updater should do before the pinned tooling runs.

The pinned tooling (terraphim/terraphim.ai scripts/release_update_pr.py)
compares its proposal with the default-branch checkout only. While its pull
request stays open it therefore appends a commit to bot/release-updater and
dispatches CI on every run, even when the only difference is the date in
"Verified release links as of <date>", and it never brings the branch up to
date with the default branch. From 19 October to 2 December 2026 that produced
111 date-only commits on a branch 577 commits behind main, and 27 of 27 red CI
runs against its outdated ci.yml (terraphim-clients#593 on Gitea).

This gate compares the links themselves, ignoring the verification date, and
prints one action:

  skip      no link change and no bot branch: nothing to do
  retire    no link change but a bot branch exists: close its PR, delete it
  current   the bot branch already carries these links on top of main and
            its managed PR is open: no commit and no CI dispatch
  propose   a link change and no bot branch: the tooling creates the branch
            from main, opens the PR and dispatches CI
  recreate  a link change and a stale bot branch (behind main, carrying
            other links, or without an open managed PR - for instance after
            the tooling committed but failed to open the PR): retire it, then
            propose from main
"""
from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path
from typing import Optional

README = "README.md"
MARKER_START = b"<!-- terraphim-downloads:start -->"
MARKER_END = b"<!-- terraphim-downloads:end -->"
DATE_CLAUSE = re.compile(rb"Verified release links as of [^.\n]*\.")
DATE_PLACEHOLDER = b"Verified release links as of <date>."

ACTIONS = ("skip", "retire", "current", "propose", "recreate")


def links_only(readme: bytes) -> bytes:
    """The README with the verification date inside the managed region masked.

    Text outside the managed region is returned unchanged, so a change there
    still counts as a change.
    """
    start = readme.find(MARKER_START)
    end = readme.find(MARKER_END)
    if start < 0 or end < start:
        return readme
    region = DATE_CLAUSE.sub(DATE_PLACEHOLDER, readme[start:end])
    return readme[:start] + region + readme[end:]


def decide(main_readme: bytes, proposed_readme: bytes,
           branch_readme: Optional[bytes], behind_by: Optional[int],
           other_files_change: bool = False,
           has_open_pr: Optional[bool] = None) -> str:
    """Pick the action; branch_readme is None when no bot branch exists.

    has_open_pr says whether an open PR from the bot branch carries the
    tooling's ownership marks (the release-updater label or the managed-body
    sentinel) and targets the default branch.
    """
    changed = other_files_change or links_only(proposed_readme) != links_only(main_readme)
    if branch_readme is None:
        return "propose" if changed else "skip"
    if not changed:
        return "retire"
    if behind_by is None or has_open_pr is None:
        raise ValueError(
            "behind_by and has_open_pr are required when the bot branch exists")
    if behind_by == 0 and has_open_pr and not other_files_change and \
            links_only(branch_readme) == links_only(proposed_readme):
        return "current"
    return "recreate"


def _plan(tooling: Path, root: Path, snapshot: Path):
    sys.path.insert(0, str(tooling))
    import update_release as u  # the pinned tooling, never a local copy

    snap = u.load_snapshot(snapshot)
    return u.plan_updates(root, u.TargetRepository.TERRAPHIM_CLIENTS, snap)


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--tooling", required=True, type=Path,
                    help="the pinned tooling's scripts directory")
    ap.add_argument("--root", required=True, type=Path,
                    help="checkout of the default branch")
    ap.add_argument("--snapshot", required=True, type=Path)
    ap.add_argument("--branch-readme", type=Path,
                    help="README.md of bot/release-updater, when the branch exists")
    ap.add_argument("--behind-by", type=int,
                    help="commits the bot branch is behind the default branch")
    ap.add_argument("--open-pr", choices=("yes", "no"),
                    help="whether a managed PR from the bot branch is open")
    ap.add_argument("--github-output", type=Path,
                    help="append action=<action> to this file")
    args = ap.parse_args(argv)
    branch_args = (args.branch_readme, args.behind_by, args.open_pr)
    if any(a is None for a in branch_args) and any(a is not None for a in branch_args):
        ap.error("--branch-readme, --behind-by and --open-pr go together")

    plan = _plan(args.tooling, args.root, args.snapshot)
    changed = [f for f in plan.files if f.original_sha256 != f.proposed_sha256]
    proposed = next((f.proposed_bytes for f in changed if f.path == README), None)
    main_readme = (args.root / README).read_bytes()
    action = decide(
        main_readme=main_readme,
        proposed_readme=proposed if proposed is not None else main_readme,
        branch_readme=args.branch_readme.read_bytes() if args.branch_readme else None,
        behind_by=args.behind_by,
        other_files_change=any(f.path != README for f in changed),
        has_open_pr=None if args.open_pr is None else args.open_pr == "yes",
    )
    print(f"action={action}")
    if args.github_output:
        with args.github_output.open("a") as out:
            out.write(f"action={action}\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
