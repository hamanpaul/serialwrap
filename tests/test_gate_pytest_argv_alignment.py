from __future__ import annotations

import json
import shlex
from pathlib import Path

import pytest
import yaml

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

ROOT = Path(__file__).resolve().parents[1]
DESELECT = [
    "tests/test_rust_bench_tools.py::test_cargo_workspace_tests_windows_native",
    "tests/test_rust_stage1b_registration.py::test_p4_required_cases_have_passing_evidence",
    "tests/contract_blackbox/test_p7_invariants.py::test_release_during_login_waits_for_handle_close",
]


def _deselected(argv: list[str]) -> list[str]:
    return [argv[i + 1] for i, token in enumerate(argv[:-1]) if token == "--deselect"]


def test_three_stage2_gates_and_preflight_match_ci_deselects():
    """N3／OD-115：pytest_full 與 preflight 精確排除 CI 不承擔的 Python 節點。"""
    workflows = yaml.safe_load((ROOT / ".github/workflows/tests.yml").read_text(encoding="utf-8"))
    # 無 re2 的整套分批在 pytest-shard、re2 相關測試分批在 pytest-re2-shard：各恰一條命令，都收集整套 tests/、排除同三支，
    # 差別只在外掛的分批選項（完整命令列由 tests/test_rust_ci_workflow.py 釘成 literal）。
    ci_runs = {}
    for job_name in ("pytest-shard", "pytest-re2-shard"):
        runs = [
            step["run"]
            for step in workflows["jobs"][job_name]["steps"]
            if isinstance(step, dict) and "python3 -m pytest -q tests/" in step.get("run", "")
        ]
        assert len(runs) == 1, f"{job_name} 必須恰有一條全套 pytest 命令：{runs}"
        ci_runs[job_name] = runs[0]
    prefixes = {name: run.split(" -p scripts.ci.pytest_shard ")[0] for name, run in ci_runs.items()}
    assert prefixes["pytest-shard"] == prefixes["pytest-re2-shard"], "兩個 CI job 除分批選項外的 pytest 命令列必須逐字相同"
    assert all(_deselected(shlex.split(run)) == DESELECT for run in ci_runs.values())
    # 匯總核對「被排除的測試恰為這三支」：命令列少排或多排都會讓匯總 job 失敗。
    for summary in ("pytest", "pytest-re2"):
        verify = next(step["run"] for step in workflows["jobs"][summary]["steps"] if "shard_tests.py verify" in step.get("run", ""))
        assert shlex.split(verify.split("--expect-excluded ")[1]) == DESELECT, summary

    policy = yaml.safe_load((ROOT / ".project-policy.yml").read_text(encoding="utf-8"))
    tests_step = next(step for step in policy["preflight"]["steps"] if step.get("name") == "tests")
    assert tests_step["argv"] == [
        "python3", "-m", "pytest", "-q", "tests/",
        "--deselect", DESELECT[0], "--deselect", DESELECT[1],
        "--deselect", DESELECT[2],
    ]
    # 全套 13463 支，hosted runner 實測 15937.86 秒，含約 35% 餘裕取 21600 秒。
    assert tests_step["timeout_seconds"] == 21600
    release = (ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8")
    for nodeid in DESELECT:
        assert f"--deselect {nodeid}" in release, f"release workflow 未排除 {nodeid}"
    # release.yml 的 publish 測試 gate 是相同的分批結構（擁有者 2026-12-13 裁決拆出）：各恰一條命令，
    # 與 tests.yml 對應 job 的命令逐字相同；publish 本身不再跑 pytest。
    release_jobs = yaml.safe_load(release)["jobs"]
    for job_name, reference in (("publish-pytest-shard", "pytest-shard"), ("publish-pytest-re2-shard", "pytest-re2-shard")):
        runs = [
            step["run"]
            for step in release_jobs[job_name]["steps"]
            if isinstance(step, dict) and "python3 -m pytest -q tests/" in step.get("run", "")
        ]
        assert len(runs) == 1, f"release.yml 的 {job_name} 必須恰有一條全套 pytest 命令：{runs}"
        assert runs[0] == ci_runs[reference], f"release.yml 的 {job_name} 命令列必須與 tests.yml 逐字相同"
        assert _deselected(shlex.split(runs[0])) == DESELECT
    assert not any(
        "pytest" in str(step.get("run", "")) for step in release_jobs["publish"]["steps"] if isinstance(step, dict)
    ), "release.yml 的 publish 不得再跑 pytest（已拆到 publish-pytest-shard／publish-pytest-re2-shard）"

    sources = {}
    for relative in ("scripts/rust/slice21_gate.sh", "scripts/rust/p7_gate.sh", "scripts/rust/slice24_exit.sh"):
        source = (ROOT / relative).read_text(encoding="utf-8")
        sources[relative] = source
        for nodeid in DESELECT:
            assert f"--deselect {nodeid}" in source, f"{relative} 未排除 {nodeid}"

    s21_record = next(
        line.strip() for line in sources["scripts/rust/slice21_gate.sh"].splitlines()
        if line.strip().startswith("record pytest_full ") and "--command" in line
    )
    for nodeid in DESELECT:
        assert f"--deselect {nodeid}" in s21_record, "s21 記錄列命令與實際 argv 不一致"

    shared_source = (ROOT / "scripts/rust/gate_shared.sh").read_text(encoding="utf-8")
    assert ('for item in lock["sets"]["s21_gate:pytest_full"]["linux"]["selector"]["argv"]:'
            in shared_source)
    shared_pytest = next(
        line.strip() for line in shared_source.splitlines()
        if 'python3 -m pytest "${PYTEST_ARGV[@]}"' in line
    )
    assert '--junitxml="$PYTEST_DATA/junit.xml"' in shared_pytest
    lock = json.loads((ROOT / "tests/acceptance/l1_required.lock.json").read_text(encoding="utf-8"))
    shared_argv = lock["sets"]["s21_gate:pytest_full"]["linux"]["selector"]["argv"]
    p7_argv = lock["sets"]["p7_gate:python3-m-pytest-q-tests"]["linux"]["selector"]["argv"]
    assert shared_argv == p7_argv
    assert _deselected(shared_argv) == DESELECT
