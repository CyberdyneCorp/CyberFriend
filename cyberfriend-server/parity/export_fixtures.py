#!/usr/bin/env python3
"""Record what the Python release's text functions answer, for Rust to replay.

The corpus is every string literal in the Python tests: the phrases, names, addresses and hostile
inputs each rule was written for. Run with the Python release installed; the output is stable.

Each `areas/<area>.py` defines `FUNCTIONS`, from a name to a function of one text whose answer is
JSON (sets sorted). Only answers other than None, False and [] are written, to keep the files small.

    parity/export_fixtures.py [area...]     writes crates/core/tests/fixtures/<area>.json
"""

import ast
import json
import runpy
import sys
from pathlib import Path

SERVER = Path(__file__).resolve().parents[1]
OUTPUT = SERVER / "crates/core/tests/fixtures"
MAX_CHARS = 400

def corpus() -> list[str]:
    found = {"", " ", "ß", "İstanbul", "ﬁm", "não\u00a0sei", "a\x1cb", "🙂 ok"}
    for path in (SERVER.parent / "tests").rglob("*.py"):
        for node in ast.walk(ast.parse(path.read_text())):
            if isinstance(node, ast.Constant) and isinstance(node.value, str):
                found.add(node.value[:MAX_CHARS])
    # Lone surrogates cannot be written as UTF-8, and Rust strings cannot hold them.
    return sorted(text for text in found if text.isprintable() or "\\ud" not in ascii(text))


def answers(functions: dict, text: str) -> dict[str, object]:
    found = {name: call(text) for name, call in functions.items()}
    return {name: value for name, value in found.items() if value not in (None, [], False)}


def main(areas: list[str]) -> None:
    texts = corpus()
    OUTPUT.mkdir(exist_ok=True)
    for path in sorted((SERVER / "parity/areas").glob("*.py")):
        if areas and path.stem not in areas:
            continue
        functions = runpy.run_path(str(path))["FUNCTIONS"]
        cases = [json.dumps([text, answers(functions, text)], ensure_ascii=False) for text in texts]
        (OUTPUT / f"{path.stem}.json").write_text("[\n" + ",\n".join(cases) + "\n]\n")
        print(f"{path.stem}: {len(texts)} texts, {len(functions)} functions")


if __name__ == "__main__":
    main(sys.argv[1:])
