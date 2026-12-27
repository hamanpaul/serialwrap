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

import re
import subprocess
from dataclasses import dataclass, field
from pathlib import Path

from .rustsrc import source_sha256

_HUNK = re.compile(r"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@")
# SHA-1 與 SHA-256 的 0-byte 空 blob：新建空檔沒有 +++ 標頭與 hunk，屬正常無新增行
_EMPTY_BLOBS = frozenset(
    {
        "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391",
        "473a0f4c3be8a93681a267e3b1e9a7dcda1185436fe141f7749120a303721813",
    }
)
_ESC = {
    "a": 0x07,
    "b": 0x08,
    "f": 0x0C,
    "n": 0x0A,
    "r": 0x0D,
    "t": 0x09,
    "v": 0x0B,
    "\\": 0x5C,
    '"': 0x22,
}
_META_PREFIXES = (
    "index ",
    "old mode ",
    "new mode ",
    "deleted file mode ",
    "new file mode ",
    "similarity index ",
    "dissimilarity index ",
    "rename from ",
    "rename to ",
    "copy from ",
    "copy to ",
    "--- ",
    "Subproject commit ",
)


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


def _unquote_git_path(raw_target: str) -> tuple[str | None, str]:
    """解碼 git diff 標頭路徑（支援未加引號與 Git C-style 雙引號跳脫；移除尾端單一 Tab 分隔符）。"""
    s = raw_target[:-1] if raw_target.endswith("\t") else raw_target
    if not s:
        return None, "空白路徑標頭"
    if not s.startswith('"'):
        return s, ""
    if len(s) < 2 or not s.endswith('"'):
        return None, f"引號路徑未閉合：{raw_target!r}"
    buf = bytearray()
    i, end = 1, len(s) - 1
    while i < end:
        ch = s[i]
        if ch == '"':
            return None, f"引號路徑內含未跳脫的雙引號：{raw_target!r}"
        if ch != "\\":
            buf.extend(ch.encode("utf-8"))
            i += 1
            continue
        i += 1
        if i >= end:
            return None, f"引號路徑尾端有不完整的跳脫字元：{raw_target!r}"
        esc = s[i]
        if esc in _ESC:
            buf.append(_ESC[esc])
            i += 1
        elif "0" <= esc <= "7":
            if i + 3 > end or not all("0" <= c <= "7" for c in s[i : i + 3]):
                return None, f"引號路徑八進位跳脫不合法：{raw_target!r}"
            val = int(s[i : i + 3], 8)
            if val > 255:
                return None, f"引號路徑八進位跳脫超出位元組範圍：{raw_target!r}"
            buf.append(val)
            i += 3
        else:
            return None, f"引號路徑含未知跳脫 \\{esc}：{raw_target!r}"
    return buf.decode("utf-8", "replace"), ""


def _parse_binary_dst(raw: str) -> tuple[str | None, str]:
    """從 `Binary files <src> and <dst> differ` 取出解碼後的目標相對路徑（`/dev/null` 回 `(None, "")`）。"""
    prefix, suffix = "Binary files ", " differ"
    if not (raw.startswith(prefix) and raw.endswith(suffix)):
        return None, f"二進位標頭格式不認得：{raw!r}"
    body = raw[len(prefix) : -len(suffix)]
    dst_raw: str | None = None
    if body.startswith('"'):
        i, n = 1, len(body)
        while i < n:
            if body[i] == "\\":
                i += 2
                continue
            if body[i] == '"':
                break
            i += 1
        if i >= n or not body[i + 1 :].startswith(" and "):
            return None, f"二進位標頭無法切出目標路徑：{raw!r}"
        dst_raw = body[i + 6 :]
    elif body.startswith("/dev/null and "):
        dst_raw = body[len("/dev/null and ") :]
    else:
        cands: list[tuple[str, str]] = []
        pos = 0
        while True:
            idx = body.find(" and ", pos)
            if idx < 0:
                break
            left, right = body[:idx], body[idx + 5 :]
            if left.startswith("a/") and (right == "/dev/null" or right.startswith(('b/', '"'))):
                cands.append((left, right))
            pos = idx + 1
        if len(cands) == 1:
            dst_raw = cands[0][1]
        else:
            same = [r for l, r in cands if r.startswith("b/") and l[2:] == r[2:]]
            if len(same) == 1:
                dst_raw = same[0]
        if dst_raw is None:
            return None, f"二進位標頭無法唯一切出目標路徑：{raw!r}"
    decoded, why = _unquote_git_path(dst_raw)
    if decoded is None:
        return None, why
    if decoded == "/dev/null":
        return None, ""
    if not decoded.startswith("b/"):
        return None, f"二進位目標路徑缺少預期的 b/ 前綴：{decoded!r}"
    return decoded[2:], ""


def _parse_diff(diff_text: str, crates: tuple[str, ...]) -> tuple[dict[str, set[int]], set[str], list[str]]:
    """解析 `git diff --find-renames --unified=0` 輸出。

    回傳（.rs 檔 → 新增側行號集合, 已辨識目標路徑集合, 錯誤清單）。
    任何 hunk 內無法辨認的內容（含空白上下文行）、未閉合／無法解碼的引號路徑、未關聯目標路徑的 hunk
    或 hunk 外異常列一律回報錯誤並中止，不靜默吞行。
    """
    lines: dict[str, set[int]] = {}
    seen_dst: set[str] = set()
    errors: list[str] = []
    if not diff_text:
        return lines, seen_dst, errors
    raw_lines = diff_text[:-1].split("\n") if diff_text.endswith("\n") else diff_text.split("\n")
    cur_path: str | None = None
    saw_plus = False
    after_hunk = False
    old_rem = 0
    new_rem = 0
    new_ln = 0
    for lineno, raw in enumerate(raw_lines, 1):
        if old_rem > 0 or new_rem > 0:
            if raw.startswith("-"):
                if old_rem == 0:
                    errors.append(f"目標 K3：git diff 解析失敗（第 {lineno} 列）：刪除行數超出 hunk 宣告")
                    return lines, seen_dst, errors
                old_rem -= 1
            elif raw.startswith("+"):
                if new_rem == 0:
                    errors.append(f"目標 K3：git diff 解析失敗（第 {lineno} 列）：新增行數超出 hunk 宣告")
                    return lines, seen_dst, errors
                if cur_path is not None:
                    lines.setdefault(cur_path, set()).add(new_ln)
                new_ln += 1
                new_rem -= 1
            elif raw.startswith(" "):
                if old_rem == 0 or new_rem == 0:
                    errors.append(f"目標 K3：git diff 解析失敗（第 {lineno} 列）：上下文行數超出 hunk 宣告")
                    return lines, seen_dst, errors
                old_rem -= 1
                new_rem -= 1
                new_ln += 1
            elif raw.startswith("\\ "):
                pass  # `\ No newline at end of file` 不佔舊／新行數
            else:
                errors.append(
                    f"目標 K3：git diff 解析失敗（第 {lineno} 列）：hunk 尚未結束（尚餘 -{old_rem}/+{new_rem}）"
                    f"卻遇到無法辨認的內容 {raw[:80]!r}"
                )
                return lines, seen_dst, errors
            if old_rem == 0 and new_rem == 0:
                after_hunk = True
            continue
        if raw.startswith("\\ ") and after_hunk:
            after_hunk = False
            continue
        after_hunk = False
        if raw.startswith("diff --git "):
            cur_path = None
            saw_plus = False
            continue
        if raw.startswith("+++ "):
            decoded, why = _unquote_git_path(raw[4:])
            if decoded is None:
                errors.append(f"目標 K3：git diff 無法解碼目標路徑標頭（第 {lineno} 列）：{why}")
                cur_path = None
                saw_plus = False
                continue
            if decoded == "/dev/null":
                cur_path = None
                saw_plus = True
                continue
            if not decoded.startswith("b/"):
                errors.append(f"目標 K3：git diff 目標路徑標頭缺少預期的 b/ 前綴（第 {lineno} 列）：{decoded!r}")
                cur_path = None
                saw_plus = False
                continue
            rel = decoded[2:]
            seen_dst.add(rel)
            cur_path = rel if _is_src(rel, crates) else None
            saw_plus = True
            continue
        if raw.startswith("Binary files "):
            rel, why = _parse_binary_dst(raw)
            if why:
                errors.append(f"目標 K3：git diff 無法解析二進位檔標頭（第 {lineno} 列）：{why}")
            elif rel is not None:
                seen_dst.add(rel)
                if _is_src(rel, crates):
                    errors.append(f"目標 K3：{rel} 被 git 視為二進位檔，無法取得新增側行號")
            cur_path = None
            saw_plus = False
            continue
        m = _HUNK.match(raw)
        if m:
            if not saw_plus:
                errors.append(f"目標 K3：git diff 在第 {lineno} 列遇到未關聯目標路徑的 hunk（缺少有效的 +++ 標頭）")
                return lines, seen_dst, errors
            old_rem = int(m.group(2)) if m.group(2) is not None else 1
            new_ln = int(m.group(3))
            new_rem = int(m.group(4)) if m.group(4) is not None else 1
            continue
        if raw.startswith(_META_PREFIXES):
            continue
        errors.append(f"目標 K3：git diff 解析失敗（第 {lineno} 列）：hunk 外遇到無法辨認的內容 {raw[:80]!r}")
        return lines, seen_dst, errors
    if old_rem > 0 or new_rem > 0:
        errors.append(f"目標 K3：git diff 輸出不完整，hunk 尚未結束（尚餘 -{old_rem}/+{new_rem}）")
    return lines, seen_dst, errors


def _parse_added_lines(diff_text: str, crates: tuple[str, ...]) -> tuple[dict[str, set[int]], list[str]]:
    """解析 `git diff --find-renames --unified=0` 輸出，回傳（.rs 檔 → 新增側行號集合, 錯誤清單）。"""
    lines, _, errors = _parse_diff(diff_text, crates)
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
        "-c", "diff.relative=false",
        "diff", "--raw", "--no-abbrev", "-z", "--find-renames", "--no-ext-diff", "--no-relative",
        mb, head_sha, "--", *pathspecs,
    )
    if rc != 0:
        cs.errors.append(f"目標 K3：git diff 失敗：{err}")
        return cs
    fields = out.decode("utf-8", "replace").split("\0")
    expected_dst: set[str] = set()
    i = 0
    while i < len(fields) and fields[i]:
        header = fields[i]
        parts = header[1:].split(" ") if header.startswith(":") else []
        if len(parts) != 5:
            cs.errors.append(f"目標 K3：git diff --raw 輸出格式無法辨認：{header!r}")
            return cs
        _, _, old_oid, new_oid, st = parts
        if st[0] in "RC":
            if i + 2 >= len(fields):
                cs.errors.append(f"目標 K3：git diff --raw 記錄不完整：{header!r}")
                return cs
            old_path, new_path = fields[i + 1], fields[i + 2]
            i += 3
        else:
            if i + 1 >= len(fields):
                cs.errors.append(f"目標 K3：git diff --raw 記錄不完整：{header!r}")
                return cs
            old_path = new_path = fields[i + 1]
            i += 2
        if not (_in_crate_src(old_path, crates) or _in_crate_src(new_path, crates)):
            continue
        cs.touched_src = True
        if st[0] == "D" or not _is_src(new_path, crates):
            continue
        if old_oid != new_oid and not (st[0] in ("A", "T") and new_oid in _EMPTY_BLOBS):
            expected_dst.add(new_path)
        if sha_of is not None:
            raw, why = _show(root, head_sha, new_path)
            if raw is None:
                cs.errors.append(f"目標 K3：讀不到 {head_ref} 的 {new_path}：{why}")
            elif new_path not in sha_of or source_sha256(raw) != sha_of[new_path]:
                cs.errors.append(f"目標 K3：{new_path} 與量測時的內容不同（工作樹與 {head_ref} 不一致），行號對不上")
    if not cs.touched_src or cs.errors:
        return cs
    rc, out, err = _git(
        root,
        "-c", "core.quotepath=false",
        "-c", "diff.renames=true",
        "-c", "diff.interHunkContext=0",
        "-c", "diff.suppressBlankEmpty=false",
        "-c", "diff.noprefix=false",
        "-c", "diff.mnemonicPrefix=false",
        "-c", "diff.relative=false",
        "diff",
        "--find-renames",
        "--unified=0",
        "--inter-hunk-context=0",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--no-relative",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        mb, head_sha, "--", *pathspecs,
    )
    if rc != 0:
        cs.errors.append(f"目標 K3：git diff 失敗：{err}")
        return cs
    added, seen_dst, parse_errs = _parse_diff(out.decode("utf-8", "replace"), crates)
    missing_dst = sorted(expected_dst - seen_dst)
    if missing_dst:
        parse_errs.append(
            "目標 K3：git diff 缺少以下有內容變更的產品檔標頭（無法關聯新增側行號）：" + ", ".join(missing_dst)
        )
    cs.lines = added
    cs.errors.extend(parse_errs)
    return cs
