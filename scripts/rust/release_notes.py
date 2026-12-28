#!/usr/bin/env python3
"""產生 GitHub Release 頁面內容（issue 357）。

只用標準函式庫，不連網、不呼叫 gh；輸入是 repo 內容與 tag 名稱，輸出到 --out 指定的檔案。
workflow 與 `publish_rc_assets.sh` 只負責呼叫本腳本，再把檔案交給 `gh release create --notes-file`。

- 正式版 `vX.Y.Z`：頁面內容是 `CHANGELOG.md` 中 `## [X.Y.Z] - <日期>` 段落（與 policy 引擎
  `python3 -m policy_check.changelog extract` 同一規則），之後附固定的安裝說明連結。
  段落內有獨立一行 `<!-- release-page-end -->` 時，頁面只放標記之前的摘要，逐項變更以連結提供。
  下列任一情況失敗，且不寫出輸出檔，使流程在建立 Release 之前停下：
  沒有該版本的 dated 段落、段落是空的、`changelog.d/` 還有未收斂的 fragment、內容超過 GitHub 上限。
  「從 RC 轉正」與「沒有 RC 直接發布」都呼叫這個模式，內容與失敗條件完全相同。
- RC `vX.Y.Z-rc.N`：RC 階段不 collate，內容取自 git 中該 tag 的 `changelog.d/`：
  「相對上一個 RC 的變更」（兩個 tag 之間新增或修改的 fragment）與「相對上一個正式版的變更摘要」，
  再接 `--append-file` 指定的既有試裝說明。tag 尚不存在時以 `--ref HEAD` 預覽。
"""
from __future__ import annotations

import argparse
import re
import subprocess
import sys
from pathlib import Path
from typing import Sequence

# 與 release_assets.TAG_RE 逐字相同（tests/test_release_notes.py 比對）；不 import release_assets，
# 讓本腳本在只有標準函式庫的 runner 上、以任何 sys.path 設定都能執行。
TAG_RE = re.compile(r"^v(?P<version>[0-9]+\.[0-9]+\.[0-9]+)(?:-rc\.(?P<rc>[1-9][0-9]*))?$")

GITHUB_BODY_LIMIT = 125000
DEFAULT_REPO_URL = "https://github.com/hamanpaul/serialwrap"
INSTALL_GUIDE = "docs/rust-refactor/stage2-release-install.md"
SUMMARY_LIMIT = 240
# CHANGELOG 段落中獨立一行的標記：發布頁只放標記之前的摘要，其後的逐項變更改以連結提供；沒有標記時放整段。
PAGE_END_MARKER = "<!-- release-page-end -->"

# 與 policy_check.changelog 相同的 fragment 型別對照（collate 會拒絕其他型別）。
TYPE_TO_SECTION = {
    "feat": "Added",
    "fix": "Fixed",
    "refactor": "Changed",
    "perf": "Changed",
    "change": "Changed",
    "docs": "Changed",
    "remove": "Removed",
    "deprecate": "Deprecated",
    "security": "Security",
}
SECTION_ORDER = ["Added", "Changed", "Deprecated", "Removed", "Fixed", "Security"]


class NotesError(Exception):
    """無法產生合格的 Release 頁面內容。"""


def _version_tuple(version: str) -> tuple[int, int, int]:
    major, minor, patch = (int(part) for part in version.split("."))
    return major, minor, patch


def parse_tag(tag: str) -> tuple[str, int | None]:
    match = TAG_RE.fullmatch(tag)
    if match is None:
        raise NotesError(f"release tag 格式不合法：{tag!r}；僅接受 v<VERSION> 或 v<VERSION>-rc.N")
    rc = match.group("rc")
    return match.group("version"), int(rc) if rc is not None else None


# ---------------------------------------------------------------- 正式版

def extract_section(changelog_text: str, version: str) -> tuple[str, str]:
    """回傳 (日期, 內文)；規則與 policy_check.changelog.extract_section 相同，內文不含標題。"""
    heading = re.compile(r"(?m)^##\s+\[" + re.escape(version) + r"\]\s+-\s+(\d\S*)\s*$")
    match = heading.search(changelog_text)
    if match is None:
        raise NotesError(f"CHANGELOG.md 沒有版本 {version} 的 dated 段落（需要「## [{version}] - YYYY-MM-DD」）")
    rest = changelog_text[match.end():]
    next_heading = re.compile(r"(?m)^##\s").search(rest)
    body = (rest[: next_heading.start()] if next_heading else rest).strip()
    if not body:
        raise NotesError(f"CHANGELOG.md 的 {version} 段落是空的")
    return match.group(1), body


def page_body(body: str) -> tuple[str, bool]:
    """回傳 (放進發布頁的內容, 是否只取摘要)；標記重複或之前沒有內容時失敗，不猜測要放哪一段。"""
    lines = body.splitlines()
    marks = [index for index, line in enumerate(lines) if line.strip() == PAGE_END_MARKER]
    if not marks:
        return body, False
    if len(marks) > 1:
        raise NotesError(f"CHANGELOG.md 該版本段落有 {len(marks)} 個 {PAGE_END_MARKER}，只能有一個")
    summary = "\n".join(lines[: marks[0]]).strip()
    if not summary:
        raise NotesError(f"CHANGELOG.md 該版本段落的 {PAGE_END_MARKER} 之前沒有摘要")
    return summary, True


def _direct_fragment_names(directory: Path) -> list[str]:
    if not directory.is_dir():
        return []
    return sorted(path.name for path in directory.iterdir() if path.suffix == ".md" and not path.is_dir())


def formal_notes(repo: Path, tag: str, version: str, repo_url: str) -> str:
    problems: list[str] = []
    date = body = ""
    summarized = False
    changelog = repo / "CHANGELOG.md"
    try:
        changelog_text = changelog.read_text(encoding="utf-8")
    except OSError as exc:
        problems.append(f"無法讀取 CHANGELOG.md：{exc}")
    else:
        try:
            date, section = extract_section(changelog_text, version)
            body, summarized = page_body(section)
        except NotesError as exc:
            problems.append(str(exc))
    leftovers = _direct_fragment_names(repo / "changelog.d")
    if leftovers:
        shown = "、".join(leftovers[:10]) + (f" …等共 {len(leftovers)} 個" if len(leftovers) > 10 else "")
        problems.append(f"changelog.d/ 還有未收斂的 fragment：{shown}")
    if problems:
        hint = (
            f"修正：在 release PR 先執行 `python3 -m policy_check.changelog collate --version {version} "
            f"--date YYYY-MM-DD` 收斂 fragment，提交 CHANGELOG.md 與 changelog.d/ 後，再建立 tag {tag}"
        )
        raise NotesError(
            f"{tag} 不能發布為正式版，Release 尚未建立：\n" + "\n".join(f"  - {p}" for p in problems) + "\n" + hint
        )
    heading = f"## {version} 摘要（{date}）" if summarized else f"## 變更內容（CHANGELOG [{version}] - {date}）"
    history = "逐項變更與完整變更歷史" if summarized else "完整變更歷史"
    return (
        f"{heading}\n\n"
        f"{body}\n\n"
        "---\n\n"
        "## 安裝說明\n\n"
        f"- 安裝與升級步驟：[{INSTALL_GUIDE}]({repo_url}/blob/{tag}/{INSTALL_GUIDE})\n"
        "- 下載後請先以本頁資產中的 `SHA256SUMS` 核對雜湊，再安裝。\n"
        f"- {history}：[CHANGELOG.md]({repo_url}/blob/{tag}/CHANGELOG.md)\n"
    )


# ---------------------------------------------------------------- RC

def _git(repo: Path, *args: str, check: bool = True) -> subprocess.CompletedProcess[bytes]:
    result = subprocess.run(["git", "-C", str(repo), *args], capture_output=True, check=False)
    if check and result.returncode != 0:
        raise NotesError(f"git {' '.join(args)} 失敗：{result.stderr.decode('utf-8', 'replace').strip()}")
    return result


def _parse_fragment(name: str, text: str) -> tuple[str, str | None, str]:
    """回傳 (type, scope, body)；規則與 policy_check.changelog.parse_fragment 相同。"""
    if text.startswith("﻿"):
        text = text[1:]
    if not text.startswith("---"):
        raise NotesError(f"fragment {name} 必須以 YAML front matter 開頭")
    parts = text.split("---", 2)
    if len(parts) < 3:
        raise NotesError(f"fragment {name} 的 front matter 沒有結束")
    meta: dict[str, str] = {}
    for raw in parts[1].splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        key, sep, value = line.partition(":")
        if not sep:
            raise NotesError(f"fragment {name} 的 front matter 無法解析：{raw!r}")
        value = value.strip()
        if len(value) >= 2 and value[0] == value[-1] and value[0] in "\"'":
            value = value[1:-1]
        meta[key.strip()] = value
    kind = meta.get("type")
    if not kind:
        raise NotesError(f"fragment {name} 的 front matter 缺少 type")
    if kind not in TYPE_TO_SECTION:
        raise NotesError(f"fragment {name} 的 type {kind!r} 不在允許清單：{sorted(TYPE_TO_SECTION)}")
    body = parts[2].strip()
    if not body:
        raise NotesError(f"fragment {name} 的內文是空的")
    return kind, meta.get("scope") or None, body


def _summarize(body: str) -> str:
    """取第一段並壓成一行；過長時在句尾（或硬切）截短，並補齊被切斷的反引號。"""
    paragraph = re.split(r"\n\s*\n", body.strip(), maxsplit=1)[0]
    line = " ".join(part.strip() for part in paragraph.splitlines() if part.strip())
    if len(line) <= SUMMARY_LIMIT:
        return line
    cut = line[:SUMMARY_LIMIT]
    sentence_end = max(cut.rfind("。"), cut.rfind(". "))
    if sentence_end >= SUMMARY_LIMIT // 2:
        cut = cut[: sentence_end + 1]
    cut = cut.rstrip()
    if cut.count("`") % 2:
        cut += "`"
    return cut + "…"


def _tree_fragments(repo: Path, ref: str) -> list[str]:
    """ref 中 changelog.d/ 直屬的 .md 一般檔路徑（不含巢狀目錄）。"""
    out = _git(repo, "ls-tree", "-z", ref, "--", "changelog.d/").stdout.decode("utf-8")
    names: list[str] = []
    for entry in out.split("\0"):
        if not entry:
            continue
        meta, _, path = entry.partition("\t")
        fields = meta.split()
        if len(fields) == 3 and fields[1] == "blob" and path.endswith(".md") and path.count("/") == 1:
            names.append(path)
    return sorted(names)


def _changed_fragments(repo: Path, previous_tag: str, ref: str) -> dict[str, str]:
    """previous_tag 到 ref 之間新增（A）或修改（M）的 fragment；被刪除（已收斂）者不列入。"""
    out = _git(
        repo, "diff", "--name-status", "-z", "--no-renames", "--diff-filter=AM",
        f"refs/tags/{previous_tag}", ref, "--", "changelog.d/",
    ).stdout.decode("utf-8")
    items = [part for part in out.split("\0") if part]
    changed: dict[str, str] = {}
    for status, path in zip(items[0::2], items[1::2]):
        if path.endswith(".md") and path.count("/") == 1:
            changed[path] = "新增" if status == "A" else "修改"
    return changed


def _render_fragments(
    repo: Path, ref: str, tag: str, repo_url: str, paths: Sequence[str], marks: dict[str, str] | None = None,
) -> str:
    grouped: dict[str, list[str]] = {}
    for path in sorted(paths):
        name = path.rsplit("/", 1)[1]
        text = _git(repo, "show", f"{ref}:{path}").stdout.decode("utf-8")
        kind, scope, body = _parse_fragment(name, text)
        prefix = f"**{scope}**：" if scope else ""
        mark = f"［{marks[path]}］" if marks else ""
        link = f"[{path}]({repo_url}/blob/{tag}/{path})"
        grouped.setdefault(TYPE_TO_SECTION[kind], []).append(f"- {mark}{prefix}{_summarize(body)}（{link}）")
    lines: list[str] = []
    for section in SECTION_ORDER:
        if section in grouped:
            lines.append(f"### {section}")
            lines.extend(grouped[section])
            lines.append("")
    return "\n".join(lines).rstrip()


def rc_notes(repo: Path, tag: str, version: str, rc_number: int, ref_arg: str | None,
             repo_url: str, append_text: str | None) -> str:
    ref = ref_arg or f"refs/tags/{tag}"
    if _git(repo, "rev-parse", "--verify", "--quiet", f"{ref}^{{commit}}", check=False).returncode != 0:
        raise NotesError(
            f"找不到 {ref}；RC tag 尚未建立時，請以 --ref HEAD（或其他 commit）預覽 {tag} 的內容"
        )
    tags = [t for t in _git(repo, "tag", "--list").stdout.decode("utf-8").split("\n") if t]
    previous_rc: tuple[int, str] | None = None
    previous_formal: tuple[tuple[int, int, int], str] | None = None
    for name in tags:
        match = TAG_RE.fullmatch(name)
        if match is None:
            continue
        other_version, other_rc = match.group("version"), match.group("rc")
        if other_rc is not None:
            if other_version == version and int(other_rc) < rc_number:
                if previous_rc is None or int(other_rc) > previous_rc[0]:
                    previous_rc = (int(other_rc), name)
        elif _version_tuple(other_version) < _version_tuple(version):
            if previous_formal is None or _version_tuple(other_version) > previous_formal[0]:
                previous_formal = (_version_tuple(other_version), name)
    if rc_number > 1 and previous_rc is None:
        raise NotesError(
            f"{tag} 不是第一個 RC，但找不到同版本更低序號的 RC tag；請先 `git fetch --tags`，"
            "確認上一個 RC 的 tag 存在，避免把內容誤標為第一個 RC"
        )

    all_fragments = _tree_fragments(repo, ref)
    sections: list[str] = []

    if previous_rc is None:
        sections.append("## 相對上一個 RC 的變更\n\n這是本版的第一個 RC，沒有可比較的上一個 RC；全部變更見下一節。")
    else:
        changed = _changed_fragments(repo, previous_rc[1], ref)
        heading = f"## 相對上一個 RC（{previous_rc[1]}）的變更"
        if changed:
            rendered = _render_fragments(repo, ref, tag, repo_url, sorted(changed), changed)
            sections.append(f"{heading}\n\n以下是 {previous_rc[1]} 之後新增或修改的 changelog fragment：\n\n{rendered}")
        else:
            sections.append(f"{heading}\n\n相對 {previous_rc[1]} 沒有新增或修改的 changelog fragment。")

    if previous_formal is None:
        formal_heading = "## 相對上一個正式版的變更摘要"
        intro = "尚無上一個正式版；以下是本 tag 的 `changelog.d/` 全部 fragment。"
    else:
        formal_heading = f"## 相對上一個正式版（{previous_formal[1]}）的變更摘要"
        intro = f"以下是自 {previous_formal[1]} 以來、本 tag 的 `changelog.d/` 全部 fragment。"
    intro += "RC 階段不收斂 CHANGELOG.md，正式版發布時才會收斂；每項只列第一段，完整內容見連結。"
    if all_fragments:
        sections.append(f"{formal_heading}\n\n{intro}\n\n{_render_fragments(repo, ref, tag, repo_url, all_fragments)}")
    else:
        sections.append(f"{formal_heading}\n\n{intro}\n\n本 tag 的 `changelog.d/` 沒有 fragment。")

    text = "\n\n".join(sections) + "\n"
    if append_text is not None:
        text += "\n---\n\n" + append_text
        if not text.endswith("\n"):
            text += "\n"
    return text


# ---------------------------------------------------------------- CLI

def generate(repo: Path, tag: str, ref: str | None, repo_url: str, append_file: Path | None) -> str:
    version, rc_number = parse_tag(tag)
    repo_url = repo_url.rstrip("/")
    if rc_number is None:
        if ref is not None or append_file is not None:
            raise NotesError("--ref 與 --append-file 只用於 RC tag；正式版內容固定取自 CHANGELOG.md")
        text = formal_notes(repo, tag, version, repo_url)
    else:
        append_text = None
        if append_file is not None:
            try:
                append_text = append_file.read_text(encoding="utf-8")
            except OSError as exc:
                raise NotesError(f"無法讀取 --append-file：{exc}") from exc
        text = rc_notes(repo, tag, version, rc_number, ref, repo_url, append_text)
    if len(text) > GITHUB_BODY_LIMIT:
        raise NotesError(
            f"產生的 Release 內容 {len(text)} 字元，超過 GitHub 上限 {GITHUB_BODY_LIMIT}；"
            "請縮短 CHANGELOG 段落或 fragment，本腳本不會自行截斷"
        )
    return text


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="由 CHANGELOG／changelog.d 產生 GitHub Release 頁面內容")
    parser.add_argument("--repo", type=Path, default=Path("."), help="repo 根目錄（預設目前目錄）")
    parser.add_argument("--tag", required=True, help="vX.Y.Z 或 vX.Y.Z-rc.N")
    parser.add_argument("--out", type=Path, required=True, help="輸出檔案；失敗時不會寫出")
    parser.add_argument("--ref", help="RC 專用：讀取此 commit 的 changelog.d/（預設 refs/tags/<tag>；tag 尚未建立時用 HEAD 預覽）")
    parser.add_argument("--append-file", type=Path, help="RC 專用：接在變更之後的既有試裝說明")
    parser.add_argument("--repo-url", default=DEFAULT_REPO_URL, help="連結用的 GitHub repo 網址")
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    try:
        text = generate(args.repo, args.tag, args.ref, args.repo_url, args.append_file)
        args.out.write_text(text, encoding="utf-8", newline="\n")
    except NotesError as exc:
        print(f"release_notes.py: 錯誤：{exc}", file=sys.stderr)
        return 1
    except OSError as exc:
        print(f"release_notes.py: 無法寫出 {args.out}：{exc}", file=sys.stderr)
        return 1
    print(f"release_notes.py: 已產生 {args.tag} 的 Release 內容：{args.out}（{len(text)} 字元）")
    return 0


if __name__ == "__main__":
    sys.exit(main())
