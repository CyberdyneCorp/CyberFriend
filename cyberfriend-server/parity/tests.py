#!/usr/bin/env python3
"""Compare the test names of the Python release with the Rust ones.

`tests/unit/test_fusion.py::test_x` is ported when a file `fusion.rs` in some `crates/*/tests/`
has a test function `x`. Files of the integration, e2e and evaluation suites count only below a
directory of that name. Tests without a counterpart need a reason in `not-ported/<area>.toml`, whose keys
are `suite/file` or `suite/file::name`.

    parity/tests.py                 progress per file; exit status 1 while something is missing
    parity/tests.py unit/fusion     the missing names of the files that start with this
"""

import ast
import re
import sys
import tomllib
from collections import defaultdict
from pathlib import Path

SERVER = Path(__file__).resolve().parents[1]
PYTHON_TESTS = SERVER.parent / "tests"
SUITES = ("unit", "integration", "e2e", "evaluation")
# Only functions that a test attribute marks: an unmarked one never runs.
RUST_TEST = re.compile(
    r"#\[(?:tokio::)?test[^\]]*\]\s*(?:#\[[^\]]*\]\s*)*(?:async\s+)?fn\s+(\w+)|#\[rstest\]"
    r"(?:\s*(?:#\[[^\n]*\]|///?[^\n]*)\n)*\s*(?:async\s+)?fn\s+(\w+)"
)


def python_tests() -> dict[str, set[str]]:
    found = {}
    for suite in SUITES:
        for path in sorted((PYTHON_TESTS / suite).rglob("test_*.py")):
            functions = (ast.FunctionDef, ast.AsyncFunctionDef)
            names = {
                node.name.removeprefix("test_")
                for node in ast.walk(ast.parse(path.read_text()))
                if isinstance(node, functions) and node.name.startswith("test_")
            }
            found[f"{suite}/{path.stem.removeprefix('test_')}"] = names
    return found


def rust_tests() -> dict[str, set[str]]:
    found: dict[str, set[str]] = defaultdict(set)
    for path in SERVER.glob("crates/*/tests/**/*.rs"):
        suite = next((s for s in SUITES[1:] if s in path.parts), "unit")
        for match in RUST_TEST.finditer(path.read_text()):
            found[f"{suite}/{path.stem}"].add(match[1] or match[2])
    return found


def main(prefix: str) -> int:
    reasons: dict[str, str] = {}
    for path in (SERVER / "parity/not-ported").glob("*.toml"):
        reasons |= tomllib.loads(path.read_text())
    unknown = [key for key, reason in reasons.items() if not str(reason).strip()]
    python, rust = python_tests(), rust_tests()
    known = set(python) | {f"{file}::{name}" for file, names in python.items() for name in names}
    unknown += [key for key in reasons if key not in known]
    total = ported = excused = 0
    for file, names in python.items():
        if not file.startswith(prefix):
            continue
        missing = names - rust[file]
        left = {n for n in missing if file not in reasons and f"{file}::{n}" not in reasons}
        total += len(names)
        ported += len(names) - len(missing)
        excused += len(missing) - len(left)
        if left:
            print(f"{file}: {len(names) - len(missing)}/{len(names)}")
            if prefix:
                print("".join(f"  {name}\n" for name in sorted(left)), end="")
    for key in unknown:
        print(f"not-ported: {key} names no Python test, or has no reason")
    print(f"{ported} of {total} ported, {excused} explained, {total - ported - excused} missing")
    return int(bool(unknown) or ported + excused < total)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1] if len(sys.argv) > 1 else ""))
