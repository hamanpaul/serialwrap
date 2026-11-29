"""P4-T1：root conftest 的 A/B 標籤隔離契約（`SERIALWRAP_AB_LABEL` 於 pop 後仍被黑箱 harness 看見）。

子 pytest 以 `SERIALWRAP_AB_LABEL=rust-1b` 執行本檔的 child 測試；child 內 `bb_harness.is_rust()` 必須為真，
證明 `tests/ab_env.py` 在 root conftest pop 之前已擷取受測實作選擇器。
"""
from __future__ import annotations

import json
import os
import re
import shlex
import subprocess
import sys
from pathlib import Path

import pytest

pytestmark = [pytest.mark.process_rpc]

REPO_ROOT = Path(__file__).resolve().parents[1]
CONTRACT_DIR = REPO_ROOT / "tests" / "contract_blackbox"
CHILD_NODE = f"{Path(__file__).resolve()}::test_child_is_rust_round"
RUST_DAEMON_DOCTOR_NODEID = (
    "tests/contract_blackbox/test_cli_mgmt_doctor.py::"
    "test_doctor_wal_dir_tracks_real_daemon_restart_config_edit_and_cwd"
)
STAGE1_DRIVER = REPO_ROOT / "scripts" / "rust" / "stage1_exit_driver.sh"


def _stage1b_pytest_args() -> list[str]:
    joined = re.sub(r"[ \t]*\\\n[ \t]*", " ", STAGE1_DRIVER.read_text(encoding="utf-8"))
    match = re.search(
        r"step suite_20groups_linux .*? python3 -m pytest (?P<args>.*?) --junitxml=",
        joined,
    )
    assert match, "找不到 Stage 1B 20groups pytest 命令"
    return shlex.split(match.group("args"))


@pytest.mark.core_portable
def test_child_is_rust_round() -> None:
    """只在子行程（`SW_P4_CHILD=1`）執行；父行程略過。"""
    if os.environ.get("SW_P4_CHILD") != "1":
        pytest.skip("僅供 test_ab_label_survives_root_conftest 啟動的子行程執行")
    sys.path.insert(0, str(CONTRACT_DIR))
    import bb_harness  # noqa: E402

    assert bb_harness.is_rust(), f"ab_label={bb_harness.ab_label()!r}"


@pytest.mark.core_portable
def test_ab_label_survives_root_conftest() -> None:
    env = dict(os.environ, SERIALWRAP_AB_LABEL="rust-1b", SW_P4_CHILD="1")
    res = subprocess.run(
        [sys.executable, "-m", "pytest", "-q", "-p", "no:cacheprovider", CHILD_NODE],
        cwd=str(REPO_ROOT),
        env=env,
        capture_output=True,
        text=True,
        timeout=600,
        check=False,
    )
    assert res.returncode == 0, res.stdout + res.stderr
    assert "1 passed" in res.stdout, res.stdout


@pytest.mark.posix_only
def test_stage1b_collection_and_l1_judge_keep_rust_daemon_node_out_of_python_round(
    tmp_path: Path,
) -> None:
    """Stage 1B 的 Linux collection 保留 Rust daemon 案例但由 Python 輪精確排除。"""
    report_path = tmp_path / "stage1b-resource-report.json"
    collect_env = dict(os.environ)
    collect_env.pop("SW_P4_CHILD", None)
    collect_env.update(
        {
            "SERIALWRAP_AB_LABEL": "rust-1b",
            "SW_RESOURCE_REPORT": str(report_path),
            "PYTEST_ADDOPTS": "--collect-only -p no:cacheprovider",
        }
    )
    collected = subprocess.run(
        [sys.executable, "-m", "pytest", *_stage1b_pytest_args()],
        cwd=str(REPO_ROOT),
        env=collect_env,
        capture_output=True,
        text=True,
        timeout=600,
        check=False,
    )
    output = collected.stdout + collected.stderr
    assert collected.returncode == 0, output
    assert report_path.exists(), output

    lock = json.loads(
        (REPO_ROOT / "tests" / "acceptance" / "l1_required.lock.json").read_text(
            encoding="utf-8"
        )
    )
    spec = lock["sets"]["s1b_20groups"]["linux"]
    report = json.loads(report_path.read_text(encoding="utf-8"))
    assert RUST_DAEMON_DOCTOR_NODEID in report["deselected"], report
    assert RUST_DAEMON_DOCTOR_NODEID not in report["collected"], report
    assert set(spec["nodeids"]) <= set(report["collected"]), report

    # collect-only 證明 collection 與報告 argv；補上全通過結果後交由唯一 L1 judge 驗證。
    report["results"] = [
        {
            "nodeid": nodeid,
            "outcome": "passed",
            "skip_kind": None,
            "phases": {"setup": "passed", "call": "passed", "teardown": "passed"},
        }
        for nodeid in report["collected"]
    ]
    from tests.acceptance import l1_judge

    verdict = l1_judge.judge(
        report,
        spec["nodeids"],
        platform="linux",
        selector=spec["selector"],
    )
    assert verdict["verdict"] == "PASS", {
        "argv": report["argv"],
        "selector": spec["selector"]["argv"],
        "judge": verdict,
    }
