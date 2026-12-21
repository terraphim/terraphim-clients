"""Contracts for the release-updater gate and the schedules around it (#593).

The gate decides from the repository's own README, so the cases below are
built from the real README.md rather than from a fixture.
"""
import importlib.util
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
WORKFLOWS = ROOT / ".github" / "workflows"
GATE_PATH = ROOT / ".github" / "scripts" / "release_updater_gate.py"

spec = importlib.util.spec_from_file_location("release_updater_gate", GATE_PATH)
gate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gate)

MAIN = (ROOT / "README.md").read_bytes()
DATE = re.compile(rb"Verified release links as of ([^.\n]*)\.")


def redated(readme: bytes, date: bytes) -> bytes:
    out, count = DATE.subn(b"Verified release links as of " + date + b".", readme)
    assert count == 1, "the README must carry exactly one verification date"
    return out


def relinked(readme: bytes) -> bytes:
    """The README with the CLI clients row pointing at another release."""
    row = re.search(rb"\| CLI clients \| \[v([0-9.]+)\]", readme)
    assert row, "the README must carry a CLI clients row"
    old = b"v" + row.group(1)
    return readme.replace(old, b"v999.0.0")


class LinksOnly(unittest.TestCase):
    def test_the_real_readme_has_a_managed_region_with_a_date(self) -> None:
        self.assertIn(gate.MARKER_START, MAIN)
        self.assertIn(gate.MARKER_END, MAIN)
        self.assertEqual(len(DATE.findall(MAIN)), 1)

    def test_a_date_only_change_is_not_a_link_change(self) -> None:
        later = redated(MAIN, b"2 December 2026")
        self.assertNotEqual(later, MAIN)
        self.assertEqual(gate.links_only(later), gate.links_only(MAIN))

    def test_a_link_change_is_a_change(self) -> None:
        self.assertNotEqual(gate.links_only(relinked(MAIN)), gate.links_only(MAIN))

    def test_a_date_outside_the_managed_region_is_not_masked(self) -> None:
        outside = MAIN + b"\nVerified release links as of 1 January 2030.\n"
        self.assertNotEqual(gate.links_only(outside), gate.links_only(MAIN))


class Decide(unittest.TestCase):
    def test_no_change_and_no_branch_skips(self) -> None:
        self.assertEqual(gate.decide(MAIN, redated(MAIN, b"2 December 2026"), None, None), "skip")

    def test_no_change_with_a_branch_retires_it(self) -> None:
        # The state that produced 111 date-only commits: the open proposal
        # differs from main only by its date.
        branch = redated(MAIN, b"1 December 2026")
        proposal = redated(MAIN, b"2 December 2026")
        self.assertEqual(gate.decide(MAIN, proposal, branch, 577, has_open_pr=True), "retire")

    def test_a_link_change_without_a_branch_proposes(self) -> None:
        self.assertEqual(gate.decide(MAIN, relinked(MAIN), None, None), "propose")

    def test_a_current_branch_with_the_same_links_needs_nothing(self) -> None:
        branch = redated(relinked(MAIN), b"1 December 2026")
        proposal = redated(relinked(MAIN), b"2 December 2026")
        self.assertEqual(gate.decide(MAIN, proposal, branch, 0, has_open_pr=True), "current")

    def test_a_branch_behind_main_is_recreated(self) -> None:
        self.assertEqual(gate.decide(MAIN, relinked(MAIN), relinked(MAIN), 1, has_open_pr=True), "recreate")

    def test_a_branch_with_other_links_is_recreated(self) -> None:
        self.assertEqual(gate.decide(MAIN, relinked(MAIN), MAIN, 0, has_open_pr=True), "recreate")

    def test_another_file_change_is_never_reported_current(self) -> None:
        self.assertEqual(
            gate.decide(MAIN, MAIN, MAIN, 0, other_files_change=True, has_open_pr=True),
            "recreate")

    def test_an_existing_branch_needs_its_distance_from_main(self) -> None:
        with self.assertRaises(ValueError):
            gate.decide(MAIN, relinked(MAIN), MAIN, None, has_open_pr=True)
        with self.assertRaises(ValueError):
            gate.decide(MAIN, relinked(MAIN), MAIN, 0)

    def test_a_current_branch_without_an_open_managed_pr_is_recreated(self) -> None:
        # The tooling commits before it opens the PR; a failed PR creation, or
        # a PR closed without deleting the branch, must not idle the updater.
        branch = redated(relinked(MAIN), b"1 December 2026")
        proposal = redated(relinked(MAIN), b"2 December 2026")
        self.assertEqual(
            gate.decide(MAIN, proposal, branch, 0, has_open_pr=False), "recreate")

    def test_retiring_needs_no_open_pr(self) -> None:
        branch = redated(MAIN, b"1 December 2026")
        self.assertEqual(gate.decide(MAIN, MAIN, branch, 0, has_open_pr=False), "retire")


def job_steps(workflow: str, job: str) -> str:
    body = (WORKFLOWS / workflow).read_text()
    start = body.index(f"\n  {job}:\n") + 1
    nxt = re.search(r"\n  [a-zA-Z0-9_-]+:\n", body[start + 1:])
    return body[start:] if nxt is None else body[start:start + 1 + nxt.start()]


def step(block: str, name: str) -> str:
    start = block.index(f"- name: {name}")
    nxt = block.find("\n      - ", start)
    return block[start:] if nxt < 0 else block[start:nxt]


class UpdaterWorkflow(unittest.TestCase):
    def test_the_gate_runs_before_the_tooling_and_decides_whether_it_runs(self) -> None:
        propose = job_steps("update-release-links.yml", "propose")
        gate_at = propose.index("- name: Decide whether there is anything to propose")
        retire_at = propose.index("- name: Retire the stale proposal")
        tooling_at = propose.index("- name: Propose update PR")
        self.assertLess(gate_at, retire_at)
        self.assertLess(retire_at, tooling_at)
        self.assertIn(
            "if: steps.gate.outputs.action == 'propose' || "
            "steps.gate.outputs.action == 'recreate'",
            step(propose, "Propose update PR"))
        self.assertIn(
            "if: steps.gate.outputs.action == 'retire' || "
            "steps.gate.outputs.action == 'recreate'",
            step(propose, "Retire the stale proposal"))

    def test_retiring_refuses_a_branch_with_another_actor(self) -> None:
        retire = step(job_steps("update-release-links.yml", "propose"),
                      "Retire the stale proposal")
        self.assertIn('!= "github-actions[bot]"', retire)
        self.assertIn("exit 1", retire)
        # Retire by deleting the ref; never rewrite the branch.
        self.assertIn("-X DELETE", retire)
        self.assertNotIn("--force", retire)
        self.assertNotIn("push", retire)

    def test_only_managed_prs_count_and_are_closed(self) -> None:
        propose = job_steps("update-release-links.yml", "propose")
        for name in ("Decide whether there is anything to propose", "Retire the stale proposal"):
            block = step(propose, name)
            self.assertIn('index("release-updater")', block)
            self.assertIn("<!-- release-updater:managed -->", block)
            self.assertIn('--base "$base"', block)
        self.assertIn('--open-pr "$open_pr"',
                      step(propose, "Decide whether there is anything to propose"))

    def test_the_updater_runs_daily_and_on_release(self) -> None:
        body = (WORKFLOWS / "update-release-links.yml").read_text()
        self.assertIn('- cron: "23 3 * * *"', body)
        self.assertIn("types: [published]", body)

    def test_r2_health_runs_every_six_hours(self) -> None:
        body = (WORKFLOWS / "r2-manifest-health.yml").read_text()
        self.assertIn('- cron: "7 */6 * * *"', body)


class CiConcurrency(unittest.TestCase):
    def test_only_pull_request_runs_are_cancelled_and_main_runs_never_share_a_group(self) -> None:
        body = (WORKFLOWS / "ci.yml").read_text()
        block = body[body.index("\nconcurrency:\n"):body.index("\njobs:\n")]
        self.assertIn("github.event.pull_request.number", block)
        self.assertIn("github.run_id", block)
        self.assertIn("cancel-in-progress: ${{ github.event_name == 'pull_request' }}", block)


if __name__ == "__main__":
    unittest.main()
