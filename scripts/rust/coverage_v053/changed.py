"""K3（PR 模式）：找出「相對 base 新增或修改的產品行」。

做法是以記號（token）而不是文字行比對，避免誤判：

- 註解、空白、縮排、一行拆成多行或多行併成一行：記號序列相同，不算改動。
- 純改名（`git diff -M`）：新舊內容相同，不算改動；改名後又改的行只算那幾行。
- 搬移：被移除的行形成「連續兩行以上」的記號序列，在新增的行裡原樣出現者，不算改動並計入「略過搬移」。
  單行與別處被移除的行相同不算搬移（否則重複的 `Ok(())` 之類會讓新行無聲過關）；搬移區塊中被改過的那一行仍算改動。
  差異演算法對齊不唯一時，搬移區塊邊緣單獨一行（例如 `}`）若本身也曾被移除且緊鄰已確認的搬移行，一併視為搬移。
  已知限制：搬移區塊裡緊鄰改動行、無法與相鄰行湊成「連續兩行」的未改動行，會被算成改動（偏嚴格，不會偏鬆）。

只看 `crates/<crate>/src/**/*.rs`。比對基準為 `merge-base(base_ref, HEAD)`，新內容取 HEAD 並核對與量測時的原始碼雜湊相同
（量測綁在 commit 上，行號才對得上）。任何無法判定的情形一律回報錯誤，由呼叫端當成證據不足，不默默略過。
"""

from __future__ import annotations

import subprocess
from dataclasses import dataclass, field
from difflib import SequenceMatcher
from pathlib import Path

from .rustsrc import tokenize

MIN_MOVE_RUN = 2  # 搬移至少要連續兩行
MIN_MOVE_CHARS = 16  # 且合併後的記號字元數至少這麼多（太短的組合不具辨識力）


@dataclass
class ChangeSet:
    lines: dict[str, set[int]] = field(default_factory=dict)  # 檔案 → 新檔案中新增或修改（非搬移）的行號
    moved: dict[str, set[int]] = field(default_factory=dict)  # 檔案 → 被判定為搬移而略過的行號
    errors: list[str] = field(default_factory=list)
    touched_src: bool = False  # 這份 diff 有沒有碰到任何 crates/*/src 的 .rs 檔（含刪除與改名）


def _git(root: Path, *args: str) -> tuple[int, bytes, str]:
    try:
        p = subprocess.run(["git", "-C", str(root), *args], capture_output=True, timeout=120)
    except (OSError, subprocess.TimeoutExpired) as exc:
        return 127, b"", str(exc)
    return p.returncode, p.stdout, p.stderr.decode("utf-8", "replace").strip()


def _is_src(path: str, crates: tuple[str, ...]) -> bool:
    parts = path.split("/")
    return len(parts) >= 4 and parts[0] == "crates" and parts[1] in crates and parts[2] == "src" and path.endswith(".rs")


def _line_tokens(src: str) -> tuple[list[tuple[int, tuple[str, ...]]], bool]:
    """每個「有記號的行」→（行號, 該行起始的記號文字）；第二個回傳值表示詞法錯誤。"""
    toks = tokenize(src)
    by_line: dict[int, list[str]] = {}
    for t, ln in zip(toks.text, toks.line):
        by_line.setdefault(ln, []).append(t)
    return [(ln, tuple(ts)) for ln, ts in sorted(by_line.items())], bool(toks.errors)


def _decode(raw: bytes) -> str:
    return raw.decode("utf-8", errors="replace")


def _show(root: Path, rev: str, path: str) -> tuple[bytes | None, str]:
    rc, out, err = _git(root, "show", f"{rev}:{path}")
    return (out, "") if rc == 0 else (None, err or f"git show {rev}:{path} 失敗")


def _changed_in_file(old_src: str, new_src: str) -> tuple[list[list[tuple[int, tuple[str, ...]]]], list[list[tuple[str, ...]]], bool]:
    """回傳（新增或修改的行：依「新檔案中連續的有記號行」分段的（行號, 記號）, 被移除的行：依舊檔案連續區域分段的記號, 詞法錯誤）。"""
    old, e1 = _line_tokens(old_src)
    new, e2 = _line_tokens(new_src)
    sm = SequenceMatcher(None, [k for _, k in old], [k for _, k in new], autojunk=False)
    added_idx: set[int] = set()
    removed_runs: list[list[tuple[str, ...]]] = []
    for tag, i1, i2, j1, j2 in sm.get_opcodes():
        if tag == "equal":
            continue
        old_region, new_region = old[i1:i2], new[j1:j2]
        old_toks = [t for _, ks in old_region for t in ks]
        new_toks = [(t, j1 + off) for off, (_, ks) in enumerate(new_region) for t in ks]
        # 區域內再以記號比對：重新換行（記號序列相同）不算改動；否則只標出真正不同的記號所在行
        if [t for t, _ in new_toks] == old_toks:
            continue
        if old_region:
            removed_runs.append([k for _, k in old_region])
        if not new_region:
            continue
        tsm = SequenceMatcher(None, old_toks, [t for t, _ in new_toks], autojunk=False)
        for ttag, _a, _b, c, d in tsm.get_opcodes():
            if ttag in ("replace", "insert"):
                added_idx.update(idx for _, idx in new_toks[c:d])
    runs: list[list[tuple[int, tuple[str, ...]]]] = []
    prev = -2
    for idx in sorted(added_idx):
        if idx != prev + 1:
            runs.append([])
        runs[-1].append(new[idx])
        prev = idx
    return runs, removed_runs, e1 or e2


def _significant(run: tuple[tuple[str, ...], ...]) -> bool:
    flat = ["".join(k) for k in run]
    return len(set(flat)) > 1 and sum(len(x) for x in flat) >= MIN_MOVE_CHARS


def compute(root: Path, base_ref: str, crates: tuple[str, ...], sha_of: dict[str, str] | None = None) -> ChangeSet:
    """計算 `base_ref` 與 HEAD 之間，`crates/*/src` 內新增或修改（排除搬移）的行。

    `sha_of`：檔案 → 量測所對應原始碼的 sha256；與 HEAD 內容不同的檔案無法對應行號，回報錯誤。
    """
    import hashlib

    cs = ChangeSet()
    rc, out, err = _git(root, "rev-parse", "--verify", "--quiet", f"{base_ref}^{{commit}}")
    if rc != 0:
        cs.errors.append(f"目標 K3：無法解析 base 參照 {base_ref!r}（{err or '不是有效的 commit'}）")
        return cs
    rc, out, err = _git(root, "merge-base", base_ref, "HEAD")
    if rc != 0:
        cs.errors.append(f"目標 K3：base 參照 {base_ref!r} 與 HEAD 沒有共同祖先（{err or 'merge-base 失敗'}）")
        return cs
    mb = out.decode().strip()
    rc, out, err = _git(root, "diff", "--name-status", "-z", "-M", "--no-ext-diff", mb, "HEAD", "--", "crates")
    if rc != 0:
        cs.errors.append(f"目標 K3：git diff 失敗：{err}")
        return cs
    fields = out.decode("utf-8", "replace").split("\0")
    entries: list[tuple[str, str | None, str]] = []  # (狀態, 舊路徑, 新路徑)
    i = 0
    while i < len(fields) and fields[i]:
        st = fields[i]
        if st[0] in "RC":
            entries.append((st[0], fields[i + 1], fields[i + 2]))
            i += 3
        else:
            entries.append((st[0], fields[i + 1], fields[i + 1]))
            i += 2
    removed_runs: list[list[tuple[str, ...]]] = []
    added_runs: dict[str, list[list[tuple[int, tuple[str, ...]]]]] = {}
    for st, old_path, new_path in entries:
        old_src_path = _is_src(old_path or "", crates)
        new_src_path = _is_src(new_path, crates)
        if not (old_src_path or new_src_path):
            continue
        cs.touched_src = True
        old_src = ""
        if st in ("M", "R", "D", "T", "C") and old_path:
            raw, why = _show(root, mb, old_path)
            if raw is None:
                cs.errors.append(f"目標 K3：讀不到 base 的 {old_path}：{why}")
                continue
            old_src = _decode(raw)
        if st == "D":
            toks, _ = _line_tokens(old_src)
            if toks:
                removed_runs.append([k for _, k in toks])
            continue
        if not new_src_path or st == "T":
            continue
        raw, why = _show(root, "HEAD", new_path)
        if raw is None:
            cs.errors.append(f"目標 K3：讀不到 HEAD 的 {new_path}：{why}")
            continue
        if sha_of is not None and new_path in sha_of and hashlib.sha256(raw).hexdigest() != sha_of[new_path]:
            cs.errors.append(f"目標 K3：{new_path} 與量測時的內容不同（工作樹與 HEAD 不一致），行號對不上")
            continue
        new_src = _decode(raw)
        if st in ("A", "C") or (st == "R" and not old_src_path):
            old_src = ""
        runs, removed, lex_err = _changed_in_file(old_src, new_src)
        if lex_err:
            cs.errors.append(f"目標 K3：{new_path} 詞法掃描有錯誤，無法可靠比對")
        cs.lines[new_path] = {ln for run in runs for ln, _ in run}
        added_runs[new_path] = runs
        removed_runs.extend(removed)
    # ---- 搬移：被移除的連續行序列 vs. 新增的連續行序列 ----
    grams: set[tuple[tuple[str, ...], ...]] = set()
    for run in removed_runs:
        for k in range(len(run) - MIN_MOVE_RUN + 1):
            g = tuple(run[k : k + MIN_MOVE_RUN])
            if _significant(g):
                grams.add(g)
    removed_keys = {k for run in removed_runs for k in run}
    for rel, runs in added_runs.items():
        moved: set[int] = set()
        for run in runs:
            hit = [False] * len(run)
            for k in range(len(run) - MIN_MOVE_RUN + 1):
                if tuple(key for _, key in run[k : k + MIN_MOVE_RUN]) in grams:
                    hit[k] = hit[k + 1] = True
            # 差異演算法對齊不唯一時，搬移區塊邊緣可能留下單獨一行（例如 `}`）：它本身也曾被移除、且緊鄰已確認的搬移行才算
            grew = True
            while grew:
                grew = False
                for k, (_, key) in enumerate(run):
                    if hit[k] or key not in removed_keys:
                        continue
                    if (k > 0 and hit[k - 1]) or (k + 1 < len(run) and hit[k + 1]):
                        hit[k] = grew = True
            moved.update(ln for (ln, _), h in zip(run, hit) if h)
        if moved:
            cs.moved[rel] = moved
            cs.lines[rel] -= moved
    return cs
