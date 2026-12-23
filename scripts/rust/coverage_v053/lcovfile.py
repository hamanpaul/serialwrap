"""lcov 解析與路徑正規化（Linux 絕對路徑、Windows 反斜線與磁碟機代號皆折成 `crates/<c>/src/…`）。"""

from __future__ import annotations

import re

from .rustsrc import DEFAULT_CRATES


def normalize_path(sf: str, crates: tuple[str, ...] = DEFAULT_CRATES) -> str | None:
    """lcov 的 SF 路徑 → 相對 repo 根的 `crates/<c>/src/…`；不在範圍內（依賴、tests/、其他 crate）回傳 None。"""
    p = sf.strip().replace("\\", "/")
    best: str | None = None
    for m in re.finditer(r"(?:^|/)crates/([^/]+)/src/(.+)$", p):
        if m.group(1) in crates:
            best = f"crates/{m.group(1)}/src/{m.group(2)}"
    return best


def parse_lcov(text: str, crates: tuple[str, ...] = DEFAULT_CRATES) -> tuple[dict[str, dict[int, int]], dict[str, int]]:
    """回傳（相對路徑 → {行: 次數}, 統計）。同一檔案重複出現時逐行取最大值（聯集語意）。"""
    out: dict[str, dict[int, int]] = {}
    stats = {"records": 0, "out_of_scope_records": 0, "bad_lines": 0}
    cur: dict[int, int] | None = None
    for raw in text.splitlines():
        line = raw.strip()
        if line.startswith("SF:"):
            stats["records"] += 1
            rel = normalize_path(line[3:], crates)
            if rel is None:
                stats["out_of_scope_records"] += 1
                cur = None
            else:
                cur = out.setdefault(rel, {})
        elif line.startswith("DA:") and cur is not None:
            parts = line[3:].split(",")
            try:
                ln, cnt = int(parts[0]), int(parts[1])
            except (ValueError, IndexError):
                stats["bad_lines"] += 1
                continue
            cur[ln] = max(cur.get(ln, 0), cnt, 0)
        elif line == "end_of_record":
            cur = None
    return out, stats
