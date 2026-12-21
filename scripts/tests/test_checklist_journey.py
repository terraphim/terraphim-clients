"""Regression tests for checklist binary selection with real Cargo artefacts."""

import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "checklist-journey.py"
SPEC = importlib.util.spec_from_file_location("checklist_journey", SCRIPT)
journey = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(journey)


class ChecklistJourneyTests(unittest.TestCase):
    def setUp(self):
        target = ROOT / "target"
        target.mkdir(exist_ok=True)
        temporary = tempfile.TemporaryDirectory(dir=target)
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.bin_dir = self.root / "bin"
        self.bin_dir.mkdir()
        self.env = {key: value for key, value in os.environ.items()
                    if key not in {"TERRAPHIM_AGENT_BIN", "TERRAPHIM_GREP_BIN",
                                   "CHECKLIST_ALLOW_INSTALLED", "CARGO_BUILD_TARGET",
                                   "CARGO_TARGET_DIR"}}
        self.env.update(CARGO_TARGET_DIR=str(self.root / "cargo output"),
                        TERRAPHIM_KG_DIR=str(self.root / "absent-kg"))
        (self.root / "src").mkdir()
        (self.root / "src" / "main.rs").write_text('fn main() { println!("fixture"); }\n')
        (self.root / "Cargo.toml").write_text(
            '[package]\nname = "fixture"\nversion = "0.1.0"\nedition = "2021"\n'
            '[[bin]]\nname = "terraphim-agent"\npath = "src/main.rs"\n[workspace]\n'
        )

    def resolve(self, crate="terraphim_agent", clean_target=None):
        code = """
import runpy
import sys
from pathlib import Path

gate = runpy.run_path(sys.argv[1])
resolve = gate["resolve_binary"]
resolve.__globals__["ROOT"] = Path.cwd()
clean_target = Path(sys.argv[3]) if len(sys.argv) > 3 else None
try:
    print(*resolve("TERRAPHIM_AGENT_BIN", sys.argv[2], "terraphim-agent", clean_target))
except gate["BinaryResolutionError"] as error:
    sys.exit(str(error))
"""
        command = [sys.executable, "-c", code, SCRIPT, crate]
        if clean_target:
            command.append(clean_target)
        return subprocess.run(command, cwd=self.root,
                              env=self.env, capture_output=True, text=True)

    def test_installed_binary_requires_opt_in(self):
        installed = self.bin_dir / "terraphim-agent"
        installed.symlink_to(shutil.which("true"))
        self.env["PATH"] = f"{self.bin_dir}{os.pathsep}{self.env['PATH']}"
        refused = self.resolve()
        self.assertEqual(refused.returncode, 1, refused.stderr)
        self.assertIn("cargo build -p terraphim_agent --bin terraphim-agent", refused.stderr)
        self.env["CHECKLIST_ALLOW_INSTALLED"] = "1"
        allowed = self.resolve()
        self.assertEqual(allowed.returncode, 0, allowed.stderr)
        self.assertIn(f"{installed} installed via PATH", allowed.stdout)

    def prepare_wrapper(self):
        agent, _ = journey.resolve_binary("TERRAPHIM_AGENT_BIN", "terraphim_agent",
                                          "terraphim-agent")
        override = self.root / "explicit agent"
        override.symlink_to(agent)
        manifest = self.root / "Cargo.toml"
        manifest.write_text(manifest.read_text().replace('name = "fixture"', 'name = "terraphim_agent"'))
        graph = self.root / "kg"
        graph.mkdir()
        (graph / "checklist.md").write_text("# Checklist\n")
        decoy = self.root / "target" / "debug" / "terraphim-agent"
        decoy.parent.mkdir(parents=True)
        decoy.symlink_to(shutil.which("false"))

        (self.root / "scripts").mkdir()
        for name in ("checklist-journey.py", "checklist-journey.sh"):
            # Copy so the harness derives ROOT from the temporary workspace.
            shutil.copy(ROOT / "scripts" / name, self.root / "scripts")
        for name in ("crates", "tests", "docs"):
            (self.root / name).symlink_to(ROOT / name, target_is_directory=True)
        self.env.update(TERRAPHIM_AGENT_BIN=str(override),
                        TERRAPHIM_KG_DIR=str(graph),
                        CHECKLIST_REPORT=str(self.root / "report.json"))
        return override

    def run_wrapper(self, *options):
        return subprocess.run(["bash", "scripts/checklist-journey.sh", "--no-bench", *options],
                              cwd=self.root, env=self.env, capture_output=True, text=True)

    def test_wrapper_uses_override_before_cargo_and_honours_no_live_with_graph(self):
        override = self.prepare_wrapper()
        self.env["TERRAPHIM_GREP_BIN"] = str(self.root / "missing-grep")
        run = self.run_wrapper("--no-live")
        self.assertEqual(run.returncode, 0, run.stderr + run.stdout)
        self.assertIn(f"agent binary: {override} (explicit override", run.stderr)
        report = json.loads(run.stdout)
        self.assertEqual(report["failures"], 0)
        self.assertTrue(any(check["name"] == "--json emits parseable JSON" and check["passed"]
                            for check in report["checks"]))
        self.assertFalse(report["live_kg"])
        self.assertTrue(any(check["name"] == "live assertions" and check["skipped"]
                            for check in report["checks"]))

    def test_live_grep_resolution_failure_preserves_report(self):
        self.prepare_wrapper()
        run = self.run_wrapper()
        self.assertEqual(run.returncode, 1, run.stderr + run.stdout)
        report = json.loads(Path(self.env["CHECKLIST_REPORT"]).read_text())
        self.assertEqual(report, json.loads(run.stdout))
        self.assertTrue(report["live_kg"])
        self.assertTrue(any(check["name"] == "--json emits parseable JSON" and check["passed"]
                            for check in report["checks"]))
        failure = report["checks"][-1]
        self.assertEqual(failure["name"], "resolve terraphim-grep")
        self.assertFalse(failure["passed"])
        self.assertIn("Cargo could not resolve package terraphim_grep", failure["detail"])

    def test_cargo_fresh_artefact_survives_newer_test_file(self):
        host = next(line.removeprefix("host: ") for line in
                    subprocess.check_output(["rustc", "-vV"], text=True).splitlines()
                    if line.startswith("host: "))
        self.env["CARGO_BUILD_TARGET"] = host
        first = self.resolve("fixture")
        self.assertEqual(first.returncode, 0, first.stderr)
        path, _, freshness = first.stdout.strip().rpartition(" Cargo ")
        self.assertIn(freshness, ("fresh", "rebuilt"), first.stdout)
        executable = Path(path)
        target = Path(self.env["CARGO_TARGET_DIR"]).resolve()
        self.assertTrue(executable.resolve().is_relative_to(target / host), executable)
        original_mtime = executable.stat().st_mtime_ns
        tests = self.root / "tests"
        tests.mkdir()
        test_file = tests / "transaction_lock.rs"
        test_file.write_text("#[test]\nfn transaction_lock() {}\n")
        newer = original_mtime + 1_000_000_000
        os.utime(test_file, ns=(newer, newer))

        second = self.resolve("fixture")
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertEqual(second.stdout.strip(), f"{executable} Cargo fresh")
        self.assertEqual(executable.stat().st_mtime_ns, original_mtime)
        self.assertGreater(test_file.stat().st_mtime_ns, original_mtime)

    def test_clean_target_builds_source_with_older_timestamp(self):
        first = self.resolve("fixture")
        self.assertEqual(first.returncode, 0, first.stderr)
        old_binary = Path(first.stdout.strip().rpartition(" Cargo ")[0])
        source = self.root / "src" / "main.rs"
        source.write_text('fn main() { println!("current checkout"); }\n')
        older = old_binary.stat().st_mtime_ns - 10_000_000_000
        os.utime(source, ns=(older, older))

        clean_target = self.root / "clean output"
        clean_target.mkdir()
        rebuilt = self.resolve("fixture", clean_target)
        self.assertEqual(rebuilt.returncode, 0, rebuilt.stderr)
        path, _, freshness = rebuilt.stdout.strip().rpartition(" Cargo ")
        self.assertEqual(freshness, "rebuilt")
        self.assertTrue(Path(path).resolve().is_relative_to(clean_target), path)
        self.assertEqual(subprocess.check_output([path], text=True).strip(), "current checkout")

    def test_invalid_overrides_have_clear_errors(self):
        override = self.root / "override"
        self.env["TERRAPHIM_AGENT_BIN"] = str(override)
        for exists in (False, True):
            with self.subTest(exists=exists):
                if exists:
                    override.touch()
                    override.chmod(0o600)
                refused = self.resolve("fixture")
                self.assertEqual(refused.returncode, 1, refused.stderr)
                self.assertIn(f"TERRAPHIM_AGENT_BIN={override} is missing or not executable",
                              refused.stderr)
                self.assertNotIn("Traceback", refused.stderr)

    def test_failed_build_cannot_fall_back(self):
        (self.root / "src" / "main.rs").write_text("compile_error!(\"broken fixture\");\n")
        (self.bin_dir / "terraphim-agent").symlink_to(shutil.which("true"))
        self.env["PATH"] = f"{self.bin_dir}{os.pathsep}{self.env['PATH']}"
        self.env["CHECKLIST_ALLOW_INSTALLED"] = "1"
        refused = self.resolve("fixture")
        self.assertEqual(refused.returncode, 1, refused.stderr)
        self.assertIn("broken fixture", refused.stderr)
        self.assertIn("Cargo build failed", refused.stderr)

    def test_pinned_toolchain_reads_the_repository_pin(self):
        fixture = self.root / "rust-toolchain.toml"
        fixture.write_text('[toolchain]\nchannel = "1.83.0"  # pinned\ncomponents = ["rustfmt"]\n')
        self.assertEqual(journey.pinned_toolchain(fixture), "1.83.0")
        without = self.root / "absent.toml"
        self.assertIsNone(journey.pinned_toolchain(without))

    def test_gate_builds_with_the_pinned_toolchain(self):
        channel = journey.pinned_toolchain()
        self.assertIsNotNone(channel, "the repository pins no toolchain")
        cargo = journey.resolve_cargo()
        if shutil.which("rustup"):
            self.assertIn(channel, cargo,
                          f"the gate would not build with the pinned toolchain: {cargo}")
        else:
            self.assertEqual(cargo, "cargo")

    def test_clean_target_isolates_the_build_script_directory(self):
        """The runner sets CARGO_BUILD_BUILD_DIR for every step.

        That directory survives a toolchain change: cargo keeps dependency
        metadata there compiled by the previous rustc and does not rebuild
        it, so a build that reuses it fails with E0514 on a stale rmeta. The
        gate must point it inside its own clean directory.
        """
        (self.root / "build.rs").write_text(
            'fn main() { println!("cargo:rerun-if-changed=build.rs"); }\n')
        shared = self.root / "shared build"
        self.env["CARGO_BUILD_BUILD_DIR"] = str(shared)
        clean = self.root / "clean target"
        clean.mkdir()
        result = self.resolve("fixture", clean_target=clean)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue((clean / "build").is_dir(),
                        "the build-script directory was not isolated into the clean target")
        self.assertFalse(shared.exists(),
                         "the shared build-script directory was reused")


if __name__ == "__main__":
    unittest.main()
