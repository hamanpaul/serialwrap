"""發布執行檔連結設定核對的「實跑」測試（v053 裁決「執行檔瘦身」R8；審查 V053-16bb798-1、-3）。

tests/test_release_link_profile.py 是純函式與文字面的守門（memory_only、core_portable）；本檔實際執行外部工具，所以是 posix_only：

1. `scripts/rust/check_link_profile.py --debug-file`：除錯符號檔（`objcopy --compress-debug-sections=zlib` 之後 zlib 壓縮過）
   內含工作樹路徑（DW_AT_comp_dir）時要被擋下；樣本由 rustc 與 objcopy 真的產生，不是手寫位元組——手寫的未壓縮樣本會讓
   「直接掃原始位元組」的錯誤實作也通過，真正的檔案卻漏檢。
2. `scripts/rust/check_reproducible_build.sh`：在 tmp_path 的小型 Git 儲存庫上實跑（以假的 mkbundle.sh 代替真的建置，
   但假的 mkbundle.sh 與真的一樣要求乾淨的 Git 工作樹）；`git archive` 展開的目錄沒有 .git，真的 mkbundle.sh 會以 exit 3 拒收。
"""
from __future__ import annotations

import os
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
pytestmark = [pytest.mark.posix_only, pytest.mark.process_rpc]

CHECKER = ROOT / "scripts/rust/check_link_profile.py"
REPRO = ROOT / "scripts/rust/check_reproducible_build.sh"


def _require_tools(*names: str) -> None:
    """缺工具時略過；`SW_REQUIRE_CARGO=1`（CI）時失敗，不得以略過代替證據。"""
    for name in names:
        if shutil.which(name) is None:
            if os.environ.get("SW_REQUIRE_CARGO") == "1":
                pytest.fail(f"SW_REQUIRE_CARGO=1 但找不到 {name}（證據不足，非 PASS）")
            pytest.skip(f"{name} 不存在（證據不足，非 PASS）")


def _run(cmd: list[str], **kwargs) -> subprocess.CompletedProcess:
    return subprocess.run(cmd, capture_output=True, text=True, check=False, **kwargs)


def _compile_with_debug_info(work: Path, *rustc_flags: str) -> Path:
    """在 work 目錄以 rustc 編一支帶除錯資訊的小程式（comp_dir ＝ work），回傳 zlib 壓縮過的分離符號檔路徑。"""
    _require_tools("rustc", "objcopy")
    work.mkdir(parents=True)
    (work / "main.rs").write_text("fn main() { println!(\"hi\"); }\n", encoding="utf-8")
    built = _run(["rustc", "-C", "debuginfo=1", "-C", "opt-level=0", *rustc_flags, "main.rs", "-o", "prog"], cwd=work)
    assert built.returncode == 0, built.stderr
    debug = work / "prog.debug"
    split = _run(["objcopy", "--only-keep-debug", "--compress-debug-sections=zlib", str(work / "prog"), str(debug)])
    assert split.returncode == 0, split.stderr
    return debug


def _check_debug(debug: Path, *forbid: Path) -> subprocess.CompletedProcess:
    cmd = [sys.executable, "-I", "-B", str(CHECKER), "--platform", "linux", "--debug-file", str(debug)]
    for path in forbid:
        cmd += ["--forbid-path", str(path)]
    return _run(cmd)


def test_debug_file_with_the_workspace_path_is_rejected(tmp_path: Path):
    work = (tmp_path / "ws").resolve()
    debug = _compile_with_debug_info(work)
    # 前提：樣本確實是壓縮過的——原始位元組裡找不到路徑，只有解壓後才有；直接掃原始位元組的實作會在這裡漏檢。
    assert str(work).encode() not in debug.read_bytes()
    result = _check_debug(debug, work)
    assert result.returncode == 1, result.stdout + result.stderr
    assert str(work) in result.stderr
    assert "prog.debug" in result.stderr


def test_debug_file_built_with_remap_path_prefix_is_accepted(tmp_path: Path):
    work = (tmp_path / "ws").resolve()
    debug = _compile_with_debug_info(work, f"--remap-path-prefix={work}=/workspace")
    result = _check_debug(debug, work)
    assert result.returncode == 0, result.stdout + result.stderr
    assert "OK" in result.stdout


def test_checker_needs_at_least_one_binary_or_debug_file():
    result = _run([sys.executable, "-I", "-B", str(CHECKER), "--platform", "linux"])
    assert result.returncode == 2, result.stdout + result.stderr


# ------------------------------------------------------------------ check_reproducible_build.sh

GIT_ENV = {
    "GIT_AUTHOR_NAME": "t",
    "GIT_AUTHOR_EMAIL": "t@example.invalid",
    "GIT_COMMITTER_NAME": "t",
    "GIT_COMMITTER_EMAIL": "t@example.invalid",
}

# 與真的 mkbundle.sh 的 require_clean_release_source 相同的前置條件：要有可核對的 Git 工作樹，且乾淨。
STUB_MKBUNDLE = r"""#!/usr/bin/env bash
set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
status="$(git -C "$root" status --porcelain --untracked-files=all)" || {
  echo "mkbundle.sh: 正式候選需要可核對的 Git 工作樹" >&2; exit 3;
}
[[ -z "$status" ]] || { echo "mkbundle.sh: 正式候選需要乾淨工作樹" >&2; exit 3; }
out="" sym=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --out) out="$2"; shift 2 ;;
    --symbols-out) sym="$2"; shift 2 ;;
    *) shift ;;
  esac
done
mkdir -p "$out/versions/9.9.9/bin" "$sym"
printf 'bin %s\n' "$(git -C "$root" rev-parse HEAD)" > "$out/versions/9.9.9/bin/serialwrap"
printf 'dbg %s\n' "@MARK@" > "$sym/serialwrap.debug"
"""


def _small_repo(tmp_path: Path, mark: str) -> Path:
    repo = tmp_path / "repo"
    scripts = repo / "scripts" / "rust"
    scripts.mkdir(parents=True)
    shutil.copy(REPRO, scripts / "check_reproducible_build.sh")
    stub = scripts / "mkbundle.sh"
    stub.write_text(STUB_MKBUNDLE.replace("@MARK@", mark), encoding="utf-8")
    stub.chmod(0o755)
    env = dict(os.environ, **GIT_ENV)
    for args in (["init", "-q"], ["add", "-A"], ["-c", "commit.gpgsign=false", "commit", "-q", "-m", "init"]):
        done = _run(["git", "-C", str(repo), *args], env=env)
        assert done.returncode == 0, done.stderr
    return repo


def _run_repro(repo: Path, work: Path) -> subprocess.CompletedProcess:
    return _run(["bash", str(repo / "scripts/rust/check_reproducible_build.sh"), "--ref", "HEAD", "--work", str(work)],
                env=dict(os.environ, **GIT_ENV))


def test_reproducible_build_check_runs_in_clean_git_worktrees_and_passes_when_bytes_match(tmp_path: Path):
    repo = _small_repo(tmp_path, "fixed")
    result = _run_repro(repo, tmp_path / "work")
    assert result.returncode == 0, result.stdout + result.stderr
    assert "check_reproducible_build: OK" in result.stdout
    # 兩次建置確實在不同名稱、不同深度的目錄各跑一次。
    assert (tmp_path / "work/a/checkout-one/.git").exists()
    assert (tmp_path / "work/b/deeper/nested/checkout-two/.git").exists()


def test_reproducible_build_check_fails_when_the_output_depends_on_the_build_directory(tmp_path: Path):
    repo = _small_repo(tmp_path, "$root")  # 假的建置把自己所在的目錄寫進符號檔：模擬 DWARF 的 DW_AT_comp_dir 外洩
    result = _run_repro(repo, tmp_path / "work")
    assert result.returncode == 1, result.stdout + result.stderr
    assert "serialwrap.debug" in result.stderr
    assert "check_reproducible_build: OK" not in result.stdout
