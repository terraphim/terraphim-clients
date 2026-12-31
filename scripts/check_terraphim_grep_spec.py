#!/usr/bin/env python3
"""Check docs/specs/terraphim-grep-3.1.3.md against the repository.

Fails on: a requirement defined twice; a requirement missing from, repeated in
or unknown to the traceability table; a named source file, symbol, test
function, fixture or probe that does not exist; a status that does not match
its evidence; and unfinished-work markers.
"""

import re
import sys
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CRATE = ROOT / "crates" / "terraphim_grep"
SPEC = ROOT / "docs" / "specs" / "terraphim-grep-3.1.3.md"
PROBES = ROOT / "scripts" / "probe_terraphim_grep_spec.py"

ID = r"GREP-3\.1\.3-[A-Z]+-\d{3}"
DEFINITION = re.compile(rf"^- \*\*({ID})\*\*", re.MULTILINE)
ROW = re.compile(rf"^\| ({ID}) \| [^|]+ \| `([^`]+)` \| ([^|]+) \| (\w+) \|$", re.MULTILINE)
PATH = re.compile(r"`((?:src|tests|scripts)/[A-Za-z0-9_./-]+\.(?:rs|py|json))")
UNFINISHED = re.compile(r"\b(TO" r"DO|TB" r"D|FIX" r"ME|XX" r"X)\b")


def exists(relative):
    base = ROOT if relative.startswith("scripts/") else CRATE
    return (base / relative).is_file()


def has_function(relative, name):
    text = (CRATE / relative).read_text(encoding="utf-8")
    return re.search(rf"\bfn {re.escape(name)}\b", text) is not None


def main():
    spec = SPEC.read_text(encoding="utf-8")
    probes = set(re.findall(r"^@probe\ndef (\w+)", PROBES.read_text(encoding="utf-8"), re.MULTILINE))
    errors = []

    defined = Counter(DEFINITION.findall(spec))
    rows = ROW.findall(spec)
    traced = Counter(row[0] for row in rows)
    errors += [f"defined more than once: {i}" for i, n in defined.items() if n > 1]
    errors += [f"traced more than once: {i}" for i, n in traced.items() if n > 1]
    errors += [f"not in the traceability table: {i}" for i in sorted(set(defined) - set(traced))]
    errors += [f"traced but not defined: {i}" for i in sorted(set(traced) - set(defined))]

    for ident, source, evidence_cell, status in rows:
        path, _, symbol = source.partition("::")
        if path.startswith("src/"):
            if not exists(path):
                errors.append(f"{ident}: no source file {path}")
            elif symbol:
                name = symbol.split("::")[-1]
                text = (CRATE / path).read_text(encoding="utf-8")
                if not re.search(rf"\b(fn|struct|enum) {name}\b", text):
                    errors.append(f"{ident}: no symbol {symbol} in {path}")
        elif not path.startswith("terraphim_"):
            errors.append(f"{ident}: unrecognised source {source}")

        evidence_tokens = re.findall(r"`([^`]+)`", evidence_cell)
        if not evidence_tokens:
            errors.append(f"{ident}: no evidence token in {evidence_cell!r}")
            continue
        has_test = False
        has_probe = False
        for evidence in evidence_tokens:
            if evidence == "inspection":
                continue
            if evidence.startswith("probe:"):
                has_probe = True
                if evidence.removeprefix("probe:") not in probes:
                    errors.append(f"{ident}: no {evidence}")
            else:
                has_test = True
                test_path, _, test = evidence.partition("::")
                if not exists(test_path):
                    errors.append(f"{ident}: no test file {test_path}")
                elif not test or not has_function(test_path, test):
                    errors.append(f"{ident}: no test {evidence}")
        expected = "Tested" if has_test else ("Probed" if has_probe else "Inspected")
        if status != expected:
            errors.append(f"{ident}: status {status}, evidence means {expected}")

    errors += [f"named file does not exist: {p}" for p in sorted(set(PATH.findall(spec))) if not exists(p)]
    for number, line in enumerate(spec.splitlines(), 1):
        if UNFINISHED.search(line):
            errors.append(f"unfinished-work marker on line {number}")

    for error in errors:
        print(f"ERROR: {error}")
    statuses = Counter(row[3] for row in rows)
    print(
        f"{len(spec.splitlines())} lines, {len(defined)} requirements, {len(rows)} traceability rows "
        f"({', '.join(f'{k} {v}' for k, v in sorted(statuses.items()))}), {len(errors)} errors"
    )
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
