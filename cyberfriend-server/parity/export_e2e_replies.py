#!/usr/bin/env python3
"""Write down the fixed English replies of the Python bot, for `crates/server/tests/e2e`.

    PYTHONPATH=..:../src python3 -P parity/export_e2e_replies.py

An end-to-end turn in Portuguese may quote none of them.
"""

import json
from pathlib import Path

from tests.e2e.harness.conversation import ENGLISH_FIXED_REPLIES

FIXTURE = (
    Path(__file__).resolve().parents[1] / "crates/server/tests/fixtures/english_fixed_replies.json"
)

FIXTURE.write_text(json.dumps(sorted(ENGLISH_FIXED_REPLIES), indent=1, ensure_ascii=False) + "\n")
