#!/usr/bin/env python3
"""Exercise a dedicated loopback Terraphim Gitea fork, with optional native UI checkpoints."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import time
from uuid import uuid4

from urllib.request import Request, urlopen
from playwright.sync_api import sync_playwright

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--users", type=Path, required=True, help="JSON of disposable test logins, each with password and token")
parser.add_argument("--agent", type=Path, required=True)
parser.add_argument("--desktop", type=Path, help="Coordinate with the native AgentDecisionTransitions test in this checkout")
parser.add_argument("--chrome-channel", default="chrome")
parser.add_argument("--check-page-limit", action="store_true", help="Verify the fork’s 100-row limit in a separate temporary repository")
args = parser.parse_args()
origin = os.environ["GITEA_URL"]
repo = "decision-reviewer/decision-qa"
if not re.fullmatch(r"http://127\.0\.0\.1:[1-9][0-9]{0,4}", origin) or os.environ.get("TERRAPHIM_GITEA_REPO") != repo:
    raise SystemExit("This test requires the dedicated disposable loopback Gitea repository.")
users = json.loads(args.users.read_text())
owner, first, second = "decision-reviewer", "atlas-agent", "birch-agent"

def api(user, path, data=None, method="GET"):
    req = Request(f"{origin}/api/v1/{path}", method=method, data=json.dumps(data).encode() if data is not None else None,
                  headers={"Authorization": "token " + users[user]["token"], "Content-Type": "application/json"})
    with urlopen(req, timeout=10) as response:
        body = response.read()
    return json.loads(body) if body else None

def request(user, proposal, ttl=300, issue=None):
    issue = issue or api(user, f"repos/{repo}/issues", {"title": proposal, "body": "Disposable UI validation."}, "POST")
    comment = api(user, f"repos/{repo}/issues/{issue['number']}/comments", {"body": proposal}, "POST")
    digest = hashlib.sha256(proposal.encode()).hexdigest()
    decision = api(user, "robot/decisions/" + repo, {"issue": issue["id"], "proposal_comment_id": comment["id"],
                   "proposal_sha256": digest, "ttl_seconds": ttl, "approver": owner}, "POST")
    return str(decision["id"]), comment["html_url"], issue["number"]

def cli(*argv, success=True, actor=owner, issue_id=None):
    scope = ["--issue-id", str(issue_id)] if issue_id is not None else []
    run = subprocess.run([str(args.agent), "--robot", "decisions", "--repo", repo, *scope, *argv], capture_output=True, text=True,
                         env={**os.environ, "GITEA_TOKEN": users[actor]["token"]}, timeout=30)
    body = json.loads(run.stdout)
    assert (run.returncode == 0) == success and body["success"] == success, body
    return body.get("data")

def prepare(detail, choice, success=True, **overrides):
    d = {**detail, **overrides}
    return cli("prepare", str(d["id"]), choice, "--sha256", d["proposal_sha256"],
               "--expires", str(d["expires_unix"]), "--source-url", d["source_url"], success=success, issue_id=d["issue"])

def wait_for(check, message, timeout=20):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if check():
            return
        time.sleep(.2)
    raise RuntimeError(message)

def marker(name):
    if args.desktop:
        path = args.desktop / ".nsh" / name
        wait_for(path.is_file, "Native test did not reach " + name, 90)

if args.desktop:
    for checkpoint in ("decision-pending.png", "decision-recorded.png"):
        (args.desktop / ".nsh" / checkpoint).unlink(missing_ok=True)

blue, blue_url, blue_issue = request(first, "Approve the disposable blue-dot preview.")
green, green_url, _ = request(second, "Decline the disposable green-dot preview.")
edited, _, _ = request(first, "Original\tdisposable proposal for revision checking.")
expired, _, _ = request(second, "Disposable short-lived proposal.", 2)
blue_card = cli("show", blue)
green_card = cli("show", green)
required = {int(blue), int(green)}
assert required <= {d["id"] for d in cli("list")["decisions"]}
assert not cli("list", actor=first)["decisions"]
assert cli("show", blue, issue_id=blue_card["issue"])["id"] == int(blue)
cli("show", blue, issue_id=green_card["issue"], success=False)
cli("show", blue, success=False, actor=first)
prepare(blue_card, "approve", False, expires_unix=blue_card["expires_unix"] + 1)
prepare(blue_card, "approve", False, source_url=green_url)
command = prepare(blue_card, "approve")["human_command"]
denial = prepare(green_card, "decline")["human_command"]

# An authenticated API comment has no human web-session provenance.
api(owner, f"repos/{repo}/issues/{blue_issue}/comments", {"body": command}, "POST")
assert cli("show", blue)["state"] == "requested"
old = cli("show", edited)
assert old["proposal"].startswith("Original\t") and old["display_proposal"].startswith(r"Original\t")
api(first, f"repos/{repo}/issues/comments/{old['proposal_comment_id']}", {"body": "Edited fixture action."}, "PATCH")
assert not cli("show", edited)["revision_matches"]
prepare(old, "approve", False)
expired_card = cli("show", expired)
wait_for(lambda: time.time() >= expired_card["expires_unix"], "Fixture did not expire")
prepare(expired_card, "approve", False)

with sync_playwright() as p:
    browser = p.chromium.launch(channel=args.chrome_channel, headless=True)
    def login(actor):
        page = browser.new_page()
        page.goto(origin + "/user/login")
        page.locator("#user_name").fill(actor)
        page.locator("#password").fill(users[actor]["password"])
        page.locator("form button.primary").click()
        page.wait_for_url(lambda s: "user/login" not in s)
        return page

    def submit(page, url, text):
        assert url.startswith(f"{origin}/{repo}/issues/")
        page.goto(url)
        page.locator('#comment-form textarea[name="content"]').fill(text)
        with page.expect_response(lambda r: r.request.method == "POST" and r.url.endswith("/comments")) as response:
            page.locator("#comment-button").click()
        assert response.value.ok, response.value.status

    wrong_user = login(second)
    submit(wrong_user, blue_url, command)
    assert cli("show", blue)["state"] == "requested"
    human = login(owner)
    if args.desktop:
        print("Fixtures ready for AgentDecisionTransitions", flush=True)
    marker("decision-pending.png")
    submit(human, blue_url, command)
    wait_for(lambda: cli("show", blue)["state"] == "approved", "Approval did not reach the CLI")
    pending = {d["id"] for d in cli("list")["decisions"]}
    assert int(blue) not in pending and int(green) in pending
    prepare(blue_card, "approve", False)
    marker("decision-recorded.png")
    submit(human, green_url, denial)
    wait_for(lambda: cli("show", green)["state"] == "denied", "Decline did not reach the CLI")
    prepare(green_card, "approve", False)
    browser.close()
print("PASS: named approver web accept/decline, authorised reads, API and wrong user refusal, expiry, edited proposal and replay.")

if args.check_page_limit:
    name = "decision-page-" + uuid4().hex[:12]
    api(owner, "user/repos", {"name": name, "private": True, "auto_init": True}, "POST")
    repo = f"{owner}/{name}"
    try:
        api(owner, f"repos/{repo}/collaborators/{first}", {"permission": "write"}, "PUT")
        oldest, _, _ = request(first, "The oldest pending preview.", 1800)
        original = cli("show", oldest)
        bucket = api(first, f"repos/{repo}/issues", {"title": "Disposable page limit checks"}, "POST")
        for index in range(100):
            request(first, f"Disposable preview {index}.", 1800, bucket)
        full = cli("list")
        assert full["possibly_truncated"] and len(full["decisions"]) == 100
        scoped = cli("list", issue_id=original["issue"])
        assert not scoped["possibly_truncated"] and [row["id"] for row in scoped["decisions"]] == [int(oldest)]
        assert cli("show", oldest, issue_id=original["issue"])["state"] == "requested"
        assert prepare(original, "approve")["human_command"].startswith("/approve ")
        print("PASS: real 101-request repository, truncation warning and access to older issue-scoped requests.")
    finally:
        api(owner, "repos/" + repo, method="DELETE")
