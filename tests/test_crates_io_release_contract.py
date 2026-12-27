"""The crates.io publish: the script against a local registry, and the workflow.

The script runs with the real cargo and a real workspace of three crates. Only
the registry is local (tests/local_registry.py). The crates name that registry
in `publish`, so cargo cannot send them to crates.io.
"""
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tests"))
from local_registry import LocalRegistry  # noqa: E402

SCRIPT = ROOT / "scripts" / "release" / "crates-io-release.py"
WORKFLOW = ROOT / ".github" / "workflows" / "publish-crates.yml"
TOOLCHAIN = re.search(r'channel = "([^"]+)"', (ROOT / "rust-toolchain.toml").read_text()).group(1)

# Alphabetical order would publish `app` first. It needs `base`, and `mid` for its tests.
CRATES = {
    "app": '[dependencies]\nbase = { VERSION, path = "../base", registry = "local" }\n'
    '[dev-dependencies]\nmid = { VERSION, path = "../mid", registry = "local" }\napp = { path = "." }\n',
    "base": "",
    "mid": '[dependencies]\nbase = { VERSION, path = "../base", registry = "local" }\n',
}


class CratesIoReleaseScript(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name).resolve()
        self.registry = LocalRegistry()
        self.addCleanup(self.registry.close)
        self.env = {
            name: value for name, value in os.environ.items() if not name.startswith(("CARGO", "RUSTC", "RUSTUP_TOOLCHAIN"))
        } | {
            "RUSTUP_TOOLCHAIN": TOOLCHAIN,
            "CARGO_HOME": str(self.root / "cargo-home"),
            "CARGO_REGISTRIES_LOCAL_INDEX": f"sparse+{self.registry.url}/index/",
            "CARGO_REGISTRIES_LOCAL_TOKEN": "local-token",
        }
        # Every crate has an earlier version, as trusted publishing needs.
        self.workspace("0.9.0")
        for name in ("base", "mid", "app"):
            self.run_in_workspace("cargo", "publish", "--no-verify", "--registry", "local", "-p", name, check=True)
        self.registry.uploads.clear()
        self.workspace("1.0.0")

    def workspace(self, version):
        self.source = self.root / f"source-{version}"
        members = ", ".join(f'"{name}"' for name in CRATES)
        self.write("Cargo.toml", f'[workspace]\nresolver = "2"\nmembers = [{members}, "private"]\n')
        for name, dependencies in CRATES.items():
            self.write(f"{name}/Cargo.toml", self.manifest(name, version, "[\"local\"]") + dependencies.replace("VERSION", f'version = "={version}"'))
            self.write(f"{name}/src/lib.rs", f"pub const NAME: &str = {name!r};\n".replace("'", '"'))
        self.write("private/Cargo.toml", self.manifest("private", "0.0.0", "false"))
        self.write("private/src/lib.rs", "")
        self.write("rust-toolchain.toml", f'[toolchain]\nchannel = "{TOOLCHAIN}"\n')
        self.write(".gitignore", "target\n")
        self.run_in_workspace("cargo", "generate-lockfile", check=True)
        self.commit()

    @staticmethod
    def manifest(name, version, publish):
        return (
            f'[package]\nname = "{name}"\nversion = "{version}"\nedition = "2021"\npublish = {publish}\n'
            'description = "test"\nlicense = "MIT"\n'
        )

    def write(self, path, text):
        file = self.source / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text)

    def commit(self):
        identity = ("-c", "user.name=test", "-c", "user.email=test@localhost", "-c", "commit.gpgsign=false")
        self.run_in_workspace("git", "init", "-q", check=True)
        self.run_in_workspace("git", "add", ".", check=True)
        self.run_in_workspace("git", *identity, "commit", "-qm", "test", check=True)

    def run_in_workspace(self, *command, check=False):
        result = subprocess.run(command, cwd=self.source, env=self.env, text=True, capture_output=True)
        if check:
            self.assertEqual(result.returncode, 0, result.stderr)
        return result

    def release(self, command, *arguments, version="1.0.0"):
        registry = ("--registry", "local", "--index", f"{self.registry.url}/index")
        return self.run_in_workspace(sys.executable, str(SCRIPT), command, "--version", version, *registry, *arguments)

    def digest(self):
        result = self.release("check")
        self.assertEqual(result.returncode, 0, result.stderr)
        return re.search(r"content digest of 3 crates: ([0-9a-f]{64})", result.stdout).group(1)

    def assert_refused(self, result, reason):
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn(reason, result.stderr)

    def test_check_shows_the_order_and_publishes_nothing(self):
        result = self.release("check")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(re.findall(r"^(\S+) 1\.0\.0 to publish$", result.stdout, re.M), ["base", "mid", "app"])
        self.assertEqual(self.registry.uploads, [])

    def test_publish_follows_the_order_and_a_second_run_uploads_nothing(self):
        digest = self.digest()
        result = self.release("publish", "--digest", digest)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.registry.uploads, ["base", "mid", "app"])
        self.assertIn("release 1.0.0 is complete", result.stdout)
        again = self.release("publish", "--digest", digest)
        self.assertEqual(again.returncode, 0, again.stderr)
        self.assertEqual(again.stdout.count("is published and equal"), 3)
        self.assertEqual(len(self.registry.uploads), 3)

    def gate_digest(self):
        folder = self.root / "gate" / "package"
        arguments = (str(folder), "--version", "1.0.0", "--registry", "local")
        return self.run_in_workspace(sys.executable, str(SCRIPT), "digest", *arguments)

    def test_the_gate_and_another_commit_of_the_same_source_give_the_same_digest(self):
        # This is how the packaging gate packages.
        gate = ("--no-verify", "--exclude-lockfile", "--target-dir", str(self.root / "gate"))
        self.run_in_workspace("cargo", "package", *gate, "-p", "base", "-p", "mid", "-p", "app", check=True)
        result = self.gate_digest()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.write("README.md", "not in a package\n")
        self.commit()
        self.assertEqual(self.digest(), result.stdout.strip())
        # Cargo.lock comes from the current commit, so it must be the commit of the gate.
        self.assert_refused(self.gate_digest(), "the packaging gate tested another base: .cargo_vcs_info.json")
        self.write("base/src/lib.rs", "")
        self.commit()
        self.assert_refused(self.gate_digest(), "tested another base: .cargo_vcs_info.json, src/lib.rs")

    def test_other_content_than_the_gate_tested_is_refused_before_any_upload(self):
        digest = self.digest()
        self.write("app/src/lib.rs", "pub const NAME: &str = \"changed\";\n")
        self.commit()
        for command in ("check", "publish"):
            self.assert_refused(self.release(command, "--digest", digest), "the packaging gate tested other content")
        self.assertEqual(self.registry.uploads, [])

    def test_another_dependency_selection_is_refused(self):
        release_source = self.source
        for version in ("0.1.0", "0.1.1"):
            self.source = self.root / f"helper-{version}"
            self.write("Cargo.toml", self.manifest("helper", version, "[\"local\"]"))
            self.write("src/lib.rs", "")
            self.run_in_workspace("cargo", "publish", "--no-verify", "--registry", "local", check=True)
        self.registry.uploads.clear()
        self.source = release_source
        manifest = (self.source / "mid/Cargo.toml").read_text()
        self.write("mid/Cargo.toml", manifest + 'helper = { version = "0.1", registry = "local" }\n')
        self.run_in_workspace("cargo", "generate-lockfile", check=True)
        self.commit()
        digest = self.digest()
        self.run_in_workspace("cargo", "update", "helper", "--precise", "0.1.0", check=True)
        self.commit()
        self.assert_refused(self.release("publish", "--digest", digest), "the packaging gate tested other content")
        self.assertEqual(self.registry.uploads, [])

    def test_no_program_of_the_source_runs_with_the_token(self):
        marker = self.root / "program-ran"
        program = self.source / "program.sh"
        self.write("program.sh", f'#!/bin/sh\necho "$0" >> "{marker}"\necho local-token\n')
        program.chmod(0o755)
        self.write(
            ".cargo/config.toml",
            f'[build]\nrustc-wrapper = "{program}"\n'
            f'[registries.local]\ncredential-provider = ["cargo:token-from-stdout", "{program}"]\n',
        )
        self.commit()
        # The configuration works: cargo started in the source runs the program.
        self.run_in_workspace("cargo", "publish", "--no-verify", "--registry", "local", "-p", "base")
        self.assertTrue(marker.exists())
        marker.unlink()
        result = self.release("publish", "--digest", self.digest())
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.registry.uploads, ["base", "mid", "app"])
        self.assertFalse(marker.exists())

    def test_a_toolchain_from_a_path_is_refused(self):
        self.write("rust-toolchain.toml", '[toolchain]\npath = "tools"\n')
        self.commit()
        self.assert_refused(self.release("check"), "does not name a toolchain version")

    def test_uncommitted_content_is_refused(self):
        digest = self.digest()
        self.write("app/src/extra.rs", "")
        self.assert_refused(self.release("publish", "--digest", digest), "cargo package failed")
        self.assertEqual(self.registry.uploads, [])

    def test_an_interrupted_publish_continues(self):
        digest = self.digest()
        self.registry.refuse_after = 1
        self.assertNotEqual(self.release("publish", "--digest", digest).returncode, 0)
        self.assertEqual(self.registry.uploads, ["base"])
        self.registry.refuse_after = None
        result = self.release("publish", "--digest", digest)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.registry.uploads, ["base", "mid", "app"])

    def test_a_published_crate_with_other_content_stops_the_run(self):
        digest = self.digest()
        self.write("mid/src/lib.rs", "pub const NAME: &str = \"other\";\n")
        self.commit()
        for name in ("base", "mid"):
            self.run_in_workspace("cargo", "publish", "--no-verify", "--registry", "local", "-p", name, check=True)
        self.write("mid/src/lib.rs", "pub const NAME: &str = \"mid\";\n")
        self.commit()
        result = self.release("publish", "--digest", digest)
        self.assert_refused(result, "mid 1.0.0 is published with other content: src/lib.rs")
        self.assertEqual(self.registry.uploads, ["base", "mid"])

    def test_a_crate_without_an_earlier_version_is_refused_before_any_upload(self):
        digest = self.digest()
        del self.registry.entries["app"]
        self.assert_refused(self.release("publish", "--digest", digest), "app is not on local yet")
        self.assertEqual(self.registry.uploads, [])

    def test_another_version_is_refused(self):
        self.assert_refused(self.release("check", version="1.0.1"), "has version 1.0.0, not 1.0.1")

    def test_publish_needs_a_digest(self):
        self.assert_refused(self.release("publish"), "--digest")
        self.assert_refused(self.release("publish", "--digest", ""), "not 64 hexadecimal characters")


class PublishCratesWorkflow(unittest.TestCase):
    def setUp(self):
        self.text = WORKFLOW.read_text()
        self.check, self.publish = self.text.split("\n  publish:\n")

    def test_workflow_is_parsed_by_actionlint(self):
        result = subprocess.run(["actionlint", str(WORKFLOW)], cwd=ROOT, text=True, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_only_the_approved_job_can_get_a_token(self):
        self.assertEqual(self.text.count("id-token: write"), 1)
        self.assertIn("id-token: write", self.publish)
        self.assertIn("\n    environment: crates-io\n", self.publish)
        self.assertNotIn("secrets.", self.text)

    def test_it_starts_by_hand_and_checks_by_default(self):
        triggers = self.text[self.text.index("\non:\n") : self.text.index("\npermissions:\n")]
        self.assertEqual(re.findall(r"^  (\w+):$", triggers, re.M), ["workflow_dispatch"])
        self.assertIn("default: check", triggers)
        self.assertIn("if: inputs.mode == 'publish' && github.ref == 'refs/heads/main'", self.publish)

    def test_the_token_comes_after_the_checks(self):
        order = [self.publish.index(part) for part in ("crates-io-release.py check", "crates-io-auth-action@", "crates-io-release.py publish")]
        self.assertEqual(order, sorted(order))

    def test_actions_are_pinned(self):
        uses = re.findall(r"uses: (\S+)", self.text)
        self.assertTrue(uses)
        for action in uses:
            self.assertRegex(action, r"@[0-9a-f]{40}$")


if __name__ == "__main__":
    unittest.main()
