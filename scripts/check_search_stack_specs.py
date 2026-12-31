#!/usr/bin/env python3
"""Validate the complete, version-pinned search specification set.

This is an integrity check, not a claim that every behaviour has been probed.
The product-specific test commands are linked from docs/specs/README.md and the
individual specifications.
"""

import argparse
import re
import sys
from collections import Counter, defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SPECS = ROOT / "docs" / "specs"

UNFINISHED = re.compile(r"\b(TO" r"DO|TB" r"D|FIX" r"ME|XX" r"X)\b")
PRODUCTS = (
    {
        "file": "terraphim-grep-3.1.3.md",
        "prefix": r"GREP-3\.1\.3",
        "version": "3.1.3",
        "min_lines": 700,
        "min_requirements": 115,
        "identity": "GREP-3.1.3",
        "title": "terraphim-grep 3.1.3",
    },
    {
        "file": "terraphim-grep-current-main.md",
        "prefix": r"GREP-3\.1\.3",
        "version": "3.1.3",
        "min_lines": 140,
        "min_requirements": 13,
        "identity": "GREP-3.1.3-RULE",
        "title": "terraphim-grep 3.1.3 current-main supplement",
    },
    {
        "file": "fff-search-0.11.0.md",
        "prefix": r"FFF-0\.11\.0",
        "version": "0.11.0",
        "min_lines": 500,
        "min_requirements": 60,
        "identity": "FFF-0.11.0",
        "title": "fff-search 0.11.0",
    },
    {
        "file": "ripgrep-16.0.0.md",
        "prefix": r"RG-16\.0\.0",
        "version": "16.0.0",
        "min_lines": 700,
        "min_requirements": 90,
        "identity": "RG-16.0.0",
        "title": "ripgrep 16.0.0",
        "catalogue_area": "OPT",
    },
)


def number_errors(product, text):
    """Return errors in structure, identity and normative numbering."""
    file = product["file"]
    prefix = product["prefix"]
    ident = rf"{prefix}-[A-Z]+-\d{{3}}"
    definitions = re.findall(rf"^- \*\*({ident})(?:\.)?\*\*", text, re.MULTILINE)
    catalogue = product.get("catalogue_area")
    if catalogue:
        definitions += re.findall(
            rf"^\| ({prefix}-{catalogue}-\d{{3}}) \|",
            text,
            re.MULTILINE,
        )
    references = re.findall(rf"\b({ident})\b", text)
    errors = []
    for ident_value, count in Counter(definitions).items():
        if count != 1:
            errors.append(f"{file}: defined {count} times: {ident_value}")
    defined_set = set(definitions)
    for ident_value, count in Counter(references).items():
        if ident_value not in defined_set:
            errors.append(f"{file}: referenced but not defined: {ident_value}")
    areas = defaultdict(list)
    for ident_value in definitions:
        match = re.search(r"-([A-Z]+)-(\d{3})$", ident_value)
        areas[match.group(1)].append(int(match.group(2)))
    for area, numbers in sorted(areas.items()):
        expected = list(range(1, len(numbers) + 1))
        if numbers != expected:
            errors.append(
                f"{file}: {area} numbering is not consecutive and ordered: "
                f"got {numbers}, want {expected}"
            )
    if len(definitions) < product["min_requirements"]:
        errors.append(
            f"{file}: only {len(definitions)} normative requirements, "
            f"minimum {product['min_requirements']}"
        )
    if len(text.splitlines()) < product["min_lines"]:
        errors.append(f"{file}: incomplete document ({len(text.splitlines())} lines)")
    if not text.startswith(f"# {product['title']}"):
        errors.append(f"{file}: first line does not name {product['title']}")
    if not re.search(rf"\bVersion\s*\|\s*{re.escape(product['version'])}", text):
        errors.append(f"{file}: missing pinned Version | {product['version']} metadata")
    lower = text.lower()
    for heading in ("scope", "non-goals", "validation", "traceability", "open questions"):
        if f"## " not in text or heading not in lower:
            errors.append(f"{file}: missing {heading} section")
    if text.count("```") % 2:
        errors.append(f"{file}: unmatched Markdown code fence")
    for number, line in enumerate(text.splitlines(), 1):
        if UNFINISHED.search(line):
            errors.append(f"{file}:{number}: unfinished-work marker")
    return errors, definitions


def fff_extension_errors(spec_text, source_root):
    """Compare the exact binary list with the packaged matches! expression."""
    source = source_root / "src" / "file_picker.rs"
    errors = []
    if not source.is_file():
        return [f"--fff-source lacks src/file_picker.rs: {source_root}"]
    text = source.read_text(encoding="utf-8")
    match = re.search(
        r"fn is_binary_extension_str\(ext: &str\).*?matches!\(\s*ext,(.*?)\n\s*\)\n\}",
        text,
        re.DOTALL,
    )
    if not match:
        return ["cannot extract is_binary_extension_str matches! expression"]
    expected = sorted(set(re.findall(r'"([^"]+)"', match.group(1))))
    if len(expected) != 148:
        return [f"expected 148 packaged fff-search suffixes, found {len(expected)}"]
    documented = re.search(
        r"The exact default binary set is:\n\n```text\n(.*?)```",
        spec_text,
        re.DOTALL,
    )
    if not documented:
        return ["fff-search exact default binary set block is missing"]
    values = documented.group(1).split()
    if values != expected:
        missing = sorted(set(expected) - set(values))
        extra = sorted(set(values) - set(expected))
        errors.append(
            f"fff-search binary list differs: documented {len(values)} entries, "
            f"source {len(expected)}; missing {missing[:12]}; extra {extra[:12]}"
        )
    if len(values) != len(set(values)):
        errors.append("fff-search documented binary list contains duplicate entries")
    return errors


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--fff-source",
        type=Path,
        help="exact unpacked fff-search-0.11.0 source for binary suffix equality",
    )
    args = parser.parse_args()
    fff_source = args.fff_source
    if fff_source is None:
        candidates = sorted(
            Path.home().glob(".cargo/registry/src/*/fff-search-0.11.0")
        )
        if len(candidates) == 1:
            fff_source = candidates[0]
    errors = []
    summaries = []
    index_path = SPECS / "README.md"
    index = index_path.read_text(encoding="utf-8")
    for product in PRODUCTS:
        path = SPECS / product["file"]
        if not path.is_file():
            errors.append(f"missing specification: {product['file']}")
            continue
        if product["file"] not in index:
            errors.append(f"README.md does not link {product['file']}")
        product_errors, definitions = number_errors(product, path.read_text(encoding="utf-8"))
        errors.extend(product_errors)
        summaries.append(f"{product['identity']} {len(definitions)} requirements")

    if fff_source is not None:
        spec_path = SPECS / "fff-search-0.11.0.md"
        if spec_path.is_file():
            errors.extend(
                fff_extension_errors(
                    spec_path.read_text(encoding="utf-8"), fff_source
                )
            )
        summaries.append(f"FFF binary extensions source-checked at {fff_source}")
    else:
        summaries.append("FFF binary extension source check not available")

    for link in re.findall(r"\]\(([^)]+\.md)\)", index):
        if not (SPECS / link).is_file():
            errors.append(f"README.md broken specification link: {link}")

    for error in errors:
        print(f"ERROR: {error}")
    print("; ".join(summaries) + f"; {len(errors)} errors")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
