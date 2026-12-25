"""K3（PR 模式）：找出「相對 base 新增或修改的產品行」。

做法是以記號（token）而不是文字行比對，避免誤判：

- 註解、空白、縮排、一行拆成多行或多行併成一行：記號序列相同，不算改動。
- 存續行內只刪記號／運算子（如 `if !ok` → `if ok`）：映射到仍存在的新版敘述行，算改動；整行刪除且無記號存續者不連帶標記相鄰行。
- raw string 保留來源字面內容與跨行範圍，修改 raw string 內容（含 `#` 與跨行字面值）必命中新版產品行。
- 純改名（`git diff -M`）：新舊內容相同，不算改動；改名後又改的行只算那幾行。
- 搬移：以來源檔與行區間和目的區塊做最長優先的一對一配對（至少連續兩行且含至少兩行非純標點程式碼記號，不依字元長度門檻）。
  已使用的來源行不可再認領其他新增區塊；無法唯一配對（例如一份刪除區塊對應多份新增副本，或同長度候選重疊競爭）時保留為改動、不發豁免。
  單行與別處被移除的行相同不算搬移；搬移區塊中被改過的那一行仍算改動。
  已知限制：搬移區塊裡緊鄰改動行、無法與相鄰行湊成「連續兩行」的未改動行，會被算成改動（偏嚴格，不會偏鬆）。

只看 `crates/<crate>/src/**/*.rs`。比對基準為 `merge-base(base_ref, head_ref)`，新內容取 `head_ref`（預設 `HEAD`）並核對與量測時的原始碼雜湊相同
（量測綁在 commit 上，行號才對得上）。任何無法判定的情形一律回報錯誤，由呼叫端當成證據不足，不默默略過。
"""

from __future__ import annotations

import subprocess
from dataclasses import dataclass, field
from difflib import SequenceMatcher
from pathlib import Path

from .rustsrc import tokenize

MIN_MOVE_RUN = 2  # 搬移至少要連續兩行（且至少兩行含實質程式碼記號）
_PUNCT_ONLY = frozenset("{}()[];,.")

LineEntry = tuple[int, int, tuple[str, ...]]  # (起始行, 結束行, 該行起始的所有記號文字)


@dataclass
class ChangeSet:
    lines: dict[str, set[int]] = field(default_factory=dict)  # 檔案 → 新檔案中新增或修改（非搬移）的行號
    moved: dict[str, set[int]] = field(default_factory=dict)  # 檔案 → 被判定為搬移而略過的行號
    errors: list[str] = field(default_factory=list)
    touched_src: bool = False  # 這份 diff 有沒有碰到任何 crates/*/src 的 .rs 檔（含刪除與改名）
    head_commit: str = ""  # 實際比較的受測 commit SHA（由 head_ref 解析；預設 HEAD）


def _git(root: Path, *args: str) -> tuple[int, bytes, str]:
    try:
        p = subprocess.run(["git", "-C", str(root), *args], capture_output=True, timeout=120)
    except (OSError, subprocess.TimeoutExpired) as exc:
        return 127, b"", str(exc)
    return p.returncode, p.stdout, p.stderr.decode("utf-8", "replace").strip()


def _is_src(path: str, crates: tuple[str, ...]) -> bool:
    parts = path.split("/")
    return len(parts) >= 4 and parts[0] == "crates" and parts[1] in crates and parts[2] == "src" and path.endswith(".rs")


def _line_tokens(src: str) -> tuple[list[LineEntry], bool]:
    """每個「有記號的行」→（起始行, 結束行, 該行起始的記號文字）；第二個回傳值表示詞法錯誤。"""
    toks = tokenize(src)
    by_line: dict[int, list[str]] = {}
    end_by_line: dict[int, int] = {}
    for t, ln, end_ln in zip(toks.text, toks.line, toks.end):
        by_line.setdefault(ln, []).append(t)
        if end_ln > end_by_line.get(ln, ln):
            end_by_line[ln] = end_ln
    return [(ln, end_by_line.get(ln, ln), tuple(ts)) for ln, ts in sorted(by_line.items())], bool(toks.errors)


def _decode(raw: bytes) -> str:
    return raw.decode("utf-8", errors="replace")


def _show(root: Path, rev: str, path: str) -> tuple[bytes | None, str]:
    rc, out, err = _git(root, "show", f"{rev}:{path}")
    return (out, "") if rc == 0 else (None, err or f"git show {rev}:{path} 失敗")


def _changed_in_file(old_src: str, new_src: str) -> tuple[list[list[LineEntry]], list[list[tuple[str, ...]]], bool]:
    """回傳（新增或修改的行：依「新檔案中連續的有記號行」分段的 LineEntry, 被移除的行：依舊檔案連續區域分段的記號, 詞法錯誤）。"""
    old, e1 = _line_tokens(old_src)
    new, e2 = _line_tokens(new_src)
    sm = SequenceMatcher(None, [k for _, _, k in old], [k for _, _, k in new], autojunk=False)
    added_idx: set[int] = set()
    removed_runs: list[list[tuple[str, ...]]] = []
    for tag, i1, i2, j1, j2 in sm.get_opcodes():
        if tag == "equal":
            continue
        old_region, new_region = old[i1:i2], new[j1:j2]
        old_toks = [(t, i1 + off) for off, (_, _, ks) in enumerate(old_region) for t in ks]
        new_toks = [(t, j1 + off) for off, (_, _, ks) in enumerate(new_region) for t in ks]
        # 區域內再以記號比對：重新換行（記號序列相同）不算改動；否則標出真正不同的記號所在行
        if [t for t, _ in new_toks] == [t for t, _ in old_toks]:
            continue
        if old_region:
            removed_runs.append([k for _, _, k in old_region])
        if not new_region:
            continue
        tsm = SequenceMatcher(None, [t for t, _ in old_toks], [t for t, _ in new_toks], autojunk=False)
        opcodes = tsm.get_opcodes()
        old_to_new: dict[int, set[int]] = {}
        for ttag, a, b, c, d in opcodes:
            if ttag == "equal":
                for k in range(b - a):
                    old_to_new.setdefault(old_toks[a + k][1], set()).add(new_toks[c + k][1])
        for ttag, a, b, c, d in opcodes:
            if ttag in ("replace", "insert"):
                added_idx.update(idx for _, idx in new_toks[c:d])
            elif ttag == "delete":
                # 存續行刪掉運算子／記號（如 `if !ok` → `if ok`）：若該舊行仍有記號存續於新版，映射到對應存續行；
                # 整行已刪除且沒有記號存續於新版者，不誤連帶標記相鄰的未改動行。
                for old_ln_idx in {oi for _, oi in old_toks[a:b]}:
                    mapped = old_to_new.get(old_ln_idx)
                    if not mapped:
                        continue
                    neighbors = {new_toks[pos][1] for pos in (c - 1, c) if 0 <= pos < len(new_toks)} & mapped
                    added_idx.update(neighbors if neighbors else mapped)
                # 若整行舊記號被刪在同一個存續新行的兩個記號之間（跨行合併同時刪記號），亦標記該存續行
                if 0 < c < len(new_toks) and new_toks[c - 1][1] == new_toks[c][1]:
                    added_idx.add(new_toks[c][1])
    runs: list[list[LineEntry]] = []
    prev = -2
    for idx in sorted(added_idx):
        if idx != prev + 1:
            runs.append([])
        runs[-1].append(new[idx])
        prev = idx
    return runs, removed_runs, e1 or e2


def _is_code_line(key: tuple[str, ...]) -> bool:
    return any(tok not in _PUNCT_ONLY for tok in key)


def _significant_move(seq: tuple[tuple[str, ...], ...]) -> bool:
    """至少連續 MIN_MOVE_RUN 行且含至少 MIN_MOVE_RUN 行非純標點程式碼記號（避免單行借 `}` 湊成搬移）。"""
    return len(seq) >= MIN_MOVE_RUN and sum(1 for k in seq if _is_code_line(k)) >= MIN_MOVE_RUN


def _match_moves(
    removed_runs: list[list[tuple[str, ...]]],
    added_entries: list[tuple[str, list[LineEntry]]],
) -> list[list[bool]]:
    """最長優先、一對一、唯一可辨認的搬移配對；回傳與 `added_entries` 等長的每行是否為搬移布林表。"""
    r_used = [[False] * len(r) for r in removed_runs]
    a_used = [[False] * len(run) for _, run in added_entries]
    while True:
        r_grams: dict[tuple[tuple[str, ...], tuple[str, ...]], list[tuple[int, int]]] = {}
        for i, rrun in enumerate(removed_runs):
            ru = r_used[i]
            for p in range(len(rrun) - 1):
                if not ru[p] and not ru[p + 1] and (_is_code_line(rrun[p]) or _is_code_line(rrun[p + 1])):
                    r_grams.setdefault((rrun[p], rrun[p + 1]), []).append((i, p))
        if not r_grams:
            break
        by_len: dict[int, dict[tuple[tuple[str, ...], ...], tuple[set[tuple[int, int, int]], set[tuple[int, int, int]]]]] = {}
        seen_starts: set[tuple[int, int, int, int]] = set()
        for j, (_rel, arun) in enumerate(added_entries):
            au = a_used[j]
            akeys = [k for _, _, k in arun]
            for q in range(len(akeys) - 1):
                if au[q] or au[q + 1]:
                    continue
                cands = r_grams.get((akeys[q], akeys[q + 1]))
                if not cands:
                    continue
                for i, p in cands:
                    rrun = removed_runs[i]
                    ru = r_used[i]
                    # 往左延伸到最長連續相符起點並去重
                    lo_off = 0
                    while (
                        p - lo_off > 0
                        and q - lo_off > 0
                        and not ru[p - lo_off - 1]
                        and not au[q - lo_off - 1]
                        and rrun[p - lo_off - 1] == akeys[q - lo_off - 1]
                    ):
                        lo_off += 1
                    p0, q0 = p - lo_off, q - lo_off
                    start_key = (i, p0, j, q0)
                    if start_key in seen_starts:
                        continue
                    seen_starts.add(start_key)
                    k = lo_off + 2
                    while (
                        p0 + k < len(rrun)
                        and q0 + k < len(akeys)
                        and not ru[p0 + k]
                        and not au[q0 + k]
                        and rrun[p0 + k] == akeys[q0 + k]
                    ):
                        k += 1
                    seq = tuple(akeys[q0 : q0 + k])
                    if not _significant_move(seq):
                        continue
                    entry = by_len.setdefault(k, {}).setdefault(seq, (set(), set()))
                    entry[0].add((i, p0, p0 + k))
                    entry[1].add((j, q0, q0 + k))
        if not by_len:
            break
        progressed = False
        for length in sorted(by_len, reverse=True):
            groups = by_len[length]
            src_claim: dict[tuple[int, int], set[tuple[tuple[str, ...], ...]]] = {}
            dest_claim: dict[tuple[int, int], set[tuple[tuple[str, ...], ...]]] = {}
            for seq, (srcs, dests) in groups.items():
                for i, lo, hi in srcs:
                    for pos in range(lo, hi):
                        src_claim.setdefault((i, pos), set()).add(seq)
                for j, lo, hi in dests:
                    for pos in range(lo, hi):
                        dest_claim.setdefault((j, pos), set()).add(seq)
            accepted: list[tuple[list[tuple[int, int, int]], list[tuple[int, int, int]]]] = []
            for seq, (srcs, dests) in groups.items():
                s_list = sorted(srcs)
                d_list = sorted(dests)
                if any(a[0] == b[0] and a[2] > b[1] for a, b in zip(d_list, d_list[1:])):
                    continue
                if any(a[0] == b[0] and a[2] > b[1] for a, b in zip(s_list, s_list[1:])):
                    continue
                if len(d_list) > len(s_list):
                    continue  # 目的副本數多於來源：無法唯一辨認哪一份才是搬移，全部保留為改動
                if any(len(src_claim[(i, pos)]) > 1 for i, lo, hi in s_list for pos in range(lo, hi)):
                    continue
                if any(len(dest_claim[(j, pos)]) > 1 for j, lo, hi in d_list for pos in range(lo, hi)):
                    continue
                accepted.append((s_list[: len(d_list)], d_list))
            if accepted:
                for s_take, d_take in accepted:
                    for i, lo, hi in s_take:
                        for pos in range(lo, hi):
                            r_used[i][pos] = True
                    for j, lo, hi in d_take:
                        for pos in range(lo, hi):
                            a_used[j][pos] = True
                progressed = True
                break
        if not progressed:
            break
    return a_used


def compute(
    root: Path,
    base_ref: str,
    crates: tuple[str, ...],
    sha_of: dict[str, str] | None = None,
    *,
    head_ref: str = "HEAD",
) -> ChangeSet:
    """計算 `base_ref` 與 `head_ref`（預設 HEAD）之間，`crates/*/src` 內新增或修改（排除搬移）的行。

    `sha_of`：檔案 → 量測所對應原始碼的 sha256；與受測 commit 內容不同的檔案無法對應行號，回報錯誤。
    """
    import hashlib

    cs = ChangeSet()
    rc, out, err = _git(root, "rev-parse", "--verify", "--quiet", f"{head_ref}^{{commit}}")
    if rc != 0:
        cs.errors.append(f"目標 K3：無法解析受測參照 {head_ref!r}（{err or '不是有效的 commit'}）")
        return cs
    head_sha = out.decode().strip()
    cs.head_commit = head_sha
    rc, out, err = _git(root, "rev-parse", "--verify", "--quiet", f"{base_ref}^{{commit}}")
    if rc != 0:
        cs.errors.append(f"目標 K3：無法解析 base 參照 {base_ref!r}（{err or '不是有效的 commit'}）")
        return cs
    rc, out, err = _git(root, "merge-base", base_ref, head_sha)
    if rc != 0:
        cs.errors.append(f"目標 K3：base 參照 {base_ref!r} 與 {head_ref} 沒有共同祖先（{err or 'merge-base 失敗'}）")
        return cs
    mb = out.decode().strip()
    rc, out, err = _git(root, "diff", "--name-status", "-z", "-M", "--no-ext-diff", mb, head_sha, "--", "crates")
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
    added_entries: list[tuple[str, list[LineEntry]]] = []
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
                removed_runs.append([k for _, _, k in toks])
            continue
        if not new_src_path or st == "T":
            continue
        raw, why = _show(root, head_sha, new_path)
        if raw is None:
            cs.errors.append(f"目標 K3：讀不到 {head_ref} 的 {new_path}：{why}")
            continue
        if sha_of is not None and new_path in sha_of and hashlib.sha256(raw).hexdigest() != sha_of[new_path]:
            cs.errors.append(f"目標 K3：{new_path} 與量測時的內容不同（工作樹與 {head_ref} 不一致），行號對不上")
            continue
        new_src = _decode(raw)
        if st in ("A", "C") or (st == "R" and not old_src_path):
            old_src = ""
        runs, removed, lex_err = _changed_in_file(old_src, new_src)
        if lex_err:
            cs.errors.append(f"目標 K3：{new_path} 詞法掃描有錯誤，無法可靠比對")
        cs.lines.setdefault(new_path, set())
        for run in runs:
            added_entries.append((new_path, run))
        removed_runs.extend(removed)
    # ---- 搬移：一對一、最長優先、唯一可辨認的配對 ----
    a_used = _match_moves(removed_runs, added_entries)
    raw_moved: dict[str, set[int]] = {}
    for (rel, run), hits in zip(added_entries, a_used):
        for (s_ln, e_ln, _), is_moved in zip(run, hits):
            target = raw_moved.setdefault(rel, set()) if is_moved else cs.lines.setdefault(rel, set())
            target.update(range(s_ln, e_ln + 1))
    for rel, m_lines in raw_moved.items():
        pure_moved = m_lines - cs.lines.get(rel, set())
        if pure_moved:
            cs.moved[rel] = pure_moved
    return cs
