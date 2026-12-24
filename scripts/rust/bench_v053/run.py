"""單一入口 `python3 scripts/rust/bench_v053/run.py`：等同 `python3 -m scripts.rust.bench_v053`。"""
from __future__ import annotations

import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[3]
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from scripts.rust.bench_v053.cli import entry  # noqa: E402

if __name__ == "__main__":
    sys.exit(entry())
