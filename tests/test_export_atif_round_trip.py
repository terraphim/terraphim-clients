"""Read the released CLI's redacted ATIF in the pinned TracePress adapter."""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
FIXTURE = (
    ROOT / "crates/terraphim_sessions/tests/fixtures/sessions/claude-code-write-edit.jsonl"
)

os.environ["TRACEPRESS_TELEMETRY"] = "0"
os.environ["DO_NOT_TRACK"] = "1"
os.environ["LITELLM_LOCAL_MODEL_COST_MAP"] = "True"

import tracepress as tp


class ExportAtifRoundTrip(unittest.TestCase):
    def test_export_atif_round_trip(self):
        agent = Path(os.environ["TERRAPHIM_AGENT_BIN"]).resolve(strict=True)
        with tempfile.TemporaryDirectory() as directory:
            repo = Path(directory)
            home = repo / "home"
            home.mkdir()
            env = {
                **os.environ,
                "HOME": str(home),
                "XDG_CONFIG_HOME": str(home),
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_CONFIG_GLOBAL": os.devnull,
                "TERRAPHIM_SKIP_UPDATE_CHECK": "1",
            }
            subprocess.run(["git", "init", "-q"], cwd=repo, env=env, check=True)
            trajectory = repo / "trajectory.json"
            with trajectory.open("wb") as output:
                subprocess.run(
                    [
                        str(agent), "thread", "export",
                        "4308dea4-024a-4e5a-874b-1e95a8761906",
                        "--source", "claude-code", "--path", str(FIXTURE),
                        "--format", "atif",
                    ],
                    cwd=repo,
                    env=env,
                    stdout=output,
                    check=True,
                )

            encoded = json.loads(trajectory.read_text(encoding="utf-8"))
            frame = tp.read.atif(str(trajectory)).steps.to_pandas()
            self.assertEqual(len(frame), 4)
            self.assertEqual(len(frame), len(encoded["steps"]))
            self.assertEqual(list(frame["source"]), ["user", "agent", "agent", "agent"])
            calls = [call for step_calls in frame["tool_calls"] for call in step_calls]
            tool_ids = [call["id"] for call in calls]
            self.assertTrue(all(call["result"] for call in calls))
            self.assertEqual(tool_ids, [
                "toolu_01RUbEaWZH8Sr8V8SnNh7nw1",
                "toolu_0167y1Jt8uCEVAPvD5zx4iNV",
            ])
            print(f"TracePress read {len(frame)} steps, dropped 0")

            # A valid JSON document with the wrong ID field loses those IDs
            # in TracePress, so row count alone cannot establish compatibility.
            for step in encoded["steps"]:
                for call in step.get("tool_calls", []):
                    call["id"] = call.pop("tool_call_id")
            trajectory.write_text(json.dumps(encoded), encoding="utf-8")
            invalid = tp.read.atif(str(trajectory)).steps.to_pandas()
            self.assertEqual(len(invalid), len(frame))
            self.assertEqual(
                [call["id"] for calls in invalid["tool_calls"] for call in calls],
                [None, None],
            )


if __name__ == "__main__":
    unittest.main()
