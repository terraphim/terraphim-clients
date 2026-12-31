#!/usr/bin/env python3
"""Run the real terraphim-grep binary against hermetic fixtures.

Each probe backs requirements in docs/specs/terraphim-grep-3.1.3.md that have
no Rust test. Usage: probe_terraphim_grep_spec.py --binary PATH [probe ...]
"""

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

BINARY = ""
PROBES = {}


def probe(function):
    PROBES[function.__name__] = function
    return function


def write(root, files):
    for name, text in files.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")


def run(cwd, home, *args):
    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "HOME": str(home),
        "XDG_CONFIG_HOME": str(home / ".config"),
    }
    return subprocess.run(
        [BINARY, *args], cwd=cwd, env=env, capture_output=True, text=True, check=False
    )


def search(cwd, home, *args):
    done = run(cwd, home, "--json", *args)
    assert done.returncode in (0, 1), (args, done.returncode, done.stderr)
    return done.returncode, json.loads(done.stdout)


def sources(cwd, home, *args):
    return [chunk["source"] for chunk in search(cwd, home, *args)[1]["chunks"]]


def corpus(tmp):
    root = tmp / "corpus"
    write(root, {
        "src/a.rs": "// needle here\n",
        "src/b.py": "needle py\n",
        "docs/d.md": "needle doc\n",
        "x.json": "needle json\n",
    })
    return root


@probe
def extension_union(tmp, home):
    root = corpus(tmp)
    assert sources(root, home, "-H", "code", "needle *.md") == ["docs/d.md", "src/a.rs", "src/b.py"]
    assert sources(root, home, "-H", "docs", "needle *.rs") == ["docs/d.md", "src/a.rs"]
    assert sources(root, home, "needle *.md *.py") == ["docs/d.md", "src/b.py"]


@probe
def constraints(tmp, home):
    root = corpus(tmp)
    assert sources(root, home, "needle src/") == ["src/a.rs", "src/b.py"]
    assert sources(root, home, "needle /src") == ["src/a.rs", "src/b.py"]
    assert sources(root, home, "needle !src/") == ["docs/d.md", "x.json"]
    assert sources(root, home, "needle !*.rs") == ["docs/d.md", "src/b.py", "x.json"]
    assert sources(root, home, "needle **/*.py") == ["src/b.py"]
    assert sources(root, home, "needle *.{rs,py}") == ["src/a.rs", "src/b.py"]
    assert sources(root, home, "needle src/ docs/") == []
    assert sources(root, home, "need.e") == []
    assert sources(root, home, "needle   here") == ["src/a.rs"]


@probe
def type_filter(tmp, home):
    root = corpus(tmp)
    assert sources(root, home, "needle type:rust") == sources(root, home, "needle")
    assert sources(root, home, "needle !type:rust") == []


@probe
def lone_constraint(tmp, home):
    root = corpus(tmp)
    write(root, {"lit.txt": "see src/ and *.rs\n"})
    assert sources(root, home, "*.rs") == []
    assert sources(root, home, "src/") == ["lit.txt"]
    assert sources(root, home, "\\*.rs") == ["lit.txt"]


@probe
def unicode_case(tmp, home):
    root = tmp / "u"
    write(root, {"a.txt": "ÉCOLE\n", "b.txt": "école\n", "c.txt": "Zebra\n"})
    assert sources(root, home, "école") == ["b.txt"]
    assert sources(root, home, "ÉCOLE") == ["a.txt"]
    assert sources(root, home, "zebra") == ["c.txt"]
    assert sources(root, home, "ZEBRA") == []


@probe
def overlapping_roots(tmp, home):
    root = corpus(tmp)
    code, result = search(root, home, "needle", "--paths", ".", "src")
    assert result["matches_found"] == 6, result
    assert "a.rs" in [chunk["source"] for chunk in result["chunks"]]


@probe
def files_on_file_root(tmp, home):
    root = corpus(tmp)
    done = run(root, home, "--files", "a.rs", "--paths", "src/a.rs")
    assert done.returncode == 1 and done.stdout == "", done
    done = run(root, home, "--files", "zz", "--paths", "src/a.rs")
    assert done.returncode == 0 and done.stdout.endswith("/src/a.rs/\n"), done


@probe
def paths_takes_following_words(tmp, home):
    root = corpus(tmp)
    done = run(root, home, "--paths", "src", "needle")
    assert done.returncode == 2 and "missing search query" in done.stderr, done


@probe
def usage_errors(tmp, home):
    root = corpus(tmp)
    for args in (
        [], ["needle", "--bogus"], ["needle", "-H", "bad"], ["needle", "-n", "x"],
        ["needle", "--search-only", "--answer"], ["needle", "--no-rlm", "--force-rlm"],
        ["needle", "--source", "a"], ["needle", "--folder", ".", "--paths", "."],
        ["needle", "--paths", "/nonexistent-root"], ["needle", "--thesaurus", "none.json"],
    ):
        done = run(root, home, *args)
        assert done.returncode == 2 and done.stdout == "", (args, done)


@probe
def error_stream_with_json(tmp, home):
    root = corpus(tmp)
    done = run(root, home, "--json", "needle", "--paths", "/nonexistent-root")
    assert done.returncode == 2 and done.stdout == "", done
    assert "Error: Search failed" in done.stderr, done.stderr


@probe
def default_logging_on_stderr(tmp, home):
    root = corpus(tmp)
    done = run(root, home, "--json", "needle")
    json.loads(done.stdout)
    assert "INFO" in done.stderr, done.stderr


@probe
def zero_limit(tmp, home):
    root = corpus(tmp)
    code, result = search(root, home, "needle", "-n", "0")
    assert code == 1 and result["chunks"] == [] and result["truncated"], result
    assert result["matches_found"] == 4, result
    code, result = search(root, home, "absent", "-n", "0")
    assert code == 1 and result["matches_found"] == 0 and result["chunks"] == [], result
    assert not result["truncated"], result


@probe
def line_break_query(tmp, home):
    root = tmp / "lines"
    write(root, {
        "break.txt": "two\nthree\n",
        "escape.txt": "two\\nthree\n",
        "space.txt": "two three\n",
    })
    typed, real = "two\\nthree", "two\nthree"
    assert sources(root, home, typed) == ["escape.txt"]
    assert sources(root, home, real) == ["space.txt"]
    code, result = search(root, home, typed, "--paths", "break.txt")
    spans = [(chunk["line_start"], chunk["line_end"]) for chunk in result["chunks"]]
    assert code == 0 and spans == [(1, 2)] and result["matches_found"] == 1, result
    assert sources(root, home, real, "--paths", "break.txt") == []


@probe
def root_order_breaks_ties(tmp, home):
    root = tmp / "roots"
    write(root, {"a/x.txt": "needle in a\n", "b/x.txt": "needle in b\n"})
    for order in (["a", "b"], ["b", "a"]):
        chunks = search(root, home, "needle", "--paths", *order)[1]["chunks"]
        assert [chunk["source"] for chunk in chunks] == ["x.txt", "x.txt"], chunks
        assert [chunk["content"][-1] for chunk in chunks] == order, chunks


@probe
def exact_term_with_filter(tmp, home):
    root = tmp / "terms"
    write(root, {"a.rs": "cwang\n", "b.txt": "see *.rs\n", "c.rs": "see *.rs\n"})
    write(tmp, {"terms.json": json.dumps({"name": "t", "data": {
        "*.rs": {"id": 1, "nterm": "cwang"}, "cwang": {"id": 1, "nterm": "cwang"},
    }})})
    terms = ("--thesaurus", str(tmp / "terms.json"))
    assert sorted(sources(root, home, "cwang", *terms)) == ["a.rs", "b.txt", "c.rs"]
    # OQ-15: the typed filter still removes b.txt in a directory root.
    assert sorted(sources(root, home, "*.rs", *terms)) == ["a.rs", "c.rs"]
    assert sources(root, home, "*.rs", "--paths", "b.txt", *terms) == ["b.txt"]


@probe
def gitignore_rules(tmp, home):
    # The fixture root must not be below any .git entry, so that the
    # cases differ only by the entry made here.
    assert not any((parent / ".git").exists() for parent in [tmp, *tmp.parents]), (
        "set TMPDIR to a folder that has no .git entry above it"
    )
    for kind, expected in (
        ("none", ["gi.txt", "v.txt"]),
        ("empty", ["v.txt"]),
        ("jj", ["v.txt"]),
        ("real", [".h/h.txt", "node_modules/n.txt", "v.txt"]),
    ):
        root = tmp / kind
        write(root, {
            ".gitignore": "gi.txt\n", ".ignore": "ig.txt\n", "gi.txt": "needle\n",
            "ig.txt": "needle\n", "v.txt": "needle\n", ".h/h.txt": "needle\n",
            "node_modules/n.txt": "needle\n",
        })
        if kind == "empty":
            (root / ".git").mkdir()
        if kind == "jj":
            (root / ".jj").mkdir()
        if kind == "real":
            subprocess.run(["git", "init", "-q", str(root)], check=True)
        assert sources(root, home, "needle") == expected, kind


@probe
def file_kinds(tmp, home):
    root = tmp / "kinds"
    write(root, {
        "v.txt": "needle\n", "a.lock": "needle\n", "go.sum": "needle\n", "x.png": "needle\n",
        "nul.txt": "needle\0x\n", "big.txt": "a" * 262138 + "needle",
        "max.txt": "a" * 262137 + "needle",
    })
    os.symlink("v.txt", root / "link.txt")
    code, result = search(root, home, "needle")
    assert [c["source"] for c in result["chunks"]] == ["max.txt", "nul.txt", "v.txt"], result["chunks"]
    assert result["skipped_files"] == ["big.txt"]
    assert max(len(c["content"].encode()) for c in result["chunks"]) <= 512
    assert sources(root, home, "needle", "--paths", "a.lock") == []
    done = run(root, home, "needle", "--paths", "link.txt")
    assert done.returncode == 2, done


@probe
def forbidden_roots(tmp, home):
    write(home, {"h.txt": "needle\n"})
    done = run(home, home, "needle")
    assert done.returncode == 2 and "home directories" in done.stderr, done
    # OQ-17: the comparison is textual, so HOME through a link is not recognised.
    link = tmp / "home-link"
    link.symlink_to(home)
    done = run(home, link, "needle")
    assert done.returncode == 0 and "h.txt:1" in done.stdout, done


@probe
def project_roles(tmp, home):
    root = corpus(tmp)
    for name in ("a", "b"):
        write(root, {f".terraphim/role-{name}.json": json.dumps({
            "shortname": name, "name": name, "relevance_function": "title-scorer",
            "terraphim_it": False, "theme": "default", "haystacks": [],
        })})
    done = run(root, home, "needle")
    assert done.returncode == 2 and '["a", "b"]' in done.stderr, done
    assert run(root, home, "needle", "--role", "a").returncode == 0
    assert run(root, home, "--files", "a").returncode == 0
    assert run(root, home, "needle", "--folder", ".").returncode == 0


def role(name, short, kg):
    return {
        "shortname": short, "name": name, "relevance_function": "terraphim-graph",
        "terraphim_it": False, "theme": "default", "haystacks": [],
        "kg": {
            "automata_path": None,
            "knowledge_graph_local": {"input_type": "markdown", "path": str(kg)},
            "public": False, "publish": False,
        },
    }


def two_roles(tmp, home):
    write(tmp / "risk", {"Risk.md": "# Risk\n\nsynonyms:: Concern, hazard\n"})
    write(tmp / "ops", {"deploy.md": "# Deploy\n\nsynonyms:: concern\n"})
    write(home, {".config/terraphim/embedded_config.json": json.dumps({
        "id": "Desktop", "global_shortcut": None,
        "default_role": "Risk Role", "selected_role": "Risk Role",
        "roles": {
            "Risk Role": role("Risk Role", "rr", tmp / "risk"),
            "Ops Role": role("Ops Role", "ops", tmp / "ops"),
        },
    })})
    root = tmp / "notes"
    write(root, {
        "a.txt": "deploy the risk\n", "b.txt": "the concern is high\nsome hazard here\n",
        "c.txt": "release train risk\n",
    })
    return root


def ranked(root, home, *args):
    result = search(root, home, "concern", *args)[1]
    return [(c["source"], c["relevance_score"]) for c in result["chunks"]]


@probe
def role_ranking(tmp, home):
    root = two_roles(tmp, home)
    risk = [("a.txt", 6.5), ("c.txt", 6.5), ("b.txt", 2.0), ("b.txt", 2.0)]
    assert ranked(root, home, "--role", "Risk Role") == risk
    assert ranked(root, home, "--role", "RR") == risk
    assert ranked(root, home, "--role", "Ops Role") == [("a.txt", 5.5), ("b.txt", 2.0)]
    assert ranked(root, home) == [("b.txt", 1.0)]


@probe
def unknown_role(tmp, home):
    root = two_roles(tmp, home)
    assert ranked(root, home, "--role", "nobody") == [("b.txt", 1.0)]


@probe
def folder_limits(tmp, home):
    root = tmp / "notes"
    write(root, {"a.md": "needle\nneedle\n"})
    assert run(root, home, "absent", "--folder", ".").returncode == 0
    assert run(root, home, "needle", "--folder", ".", "-n", "0").returncode == 2
    assert run(root, home, "x" * 513, "--folder", ".").returncode == 2
    for source, code in (("../a.md", 2), ("no.md", 2), ("a.md", 0)):
        done = run(root, home, "needle", "--folder", ".", "--source", source)
        assert done.returncode == code, (source, done)
    done = run(root, home, "needle", "--folder", ".", "-n", "1")
    assert done.stdout == "a.md:1: needle\n" and "omitted" in done.stderr, done


@probe
def text_output(tmp, home):
    root = corpus(tmp)
    done = run(root, home, "needle", "-n", "1")
    assert done.returncode == 0
    for part in ("=== Terraphim Grep Results ===", "=== Retrieved Chunks ===", "1. docs/d.md:1"):
        assert part in done.stdout, done.stdout
    assert "1 of 4 matching lines shown. Use -n to see more." in done.stderr



@probe
def order_ignores_mtime(tmp, home):
    root = corpus(tmp)
    old = 1_000_000_000
    new = 2_000_000_000
    os.utime(root / "docs/d.md", (old, old))
    os.utime(root / "src/a.rs", (new, new))
    want = ["docs/d.md", "src/a.rs", "src/b.py", "x.json"]
    assert sources(root, home, "needle") == want
    os.utime(root / "docs/d.md", (new, new))
    os.utime(root / "src/a.rs", (old, old))
    assert sources(root, home, "needle") == want


@probe
def reserved_words_as_queries(tmp, home):
    root = tmp / "corpus"
    write(root, {"c.txt": "update help check-update\n"})
    for word in ("update", "help", "check-update"):
        code, result = search(root, home, word, "--search-only", "--paths", ".")
        assert code == 0 and result["matched_by"] == "phrase", (word, code, result)
        assert result["matches_found"] == 1, (word, result["matches_found"])
        assert [c["source"] for c in result["chunks"]] == ["c.txt"], (word, result)


@probe
def question_fallback(tmp, home):
    root = tmp / "corpus"
    write(root, {
        "a.txt": "the monitor loses events when the queue is full\n",
        "b.txt": "queue capacity grows; events fall behind the monitor\n",
    })
    query = "why does the monitor lose events"
    code, result = search(root, home, query, "--search-only", "--paths", ".")
    assert code == 0 and result["matched_by"] == "question", (code, result)
    assert result["matches_found"] == 2 and result["chunks"], result
    code, result = search(root, home, query, "--search-only", "--exact", "--paths", ".")
    assert code == 1 and result["matched_by"] == "phrase", (code, result)
    assert result["matches_found"] == 0 and result["chunks"] == [], result


@probe
def json_fields(tmp, home):
    root = corpus(tmp)
    for query in ("needle", "absent"):
        result = search(root, home, query)[1]
        assert set(result) == {
            "chunks", "answer", "concepts", "sufficiency", "sufficiency_explanation", "stats",
            "skipped_files", "matched_by", "truncated", "matches_found",
            "matches_found_is_lower_bound",
        }, sorted(result)
        assert set(result["stats"]) == {
            "search_latency_ms", "rlm_latency_ms", "chunks_returned", "kg_hits",
        }
        assert result["stats"]["chunks_returned"] == len(result["chunks"])
        assert result["stats"]["kg_hits"] == len(result["concepts"])


@probe
def failed_check(tmp, home):
    dead = "http://127.0.0.1:9"
    env = {
        "PATH": "/usr/bin:/bin", "HOME": str(home), "TERRAPHIM_UPDATE_BASE_URL": dead,
        "HTTPS_PROXY": dead, "ALL_PROXY": dead,
    }
    done = subprocess.run(
        [BINARY, "--check-update"], cwd=tmp, env=env, capture_output=True, text=True, check=False
    )
    assert done.returncode == 1 and "Update failed" in done.stderr, done


def main():
    global BINARY
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True)
    parser.add_argument("probes", nargs="*", help="probe names; default all")
    args = parser.parse_args()
    BINARY = str(Path(args.binary).resolve())
    unknown = set(args.probes) - set(PROBES)
    if unknown:
        parser.error(f"unknown probes: {sorted(unknown)}")
    failed = 0
    for name in args.probes or PROBES:
        # /dev/shm has no .git above it on a normal Linux host; /tmp often does.
        base = os.environ.get("TMPDIR") or ("/dev/shm" if os.path.isdir("/dev/shm") else None)
        # resolve(): on macOS the temporary folder goes through a symbolic link.
        tmp = Path(tempfile.mkdtemp(prefix="tgrep-spec-", dir=base)).resolve()
        home = tmp / "home"
        home.mkdir()
        try:
            PROBES[name](tmp, home)
            print(f"PASS {name}")
        except Exception as error:  # report every probe, then fail
            failed += 1
            print(f"FAIL {name}: {error!r}"[:600])
        finally:
            shutil.rmtree(tmp)
    print(f"{len(args.probes or PROBES) - failed} passed, {failed} failed")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
