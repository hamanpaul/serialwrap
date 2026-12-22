"""T6-2 L2／L3 接線 PR E 紅燈測試：``python3 -m tools.stage3 ab-run`` 命令列（情況表 E-1～E-5）。

依據 T6-2 L2／L3 接線設計 §2.13（CL-1～CL-3）與 §3.5：

- E-1、E-2、E-3：行程內呼叫 ``tools.stage3.__main__.main``，以替身 ``run_ab`` 驗結束碼與輸出。替身攔在入口實際呼叫
  ``run_ab`` 的位置：同時換掉 ``ab_runner.run_ab`` 與入口模組內的同名屬性（若有），且每格都斷言替身被呼叫恰好一次；
  入口若繞過替身去呼叫真正的 ``run_ab``，該格會因「替身沒被呼叫」而失敗，不會悄悄通過。
- E-4：子行程（``tests/stage3_ab_run_child.py``）經入口執行**真正的** ``run_ab``，外部相依用 L1.5 替身；父行程用兩條
  管線與子行程同步（suite 就緒、收尾中各一次），不使用睡眠。
- E-5：行程內檢查處理器在 ``run_ab`` 執行期間已裝好、返回後還原、原本被忽略的 SIGHUP 維持忽略。

新介面一律在測試函式內才取用，缺少功能只讓單一測試失敗，不讓整個檔案收集失敗。

規格未寫死、本檔自行釘住的部分（回報 SPEC-GAPS）：入口以 ``main(argv) -> int`` 回傳結束碼（與既有 ``retirement`` 子命令
一致）；``report`` 欄位為報告檔路徑字串（``AbRunResult.report_path``）。
"""

from __future__ import annotations

import importlib
import json
import os
import select
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path
from typing import Any, Callable

import pytest

from tools.stage3 import ab_runner
from tools.stage3.reason_codes import HarnessError

CHILD = Path(__file__).resolve().with_name("stage3_ab_run_child.py")
REPO_ROOT = Path(__file__).resolve().parents[1]
SHA = "a" * 64
SECRET = "hunter2-fake-password"
LEAK_PATH = "/srv/private-area/stage3-secret-dir/out"
STDOUT_KEYS = {"verdict", "reason_code", "report", "manifest_sha256"}
REASON_BY_VERDICT = {
    "PASS": None,
    "FAIL": None,
    "BASELINE_INVALID": "HARNESS_BASELINE_INVALID",
    "INFRA_ERROR": "HARNESS_SUITE_INFRA_ERROR",
    "ABORTED": "HARNESS_ABORTED",
}


# ---------------------------------------------------------------- 共用工具


def _cli() -> Any:
    return importlib.import_module("tools.stage3.__main__")


def _argv(tmp_path: Path) -> list[str]:
    manifest = tmp_path / "ab-manifest.json"
    manifest.write_text("{}\n", encoding="utf-8")
    repo = tmp_path / "repo"
    repo.mkdir(exist_ok=True)
    return ["ab-run", "--manifest", str(manifest), "--out-dir", str(tmp_path / "out"), "--repo-root", str(repo)]


def _result(tmp_path: Path, verdict: str) -> Any:
    return ab_runner.AbRunResult(
        verdict=verdict, reason_code=REASON_BY_VERDICT[verdict], manifest_sha256=SHA, sides=(), rounds=(),
        report_path=tmp_path / "out" / "ab-report.json",
    )


def _install(monkeypatch: pytest.MonkeyPatch, fake: Callable[..., Any]) -> None:
    """把替身換在入口呼叫 ``run_ab`` 的位置：``ab_runner.run_ab`` 與入口模組內的同名屬性。"""
    monkeypatch.setattr(ab_runner, "run_ab", fake)
    cli = _cli()
    if hasattr(cli, "run_ab"):
        monkeypatch.setattr(cli, "run_ab", fake)


class _Outcome:
    def __init__(self, code: Any, leaked: str | None, out: str, err: str, calls: list[dict[str, Any]]) -> None:
        self.code = code
        self.leaked = leaked
        self.out = out
        self.err = err
        self.calls = calls

    def describe(self) -> str:
        return f"code={self.code!r} leaked={self.leaked} calls={len(self.calls)} stderr={self.err!r}"


def _drive(monkeypatch: pytest.MonkeyPatch, tmp_path: Path, capsys: pytest.CaptureFixture[str],
           behave: Callable[[Path], Any]) -> _Outcome:
    """以替身 ``run_ab`` 呼叫入口；``behave(out_dir)`` 決定替身回傳或拋出什麼。"""
    calls: list[dict[str, Any]] = []

    def fake_run_ab(manifest_path: Any, *, out_dir: Any, repo_root: Any, **kwargs: Any) -> Any:
        calls.append({"manifest": Path(manifest_path), "out_dir": Path(out_dir), "repo_root": Path(repo_root),
                      "kwargs": dict(kwargs)})
        return behave(Path(out_dir))

    _install(monkeypatch, fake_run_ab)
    argv = _argv(tmp_path)
    capsys.readouterr()
    code: Any = None
    leaked: str | None = None
    try:
        code = _cli().main(argv)
    except BaseException as exc:  # noqa: BLE001 - 入口讓例外逸出本身就是失敗；記下型別，避免中斷整個 pytest
        leaked = type(exc).__name__
    captured = capsys.readouterr()
    return _Outcome(code, leaked, captured.out, captured.err, calls)


def _assert_called_once(outcome: _Outcome, tmp_path: Path) -> None:
    assert len(outcome.calls) == 1, f"替身 run_ab 應被入口呼叫恰好一次：{outcome.describe()}"
    call = outcome.calls[0]
    assert call["manifest"] == tmp_path / "ab-manifest.json"
    assert call["out_dir"] == tmp_path / "out"
    assert call["repo_root"] == tmp_path / "repo"


# ---------------------------------------------------------------- E-1


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize(
    ("verdict", "expected"),
    [
        pytest.param("PASS", 0, id="PASS"),
        pytest.param("FAIL", 3, id="FAIL"),
        pytest.param("BASELINE_INVALID", 3, id="BASELINE_INVALID"),
        pytest.param("INFRA_ERROR", 3, id="INFRA_ERROR"),
        pytest.param("ABORTED", 3, id="ABORTED"),
    ],
)
def test_exit_code_by_verdict(monkeypatch, tmp_path, capsys, verdict, expected):
    outcome = _drive(monkeypatch, tmp_path, capsys, lambda out_dir: _result(tmp_path, verdict))
    _assert_called_once(outcome, tmp_path)
    assert outcome.leaked is None, outcome.describe()
    assert outcome.code == expected, outcome.describe()
    # CL-1：stdout 只有一行 JSON，欄位為 verdict、reason_code、report、manifest_sha256。
    lines = [line for line in outcome.out.splitlines() if line.strip()]
    assert len(lines) == 1, outcome.out
    document = json.loads(lines[0])
    assert set(document) == STDOUT_KEYS
    assert document["verdict"] == verdict
    assert document["reason_code"] == REASON_BY_VERDICT[verdict]
    assert document["manifest_sha256"] == SHA
    assert document["report"] == str(tmp_path / "out" / "ab-report.json")


# ---------------------------------------------------------------- E-2


def _raise(exc: BaseException) -> Callable[[Path], Any]:
    def behave(out_dir: Path) -> Any:
        raise exc

    return behave


def _raise_after_pass_report(exc: BaseException) -> Callable[[Path], Any]:
    def behave(out_dir: Path) -> Any:
        out_dir.mkdir(parents=True, exist_ok=True)
        (out_dir / "ab-report.json").write_text(json.dumps({"verdict": "PASS", "reason_code": None}) + "\n",
                                                encoding="utf-8")
        raise exc

    return behave


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize(
    "case",
    ["harness", "runtime", "interrupt", "exit0", "exit3", "after_pass_report"],
)
def test_exit_code_by_exception(monkeypatch, tmp_path, capsys, case):
    if case == "after_pass_report":
        # CL-2：磁碟上已有 PASS 報告，但 run_ab 之後才拋例外（含 SystemExit(0)）：結束碼仍不得為 0。
        for index, exc in enumerate((RuntimeError("late failure"), SystemExit(0), KeyboardInterrupt(),
                                     HarnessError("HARNESS_MANIFEST_INVALID", "out_dir not secured: OSError"))):
            cell = tmp_path / f"cell{index}"
            cell.mkdir()
            outcome = _drive(monkeypatch, cell, capsys, _raise_after_pass_report(exc))
            _assert_called_once(outcome, cell)
            assert outcome.leaked is None, f"{type(exc).__name__}: {outcome.describe()}"
            assert isinstance(outcome.code, int) and outcome.code != 0, f"{type(exc).__name__}: {outcome.describe()}"
            assert (cell / "out" / "ab-report.json").is_file()
        return
    exc, expected = {
        "harness": (HarnessError("HARNESS_MANIFEST_INVALID", "out_dir not secured: OSError"), 2),
        "runtime": (RuntimeError("boom"), 1),
        "interrupt": (KeyboardInterrupt(), 130),
        "exit0": (SystemExit(0), 1),
        "exit3": (SystemExit(3), 1),
    }[case]
    outcome = _drive(monkeypatch, tmp_path, capsys, _raise(exc))
    _assert_called_once(outcome, tmp_path)
    assert outcome.leaked is None, outcome.describe()
    assert outcome.code == expected, outcome.describe()


# ---------------------------------------------------------------- E-3


def _chained_out_dir_failure(out_dir: Path) -> Any:
    """與 ``ab_runner`` 相同的形狀：受控的 HarnessError，原因鏈上是含路徑與密碼的 OSError。"""
    try:
        raise OSError(13, f"denied {SECRET}", LEAK_PATH)
    except OSError as cause:
        raise HarnessError("HARNESS_MANIFEST_INVALID", "out_dir not secured: PermissionError") from cause


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_output_is_controlled(monkeypatch, tmp_path, capsys):
    free_text = [
        RuntimeError(f"failed at {LEAK_PATH} password={SECRET}"),
        OSError(13, f"denied {SECRET}", LEAK_PATH),
        ValueError(f"{LEAK_PATH}:{SECRET}"),
    ]
    for index, exc in enumerate(free_text):
        cell = tmp_path / f"free{index}"
        cell.mkdir()
        outcome = _drive(monkeypatch, cell, capsys, _raise(exc))
        _assert_called_once(outcome, cell)
        assert outcome.leaked is None, f"{type(exc).__name__}: {outcome.describe()}"
        combined = outcome.out + outcome.err
        for secret in (SECRET, LEAK_PATH, "stage3-secret-dir"):
            assert secret not in combined, f"{type(exc).__name__} 的訊息洩漏到輸出：{secret!r}"

    # out_dir 沒有安全建立：要看得出原因碼與 ``out_dir not secured:``，但原因鏈上的路徑與密碼不得出現。
    cell = tmp_path / "secured"
    cell.mkdir()
    outcome = _drive(monkeypatch, cell, capsys, _chained_out_dir_failure)
    _assert_called_once(outcome, cell)
    assert outcome.leaked is None, outcome.describe()
    assert "out_dir not secured:" in outcome.err, outcome.err
    assert "HARNESS_MANIFEST_INVALID" in outcome.err, outcome.err
    combined = outcome.out + outcome.err
    for secret in (SECRET, LEAK_PATH, "stage3-secret-dir", "Traceback"):
        assert secret not in combined


# ---------------------------------------------------------------- E-5


@pytest.mark.posix_only
@pytest.mark.memory_only
@pytest.mark.parametrize("scenario", ["normal", "sighup_ignored"])
def test_signal_handler_lifetime(monkeypatch, tmp_path, capsys, scenario):
    watched = (signal.SIGINT, signal.SIGTERM, signal.SIGHUP)
    saved = {sig: signal.getsignal(sig) for sig in watched}
    seen: dict[str, Any] = {}

    def installed(sig: signal.Signals) -> bool:
        handler = signal.getsignal(sig)
        return callable(handler) and handler is not signal.default_int_handler

    def deliver(sig: signal.Signals) -> bool:
        """對自己送出訊號；回傳是否被轉成 KeyboardInterrupt。處理器沒裝好時不送（預設動作會殺掉 pytest）。"""
        if not installed(sig) and signal.getsignal(sig) is not signal.SIG_IGN:
            seen.setdefault("not_installed", []).append(sig.name)
            return False
        try:
            signal.raise_signal(sig)
        except KeyboardInterrupt:
            return True
        return False

    def behave(out_dir: Path) -> Any:
        seen["during"] = {sig: signal.getsignal(sig) for sig in watched}
        if scenario == "normal":
            # CL-3：第一個訊號轉成 KeyboardInterrupt，之後（任何種類）只計數。
            seen["delivered"] = [deliver(signal.SIGTERM), deliver(signal.SIGINT), deliver(signal.SIGHUP)]
        else:
            seen["delivered"] = [deliver(signal.SIGHUP), deliver(signal.SIGTERM), deliver(signal.SIGTERM)]
        return _result(tmp_path, "PASS")

    try:
        signal.signal(signal.SIGINT, signal.default_int_handler)
        signal.signal(signal.SIGTERM, signal.SIG_DFL)
        signal.signal(signal.SIGHUP, signal.SIG_IGN if scenario == "sighup_ignored" else signal.SIG_DFL)
        before = {sig: signal.getsignal(sig) for sig in watched}
        outcome = _drive(monkeypatch, tmp_path, capsys, behave)
        after = {sig: signal.getsignal(sig) for sig in watched}
    finally:
        for sig, handler in saved.items():
            signal.signal(sig, handler)

    _assert_called_once(outcome, tmp_path)
    assert outcome.leaked is None, outcome.describe()
    assert outcome.code == 0, outcome.describe()
    assert not seen.get("not_installed"), f"呼叫 run_ab 時這些訊號沒有處理器：{seen.get('not_installed')}"
    during = seen["during"]
    for sig in (signal.SIGINT, signal.SIGTERM):
        handler = during[sig]
        assert callable(handler) and handler is not signal.default_int_handler and handler != before[sig], sig.name
    if scenario == "sighup_ignored":
        assert during[signal.SIGHUP] == signal.SIG_IGN
        assert seen["delivered"] == [False, True, False]
    else:
        handler = during[signal.SIGHUP]
        assert callable(handler) and handler != before[signal.SIGHUP]
        assert seen["delivered"] == [True, False, False]
    assert after == before, "返回後必須還原處理器；原本忽略的 SIGHUP 維持忽略"


# ---------------------------------------------------------------- E-4


def _read_event(fd: int, child: subprocess.Popen, err_path: Path, want: str, *, budget_s: float = 300.0) -> None:
    """等子行程在通知管線上送出 ``want``；子行程提前結束或逾時都視為失敗並附上 stderr。"""
    deadline = time.monotonic() + budget_s
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            pytest.fail(f"等不到子行程事件 {want!r}（逾時）")
        ready, _, _ = select.select([fd], [], [], min(remaining, 5.0))
        if ready:
            data = os.read(fd, 64)
            if not data:
                child.wait(timeout=60)
                tail = err_path.read_text(encoding="utf-8", errors="replace")[-2000:]
                pytest.fail(f"子行程在 {want!r} 之前結束：rc={child.returncode} stderr={tail!r}")
            assert data.decode("ascii").strip() == want
            return
        if child.poll() is not None:
            # 子行程已結束但沒有關閉管線的情況（不應發生）：同樣視為失敗。
            tail = err_path.read_text(encoding="utf-8", errors="replace")[-2000:]
            pytest.fail(f"子行程在 {want!r} 之前結束：rc={child.returncode} stderr={tail!r}")


def _recorded_run_dirs(work: Path) -> list[Path]:
    record = work / "run-dirs.txt"
    if not record.is_file():
        return []
    return [Path(line) for line in record.read_text(encoding="utf-8").splitlines() if line.strip()]


@pytest.mark.posix_only
@pytest.mark.process_rpc
@pytest.mark.parametrize("signal_name", ["SIGINT", "SIGTERM", "SIGHUP"])
def test_signals_during_real_run(tmp_path, signal_name):
    sig = getattr(signal, signal_name)
    work = tmp_path / "work"
    work.mkdir()
    out_path, err_path = tmp_path / "child.out", tmp_path / "child.err"
    notify_r, notify_w = os.pipe()
    go_r, go_w = os.pipe()
    env = {**os.environ, "SW_E4_NOTIFY_FD": str(notify_w), "SW_E4_GO_FD": str(go_r), "PYTHONDONTWRITEBYTECODE": "1"}
    with out_path.open("wb") as out_file, err_path.open("wb") as err_file:
        child = subprocess.Popen(
            [sys.executable, str(CHILD), str(work)], env=env, cwd=str(REPO_ROOT), stdout=out_file, stderr=err_file,
            pass_fds=(notify_w, go_r),
        )
    os.close(notify_w)
    os.close(go_r)
    try:
        _read_event(notify_r, child, err_path, "suite-ready")
        os.kill(child.pid, sig)                     # 第一個訊號：suite 還在跑
        _read_event(notify_r, child, err_path, "cleanup")
        run_dirs = _recorded_run_dirs(work)
        assert run_dirs and all(path.is_dir() for path in run_dirs), "收尾開始時 RUN_DIR 應還在（清理尚未做）"
        os.kill(child.pid, sig)                     # 第二個訊號：收尾進行中
        os.write(go_w, b"x")
        rc = child.wait(timeout=300)
        err_tail = err_path.read_text(encoding="utf-8", errors="replace")[-2000:]

        assert not (work / "first-signal-not-delivered").exists(), "第一個訊號沒有中斷 suite"
        assert not (work / "second-interrupt").exists(), f"第二個 {signal_name} 打斷了收尾"
        assert rc == 130, f"結束碼 {rc}；stderr={err_tail!r}"
        report_path = work / "out" / "ab-report.json"
        assert report_path.is_file(), "報告沒有寫出"
        report = json.loads(report_path.read_text(encoding="utf-8"))
        assert (report["verdict"], report["reason_code"]) == ("ABORTED", "HARNESS_ABORTED")
        side_a = report["sides"][0]
        assert side_a["label"] == "A"
        assert side_a["release"] is not None and side_a["release"]["released"] is True
        assert [path for path in run_dirs if path.exists()] == [], "本側 RUN_DIR 清理沒做完"
    finally:
        if child.poll() is None:
            child.kill()
            child.wait(timeout=60)
        for fd in (notify_r, go_w):
            os.close(fd)
        # 只清除子行程自己記錄的 RUN_DIR（不掃描 /tmp，同機其他執行不受影響）。
        for path in _recorded_run_dirs(work):
            if path.is_dir() and not path.is_symlink():
                shutil.rmtree(path, ignore_errors=True)
