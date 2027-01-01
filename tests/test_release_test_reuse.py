"""推正式版 tag 時「完全相同的內容已在 PR 測過就不重跑」（issue 473）。

PR 的 tests.yml 在兩輪 Python 測試都通過後，留下以 tree 命名的紀錄；release.yml 的 classify-tag 查同一個 tree。
這裡從 workflow 取出兩邊的命令，在真的 git repo 上以假的 gh 實跑。
"""
from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
WORKFLOWS = ROOT / ".github" / "workflows"
PREFIX = "python-tests-passed-"
pytestmark = [pytest.mark.posix_only]  # 這兩個 job 只在 Linux runner 執行

# 假的 gh：與真的相同，--jq 由 jq 處理；失敗時也把錯誤內容印到 stdout。
FAKE_GH = """#!/usr/bin/env bash
[ "$1" = api ] && [ "$3" = --jq ] || exit 64
case "$2" in
  */actions/runs/*) jq -er --arg id "${2##*/}" '.[$id]' "$FAKE_DIR/runs" | jq -r "$4"; exit "${PIPESTATUS[0]}" ;;
esac
printf '%s\\n' "$@" > "$FAKE_DIR/args"
if [ -e "$FAKE_DIR/fail" ]; then cat "$FAKE_DIR/fail"; exit 1; fi
jq -r "$4" "$FAKE_DIR/response"
"""


def _jobs(name: str) -> dict:
    return yaml.safe_load((WORKFLOWS / name).read_text(encoding="utf-8"))["jobs"]


PR_TESTS = {"path": ".github/workflows/tests.yml", "event": "pull_request"}


def _artifact(run_id=700, **overrides):
    run = {"id": run_id, "repository_id": 1, "head_repository_id": 1, **overrides.pop("workflow_run", {})}
    return {"name": "ignored", "expired": False, "workflow_run": run, **overrides}


@pytest.fixture
def lookup(tmp_path):
    repo, fake = tmp_path / "repo", tmp_path / "fake"
    for path in (repo, fake):
        path.mkdir()
    (repo / "file").write_text("內容\n", encoding="utf-8")
    git = ["git", "-C", str(repo), "-c", "user.name=t", "-c", "user.email=t@example.invalid"]
    for args in (["init", "-q"], ["add", "."], ["commit", "-q", "-m", "x"]):
        subprocess.run([*git, *args], check=True)
    tree = subprocess.run([*git, "rev-parse", "HEAD^{tree}"], check=True, capture_output=True, text=True).stdout.strip()
    (fake / "gh").write_text(FAKE_GH, encoding="utf-8")
    (fake / "gh").chmod(0o755)
    step = _jobs("release.yml")["classify-tag"]["steps"][-1]
    assert step["id"] == "reuse-tests"

    def run(artifacts=(), *, failure: str | None = None, runs: dict | None = None) -> str:
        runs = {"700": PR_TESTS, "701": PR_TESTS} if runs is None else runs
        (fake / "runs").write_text(json.dumps(runs), encoding="utf-8")
        (fake / "response").write_text(json.dumps({"total_count": len(artifacts), "artifacts": list(artifacts)}), encoding="utf-8")
        if failure is not None:
            (fake / "fail").write_text(failure, encoding="utf-8")
        out, summary = tmp_path / "out", tmp_path / "summary"
        for path in (out, summary):
            path.unlink(missing_ok=True)
        env = {**os.environ, "PATH": f"{fake}{os.pathsep}{os.environ['PATH']}", "FAKE_DIR": str(fake), "GH_TOKEN": "secret-token-value",
               "GITHUB_REPOSITORY": "owner/repo", "GITHUB_OUTPUT": str(out), "GITHUB_STEP_SUMMARY": str(summary)}
        # GitHub 執行沒有指定 shell 的 run 步驟時，用的就是 bash -e。
        done = subprocess.run(["bash", "-e", "-c", step["run"]], cwd=repo, env=env, capture_output=True, text=True, timeout=60)
        assert done.returncode == 0, done.stderr
        assert "secret-token-value" not in done.stdout + done.stderr + summary.read_text(encoding="utf-8")
        query = (fake / "args").read_text(encoding="utf-8").splitlines()[1]
        assert query == f"repos/owner/repo/actions/artifacts?name={PREFIX}{tree}&per_page=100", "只能以 tag 內容的 tree 查詢"
        result = out.read_text(encoding="utf-8")
        assert ("通過的執行：無" in summary.read_text(encoding="utf-8")) == (result == "reuse=false\n"), "沒有沿用時不得顯示執行編號"
        return result

    run.repo, run.tree = repo, tree
    return run


@pytest.mark.process_rpc
def test_same_content_that_passed_is_reused(lookup):
    assert lookup([_artifact()]) == "reuse=true\n"


@pytest.mark.process_rpc
@pytest.mark.parametrize("artifacts", [
    [], [_artifact(expired=True)], [_artifact(workflow_run={"head_repository_id": 2})], [_artifact(workflow_run={"head_repository_id": None})],
    [_artifact(workflow_run={"head_repository_id": None, "repository_id": None})], [_artifact() | {"workflow_run": None}],
], ids=["no_record", "expired", "from_fork", "deleted_fork", "unknown_repository", "no_run"])
def test_full_tests_without_a_usable_record(lookup, artifacts):
    assert lookup(artifacts) == "reuse=false\n"


@pytest.mark.process_rpc
@pytest.mark.parametrize("run", [
    PR_TESTS | {"path": ".github/workflows/other.yml"}, PR_TESTS | {"event": "push"}, {}, None,
], ids=["other_workflow", "not_a_pull_request", "unknown_origin", "run_lookup_failed"])
def test_record_must_come_from_the_pull_request_tests(lookup, run):
    runs = {} if run is None else {"700": run}
    assert lookup([_artifact()], runs=runs) == "reuse=false\n"
    newest = {} if run is None else {"701": run}
    assert lookup([_artifact(701), _artifact()], runs={**newest, "700": PR_TESTS}) == "reuse=true\n", "最新的不能用時，往前找"


@pytest.mark.process_rpc
def test_usable_record_is_found_behind_unusable_ones(lookup):
    assert lookup([_artifact(expired=True), _artifact() | {"workflow_run": None}, _artifact(workflow_run={"head_repository_id": 2}), _artifact(701)]) == "reuse=true\n"


@pytest.mark.process_rpc
@pytest.mark.parametrize("output", ["", "700", '{"message":"Not Found","status":"404"}'])
def test_full_tests_when_the_query_fails(lookup, output):
    assert lookup([_artifact()], failure=output) == "reuse=false\n"


@pytest.mark.process_rpc
def test_pull_request_records_the_tree_it_actually_tested(lookup, tmp_path):
    job = _jobs("tests.yml")["python-tests-passed"]
    checkout, content, upload = job["steps"]
    assert "ref" not in checkout["with"], "必須與測試 job checkout 同一份內容"
    out = tmp_path / "content-out"
    env = {**os.environ, "RUNNER_TEMP": str(tmp_path), "GITHUB_OUTPUT": str(out)}
    subprocess.run(["bash", "-e", "-c", content["run"]], cwd=lookup.repo, env=env, check=True, timeout=60)
    assert out.read_text(encoding="utf-8") == f"tree={lookup.tree}\n"
    assert upload["with"]["name"] == f"{PREFIX}${{{{ steps.{content['id']}.outputs.tree }}}}"
    assert upload["with"]["overwrite"] is True, "重跑時同名紀錄已存在"


@pytest.mark.process_rpc
def test_no_record_when_the_tested_content_is_unknown(tmp_path):
    content = _jobs("tests.yml")["python-tests-passed"]["steps"][1]
    env = {**os.environ, "RUNNER_TEMP": str(tmp_path), "GITHUB_OUTPUT": str(tmp_path / "out"), "GIT_CEILING_DIRECTORIES": str(tmp_path.parent)}
    done = subprocess.run(["bash", "-e", "-c", content["run"]], cwd=tmp_path, env=env, capture_output=True, timeout=60)
    assert done.returncode != 0 and not (tmp_path / "out").exists(), "讀不到 tree 時必須失敗，不得留下空的紀錄"


@pytest.mark.memory_only
def test_record_requires_both_test_runs_to_succeed():
    job = _jobs("tests.yml")["python-tests-passed"]
    assert sorted(job["needs"]) == ["pytest", "pytest-re2"]
    assert job["if"] == "${{ github.event_name == 'pull_request' && github.event.action != 'labeled' }}", "不得使用狀態函式"
    assert "continue-on-error" not in job and not any({"if", "continue-on-error"} & set(step) for step in job["steps"])
    for name in job["needs"]:
        checkout = _jobs("tests.yml")[f"{name}-shard"]["steps"][0]
        assert checkout["uses"].startswith("actions/checkout@") and "ref" not in checkout["with"]


@pytest.mark.memory_only
def test_only_the_pull_request_tests_write_the_record():
    writers = [path.name for path in WORKFLOWS.glob("*.y*ml") for line in path.read_text(encoding="utf-8").splitlines() if f"name: {PREFIX}" in line]
    assert writers == ["tests.yml"]
