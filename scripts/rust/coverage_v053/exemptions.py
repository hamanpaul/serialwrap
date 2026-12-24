"""K3 豁免登記：逐行、以（檔案、函式、行內容雜湊、同內容第幾次出現）定位，行內容改變即失效。

不接受萬用字元、整檔、整函式；分類只有三種；說明不得為空。已被執行到的豁免行為「過期豁免」，找不到對應行為「失效豁免」。
"""

from __future__ import annotations

import hashlib
import json
import re
from dataclasses import dataclass
from pathlib import Path

from .rustsrc import TreeScan

CATEGORIES = ("closing_brace", "unreachable_defensive", "post_fork")
KEYS = {"file", "function", "line_sha256", "occurrence", "category", "reason"}
_HEX64 = re.compile(r"^[0-9a-f]{64}$")
_GLOB = re.compile(r"[*?\[\]{}]")


def line_hash(text: str) -> str:
    """行內容（去掉頭尾空白）的 sha256；縮排改變不使豁免失效，內容改變才失效。"""
    return hashlib.sha256(text.strip().encode("utf-8")).hexdigest()


@dataclass(frozen=True)
class Entry:
    index: int
    file: str
    function: str
    line_sha256: str
    occurrence: int
    category: str
    reason: str

    @property
    def key(self) -> tuple[str, str, str, int]:
        return (self.file, self.function, self.line_sha256, self.occurrence)


@dataclass
class Loaded:
    entries: list[Entry]
    errors: list[str]


def _validate(i: int, raw: object) -> tuple[Entry | None, list[str]]:
    tag = f"第 {i + 1} 筆"
    if not isinstance(raw, dict):
        return None, [f"{tag}：不是物件"]
    errs: list[str] = []
    for k in sorted(set(raw) - KEYS):
        errs.append(f"{tag}：未知欄位 {k!r}")
    for k in sorted(KEYS - set(raw)):
        errs.append(f"{tag}：缺少欄位 {k!r}")
    if errs:
        return None, errs
    f, fn, h, occ, cat, why = (raw[k] for k in ("file", "function", "line_sha256", "occurrence", "category", "reason"))
    if not isinstance(f, str) or not f.strip():
        errs.append(f"{tag}：file 必須是非空字串（不接受整檔豁免）")
    elif _GLOB.search(f) or not f.endswith(".rs"):
        errs.append(f"{tag}：file 不得含萬用字元，且須為單一 .rs 檔 {f!r}")
    if not isinstance(fn, str) or not fn.strip():
        errs.append(f"{tag}：function 必須是非空字串（不接受整檔或整函式豁免）")
    elif _GLOB.search(fn):
        errs.append(f"{tag}：function 不得含萬用字元 {fn!r}")
    if not isinstance(h, str) or not _HEX64.match(h):
        errs.append(f"{tag}：line_sha256 必須是 64 位十六進位（逐行登記，不接受整函式）")
    if isinstance(occ, bool) or not isinstance(occ, int) or occ < 1:
        errs.append(f"{tag}：occurrence 必須是 ≥ 1 的整數")
    if cat not in CATEGORIES:
        errs.append(f"{tag}：category 必須是 {', '.join(CATEGORIES)} 之一，得到 {cat!r}")
    if not isinstance(why, str) or not why.strip():
        errs.append(f"{tag}：reason（說明）不得為空")
    if errs:
        return None, errs
    return Entry(i, f, fn, h, occ, cat, why), []


def parse(data: object) -> Loaded:
    if not isinstance(data, dict) or data.get("schema") != 1 or not isinstance(data.get("exemptions"), list):
        return Loaded([], ["頂層必須是 {\"schema\": 1, \"exemptions\": [...]}"])
    entries: list[Entry] = []
    errors: list[str] = []
    seen: dict[tuple[str, str, str, int], int] = {}
    for i, raw in enumerate(data["exemptions"]):
        e, errs = _validate(i, raw)
        errors.extend(errs)
        if e is None:
            continue
        if e.key in seen:
            errors.append(f"第 {i + 1} 筆：與第 {seen[e.key] + 1} 筆重複登記（同檔案、函式、雜湊、第幾次出現）")
            continue
        seen[e.key] = i
        entries.append(e)
    return Loaded(entries, errors)


def load(path: Path | None) -> Loaded:
    if path is None:
        return Loaded([], [])
    try:
        data = json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        return Loaded([], [f"無法讀取 {path}：{exc}"])
    return parse(data)


@dataclass
class Resolved:
    entry: Entry
    line: int | None
    problem: str | None  # 失效理由；None＝成功對到一行


def resolve(entries: list[Entry], scan: TreeScan) -> list[Resolved]:
    """把每筆登記對到唯一一行：同檔案、同所在函式、同行內容雜湊、第 occurrence 次出現（只算產品碼行）。"""
    out: list[Resolved] = []
    taken: dict[tuple[str, int], Entry] = {}
    for e in entries:
        fs = scan.files.get(e.file)
        if fs is None or scan.file_excluded(e.file):
            out.append(Resolved(e, None, "檔案不在產品碼範圍（不存在或已被結構扣除）"))
            continue
        cands = [
            ln
            for ln in range(1, fs.n_lines + 1)
            if scan.function_at(e.file, ln) == e.function
            and scan.exclusion(e.file, ln) is None
            and line_hash(fs.lines[ln - 1]) == e.line_sha256
        ]
        if len(cands) < e.occurrence:
            out.append(Resolved(e, None, f"函式 {e.function} 內找不到第 {e.occurrence} 個相符的行（行內容或所在函式已改變）"))
            continue
        ln = cands[e.occurrence - 1]
        prev = taken.get((e.file, ln))
        if prev is not None:
            out.append(Resolved(e, None, f"與第 {prev.index + 1} 筆指向同一行"))
            continue
        taken[(e.file, ln)] = e
        out.append(Resolved(e, ln, None))
    return out


def suggest_entry(scan: TreeScan, rel: str, line: int, *, category: str, reason: str) -> dict:
    """為指定行產生可直接貼進登記檔的條目（含同函式內同內容的第幾次出現）。"""
    fs = scan.files[rel]
    text = fs.lines[line - 1]
    fn = scan.function_at(rel, line)
    h = line_hash(text)
    same = [
        ln
        for ln in range(1, fs.n_lines + 1)
        if scan.function_at(rel, ln) == fn and scan.exclusion(rel, ln) is None and line_hash(fs.lines[ln - 1]) == h
    ]
    return {
        "file": rel,
        "function": fn,
        "line_sha256": h,
        "occurrence": same.index(line) + 1,
        "category": category,
        "reason": reason,
    }
