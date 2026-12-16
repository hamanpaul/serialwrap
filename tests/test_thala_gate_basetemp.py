"""Thala gate「pytest-memory」basetemp 短路徑規則的 POSIX 案例（用真實 `/tmp` 與真實的 POSIX 長度檢查）。

為什麼獨立成檔：`tests/test_thala_gate.py` 的模組層已宣告平台 marker `core_portable`，
而 marker 稽核（`tests/test_resource_markers.py`）要求每個測試恰有一個平台 marker、
模組層與函式層不得混用平台 marker；用到真實 `/tmp` 的案例必須是 `posix_only`，
所以放在本檔（模組層 `posix_only`）。以注入點驅動、不依賴真實 `/tmp` 的可攜案例留在 `tests/test_thala_gate.py`。

背景：Thala 容器部署下 gate job 的 `TMPDIR` 是 `/claim/candidate-test/j-<16 位 hex>@<n>/tmp`（46 bytes）。
舊版 `make_basetemp()` 在該 TMPDIR 下建 basetemp，pytest 的 `tmp_path` 約 101 bytes，
`tests/test_stage0_handoff_stop.py::test_pytest_tmp_path_stays_short_for_unix_socket_children`
（斷言 `tmp_path` 小於 64 bytes，Unix socket 的 `sun_path` 上限）必紅。
"""
from __future__ import annotations

import importlib.util
import os
import shutil
import tempfile
from pathlib import Path

import pytest

pytestmark = [pytest.mark.posix_only, pytest.mark.memory_only]

ROOT = Path(__file__).resolve().parents[1]
GATE_MODULE_PATH = ROOT / ".thala" / "gates" / "pytest_memory" / "serialwrap_thala_gate.py"
THALA_GATE_TMPDIR_SHAPE = "claim/candidate-test/j-0123456789abcdef@1/tmp"  # Thala 容器內 gate job 的 TMPDIR 形狀

# tmp_path 長度門檻：與 tests/test_stage0_handoff_stop.py::test_pytest_tmp_path_stays_short_for_unix_socket_children
# 的 `len(os.fsencode(tmp_path)) < 64` 對齊（同一個數字；該測試不得修改，此處只引用它的門檻）。
TMP_PATH_LIMIT_BYTES = 64
# pytest 的 tmp_path 為 `<basetemp>/<測試名前 30 字元><流水號>`：測試名最多 30 字元、流水號最多 3 位數。
PYTEST_TMP_NAME_CHARS = 30
PYTEST_TMP_SERIAL_DIGITS = 3


@pytest.fixture(scope="module")
def gate():
    """以檔案路徑載入 gate 模組（不依賴 sys.path，也不污染 sys.modules）。"""
    spec = importlib.util.spec_from_file_location("serialwrap_thala_gate_basetemp_under_test", GATE_MODULE_PATH)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


@pytest.fixture()
def long_tmpdir(gate, tmp_path, monkeypatch) -> Path:
    """TMPDIR 與 tempfile.tempdir 都指到 Thala 形狀的長路徑，回傳該目錄。"""
    long_tmp = tmp_path / THALA_GATE_TMPDIR_SHAPE
    long_tmp.mkdir(parents=True)
    assert len(os.fsencode(long_tmp)) > gate.BASETEMP_MAX_BYTES  # 前提：此 TMPDIR 本身就超過上限
    monkeypatch.setenv("TMPDIR", str(long_tmp))
    monkeypatch.setattr(tempfile, "tempdir", str(long_tmp))
    return long_tmp


def _simulated_tmp_path(basetemp: Path) -> str:
    """依 pytest 的命名規則（`<basetemp>/<測試名前 30 字元><流水號>`）模擬最長的 tmp_path。"""
    return f"{basetemp}/{'x' * PYTEST_TMP_NAME_CHARS}{'9' * PYTEST_TMP_SERIAL_DIGITS}"


def _basetemp_violations(gate, basetemp: Path, long_tmp: Path, worktree: Path) -> list[str]:
    """Thala 形狀 TMPDIR 下 basetemp 必須滿足的三件事；回傳不成立者（空 list＝全部成立）。"""
    violations = []
    if gate.is_within(basetemp, long_tmp):
        violations.append("basetemp 落在長 TMPDIR 底下")
    if len(os.fsencode(basetemp)) > gate.BASETEMP_MAX_BYTES:
        violations.append("basetemp 超過 BASETEMP_MAX_BYTES")
    if gate.is_within(basetemp, worktree):
        violations.append("basetemp 位在 worktree 內")
    return violations


def test_basetemp_is_short_and_outside_long_tmpdir_and_worktree(gate, tmp_path, long_tmpdir):
    """(a) Thala 形狀的長 TMPDIR 下，basetemp 仍落在短的真實 /tmp，長度在上限內，且在 worktree 外。"""
    worktree = tmp_path / "wt"
    worktree.mkdir()
    basetemp = gate.make_basetemp(worktree)
    try:
        assert _basetemp_violations(gate, basetemp, long_tmpdir, worktree) == []
        assert basetemp.parent == Path("/tmp")
        assert basetemp.name.startswith(gate.BASETEMP_PREFIX)
        assert list(long_tmpdir.iterdir()) == []  # 長 TMPDIR 底下沒有建任何東西
    finally:
        shutil.rmtree(basetemp, ignore_errors=True)


def test_simulated_tmp_path_stays_below_unix_socket_budget(gate, tmp_path, long_tmpdir):
    """(b) 以實際回傳的 basetemp 組出最長的 tmp_path，必須小於 test_stage0_handoff_stop 的 64 bytes 門檻。"""
    basetemp = gate.make_basetemp(tmp_path / "wt")
    try:
        simulated = _simulated_tmp_path(basetemp)
        assert len(os.fsencode(simulated)) < TMP_PATH_LIMIT_BYTES, simulated
    finally:
        shutil.rmtree(basetemp, ignore_errors=True)


def test_basetemp_max_bytes_leaves_room_for_the_tmp_path_budget(gate):
    """常數護欄：上限本身加上 pytest 命名的最長後綴仍小於 64 bytes（補強 (b)，不取代 (b)）。"""
    suffix = 1 + PYTEST_TMP_NAME_CHARS + PYTEST_TMP_SERIAL_DIGITS  # 斜線 + 測試名 + 流水號
    assert gate.BASETEMP_MAX_BYTES + suffix < TMP_PATH_LIMIT_BYTES
    assert gate.BASETEMP_MAX_BYTES <= TMP_PATH_LIMIT_BYTES - suffix - 1


def test_real_tmp_is_the_first_short_root(gate):
    assert gate.SHORT_TEMP_ROOTS[0] == "/tmp"
    assert gate.short_temp_root() == "/tmp"  # 真實 /tmp 目錄、非 symlink、可寫可進入


def test_symlink_candidate_is_skipped(gate, tmp_path, monkeypatch):
    real = tmp_path / "real"
    real.mkdir()
    link = tmp_path / "link"
    link.symlink_to(real)
    fallback = tmp_path / "fallback"
    fallback.mkdir()
    monkeypatch.setattr(tempfile, "tempdir", str(fallback))
    monkeypatch.setattr(gate, "SHORT_TEMP_ROOTS", (str(link),))
    assert gate.short_temp_root() == str(fallback)
    monkeypatch.setattr(gate, "SHORT_TEMP_ROOTS", (str(link), str(real)))
    assert gate.short_temp_root() == str(real)


def test_posix_enforces_the_length_limit(gate):
    assert gate.basetemp_limit_applies() is True


def test_all_candidates_unusable_and_long_fallback_is_rejected_without_leftovers(
        gate, tmp_path, long_tmpdir, monkeypatch):
    """(c) 候選根全部不可用（含 symlink），退回的 gettempdir() 是超長路徑：raise GateError，且不留任何目錄。"""
    real = tmp_path / "real"
    real.mkdir()
    link = tmp_path / "link"
    link.symlink_to(real)
    monkeypatch.setattr(gate, "SHORT_TEMP_ROOTS", (str(tmp_path / "missing"), str(link)))
    with pytest.raises(gate.GateError, match="超過上限"):
        gate.make_basetemp(tmp_path / "wt")
    assert list(long_tmpdir.iterdir()) == []
    assert list(real.iterdir()) == []


def test_counter_example_empty_short_roots_with_long_tmpdir_is_caught(gate, tmp_path, long_tmpdir, monkeypatch):
    """(d) 反例自測：SHORT_TEMP_ROOTS 清空且 TMPDIR 很長（等同舊寫法）時，
    (a) 的三項斷言抓得到——真實的 POSIX 檢查直接 GateError；關掉檢查時，違規清單不為空。"""
    monkeypatch.setattr(gate, "SHORT_TEMP_ROOTS", ())
    worktree = tmp_path / "wt"
    with pytest.raises(gate.GateError):
        gate.make_basetemp(worktree)
    assert list(long_tmpdir.iterdir()) == []

    monkeypatch.setattr(gate, "basetemp_limit_applies", lambda: False)
    basetemp = gate.make_basetemp(worktree)
    try:
        violations = _basetemp_violations(gate, basetemp, long_tmpdir, worktree)
        assert "basetemp 落在長 TMPDIR 底下" in violations
        assert "basetemp 超過 BASETEMP_MAX_BYTES" in violations
        assert len(os.fsencode(_simulated_tmp_path(basetemp))) >= TMP_PATH_LIMIT_BYTES
    finally:
        shutil.rmtree(basetemp, ignore_errors=True)
