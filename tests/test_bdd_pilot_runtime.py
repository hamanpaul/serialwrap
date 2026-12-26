"""試點接線的拒絕路徑、回收與實際 marker 選取。"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from types import SimpleNamespace

import pytest

from tools.bdd_pilot import ROOT
from tools.bdd_steps import ScenarioSession

pytestmark = [pytest.mark.posix_only, pytest.mark.process_rpc]


def _collection_env():
    """收集子行程使用自己的環境，保留外層 session 的證據檔所有權。"""
    env = dict(os.environ)
    for name in ("SW_STAGE3_CLI_LOG", "SW_RESOURCE_REPORT", "PYTEST_ADDOPTS"):
        env.pop(name, None)
    return env


class FakeRunner:
    """只替代產品動作，驗證接線不會把原 runner 的失敗當 PASS。"""

    def __init__(self, verdict="PASS", fail=False):
        self.tc = SimpleNamespace(steps=[{"action": "cli", "expect": {"ok": True}}])
        self.verdict = verdict
        self.fail = fail
        self.last_result = {}
        self.calls = []
        self.closed = False

    def _exec_step(self, step, step_idx):
        self.calls.append((step_idx, step))
        if self.fail:
            raise ValueError("原 expect 失敗")

    def run(self):
        verdict = self.verdict
        try:
            for index, step in enumerate(self.tc.steps):
                self._exec_step(step, index)
        except Exception:
            verdict = "FAIL"
        finally:
            self.closed = True
        self.last_result = {"verdict": verdict}
        return verdict in {"PASS", "SKIP"}, verdict


def test_each_gherkin_step_triggers_original_handler():
    runner = FakeRunner()
    session = ScenarioSession(runner)
    try:
        session.start()
        assert runner.calls == []
        session.execute(0, "cli", runner.tc.steps[0])
        session.assert_pass()
        assert runner.calls == [(0, runner.tc.steps[0])]
    finally:
        session.close()
    assert runner.closed


@pytest.mark.parametrize("verdict", ["FAIL", "INSUFFICIENT_EVIDENCE", "SKIP"])
def test_non_pass_runner_verdict_cannot_pass(verdict):
    runner = FakeRunner(verdict)
    session = ScenarioSession(runner)
    try:
        session.start()
        with pytest.raises(AssertionError):
            session.execute(0, "cli", runner.tc.steps[0])
    finally:
        session.close()
    assert runner.closed


def test_original_expect_failure_cannot_pass():
    runner = FakeRunner(fail=True)
    session = ScenarioSession(runner)
    try:
        session.start()
        with pytest.raises(AssertionError):
            session.execute(0, "cli", runner.tc.steps[0])
    finally:
        session.close()
    assert runner.calls and runner.closed


@pytest.mark.parametrize("payload", [{"action": "cli"}, {"action": "cli", "expect": {"ok": False}}])
def test_changed_or_removed_expect_rejected_and_runner_closed(payload):
    runner = FakeRunner()
    session = ScenarioSession(runner)
    try:
        session.start()
        with pytest.raises(AssertionError, match="斷言與 YAML 不符"):
            session.execute(0, "cli", payload)
        with pytest.raises(AssertionError, match="未執行"):
            session.assert_pass()
    finally:
        session.close()
    assert runner.calls == [] and runner.closed


@pytest.mark.parametrize("selector,expected", [
    ("posix_pty and process_rpc", 3),
    ("not posix_pty", 0),
    ("core_portable or windows_native", 0),
])
def test_feature_tags_drive_real_pytest_selection(selector, expected):
    run = subprocess.run(
        [sys.executable, "-m", "pytest", "--collect-only", "-q", "tests/bdd/test_yaml_pilot.py", "-m", selector],
        cwd=ROOT, env=_collection_env(), capture_output=True, text=True, timeout=60,
    )
    assert run.returncode == (0 if expected else 5), run.stdout + run.stderr
    nodes = [line for line in run.stdout.splitlines() if line.startswith("tests/bdd/") and "::test_" in line]
    assert len(nodes) == expected, run.stdout


def test_missing_bdd_dependency_fails_with_installation_instruction():
    script = '''
import sys
class MissingBDD:
    def find_spec(self, fullname, path=None, target=None):
        if fullname == "pytest_bdd":
            raise ModuleNotFoundError("pytest_bdd")
sys.meta_path.insert(0, MissingBDD())
import tools.bdd_steps
'''
    run = subprocess.run([sys.executable, "-c", script], cwd=ROOT, capture_output=True, text=True, timeout=30)
    assert run.returncode != 0
    assert "pytest-bdd==8.1.0" in run.stderr and "pip install" in run.stderr


def test_existing_windows_hook_excludes_pilot_before_import():
    """在 POSIX 以原資源外掛的 OS 測試接縫驗證收集，不啟動 Windows 程式。"""
    script = '''
import sys
sys.path.insert(0, "tests")
import resource_report_plugin
resource_report_plugin.rr._FORCE_OS = "nt"
import pytest
raise SystemExit(pytest.main(["--collect-only", "-q", "tests/bdd/test_yaml_pilot.py"]))
'''
    run = subprocess.run([sys.executable, "-c", script], cwd=ROOT, env=_collection_env(),
                         capture_output=True, text=True, timeout=60)
    assert run.returncode == 5, run.stdout + run.stderr
    assert "no tests collected" in run.stdout
    assert "skipped" not in run.stdout and "ERROR" not in run.stdout


def test_feature_tags_and_payloads_preserve_yaml():
    """直接解析 Gherkin，交叉確認能力標記與完整步驟而非只比產生器字串。"""
    from gherkin.parser import Parser

    for path in (ROOT / "tests/bdd/features").glob("*.feature"):
        feature = Parser().parse(path.read_text(encoding="utf-8"))["feature"]
        assert {t["name"] for t in feature["tags"]} == {"@posix_only", "@posix_pty", "@process_rpc"}
        steps = feature["children"][0]["scenario"]["steps"]
        payloads = [json.loads(s["docString"]["content"]) for s in steps if "docString" in s]
        import yaml

        original = yaml.safe_load((ROOT / "func-test/scenarios" / f"{path.stem}.yaml").read_text(encoding="utf-8"))
        assert payloads == original["steps"]
