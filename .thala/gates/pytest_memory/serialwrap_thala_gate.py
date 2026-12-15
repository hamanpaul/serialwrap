"""Thala worktree-exec gate「pytest-memory」：在同一行程內以 pytest 執行 memory_only 測試子集。

為什麼在同一行程：Thala 的 worktree-exec 把整段執行期間啟動的 python／shell 子行程
（含 PATH 上解析不到的執行檔）一律記為 python 子行程並判 gate 失敗，所以不能 `subprocess`
叫起 `python -m pytest`，只能 `pytest.main([...])`。

子集由 marker 選取（見 MARKER_EXPRESSION），再加上擁有者裁定的一條路徑排除（見 IGNORE_GLOB：
Stage 3 A/B 工具測試 `tests/test_stage3_*.py`），除此之外不使用任何檔名清單或其他路徑排除：
`memory_only` 的定義是「只用行程內物件與暫存檔；不開 socket、子行程、PTY 或裝置」
（tests/conftest.py 的 `_MARKERS`），正好是不會啟動子行程的測試集合。後續若有測試標了
memory_only 卻啟動子行程，應修正它的 marker，而不是在這裡加排除。

結果判定：pytest 回傳碼原樣作為 gate 結果；0 以外皆失敗，包含 5（沒有收到任何測試）。
"""
from __future__ import annotations

import os
import shutil
import sys
import tempfile
from pathlib import Path

# 選 memory_only，並明確排除其餘資源 marker 與原生 Windows marker。
# conftest 已強制 memory_only 不得與其他資源 marker 並存，這裡的排除是第二道防線。
EXCLUDED_MARKERS = (
    "process_rpc",
    "posix_pty",
    "windows_native",
    "windows_com",
    "physical_uart",
    "supervisor_runtime",
    "interactive_desktop",
)
MARKER_EXPRESSION = "memory_only and " + " and ".join(f"not {name}" for name in EXCLUDED_MARKERS)
TEST_PATH = "tests/"
# 擁有者 2026-12-15 裁定；PR CI 跑全套補驗。
# 這是 gate 子集在 marker 之外「唯一」允許的路徑排除：Stage 3 A/B 工具測試（tests/test_stage3_*.py）
# 項數多、耗時占整個子集的約九成，Thala 承接 0.5.2 產品項目的 gate 以 45 分鐘內為目標，所以不放進 gate；
# 每張 PR 在 GitHub CI 上仍跑全套 pytest。不得在此之外新增其他檔名或路徑排除。
# 樣式以 pytest 的 `--ignore-glob` 解讀：相對路徑以呼叫時的 cwd 為基準轉成絕對路徑（main() 先 chdir 到
# worktree），再以 fnmatch 比對收集到的檔案絕對路徑；tests/test_thala_gate.py 以行程內 --collect-only 實測。
IGNORE_GLOB = "tests/test_stage3_*.py"
# pytest 回傳碼 5＝NO_TESTS_COLLECTED：子集收不到任何測試代表選取壞了，不可當成通過。
EXIT_NO_TESTS_COLLECTED = 5
EXIT_GATE_ERROR = 2


class GateError(RuntimeError):
    """gate 自身的前置條件不成立（不是測試失敗）。"""


def worktree_root(environ: dict[str, str] | None = None) -> Path:
    """worktree 根目錄：優先 `THALA_GATE_WORKTREE`；未設定（本機重現）時由本檔位置推得。"""
    env = os.environ if environ is None else environ
    given = env.get("THALA_GATE_WORKTREE")
    if given:
        return Path(given).resolve()
    # .thala/gates/pytest_memory/serialwrap_thala_gate.py → 往上四層即 worktree 根
    return Path(__file__).resolve().parents[3]


def is_within(path: Path, root: Path) -> bool:
    try:
        path.resolve().relative_to(root.resolve())
    except ValueError:
        return False
    return True


def make_basetemp(worktree: Path) -> Path:
    """建立 pytest basetemp：必在 worktree 外，避免測試暫存檔弄髒 worktree。"""
    basetemp = Path(tempfile.mkdtemp(prefix="sw-thala-gate-"))
    if is_within(basetemp, worktree):
        shutil.rmtree(basetemp, ignore_errors=True)
        raise GateError(f"暫存目錄 {basetemp} 位於 worktree 內；請把 TMPDIR 指到 worktree 外")
    return basetemp


def build_pytest_args(basetemp: Path) -> list[str]:
    """pytest 參數固定，不接受外部覆寫（gate 的子集由定義檔決定，不由呼叫端決定）。"""
    return [
        "-q",
        "-p", "no:cacheprovider",
        f"--basetemp={basetemp}",
        f"--ignore-glob={IGNORE_GLOB}",
        "-m", MARKER_EXPRESSION,
        TEST_PATH,
    ]


def gate_exit_code(pytest_exit: int) -> int:
    """pytest 回傳碼 → gate 結果：原樣沿用；5（沒有收到任何測試）保持非 0，視為失敗。"""
    code = int(pytest_exit)
    if code == EXIT_NO_TESTS_COLLECTED:
        print("gate 失敗：pytest 沒有收到任何測試（exit 5），memory_only 子集選取為空", file=sys.stderr)
    return code


def ensure_sw_core_from_worktree(worktree: Path) -> None:
    """`package=sw_core` 必須由 worktree 載入；先在此確認，錯了直接給出明確訊息。

    只匯入頂層套件：`sw_core/__init__.py` 只有 docstring，不會匯入 `sw_core.constants`
    （路徑常數在匯入時凍結），所以不會早於 tests/conftest.py 的 SERIALWRAP_* 環境隔離而把路徑凍結在 live 值。
    """
    import sw_core

    origin = getattr(sw_core, "__file__", None)
    if not origin or not is_within(Path(origin), worktree):
        raise GateError(f"sw_core 不是從 worktree 載入：{origin}")


def main(argv: list[str]) -> int:
    if argv:
        print(f"gate 失敗：pytest-memory 不接受額外參數（收到 {argv!r}）", file=sys.stderr)
        return EXIT_GATE_ERROR
    sys.dont_write_bytecode = True  # 不在 worktree 內寫 __pycache__
    worktree = worktree_root()
    # 入口目錄（不是 repo 根）才是 sys.path[0]；先把 worktree 插到最前面，sw_core 與 tests 才能由 worktree 匯入。
    sys.path.insert(0, str(worktree))
    os.chdir(worktree)  # TEST_PATH 為相對路徑，須以 worktree 為基準
    basetemp: Path | None = None
    try:
        ensure_sw_core_from_worktree(worktree)
        basetemp = make_basetemp(worktree)
        import pytest

        return gate_exit_code(pytest.main(build_pytest_args(basetemp)))
    except GateError as exc:
        print(f"gate 失敗：{exc}", file=sys.stderr)
        return EXIT_GATE_ERROR
    finally:
        if basetemp is not None:
            shutil.rmtree(basetemp, ignore_errors=True)
