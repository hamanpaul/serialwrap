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

為什麼 basetemp 要建在短路徑：Thala 容器部署下 gate job 的 `TMPDIR` 形如
`/claim/candidate-test/j-<16 位 hex>@<n>/tmp`（46 bytes），若沿用 `TMPDIR` 當 basetemp 的父目錄，
pytest 的 `tmp_path`（`<basetemp>/<測試名前 30 字元><流水號>`）會超過 100 bytes，而 Unix socket 的
`sun_path` 上限只有 108 bytes（含結尾 NUL），測試要在 `tmp_path` 底下再建 socket 路徑就放不下；
`tests/test_stage0_handoff_stop.py::test_pytest_tmp_path_stays_short_for_unix_socket_children`
因此要求 `tmp_path` 小於 64 bytes（該測試不得修改，修正只能在 gate 入口）。所以 basetemp 優先建在
`SHORT_TEMP_ROOTS`（`/tmp`，容器內是人人可寫的 tmpfs），並在 POSIX 上以 `BASETEMP_MAX_BYTES` 把關。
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
# basetemp 的父目錄候選，依序取第一個可用者（目錄、不是 symlink、可寫可進入）；都不可用才退回
# `tempfile.gettempdir()`。寫成模組層常數，測試可 monkeypatch，不寫死在函式裡。
SHORT_TEMP_ROOTS = ("/tmp",)
# basetemp 目錄名前綴：`swg-` 加 `tempfile.mkdtemp` 的 8 個隨機字元，搭配 `/tmp` 約 17 bytes。
BASETEMP_PREFIX = "swg-"
# basetemp 長度上限（bytes，`os.fsencode` 計）。pytest 的 tmp_path 為 `<basetemp>/<測試名前 30 字元><流水號>`，
# 所以 basetemp + 1（斜線）+ 30 + 流水號（至多 3 位數）必須小於 `test_stage0_handoff_stop` 要求的 64 bytes：
# 24 + 1 + 30 + 3 = 58 < 64，留有餘裕；上限不得大於 29（29 + 1 + 30 + 3 = 63）。
BASETEMP_MAX_BYTES = 24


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


def short_temp_root() -> str:
    """basetemp 的父目錄：優先取 `SHORT_TEMP_ROOTS` 中第一個可用者，否則退回 `tempfile.gettempdir()`。

    「可用」＝是目錄、不是 symlink、可寫且可進入（`os.access(W_OK | X_OK)`）。
    """
    for candidate in SHORT_TEMP_ROOTS:
        if (os.path.isdir(candidate) and not os.path.islink(candidate)
                and os.access(candidate, os.W_OK | os.X_OK)):
            return candidate
    return tempfile.gettempdir()


def basetemp_limit_applies() -> bool:
    """長度上限只在 POSIX 檢查：Unix socket 的 `sun_path` 上限是 POSIX 的問題；
    Windows CI 也會跑這份契約測試，不能因為暫存路徑較長而失敗。獨立成函式，讓測試可注入而不必改 `os.name`。"""
    return os.name == "posix"


def make_basetemp(worktree: Path) -> Path:
    """建立 pytest basetemp：必在 worktree 外（避免測試暫存檔弄髒 worktree），且在 POSIX 上必須夠短。

    任一條件不成立都先刪除已建的目錄再 `raise GateError`，不留殘骸。
    """
    basetemp = Path(tempfile.mkdtemp(prefix=BASETEMP_PREFIX, dir=short_temp_root()))
    if is_within(basetemp, worktree):
        shutil.rmtree(basetemp, ignore_errors=True)
        raise GateError(f"暫存目錄 {basetemp} 位於 worktree 內；請把 TMPDIR 指到 worktree 外")
    length = len(os.fsencode(basetemp.resolve()))
    if basetemp_limit_applies() and length > BASETEMP_MAX_BYTES:
        shutil.rmtree(basetemp, ignore_errors=True)
        raise GateError(
            f"暫存目錄 {basetemp} 長度 {length} bytes，超過上限 {BASETEMP_MAX_BYTES} bytes"
            "（pytest 的 tmp_path 須小於 64 bytes 才容得下 Unix socket 路徑）；"
            f"請讓 {' 或 '.join(SHORT_TEMP_ROOTS) or 'SHORT_TEMP_ROOTS'} 可用，或把 TMPDIR 指到更短的路徑")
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
