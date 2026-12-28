"""Release 頁面內容產生器（issue 357）：由 CHANGELOG 段落與 changelog.d fragment 產生，缺段落時不得發布。

情況表（每列一支測試；先紅後綠）：

正式版（`vX.Y.Z`；內容取自 `CHANGELOG.md` 的 dated 段落）
  F1  有 dated 段落                              -> 成功，段落原樣（逐位元組）進頁面
  F2  沒有該版本段落                              -> 失敗，說明原因，不產生輸出檔
  F3  段落是空的                                  -> 失敗
  F4  `changelog.d/` 還有未收斂 fragment          -> 失敗並列出檔名
  F5  版本不符（0.5.2 對 0.5.20，雙向）           -> 失敗（不得前綴比對）
  F6  `changelog.d/` 目錄不存在（collate 後常態） -> 成功
  F7  只有未標日期的 `## [0.5.2]`                 -> 失敗（Unreleased 類不算正式段落）
  F8  多行、反引號、`$`、引號、中文、程式碼區塊   -> 原樣保留
  F9  頁尾附固定安裝說明連結（指向該 tag）
  F10 內容超過 GitHub 上限                        -> 失敗（不得靜默截斷）
  F11 tag 格式不合法                              -> 失敗
  F12 CHANGELOG.md 不存在                         -> 失敗
  F13 `changelog.d/` 內非 fragment 的項目         -> 不算未收斂 fragment
  F14 與 policy 引擎 `extract_section` 結果一致   -> 同一份 CHANGELOG 逐版本相同
  F15 只靠標準函式庫（`python3 -S`）可執行        -> 發布 job 沒有 pip install
  F16 tag 規則與 `release_assets.TAG_RE` 相同

RC（`vX.Y.Z-rc.N`；內容取自 git 中的 `changelog.d/`，RC 階段不 collate）
  R1  第一個 RC                                   -> 明寫「這是本版的第一個 RC」
  R2  第二個 RC                                   -> 列出相對 rc.1 新增／修改的 fragment，未變者只在正式版摘要
  R3  第二個 RC 沒有新增 fragment                 -> 明寫沒有新增或修改
  R4  rc.N（N>1）找不到更低的 RC tag              -> 失敗，不假稱第一個 RC
  R5  上一個正式版：有／沒有                       -> 標出 tag／寫「尚無上一個正式版」
  R6  上一個正式版取數字最大且低於本版者           -> 0.5.10 > 0.5.9，忽略較高版本與 RC
  R7  其他版本的 RC tag 不當作上一個 RC
  R8  tag 尚不存在                                -> 預設失敗；加 --ref 可預覽
  R9  附加既有試裝說明                            -> 原樣接在變更之後
  R10 fragment 型別未知／缺 front matter          -> 失敗
  R11 RC 不需要 CHANGELOG 段落
  R12 特殊字元；摘要截斷後反引號仍成對
  R13 兩個 RC 之間被刪除的 fragment               -> 不列入
  R14 內容取自 git 物件而非工作樹

workflow／腳本接線
  W1  `--generate-notes` 不再出現在 release.yml 與 publish_rc_assets.sh
  W2  兩條正式發布路徑使用同一個產生步驟（逐字相同）並早於建立 Release
  W3  無 RC 路徑：實際以 bash 依序執行步驟，成功時 notes-file 內容即產生檔；缺段落時 gh 從未被呼叫
  W4  從 RC 轉正路徑：notes-file 指向同一個產生檔，且產生步驟早於 draft 建立
  W5  RC 發布腳本：產生器早於封裝與建立，notes-file 不是 RC-INSTALL.md
  W6  產生步驟不可被條件略過、不可 continue-on-error
"""
from __future__ import annotations

import os
import re
import shutil
import subprocess
import sys
from pathlib import Path
from typing import Any

import pytest
import yaml

pytestmark = [pytest.mark.posix_only]

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "rust" / "release_notes.py"
RELEASE_YML = ROOT / ".github" / "workflows" / "release.yml"
PUBLISH_RC = ROOT / "scripts" / "rust" / "publish_rc_assets.sh"
REPO_URL = "https://github.com/hamanpaul/serialwrap"
GITHUB_BODY_LIMIT = 125000


# ---------------------------------------------------------------- 共用輔助

def _run(*args: str | Path, cwd: Path | None = None, python_flags: tuple[str, ...] = ()) -> subprocess.CompletedProcess[str]:
    assert SCRIPT.is_file(), f"產生器不存在：{SCRIPT}"  # 避免「腳本不存在也算非零結束」使負向案例空過
    return subprocess.run(
        [sys.executable, *python_flags, str(SCRIPT), *map(str, args)],
        cwd=cwd, capture_output=True, text=True, timeout=60, check=False,
    )


def _changelog(*sections: tuple[str, str | None, str]) -> str:
    """sections: (版本, 日期或 None, 本文)；日期 None 表示未標日期的標題。"""
    out = ["# Changelog\n", "\n", "## [Unreleased]\n", "\n"]
    for version, date, body in sections:
        out.append(f"## [{version}] - {date}\n" if date else f"## [{version}]\n")
        out.append("\n")
        if body:
            out.append(body.rstrip("\n") + "\n")
            out.append("\n")
    return "".join(out)


def _formal_repo(tmp_path: Path, changelog: str | None, fragments: dict[str, str] | None = None,
                 *, make_dir: bool = True) -> Path:
    repo = tmp_path / "repo"
    repo.mkdir()
    if changelog is not None:
        (repo / "CHANGELOG.md").write_text(changelog, encoding="utf-8", newline="\n")
    if make_dir or fragments:
        (repo / "changelog.d").mkdir()
    for name, text in (fragments or {}).items():
        (repo / "changelog.d" / name).write_text(text, encoding="utf-8", newline="\n")
    return repo


def _frag(kind: str, body: str, scope: str | None = None) -> str:
    head = f"---\ntype: {kind}\n" + (f"scope: {scope}\n" if scope else "") + "---\n\n"
    return head + body + "\n"


SECTION_052 = "### Added\n- 新增 `serialwrap foo`：第一行\n  續行第二行\n\n### Fixed\n- 修正 bar"


def _notes(repo: Path, tag: str, tmp_path: Path, *extra: str) -> tuple[subprocess.CompletedProcess[str], Path]:
    out = tmp_path / "notes.md"
    result = _run("--repo", repo, "--tag", tag, "--out", out, *extra)
    return result, out


# ---------------------------------------------------------------- 正式版 F1-F16

@pytest.mark.process_rpc
def test_f1_formal_with_dated_section_embeds_section_verbatim(tmp_path: Path) -> None:
    repo = _formal_repo(tmp_path, _changelog(("0.5.2", "2026-12-24", SECTION_052), ("0.5.1", "2026-12-10", "### Added\n- 舊")))
    result, out = _notes(repo, "v0.5.2", tmp_path)
    assert result.returncode == 0, result.stderr
    text = out.read_text(encoding="utf-8")
    assert SECTION_052 in text
    assert "舊" not in text and "0.5.1" not in text


@pytest.mark.process_rpc
def test_f2_formal_without_section_fails_before_writing(tmp_path: Path) -> None:
    repo = _formal_repo(tmp_path, _changelog(("0.5.1", "2026-12-10", "### Added\n- 舊")))
    result, out = _notes(repo, "v0.5.2", tmp_path)
    assert result.returncode != 0
    assert "0.5.2" in result.stderr and "CHANGELOG" in result.stderr
    assert not out.exists()


@pytest.mark.process_rpc
def test_f3_formal_empty_section_fails(tmp_path: Path) -> None:
    repo = _formal_repo(tmp_path, _changelog(("0.5.2", "2026-12-24", ""), ("0.5.1", "2026-12-10", "### Added\n- 舊")))
    result, out = _notes(repo, "v0.5.2", tmp_path)
    assert result.returncode != 0
    assert "空" in result.stderr
    assert not out.exists()


@pytest.mark.process_rpc
def test_f4_formal_remaining_fragments_fail_and_are_listed(tmp_path: Path) -> None:
    repo = _formal_repo(
        tmp_path, _changelog(("0.5.2", "2026-12-24", SECTION_052)),
        {"357-a.md": _frag("change", "甲"), "358-b.md": _frag("fix", "乙")},
    )
    result, out = _notes(repo, "v0.5.2", tmp_path)
    assert result.returncode != 0
    assert "357-a.md" in result.stderr and "358-b.md" in result.stderr
    assert "collate" in result.stderr
    assert not out.exists()


@pytest.mark.process_rpc
@pytest.mark.parametrize(
    ("section_version", "tag"),
    [("0.5.20", "v0.5.2"), ("0.5.2", "v0.5.20"), ("0.5.2", "v0.5.21"), ("1.5.2", "v0.5.2")],
)
def test_f5_formal_version_must_match_exactly(tmp_path: Path, section_version: str, tag: str) -> None:
    repo = _formal_repo(tmp_path, _changelog((section_version, "2026-12-24", SECTION_052)))
    result, out = _notes(repo, tag, tmp_path)
    assert result.returncode != 0
    assert not out.exists()


@pytest.mark.process_rpc
def test_f6_formal_missing_changelog_d_directory_is_fine(tmp_path: Path) -> None:
    repo = _formal_repo(tmp_path, _changelog(("0.5.2", "2026-12-24", SECTION_052)), make_dir=False)
    assert not (repo / "changelog.d").exists()
    result, _ = _notes(repo, "v0.5.2", tmp_path)
    assert result.returncode == 0, result.stderr


@pytest.mark.process_rpc
def test_f7_formal_undated_heading_is_not_a_release_section(tmp_path: Path) -> None:
    repo = _formal_repo(tmp_path, _changelog(("0.5.2", None, SECTION_052)))
    result, out = _notes(repo, "v0.5.2", tmp_path)
    assert result.returncode != 0
    assert not out.exists()


@pytest.mark.process_rpc
def test_f8_formal_special_characters_are_preserved(tmp_path: Path) -> None:
    body = (
        "### Fixed\n"
        "- 反引號 `cmd` 與 ``雙反引號``、$HOME、${VAR:-x}、$(whoami)、\"雙引號\"、'單引號'、\\n 反斜線、100% 與 !bang\n"
        "  續行：中文，全形標點。\n"
        "\n"
        "  ```bash\n"
        "  echo \"$(date)\" | tee `x`\n"
        "  ```\n"
        "\n"
        "### Security\n"
        "- <b>tag</b> & &amp; | 表格 | 管線"
    )
    repo = _formal_repo(tmp_path, _changelog(("0.5.2", "2026-12-24", body)))
    result, out = _notes(repo, "v0.5.2", tmp_path)
    assert result.returncode == 0, result.stderr
    assert body in out.read_text(encoding="utf-8")


@pytest.mark.process_rpc
def test_f9_formal_page_links_install_guide_at_the_tag(tmp_path: Path) -> None:
    repo = _formal_repo(tmp_path, _changelog(("0.5.2", "2026-12-24", SECTION_052)))
    result, out = _notes(repo, "v0.5.2", tmp_path)
    assert result.returncode == 0, result.stderr
    text = out.read_text(encoding="utf-8")
    assert text.index(SECTION_052) < text.index("## 安裝說明")
    assert f"{REPO_URL}/blob/v0.5.2/docs/rust-refactor/stage2-release-install.md" in text
    assert f"{REPO_URL}/blob/v0.5.2/CHANGELOG.md" in text


PAGE_END = "<!-- release-page-end -->"


@pytest.mark.process_rpc
def test_f17_formal_page_stops_at_the_marker_and_links_the_full_changelog(tmp_path: Path) -> None:
    details = "### Added\n" + "- 逐項內容" * 40000  # 逐項變更本身超過 GitHub 上限也不影響摘要頁
    section = f"### 重點\n\n- 摘要\n\n{PAGE_END}\n\n{details}"
    repo = _formal_repo(tmp_path, _changelog(("0.5.2", "2026-12-24", section)))
    result, out = _notes(repo, "v0.5.2", tmp_path)
    assert result.returncode == 0, result.stderr
    text = out.read_text(encoding="utf-8")
    assert "- 摘要" in text and "逐項內容" not in text and PAGE_END not in text
    assert f"逐項變更與完整變更歷史：[CHANGELOG.md]({REPO_URL}/blob/v0.5.2/CHANGELOG.md)" in text


@pytest.mark.process_rpc
@pytest.mark.parametrize(
    "section",
    [f"{PAGE_END}\n\n### Added\n- x", f"### 重點\n- a\n\n{PAGE_END}\n- b\n{PAGE_END}\n- c"],
    ids=["no-summary", "duplicate-marker"],
)
def test_f18_formal_ambiguous_marker_fails_before_writing(tmp_path: Path, section: str) -> None:
    repo = _formal_repo(tmp_path, _changelog(("0.5.2", "2026-12-24", section)))
    result, out = _notes(repo, "v0.5.2", tmp_path)
    assert result.returncode != 0 and PAGE_END in result.stderr
    assert not out.exists()


@pytest.mark.process_rpc
def test_f10_formal_body_over_github_limit_fails_instead_of_truncating(tmp_path: Path) -> None:
    big = "### Added\n" + "".join(f"- 項目 {i}：" + "字" * 90 + "\n" for i in range(1500))
    assert len(big) > GITHUB_BODY_LIMIT
    repo = _formal_repo(tmp_path, _changelog(("0.5.2", "2026-12-24", big)))
    result, out = _notes(repo, "v0.5.2", tmp_path)
    assert result.returncode != 0
    assert "125000" in result.stderr
    assert not out.exists()


@pytest.mark.process_rpc
@pytest.mark.parametrize("tag", ["0.5.2", "v0.5", "v0.5.2-beta.1", "v0.5.2-rc.0", "v0.5.2-rc.1x", "v0.5.2.1", ""])
def test_f11_invalid_tag_is_rejected(tmp_path: Path, tag: str) -> None:
    repo = _formal_repo(tmp_path, _changelog(("0.5.2", "2026-12-24", SECTION_052)))
    result, out = _notes(repo, tag, tmp_path)
    assert result.returncode != 0
    assert not out.exists()


@pytest.mark.process_rpc
def test_f12_formal_missing_changelog_file_fails(tmp_path: Path) -> None:
    repo = _formal_repo(tmp_path, None)
    result, out = _notes(repo, "v0.5.2", tmp_path)
    assert result.returncode != 0
    assert "CHANGELOG.md" in result.stderr
    assert not out.exists()


@pytest.mark.process_rpc
def test_f13_formal_ignores_entries_that_are_not_fragments(tmp_path: Path) -> None:
    repo = _formal_repo(tmp_path, _changelog(("0.5.2", "2026-12-24", SECTION_052)))
    (repo / "changelog.d" / ".gitkeep").write_text("", encoding="utf-8")
    (repo / "changelog.d" / "notes.txt").write_text("x", encoding="utf-8")
    (repo / "changelog.d" / "nested").mkdir()
    (repo / "changelog.d" / "nested" / "deep.md").write_text(_frag("fix", "深"), encoding="utf-8")
    result, _ = _notes(repo, "v0.5.2", tmp_path)
    assert result.returncode == 0, result.stderr


@pytest.mark.process_rpc
def test_f14_formal_section_equals_policy_engine_extract(tmp_path: Path) -> None:
    changelog_mod = pytest.importorskip("policy_check.changelog")
    text = (ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
    versions = re.findall(r"(?m)^##\s+\[(\d+\.\d+\.\d+)\]\s+-\s+\d", text)
    assert versions, "CHANGELOG.md 應至少有一個 dated 段落"
    repo = tmp_path / "repo"
    repo.mkdir()
    (repo / "CHANGELOG.md").write_text(text, encoding="utf-8", newline="\n")
    for version in versions:
        expected = changelog_mod.extract_section(text, version)
        if f"\n{PAGE_END}\n" in expected:  # 有標記的版本，頁面只放標記之前的摘要
            expected = expected.split(f"\n{PAGE_END}\n", 1)[0].strip()
        result, out = _notes(repo, f"v{version}", tmp_path)
        if len(expected) + 2000 > GITHUB_BODY_LIMIT:
            assert result.returncode != 0, f"{version} 超過上限時必須失敗"
            continue
        assert result.returncode == 0, f"{version}: {result.stderr}"
        assert expected in out.read_text(encoding="utf-8"), version
        out.unlink()


@pytest.mark.process_rpc
def test_f15_generator_runs_with_standard_library_only(tmp_path: Path) -> None:
    repo = _formal_repo(tmp_path, _changelog(("0.5.2", "2026-12-24", SECTION_052)))
    out = tmp_path / "notes.md"
    result = _run("--repo", repo, "--tag", "v0.5.2", "--out", out, python_flags=("-S",))
    assert result.returncode == 0, result.stderr
    assert SECTION_052 in out.read_text(encoding="utf-8")
    source = SCRIPT.read_text(encoding="utf-8")
    assert not re.search(r"(?m)^\s*(import|from)\s+(yaml|policy_check|release_assets)\b", source)


@pytest.mark.memory_only
def test_f16_tag_rule_is_identical_to_release_assets() -> None:
    sys.path.insert(0, str(ROOT / "scripts" / "rust"))
    try:
        import release_assets
        import release_notes
    finally:
        sys.path.pop(0)
    assert release_notes.TAG_RE.pattern == release_assets.TAG_RE.pattern


# ---------------------------------------------------------------- RC R1-R14

def _git(repo: Path, *args: str) -> str:
    return subprocess.run(["git", *args], cwd=repo, check=True, capture_output=True, text=True).stdout.strip()


def _commit(repo: Path, message: str = "c") -> str:
    _git(repo, "add", "-A")
    subprocess.run(
        ["git", "-c", "user.name=測試", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false",
         "commit", "-q", "--allow-empty", "-m", message],
        cwd=repo, check=True, capture_output=True,
    )
    return _git(repo, "rev-parse", "HEAD")


def _tag(repo: Path, name: str) -> None:
    _git(repo, "tag", name)


def _rc_repo(tmp_path: Path) -> Path:
    repo = tmp_path / "rcrepo"
    repo.mkdir()
    _git(repo, "init", "-q", "-b", "main")
    (repo / "changelog.d").mkdir()
    (repo / "CHANGELOG.md").write_text(_changelog(), encoding="utf-8")
    return repo


def _put(repo: Path, name: str, kind: str, body: str, scope: str | None = None) -> None:
    (repo / "changelog.d" / name).write_text(_frag(kind, body, scope), encoding="utf-8", newline="\n")


def _section(text: str, heading_prefix: str) -> str:
    """取出以 `## <heading_prefix>` 開頭的區段（到下一個 `## ` 為止）。"""
    match = re.search(rf"(?m)^## {re.escape(heading_prefix)}.*$", text)
    assert match, f"找不到區段 {heading_prefix!r}：\n{text}"
    rest = text[match.end():]
    nxt = re.search(r"(?m)^## ", rest)
    return rest[: nxt.start()] if nxt else rest


PREV_RC_HEADING = "相對上一個 RC"
PREV_FORMAL_HEADING = "相對上一個正式版"


@pytest.mark.process_rpc
def test_r1_first_rc_says_so_and_lists_all_fragments_against_last_formal(tmp_path: Path) -> None:
    repo = _rc_repo(tmp_path)
    _put(repo, "357-a.md", "change", "甲變更", "release")
    _commit(repo, "formal-0.5.1")
    _tag(repo, "v0.5.1")
    _put(repo, "400-b.md", "feat", "乙新增", "cli")
    _put(repo, "401-c.md", "fix", "丙修正")
    _commit(repo, "work")
    _tag(repo, "v0.5.2-rc.1")
    result, out = _notes(repo, "v0.5.2-rc.1", tmp_path)
    assert result.returncode == 0, result.stderr
    text = out.read_text(encoding="utf-8")
    assert "這是本版的第一個 RC" in _section(text, PREV_RC_HEADING)
    summary = _section(text, PREV_FORMAL_HEADING)
    assert "v0.5.1" in text
    for needle in ("甲變更", "乙新增", "丙修正", "400-b.md"):
        assert needle in summary


@pytest.mark.process_rpc
def test_r2_second_rc_lists_added_and_modified_fragments_since_previous_rc(tmp_path: Path) -> None:
    repo = _rc_repo(tmp_path)
    _put(repo, "100-same.md", "feat", "未變動項目")
    _put(repo, "101-edit.md", "fix", "舊內容")
    _commit(repo, "rc1")
    _tag(repo, "v0.5.2-rc.1")
    _put(repo, "101-edit.md", "fix", "修改後內容")
    _put(repo, "102-new.md", "feat", "新增項目")
    _commit(repo, "rc2")
    _tag(repo, "v0.5.2-rc.2")
    result, out = _notes(repo, "v0.5.2-rc.2", tmp_path)
    assert result.returncode == 0, result.stderr
    text = out.read_text(encoding="utf-8")
    since = _section(text, PREV_RC_HEADING)
    assert "v0.5.2-rc.1" in text
    assert "修改後內容" in since and "新增項目" in since
    assert "未變動項目" not in since and "舊內容" not in since
    assert "第一個 RC" not in text
    summary = _section(text, PREV_FORMAL_HEADING)
    assert "未變動項目" in summary and "修改後內容" in summary and "新增項目" in summary


@pytest.mark.process_rpc
def test_r3_second_rc_without_new_fragments_says_so(tmp_path: Path) -> None:
    repo = _rc_repo(tmp_path)
    _put(repo, "100-a.md", "feat", "甲")
    _commit(repo, "rc1")
    _tag(repo, "v0.5.2-rc.1")
    _commit(repo, "rc2 without fragment change")
    _tag(repo, "v0.5.2-rc.2")
    result, out = _notes(repo, "v0.5.2-rc.2", tmp_path)
    assert result.returncode == 0, result.stderr
    since = _section(out.read_text(encoding="utf-8"), PREV_RC_HEADING)
    assert "沒有新增或修改的 changelog fragment" in since
    assert "甲" not in since


@pytest.mark.process_rpc
def test_r4_rc_n_without_lower_rc_tag_fails_instead_of_claiming_first(tmp_path: Path) -> None:
    repo = _rc_repo(tmp_path)
    _put(repo, "100-a.md", "feat", "甲")
    _commit(repo, "rc2")
    _tag(repo, "v0.5.2-rc.2")
    result, out = _notes(repo, "v0.5.2-rc.2", tmp_path)
    assert result.returncode != 0
    assert "rc.1" in result.stderr or "上一個 RC" in result.stderr
    assert not out.exists()


@pytest.mark.process_rpc
def test_r5_previous_formal_release_is_named_or_reported_absent(tmp_path: Path) -> None:
    repo = _rc_repo(tmp_path)
    _put(repo, "100-a.md", "feat", "甲")
    _commit(repo, "rc1")
    _tag(repo, "v0.5.2-rc.1")
    result, out = _notes(repo, "v0.5.2-rc.1", tmp_path)
    assert result.returncode == 0, result.stderr
    assert "尚無上一個正式版" in out.read_text(encoding="utf-8")
    _tag(repo, "v0.5.1")
    out.unlink()
    result, out = _notes(repo, "v0.5.2-rc.1", tmp_path)
    assert result.returncode == 0, result.stderr
    text = out.read_text(encoding="utf-8")
    assert "尚無上一個正式版" not in text
    assert f"{PREV_FORMAL_HEADING}（v0.5.1）" in text


@pytest.mark.process_rpc
def test_r6_previous_formal_is_numerically_highest_below_current(tmp_path: Path) -> None:
    repo = _rc_repo(tmp_path)
    _put(repo, "100-a.md", "feat", "甲")
    _commit(repo, "base")
    for name in ("v0.5.9", "v0.5.10", "v0.4.9", "v0.5.2", "v0.6.0", "v0.5.10-rc.1", "v0.5.2-rc.1"):
        _tag(repo, name)
    _tag(repo, "v0.5.11-rc.1")
    # 目前版本 0.5.12：上一個正式版是 0.5.10（不是字串序最大的 0.5.9，也不是較高的 0.6.0）
    _commit(repo, "rc")
    _tag(repo, "v0.5.12-rc.1")
    result, out = _notes(repo, "v0.5.12-rc.1", tmp_path)
    assert result.returncode == 0, result.stderr
    text = out.read_text(encoding="utf-8")
    assert f"{PREV_FORMAL_HEADING}（v0.5.10）" in text
    assert "v0.6.0" not in text


@pytest.mark.process_rpc
def test_r7_rc_tags_of_other_versions_are_not_previous_rc(tmp_path: Path) -> None:
    repo = _rc_repo(tmp_path)
    _put(repo, "100-a.md", "feat", "甲")
    _commit(repo, "x")
    _tag(repo, "v0.5.1-rc.2")
    _tag(repo, "v0.5.20-rc.1")
    _commit(repo, "y")
    _tag(repo, "v0.5.2-rc.1")
    result, out = _notes(repo, "v0.5.2-rc.1", tmp_path)
    assert result.returncode == 0, result.stderr
    assert "這是本版的第一個 RC" in out.read_text(encoding="utf-8")


@pytest.mark.process_rpc
def test_r8_missing_tag_requires_explicit_ref_for_preview(tmp_path: Path) -> None:
    repo = _rc_repo(tmp_path)
    _put(repo, "100-a.md", "feat", "預覽甲")
    _commit(repo, "head")
    result, out = _notes(repo, "v0.5.2-rc.1", tmp_path)
    assert result.returncode != 0
    assert "--ref" in result.stderr
    assert not out.exists()
    result, out = _notes(repo, "v0.5.2-rc.1", tmp_path, "--ref", "HEAD")
    assert result.returncode == 0, result.stderr
    assert "預覽甲" in out.read_text(encoding="utf-8")


@pytest.mark.process_rpc
def test_r9_rc_appends_the_install_guide_verbatim_after_the_changes(tmp_path: Path) -> None:
    repo = _rc_repo(tmp_path)
    _put(repo, "100-a.md", "feat", "甲")
    _commit(repo, "rc1")
    _tag(repo, "v0.5.2-rc.1")
    guide = tmp_path / "guide.md"
    guide_text = "# 試裝說明\n\n```bash\ncurl \"$URL\" | sh `x`\n```\n\n已知問題：中文 $HOME\n"
    guide.write_text(guide_text, encoding="utf-8", newline="\n")
    result, out = _notes(repo, "v0.5.2-rc.1", tmp_path, "--append-file", str(guide))
    assert result.returncode == 0, result.stderr
    text = out.read_text(encoding="utf-8")
    assert guide_text in text
    assert text.index(PREV_FORMAL_HEADING) < text.index(guide_text)


@pytest.mark.process_rpc
@pytest.mark.parametrize(
    "fragment",
    ["---\ntype: bogus\n---\n\n內容\n", "沒有 front matter 的內容\n", "---\ntype: fix\n---\n\n\n", "---\nscope: x\n---\n\n內容\n"],
)
def test_r10_malformed_fragment_fails_like_collate_would(tmp_path: Path, fragment: str) -> None:
    repo = _rc_repo(tmp_path)
    (repo / "changelog.d" / "100-bad.md").write_text(fragment, encoding="utf-8")
    _commit(repo, "rc1")
    _tag(repo, "v0.5.2-rc.1")
    result, out = _notes(repo, "v0.5.2-rc.1", tmp_path)
    assert result.returncode != 0
    assert "100-bad.md" in result.stderr
    assert not out.exists()


@pytest.mark.process_rpc
def test_r11_rc_does_not_need_a_changelog_section(tmp_path: Path) -> None:
    repo = _rc_repo(tmp_path)
    assert "0.5.2" not in (repo / "CHANGELOG.md").read_text(encoding="utf-8")
    _put(repo, "100-a.md", "feat", "甲")
    _commit(repo, "rc1")
    _tag(repo, "v0.5.2-rc.1")
    result, _ = _notes(repo, "v0.5.2-rc.1", tmp_path)
    assert result.returncode == 0, result.stderr


@pytest.mark.process_rpc
def test_r12_special_characters_survive_and_truncated_summary_keeps_backticks_paired(tmp_path: Path) -> None:
    repo = _rc_repo(tmp_path)
    _put(repo, "100-a.md", "fix", "含 `反引號`、$HOME、\"引號\"、中文，與 $(whoami) 原樣顯示。\n\n第二段不應出現在摘要")
    _put(repo, "101-long.md", "fix", "`" + "長" * 400 + "` 結尾")
    _commit(repo, "rc1")
    _tag(repo, "v0.5.2-rc.1")
    result, out = _notes(repo, "v0.5.2-rc.1", tmp_path)
    assert result.returncode == 0, result.stderr
    text = out.read_text(encoding="utf-8")
    assert "含 `反引號`、$HOME、\"引號\"、中文，與 $(whoami) 原樣顯示。" in text
    assert "第二段不應出現在摘要" not in text
    for line in text.splitlines():
        if "101-long.md" in line:
            body = line.split("（", 1)[0]
            assert body.count("`") % 2 == 0, line
            assert "…" in line
            assert len(line) < 600


@pytest.mark.process_rpc
def test_r13_fragments_deleted_between_rcs_are_not_listed(tmp_path: Path) -> None:
    repo = _rc_repo(tmp_path)
    _put(repo, "100-gone.md", "feat", "已收斂的舊項目")
    _commit(repo, "rc1")
    _tag(repo, "v0.5.2-rc.1")
    (repo / "changelog.d" / "100-gone.md").unlink()
    _put(repo, "101-new.md", "fix", "新項目")
    _commit(repo, "rc2")
    _tag(repo, "v0.5.2-rc.2")
    result, out = _notes(repo, "v0.5.2-rc.2", tmp_path)
    assert result.returncode == 0, result.stderr
    text = out.read_text(encoding="utf-8")
    assert "已收斂的舊項目" not in text
    assert "新項目" in _section(text, PREV_RC_HEADING)


@pytest.mark.process_rpc
def test_r14_rc_reads_git_objects_not_the_working_tree(tmp_path: Path) -> None:
    repo = _rc_repo(tmp_path)
    _put(repo, "100-a.md", "feat", "已提交內容")
    _commit(repo, "rc1")
    _tag(repo, "v0.5.2-rc.1")
    _put(repo, "100-a.md", "feat", "工作樹未提交的修改")
    _put(repo, "999-untracked.md", "feat", "未追蹤項目")
    result, out = _notes(repo, "v0.5.2-rc.1", tmp_path)
    assert result.returncode == 0, result.stderr
    text = out.read_text(encoding="utf-8")
    assert "已提交內容" in text
    assert "工作樹未提交的修改" not in text and "未追蹤項目" not in text


# ---------------------------------------------------------------- workflow／腳本接線 W1-W6

def _doc() -> dict[str, Any]:
    with RELEASE_YML.open(encoding="utf-8") as handle:
        return yaml.safe_load(handle)


def _find(steps: list[dict[str, Any]], needle: str) -> int:
    hits = [i for i, step in enumerate(steps) if needle in str(step.get("run", ""))]
    assert len(hits) == 1, f"應恰有一個含 {needle!r} 的步驟：{hits}"
    return hits[0]


def _notes_step(steps: list[dict[str, Any]]) -> dict[str, Any]:
    return steps[_find(steps, "release_notes.py")]


PUBLISH = "publish"
PROMOTE = "promote-rc-assets"


@pytest.mark.memory_only
def test_w1_generate_notes_flag_is_gone() -> None:
    assert "--generate-notes" not in RELEASE_YML.read_text(encoding="utf-8")
    assert "--generate-notes" not in PUBLISH_RC.read_text(encoding="utf-8")


@pytest.mark.memory_only
def test_w2_both_formal_paths_use_the_same_generator_step_before_creating_the_release() -> None:
    jobs = _doc()["jobs"]
    publish_steps = jobs[PUBLISH]["steps"]
    promote_steps = jobs[PROMOTE]["steps"]
    publish_gen, promote_gen = _notes_step(publish_steps), _notes_step(promote_steps)
    assert publish_gen["run"] == promote_gen["run"]
    assert publish_gen.get("env") == promote_gen.get("env")
    assert publish_gen["name"] == promote_gen["name"]
    assert publish_gen["env"]["TAG_NAME"] == "${{ github.ref_name }}"
    assert '--tag "$TAG_NAME"' in publish_gen["run"] and "--out" in publish_gen["run"]
    assert _find(publish_steps, "release_notes.py") < _find(publish_steps, "gh release create")
    assert _find(promote_steps, "release_notes.py") < _find(promote_steps, "gh release create")
    # 產生步驟也早於下載／驗證 RC 資產：內容不合格時連資產都不必下載
    assert _find(promote_steps, "release_notes.py") < _find(promote_steps, "release_promote_guard.py")
    # 產生步驟不下載、不建置、不寫入 GitHub
    assert not re.search(r"\bgh\b|pip install|cargo|build", publish_gen["run"])


def _fake_gh(bin_dir: Path, log_dir: Path) -> None:
    bin_dir.mkdir(parents=True)
    script = bin_dir / "gh"
    script.write_text(
        "#!/usr/bin/env bash\n"
        f'echo "$*" >> "{log_dir}/gh.log"\n'
        'if [ "$1 $2" = "release view" ]; then exit 1; fi\n'
        'if [ "$1 $2" = "release create" ]; then\n'
        '  prev=""; for a in "$@"; do\n'
        f'    if [ "$prev" = "--notes-file" ]; then cp "$a" "{log_dir}/notes-at-create.md"; fi\n'
        '    prev="$a"; done\n'
        "fi\n"
        "exit 0\n",
        encoding="utf-8",
    )
    script.chmod(0o755)


def _run_steps_like_actions(steps: list[dict[str, Any]], names: list[str], cwd: Path, env: dict[str, str]) -> list[int]:
    """依序以 `bash -e` 執行指定步驟；步驟失敗即停止（與 Actions job 相同）。"""
    codes: list[int] = []
    for name in names:
        step = next(s for s in steps if s.get("name") == name)
        step_env = dict(env)
        for key, value in (step.get("env") or {}).items():
            if "${{" not in str(value):
                step_env[key] = str(value)
        proc = subprocess.run(["bash", "-e", "-c", step["run"]], cwd=cwd, env=step_env, capture_output=True, text=True, timeout=60)
        codes.append(proc.returncode)
        if proc.returncode != 0:
            break
    return codes


def _clean_path(bin_dir: Path) -> str:
    kept = [p for p in os.environ.get("PATH", "").split(":") if p and not p.startswith("/mnt/")]
    return ":".join([str(bin_dir), *kept])


def _publish_env(tmp_path: Path, repo: Path, tag: str) -> dict[str, str]:
    runner_temp = tmp_path / "runner"
    runner_temp.mkdir(exist_ok=True)
    bin_dir = tmp_path / "bin"
    log_dir = tmp_path / "log"
    log_dir.mkdir(exist_ok=True)
    _fake_gh(bin_dir, log_dir)
    (repo / "scripts" / "rust").mkdir(parents=True, exist_ok=True)
    shutil.copy2(SCRIPT, repo / "scripts" / "rust" / "release_notes.py")
    return {"PATH": _clean_path(bin_dir), "RUNNER_TEMP": str(runner_temp), "TAG_NAME": tag, "GH_TOKEN": "x", "HOME": str(tmp_path)}


@pytest.mark.process_rpc
def test_w3_publish_path_hands_the_generated_file_to_gh_and_never_calls_gh_when_generation_fails(tmp_path: Path) -> None:
    steps = _doc()["jobs"][PUBLISH]["steps"]
    gen_name = _notes_step(steps)["name"]
    create_name = steps[_find(steps, "gh release create")]["name"]

    good_root = tmp_path / "good"
    good_root.mkdir()
    good = _formal_repo(good_root, _changelog(("0.5.2", "2026-12-24", SECTION_052)))
    env = _publish_env(good_root, good, "v0.5.2")
    assert _run_steps_like_actions(steps, [gen_name, create_name], good, env) == [0, 0]
    log = (tmp_path / "good" / "log" / "gh.log").read_text(encoding="utf-8")
    assert "release create v0.5.2" in log and "--notes-file" in log and "--generate-notes" not in log
    handed = (tmp_path / "good" / "log" / "notes-at-create.md").read_text(encoding="utf-8")
    assert SECTION_052 in handed

    bad_root = tmp_path / "bad"
    bad_root.mkdir()
    bad = _formal_repo(bad_root, _changelog(("0.5.1", "2026-12-10", "### Added\n- 舊")))
    env = _publish_env(bad_root, bad, "v0.5.2")
    codes = _run_steps_like_actions(steps, [gen_name, create_name], bad, env)
    assert len(codes) == 1 and codes[0] != 0
    assert not (bad_root / "log" / "gh.log").exists(), "產生失敗時不得呼叫 gh"

    frag_root = tmp_path / "frag"
    frag_root.mkdir()
    frag = _formal_repo(frag_root, _changelog(("0.5.2", "2026-12-24", SECTION_052)), {"1-x.md": _frag("fix", "漏收斂")})
    env = _publish_env(frag_root, frag, "v0.5.2")
    codes = _run_steps_like_actions(steps, [gen_name, create_name], frag, env)
    assert len(codes) == 1 and codes[0] != 0
    assert not (frag_root / "log" / "gh.log").exists()


@pytest.mark.memory_only
def test_w4_promote_path_hands_the_same_generated_file_to_the_draft_release() -> None:
    steps = _doc()["jobs"][PROMOTE]["steps"]
    gen = _notes_step(steps)
    out_match = re.search(r'--out\s+"(\$RUNNER_TEMP/[^"]+)"', gen["run"])
    assert out_match, gen["run"]
    create_run = steps[_find(steps, "gh release create")]["run"]
    assert f'--notes-file "{out_match.group(1)}"' in create_run
    assert "--draft" in create_run and "--generate-notes" not in create_run
    # 與無 RC 路徑使用同一個檔案位置
    publish_steps = _doc()["jobs"][PUBLISH]["steps"]
    publish_create = publish_steps[_find(publish_steps, "gh release create")]["run"]
    assert f'--notes-file "{out_match.group(1)}"' in publish_create


@pytest.mark.memory_only
def test_w5_rc_publish_tool_generates_notes_before_packaging_and_does_not_use_the_asset_as_notes() -> None:
    tool = PUBLISH_RC.read_text(encoding="utf-8")
    gen = tool.index("release_notes.py")
    assert gen < tool.index("prepare-rc-assets") < tool.index("gh release create")
    create = tool[tool.index('gh release create "$TAG"'):]
    assert '--notes-file "$NOTES"' in create
    assert '--notes-file "$OUT/RC-INSTALL.md"' not in tool
    assert "--append-file" in tool[gen: tool.index("prepare-rc-assets")]


@pytest.mark.memory_only
def test_w6_generator_step_cannot_be_skipped_or_ignored_on_failure() -> None:
    for job in (PUBLISH, PROMOTE):
        step = _notes_step(_doc()["jobs"][job]["steps"])
        assert "if" not in step and "continue-on-error" not in step
        assert "shell" not in step or "bash" in step["shell"]
