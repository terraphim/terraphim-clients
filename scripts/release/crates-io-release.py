#!/usr/bin/env python3
"""Publish one release of this workspace to crates.io, and only the tested bytes.

    crates-io-release.py digest DIR --version V
        Package the workspace in the current folder, compare it with the packages
        in DIR that the packaging gate tested, and print the content digest. The
        digest is an input of publish-crates.yml.
    crates-io-release.py check --version V [--digest D]
        Package the workspace in the current folder, compare it with D, and say
        for every crate whether crates.io has it. Changes nothing.
    crates-io-release.py publish --version V --digest D
        The same checks for all crates, then publish what is missing in
        dependency order, and compare every published crate.

The packages of the gate have no Cargo.lock, because the gate tests the newest
allowed dependencies. `digest` therefore needs the same commit as the gate, and
takes Cargo.lock from there. CI and the release builds use that file with --locked.

The digest leaves out .cargo_vcs_info.json, because the gate runs on the Gitea
commit and the workflow on the GitHub commit of the same source. For the same
reason it leaves out the checksums of the release's own crates in Cargo.lock.
Everything else in Cargo.lock counts.

cargo starts in an empty folder, not in the source. It would otherwise read
.cargo/config.toml of the source, which can name a program that gets the token.

A second run continues after an interruption: a crate that is already published
with equal content is skipped, and one with other content stops the run.
"""
import argparse
import hashlib
import json
import os
import pathlib
import re
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.error
import urllib.request

COMMIT_FILE = ".cargo_vcs_info.json"
INDEX_WAIT_SECONDS = 300


def stop(message):
    sys.exit(f"STOP: {message}")


def without_release_checksums(lock, names, version):
    names = "|".join(re.escape(name) for name in sorted(names))
    entry = rf'(\[\[package\]\]\nname = "(?:{names})"\nversion = "{re.escape(version)}"\nsource = "[^"]+"\n)checksum = "[0-9a-f]{{64}}"\n'
    return re.sub(entry.encode(), rb"\1", lock)


def read_crate(crate, name, version, names):
    """The checksum of every file in a .crate archive. `names` are all crates of the release."""
    prefix = f"{name}-{version}/"
    files = {}
    with tarfile.open(crate, "r:gz") as archive:
        for member in archive:
            path = member.name.removeprefix(prefix)
            if not member.isfile() or path == member.name or path in files:
                stop(f"{crate}: unexpected entry {member.name}")
            body = archive.extractfile(member).read()
            if path == "Cargo.lock":
                body = without_release_checksums(body, names, version)
            files[path] = hashlib.sha256(body).hexdigest()
    return files


def digest_of(packages):
    lines = [
        f"{name} {path} {packages[name][path]}"
        for name in sorted(packages) for path in sorted(packages[name]) if path != COMMIT_FILE
    ]
    return hashlib.sha256("\n".join(lines).encode()).hexdigest()


def differences(one, other, ignored):
    return sorted(path for path in one.keys() | other.keys() if path != ignored and one.get(path) != other.get(path))


def read_packages(folder, names, version):
    packages = {}
    for name in names:
        crate = pathlib.Path(folder, f"{name}-{version}.crate")
        if not crate.is_file():
            stop(f"no package {crate}")
        packages[name] = read_crate(crate, name, version, names)
    return packages


class Cargo:
    """cargo for the workspace in `source`, without the cargo configuration of that source."""

    def __init__(self, source, empty_folder):
        self.manifest, self.folder = str(source / "Cargo.toml"), empty_folder
        # rustup would also look in the source. There, `path` can name any program.
        toolchain = source / "rust-toolchain.toml"
        channel = re.search(r'^channel = "(\d+\.\d+\.\d+)"$', toolchain.read_text() if toolchain.is_file() else "", re.M)
        if not channel:
            stop(f"{toolchain} does not name a toolchain version")
        self.env = os.environ | {"RUSTUP_TOOLCHAIN": channel.group(1)}

    def __call__(self, command, *arguments, capture=False):
        result = subprocess.run(
            ["cargo", command, "--manifest-path", self.manifest, *arguments],
            cwd=self.folder, env=self.env, stdout=subprocess.PIPE if capture else None, text=True,
        )
        if result.returncode:
            stop(f"cargo {command} failed with exit code {result.returncode}")
        return result.stdout


def release_order(metadata, version, registry):
    """The crates that go to the registry, every crate after the ones it needs."""
    crates = {
        package["name"]: package
        for package in metadata["packages"]
        if package["publish"] is None or registry in package["publish"]
    }
    if not crates:
        stop(f"no crate of this workspace goes to {registry}")
    for name, package in crates.items():
        if package["version"] != version:
            stop(f"{name} has version {package['version']}, not {version}")
    # Cargo drops a path dependency without a version from the package.
    needs = {
        name: {d["name"] for d in package["dependencies"] if d.get("path") and d["req"] != "*"} - {name}
        for name, package in crates.items()
    }
    for name, wanted in needs.items():
        if wanted - crates.keys():
            stop(f"{name} needs {sorted(wanted - crates.keys())}, which do not go to {registry}")
    order = []
    while len(order) < len(crates):
        ready = sorted(name for name in crates if name not in order and needs[name] <= set(order))
        if not ready:
            stop(f"dependency cycle in {sorted(crates.keys() - set(order))}")
        order += ready
    return order


class Registry:
    def __init__(self, index):
        self.index = index.rstrip("/")
        self.download = json.loads(self.get(f"{self.index}/config.json"))["dl"]

    @staticmethod
    def get(url):
        """The body, or None for 404. Every other answer stops the run."""
        request = urllib.request.Request(url, headers={"User-Agent": "terraphim-release"})
        try:
            with urllib.request.urlopen(request, timeout=60) as response:
                return response.read()
        except urllib.error.HTTPError as error:
            if error.code == 404:
                return None
            stop(f"{url}: HTTP {error.code}")
        except urllib.error.URLError as error:
            stop(f"{url}: {error.reason}")

    def versions(self, name):
        key = name.lower()
        folder = {1: "1", 2: "2", 3: f"3/{key[0]}"}.get(len(key), f"{key[:2]}/{key[2:4]}")
        body = self.get(f"{self.index}/{folder}/{key}")
        entries = [json.loads(line) for line in (body or b"").splitlines() if line]
        return {entry["vers"]: entry for entry in entries}

    def require_equal(self, name, version, entry, packages, folder):
        """Compare the published crate with the package, file by file."""
        body = self.get(f"{self.download}/{name}/{version}/download")
        if body is None or hashlib.sha256(body).hexdigest() != entry["cksum"]:
            stop(f"{name} {version}: the download does not have the checksum of the index")
        crate = pathlib.Path(folder, f"{name}-{version}.published")
        crate.write_bytes(body)
        published = read_crate(crate, name, version, packages)
        crate.unlink()
        if files := differences(published, packages[name], COMMIT_FILE):
            stop(f"{name} {version} is published with other content: {', '.join(files)}")


def release(options, cargo):
    publish = options.command == "publish"
    metadata = json.loads(cargo("metadata", "--locked", "--no-deps", "--format-version", "1", capture=True))
    order = release_order(metadata, options.version, options.registry)
    folder = pathlib.Path(metadata["target_directory"], "package")
    # No build here: the gate has built every crate from its packaged bytes.
    selection = [argument for name in order for argument in ("-p", name)]
    cargo("package", "--locked", "--no-verify", *selection)
    packages = read_packages(folder, order, options.version)

    digest = digest_of(packages)
    if options.command == "digest":
        for name, tested in read_packages(options.folder, order, options.version).items():
            if files := differences(tested, packages[name], "Cargo.lock"):
                stop(f"the packaging gate tested another {name}: {', '.join(files)}")
        print(digest)
        return
    print(f"content digest of {len(order)} crates: {digest}")
    if options.digest and options.digest != digest:
        stop(f"the packaging gate tested other content: {options.digest}")
    if not options.digest:
        print("no digest given: nothing shows that the packaging gate tested this content")

    # Look at every crate before the first one is published.
    registry, missing = Registry(options.index), []
    for name in order:
        versions = registry.versions(name)
        if options.version in versions:
            registry.require_equal(name, options.version, versions[options.version], packages, folder)
            print(f"{name} {options.version} is published and equal")
            continue
        if not versions:
            stop(f"{name} is not on {options.registry} yet: an owner must publish its first version with a token")
        missing.append(name)
        print(f"{name} {options.version} to publish")
    if not publish:
        return

    for name in missing:
        cargo("publish", "--locked", "--no-verify", "--registry", options.registry, "-p", name)
        deadline = time.monotonic() + INDEX_WAIT_SECONDS
        while not (entry := registry.versions(name).get(options.version)):
            if time.monotonic() > deadline:
                stop(f"{name} {options.version} is not in the index after {INDEX_WAIT_SECONDS} seconds")
            time.sleep(5)
        registry.require_equal(name, options.version, entry, packages, folder)
        print(f"{name} {options.version} published, content equal", flush=True)
    print(f"release {options.version} is complete")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    digest = commands.add_parser("digest")
    digest.add_argument("folder")
    digest.add_argument("--version", required=True)
    digest.add_argument("--registry", default="crates-io")
    for name in ("check", "publish"):
        command = commands.add_parser(name)
        command.add_argument("--version", required=True)
        command.add_argument("--digest", default="", required=name == "publish")
        command.add_argument("--registry", default="crates-io")
        command.add_argument("--index", default="https://index.crates.io")
    options = parser.parse_args()
    if not re.fullmatch(r"\d+\.\d+\.\d+", options.version):
        stop(f"not a release version: {options.version!r}")
    if options.command != "digest" and not re.fullmatch(r"[0-9a-f]{64}" if options.command == "publish" else r"([0-9a-f]{64})?", options.digest):
        stop("the digest is not 64 hexadecimal characters")
    with tempfile.TemporaryDirectory() as empty_folder:
        release(options, Cargo(pathlib.Path.cwd(), empty_folder))


if __name__ == "__main__":
    main()
