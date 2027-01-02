# tests/test_stage3_suites.py
"""P9-T5B 子 PR 5B-1：suite adapter 核心與 L1.5 func-test adapter 的替身驅動紅燈測試。

依據 plans/10-stage3-canary.md Task 5B（「拆分與順序」「2026-12-01 裁決的落實」、L1.5 adapter 行為、
Step 1 測試表中子 PR 為 5B-1 的列），以及 2026-12-01 編排者裁決「T5B（suite adapter）設計對照」：
- func-test 逐案呼叫，root 報告逐案保存；SKIP／FAIL 依報告內容區分，不依 rc（第 11 項）；
- L1.5 身分比 launcher sha、release manifest 與 deployed tree（第 6 項）；
- endpoints.json 只列持久資源，每案資源放 ``ephemeral``，每條路徑都寫出（第 3 項）；
- docker 只用 D1，``--dut-image`` 傳 image ID，逐 run 核對並查殘留容器（第 2 項）；
- ``dut_generation`` 的 restart 例外由 scenario 的 logical_reboot 步驟推導（第 8 項）；
- 凍結 context 以 ``SW_STAGE3_RUN_CONTEXT`` 傳給 runner，原始報告必須記錄（第 5 項）；
- ``run_side`` 必傳 ``probe``，尚未交付的 runner fail closed（第 4、12 項）。

本檔為 core_portable：Linux 與 Windows CI 都會執行；只用替身與暫存檔，不啟動 func-test、daemon、bridge 或
docker。``tools.stage3.suites`` 一律在函式內延遲 import，使紅燈為每個測試各自的 ModuleNotFoundError。
``test_fakes_suites_*`` 為替身自檢，不依賴被測模組。
"""
from __future__ import annotations

import ast
import dataclasses
import importlib
import inspect
import json
import os
import shutil
import sys
from pathlib import Path
from typing import Any

import pytest

from fakes_yaml import cached_yaml  # noqa: F401 - 匯入即啟用 YAML 解析快取（issue 516）
import fakes_suites as fs
from tools.stage3 import ab_manifest, release_check
from tools.stage3.ab_diff import diff_l15, load_case_runs

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

REPO_ROOT = Path(__file__).resolve().parents[1]
RULES_PATH = REPO_ROOT / "contracts" / "ab_normalization.yaml"
NOW = "2026-12-01T00:00:00+00:00"
PLAIN = fs.PLAIN_CASE
REBOOT = fs.REBOOT_CASE


# ---------------------------------------------------------------- 共用工具


def _suites() -> Any:
    return importlib.import_module("tools.stage3.suites")


_TEMPLATES: dict[str, Path] = {}


def _template(factory: pytest.TempPathFactory, case_ids: tuple[str, ...], docker: bool) -> Path:
    key = repr((case_ids, docker))
    if key not in _TEMPLATES:
        repo = factory.mktemp("suites-template") / "repo"
        fs.l15_manifest(repo, case_ids=case_ids, docker=docker)
        _TEMPLATES[key] = repo
    return _TEMPLATES[key]


@dataclasses.dataclass
class Ctx:
    tmp: Path
    m: Any
    ft: fs.FunctestFake
    runner: fs.SuitesRunner

    def side(self, label: str) -> Any:
        return next(side for side in self.m.sides if side.label == label)

    def inst(self, label: str, round: int = 1) -> Any:
        return fs.make_instance(self.m, self.side(label), round=round, base_dir=self.tmp / "out")

    def run(
        self, label: str, *, round: int = 1, probe: Any = None, m: Any = None, **extra: Any
    ) -> tuple[Any, Any]:
        inst = self.inst(label, round)
        manifest = self.m if m is None else m
        result = _suites().run_side(
            manifest, self.side(label), inst, run=self.runner, spawn=self.runner.spawn, now=lambda: NOW,
            probe=probe if probe is not None else fs.RecordingProbe(), **extra,
        )
        return inst, result

    def verify(self, label: str, result: Any, **kwargs: Any) -> list[str]:
        trees = kwargs.pop("expected_trees", fs.expected_trees(self.side(label)))
        return _suites().verify_run_identity(self.m, self.side(label), result, expected_trees=trees, **kwargs)


@pytest.fixture
def make_ctx(tmp_path: Path, tmp_path_factory: pytest.TempPathFactory):
    def build(*, case_ids: tuple[str, ...] = fs.BRIDGE_CASES, docker: bool = False, identity: str = "per_env") -> Ctx:
        template = _template(tmp_path_factory, tuple(case_ids), docker)
        repo = tmp_path / "repo"
        shutil.copytree(template, repo)
        m = ab_manifest.load_manifest(repo / "ab-manifest.json", repo_root=repo)
        ft = fs.FunctestFake(repo, identity=identity)
        return Ctx(tmp=tmp_path, m=m, ft=ft, runner=fs.SuitesRunner(ft))
    return build


def _flag(argv: list[str], name: str) -> str | None:
    for index, token in enumerate(argv):
        if token == name and index + 1 < len(argv):
            return argv[index + 1]
    return None


def _calls(ctx: Ctx, label: str) -> list[dict[str, Any]]:
    return [call for call in ctx.runner.functest_calls() if call["side"] == label]


def _manifests(report_dir: Path) -> list[dict[str, Any]]:
    out = []
    for paths in load_case_runs(report_dir).values():
        for path in paths:
            out.append(json.loads((path / "manifest.json").read_text(encoding="utf-8")))
    return out


def _has_note(result: Any, fragment: str) -> bool:
    return any(fragment in str(note) for note in result.notes)


def _ab_env(tmp_path: Path, name: str, **kwargs: Any) -> fs.AbEnv:
    kwargs.setdefault("case_ids", list(fs.BRIDGE_CASES))
    case_ids = kwargs.pop("case_ids")
    return fs.ab_env(tmp_path / name, **kwargs, **{"case_ids": case_ids})


def _env_run(env: fs.AbEnv, label: str, round: int = 1, probe: Any = None) -> tuple[Any, Any]:
    inst = env.instance(label, round)
    result = _suites().run_side(
        env.m, env.side(label), inst, run=env.runner, spawn=env.runner.spawn, now=lambda: NOW,
        probe=probe if probe is not None else fs.RecordingProbe(),
    )
    return inst, result


# ---------------------------------------------------------------- 替身自檢（不依賴被測模組，應為綠燈）


def _drive_fake(env: fs.AbEnv, label: str) -> Path:
    """以 adapter 預期的 argv 直接驅動替身（不經被測模組），並模擬 root 報告逐案保存與逐 run 的 release manifest 副本。"""
    inst = env.instance(label)
    m = env.m
    for case_id in m.case_ids:
        argv = [sys.executable, str(m.repo_root / "func-test" / "runner.py"), "--mode", "bridge",
                "--dut-mode", "local-process", "--report-dir", str(inst.report_dir),
                "--selftest-report", str(m.repo_root / m.suite.selftest_report.path), "--case", case_id]
        if case_id == REBOOT:
            argv.append("--scenarios")
        call_env = dict(inst.env)
        call_env[fs.CONTEXT_ENV] = str((m.repo_root / m.candidate_context.path).resolve())
        env.runner(argv, env=call_env, timeout=60)
        (inst.report_dir / "func-test-report.json").replace(inst.report_dir / case_id / "func-test-report.json")
        release_manifest = Path(env.side(label).bundle_dir) / "release-manifest.json"
        for run_manifest in (inst.report_dir / case_id / "bridge").glob("*/manifest.json"):
            shutil.copyfile(release_manifest, run_manifest.parent / release_manifest.name)
    return inst.report_dir


def test_fakes_suites_tree_matches_t7b_and_l15_schema(tmp_path: Path):
    jsonschema = pytest.importorskip("jsonschema")
    schema = json.loads((REPO_ROOT / "tests" / "acceptance" / "l15_manifest.schema.json").read_text(encoding="utf-8"))
    env = _ab_env(tmp_path, "one")
    env.functest.run_index_base = 1
    a_dir = _drive_fake(env, "A")
    b_dir = _drive_fake(env, "B")
    for report_dir in (a_dir, b_dir):
        assert set(load_case_runs(report_dir)) == set(env.m.case_ids)
        for manifest in _manifests(report_dir):
            context = manifest.pop("stage3_context")
            assert context["sha256"] == env.m.candidate_context.sha256
            jsonschema.Draft202012Validator(schema).validate(manifest)
    result = diff_l15(a_dir, b_dir, registered={}, case_changes={}, required_case_ids=set(env.m.case_ids),
                      rules_path=RULES_PATH)
    assert result["ok"] is True, result["integrity_problems"]

    # 真實 func-test 的 run 目錄自 0 起算；替身預設照實。
    real = _ab_env(tmp_path, "zero")
    zero_dir = _drive_fake(real, "A")
    assert {path.name for paths in load_case_runs(zero_dir).values() for path in paths} == {"0"}


def test_fakes_suites_scenario_case_requires_scenarios_flag(tmp_path: Path):
    env = _ab_env(tmp_path, "one")
    inst = env.instance("A")
    result = env.runner([sys.executable, str(env.m.repo_root / "func-test" / "runner.py"), "--mode", "bridge",
                         "--report-dir", str(inst.report_dir), "--case", REBOOT], env=dict(inst.env))
    assert result.rc == 1
    assert list(inst.report_dir.iterdir()) == []


def test_fakes_suites_rc_and_product_failure_are_independent(tmp_path: Path):
    env = _ab_env(tmp_path, "rc", b_functest_rc=1)
    b_dir = _drive_fake(env, "B")
    assert [call for call in env.runner.functest_calls()]
    verdicts = {m["case_id"]: json.loads((b_dir / m["case_id"] / "bridge" / "0" / "comparison.json")
                                         .read_text(encoding="utf-8"))["verdict"] for m in _manifests(b_dir)}
    assert set(verdicts.values()) == {"PASS"}
    assert env.failure_sources("B", 1) == []

    fail = _ab_env(tmp_path, "fail", b_product_fail_rounds=(1,))
    assert fail.product_fail_case in fail.m.case_ids
    a_dir = _drive_fake(fail, "A")
    b_dir = _drive_fake(fail, "B")
    sources = fail.failure_sources("B", 1)
    assert [source["case"] for source in sources] == [fail.product_fail_case]
    comparison = json.loads((b_dir / sources[0]["source_ref"]).read_text(encoding="utf-8"))
    assert comparison["verdict"] == "FAIL"
    a_comparison = json.loads((a_dir / sources[0]["source_ref"]).read_text(encoding="utf-8"))
    assert a_comparison["verdict"] == "PASS"
    assert fail.failure_sources("A", 1) == []


def test_fakes_suites_spawn_and_terminate_are_recorded(tmp_path: Path):
    runner = fs.SuitesRunner()
    proc = runner.spawn(["observer", "--x"], env={"SW_STAGE3_SIDE": "A"})
    proc.terminate()
    proc.kill()
    assert [call["kind"] for call in runner.calls] == ["spawn", "terminate", "kill"]
    assert runner.calls[0]["side"] == "A"
    with pytest.raises(NotImplementedError):
        fs.ab_env(tmp_path / "l2", layer="l2")


# ---------------------------------------------------------------- L1.5 呼叫與 env


def test_l15_passes_artifact_env_and_report_dir(make_ctx):
    ctx = make_ctx()
    for label in ("A", "B"):
        side = ctx.side(label)
        inst = ctx.inst(label)
        before = dict(inst.env)
        result = _suites().run_side(ctx.m, side, inst, run=ctx.runner, spawn=ctx.runner.spawn, now=lambda: NOW,
                                    probe=fs.RecordingProbe())
        assert dict(inst.env) == before
        assert fs.CONTEXT_ENV not in inst.env
        assert result.status == "PASS", result.notes
        assert Path(result.report_dir) == inst.report_dir
        calls = _calls(ctx, label)
        assert sorted(_flag(call["argv"], "--case") for call in calls) == sorted(ctx.m.case_ids)
        for call in calls:
            argv = call["argv"]
            case_id = _flag(argv, "--case")
            assert argv[0] == sys.executable
            assert Path(argv[1]) == ctx.m.repo_root / "func-test" / "runner.py"
            assert _flag(argv, "--mode") == "bridge"
            assert _flag(argv, "--dut-mode") == "local-process"
            assert "--dut-image" not in argv
            assert _flag(argv, "--report-dir") == str(inst.report_dir)
            selftest = Path(_flag(argv, "--selftest-report") or "")
            assert selftest.is_absolute()
            assert selftest.resolve() == (ctx.m.repo_root / ctx.m.suite.selftest_report.path).resolve()
            assert ("--scenarios" in argv) == (case_id == REBOOT)
            env = call["env"]
            assert env["SERIALWRAP_CLI_EXE"] == str(side.cli_exe)
            assert env["SERIALWRAP_DAEMON_EXE"] == str(side.daemon_exe)
            assert env["SW_STAGE3_SIDE"] == label
            context = Path(env[fs.CONTEXT_ENV])
            assert context.is_absolute()
            assert context.resolve() == (ctx.m.repo_root / ctx.m.candidate_context.path).resolve()
            assert call["timeout"] is not None and 0 < call["timeout"] <= ctx.m.suite.timeout_s


def test_l15_report_dir_is_absolute_across_child_working_directory(make_ctx, monkeypatch):
    ctx = make_ctx(case_ids=(PLAIN,))
    inst = ctx.inst("A")
    relative = inst.report_dir.relative_to(ctx.tmp)
    inst = dataclasses.replace(inst, report_dir=relative)
    child_cwd = ctx.tmp / "different-child-cwd"
    child_cwd.mkdir()
    monkeypatch.chdir(ctx.tmp)

    def invoke(argv, *, env=None, timeout=None, cwd=None, bytes_output=False):
        original_cwd = Path.cwd()
        os.chdir(child_cwd)
        try:
            return ctx.runner(argv, env=env, timeout=timeout, cwd=cwd, bytes_output=bytes_output)
        finally:
            os.chdir(original_cwd)

    result = _suites().run_side(
        ctx.m, ctx.side("A"), inst, run=invoke, spawn=ctx.runner.spawn, now=lambda: NOW,
        probe=fs.RecordingProbe(),
    )

    assert result.status == "PASS", result.notes
    assert result.report_dir.is_absolute()
    assert Path(_flag(_calls(ctx, "A")[0]["argv"], "--report-dir")).is_absolute()


def test_l15_passes_artifact_env_and_report_dir_timeout_is_suite_budget(make_ctx):
    """timeout_s 是整個 suite 的上限：以前面各次 CmdResult.elapsed_s 累計扣除；用盡後不再呼叫其餘案例。"""
    ctx = make_ctx()
    budget = ctx.m.suite.timeout_s
    first, second = sorted(ctx.m.case_ids)
    ctx.ft.set(first, elapsed_s=budget - 600)
    _, result = ctx.run("A")
    calls = _calls(ctx, "A")
    assert [_flag(call["argv"], "--case") for call in calls] == [first, second]
    assert calls[1]["timeout"] <= 600 + 1e-6
    assert result.status == "PASS", result.notes

    ctx.ft.set(first, elapsed_s=budget)
    ctx.runner.calls.clear()
    _, result = ctx.run("B")
    calls = _calls(ctx, "B")
    assert [_flag(call["argv"], "--case") for call in calls] == [first]
    assert result.status == "INFRA_ERROR"
    assert _has_note(result, second)


@pytest.mark.parametrize(
    "token",
    [
        "--repeat",
        "--selftest-report",
        "--case",
        "--category",
        "--mode",
        "--repeat=5",
        "--selftest-report=/other/report.json",
        "--case=other-case",
        "--self",
        "unexpected-token",
    ],
)
def test_l15_rejects_unsupported_extra_args_before_functest(make_ctx, token):
    ctx = make_ctx(case_ids=(PLAIN,))
    m = dataclasses.replace(ctx.m, suite=dataclasses.replace(ctx.m.suite, extra_args=(token,)))

    inst, result = ctx.run("A", m=m)

    assert result.status == "INFRA_ERROR"
    # 回傳文字不含 manifest 自由文字（2026-12-11 s3 待辦）：選項只留名稱、不印 `=` 之後的值
    shown = {
        "--repeat=5": "--repeat",
        "--selftest-report=/other/report.json": "--selftest-report",
        "--case=other-case": "--case",
    }.get(token, token)
    assert f"unsupported func-test extra argument: {shown}" in result.notes
    assert ctx.runner.functest_calls() == []
    assert (inst.report_dir / "endpoints.json").is_file()


@pytest.mark.parametrize("token", ["--verbose", "-v"])
def test_l15_allows_verbose_extra_args_verbatim(make_ctx, token):
    ctx = make_ctx(case_ids=(PLAIN,))
    m = dataclasses.replace(ctx.m, suite=dataclasses.replace(ctx.m.suite, extra_args=(token,)))

    _, result = ctx.run("A", m=m)

    assert result.status == "PASS", result.notes
    calls = ctx.runner.functest_calls()
    assert len(calls) == 1
    assert calls[0]["argv"][-1] == token


@pytest.mark.parametrize(
    "first_verdict, expected",
    [("FAIL", "FAIL"), ("PASS", "INFRA_ERROR")],
)
def test_l15_incomplete_repeat_timeout_preserves_completed_iteration_verdict(make_ctx, first_verdict, expected):
    ctx = make_ctx(case_ids=(PLAIN,))
    ctx.ft.set(
        PLAIN,
        runs=2,
        verdicts=(first_verdict, "PASS"),
        timed_out_after_runs=1,
        complete=False,
    )

    inst, result = ctx.run("B")

    report = json.loads((inst.report_dir / PLAIN / "func-test-report.json").read_text(encoding="utf-8"))
    assert report["complete"] is False
    assert [row["verdict"] for row in report["results"]] == [first_verdict]
    assert result.status == expected, result.notes
    assert _has_note(result, "func-test timed out")
    assert len(ctx.runner.functest_calls()) == 1


@pytest.mark.parametrize(
    "verdicts, expected",
    [
        (("PASS", "PASS"), "PASS"),
        (("PASS", "FAIL"), "FAIL"),
        (("PASS", "SKIP"), "INFRA_ERROR"),
        (("FAIL", "SKIP"), "FAIL"),
        (("FAIL", "INSUFFICIENT_EVIDENCE"), "FAIL"),
    ],
)
def test_l15_complete_repeat_aggregates_all_iteration_verdicts(make_ctx, verdicts, expected):
    ctx = make_ctx(case_ids=(PLAIN,))
    ctx.ft.set(PLAIN, runs=len(verdicts), verdicts=verdicts)

    inst, result = ctx.run("B")

    report = json.loads((inst.report_dir / PLAIN / "func-test-report.json").read_text(encoding="utf-8"))
    assert report["complete"] is True
    assert [row["verdict"] for row in report["results"]] == list(verdicts)
    assert result.status == expected, result.notes


def _mutating_functest_runner(ctx, mutate):
    """在替身寫出 root report 後改欄位，保留真實 adapter 呼叫流程。"""
    def invoke(argv, *, env=None, timeout=None, cwd=None, bytes_output=False):
        result = ctx.runner(argv, env=env, timeout=timeout, cwd=cwd, bytes_output=bytes_output)
        report_path = Path(_flag(argv, "--report-dir")) / "func-test-report.json"
        report = json.loads(report_path.read_text(encoding="utf-8"))
        mutate(report)
        report_path.write_text(json.dumps(report, ensure_ascii=False) + "\n", encoding="utf-8")
        return result
    return invoke


@pytest.mark.parametrize(
    "mutation",
    [
        pytest.param(lambda row: row.update(run_index=999), id="missing-run-index"),
        pytest.param(lambda row: row.update(evidence_dir="/missing/run"), id="missing-evidence-dir"),
        pytest.param(lambda row: row.update(mode="pty"), id="wrong-mode"),
        pytest.param(lambda row: row.update(run_index=True), id="bool-run-index"),
        pytest.param(lambda row: row.update(run_index=-1), id="negative-run-index"),
        pytest.param(lambda row: row.update(run_index="0"), id="string-run-index"),
        pytest.param(lambda row: row.update(evidence_dir=str(Path(row["evidence_dir"]).with_name("00"))),
                     id="leading-zero-evidence"),
    ],
)
def test_l15_pass_requires_verifiable_result_run(make_ctx, mutation):
    ctx = make_ctx(case_ids=(PLAIN,))
    inst = ctx.inst("A")
    runner = _mutating_functest_runner(ctx, lambda report: mutation(report["results"][0]))

    result = _suites().run_side(
        ctx.m, ctx.side("A"), inst, run=runner, spawn=ctx.runner.spawn, now=lambda: NOW,
        probe=fs.RecordingProbe(),
    )

    assert result.status == "INFRA_ERROR", result.notes
    assert _has_note(result, "func-test PASS evidence is not verifiable")


@pytest.mark.parametrize(
    "mutation",
    [
        pytest.param(lambda report: report["results"][1].update(
            run_index=report["results"][0]["run_index"],
            evidence_dir=report["results"][0]["evidence_dir"],
        ), id="duplicate-reference"),
        pytest.param(lambda report: report["results"].pop(), id="unused-actual-run"),
    ],
)
def test_l15_complete_report_requires_one_to_one_run_set(make_ctx, mutation):
    ctx = make_ctx(case_ids=(PLAIN,))
    ctx.ft.set(PLAIN, runs=2)
    inst = ctx.inst("A")
    runner = _mutating_functest_runner(ctx, lambda report: mutation(report) if len(report["results"]) > 1 else None)

    result = _suites().run_side(
        ctx.m, ctx.side("A"), inst, run=runner, spawn=ctx.runner.spawn, now=lambda: NOW,
        probe=fs.RecordingProbe(),
    )

    assert result.status == "INFRA_ERROR", result.notes
    assert _has_note(result, "func-test results do not map one-to-one to bridge runs")


@pytest.mark.parametrize("mismatch", ["manifest-case", "missing-run"])
def test_l15_complete_report_missing_or_mismatched_manifest_is_infra(make_ctx, mismatch):
    ctx = make_ctx(case_ids=(PLAIN,))
    inst = ctx.inst("A")

    def mutate(report):
        if mismatch == "missing-run":
            (inst.report_dir / PLAIN / "bridge" / "0").rename(inst.report_dir / PLAIN / "bridge" / "9")
        else:
            manifest = inst.report_dir / PLAIN / "bridge" / "0" / "manifest.json"
            value = json.loads(manifest.read_text(encoding="utf-8"))
            value["case_id"] = REBOOT
            manifest.write_text(json.dumps(value) + "\n", encoding="utf-8")

    runner = _mutating_functest_runner(ctx, mutate)
    result = _suites().run_side(
        ctx.m, ctx.side("A"), inst, run=runner, spawn=ctx.runner.spawn, now=lambda: NOW,
        probe=fs.RecordingProbe(),
    )

    assert result.status == "INFRA_ERROR", result.notes
    assert _has_note(result, "func-test PASS evidence is not verifiable")


@pytest.mark.parametrize("field, value", [("case_id", REBOOT), ("mode", "pty")])
def test_l15_pass_manifest_identity_must_match_result_case(make_ctx, field, value):
    ctx = make_ctx(case_ids=(PLAIN,))
    inst = ctx.inst("A")

    def mutate(_report):
        manifest = inst.report_dir / PLAIN / "bridge" / "0" / "manifest.json"
        row = json.loads(manifest.read_text(encoding="utf-8"))
        row[field] = value
        manifest.write_text(json.dumps(row) + "\n", encoding="utf-8")

    result = _suites().run_side(
        ctx.m, ctx.side("A"), inst, run=_mutating_functest_runner(ctx, mutate),
        spawn=ctx.runner.spawn, now=lambda: NOW, probe=fs.RecordingProbe(),
    )

    assert result.status == "INFRA_ERROR", result.notes
    assert _has_note(result, "func-test PASS evidence is not verifiable")


def test_l15_repeat_passes_with_exact_one_to_one_evidence(make_ctx):
    ctx = make_ctx(case_ids=(PLAIN,))
    ctx.ft.set(PLAIN, runs=3)

    inst, result = ctx.run("A")

    report = json.loads((inst.report_dir / PLAIN / "func-test-report.json").read_text(encoding="utf-8"))
    assert result.status == "PASS", result.notes
    assert [row["run_index"] for row in report["results"]] == [0, 1, 2]
    assert {path.name for path in (inst.report_dir / PLAIN / "bridge").iterdir()} == {"0", "1", "2"}


def test_l15_complete_report_rejects_non_directory_bridge_item(make_ctx):
    ctx = make_ctx(case_ids=(PLAIN,))
    inst = ctx.inst("A")

    def mutate(_report):
        (inst.report_dir / PLAIN / "bridge" / "extra.txt").write_text("unexpected\n", encoding="utf-8")

    result = _suites().run_side(
        ctx.m, ctx.side("A"), inst, run=_mutating_functest_runner(ctx, mutate),
        spawn=ctx.runner.spawn, now=lambda: NOW, probe=fs.RecordingProbe(),
    )

    assert result.status == "INFRA_ERROR", result.notes


def test_l15_verified_fail_survives_invalid_pass_run_reference(make_ctx):
    ctx = make_ctx(case_ids=(PLAIN,))
    ctx.ft.set(PLAIN, runs=2, verdicts=("FAIL", "PASS"))
    inst = ctx.inst("B")

    def mutate(report):
        report["results"][1]["evidence_dir"] = str(inst.report_dir / PLAIN / "bridge" / "999")

    result = _suites().run_side(
        ctx.m, ctx.side("B"), inst, run=_mutating_functest_runner(ctx, mutate),
        spawn=ctx.runner.spawn, now=lambda: NOW, probe=fs.RecordingProbe(),
    )

    assert result.status == "FAIL", result.notes
    assert _has_note(result, "func-test PASS evidence is not verifiable")


@pytest.mark.parametrize("position", [0, 1], ids=["invalid-before-fail", "invalid-after-fail"])
@pytest.mark.parametrize(
    "invalid_verdict",
    [([], "array"), ({}, "object"), (None, "none"), (7, "number"), ("NOT_A_VERDICT", "unknown-string")],
    ids=lambda value: value[1],
)
def test_l15_repeat_invalid_verdict_preserves_verified_fail(make_ctx, position, invalid_verdict):
    ctx = make_ctx(case_ids=(PLAIN,))
    verdicts = ("PASS", "FAIL") if position == 0 else ("FAIL", "PASS")
    ctx.ft.set(PLAIN, runs=2, verdicts=verdicts, rc=1)
    inst = ctx.inst("B")
    invalid, _label = invalid_verdict

    def mutate(report):
        report["results"][position]["verdict"] = invalid

    result = _suites().run_side(
        ctx.m, ctx.side("B"), inst, run=_mutating_functest_runner(ctx, mutate),
        spawn=ctx.runner.spawn, now=lambda: NOW, probe=fs.RecordingProbe(),
    )

    assert result.status == "FAIL", result.notes
    assert _has_note(result, "func-test result has an invalid verdict")


@pytest.mark.parametrize(
    "invalid_verdict",
    [([], "array"), ({}, "object"), (None, "none"), (7, "number"), ("NOT_A_VERDICT", "unknown-string")],
    ids=lambda value: value[1],
)
def test_l15_repeat_invalid_verdict_without_verified_fail_is_infra(make_ctx, invalid_verdict):
    ctx = make_ctx(case_ids=(PLAIN,))
    inst = ctx.inst("B")
    invalid, _label = invalid_verdict

    def mutate(report):
        report["results"][0]["verdict"] = invalid

    result = _suites().run_side(
        ctx.m, ctx.side("B"), inst, run=_mutating_functest_runner(ctx, mutate),
        spawn=ctx.runner.spawn, now=lambda: NOW, probe=fs.RecordingProbe(),
    )

    assert result.status == "INFRA_ERROR", result.notes
    assert _has_note(result, "func-test result has an invalid verdict")


def test_l15_repeat_verification_exception_preserves_verified_fail(make_ctx, monkeypatch):
    from tools.stage3.suites import l15_functest

    ctx = make_ctx(case_ids=(PLAIN,))
    ctx.ft.set(PLAIN, runs=2, verdicts=("FAIL", "PASS"), rc=1)
    original = l15_functest._result_run_is_verifiable
    calls = 0

    def fail_second(*args, **kwargs):
        nonlocal calls
        calls += 1
        if calls == 2:
            raise RuntimeError("fixture run verification failed")
        return original(*args, **kwargs)

    monkeypatch.setattr(l15_functest, "_result_run_is_verifiable", fail_second)
    _, result = ctx.run("B")

    assert result.status == "FAIL", result.notes
    assert _has_note(result, "func-test result inspection failed: RuntimeError")


def test_l15_repeat_verification_exception_without_verified_fail_is_infra(make_ctx, monkeypatch):
    from tools.stage3.suites import l15_functest

    ctx = make_ctx(case_ids=(PLAIN,))

    def fail_first(*_args, **_kwargs):
        raise RuntimeError("fixture run verification failed")

    monkeypatch.setattr(l15_functest, "_result_run_is_verifiable", fail_first)
    _, result = ctx.run("B")

    assert result.status == "INFRA_ERROR", result.notes
    assert _has_note(result, "func-test result inspection failed: RuntimeError")


@pytest.mark.parametrize("inconsistency", ["duplicate", "extra-run", "missing-run", "manifest-case"])
def test_l15_complete_mapping_infra_preserves_another_verified_fail(make_ctx, inconsistency):
    import shutil

    ctx = make_ctx(case_ids=(PLAIN,))
    ctx.ft.set(PLAIN, runs=2, verdicts=("FAIL", "FAIL"), rc=1)
    inst = ctx.inst("B")

    def mutate(report):
        if inconsistency == "duplicate":
            report["results"][1].update(
                run_index=report["results"][0]["run_index"],
                evidence_dir=report["results"][0]["evidence_dir"],
            )
        elif inconsistency == "extra-run":
            report["results"].pop()
        elif inconsistency == "missing-run":
            shutil.rmtree(inst.report_dir / PLAIN / "bridge" / "1")
        else:
            manifest = inst.report_dir / PLAIN / "bridge" / "1" / "manifest.json"
            value = json.loads(manifest.read_text(encoding="utf-8"))
            value["case_id"] = REBOOT
            manifest.write_text(json.dumps(value) + "\n", encoding="utf-8")

    result = _suites().run_side(
        ctx.m, ctx.side("B"), inst, run=_mutating_functest_runner(ctx, mutate),
        spawn=ctx.runner.spawn, now=lambda: NOW, probe=fs.RecordingProbe(),
    )

    assert result.status == "FAIL", result.notes
    assert _has_note(result, "func-test results do not map one-to-one to bridge runs") or _has_note(
        result, "func-test FAIL evidence is not verifiable",
    )


def test_l15_second_case_overflowing_elapsed_preserves_first_product_fail(make_ctx):
    ctx = make_ctx()
    first, second = sorted(ctx.m.case_ids)
    ctx.ft.set(first, verdict="FAIL", rc=1)
    ctx.ft.set(second, elapsed_s=10**400)

    _, result = ctx.run("B")

    assert result.status == "FAIL", result.notes
    assert _has_note(result, "func-test elapsed time is invalid")


def test_l15_second_case_verdict_exception_preserves_first_product_fail(make_ctx, monkeypatch):
    from tools.stage3.suites import l15_functest

    ctx = make_ctx()
    first, _ = sorted(ctx.m.case_ids)
    ctx.ft.set(first, verdict="FAIL", rc=1)
    original = l15_functest._case_verdict
    calls = 0

    def fail_second(*args, **kwargs):
        nonlocal calls
        calls += 1
        if calls == 2:
            raise RuntimeError("fixture verdict inspection failed")
        return original(*args, **kwargs)

    monkeypatch.setattr(l15_functest, "_case_verdict", fail_second)
    _, result = ctx.run("B")

    assert result.status == "FAIL", result.notes
    assert _has_note(result, "l15 run: RuntimeError")


@pytest.mark.parametrize("stage", ["identity", "release-match-paths"])
def test_l15_late_inspection_exception_preserves_first_product_fail(make_ctx, monkeypatch, stage):
    from tools.stage3.suites import l15_functest

    ctx = make_ctx()
    first, _ = sorted(ctx.m.case_ids)
    ctx.ft.set(first, verdict="FAIL", rc=1)
    target = l15_functest
    name = "_identity_from_reports" if stage == "identity" else "release_match_paths"
    monkeypatch.setattr(
        target, name, lambda *args, **kwargs: (_ for _ in ()).throw(RuntimeError("fixture inspect")),
    )

    _, result = ctx.run("B")

    assert result.status == "FAIL", result.notes
    # 舊值為 `RuntimeError: fixture inspect`；identity 由證據檢查 sink 接住，release_match_paths 在其外由最外層 `l15 run` 接住
    expected = "cannot inspect L1.5 evidence: RuntimeError" if stage == "identity" else "l15 run: RuntimeError"
    assert _has_note(result, expected)


@pytest.mark.parametrize("product_verdict, expected", [("FAIL", "FAIL"), ("PASS", "INFRA_ERROR")])
def test_l15_run_side_outer_exception_preserves_only_product_fail(make_ctx, monkeypatch, product_verdict, expected):
    import tools.stage3.suites as suites

    ctx = make_ctx(case_ids=(PLAIN,))
    ctx.ft.set(PLAIN, verdict=product_verdict, rc=1 if product_verdict == "FAIL" else 0)
    original_read = suites._read_case_rows

    def include_unsupported(m):
        rows = dict(original_read(m))
        rows["unsupported-case"] = {"case_id": "unsupported-case", "suite": "windows-native"}
        return rows

    monkeypatch.setattr(suites, "_read_case_rows", include_unsupported)
    original_unique = suites._unique_notes
    calls = 0

    def fail_once(values):
        nonlocal calls
        calls += 1
        if calls == 1:
            raise RuntimeError("fixture outer merge failed")
        return original_unique(values)

    monkeypatch.setattr(suites, "_unique_notes", fail_once)
    m = dataclasses.replace(ctx.m, case_ids=(PLAIN, "unsupported-case"))
    inst, result = ctx.run("B", m=m)

    assert result.status == expected, result.notes
    assert _has_note(result, "run_side: RuntimeError")
    assert (inst.report_dir / PLAIN / "func-test-report.json").is_file()


@pytest.mark.parametrize("elapsed", [True, "1", 10**400, float("inf"), -1.0],
                         ids=["bool", "nonnumeric", "overflow", "nonfinite", "negative"])
def test_l15_elapsed_validation_rejects_invalid_values(make_ctx, elapsed):
    ctx = make_ctx(case_ids=(PLAIN,))
    ctx.ft.set(PLAIN, elapsed_s=elapsed)

    _, result = ctx.run("A")

    assert result.status == "INFRA_ERROR", result.notes
    assert _has_note(result, "func-test elapsed time is invalid")


@pytest.mark.parametrize("elapsed", [True, "1", 10**400, float("inf"), -1.0],
                         ids=["bool", "nonnumeric", "overflow", "nonfinite", "negative"])
def test_l15_docker_elapsed_validation_rejects_invalid_values(make_ctx, elapsed):
    from tools.stage3.proc import CmdResult

    ctx = make_ctx(case_ids=(PLAIN,), docker=True)

    def invoke(argv, *, env=None, timeout=None, cwd=None, bytes_output=False):
        result = ctx.runner(argv, env=env, timeout=timeout, cwd=cwd, bytes_output=bytes_output)
        if argv[0] == "docker":
            return CmdResult(result.rc, result.stdout, result.stderr, elapsed, result.timed_out)
        return result

    inst = ctx.inst("A")
    result = _suites().run_side(
        ctx.m, ctx.side("A"), inst, run=invoke, spawn=ctx.runner.spawn, now=lambda: NOW,
        probe=fs.RecordingProbe(),
    )

    assert result.status == "INFRA_ERROR", result.notes
    assert _has_note(result, "docker cleanup elapsed time invalid")


@pytest.mark.parametrize(
    "evidence_kind", ["missing-run", "missing-manifest", "other-case", "outside", "leading-zero"]
)
def test_l15_fail_requires_exact_existing_case_run_evidence(make_ctx, evidence_kind):
    ctx = make_ctx(case_ids=(PLAIN,))
    inst = ctx.inst("B")
    report_dir = inst.report_dir
    if evidence_kind == "missing-run":
        evidence_dir = report_dir / PLAIN / "bridge" / "9"
    elif evidence_kind == "missing-manifest":
        evidence_dir = report_dir / PLAIN / "bridge" / "9"
        evidence_dir.mkdir(parents=True, exist_ok=True)
    elif evidence_kind == "other-case":
        evidence_dir = report_dir / REBOOT / "bridge" / "0"
    elif evidence_kind == "outside":
        evidence_dir = ctx.tmp / "outside" / PLAIN / "bridge" / "0"
    else:
        evidence_dir = report_dir / PLAIN / "bridge" / "00"
    if evidence_kind in {"other-case", "outside", "leading-zero"}:
        evidence_dir.mkdir(parents=True, exist_ok=True)
        (evidence_dir / "manifest.json").write_text("{}\n", encoding="utf-8")
    ctx.ft.set(PLAIN, verdict="FAIL", reported_evidence_dir=str(evidence_dir))

    result = _suites().run_side(
        ctx.m, ctx.side("B"), inst, run=ctx.runner, spawn=ctx.runner.spawn, now=lambda: NOW,
        probe=fs.RecordingProbe(),
    )

    assert result.status == "INFRA_ERROR", result.notes
    assert not _has_note(result, "leaked daemon")


@pytest.mark.parametrize("failure_mode", ["runner-exception", "missing-command-result", "invalid-elapsed"])
def test_l15_verified_complete_fail_survives_runner_infra_paths(make_ctx, failure_mode):
    from tools.stage3.proc import CmdResult

    ctx = make_ctx(case_ids=(PLAIN,))
    ctx.ft.set(PLAIN, verdict="FAIL", rc=1)

    def invoke(argv, *, env=None, timeout=None, cwd=None, bytes_output=False):
        ctx.ft(argv, env or {})
        if failure_mode == "runner-exception":
            raise RuntimeError("fixture runner failure")
        if failure_mode == "missing-command-result":
            return None
        return CmdResult(rc=1, stdout="", stderr="", elapsed_s=float("nan"), timed_out=False)

    inst = ctx.inst("B")
    result = _suites().run_side(
        ctx.m, ctx.side("B"), inst, run=invoke, spawn=ctx.runner.spawn, now=lambda: NOW,
        probe=fs.RecordingProbe(),
    )

    assert result.status == "FAIL", result.notes
    assert (inst.report_dir / PLAIN / "func-test-report.json").is_file()
    assert _has_note(result, "func-test launch failed: RuntimeError" if failure_mode == "runner-exception"
                     else "elapsed time is invalid" if failure_mode == "invalid-elapsed"
                     else "returned no command result")


def test_l15_empty_complete_results_are_infra(make_ctx):
    ctx = make_ctx(case_ids=(PLAIN,))
    ctx.ft.set(PLAIN, runs=0)

    _, result = ctx.run("B")

    assert result.status == "INFRA_ERROR"
    assert _has_note(result, "incomplete or contains a different case set")


class _FakeClock:
    def __init__(self, values: list[float] | None = None, initial: float = 0.0) -> None:
        self.values = list(values or ())
        self.value = initial

    def __call__(self) -> float:
        if self.values:
            self.value = self.values.pop(0)
        return self.value


def _with_suite_budget(m: Any, timeout_s: float) -> Any:
    return dataclasses.replace(m, suite=dataclasses.replace(m.suite, timeout_s=timeout_s))


def test_l15_clock_deadline_stops_next_case_after_first_case(make_ctx):
    ctx = make_ctx()
    first, second = sorted(ctx.m.case_ids)
    clock = _FakeClock([0.0, 0.0, 11.0, 11.0])

    _, result = ctx.run("A", m=_with_suite_budget(ctx.m, 10.0), clock=clock)

    assert [_flag(call["argv"], "--case") for call in ctx.runner.functest_calls()] == [first]
    assert result.status == "INFRA_ERROR"
    assert _has_note(result, "suite timeout")
    assert _has_note(result, second)


@pytest.mark.parametrize("verdict, expected", [("PASS", "INFRA_ERROR"), ("FAIL", "FAIL")])
def test_l15_clock_deadline_is_checked_after_post_run_inspection(make_ctx, monkeypatch, verdict, expected):
    from tools.stage3.suites import l15_functest

    ctx = make_ctx(case_ids=(PLAIN,))
    ctx.ft.set(PLAIN, verdict=verdict)
    clock = _FakeClock(initial=0.0)
    inspect = l15_functest._identity_from_reports

    def slow_inspect(*args, **kwargs):
        result = inspect(*args, **kwargs)
        clock.value = 11.0
        return result

    monkeypatch.setattr(l15_functest, "_identity_from_reports", slow_inspect)
    _, result = ctx.run("A", m=_with_suite_budget(ctx.m, 10.0), clock=clock)

    assert result.status == expected
    assert _has_note(result, "suite timeout")


def test_l15_clock_deadline_timeout_is_minimum_and_allows_unexpired_suite(make_ctx):
    ctx = make_ctx()
    clock = _FakeClock([20.0, 24.0, 25.0, 26.0, 26.0])

    _, result = ctx.run("A", m=_with_suite_budget(ctx.m, 10.0), clock=clock)

    calls = ctx.runner.functest_calls()
    assert len(calls) == 2
    assert [call["timeout"] for call in calls] == [6.0, 5.0]
    assert result.status == "PASS", result.notes


def test_l15_run_side_deadline_starts_before_case_table_load(make_ctx, monkeypatch):
    import tools.stage3.suites as suites

    ctx = make_ctx(case_ids=(PLAIN,))
    clock = _FakeClock(initial=0.0)
    original = suites._read_case_rows

    def slow_read(m):
        rows = original(m)
        clock.value = 11.0
        return rows

    monkeypatch.setattr(suites, "_read_case_rows", slow_read)
    _, result = ctx.run("A", m=_with_suite_budget(ctx.m, 10.0), clock=clock)

    assert ctx.runner.functest_calls() == []
    assert result.status == "INFRA_ERROR", result.notes
    assert _has_note(result, "suite timeout")


@pytest.mark.parametrize("verdict, expected", [("PASS", "INFRA_ERROR"), ("FAIL", "FAIL")])
def test_l15_run_side_deadline_is_checked_after_endpoints_write(make_ctx, monkeypatch, verdict, expected):
    import tools.stage3.suites as suites

    ctx = make_ctx(case_ids=(PLAIN,))
    ctx.ft.set(PLAIN, verdict=verdict, rc=1 if verdict == "FAIL" else 0)
    clock = _FakeClock(initial=0.0)
    original_write = suites._write_json

    def write_and_expire(path, value):
        original_write(path, value)
        if path.name == "endpoints.json":
            clock.value = 11.0

    monkeypatch.setattr(suites, "_write_json", write_and_expire)
    _, result = ctx.run("A", m=_with_suite_budget(ctx.m, 10.0), clock=clock)

    assert result.status == expected, result.notes
    assert _has_note(result, "suite timeout")


def test_l15_run_side_deadline_converts_final_clock_exception_to_infra(make_ctx, monkeypatch):
    import tools.stage3.suites as suites

    ctx = make_ctx(case_ids=(PLAIN,))
    clock = _FakeClock(initial=0.0)
    endpoints_written = False
    original_write = suites._write_json

    def write_then_arm(path, value):
        nonlocal endpoints_written
        original_write(path, value)
        if path.name == "endpoints.json":
            endpoints_written = True

    def failing_clock():
        if endpoints_written:
            raise RuntimeError("fixture clock failure")
        return clock()

    monkeypatch.setattr(suites, "_write_json", write_then_arm)
    _, result = ctx.run("A", m=_with_suite_budget(ctx.m, 10.0), clock=failing_clock)

    assert result.status == "INFRA_ERROR", result.notes
    assert _has_note(result, "suite timeout clock is invalid")


def test_l15_adapter_direct_call_without_started_at_keeps_clock_fallback(make_ctx):
    from tools.stage3.suites import l15_functest

    ctx = make_ctx(case_ids=(PLAIN,))
    inst = ctx.inst("A")
    result = l15_functest.run(
        ctx.m, ctx.side("A"), inst, run=ctx.runner, spawn=ctx.runner.spawn, now=lambda: NOW,
        probe=fs.RecordingProbe(), case_ids=(PLAIN,), clock=lambda: 1.0,
    )

    assert result.status == "PASS", result.notes


def test_l15_adapter_rejects_invalid_started_at_without_calling_runner(make_ctx):
    from tools.stage3.suites import l15_functest

    ctx = make_ctx(case_ids=(PLAIN,))
    inst = ctx.inst("A")
    result = l15_functest.run(
        ctx.m, ctx.side("A"), inst, run=ctx.runner, spawn=ctx.runner.spawn, now=lambda: NOW,
        probe=fs.RecordingProbe(), case_ids=(PLAIN,), started_at=float("nan"), clock=lambda: 2.0,
    )

    assert result.status == "INFRA_ERROR", result.notes
    assert _has_note(result, "suite timeout clock is invalid")
    assert ctx.runner.functest_calls() == []


def test_l15_root_report_preserved_per_case(make_ctx):
    ctx = make_ctx()
    inst, result = ctx.run("A")
    assert result.status == "PASS", result.notes
    assert not (inst.report_dir / "func-test-report.json").exists()
    for case_id in ctx.m.case_ids:
        report = json.loads((inst.report_dir / case_id / "func-test-report.json").read_text(encoding="utf-8"))
        assert {row["case_id"] for row in report["results"]} == {case_id}
    assert set(load_case_runs(inst.report_dir)) == set(ctx.m.case_ids)


# ---------------------------------------------------------------- 逐案判定


VERDICT_CASES = [
    pytest.param({"verdict": "PASS", "rc": 0}, "PASS", None, id="pass-rc0"),
    # rc=1 但報告全 PASS：程序與報告不一致，fail closed（plan 表 test_l15_rc_does_not_create_product_failure）
    pytest.param({"verdict": "PASS", "rc": 1}, "INFRA_ERROR", None, id="pass-rc1"),
    pytest.param({"verdict": "FAIL", "rc": 0}, "FAIL", None, id="fail-rc0"),
    pytest.param({"verdict": "FAIL", "rc": 1}, "FAIL", None, id="fail-rc1"),
    pytest.param({"verdict": "SKIP", "rc": 1}, "INFRA_ERROR", f"required case skipped: {PLAIN}", id="skip"),
    pytest.param({"verdict": "INSUFFICIENT_EVIDENCE", "rc": 1}, "INFRA_ERROR", None, id="insufficient"),
    pytest.param({"verdict": "PASS", "rc": 0, "write_report": False}, "INFRA_ERROR", None, id="report-missing"),
    pytest.param({"verdict": "PASS", "rc": 0, "complete": False}, "INFRA_ERROR", None, id="report-incomplete"),
    pytest.param({"verdict": "PASS", "rc": 0, "report_case_ids": (PLAIN, "co-02-other")}, "INFRA_ERROR", None,
                 id="report-other-case"),
    pytest.param({"verdict": "PASS", "rc": 3}, "INFRA_ERROR", None, id="rc3"),
    pytest.param({"verdict": "PASS", "timed_out": True}, "INFRA_ERROR", None, id="timeout"),
]


@pytest.mark.parametrize("behavior, expected, note", VERDICT_CASES)
def test_l15_verdict_from_report_not_rc(make_ctx, behavior, expected, note):
    ctx = make_ctx(case_ids=(PLAIN,))
    ctx.ft.set(PLAIN, **behavior)
    _, result = ctx.run("B")
    assert result.status == expected, result.notes
    if note is not None:
        assert _has_note(result, note)
    if expected == "INFRA_ERROR":
        assert _has_note(result, PLAIN)


def test_l15_verdict_from_report_not_rc_product_fail_survives_other_infra(make_ctx):
    ctx = make_ctx()
    ctx.ft.set(PLAIN, verdict="FAIL", rc=1)
    ctx.ft.set(REBOOT, write_report=False, rc=0)
    _, result = ctx.run("B")
    assert result.status == "FAIL"
    assert _has_note(result, REBOOT)


def test_l15_rc_does_not_create_product_failure(tmp_path: Path):
    # rc=1＋完整逐案 PASS → INFRA_ERROR，沒有任何產品失敗來源
    env = _ab_env(tmp_path, "rc1", b_functest_rc=1)
    b_inst, b = _env_run(env, "B")
    assert b.status == "INFRA_ERROR"
    assert env.failure_sources("B", 1) == []
    assert all(json.loads((b_inst.report_dir / m["case_id"] / "bridge" / "0" / "comparison.json")
                          .read_text(encoding="utf-8"))["verdict"] == "PASS" for m in _manifests(b_inst.report_dir))

    # rc=1＋缺報告 → INFRA_ERROR，沒有任何產品失敗來源
    missing = _ab_env(tmp_path, "missing", b_functest_rc=1)
    missing.functest.set(PLAIN, side="B", write_report=False)
    _, b = _env_run(missing, "B")
    assert b.status == "INFRA_ERROR"
    assert missing.failure_sources("B", 1) == []

    # 明示 b_product_fail_rounds 才產生可歸屬 B 的逐案 FAIL；rc=0／1 都保全
    for rc in (0, 1):
        fail = _ab_env(tmp_path, f"fail{rc}", b_functest_rc=rc, b_product_fail_rounds=(1,))
        _, a = _env_run(fail, "A")
        b_inst, b = _env_run(fail, "B")
        assert a.status == "PASS", a.notes
        assert b.status == "FAIL", b.notes
        sources = fail.failure_sources("B", 1)
        assert sources and all(source["case"] == fail.product_fail_case for source in sources)
        for source in sources:
            raw = json.loads((b_inst.report_dir / source["source_ref"]).read_text(encoding="utf-8"))
            assert raw["verdict"] == "FAIL"
            assert source["reason"] in raw["reasons"]
        assert fail.failure_sources("A", 1) == []


# ---------------------------------------------------------------- 身分


def test_l15_identity_mismatch_detected(tmp_path: Path):
    python_default = _ab_env(tmp_path, "pydefault", functest_identity="python_default")
    _, b = _env_run(python_default, "B")
    violations = _suites().verify_run_identity(python_default.m, python_default.side("B"), b,
                                               expected_trees=python_default.expected_trees("B"))
    assert f"daemon implementation mismatch: {PLAIN}" in violations

    ok = _ab_env(tmp_path, "perenv")
    for label in ("A", "B"):
        _, result = _env_run(ok, label)
        assert result.status == "PASS", result.notes
        assert _suites().verify_run_identity(ok.m, ok.side(label), result,
                                             expected_trees=ok.expected_trees(label)) == []


@pytest.mark.parametrize("value", [None, "f" * 64], ids=["missing", "different"])
def test_l15_release_manifest_required(make_ctx, value):
    ctx = make_ctx()
    ctx.ft.set(PLAIN, side="B", release_manifest_sha256=value)
    _, result = ctx.run("B")
    assert "release manifest mismatch" in ctx.verify("B", result)


# ---------------------------------------------------------------- bridge 收尾、DUT 世代、leaked daemon


@pytest.mark.parametrize(
    "behavior",
    [{"closed_cleanly": False}, {"bridge_failure": "fixture bridge failure"}],
    ids=["not-closed-cleanly", "bridge-failure"],
)
def test_l15_unclean_bridge_is_infra(make_ctx, behavior):
    ctx = make_ctx()
    ctx.ft.set(PLAIN, **behavior)
    _, result = ctx.run("A")
    assert result.status == "INFRA_ERROR"
    assert _has_note(result, PLAIN)


@pytest.mark.parametrize(
    "case_id, generations, expected",
    [
        (PLAIN, (1,), "PASS"),
        (PLAIN, (1, 2), "INFRA_ERROR"),
        (PLAIN, (2,), "INFRA_ERROR"),
        (REBOOT, (1, 2), "PASS"),
        (REBOOT, (1, 1, 2, 2), "PASS"),
        (REBOOT, (1, 2, 3), "INFRA_ERROR"),
        (REBOOT, (2,), "INFRA_ERROR"),
    ],
    ids=["plain-1", "plain-reused", "plain-starts-2", "reboot-1-2", "reboot-repeated", "reboot-3", "reboot-starts-2"],
)
def test_l15_reused_dut_is_infra(make_ctx, case_id, generations, expected):
    ctx = make_ctx(case_ids=(case_id,))
    ctx.ft.set(case_id, generations=generations)
    _, result = ctx.run("A")
    assert result.status == expected, result.notes
    if expected == "INFRA_ERROR":
        assert _has_note(result, case_id)


def test_l15_leaked_daemon_is_infra(make_ctx):
    ctx = make_ctx()
    side = ctx.side("B")
    probe = fs.RecordingProbe(by_exe={str(side.daemon_exe): [(91,)]})
    _, result = ctx.run("B", probe=probe)
    assert result.status == "INFRA_ERROR"
    assert _has_note(result, "leaked daemon")
    assert not _has_note(result, "leaked daemon unknown")
    assert probe.match_paths and probe.match_paths[0][0] == str(side.daemon_exe)
    assert probe.match_paths[0] == tuple(_suites().release_match_paths(ctx.m, side))

    unknown = fs.RecordingProbe(by_exe={str(ctx.side("A").daemon_exe): [None]})
    _, result = ctx.run("A", probe=unknown)
    assert result.status == "INFRA_ERROR"
    assert _has_note(result, "leaked daemon unknown")


def test_l15_leaked_daemon_scan_uses_not_before(make_ctx):
    """2026-12-01 裁決「5B-1 開工時的兩項」第 3 項：not_before 原樣交給 probe，被排除的程序逐筆記入 notes。"""
    from tools.stage3 import release_check

    ctx = make_ctx()
    side = ctx.side("A")
    excluded = (
        release_check.ExcludedProcess(501, "gpg-agent", 7000),
        release_check.ExcludedProcess(502, "(sd-pam)", 6000),
    )
    probe = fs.RecordingProbe(scan={str(side.daemon_exe): [release_check.ExeScan(pids=(), excluded=excluded)]})
    _, result = ctx.run("A", probe=probe, not_before=12345)
    assert result.status == "PASS", result.notes
    assert probe.scan_not_before == [12345]
    assert probe.match_paths == [tuple(_suites().release_match_paths(ctx.m, side))]
    assert _has_note(result, "leaked daemon scan excluded: pid=501 comm=gpg-agent starttime=7000")
    assert _has_note(result, "leaked daemon scan excluded: pid=502 comm=(sd-pam) starttime=6000")
    assert not _has_note(result, "leaked daemon unknown")

    plain = fs.RecordingProbe()
    _, result = ctx.run("B", probe=plain)
    assert result.status == "PASS", result.notes
    assert plain.scan_not_before == [None]
    assert not _has_note(result, "leaked daemon scan excluded")


def test_l15_leaked_daemon_scan_passes_image_check_and_records_uid_evidence(make_ctx, monkeypatch: pytest.MonkeyPatch):
    """2026-12-23 裁決：收尾掃描先對比對路徑做映像檢查，把結果交給 probe；setuid 排除項的四個 UID 與理由記入 notes。"""
    ctx = make_ctx()
    side = ctx.side("A")
    seen: list[tuple[str, ...]] = []

    def verified(paths: Any) -> bool:
        seen.append(tuple(paths))
        return True

    monkeypatch.setattr(release_check, "launch_images_verified", verified)
    excluded = (
        release_check.ExcludedProcess(
            501, "sudo", 13000, uids=(1000, 0, 0, 0), reason=release_check.EXCLUDE_UID_SWITCHED,
        ),
    )
    probe = fs.RecordingProbe(scan={str(side.daemon_exe): [release_check.ExeScan(pids=(), excluded=excluded)]})
    _, result = ctx.run("A", probe=probe, not_before=12345)
    assert result.status == "PASS", result.notes
    assert seen == [tuple(_suites().release_match_paths(ctx.m, side))]
    assert probe.scan_image_checked == [True]
    assert _has_note(
        result,
        "leaked daemon scan excluded: pid=501 comm=sudo starttime=13000 "
        "uids=1000,0,0,0 reason=uid_switched_image_verified",
    )
    assert not _has_note(result, "leaked daemon unknown")


def test_l15_leaked_daemon_scan_without_image_check_does_not_accept_uid_exclusion(
    make_ctx, monkeypatch: pytest.MonkeyPatch
):
    """映像檢查沒有確認時，收尾掃描傳 False，probe 回報的 setuid 排除項也不被接受（R2）。"""
    ctx = make_ctx()
    side = ctx.side("A")
    monkeypatch.setattr(release_check, "launch_images_verified", lambda paths: False)
    excluded = (
        release_check.ExcludedProcess(
            501, "sudo", 13000, uids=(1000, 0, 0, 0), reason=release_check.EXCLUDE_UID_SWITCHED,
        ),
    )
    probe = fs.RecordingProbe(scan={str(side.daemon_exe): [release_check.ExeScan(pids=(), excluded=excluded)]})
    _, result = ctx.run("A", probe=probe, not_before=12345)
    assert result.status == "INFRA_ERROR"
    assert set(probe.scan_image_checked) == {False}
    assert _has_note(result, "leaked daemon unknown")
    assert not _has_note(result, "leaked daemon scan excluded")


def test_l15_leaked_daemon_is_infra_release_match_paths(make_ctx):
    ctx = make_ctx()
    suites = _suites()
    for side in ctx.m.sides:
        paths = suites.release_match_paths(ctx.m, side)
        assert isinstance(paths, tuple)
        assert paths[0] == str(side.daemon_exe)
        assert os.path.realpath(paths[1]) == os.path.realpath(side.cli_exe)
        rest = {os.path.realpath(path) for path in paths[2:]}
        if side.label == "A":
            # Python bundle：daemon.entry 為 [py/bin/python3, -I, -B, py/serialwrapd.py]；直譯器與腳本都要比對
            assert rest == {os.path.realpath(side.bundle_dir / "py" / "serialwrapd.py"),
                            os.path.realpath(side.bundle_dir / "py" / "bin" / "python3")}
        else:
            assert rest == set()
        assert len(paths) == len(set(paths))


# ---------------------------------------------------------------- endpoints.json


def _endpoints(inst: Any) -> dict[str, Any]:
    return json.loads((inst.report_dir / "endpoints.json").read_text(encoding="utf-8"))


def _socket_values(report_dir: Path) -> set[str]:
    values: set[str] = set()
    for paths in load_case_runs(report_dir).values():
        for path in paths:
            for line in (path / "cli.ndjson").read_text(encoding="utf-8").splitlines():
                argv = json.loads(line)["argv"]
                value = _flag(argv, "--socket")
                if value:
                    values.add(value)
    return values


def test_l15_writes_endpoints_json(make_ctx):
    ctx = make_ctx()
    side = ctx.side("A")
    inst, result = ctx.run("A")
    assert result.status == "PASS", result.notes
    doc = _endpoints(inst)
    assert doc["endpoints"] == [] and doc["device_paths"] == [] and doc["lock_paths"] == []
    sockets = _socket_values(inst.report_dir)
    assert sockets and sockets <= set(doc["ephemeral"]["endpoints"])
    snapshot = release_check.snapshot_from_endpoints(
        inst.report_dir / "endpoints.json", ctx.m.release, match_paths=_suites().release_match_paths(ctx.m, side),
    )
    assert snapshot.evidence_gaps == ()
    assert snapshot.endpoints == tuple(ctx.m.release.endpoints)


def test_l15_writes_endpoints_json_on_infra_and_exceptions(make_ctx):
    ctx = make_ctx()
    ctx.ft.set(PLAIN, side="A", write_report=False)
    inst, result = ctx.run("A")
    assert result.status == "INFRA_ERROR"
    assert set(_endpoints(inst)) >= {"endpoints", "device_paths", "lock_paths", "ephemeral"}

    ctx.runner.raise_on("functest:", RuntimeError("fixture boom"))
    inst, result = ctx.run("B")
    assert result.status == "INFRA_ERROR"
    assert _has_note(result, "RuntimeError")
    assert (inst.report_dir / "endpoints.json").is_file()

    ctx.runner = fs.SuitesRunner(ctx.ft)
    ctx.runner.raise_on("functest:", KeyboardInterrupt())
    inst = ctx.inst("A", round=2)
    with pytest.raises(KeyboardInterrupt):
        _suites().run_side(ctx.m, ctx.side("A"), inst, run=ctx.runner, spawn=ctx.runner.spawn, now=lambda: NOW,
                           probe=fs.RecordingProbe())
    assert (inst.report_dir / "endpoints.json").is_file()


def test_l15_writes_endpoints_json_drops_invalid_paths(make_ctx):
    ctx = make_ctx(case_ids=(PLAIN,))
    valid = "/tmp/sw-ft-valid/serialwrapd.sock"
    ctx.ft.set(PLAIN, sockets=(valid, "relative/serialwrapd.sock", "~/serialwrapd.sock"))
    inst, _ = ctx.run("A")
    doc = _endpoints(inst)
    every = [*doc["endpoints"], *doc["device_paths"], *doc["lock_paths"],
             *doc["ephemeral"]["endpoints"], *doc["ephemeral"]["device_paths"], *doc["ephemeral"]["lock_paths"]]
    assert valid in doc["ephemeral"]["endpoints"]
    assert "relative/serialwrapd.sock" not in every
    assert "~/serialwrapd.sock" not in every


# ---------------------------------------------------------------- docker（D1）


def test_l15_docker_image_id_and_leftover(make_ctx):
    ctx = make_ctx(docker=True)
    inst, result = ctx.run("B")
    assert result.status == "PASS", result.notes
    functest_index = [i for i, call in enumerate(ctx.runner.calls) if call["kind"] == "functest"]
    docker_index = [i for i, call in enumerate(ctx.runner.calls) if call["kind"] == "docker"]
    assert functest_index and docker_index
    assert min(docker_index) > max(functest_index)
    for call in _calls(ctx, "B"):
        assert _flag(call["argv"], "--dut-mode") == "docker"
        assert _flag(call["argv"], "--dut-image") == ctx.m.dut.image_digest
    run_ids = {manifest["run_id"] for manifest in _manifests(inst.report_dir)}
    docker_argv = [" ".join(ctx.runner.calls[i]["argv"]) for i in docker_index]
    for run_id in run_ids:
        assert any(run_id in text for text in docker_argv), (run_id, docker_argv)
    for i in docker_index:
        argv = ctx.runner.calls[i]["argv"]
        assert "ps" in argv and ("-a" in argv or "--all" in argv)


@pytest.mark.parametrize(
    "setup",
    ["image-id-mismatch", "leftover-container", "docker-query-failed"],
)
def test_l15_docker_image_id_and_leftover_failures(make_ctx, setup):
    ctx = make_ctx(docker=True)
    if setup == "image-id-mismatch":
        ctx.ft.set(PLAIN, image_id="sha256:" + "0" * 64)
    elif setup == "leftover-container":
        ctx.ft.set(PLAIN, leave_container=True)
    else:
        ctx.runner.docker_rc = 1
    _, result = ctx.run("B")
    assert result.status == "INFRA_ERROR", result.notes


# ---------------------------------------------------------------- R3-01 context


def test_l15_run_context_verified(make_ctx):
    ctx = make_ctx()
    _, result = ctx.run("B")
    violations = ctx.verify("B", result)
    assert "run context missing" not in violations and "run context mismatch" not in violations

    doc = dict(ctx.m.candidate_context_doc)
    cases = [
        (None, "run context missing"),
        ({"sha256": "0" * 64, "context": doc}, "run context mismatch"),
        ({"sha256": ctx.m.candidate_context.sha256, "context": {**doc, "run_id": "other-run-id"}},
         "run context mismatch"),
    ]
    for round_, (value, expected) in enumerate(cases, start=2):
        ctx.ft.set(PLAIN, side="B", round=round_, stage3_context=value)
        _, result = ctx.run("B", round=round_)
        assert expected in ctx.verify("B", result), (value, result.identity)


def test_l15_run_context_verified_unavailable_context(make_ctx):
    ctx = make_ctx()
    no_context = dataclasses.replace(ctx.m, candidate_context=None, candidate_context_doc=None,
                                     candidate_context_loaded_sha256=None)
    inst, result = ctx.run("A", m=no_context)
    assert result.status == "INFRA_ERROR"
    assert _has_note(result, "run context unavailable")
    assert ctx.runner.functest_calls() == []
    assert (inst.report_dir / "endpoints.json").is_file()


# ---------------------------------------------------------------- 分派與簽章


def test_run_side_unsupported_runner_fails_closed(make_ctx):
    # 5B-2 起 contract-blackbox 已支援；改以 Windows 出口的 windows-native 案作為「尚未支援」的範例（5B-4）。
    lock = json.loads((REPO_ROOT / "tests" / "acceptance" / "stage3_required_cases.lock.json").read_text(encoding="utf-8"))
    exit_ids = lock["exits"]["S3-L15-RELEASE-AB-WINDOWS"]["windows"]["case_ids"]
    unsupported = fs.cases_with_suite(REPO_ROOT, "windows-native", within=exit_ids)[0]
    ctx = make_ctx(case_ids=tuple(sorted((PLAIN, unsupported))))
    inst, result = ctx.run("A")
    assert result.status == "INFRA_ERROR"
    assert _has_note(result, "unsupported runner: windows-native")
    assert [_flag(call["argv"], "--case") for call in ctx.runner.functest_calls()] == [PLAIN]
    assert (inst.report_dir / PLAIN / "func-test-report.json").is_file()
    assert (inst.report_dir / "endpoints.json").is_file()


def test_run_side_requires_probe(make_ctx, monkeypatch):
    suites = _suites()
    parameter = inspect.signature(suites.run_side).parameters["probe"]
    assert parameter.kind is inspect.Parameter.KEYWORD_ONLY
    assert parameter.default is inspect.Parameter.empty
    ctx = make_ctx(case_ids=(PLAIN,))
    with pytest.raises(TypeError):
        suites.run_side(ctx.m, ctx.side("A"), ctx.inst("A"), run=ctx.runner, spawn=ctx.runner.spawn, now=lambda: NOW)

    monkeypatch.setattr(release_check, "default_probe", lambda: pytest.fail("default_probe must not be used"))
    _, result = ctx.run("A", round=2)
    assert result.status == "PASS", result.notes
    package = REPO_ROOT / "tools" / "stage3" / "suites"
    for path in sorted(package.glob("*.py")):
        tree = ast.parse(path.read_text(encoding="utf-8"))
        names = {node.id for node in ast.walk(tree) if isinstance(node, ast.Name)}
        names |= {node.attr for node in ast.walk(tree) if isinstance(node, ast.Attribute)}
        assert "default_probe" not in names, path.name


# ---------------------------------------------------------------- R5-F4 部署內容（L1.5 部分）


def test_suite_deployed_tree_sideload_detected(make_ctx):
    ctx = make_ctx()
    side = ctx.side("B")
    _, clean = ctx.run("B")
    assert ctx.verify("B", clean) == []

    install = fs.sideloaded_install(side, ctx.tmp / "versions" / "v")
    for case_id in ctx.m.case_ids:
        ctx.ft.set(case_id, side="B", round=2, deployed=install)
    _, result = ctx.run("B", round=2)
    assert ctx.verify("B", result) == ["deployed tree mismatch"]


def _patch_start_error(value: dict[str, Any]) -> None:
    value["start"]["error"] = "unresolved"


def _patch_end_none(value: dict[str, Any]) -> None:
    value["end"] = None


def _patch_start_tree(value: dict[str, Any]) -> None:
    value["start"]["bundle_tree_sha256"] = "0" * 64


@pytest.mark.parametrize(
    "behavior, expected",
    [
        ({"deployed": None}, "deployed content unmeasured"),
        ({"deployed_patch": _patch_start_error}, "deployed content unmeasured"),
        ({"deployed_patch": _patch_end_none}, "deployed content unmeasured"),
        ({"deployed_patch": _patch_start_tree}, "deployed content changed during suite"),
    ],
    ids=["missing", "start-error", "end-none", "start-end-differ"],
)
def test_suite_deployed_content_missing_or_unstable(make_ctx, behavior, expected):
    ctx = make_ctx()
    ctx.ft.set(PLAIN, side="B", **behavior)
    _, result = ctx.run("B")
    assert expected in ctx.verify("B", result)


def test_suite_deployed_content_missing_or_unstable_between_runs(make_ctx):
    ctx = make_ctx()
    install = fs.sideloaded_install(ctx.side("B"), ctx.tmp / "versions" / "v")
    ctx.ft.set(REBOOT, side="B", deployed=install)
    _, result = ctx.run("B")
    assert "deployed content changed during suite" in ctx.verify("B", result)
    with pytest.raises(TypeError):
        _suites().verify_run_identity(ctx.m, ctx.side("B"), result)


# ---------------------------------------------------------------- T7B 觀測資料契約（bridge 部分）


def test_adapter_reports_follow_t7b_observation_contract(tmp_path: Path):
    def diff(env: fs.AbEnv) -> dict[str, Any]:
        a_inst, _ = _env_run(env, "A")
        b_inst, _ = _env_run(env, "B")
        return diff_l15(a_inst.report_dir, b_inst.report_dir, registered={}, case_changes={},
                        required_case_ids=set(env.m.case_ids), rules_path=RULES_PATH)

    same = diff(_ab_env(tmp_path, "same"))
    assert same["ok"] is True, same["integrity_problems"]

    fail_env = _ab_env(tmp_path, "fail", b_product_fail_rounds=(1,))
    failed = diff(fail_env)
    assert [item["case"] for item in failed["product_failures"]] == [fail_env.product_fail_case]
    b_dir = fail_env.instance("B").report_dir
    for item in failed["product_failures"]:
        assert (b_dir / item["source_ref"].split("#", 1)[0]).is_file()

    missing = _ab_env(tmp_path, "missing")
    missing.functest.set(PLAIN, side="B", missing=("cli.ndjson",))
    result = diff(missing)
    assert result["integrity"]["b"] is False

    wrong = _ab_env(tmp_path, "wrong")
    wrong.functest.set(PLAIN, side="B", artifact_overrides={"cli": {"sha256": "0" * 64}})
    result = diff(wrong)
    assert result["integrity"]["b"] is False


# ---------------------------------------------------------------- Stage 3 D-PR1：處置在選案之前生效（機制設計 r4 DP-10、§3 T-15）
#
# adapter 依凍結在 ``m.tools`` 的處置檔（``contracts/stage3_case_disposition.yaml``，單檔項目）呼叫
# ``execution_plan``：不交給引擎的（側, 案）不呼叫引擎、不選 pytest 節點或 func-test 情境、不起任何子行程，
# 改寫 v2 NA 紀錄。spy 為替身 runner 的全部子行程紀錄與引擎替身的呼叫紀錄。

import fakes_disposition as fd

_DPR1_SCENARIOS = {
    "na_a_a_side": (fd.NA_A, {"a"}),
    "na_both_both": (fd.NA_BOTH, {"a", "b"}),
    "external_both": (fd.EXTERNAL, {"a", "b"}),
}


def _dpr1_adapter_env(tmp_path: Path, runner_kind: str, code: str) -> dict[str, Any]:
    """假 repo＋manifest（目標案＋一個 FULL 控制案），處置檔寫進假 repo 並以單檔項目凍結進 ``m.tools``。"""
    repo = tmp_path / "repo"
    if runner_kind == "blackbox":
        import fakes_suites_blackbox as fb

        target, control = fb.PLAIN_BB, fb.SECOND_BB
        _, m = fb.blackbox_manifest(repo, case_ids=[target, control])
        runner, engine, _functest = fb.combined_runner(repo)
        engine_runner = "contract-blackbox"
        tokens = {target, fb.source_ref_of(target, repo)}
    else:
        target, control = fs.PLAIN_CASE, fs.REBOOT_CASE
        _, m = fs.l15_manifest(repo, case_ids=[target, control])
        engine = fs.FunctestFake(repo)
        runner = fs.SuitesRunner(engine)
        engine_runner = "bridge"
        tokens = {target}
    lock = json.loads((repo / "tests" / "acceptance" / "stage3_required_cases.lock.json").read_text(encoding="utf-8"))
    fields = fd.FIELDS_BY_CODE[code]()
    rows = fd.replace_row(fd.rows_for(lock), fd.LINUX_L15, "linux", target, **fields)
    data = fd.write(repo / fd.CONTRACT_REL, fd.document(rows))
    m = dataclasses.replace(m, tools=(*m.tools, ab_manifest.FrozenFile(path=fd.CONTRACT_REL, sha256=fd.sha256(data))))
    assert m.exit_item_id == fd.LINUX_L15 and set(m.case_ids) == {target, control}
    return {"m": m, "runner": runner, "engine": engine, "target": target, "control": control,
            "engine_runner": engine_runner, "tokens": tokens, "sha256": fd.sha256(data)}


def _dpr1_mentions(call: dict[str, Any], tokens: set[str]) -> bool:
    text = json.dumps({"argv": call.get("argv"), "env": call.get("env")}, ensure_ascii=False, default=str)
    return any(token in text for token in tokens)


@pytest.mark.parametrize("scenario", list(_DPR1_SCENARIOS))
@pytest.mark.parametrize("runner_kind", ["blackbox", "bridge"])
def test_adapter_skips_engine_per_disposition(tmp_path, runner_kind, scenario):
    """T-15（DP-10）：處置規定不跑的（側, 案）引擎呼叫 0 次、不選節點或情境、不起子行程（不啟動 daemon），
    各寫一筆 v2 NA 紀錄（run 目錄只有該檔）；NA_A 的 B 側照常交給引擎；FULL 控制案兩側各呼叫一次。

    L1.5 adapter 沒有能力 preflight，「preflight 能力需求不含 NA 案」在本層無從觀測（屬 L2／L3，D-PR1b）。
    """
    code, na_sides = _DPR1_SCENARIOS[scenario]
    env = _dpr1_adapter_env(tmp_path, runner_kind, code)
    m, runner, engine = env["m"], env["runner"], env["engine"]
    target, control = env["target"], env["control"]
    suites = _suites()
    for side in m.sides:
        inst = fs.make_instance(m, side, round=1, base_dir=tmp_path / "out")
        result = suites.run_side(m, side, inst, run=runner, spawn=runner.spawn, now=lambda: NOW,
                                 probe=fs.RecordingProbe())
        key = "a" if side.role == "baseline" else "b"
        assert result.status == "PASS", (key, result.notes)
        invoked = [item["case"] for item in engine.invocations if item["side"] == side.label]
        assert invoked.count(control) == 1, (key, invoked)
        mentions = [call for call in runner.calls
                    if (call.get("side") or (call.get("env") or {}).get("SW_STAGE3_SIDE")) == side.label
                    and _dpr1_mentions(call, env["tokens"])]
        record_dir = inst.report_dir / target / env["engine_runner"] / "1"
        if key in na_sides:
            assert target not in invoked, (key, invoked)
            assert mentions == [], (key, mentions)
            assert sorted(path.name for path in (inst.report_dir / target).iterdir()) == [env["engine_runner"]]
            assert sorted(path.name for path in record_dir.parent.iterdir()) == ["1"]
            assert sorted(path.name for path in record_dir.iterdir()) == ["runner-observation.json"]
            assert json.loads((record_dir / "runner-observation.json").read_text(encoding="utf-8")) == fd.na_record_v2(
                target, runner=env["engine_runner"], disposition=code, disposition_sha256=env["sha256"])
        else:
            assert invoked.count(target) == 1, (key, invoked)
            record = json.loads((record_dir / "runner-observation.json").read_text(encoding="utf-8")) if (
                record_dir / "runner-observation.json").is_file() else {}
            assert record.get("verdict") != fd.NA_VERDICT, (key, record)


# ---------------------------------------------------------------- Stage 3 D-PR2b（機制設計 r5 §2.② BR-R1、BR-A1）


def test_l15_functest_writes_release_manifest_per_run(make_ctx):
    """T-27（BR-R1）：adapter 跑完後，每個 run 目錄都有本側凍結 release manifest 的原位元組副本。"""
    ctx = make_ctx(case_ids=(PLAIN, REBOOT))
    ctx.ft.set(PLAIN, runs=2)
    for label in ("A", "B"):
        inst, result = ctx.run(label)
        assert result.status == "PASS", result.notes
        frozen = (Path(ctx.side(label).bundle_dir) / "release-manifest.json").read_bytes()
        runs = {(case, path.name): path for case, paths in load_case_runs(inst.report_dir).items() for path in paths}
        assert set(runs) == {(PLAIN, "0"), (PLAIN, "1"), (REBOOT, "0")}
        missing = [key for key, path in runs.items() if not (path / "release-manifest.json").is_file()]
        assert missing == [], f"{label} 側的 run 沒有 release manifest 副本"
        assert {key for key, path in runs.items() if (path / "release-manifest.json").read_bytes() != frozen} == set()


def test_functest_verifiable_rule_shared(make_ctx, tmp_path):
    """T-32（BR-A1）：同一份 FAIL 報告，adapter 與比較器的「可核對」判定一致，而且用的是同一個函式。

    反例四種（case_id、mode、run_index、evidence_dir 各錯一項）加上一個可核對的正例；正例是必要的，
    否則「兩邊一律不接受」也會被當成一致。
    """
    import fakes_bridge_compare as fb
    from tools.stage3.proc import CmdResult

    shared = fb.functest_evidence_module()
    ctx = make_ctx(case_ids=(PLAIN,))
    pack_b = fb.load_pack(Path(ctx.side("B").bundle_dir), "b")
    pack_a = fb.make_pack(tmp_path / "pack-a", "a", cli_bytes=pack_b.path(fb.CLI_REL).read_bytes())
    rows = [fb.row("s000-cli", ["session", "list"], {"ok": True, "sessions": []})]
    a_dir = tmp_path / "report-a"
    fb.write_case(a_dir, PLAIN, pack_a, rows)
    other_run = fb.write_case(tmp_path / "elsewhere", PLAIN, pack_b, rows, verdict="FAIL", comparison=None)

    wrong = {
        "verifiable": {},
        "case_id": {"case_id": REBOOT},
        "mode": {"mode": "pty"},
        "run_index": {"run_index": 1},
        "evidence_dir": {"evidence_dir": str(other_run.resolve())},
    }
    adapter: dict[str, bool] = {}
    comparator: dict[str, bool] = {}
    used: dict[str, set[str]] = {"adapter": set(), "comparator": set()}
    for index, (name, change) in enumerate(wrong.items(), start=1):
        inst = ctx.inst("B", index)

        def functest(argv, *, env=None, timeout=None, cwd=None, bytes_output=False, change=change):
            """替代 func-test 子行程：在 adapter 指定的報告目錄寫出一個 FAIL、沒有比較檔的 run。"""
            run_dir = fb.write_case(Path(_flag(argv, "--report-dir")), PLAIN, pack_b, rows, verdict="FAIL",
                                    comparison=None, result=change, root_report=True)
            (run_dir / fb.MANIFEST_NAME).unlink()  # func-test 不寫副本，由 adapter 在 run 結束後寫（BR-R1）
            return CmdResult(rc=1, stdout="", stderr="", timed_out=False, elapsed_s=0.0)

        with fb.recorded_calls(shared) as seen:
            result = _suites().run_side(
                ctx.m, ctx.side("B"), inst, run=functest, spawn=ctx.runner.spawn, now=lambda: NOW,
                probe=fs.RecordingProbe(),
            )
        used["adapter"] |= seen
        assert result.status in {"FAIL", "INFRA_ERROR"}, result.notes
        adapter[name] = result.status == "FAIL"
        with fb.recorded_calls(shared) as seen:
            diff = diff_l15(a_dir, inst.report_dir, registered={}, case_changes={}, required_case_ids={PLAIN},
                            rules_path=RULES_PATH)
        used["comparator"] |= seen
        comparator[name] = [(row["side"], row["case"]) for row in diff["product_failures"]] == [("b", PLAIN)]

    expected = {name: name == "verifiable" for name in wrong}
    assert adapter == expected
    assert comparator == expected
    assert used["adapter"] & used["comparator"], used


# ---------------------------------------------------------------- Stage 3 D-PR3（機制設計 r4 §2.③ ID-3、ID-4；D-PR1b 裁定第 6 點）


def _d3_verify(env: Any, label: str, result: Any) -> list[str]:
    return _suites().verify_run_identity(env.m, env.side(label), result, expected_trees=env.expected_trees(label))


def _d3_foreign_script(tmp_path: Path) -> str:
    """本側配對包之外的 daemon 腳本（真實存在，不靠路徑不存在而被拒）。"""
    script = tmp_path / "foreign" / "serialwrapd.py"
    script.parent.mkdir(parents=True, exist_ok=True)
    script.write_text("# 配對包外的腳本\n", encoding="utf-8")
    return str(script.resolve())


@pytest.mark.parametrize("scenario", ["python_ok", "launcher_not_entry", "unmeasured", "foreign_script"])
def test_verify_run_identity_a_side_classified(tmp_path: Path, scenario: str):
    """T-35（ID-3）：L1.5 A 側身分列的 daemon 以實測分類判定，並與 A manifest 宣告的 python 比對。

    量測在 runner 產生證據時就給定（不事後改身分列），A manifest 不改（``entry[0]`` 指向 runtime）：

    - ``launcher_not_entry``：image 為 A 包 launcher 的 realpath、SHA 相符、在安裝目錄內、無量測錯誤；
    - ``foreign_script``：image 為 A runtime，argv 的腳本在 A 包之外；
    - 兩者分類器都回 None → ``daemon implementation mismatch: <case>``；同一 run 另有一筆合格量測也不能抵銷；
    - ``unmeasured``：零量測 → ``deployed daemon unmeasured: <case>``；
    - ``python_ok``：無違規。只有目標案的量測不同，另一案（與 B 側）維持合格，違規只可能來自目標案。
    """
    from tools.stage3 import daemon_identity

    env = _ab_env(tmp_path, "t35")
    side = env.side("A")
    assert env.m.layer == "l1.5" and side.role == "baseline"
    daemon = side.manifest_doc["components"]["daemon"]
    assert daemon["implementation"] == "python" and daemon["entry"][0] == daemon["runtime"]["path"]
    good = fs.live_row(side.bundle_dir)
    runtime, flags, script = good["argv"][0], good["argv"][1:-1], good["argv"][-1]
    assert script.endswith(".py")
    bad = {
        "launcher_not_entry": (fs.launcher_row(side.bundle_dir), daemon_identity.IMAGE_NOT_ENTRY),
        "foreign_script": (fs.live_row(side.bundle_dir, argv=[runtime, *flags, _d3_foreign_script(tmp_path)]),
                           daemon_identity.ARGV_NOT_ENTRY),
    }
    assert daemon_identity.classify(good, side.manifest_doc, side.bundle_dir) == (daemon_identity.PYTHON, None)
    if scenario in bad:
        row, reason = bad[scenario]
        assert row["in_install"] is True and row["error"] is None
        assert daemon_identity.classify(row, side.manifest_doc, side.bundle_dir) == (None, reason)
        variants, expected = [[row], [good, row], [row, good]], f"daemon implementation mismatch: {PLAIN}"
    elif scenario == "unmeasured":
        variants, expected = [[]], f"deployed daemon unmeasured: {PLAIN}"
    else:
        variants, expected = [[good], [good, good]], None

    for round_, rows in enumerate(variants, start=1):
        env.functest.set(PLAIN, side="A", daemon_live=rows)
        _, result = _env_run(env, "A", round=round_)
        assert result.status == "PASS", result.notes
        violations = _d3_verify(env, "A", result)
        if expected is None:
            assert violations == []
        else:
            assert expected in violations, (rows, violations)
            assert set(violations) <= {expected, f"daemon implementation mismatch: {PLAIN}"}, violations
    if expected is not None:
        env.functest.set(PLAIN, side="A", daemon_live=[good])
        _, restored = _env_run(env, "A", round=len(variants) + 1)
        assert _d3_verify(env, "A", restored) == []


def test_bridge_label_ignored_live_used(tmp_path: Path):
    """T-36（ID-3、BR-I2）：bridge 身分列的 implementation 取自 live 量測的分類，不取 runner 自報的標籤。

    1. A 標籤 rust、實測 python → 無違規；
    2. A 標籤 python、實測 image 為 A 包 launcher（在安裝目錄內、無量測錯誤）→ 分類器得
       ``(None, image_not_entry)`` → ``daemon implementation mismatch: <case>``；
    3. B 標籤 python、實測為 B 包 launcher → 無違規（兩側同一規則）。
    """
    from tools.stage3 import daemon_identity

    env = _ab_env(tmp_path, "t36", case_ids=[PLAIN])
    a, b = env.side("A"), env.side("B")

    def label(side: str, implementation: str, rows: list[dict[str, Any]]) -> None:
        env.functest.set(PLAIN, side=side, daemon_live=rows,
                         artifact_overrides={"daemon": {"implementation": implementation}})

    def run(side: str, round_: int, implementation: str) -> list[str]:
        inst, result = _env_run(env, side, round=round_)
        assert result.status == "PASS", result.notes
        labels = [manifest["artifacts"]["daemon"]["implementation"] for manifest in _manifests(inst.report_dir)
                  if manifest["case_id"] == PLAIN]
        assert labels == [implementation], "替身寫出的標籤必須是這一組情境指定的值"
        return _d3_verify(env, side, result)

    label("A", "rust", [fs.live_row(a.bundle_dir)])
    assert run("A", 1, "rust") == [], "標籤 rust、實測 python 不得判不符"

    launcher = fs.launcher_row(a.bundle_dir)
    assert launcher["in_install"] is True and launcher["error"] is None
    assert daemon_identity.classify(launcher, a.manifest_doc, a.bundle_dir) == (None, daemon_identity.IMAGE_NOT_ENTRY)
    label("A", "python", [launcher])
    assert run("A", 2, "python") == [f"daemon implementation mismatch: {PLAIN}"]

    label("B", "python", [fs.live_row(b.bundle_dir)])
    assert daemon_identity.classify(fs.live_row(b.bundle_dir), b.manifest_doc, b.bundle_dir) == (
        daemon_identity.RUST, None)
    assert run("B", 1, "python") == [], "標籤 python、實測 rust 的 B 側不得判不符"


def test_l23_empty_side_requires_no_identity(tmp_path: Path):
    """C-1（D-PR1b 裁定第 6 點）：L2／L3 本側沒有任何案例交給引擎、只寫 NA 紀錄時，不記身分違規，也不產生身分列。

    免除依據是處置，不是「身分列是空的」：同一份空身分，配上本側要執行的處置（NA_A 的 B 側、或全部 FULL）時，
    仍須記身分缺漏。
    """
    import fakes_suites_l23 as f23

    missing = {"cli not pinned", "deployed content unmeasured"}

    def violations(env: Any, m: Any, label: str, result: Any) -> list[str]:
        return _suites().verify_run_identity(m, env.side(label), result, expected_trees=env.expected_trees(label))

    with f23.registered():
        for layer in ("l2", "l3"):
            env = fs.ab_env(tmp_path / layer, layer=layer)
            cases = list(env.m.case_ids)
            for label, round_, fields in (("A", 1, fd.na_both_fields), ("B", 1, fd.na_both_fields),
                                          ("A", 2, fd.na_a_fields)):
                where = (layer, label, round_)
                m, _ = f23.freeze_disposition(env.m, {case_id: fields() for case_id in cases})
                result = env.run(label, m=m, round=round_)
                assert result.status == "PASS", (where, result.notes)
                records = list(Path(env.instance(label, round_).report_dir).rglob("runner-observation.json"))
                assert len(records) == len(cases), where

                assert violations(env, m, label, result) == [], where
                assert not result.identity.get("runs"), (where, result.identity)
                assert not result.identity.get("deployed_content"), (where, result.identity)

                if fields is fd.na_a_fields:
                    assert missing <= set(violations(env, m, "B", result)), where
                executed, _ = f23.freeze_disposition(env.m, {})
                assert missing <= set(violations(env, executed, label, result)), where


@pytest.mark.parametrize("scenario", ["impl_mismatch", "unmeasured"])
def test_verify_run_identity_case_suffix(tmp_path: Path, scenario: str):
    """F-5（s3.md 2026-12-22 登記規則）：L1.5 的 ``daemon implementation mismatch`` 與 ``deployed daemon unmeasured``
    帶 ``: <case>``，只點名違規的案；L2／L3 沒有逐案列，字串不帶案例。
    """
    import fakes_suites_l23 as f23

    text = {"impl_mismatch": "daemon implementation mismatch", "unmeasured": "deployed daemon unmeasured"}[scenario]
    env = _ab_env(tmp_path, "f5")
    for label in ("A", "B"):
        side = env.side(label)
        wrong = (fs.launcher_row(side.bundle_dir) if label == "A"
                 else fs.launcher_row(side.bundle_dir, in_install=False))
        env.functest.set(PLAIN, side=label, daemon_live=[wrong] if scenario == "impl_mismatch" else [])
        _, result = _env_run(env, label)
        assert result.status == "PASS", result.notes
        expected = {f"daemon implementation mismatch: {PLAIN}"}
        if scenario == "unmeasured":
            expected.add(f"deployed daemon unmeasured: {PLAIN}")
        assert set(_d3_verify(env, label, result)) == expected, label

    with f23.registered():
        for layer in ("l2", "l3"):
            env = fs.ab_env(tmp_path / layer, layer=layer)
            env.engine.set("B", live=[] if scenario == "unmeasured" else [
                f23.live_record(4202, env.side("B").bundle_dir / "release-manifest.json")] * 2)
            violations = _d3_verify(env, "B", env.run("B"))
            assert text in violations, (layer, violations)
            assert not any(item.startswith(f"{text}:") for item in violations), (layer, violations)


def test_identity_partition_fails_closed_on_ambiguous_input():
    """登記規則的分級只有一份，對任何輸入都不拋例外；歸屬不明的一律列未核實。

    涵蓋審查列出的反例：偽造的案例後綴、案例名含冒號、單案級與整側級並存、同一案的兩筆違規、核對沒完成（空清單）。
    """
    suites = _suites()
    cases = ("case-a", "case-b", "case-a:x")

    def row(case: Any) -> dict[str, Any]:
        return {"side": "b", "case": case, "source_ref": f"{case}/x", "round": 1}

    found = {"failures": [row("case-a"), row("case-b"), row("case-outside")], "unverified_failures": [row("case-b")],
             "safety_violations": ["B:case-a:inv", "B:case-b:inv", "B:case-a:x:inv", "B:inv", "A:case-b:inv", None]}

    def split(violations: Any, case_ids: Any = cases) -> tuple[Any, Any, Any]:
        trusted, rows, tokens = suites.partition_side_findings("B", case_ids, violations, found)
        assert len(trusted["failures"]) + len(trusted["unverified_failures"]) + len(rows) == 4
        assert len(trusted["safety_violations"]) + len(tokens) == 6
        assert all(item["unverified_reason"] for item in rows) and all(why for _token, why in tokens)
        return ([item["case"] for item in trusted["failures"]], trusted["safety_violations"],
                [token for token, _why in tokens])

    everything = ([], [], found["safety_violations"])
    # 單案級：違規案、凍結集合外的案、歸不到案例或歸屬有歧義的 token 列未核實；其餘照已核實處理。
    only_a = (["case-b"], ["B:case-b:inv"], ["B:case-a:inv", "B:case-a:x:inv", "B:inv", "A:case-b:inv", None])
    for violations in (["daemon identity missing: case-a"],
                       ["daemon identity missing: case-a", "daemon implementation mismatch: case-a"]):
        assert split(violations) == only_a, violations
    # 後綴以整段比對：「case-a:x」是另一案，不得只取冒號前段當成 case-a。
    assert split(["run identity missing: case-a:x"]) == (
        ["case-a", "case-b"], ["B:case-a:inv", "B:case-b:inv"], ["B:case-a:x:inv", "B:inv", "A:case-b:inv", None])

    side_wide = [
        [], None, "daemon identity missing: case-a", [None], [["daemon identity missing: case-a"]],
        ["daemon identity missing: case-outside"], ["daemon identity missing: case-a "],
        ["daemon identity missing: case-a, case-b"], ["daemon identity missing: <withheld>"],
        ["daemon identity missing"], ["daemon implementation mismatch"], ["deployed daemon unmeasured"],
        ["cli sha256 mismatch: case-a"], [" daemon identity missing: case-a"],
        ["daemon identity missing: case-a", "cli sha256 mismatch"],
        ["deployed tree mismatch", "daemon identity missing: case-a"],
    ]
    for violations in side_wide:
        assert split(violations) == everything, violations
    for case_ids in ((), None, (None, 3)):
        assert split(["daemon identity missing: case-a"], case_ids) == everything, case_ids
    # 名稱不能原樣印出的案例，違規字串只會是 ``<withheld>``：不得配到剛好叫這個名字的案。
    assert split(["daemon identity missing: <withheld>"], ("<withheld>", *cases)) == everything
