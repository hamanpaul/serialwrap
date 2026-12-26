"""先以未插入 BDD 步驟的原 runner 驗證同一批 YAML，保留可比較的入口。"""
from __future__ import annotations

import pytest

from tools.bdd_pilot import PILOT_CASES, ROOT
from tools.bdd_steps import load_runner

pytestmark = [pytest.mark.posix_only, pytest.mark.posix_pty, pytest.mark.process_rpc]


@pytest.mark.parametrize("name", PILOT_CASES)
def test_original_yaml_runner(name, tmp_path):
    module = load_runner()
    from lib.yaml_loader import load_test_case

    case = load_test_case(ROOT / "func-test/scenarios" / f"{name}.yaml")
    runner = module.TestRunner(case, mode="bridge", dut_mode="local-process", report_dir=tmp_path)
    ok, message = runner.run()
    assert ok, message
    # runner.run 對 SKIP 也會回 true，故必須另核對 verdict。
    assert runner.last_result["verdict"] == "PASS", runner.last_result
