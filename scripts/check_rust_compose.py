"""Fail when docker-compose.rust-merged.yml no longer equals the Rust overlay.

Coolify deploys a single compose file, so the Rust server ships to it as
docker-compose.rust-merged.yml: docker-compose.yml with docker-compose.rust.yml
applied. This resolves both forms with `docker compose config` and compares
them, so a change to either source file that is not carried over fails CI.

    python3 scripts/check_rust_compose.py
"""

import json
import subprocess
import sys
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parent.parent
OVERLAY = ("docker-compose.yml", "docker-compose.rust.yml")
MERGED = "docker-compose.rust-merged.yml"


def resolve(*files: str) -> dict[str, Any]:
    """The compose model the files describe, without reading the environment."""
    args = ["docker", "compose"]
    for name in files:
        args += ["-f", name]
    args += ["config", "--format", "json", "--no-interpolate", "--no-path-resolution"]
    out = subprocess.run(args, cwd=ROOT, check=True, capture_output=True, text=True).stdout
    model: dict[str, Any] = json.loads(out)
    # Extension fields such as the overlay's `x-server` anchor are not deployed.
    return {key: value for key, value in model.items() if not key.startswith("x-")}


def main() -> int:
    if resolve(*OVERLAY) == resolve(MERGED):
        print(f"{MERGED} matches {' + '.join(OVERLAY)}")
        return 0
    print(
        f"{MERGED} differs from {' + '.join(OVERLAY)}.\n"
        "Apply the same change to it; only each service's build, command and "
        "health check may differ from docker-compose.yml.",
        file=sys.stderr,
    )
    return 1


if __name__ == "__main__":
    sys.exit(main())
