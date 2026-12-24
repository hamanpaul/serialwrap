"""`python3 -m scripts.rust.bench_v053` 入口。"""
from __future__ import annotations

import sys

from .cli import entry

if __name__ == "__main__":
    sys.exit(entry())
