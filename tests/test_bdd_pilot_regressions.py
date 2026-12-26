"""issue 270 第二輪：最佳化、收集環境與相依安裝的回歸防線。"""
from __future__ import annotations

import os
import runpy
import shlex
import subprocess
import sys

import pytest
from packaging.requirements import Requirement

from tools.bdd_pilot import ROOT


@pytest.mark.posix_only
@pytest.mark.process_rpc
class TestRuntime:
    def test_optimized_steps_preserve_rejection_checks(self):
        env = dict(os.environ)
        for name in ("SW_STAGE3_CLI_LOG", "SW_RESOURCE_REPORT"):
            env.pop(name, None)
        run = subprocess.run(
            [sys.executable, "-O", "-m", "pytest", "-q",
             "tests/test_bdd_pilot_runtime.py::test_non_pass_runner_verdict_cannot_pass",
             "tests/test_bdd_pilot_runtime.py::test_original_expect_failure_cannot_pass",
             "tests/test_bdd_pilot_runtime.py::test_changed_or_removed_expect_rejected_and_runner_closed"],
            cwd=ROOT, env=env, capture_output=True, text=True, timeout=60,
        )
        assert run.returncode == 0, run.stdout + run.stderr
        assert "6 passed" in run.stdout

    @pytest.mark.parametrize("collection", ["selectors", "windows_hook"])
    def test_collection_children_leave_parent_evidence_untouched(self, collection, monkeypatch, tmp_path):
        log = tmp_path / "parent-observation.ndjson"
        report = tmp_path / "parent-resource.json"
        report.write_bytes(b"parent evidence\n")
        monkeypatch.setenv("SW_STAGE3_CLI_LOG", str(log))
        monkeypatch.setenv("SW_RESOURCE_REPORT", str(report))
        runtime = runpy.run_path(str(ROOT / "tests/test_bdd_pilot_runtime.py"))
        if collection == "selectors":
            for selector, expected in (("posix_pty and process_rpc", 3),
                                       ("not posix_pty", 0),
                                       ("core_portable or windows_native", 0)):
                runtime["test_feature_tags_drive_real_pytest_selection"](selector, expected)
        else:
            runtime["test_existing_windows_hook_excludes_pilot_before_import"]()
        assert not log.exists(), "收集子行程不得建立外層 CLI 證據檔"
        assert report.read_bytes() == b"parent evidence\n", "收集子行程不得覆寫外層資源證據"


@pytest.mark.core_portable
@pytest.mark.memory_only
class TestDependencies:
    def test_l15_collecting_image_installs_root_test_extra(self):
        """釘住實際會收集整個 tests 的 L1.5 image，而非只查 workflow。"""
        runner = (ROOT / "scripts/docker/run_l15_suite.py").read_text(encoding="utf-8")
        assert '"posix_pty", "tests/"' in runner
        dockerfile = (ROOT / "tools/docker/serialwrap.Dockerfile").read_text(encoding="utf-8")
        commands = dockerfile.replace("\\\n", " ").split("&&")
        installs = [shlex.split(command) for command in commands if "pip install" in command]
        assert any(".[test]" in command for command in installs), "L1.5 收集入口必須安裝根專案 .[test]"

    def test_python310_test_extra_supplies_tomli(self):
        try:
            import tomllib
        except ModuleNotFoundError:
            import tomli as tomllib
        doc = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))
        requirements = [Requirement(value) for value in doc["project"]["optional-dependencies"]["test"]]
        tomli = [item for item in requirements if item.name == "tomli"]
        assert len(tomli) == 1, "Python 3.10 測試需要 tomli 相依"
        assert tomli[0].marker is not None
        assert tomli[0].marker.evaluate({"python_version": "3.10"})
        assert not tomli[0].marker.evaluate({"python_version": "3.11"})
