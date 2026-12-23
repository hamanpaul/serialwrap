"""T6-2 L2／L3 接線 PR E 審查修正的回歸測試：訊號到達的「時點」。

情況表（規則先於實作）：

- SIG-1：第一個訊號（領到第 0 號者）必定轉成一次中斷；第二個訊號即使重入在處理器的任何一行，也不得吞掉它
  （``run_ab`` 不得正常返回、結束碼 130）。→ ``test_second_signal_anywhere_still_restores``
- SIG-2：第一個訊號之後，第二個訊號到達 ``__main__`` 的任何一行（含逐一還原的兩個動作之間），處理器都要全部還原、
  結束碼仍是 130、沒有例外外洩。→ 同上
- SIG-3：第一個訊號落在 ``__main__`` 的任何一行（安裝前、安裝途中、執行中、收尾空隙、還原中），處理器都要全部還原、
  沒有例外外洩。→ ``test_first_signal_anywhere_still_restores``

訊號一律是真的 OS 訊號（``signal.raise_signal``）；時點用 ``sys.settrace`` 固定在 ``tools/stage3/__main__.py`` 的某一行
之前送出，逐行掃過去。原本的處理器換成會記錄的替身，所以訊號在還原之後才到達也不會殺掉 pytest。
"""

from __future__ import annotations

import io
import signal
import sys
from pathlib import Path
from typing import Any

import pytest

from tools.stage3 import ab_runner

# Windows 沒有 SIGHUP。本檔只在 POSIX 執行，Windows 只需要能收集，以 SIGTERM 占位。
SIGHUP = getattr(signal, "SIGHUP", signal.SIGTERM)
WATCHED = (signal.SIGINT, signal.SIGTERM, SIGHUP)
SHA = "a" * 64
LINE_BUDGET = 400      # 逐行掃描的上限：__main__ 在一次執行內的行事件遠少於此，超過代表掃描沒有收斂


def _pass_result(tmp_path: Path) -> Any:
    return ab_runner.AbRunResult(verdict="PASS", reason_code=None, manifest_sha256=SHA, sides=(), rounds=(),
                                 report_path=tmp_path / "out" / "ab-report.json")


class _Originals:
    """把三個訊號的原處理器換成會記錄的替身；離開時還原真正的原值。"""

    def __init__(self, *, raising_sigint: bool = False) -> None:
        self.received: list[int] = []
        self._saved: dict[int, Any] = {}
        self.raising_sigint = raising_sigint     # 原 SIGINT 處理器是預設值（會拋 KeyboardInterrupt），如同正常的終端機行程

    def __enter__(self) -> "_Originals":
        for number in WATCHED:
            self._saved[number] = signal.getsignal(number)
        self.handlers = {number: self._make(number) for number in WATCHED}
        if self.raising_sigint:
            self.handlers[signal.SIGINT] = signal.default_int_handler
        for number, handler in self.handlers.items():
            signal.signal(number, handler)
        return self

    def _make(self, number: int) -> Any:
        def handler(signum: int, frame: Any) -> None:
            self.received.append(signum)

        return handler

    def __exit__(self, *exc: object) -> None:
        for number, previous in self._saved.items():
            signal.signal(number, previous)

    def restored(self) -> dict[int, bool]:
        return {number: signal.getsignal(number) is self.handlers[number] for number in WATCHED}


class _Injector:
    """在 ``__main__`` 的第 ``at`` 個「呼叫或行」事件之前送出 ``sig``；``at`` 超過事件總數就不送。"""

    def __init__(self, target_file: str, at: int, sig: int, *, counting: bool = True) -> None:
        self.target_file = target_file
        self.at = at
        self.sig = sig
        self.counting = counting
        self.seen = 0
        self.injected = False

    def _event(self) -> None:
        if not self.counting or self.injected:
            return
        if self.seen == self.at:
            self.injected = True
            signal.raise_signal(self.sig)
        self.seen += 1

    def __call__(self, frame: Any, event: str, arg: Any) -> Any:
        if frame.f_code.co_filename != self.target_file:
            return None
        self._event()
        return self._local

    def _local(self, frame: Any, event: str, arg: Any) -> Any:
        if event == "line":
            self._event()
        return self._local


def _run_cli(monkeypatch: pytest.MonkeyPatch, tmp_path: Path, behave: Any, injector: _Injector | None) -> tuple[Any, str]:
    import tools.stage3.__main__ as cli

    manifest = tmp_path / "ab-manifest.json"
    manifest.write_text("{}\n", encoding="utf-8")
    (tmp_path / "repo").mkdir(exist_ok=True)
    monkeypatch.setattr(ab_runner, "run_ab", lambda *args, **kwargs: behave())
    out, err = io.StringIO(), io.StringIO()
    monkeypatch.setattr(sys, "stdout", out)
    monkeypatch.setattr(sys, "stderr", err)
    argv = ["ab-run", "--manifest", str(manifest), "--out-dir", str(tmp_path / "out"),
            "--repo-root", str(tmp_path / "repo")]
    if injector is not None:
        sys.settrace(injector)
    try:
        code = cli.main(argv)
    finally:
        sys.settrace(None)
    return code, err.getvalue()


def _target_file() -> str:
    import tools.stage3.__main__ as cli

    return cli.__file__


# ---------------------------------------------------------------- SIG-1／SIG-2：第一個訊號之後的第二個訊號


@pytest.mark.posix_only
@pytest.mark.memory_only
@pytest.mark.parametrize("raising_sigint", [False, True], ids=["original-records", "original-is-default-int-handler"])
@pytest.mark.parametrize("second", [signal.SIGINT, signal.SIGTERM, SIGHUP], ids=lambda s: signal.Signals(s).name)
def test_second_signal_anywhere_still_restores(monkeypatch, tmp_path, second, raising_sigint):
    """替身 ``run_ab`` 收到第一個訊號（SIGINT）後，第二個訊號落在 ``__main__`` 的第 k 個事件之前，逐個 k 掃過去。

    涵蓋：第二個訊號重入處理器（SIG-1）、第二個訊號落在逐一還原的兩個動作之間（SIG-2）。
    ``raising_sigint``：原 SIGINT 處理器是預設值（還原後再收到 SIGINT 會拋 ``KeyboardInterrupt``，如同正常終端機行程）。
    此時訊號若在所有處理器都還原之後才到，原處理器拋出的中斷可以逸出（那是還原後的原行為）；但不論逸不逸出，
    處理器都必須已經全部還原——審查重現的缺陷是 SIGINT 先還原、第二個 SIGINT 打斷剩下的還原動作。
    """
    injections = 0
    for at in range(LINE_BUDGET):
        injector = _Injector(_target_file(), at, second, counting=False)

        def behave() -> Any:
            injector.counting = True            # 第一個訊號送出後才開始數；訊號之後的每一行都是候選時點
            signal.raise_signal(signal.SIGINT)
            raise AssertionError("第一個訊號沒有轉成 KeyboardInterrupt")

        where = f"第二個訊號（{signal.Signals(second).name}）落在事件 {at}"
        with _Originals(raising_sigint=raising_sigint) as originals:
            escaped = None
            code, err = None, ""
            try:
                code, err = _run_cli(monkeypatch, tmp_path, behave, injector)
            except KeyboardInterrupt as exc:
                escaped = exc
            restored = originals.restored()
        assert all(restored.values()), f"{where}：處理器沒有全部還原 {restored}"
        if escaped is not None:
            assert raising_sigint and second == signal.SIGINT, f"{where}：中斷逸出了命令列（只有『還原後的 SIGINT 交給預設處理器』可以）"
        else:
            assert code == 130, f"{where}：第一個訊號的中斷被吞掉（結束碼 {code}）"
            assert "Traceback" not in err, where
        if not injector.injected:
            break
        injections += 1
    else:
        pytest.fail("掃描沒有收斂：事件數超過上限")
    assert injections >= 8, f"掃描覆蓋太少（{injections} 個時點），測試可能沒有真的落在處理器與還原路徑上"


# ---------------------------------------------------------------- SIG-3：第一個訊號落在任何一行


@pytest.mark.posix_only
@pytest.mark.memory_only
@pytest.mark.parametrize("first", [signal.SIGINT, signal.SIGTERM, SIGHUP], ids=lambda s: signal.Signals(s).name)
def test_first_signal_anywhere_still_restores(monkeypatch, tmp_path, first):
    """第一個訊號落在 ``__main__`` 的第 k 個事件之前（安裝前、安裝途中、執行中、收尾空隙、還原途中）。

    不論落在哪裡：沒有例外外洩、處理器全部還原（訊號若在還原之後才到，交給原處理器，不外洩）。
    訊號若被處理器接到，結束碼必為 130；PASS 的替身不會在沒有訊號時變成非 0。
    """
    covered = 0
    for at in range(LINE_BUDGET):
        injector = _Injector(_target_file(), at, first)
        with _Originals() as originals:
            code, err = _run_cli(monkeypatch, tmp_path, lambda: _pass_result(tmp_path), injector)
            restored = originals.restored()
            delivered_to_originals = list(originals.received)
        where = f"第一個訊號（{signal.Signals(first).name}）落在事件 {at}"
        assert all(restored.values()), f"{where}：處理器沒有全部還原 {restored}"
        assert "Traceback" not in err, where
        if injector.injected:
            if delivered_to_originals:
                assert code == 0, f"{where}：訊號已交給原處理器（還原之後才到），結果應維持 PASS（結束碼 {code}）"
            else:
                assert code in (0, 130), f"{where}：結束碼 {code}"
            covered += 1
        else:
            assert code == 0, where
            break
    else:
        pytest.fail("掃描沒有收斂：事件數超過上限")
    assert covered >= 8
