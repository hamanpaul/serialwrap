"""lcov 解析與路徑正規化（Linux 絕對路徑、Windows 反斜線與磁碟機代號皆折成 `crates/<c>/src/…`）。"""

from __future__ import annotations

import re

from .rustsrc import DEFAULT_CRATES

# 量測端把 llvm-cov 匯出警告記進 meta.problems 的開頭字串；判定端據此核對 run_ok 是否自相矛盾
EXPORT_WARNING_PREFIX = "llvm-cov export 有警告"
# 量測端唯一能與 run_ok 為真並存的 problems 訊息（前面接檔案數）：計數檔未落在計數池但已併入合併
STRAY_PROBLEM_MARK = "個計數檔沒有落在計數池"

_DA = re.compile(r"(\d+),(\d+)(?:,[^,]*)?")
# 不影響行覆蓋、但屬合法 lcov 的欄位；其餘認不得的列一律算損壞
_IGNORED_KEYS = frozenset("TN VER FN FNL FNA FNDA FNF FNH BRDA BRF BRH MCDC MCF MCH LF LH".split())


def normalize_path(sf: str, crates: tuple[str, ...] = DEFAULT_CRATES) -> str | None:
    """lcov 的 SF 路徑 → 相對 repo 根的 `crates/<c>/src/…`；不在範圍內（依賴、tests/、其他 crate）回傳 None。"""
    p = sf.strip().replace("\\", "/")
    best: str | None = None
    for m in re.finditer(r"(?:^|/)crates/([^/]+)/src/(.+)$", p):
        if m.group(1) in crates:
            best = f"crates/{m.group(1)}/src/{m.group(2)}"
    return best


def parse_lcov(text: str, crates: tuple[str, ...] = DEFAULT_CRATES) -> tuple[dict[str, dict[int, int]], dict[str, int]]:
    """回傳（相對路徑 → {行: 次數}, 統計）。同一檔案重複出現時逐行取最大值（聯集語意）。

    `bad_lines` 是損壞的列數：認不得的列、行號或次數不合法的 DA、記錄外的 DA、不成對的 SF／end_of_record（含檔案在記錄中途
    結束）。呼叫端看到非 0 必須拒收整份資料，不得只丟掉那幾列後照算。
    """
    out: dict[str, dict[int, int]] = {}
    stats = {"records": 0, "out_of_scope_records": 0, "bad_lines": 0}
    cur: dict[int, int] | None = None  # 目前記錄的行表；範圍外的記錄為 None
    in_record = False
    for raw in text.splitlines():
        line = raw.strip()
        if not line:
            continue
        if line == "end_of_record":
            if not in_record:
                stats["bad_lines"] += 1
            cur, in_record = None, False
            continue
        key, sep, value = line.partition(":")
        if sep and key == "SF":
            if in_record:
                stats["bad_lines"] += 1
            stats["records"] += 1
            in_record = True
            rel = normalize_path(value, crates)
            if rel is None:
                stats["out_of_scope_records"] += 1
                cur = None
            else:
                cur = out.setdefault(rel, {})
        elif sep and key == "DA":
            m = _DA.fullmatch(value)
            if not in_record or m is None or int(m.group(1)) < 1:
                stats["bad_lines"] += 1
            elif cur is not None:
                ln = int(m.group(1))
                cur[ln] = max(cur.get(ln, 0), int(m.group(2)))
        elif not (sep and key in _IGNORED_KEYS):
            stats["bad_lines"] += 1
    if in_record:
        stats["bad_lines"] += 1
    return out, stats
