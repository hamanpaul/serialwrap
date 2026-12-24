"""發布執行檔連結設定核對的「實跑」測試（v053 裁決「執行檔瘦身」R8；審查 V053-16bb798-1、-3）。

tests/test_release_link_profile.py 是純函式與文字面的守門（memory_only、core_portable）；本檔實際執行外部工具，所以是 posix_only：

1. `scripts/rust/check_link_profile.py --debug-file`：除錯符號檔（`objcopy --compress-debug-sections=zlib` 之後 zlib 壓縮過）
   內含工作樹路徑（DW_AT_comp_dir）時要被擋下；樣本由 rustc 與 objcopy 真的產生，不是手寫位元組——手寫的未壓縮樣本會讓
   「直接掃原始位元組」的錯誤實作也通過，真正的檔案卻漏檢。
"""
from __future__ import annotations

import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
pytestmark = [pytest.mark.posix_only, pytest.mark.process_rpc]

CHECKER = ROOT / "scripts/rust/check_link_profile.py"


def _run(cmd: list[str], **kwargs) -> subprocess.CompletedProcess:
    return subprocess.run(cmd, capture_output=True, text=True, check=False, **kwargs)


def _compile_with_debug_info(work: Path, *rustc_flags: str) -> Path:
    """在 work 目錄以 rustc 編一支帶除錯資訊的小程式（comp_dir ＝ work），回傳 zlib 壓縮過的分離符號檔路徑。"""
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
