"""共用 BDD 步驟；daemon 生命週期與判定完全交給既有 func-test runner。"""
from __future__ import annotations

import importlib.util
import json
import queue
import sys
import threading
from pathlib import Path
from typing import Any

import pytest

try:
    from pytest_bdd import given, parsers, then, when
except ModuleNotFoundError as exc:
    raise pytest.UsageError(
        'BDD 試點需要 pytest-bdd==8.1.0；請執行 python3 -m pip install ".[test]"'
    ) from exc

from tools.bdd_pilot import PILOT_CASES, ROOT


def load_runner():
    """延遲載入 POSIX harness，產生器與同步檢查仍可在 Windows 使用。"""
    name = "_serialwrap_bdd_functest_runner"
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, ROOT / "func-test/runner.py")
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


class ScenarioSession:
    """在頂層步驟之間暫停 runner，讓每個 Gherkin step 實際觸發原步驟。

    runner.run() 本身不變，仍負責 pre_daemon_steps、settle、關閉、比較器與最終 verdict。
    子步驟不插入等待，因此 repeat／parallel 的原子性與原有 handler 保持一致。
    """

    def __init__(self, runner: Any) -> None:
        self.runner = runner
        self.events: queue.Queue = queue.Queue()
        self.permits: queue.Queue = queue.Queue()
        self.thread: threading.Thread | None = None
        self.pending: int | None = None
        self.finished = False
        self.error: BaseException | None = None
        self.result: Any = None
        self.executed = 0

    def start(self) -> None:
        if self.thread is not None:
            raise AssertionError("daemon 不可重複啟動")
        original = self.runner._exec_step
        depth = 0

        def gated(step, step_idx, **kwargs):
            nonlocal depth
            # pre_daemon_steps 也呼叫 _exec_step；只攔截 tc.steps 的頂層原物件。
            top = (depth == 0 and 0 <= step_idx < len(self.runner.tc.steps)
                   and step is self.runner.tc.steps[step_idx])
            if top:
                self.events.put(("step", step_idx))
                if not self.permits.get(timeout=120):
                    raise load_runner().StepError("BDD 步驟中止，交回 runner 回收隔離資源")
            depth += 1
            try:
                return original(step, step_idx, **kwargs)
            finally:
                depth -= 1

        self.runner._exec_step = gated

        def run():
            try:
                self.result = self.runner.run()
            except BaseException as exc:
                self.error = exc
            finally:
                self.runner._exec_step = original
                self.events.put(("finished", None))

        self.thread = threading.Thread(target=run, name="bdd-functest")
        self.thread.start()
        self._advance()

    def _advance(self) -> None:
        kind, index = self.events.get(timeout=120)
        self.finished = kind == "finished"
        self.pending = index
        if self.finished:
            self.assert_pass()

    def execute(self, index: int, action: str, payload: dict) -> None:
        if self.finished or self.pending != index:
            raise AssertionError("BDD 步驟順序與 YAML 不符")
        step = self.runner.tc.steps[index]
        if step["action"] != action or step != payload:
            raise AssertionError("BDD 步驟參數／斷言與 YAML 不符")
        self.executed += 1
        self.permits.put(True)
        self._advance()

    def assert_pass(self) -> None:
        # helper 不受 pytest 的 assert rewriting 保護；-O 下也必須保留完整判定。
        if not self.finished:
            raise AssertionError("BDD 尚有未執行的 YAML 步驟")
        if self.error is not None:
            raise self.error
        if not self.result or self.result[0] is not True:
            raise AssertionError(self.result)
        if self.runner.last_result.get("verdict") != "PASS":
            raise AssertionError(self.runner.last_result)
        if self.executed != len(self.runner.tc.steps):
            raise AssertionError("不可漏掉 YAML 步驟")

    def close(self) -> None:
        if self.thread is not None:
            # Given／When／Then 失敗也必須讓原 runner 走 finally 回收，而非另寫停止流程。
            self.permits.put(False)
            self.thread.join(timeout=120)
            if self.thread.is_alive():
                raise AssertionError("既有 runner 未在期限內回收")


@pytest.fixture
def bdd_session():
    sessions = []
    yield sessions
    for session in sessions:
        session.close()


@given(parsers.parse('準備 YAML 情境 "{name}" 的 target 與 profile'), target_fixture="pilot")
def prepare_target(name, tmp_path, bdd_session):
    if name not in PILOT_CASES:
        raise AssertionError("只允許試點白名單，不可指定實機案例")
    module = load_runner()
    from lib.yaml_loader import load_test_case

    case = load_test_case(ROOT / "func-test/scenarios" / f"{name}.yaml")
    runner = module.TestRunner(case, mode="bridge", dut_mode="local-process", report_dir=tmp_path)
    session = ScenarioSession(runner)
    bdd_session.append(session)
    return session


@when("以既有 harness 啟動隔離 daemon 與 bridge")
def start_daemon(pilot):
    pilot.start()


@when(parsers.parse("執行 YAML 步驟 {index:d}「{action}」"))
@then(parsers.parse("執行 YAML 步驟 {index:d}「{action}」"))
def execute_yaml_step(pilot, index, action, docstring):
    """wait_ready、cli submit 與 expect 等皆走 runner 原本的 handler。"""
    pilot.execute(index, action, json.loads(docstring))


@then("既有 runner 的完整結果必須為 PASS")
def check_result(pilot):
    pilot.assert_pass()
