#!/usr/bin/env python3
"""Run the #575 search acceptance cases against two installed client binaries."""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile


def output(command, home, expected_exit=0):
    env = dict(os.environ)
    env.update(
        HOME=str(home),
        XDG_CONFIG_HOME=str(home / ".config"),
        XDG_CACHE_HOME=str(home / ".cache"),
        XDG_DATA_HOME=str(home / ".local/share"),
        TERRAPHIM_CONFIG=str(home / ".config/terraphim/embedded_config.json"),
    )
    run = subprocess.run(
        command, cwd=home, env=env, capture_output=True, text=True, check=False
    )
    if run.returncode != expected_exit:
        raise RuntimeError(f"{command[0]} exited {run.returncode}: {run.stderr}")
    return json.loads(run.stdout)


def check_passages(grep, agent, home, notes):
    sentence = "The rollback lead approves the maintenance window."
    (notes / "handbook.txt").write_text("# Handbook\n" + sentence + "\n")
    (notes / "notes.md").write_text(sentence + "\n" + sentence + "\n")
    (home / "outside.md").write_text(sentence)
    expected = [
        ("handbook.txt", 2, 2, sentence),
        ("notes.md", 1, 1, sentence),
        ("notes.md", 2, 2, sentence),
    ]
    for query, limit, matches, partial in [
        ("rollback lead", 3, expected, False),
        ("ROLLBACK LEAD", 2, expected[:2], True),
        ("unmatched", 3, [], False),
    ]:
        result = output(
            [grep, "--folder", notes, "-n", str(limit), "--json", "--", query], home
        )
        robot = output(
            [
                agent,
                "--robot",
                "search",
                query,
                "--folder",
                notes,
                "--limit",
                str(limit),
            ],
            home,
        )
        for client, data in [(grep, result), (agent, robot["data"])]:
            hits = [
                (h["source"], h["line_start"], h["line_end"], h["content"])
                for h in data["chunks"]
            ]
            if hits != matches or data["partial"] != partial:
                raise AssertionError(f"{client}, {query!r}: {data}")
    print(
        "Both clients returned the same files, lines, quotations and truncation state."
    )


def check_roles(grep, agent, home, notes):
    config_file = home / ".config/terraphim/embedded_config.json"
    config_file.parent.mkdir(parents=True)
    roles = {}
    for name, concept in [
        ("Release", "Rollback owner"),
        ("Incident", "Incident commander"),
    ]:
        kg = home / name
        kg.mkdir()
        (kg / f"{concept}.md").write_text(f"# {concept}\n\nsynonyms:: rollback lead\n")
        roles[name] = {
            "name": name,
            "shortname": name.lower(),
            "theme": "default",
            "relevance_function": "terraphim-graph",
            "terraphim_it": False,
            "haystacks": [
                {"location": str(notes), "service": "Ripgrep", "read_only": True}
            ],
            "kg": {
                "knowledge_graph_local": {"input_type": "markdown", "path": str(kg)},
                "public": False,
                "publish": False,
            },
        }
    config_file.write_text(
        json.dumps(
            {
                "id": "Desktop",
                "roles": roles,
                "default_role": "Release",
                "selected_role": "Release",
            }
        )
    )

    def role_results(name, alias, grep_exit=0):
        search = output(
            [
                grep,
                "--role",
                name,
                "--search-only",
                "--json",
                "--paths",
                notes,
                "--",
                alias,
            ],
            home,
            expected_exit=grep_exit,
        )
        terms = {c["name"].casefold() for c in search["concepts"]}
        resolved = output(
            [
                agent,
                "--config",
                config_file,
                "replace",
                alias,
                "--role",
                name,
                "--json",
            ],
            home,
        )
        suggestions = output(
            [
                agent,
                "--config",
                config_file,
                "suggest",
                alias,
                "--role",
                name,
                "--json",
            ],
            home,
        )
        return (
            terms,
            resolved["result"].casefold(),
            {s["term"].casefold() for s in suggestions},
        )

    def expect_role(name, alias, expected, other):
        terms, resolved, suggestions = role_results(name, alias)
        if (
            expected.casefold() not in terms
            or other.casefold() in terms
            or resolved != expected.casefold()
            or alias not in suggestions
        ):
            raise AssertionError(
                f"{name}, {alias!r}: {terms}, {resolved}, {suggestions}"
            )

    expect_role("Release", "rollback lead", "Rollback owner", "Incident commander")
    expect_role("Incident", "rollback lead", "Incident commander", "Rollback owner")
    (home / "Release/Rollback owner.md").write_text(
        "# Rollback owner\n\nsynonyms:: rollback lead, deployment steward\n"
    )
    expect_role("Release", "deployment steward", "Rollback owner", "Incident commander")
    alias = "deployment steward"
    terms, resolved, suggestions = role_results("Incident", alias, grep_exit=1)
    if terms or resolved != alias or alias in suggestions:
        raise AssertionError(
            f"Release synonym leaked into Incident: {terms}, {resolved}, {suggestions}"
        )
    print(
        "Both roles resolved their own concept. Only Release matched its new synonym."
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--grep", default="terraphim-grep")
    parser.add_argument("--agent", default="terraphim-agent")
    args = parser.parse_args()
    binaries = []
    for program in (args.grep, args.agent):
        installed = shutil.which(program)
        if installed is None:
            parser.error(f"Cannot locate executable: {program}")
        binaries.append(Path(installed).resolve())
    grep, agent = binaries
    with tempfile.TemporaryDirectory(prefix="terraphim-parity-") as folder:
        home = Path(folder).resolve()
        notes = home / "notes"
        notes.mkdir()
        check_passages(grep, agent, home, notes)
        check_roles(grep, agent, home, notes)


if __name__ == "__main__":
    main()
