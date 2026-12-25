"""K3（PR 模式）：以 `git diff --find-renames --unified=0` 計算相對 base 的新增側行號。

規則（N1～N4）：
- 「新增或修改的產品行」＝ `git diff --find-renames --unified=0 <merge-base>..<head> -- crates/<crate>/src`
  的新增側行號，由呼叫端與兩平台聯集的可執行行（LLVM 的 DA）取交集；測試模組、假實作、測試掛鉤照既有結構排除。
- 取消搬移豁免與記號（token）比對：搬移、改排版的行即新增行，須被測到或以既有豁免格式逐行登記理由。
- 純改名而內容未變（由 git 改名偵測判定）：無新增側 hunk，不算新增行；改名且修改內容時僅計修改的新增側行號。
- 兩平台資料不齊全時，只要差異碰到 `crates/*/src`，K3 一律回「無法判定」（由呼叫端處理）；沒碰到就略過 K3。

比對基準為 `merge-base(base_ref, head_ref)`，並核對新側 `.rs` 檔內容與量測時的 sha256 一致
（量測綁在 commit 上，行號才對得上）。任何無法判定的情形一律回報錯誤，由呼叫端當成證據不足，不默默略過。
"""

from __future__ import annotations

import hashlib
import re
import subprocess
from dataclasses import dataclass, field
from pathlib import Path

_HUNK = re.compile(r"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@")
_BIN_DIFF = re.compile(r"^Binary files .+ and b/(.+) differ$")


@dataclass
class ChangeSet:
    lines: dict[str, set[int]] = field(default_factory=dict)  # 檔案 → 新檔案新增側的行號（1 起算）
    errors: list[str] = field(default_factory=list)
    touched_src: bool = False  # 差異是否碰到 crates/<crate>/src 內任何檔案（含刪除與改名）
    head_commit: str = ""  # 實際比較的受測 commit SHA（由 head_ref 解析；預設 HEAD）


def _git(root: Path, *args: str) -> tuple[int, bytes, str]:
    try:
        p = subprocess.run(["git", "-C", str(root), *args], capture_output=True, timeout=120)
    except (OSError, subprocess.TimeoutExpired) as exc:
        return 127, b"", str(exc)
    return p.returncode, p.stdout, p.stderr.decode("utf-8", "replace").strip()


def _in_crate_src(path: str, crates: tuple[str, ...]) -> bool:
    parts = path.split("/")
    return len(parts) >= 4 and parts[0] == "crates" and parts[1] in crates and parts[2] == "src"


def _is_src(path: str, crates: tuple[str, ...]) -> bool:
    return _in_crate_src(path, crates) and path.endswith(".rs")


def _show(root: Path, rev: str, path: str) -> tuple[bytes | None, str]:
    rc, out, err = _git(root, "show", f"{rev}:{path}")
    return (out, "") if rc == 0 else (None, err or f"git show {rev}:{path} 失敗")


def _parse_added_lines(diff_text: str, crates: tuple[str, ...]) -> tuple[dict[str, set[int]], list[str]]:
    """解析 `git diff --find-renames --unified=0` 輸出，回傳（.rs 檔 → 新增側行號集合, 錯誤清單）。"""
    lines: dict[str, set[int]] = {}
    errors: list[str] = []
    cur_path: str | None = None
    old_rem = 0
    new_rem = 0
    for raw in diff_text.split("\n"):
        if old_rem > 0 or new_rem > 0:
            if raw.startswith("-"):
                old_rem -= 1
            elif raw.startswith("+"):
                new_rem -= 1
            elif raw.startswith(" "):
                old_rem -= 1
                new_rem -= 1
            continue
        if raw.startswith("diff --git "):
            cur_path = None
            continue
        if raw.startswith("+++ "):
            target = raw[4:].rstrip("\t")
            rel = target[2:] if target.startswith("b/") else ""
            cur_path = rel if _is_src(rel, crates) else None
            continue
        if raw.startswith("Binary files "):
            bm = _BIN_DIFF.match(raw)
            if bm and _is_src(bm.group(1), crates):
                errors.append(f"目標 K3：{bm.group(1)} 被 git 視為二進位檔，無法取得新增側行號")
            cur_path = None
            continue
        m = _HUNK.match(raw)
        if m:
            old_rem = int(m.group(2)) if m.group(2) is not None else 1
            new_start = int(m.group(3))
            new_rem = int(m.group(4)) if m.group(4) is not None else 1
            if cur_path is not None and new_rem > 0:
                lines.setdefault(cur_path, set()).update(range(new_start, new_start + new_rem))
    if old_rem > 0 or new_rem > 0:
        errors.append("目標 K3：git diff 輸出不完整，無法可靠解析新增側行號")
    return lines, errors


def compute(
    root: Path,
    base_ref: str,
    crates: tuple[str, ...],
    sha_of: dict[str, str] | None = None,
    *,
    head_ref: str = "HEAD",
) -> ChangeSet:
    """計算 `merge-base(base_ref, head_ref)..head_ref` 在 `crates/<crate>/src` 的新增側行號。

    `sha_of`：檔案 → 量測所對應原始碼的 sha256；與受測 commit 內容不同的檔案無法對應行號，回報錯誤。
    """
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
    if not crates:
        return cs
    pathspecs = [f"crates/{c}/src" for c in crates]
    rc, out, err = _git(
        root,
        "-c", "diff.renames=true",
        "diff", "--name-status", "-z", "--find-renames", "--no-ext-diff",
        mb, head_sha, "--", *pathspecs,
    )
    if rc != 0:
        cs.errors.append(f"目標 K3：git diff 失敗：{err}")
        return cs
    fields = out.decode("utf-8", "replace").split("\0")
    i = 0
    while i < len(fields) and fields[i]:
        st = fields[i]
        if st[0] in "RC":
            old_path, new_path = fields[i + 1], fields[i + 2]
            i += 3
        else:
            old_path = new_path = fields[i + 1]
            i += 2
        if not (_in_crate_src(old_path, crates) or _in_crate_src(new_path, crates)):
            continue
        cs.touched_src = True
        if st[0] == "D" or not _is_src(new_path, crates):
            continue
        if sha_of is not None:
            raw, why = _show(root, head_sha, new_path)
            if raw is None:
                cs.errors.append(f"目標 K3：讀不到 {head_ref} 的 {new_path}：{why}")
            elif new_path not in sha_of or hashlib.sha256(raw).hexdigest() != sha_of[new_path]:
                cs.errors.append(f"目標 K3：{new_path} 與量測時的內容不同（工作樹與 {head_ref} 不一致），行號對不上")
    if not cs.touched_src or cs.errors:
        return cs
    rc, out, err = _git(
        root,
        "-c", "core.quotepath=false",
        "-c", "diff.renames=true",
        "diff", "--find-renames", "--unified=0", "--no-ext-diff", "--no-textconv", "--no-color",
        "--src-prefix=a/", "--dst-prefix=b/",
        mb, head_sha, "--", *pathspecs,
    )
    if rc != 0:
        cs.errors.append(f"目標 K3：git diff 失敗：{err}")
        return cs
    added, parse_errs = _parse_added_lines(out.decode("utf-8", "replace"), crates)
    cs.lines = added
    cs.errors.extend(parse_errs)
    return cs
