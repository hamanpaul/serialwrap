"""Stage 3 Task 6（T6-1）：Sequential A/B 執行器紅燈測試。

依 plan 10 Task 6 與 2026-12-02 編排者裁決「T6（ab_runner）設計對照」第 1～13、15 項；只涵蓋 l1.5（T6-1）。
l2／l3 執行序、長跑分支與 T15 交接的第 2、3 個固定名稱測試屬 T6-2（5B-3 之後）。

- 分母：一律使用 ``fakes_suites.ab_env(denominator="fixture-small")``，只在假 repo 縮小（產品碼沒有對應路徑）。
- harness 身分以 ``ab_runner._harness_identity`` 注入，boot ticks 以 ``release_check.boot_ticks_now`` 注入，
  Linux 與 Windows CI 結果相同（core_portable 不得有平台條件 SKIP）。
- 逐案 functest 呼叫：每側每個案例各一次（L-01），測試只斷言側別順序。
- 釋放掃描以 ``os.path.realpath`` 作鍵（L-02）；product_failures 的 side 是 T7 的小寫 ``b``（M-01）。
"""

from __future__ import annotations

import builtins
import hashlib
import io
import json
import os
import stat
from pathlib import Path
from typing import Any

import pytest

import fakes_suites
import stage3_fakes as fakes
from tools.stage3 import ab_diff, ab_manifest, release_check, suites
from tools.stage3 import ab_runner
from tools.stage3.reason_codes import HarnessError

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

NOT_BEFORE = 123456
NON_ROOT = ab_runner.HarnessIdentity(platform="posix", euid=1000, cap_eff=0)
ONE_ROUND = {"reverify.enabled": False}
REVERIFY = {"reverify.enabled": True, "reverify.order": ["B", "A"]}
HARNESS_KINDS = {"git", "docker"}


class _SyntheticBaseException(BaseException):
    pass


@pytest.fixture(autouse=True)
def _deterministic_harness(monkeypatch):
    """所有測試預設為非 root 的 POSIX harness，boot ticks 固定；個別測試再覆寫。"""
    monkeypatch.setattr(ab_runner, "_harness_identity", lambda: NON_ROOT)
    monkeypatch.setattr(release_check, "boot_ticks_now", lambda: NOT_BEFORE)


@pytest.fixture(autouse=True)
def _yaml_parse_cache():
    """同一個測試內重複解析的 YAML 只解析一次（純測試加速，語意見 ``fakes_suites.yaml_parse_cache``）。"""
    with fakes_suites.yaml_parse_cache():
        yield


def _env(tmp_path, *, reverify: bool = False, **kwargs):
    overrides = dict(REVERIFY if reverify else ONE_ROUND)
    overrides.update(kwargs)
    return fakes_suites.ab_env(tmp_path, denominator="fixture-small", **overrides)


def _run(tmp_path, env, probe=None, clock=None, *, out_dir=None, **kwargs):
    probe = probe if probe is not None else fakes_suites.RecordingProbe()
    clock = clock if clock is not None else fakes.FakeClock()
    with env.frozen_checks():
        return ab_runner.run_ab(
            env.manifest, out_dir=out_dir if out_dir is not None else tmp_path / "out", repo_root=env.repo,
            run=env.runner, spawn=env.runner.spawn, probe=probe, clock=clock.now, sleep=clock.sleep,
            now=clock.iso, **kwargs,
        )


def _report(res) -> dict:
    return json.loads(Path(res.report_path).read_text(encoding="utf-8"))


def _functest(env) -> list[dict]:
    return [call for call in env.recorded() if call["kind"] == "functest"]


def _key(path) -> str:
    """FakeProbe 以 match_paths[0] 作鍵；T6 的釋放快照是 realpath（L-02）。"""
    return os.path.realpath(str(path))


def _instance_roots(out_dir: Path) -> list[Path]:
    return sorted(out_dir.glob("r*-*")) if out_dir.is_dir() else []


def _assert_failures_preserved(res, report, env, *, side_round: int) -> None:
    """fixture 寫出的每個 B 逐案 FAIL 都以 (case, source_ref, round) 出現在 product_failures，且原始檔可核對。"""
    expected = env.failure_sources("B", side_round)
    assert expected
    side = next(s for s in res.sides if s.label == "B" and s.round == side_round)
    assert side.identity_violations == ()
    rows = [row for row in report["product_failures"] if row.get("round") == side_round]
    for failure in expected:
        matches = [row for row in rows if (row["case"], row["source_ref"]) == (failure["case"], failure["source_ref"])]
        assert matches, failure
        for row in matches:
            assert row["side"] == "b"
            assert row["report_ref"] == f"r{side_round}-B/report"
            assert (Path(res.report_path).parent / row["report_ref"] / row["source_ref"]).is_file()
        assert failure["case"] in env.m.case_ids
        source = side.report_dir / failure["source_ref"]
        assert source.is_file()
        assert json.loads(source.read_text(encoding="utf-8"))["verdict"] == "FAIL"


# ---------------------------------------------------------------- plan 關鍵測試（依設計對照修正斷言）


def test_happy_path_order(tmp_path):
    env = _env(tmp_path)
    res = _run(tmp_path, env)
    assert res.verdict == "PASS"
    sides = [call["side"] for call in _functest(env)]
    # L-01：func-test 逐案呼叫；A 全部在 B 之前，兩側案例數相同。
    assert sides == ["A"] * len(env.m.case_ids) + ["B"] * len(env.m.case_ids)
    a_env = _functest(env)[0]["env"]
    assert a_env["SERIALWRAP_DAEMON_EXE"] == str(env.m.sides[0].daemon_exe)
    assert _report(res)["verdict"] == "PASS"


def test_b_not_started_when_a_release_unconfirmed(tmp_path):
    env = _env(tmp_path)
    probe = fakes_suites.RecordingProbe(by_exe={_key(env.m.sides[0].daemon_exe): [(env.a_daemon_pid,)]})
    res = _run(tmp_path, env, probe)
    assert (res.verdict, res.reason_code) == ("INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED")
    sides = [call["side"] for call in _functest(env)]
    assert sides and set(sides) == {"A"}
    report = json.loads((tmp_path / "out" / "ab-report.json").read_text(encoding="utf-8"))
    assert report["verdict"] == "INFRA_ERROR"
    assert report["sides"][0]["release"]["released"] is False


def test_both_sides_on_default_python_rejected(tmp_path):
    env = _env(tmp_path, functest_identity="python_default")
    res = _run(tmp_path, env)
    assert res.reason_code == "HARNESS_ARTIFACT_MISMATCH"
    assert res.verdict == "INFRA_ERROR"
    assert {call["side"] for call in _functest(env)} == {"A"}


def test_manifest_drift_runs_nothing(tmp_path):
    env = _env(tmp_path)
    path = env.repo / "tests" / "acceptance" / "cases.yaml"
    path.write_text(path.read_text(encoding="utf-8") + "\n# drift\n", encoding="utf-8")
    res = _run(tmp_path, env)
    assert (res.verdict, res.reason_code) == ("INFRA_ERROR", "HARNESS_MANIFEST_DRIFT")
    assert {call["kind"] for call in env.recorded()} <= HARNESS_KINDS
    assert _instance_roots(tmp_path / "out") == []


def test_b_product_fail_survives_release_unknown(tmp_path):
    env = _env(tmp_path, b_functest_rc=1, b_product_fail_rounds=(1,))
    probe = fakes_suites.RecordingProbe(by_exe={_key(env.m.sides[1].daemon_exe): [None]})
    res = _run(tmp_path, env, probe)
    assert res.verdict == "FAIL" and res.reason_code == "HARNESS_RELEASE_UNCONFIRMED"
    report = _report(res)
    _assert_failures_preserved(res, report, env, side_round=1)
    assert any("aborted after product failure" in note for round_ in res.rounds for note in round_.notes)


@pytest.mark.parametrize("release_unknown", [False, True])
def test_b_rc1_without_product_evidence_is_infra(tmp_path, release_unknown):
    env = _env(tmp_path, b_functest_rc=1)  # 原始逐案報告完整 PASS，不隱含產品 FAIL
    probe = (
        fakes_suites.RecordingProbe(by_exe={_key(env.m.sides[1].daemon_exe): [None]})
        if release_unknown else fakes_suites.RecordingProbe()
    )
    res = _run(tmp_path, env, probe)
    assert res.verdict == "INFRA_ERROR"
    assert res.reason_code == ("HARNESS_RELEASE_UNCONFIRMED" if release_unknown else "HARNESS_SUITE_INFRA_ERROR")
    report = _report(res)
    assert report["product_failures"] == []
    assert env.failure_sources("B", 1) == []


def test_release_checked_even_when_suite_raises(tmp_path):
    env = _env(tmp_path)
    env.runner.raise_on("functest:", RuntimeError("boom"))
    res = _run(tmp_path, env)
    assert res.sides[0].release is not None
    assert res.verdict == "INFRA_ERROR"


# ---------------------------------------------------------------- plan 測試表（T6-1 部分）


def test_reverify_always_runs_second_round(tmp_path):
    env = _env(tmp_path, reverify=True, b_product_fail_rounds=(1,))
    res = _run(tmp_path, env)
    assert len(res.rounds) == 2
    assert res.rounds[0].verdict == "FAIL"
    second = [call["side"] for call in _functest(env) if call["round"] == "2"]
    count = len(env.m.case_ids)
    assert second == ["B"] * count + ["A"] * count
    assert res.rounds[1].order == ("B", "A")


def test_reverify_requires_both_rounds_pass(tmp_path):
    env = _env(tmp_path, reverify=True, b_functest_rc={2: 1}, b_product_fail_rounds=(2,))
    res = _run(tmp_path, env)
    assert res.verdict == "FAIL"
    assert [round_.verdict for round_ in res.rounds] == ["PASS", "FAIL"]
    _assert_failures_preserved(res, _report(res), env, side_round=2)


def test_reverify_rc1_without_product_evidence_is_infra(tmp_path):
    env = _env(tmp_path, reverify=True, b_functest_rc={2: 1})
    res = _run(tmp_path, env)
    assert res.verdict == "INFRA_ERROR"
    assert _report(res)["product_failures"] == []


def test_fail_not_masked_by_infra(tmp_path, monkeypatch):
    env = _env(tmp_path, reverify=True, b_product_fail_rounds=(1,))
    original = ab_diff.diff_l15
    calls = {"n": 0}

    def flaky(*args, **kwargs):
        calls["n"] += 1
        if calls["n"] == 2:
            raise HarnessError("HARNESS_COMPARATOR_ERROR", "synthetic comparator failure")
        return original(*args, **kwargs)

    monkeypatch.setattr(ab_diff, "diff_l15", flaky)
    res = _run(tmp_path, env)
    assert res.verdict == "FAIL"
    first, second = res.rounds
    assert first.verdict == "FAIL"
    assert (second.verdict, second.reason_code) == ("INFRA_ERROR", "HARNESS_COMPARATOR_ERROR")
    assert any("synthetic comparator failure" in note for note in second.notes)
    _assert_failures_preserved(res, _report(res), env, side_round=1)


@pytest.mark.parametrize("mode", ["missing_case", "comparator_error"])
def test_same_round_fail_survives_comparator_and_suite_infra(tmp_path, monkeypatch, mode):
    env = _env(tmp_path, b_product_fail_rounds=(1,))
    other = next(case for case in env.m.case_ids if case != env.product_fail_case)
    if mode == "missing_case":
        env.functest.set(other, side="B", round=1, verdict="SKIP")
    else:
        def broken(*_args, **_kwargs):
            raise HarnessError("HARNESS_COMPARATOR_ERROR", "synthetic comparator failure")

        monkeypatch.setattr(ab_diff, "diff_l15", broken)
    res = _run(tmp_path, env)
    report = _report(res)
    assert res.verdict == "FAIL"
    assert report["verdict"] == "FAIL"
    _assert_failures_preserved(res, report, env, side_round=1)
    first = res.rounds[0]
    if mode == "missing_case":
        assert first.diff is not None and first.diff["integrity"]["b"] is False
        assert any(other in problem for problem in first.diff["integrity_problems"]["b"])
    else:
        assert any("synthetic comparator failure" in note for note in first.notes)


def test_drift_between_sides_aborts_b(tmp_path):
    env = _env(tmp_path)
    b_daemon = Path(env.m.sides[1].daemon_exe)

    def tamper(_argv, call_env):
        if call_env.get("SW_STAGE3_SIDE") == "A" and not b_daemon.read_bytes().endswith(b"# drift\n"):
            b_daemon.write_bytes(b_daemon.read_bytes() + b"# drift\n")

    env.runner.on("functest:", tamper)
    res = _run(tmp_path, env)
    assert res.reason_code == "HARNESS_MANIFEST_DRIFT"
    assert res.verdict != "PASS"
    assert not [call for call in _functest(env) if call["side"] == "B"]


def test_sideload_between_sides_aborts_b(tmp_path):
    env = _env(tmp_path)
    extra = Path(env.m.sides[1].bundle_dir) / "bin" / "version.dll"

    def sideload(_argv, call_env):
        if call_env.get("SW_STAGE3_SIDE") == "A" and not extra.exists():
            extra.write_bytes(b"sideloaded\n")

    env.runner.on("functest:", sideload)
    res = _run(tmp_path, env)
    assert res.reason_code == "HARNESS_MANIFEST_DRIFT"
    assert res.verdict != "PASS"
    assert not [call for call in _functest(env) if call["side"] == "B"]
    # manifest 不動：只有樹摘要能發現旁載檔（R3-F2）。
    with env.frozen_checks():
        assert ab_manifest.verify_frozen(env.m, repo_root=env.repo, run=env.runner,
                                         tool_revision=env.tool_revision) == []


def test_trimmed_case_ids_refused(tmp_path):
    trimmed = [case for case in fakes_suites.SMALL_DENOMINATOR_CASES if case != fakes_suites.PLAIN_CASE]
    env = _env(tmp_path, case_ids=trimmed)
    res = _run(tmp_path, env)
    assert (res.verdict, res.reason_code) == ("INFRA_ERROR", "HARNESS_CASE_SET_INCOMPLETE")
    assert _functest(env) == []


def test_stage3_nonlongrun_never_registers_longrun(tmp_path, monkeypatch):
    """T15 交接第 1 個固定名稱測試的 l1.5 版本（2026-12-02 編排者裁決「T6（ab_runner）設計對照」第 11 項）。"""
    from realhw.acceptance import od09_freeze

    recorded: list[str] = []
    for name in ("check_frozen_before", "register_candidate_start", "read_candidate_checkpoint",
                 "read_candidate_ledger", "init_candidate_ledger", "capture_candidate_path_snapshots"):
        monkeypatch.setattr(od09_freeze, name, lambda *args, _name=name, **kwargs: recorded.append(_name))
    ledger_before = od09_freeze.LEDGER_PATH.read_bytes() if od09_freeze.LEDGER_PATH.is_file() else None
    env = _env(tmp_path)
    acceptance_root = env.repo / "realhw" / "acceptance"
    fixed_ledger = acceptance_root / od09_freeze.LEDGER_PATH.name
    alternate_ledger = acceptance_root / f"fixture-ledger{od09_freeze.LEDGER_SUFFIX}"
    checkpoint = acceptance_root / f"fixture{od09_freeze.CHECKPOINT_SUFFIX}"
    fixed_ledger.write_bytes(b"existing fixed candidate ledger\n")
    alternate_ledger.write_bytes(b"existing alternate candidate ledger\n")
    checkpoint.write_bytes(b"existing candidate checkpoint\n")
    acceptance_files_before = sorted(
        path.relative_to(acceptance_root).as_posix()
        for path in acceptance_root.rglob("*")
        if path.is_file()
    )
    opened_paths: list[str] = []
    watched_paths = {
        os.path.realpath(str(path))
        for path in (fixed_ledger, alternate_ledger, checkpoint, od09_freeze.LEDGER_PATH)
    }

    def opened_path(value):
        if isinstance(value, int):
            return
        try:
            resolved = os.path.realpath(os.fsdecode(os.fspath(value)))
        except (TypeError, ValueError, OSError):
            return
        if (resolved in watched_paths
                or Path(resolved).name.endswith(od09_freeze.CHECKPOINT_SUFFIX)):
            opened_paths.append(resolved)

    original_builtin_open = builtins.open
    original_io_open = io.open
    original_os_open = os.open

    def spy_builtin_open(file, *args, **kwargs):
        opened_path(file)
        return original_builtin_open(file, *args, **kwargs)

    def spy_io_open(file, *args, **kwargs):
        opened_path(file)
        return original_io_open(file, *args, **kwargs)

    def spy_os_open(path, *args, **kwargs):
        opened_path(path)
        return original_os_open(path, *args, **kwargs)

    original_run_ab = ab_runner.run_ab

    def run_with_open_spies(*args, **kwargs):
        with monkeypatch.context() as spy:
            spy.setattr(builtins, "open", spy_builtin_open)
            spy.setattr(io, "open", spy_io_open)
            spy.setattr(os, "open", spy_os_open)
            return original_run_ab(*args, **kwargs)

    monkeypatch.setattr(ab_runner, "run_ab", run_with_open_spies)
    acceptance = env.repo / "realhw" / "acceptance" / "longrun_acceptance.yaml"
    acceptance_before = acceptance.read_bytes()
    tools_before = fakes.tree_sha256(env.repo / "tools" / "stage3")
    res = _run(tmp_path, env)
    assert res.verdict == "PASS"
    assert recorded == []
    assert opened_paths == []
    out = tmp_path / "out"
    assert not list(out.rglob(od09_freeze.LEDGER_PATH.name))
    assert not list(out.rglob("*" + od09_freeze.CHECKPOINT_SUFFIX))
    assert (od09_freeze.LEDGER_PATH.read_bytes() if od09_freeze.LEDGER_PATH.is_file() else None) == ledger_before
    assert acceptance.read_bytes() == acceptance_before
    assert sorted(
        path.relative_to(acceptance_root).as_posix()
        for path in acceptance_root.rglob("*")
        if path.is_file()
    ) == acceptance_files_before
    assert fakes.tree_sha256(env.repo / "tools" / "stage3") == tools_before
    # 完整必要集合仍被檢查：manifest 的 case_ids 等於假 repo 鎖的必要集合。
    assert set(env.m.case_ids) == set(fakes_suites.SMALL_DENOMINATOR_CASES)


def test_suite_rc_unknown_is_infra(tmp_path):
    env = _env(tmp_path, a_functest_rc=5)
    res = _run(tmp_path, env)
    a = next(side for side in res.sides if side.label == "A")
    assert a.suite is not None and a.suite.status == "INFRA_ERROR"
    assert res.verdict == "INFRA_ERROR"


def test_out_dir_exists_refused(tmp_path):
    env = _env(tmp_path)
    (tmp_path / "out").mkdir()
    with pytest.raises(HarnessError) as excinfo:
        _run(tmp_path, env)
    assert excinfo.value.code == "HARNESS_MANIFEST_INVALID"
    assert env.recorded() == []


def test_side_env_propagated(tmp_path):
    env = _env(tmp_path)
    res = _run(tmp_path, env)
    assert res.verdict == "PASS"
    side_calls = [call for call in env.recorded() if call["kind"] not in HARNESS_KINDS]
    assert side_calls
    assert all(call["side"] is not None for call in side_calls)
    assert all(call["round"] == "1" for call in side_calls if call["side"] == "B")


def test_report_records_identity(tmp_path):
    env = _env(tmp_path)
    res = _run(tmp_path, env)
    report = _report(res)
    side_b = report["sides"][1]
    assert side_b["label"] == "B"
    assert side_b["release_manifest_sha256"] == env.m.sides[1].release_manifest.sha256
    for key in ("cli_sha256", "daemon_sha256", "runtime_digest"):
        assert key in side_b
    assert side_b["cli_sha256"] == fakes.sha256_file(Path(env.m.sides[1].cli_exe))
    assert side_b["daemon_sha256"] == fakes.sha256_file(Path(env.m.sides[1].daemon_exe))
    assert side_b["bundle_tree_sha256"] == ab_manifest.bundle_tree_sha256(env.m.sides[1].bundle_dir)
    assert side_b["runtime_tree_sha256"] == ab_manifest.runtime_tree_sha256(env.m.sides[1].bundle_dir)
    assert report["tool_revision"] == env.tool_revision
    stage3_tree = next(item for item in env.m.tools if item.path == "tools/stage3")
    assert report["tools_stage3_tree_sha256"] == stage3_tree.tree_sha256
    assert "transport" in report["dut"]


def test_keyboard_interrupt_still_releases(tmp_path):
    env = _env(tmp_path)
    env.runner.raise_on("functest:", KeyboardInterrupt())
    probe = fakes_suites.RecordingProbe()
    with pytest.raises(KeyboardInterrupt):
        _run(tmp_path, env, probe)
    report = json.loads((tmp_path / "out" / "ab-report.json").read_text(encoding="utf-8"))
    assert (report["verdict"], report["reason_code"]) == ("ABORTED", "HARNESS_ABORTED")
    side_a = report["sides"][0]
    assert side_a["label"] == "A" and side_a["release"] is not None
    assert side_a["release"]["released"] is True
    assert any(paths and paths[0] == _key(env.m.sides[0].daemon_exe) for paths in probe.match_paths)
    assert not [call for call in _functest(env) if call["side"] == "B"]


# ---------------------------------------------------------------- 2026-12-02 編排者裁決「T6（ab_runner）設計對照」新增


@pytest.mark.parametrize(
    "identity",
    [
        pytest.param(ab_runner.HarnessIdentity(platform="posix", euid=0, cap_eff=0), id="euid0"),
        pytest.param(ab_runner.HarnessIdentity(platform="posix", euid=1000, cap_eff=1 << 21), id="cap_sys_admin"),
        pytest.param(ab_runner.HarnessIdentity(platform="posix", euid=None, cap_eff=0), id="euid_unreadable"),
        pytest.param(ab_runner.HarnessIdentity(platform="posix", euid=1000, cap_eff=None), id="capeff_unreadable"),
    ],
)
def test_root_harness_refused_before_any_side(tmp_path, monkeypatch, identity):
    ticks: list[int] = []
    monkeypatch.setattr(ab_runner, "_harness_identity", lambda: identity)
    monkeypatch.setattr(release_check, "boot_ticks_now", lambda: ticks.append(1) or NOT_BEFORE)
    env = _env(tmp_path)
    res = _run(tmp_path, env)
    assert (res.verdict, res.reason_code) == ("INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED")
    assert _functest(env) == []
    assert env.recorded() == []          # 身分檢查在第 2 步 verify_frozen 之前
    assert ticks == []                   # not_before 只在身分檢查通過後才取
    assert _instance_roots(tmp_path / "out") == []
    report = _report(res)
    assert report["verdict"] == "INFRA_ERROR"
    assert report["harness_identity"]["checked"] is True
    assert report["harness_identity"]["platform"] == "posix"


@pytest.mark.parametrize(
    ("identity", "checked"),
    [
        pytest.param(ab_runner.HarnessIdentity(platform="posix", euid=1000, cap_eff=1), True, id="posix_other_caps"),
        pytest.param(ab_runner.HarnessIdentity(platform="nt", euid=None, cap_eff=None), False, id="windows"),
    ],
)
def test_harness_identity_allowed_cases_run(tmp_path, monkeypatch, identity, checked):
    """第 10 項：Windows 不適用（checked=false）；POSIX 只看 euid 與 CAP_SYS_ADMIN（L-10 不擴大）。"""
    monkeypatch.setattr(ab_runner, "_harness_identity", lambda: identity)
    env = _env(tmp_path)
    res = _run(tmp_path, env)
    assert res.verdict == "PASS"
    report = _report(res)
    assert report["harness_identity"]["platform"] == identity.platform
    assert report["harness_identity"]["checked"] is checked


@pytest.mark.parametrize("value", [424242, None])
def test_not_before_taken_once_and_propagated(tmp_path, monkeypatch, value):
    ticks: list[int] = []
    monkeypatch.setattr(release_check, "boot_ticks_now", lambda: ticks.append(1) or value)
    run_side_kwargs: list[dict] = []
    snapshot_kwargs: list[dict] = []
    original_run_side = suites.run_side
    original_snapshot = release_check.snapshot_from_endpoints

    def spy_run_side(*args, **kwargs):
        run_side_kwargs.append(kwargs)
        return original_run_side(*args, **kwargs)

    def spy_snapshot(*args, **kwargs):
        snapshot_kwargs.append(kwargs)
        return original_snapshot(*args, **kwargs)

    monkeypatch.setattr(suites, "run_side", spy_run_side)
    monkeypatch.setattr(release_check, "snapshot_from_endpoints", spy_snapshot)
    env = _env(tmp_path)
    probe = fakes_suites.RecordingProbe()
    res = _run(tmp_path, env, probe)
    assert res.verdict == "PASS"
    assert len(ticks) == 1
    assert [kwargs["not_before"] for kwargs in run_side_kwargs] == [value, value]
    assert [kwargs["not_before"] for kwargs in snapshot_kwargs] == [value, value]
    assert probe.scan_not_before and set(probe.scan_not_before) == {value}
    assert _report(res)["not_before"] == value


@pytest.mark.parametrize("layer", ["l2", "l3"])
def test_l2_l3_fail_closed_before_any_command(tmp_path, monkeypatch, layer):
    """第 1 項：T6-1 對 l2／l3 在第 1 步之後、harness 身分檢查之前 fail closed，不執行任何命令。"""
    identity_calls: list[int] = []
    monkeypatch.setattr(ab_runner, "_harness_identity", lambda: identity_calls.append(1) or NON_ROOT)
    repo = tmp_path / "repo"
    path, _m = fakes_suites.layer_manifest(repo, layer=layer)
    runner = fakes_suites.SuitesRunner()
    probe = fakes_suites.RecordingProbe()
    clock = fakes.FakeClock()
    res = ab_runner.run_ab(path, out_dir=tmp_path / "out", repo_root=repo, run=runner, spawn=runner.spawn,
                           probe=probe, clock=clock.now, sleep=clock.sleep, now=clock.iso)
    assert (res.verdict, res.reason_code) == ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR")
    assert runner.calls == []
    assert probe.calls == []
    assert identity_calls == []
    assert _instance_roots(tmp_path / "out") == []
    report = _report(res)
    assert report["verdict"] == "INFRA_ERROR"
    assert any("runner not delivered" in note for note in report["notes"])


def test_out_dir_inside_repo_refused(tmp_path):
    env = _env(tmp_path)
    out = env.repo / "ab-out"
    with pytest.raises(HarnessError) as excinfo:
        _run(tmp_path, env, out_dir=out)
    assert excinfo.value.code == "HARNESS_MANIFEST_INVALID"
    assert not out.exists()
    assert env.recorded() == []


def test_out_dir_created_owner_only(tmp_path):
    env = _env(tmp_path)
    res = _run(tmp_path, env)
    out = Path(res.report_path).parent
    assert out == (tmp_path / "out").resolve() or out == tmp_path / "out"
    if os.name == "posix":
        assert stat.S_IMODE(out.stat().st_mode) & 0o077 == 0


@pytest.mark.parametrize("target", ["snapshot_from_endpoints", "verify_released"])
def test_release_harness_error_synthesizes_unreleased(tmp_path, monkeypatch, target):
    """第 7 項：釋放檢查拋 HarnessError → 合成 released=False，記 detail，abort 為 RELEASE_UNCONFIRMED。"""
    def boom(*_args, **_kwargs):
        raise HarnessError("HARNESS_RELEASE_UNCONFIRMED", "synthetic release failure")

    monkeypatch.setattr(release_check, target, boom)
    env = _env(tmp_path)
    res = _run(tmp_path, env)
    assert (res.verdict, res.reason_code) == ("INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED")
    side_a = res.sides[0]
    assert side_a.label == "A" and side_a.release is not None and side_a.release.released is False
    report = _report(res)
    assert report["sides"][0]["release"]["released"] is False
    assert "synthetic release failure" in report["sides"][0]["release"]["error"]
    assert report["sides"][0]["cleanup_violations"] == []
    assert not [call for call in _functest(env) if call["side"] == "B"]


@pytest.mark.parametrize(
    ("violations", "reason"),
    [
        (["required case missing: x"], "HARNESS_CASE_SET_INCOMPLETE"),
        (["unknown case: x"], "HARNESS_CASE_SET_INCOMPLETE"),
        (["invariant not covered: no_auto_resend"], "HARNESS_CASE_SET_INCOMPLETE"),
        (["required cases invalid: synthetic"], "HARNESS_CASE_SET_INCOMPLETE"),
        (["required cases lock sha256 mismatch: tests/acceptance/stage3_required_cases.lock.json"],
         "HARNESS_CASE_SET_INCOMPLETE"),
        (["destructive case without authorization: x"], "HARNESS_AUTHORIZATION_MISSING"),
        (["authorization board not in dut: TEST9"], "HARNESS_AUTHORIZATION_MISSING"),
        (["windows com0com instance without test_device_allowlist"], "HARNESS_AUTHORIZATION_MISSING"),
        (["case_list sha256 mismatch: tests/acceptance/cases.yaml"], "HARNESS_MANIFEST_DRIFT"),
        (["tool tree mismatch: tools/stage3"], "HARNESS_MANIFEST_DRIFT"),
        (["dut image digest mismatch"], "HARNESS_MANIFEST_DRIFT"),
        (["trusted pair map missing: BLOCKED-OWNER BO-P9-01"], "HARNESS_MANIFEST_DRIFT"),
        (["case_list sha256 mismatch: tests/acceptance/cases.yaml", "required case missing: x"],
         "HARNESS_MANIFEST_DRIFT"),
        (["required case missing: x", "case_list sha256 mismatch: tests/acceptance/cases.yaml"],
         "HARNESS_CASE_SET_INCOMPLETE"),
    ],
)
def test_verify_frozen_violation_classification(tmp_path, monkeypatch, violations, reason):
    """第 8 項：第 2 步依第一筆違規的前綴分類；不執行任何側。"""
    monkeypatch.setattr(ab_manifest, "verify_frozen", lambda *_args, **_kwargs: list(violations))
    env = _env(tmp_path)
    res = _run(tmp_path, env)
    assert (res.verdict, res.reason_code) == ("INFRA_ERROR", reason)
    assert _functest(env) == []
    assert _instance_roots(tmp_path / "out") == []
    assert _report(res)["reason_code"] == reason


def test_frozen_violation_between_sides_is_drift(tmp_path, monkeypatch):
    """第 5.1 步的重驗不分類：任何違規都是 HARNESS_MANIFEST_DRIFT。"""
    answers = iter([[], ["required case missing: x"]])
    monkeypatch.setattr(ab_manifest, "verify_frozen",
                        lambda *_args, **_kwargs: next(answers, ["required case missing: x"]))
    env = _env(tmp_path)
    res = _run(tmp_path, env)
    assert (res.verdict, res.reason_code) == ("INFRA_ERROR", "HARNESS_MANIFEST_DRIFT")
    assert _functest(env) == []


def test_tree_hash_error_before_sides_is_drift(tmp_path, monkeypatch):
    def broken(_bundle_dir):
        raise HarnessError("HARNESS_ARTIFACT_MISMATCH", "synthetic non-regular file")

    monkeypatch.setattr(ab_manifest, "bundle_tree_sha256", broken)
    env = _env(tmp_path)
    res = _run(tmp_path, env)
    assert (res.verdict, res.reason_code) == ("INFRA_ERROR", "HARNESS_MANIFEST_DRIFT")
    assert _functest(env) == []


def test_abort_stops_whole_run(tmp_path):
    """第 9 項：任何 abort 都停止整個 run，不跑後續任何一側（含複驗輪）。"""
    env = _env(tmp_path, reverify=True)
    probe = fakes_suites.RecordingProbe(by_exe={_key(env.m.sides[0].daemon_exe): [(env.a_daemon_pid,)]})
    res = _run(tmp_path, env, probe)
    assert (res.verdict, res.reason_code) == ("INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED")
    assert [round_.round for round_ in res.rounds] == [1]
    assert {(call["side"], call["round"]) for call in _functest(env)} == {("A", "1")}


def test_keyboard_interrupt_after_product_fail_stays_fail(tmp_path):
    env = _env(tmp_path, reverify=True, b_product_fail_rounds=(1,))

    def interrupt(_argv, call_env):
        if call_env.get("SW_STAGE3_ROUND") == "2" and call_env.get("SW_STAGE3_SIDE") == "B":
            raise KeyboardInterrupt

    env.runner.on("functest:", interrupt)
    with pytest.raises(KeyboardInterrupt):
        _run(tmp_path, env)
    report = json.loads((tmp_path / "out" / "ab-report.json").read_text(encoding="utf-8"))
    assert report["verdict"] == "FAIL"
    assert any(row["round"] == 1 for row in report["product_failures"])
    second_b = next(side for side in report["sides"] if side["label"] == "B" and side["round"] == 2)
    assert second_b["release"] is not None


@pytest.mark.parametrize("finding", ["product", "safety"])
def test_comparison_interrupt_preserves_current_round_failures(tmp_path, monkeypatch, finding):
    """比較階段中斷時，先保留 B 側已核實的產品或安全 FAIL，再重拋中斷。"""
    env = _env(tmp_path, b_product_fail_rounds=(1,) if finding == "product" else ())
    original_collect = ab_diff.collect_side_findings

    if finding == "safety":
        def collect_with_safety(*args, **kwargs):
            result = original_collect(*args, **kwargs)
            if kwargs.get("side") == "b":
                result["safety_violations"].append("b:case:injected-safety-violation")
            return result

        monkeypatch.setattr(ab_diff, "collect_side_findings", collect_with_safety)

    def interrupt_comparison(*_args, **_kwargs):
        raise KeyboardInterrupt

    monkeypatch.setattr(ab_diff, "diff_l15", interrupt_comparison)
    with pytest.raises(KeyboardInterrupt):
        _run(tmp_path, env)

    report = json.loads((tmp_path / "out" / "ab-report.json").read_text(encoding="utf-8"))
    assert report["verdict"] == "FAIL"
    assert report["rounds"][-1]["verdict"] == "FAIL"
    if finding == "product":
        expected = env.failure_sources("B", 1)
        assert expected
        for failure in expected:
            assert any(
                row["side"] == "b"
                and row["case"] == failure["case"]
                and row["source_ref"] == failure["source_ref"]
                and row["round"] == 1
                and row["report_ref"] == "r1-B/report"
                for row in report["product_failures"]
            )
    else:
        assert "b:case:injected-safety-violation" in report["safety_violations"]
        assert any(
            row["token"] == "b:case:injected-safety-violation"
            and row["round"] == 1
            and row["report_ref"] == "r1-B/report"
            for row in report["safety_findings"]
        )


@pytest.mark.parametrize("interrupt_identity", [True, False], ids=["identity-interrupted", "identity-verified"])
def test_candidate_failure_requires_completed_identity_verification(tmp_path, monkeypatch, interrupt_identity):
    """身分驗證尚未完成時，逐案 FAIL 只進未驗證診斷；完成且無違規時仍成立。"""
    env = _env(tmp_path, b_product_fail_rounds=(1,))
    original_verify = suites.verify_run_identity

    def verify_identity(*args, **kwargs):
        if interrupt_identity and args[1].label == "B":
            raise KeyboardInterrupt
        return original_verify(*args, **kwargs)

    monkeypatch.setattr(suites, "verify_run_identity", verify_identity)
    if interrupt_identity:
        with pytest.raises(KeyboardInterrupt):
            _run(tmp_path, env)
        report = json.loads((tmp_path / "out" / "ab-report.json").read_text(encoding="utf-8"))
        assert report["verdict"] == "ABORTED"
        assert report["product_failures"] == []
        assert any(row["side"] == "b" and row["round"] == 1 for row in report["unverified_failures"])
        side_b = next(side for side in report["sides"] if side["label"] == "B")
        assert side_b["identity_verified"] is False
    else:
        result = _run(tmp_path, env)
        report = _report(result)
        assert result.verdict == "FAIL"
        assert report["product_failures"]
        side_b = next(side for side in report["sides"] if side["label"] == "B")
        assert side_b["identity_verified"] is True


@pytest.mark.parametrize("with_product_failure", [False, True], ids=["no-existing-fail", "preserve-product-fail"])
def test_missing_executed_endpoints_is_infrastructure_error(tmp_path, monkeypatch, with_product_failure):
    """釋放快照後必要 endpoints.json 遺失不能 PASS，已成立產品 FAIL 仍優先。"""
    env = _env(tmp_path, b_product_fail_rounds=(1,) if with_product_failure else ())
    original_snapshot = release_check.snapshot_from_endpoints

    def snapshot_then_remove(path, *args, **kwargs):
        snapshot = original_snapshot(path, *args, **kwargs)
        if Path(path).parent.parent.name == "r1-B":
            Path(path).unlink()
        return snapshot

    monkeypatch.setattr(release_check, "snapshot_from_endpoints", snapshot_then_remove)
    result = _run(tmp_path, env)
    report = _report(result)
    if with_product_failure:
        assert report["verdict"] == "FAIL"
        assert report["product_failures"]
    else:
        assert report["verdict"] == "INFRA_ERROR"
        assert report["reason_code"] == "HARNESS_SUITE_INFRA_ERROR"
    assert "r1-B/report/endpoints.json" not in {item["path"] for item in report["files"]}


def test_symlinked_required_context_is_infrastructure_error(tmp_path, monkeypatch):
    """必要附件若成為 symlink，列冊不得略過後仍判 PASS。"""
    env = _env(tmp_path)
    original_diff = ab_diff.diff_l15
    context_path = tmp_path / "out" / "stage3-context.json"
    source_path = env.repo / env.m.candidate_context.path
    original_lstat = os.lstat

    def diff_then_replace_context(*args, **kwargs):
        result = original_diff(*args, **kwargs)
        context_path.unlink()
        try:
            context_path.symlink_to(source_path)
        except (OSError, NotImplementedError):
            # Windows 託管 runner 可能沒有建立 symlink 的權限；改以相同 lstat 型別模擬。
            def lstat_as_symlink(path, *lstat_args, **lstat_kwargs):
                if os.path.realpath(os.fsdecode(os.fspath(path))) == os.path.realpath(str(context_path)):
                    actual = original_lstat(source_path)
                    values = list(actual)
                    values[0] = stat.S_IFLNK | stat.S_IMODE(actual.st_mode)
                    return os.stat_result(values)
                return original_lstat(path, *lstat_args, **lstat_kwargs)

            monkeypatch.setattr(os, "lstat", lstat_as_symlink)
        return result

    monkeypatch.setattr(ab_diff, "diff_l15", diff_then_replace_context)
    result = _run(tmp_path, env)
    report = _report(result)
    assert (report["verdict"], report["reason_code"]) == ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR")
    assert "stage3-context.json" not in {item["path"] for item in report["files"]}


def test_required_attachment_hash_failure_is_infrastructure_error(tmp_path, monkeypatch):
    """必要附件無法雜湊不能被列冊為 PASS。"""
    from tools.stage3 import jsonio

    env = _env(tmp_path)
    original_digest = jsonio.sha256_file

    def digest_with_context_failure(path):
        if Path(path).name == "stage3-context.json":
            raise OSError("synthetic required attachment hash failure")
        return original_digest(path)

    monkeypatch.setattr(jsonio, "sha256_file", digest_with_context_failure)
    result = _run(tmp_path, env)
    report = _report(result)
    assert (report["verdict"], report["reason_code"]) == ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR")
    assert "stage3-context.json" not in {item["path"] for item in report["files"]}


@pytest.mark.parametrize("finding", ["product", "safety"])
def test_inventory_interrupt_writes_report_and_preserves_failures(tmp_path, monkeypatch, finding):
    """列冊中斷仍須報告已核實產品 FAIL 或安全違規，並重拋 KeyboardInterrupt。"""
    env = _env(tmp_path, b_product_fail_rounds=(1,) if finding == "product" else ())
    original_collect = ab_diff.collect_side_findings

    if finding == "safety":
        def collect_with_safety(*args, **kwargs):
            result = original_collect(*args, **kwargs)
            if kwargs.get("side") == "b":
                result["safety_violations"].append("b:case:inventory-interrupt-safety")
            return result

        monkeypatch.setattr(ab_diff, "collect_side_findings", collect_with_safety)

    def interrupt_inventory(*_args, **_kwargs):
        raise KeyboardInterrupt

    monkeypatch.setattr(ab_runner, "_output_files", interrupt_inventory)
    with pytest.raises(KeyboardInterrupt):
        _run(tmp_path, env)

    report_path = tmp_path / "out" / "ab-report.json"
    assert report_path.is_file()
    report = json.loads(report_path.read_text(encoding="utf-8"))
    assert report["verdict"] == "FAIL"
    assert any("附件列冊未完成" in note for note in report["notes"])
    if finding == "product":
        assert env.failure_sources("B", 1)
        assert report["product_failures"]
        assert report["safety_violations"] == []
    else:
        assert report["safety_violations"] == ["b:case:inventory-interrupt-safety"]
        assert report["safety_findings"]


def test_context_copy_interrupt_writes_infra_report_and_reraises(tmp_path, monkeypatch):
    """輸出目錄建立後的 context 複製中斷也會由共同收尾出口寫報告。"""
    env = _env(tmp_path)

    def interrupt_copy(*_args, **_kwargs):
        raise KeyboardInterrupt

    monkeypatch.setattr(ab_runner, "_copy_candidate_context", interrupt_copy)
    with pytest.raises(KeyboardInterrupt):
        _run(tmp_path, env)

    report_path = tmp_path / "out" / "ab-report.json"
    assert report_path.is_file()
    report = json.loads(report_path.read_text(encoding="utf-8"))
    assert (report["verdict"], report["reason_code"]) == (
        "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
    )


def test_report_write_failure_is_diagnostic_and_never_returns_pass(tmp_path, monkeypatch):
    """報告原子寫入失敗需明確回報錯誤，不能回傳看似成功的 PASS。"""
    from tools.stage3 import jsonio

    env = _env(tmp_path)

    def fail_write(_path, _text):
        raise OSError("synthetic ab-report write failure")

    monkeypatch.setattr(jsonio, "atomic_write_text", fail_write)
    with pytest.raises(RuntimeError, match="synthetic ab-report write failure"):
        _run(tmp_path, env)


@pytest.mark.parametrize("has_product_fail", [False, True], ids=["infra-candidate", "existing-fail-wins"])
def test_report_oserror_retries_and_writes_infra_candidate(tmp_path, monkeypatch, has_product_fail):
    """報告首次寫入 OSError 也重試；INFRA 候選不得覆蓋既有產品 FAIL。"""
    from tools.stage3 import jsonio

    env = _env(tmp_path, b_product_fail_rounds=(1,) if has_product_fail else ())
    original = jsonio.atomic_write_text
    calls = 0

    def fail_once(path, content):
        nonlocal calls
        calls += 1
        if calls == 1:
            raise OSError("synthetic first report OSError")
        return original(path, content)

    monkeypatch.setattr(jsonio, "atomic_write_text", fail_once)
    result = _run(tmp_path, env)
    assert calls == 2
    report = _report(result)
    expected_verdict = "FAIL" if has_product_fail else "INFRA_ERROR"
    assert report["verdict"] == expected_verdict
    assert result.verdict == expected_verdict
    if has_product_fail:
        assert report["product_failures"]
    else:
        assert report["reason_code"] == "HARNESS_SUITE_INFRA_ERROR"


@pytest.mark.parametrize("phase", ["build", "write"], ids=["report-build", "atomic-write"])
@pytest.mark.parametrize(
    ("finding", "expected_verdict"),
    [("product", "FAIL"), ("safety", "FAIL"), ("none", "ABORTED")],
    ids=["verified-product-fail", "verified-safety-violation", "no-fail"],
)
def test_report_cleanup_interrupt_retries_and_reraises_same_object(
    tmp_path, monkeypatch, phase, finding, expected_verdict,
):
    """報告組裝或原子寫入首次中斷時重試一次，保存已核實失敗並重拋原中斷。"""
    from tools.stage3 import jsonio

    env = _env(tmp_path, b_product_fail_rounds=(1,) if finding == "product" else ())
    if finding == "safety":
        original_collect = ab_diff.collect_side_findings

        def collect_with_safety(*args, **kwargs):
            result = original_collect(*args, **kwargs)
            if kwargs.get("side") == "b":
                result["safety_violations"].append("b:case:report-retry-safety")
            return result

        monkeypatch.setattr(ab_diff, "collect_side_findings", collect_with_safety)

    interruption = KeyboardInterrupt("synthetic first report interruption")
    calls = 0
    if phase == "build":
        original = ab_runner._build_report

        def interrupt_build_once(*args, **kwargs):
            nonlocal calls
            calls += 1
            if calls == 1:
                raise interruption
            return original(*args, **kwargs)

        monkeypatch.setattr(ab_runner, "_build_report", interrupt_build_once)
    else:
        original = jsonio.atomic_write_text

        def interrupt_write_once(*args, **kwargs):
            nonlocal calls
            calls += 1
            if calls == 1:
                raise interruption
            return original(*args, **kwargs)

        monkeypatch.setattr(jsonio, "atomic_write_text", interrupt_write_once)

    with pytest.raises(KeyboardInterrupt) as excinfo:
        _run(tmp_path, env)

    assert excinfo.value is interruption
    assert calls == 2
    report_path = tmp_path / "out" / "ab-report.json"
    assert report_path.is_file()
    report = json.loads(report_path.read_text(encoding="utf-8"))
    assert report["verdict"] == expected_verdict
    if finding == "product":
        assert env.failure_sources("B", 1)
        assert report["product_failures"]
    elif finding == "safety":
        assert report["safety_violations"] == ["b:case:report-retry-safety"]
        assert report["safety_findings"]
    else:
        assert report["product_failures"] == []
        assert report["safety_violations"] == []


@pytest.mark.parametrize("phase", ["build", "write"], ids=["report-build", "atomic-write"])
@pytest.mark.parametrize(
    ("existing_result", "expected_verdict", "expected_reason"),
    [
        ("infra", "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"),
        ("baseline-invalid", "BASELINE_INVALID", "HARNESS_BASELINE_INVALID"),
        ("pass", "ABORTED", "HARNESS_ABORTED"),
    ],
    ids=["preserve-infra", "preserve-baseline-invalid", "pass-becomes-aborted"],
)
def test_report_cleanup_interrupt_merges_by_verdict_precedence(
    tmp_path, monkeypatch, phase, existing_result, expected_verdict, expected_reason,
):
    """收尾 KeyboardInterrupt 是新候選結果，與既有 verdict 依優先序合併。"""
    from tools.stage3 import jsonio

    if existing_result == "infra":
        env = _env(tmp_path, a_functest_rc=5)
    else:
        env = _env(tmp_path)
        if existing_result == "baseline-invalid":
            assert env.product_fail_case is not None
            env.functest.product_fail[("A", 1)] = env.product_fail_case

    interruption = KeyboardInterrupt("synthetic first report interruption")
    calls = 0
    if phase == "build":
        original = ab_runner._build_report

        def interrupt_build_once(*args, **kwargs):
            nonlocal calls
            calls += 1
            if calls == 1:
                raise interruption
            return original(*args, **kwargs)

        monkeypatch.setattr(ab_runner, "_build_report", interrupt_build_once)
    else:
        original = jsonio.atomic_write_text

        def interrupt_write_once(*args, **kwargs):
            nonlocal calls
            calls += 1
            if calls == 1:
                raise interruption
            return original(*args, **kwargs)

        monkeypatch.setattr(jsonio, "atomic_write_text", interrupt_write_once)

    with pytest.raises(KeyboardInterrupt) as excinfo:
        _run(tmp_path, env)

    assert excinfo.value is interruption
    assert calls == 2
    report_path = tmp_path / "out" / "ab-report.json"
    assert report_path.is_file()
    report = json.loads(report_path.read_text(encoding="utf-8"))
    assert (report["verdict"], report["reason_code"]) == (expected_verdict, expected_reason)
    if existing_result == "infra":
        assert (report["rounds"][0]["verdict"], report["rounds"][0]["reason_code"]) == (
            "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
        )
    elif existing_result == "baseline-invalid":
        assert report["baseline_failures"]
        assert (report["rounds"][0]["verdict"], report["rounds"][0]["reason_code"]) == (
            "BASELINE_INVALID", "HARNESS_BASELINE_INVALID",
        )
    else:
        assert (report["rounds"][0]["verdict"], report["rounds"][0]["reason_code"]) == ("PASS", None)


@pytest.mark.parametrize("phase", ["build", "write"], ids=["report-build", "atomic-write"])
def test_report_cleanup_system_exit_preserves_baseline_invalid_and_reraises_same_object(
    tmp_path, monkeypatch, phase,
):
    """收尾 SystemExit 是 INFRA_ERROR 候選，但既有 BASELINE_INVALID 優先且原例外重拋。"""
    from tools.stage3 import jsonio

    env = _env(tmp_path)
    assert env.product_fail_case is not None
    env.functest.product_fail[("A", 1)] = env.product_fail_case

    interruption = SystemExit(42)
    calls = 0
    if phase == "build":
        original = ab_runner._build_report

        def exit_build_once(*args, **kwargs):
            nonlocal calls
            calls += 1
            if calls == 1:
                raise interruption
            return original(*args, **kwargs)

        monkeypatch.setattr(ab_runner, "_build_report", exit_build_once)
    else:
        original = jsonio.atomic_write_text

        def exit_write_once(*args, **kwargs):
            nonlocal calls
            calls += 1
            if calls == 1:
                raise interruption
            return original(*args, **kwargs)

        monkeypatch.setattr(jsonio, "atomic_write_text", exit_write_once)

    with pytest.raises(SystemExit) as excinfo:
        _run(tmp_path, env)

    assert excinfo.value is interruption
    assert excinfo.value.code == 42
    assert calls == 2
    report_path = tmp_path / "out" / "ab-report.json"
    assert report_path.is_file()
    report = json.loads(report_path.read_text(encoding="utf-8"))
    assert (report["verdict"], report["reason_code"]) == (
        "BASELINE_INVALID", "HARNESS_BASELINE_INVALID",
    )
    assert report["baseline_failures"]


@pytest.mark.parametrize("phase", ["build", "write"], ids=["report-build", "atomic-write"])
@pytest.mark.parametrize("kind", ["system-exit", "custom-base-exception"])
def test_report_cleanup_base_exception_retries_then_reraises_same_object(
    tmp_path, monkeypatch, phase, kind,
):
    """收尾重試也失敗時原樣重拋第一次非一般例外物件，且 SystemExit code 不變。"""
    from tools.stage3 import jsonio

    env = _env(tmp_path)
    interruption = SystemExit(42) if kind == "system-exit" else _SyntheticBaseException("synthetic stop")
    calls = 0

    def always_raise(*_args, **_kwargs):
        nonlocal calls
        calls += 1
        raise interruption

    if phase == "build":
        monkeypatch.setattr(ab_runner, "_build_report", always_raise)
    else:
        monkeypatch.setattr(jsonio, "atomic_write_text", always_raise)

    with pytest.raises(type(interruption)) as excinfo:
        _run(tmp_path, env)

    assert excinfo.value is interruption
    assert calls == 2
    if isinstance(interruption, SystemExit):
        assert excinfo.value.code == 42


@pytest.mark.parametrize("phase", ["build", "write"], ids=["report-build", "atomic-write"])
def test_main_base_exception_precedes_report_cleanup_exception(tmp_path, monkeypatch, phase):
    """主執行區非一般例外優先於收尾重試期間發生的例外。"""
    from tools.stage3 import jsonio

    env = _env(tmp_path)
    main_exception = SystemExit(7)
    cleanup_exception = _SyntheticBaseException("synthetic cleanup stop")
    env.runner.raise_on("functest:", main_exception)
    calls = 0

    def fail_cleanup(*_args, **_kwargs):
        nonlocal calls
        calls += 1
        raise cleanup_exception

    if phase == "build":
        monkeypatch.setattr(ab_runner, "_build_report", fail_cleanup)
    else:
        monkeypatch.setattr(jsonio, "atomic_write_text", fail_cleanup)

    with pytest.raises(SystemExit) as excinfo:
        _run(tmp_path, env)

    assert excinfo.value is main_exception
    assert excinfo.value.code == 7
    assert calls == 2


def test_report_build_oserror_retries_and_is_diagnostic(tmp_path, monkeypatch):
    """報告組裝 OSError 依統一規則重試一次，兩次失敗後轉成可診斷 RuntimeError。"""
    env = _env(tmp_path)
    calls = 0

    def fail_build(*_args, **_kwargs):
        nonlocal calls
        calls += 1
        raise OSError("synthetic report build failure")

    monkeypatch.setattr(ab_runner, "_build_report", fail_build)
    with pytest.raises(RuntimeError, match="synthetic report build failure"):
        _run(tmp_path, env)
    assert calls == 2


def test_case_directory_lstat_failure_is_infra_and_preserves_product_fail(tmp_path, monkeypatch):
    """案例目錄 lstat 失敗不能 PASS，且第二次含既有產品 FAIL 的結果仍是 FAIL。"""
    original_lstat = Path.lstat
    original_diff = ab_diff.diff_l15

    def run_with_case_lstat_failure(root: Path, *, product_failure: bool):
        env = _env(root, b_product_fail_rounds=(1,) if product_failure else ())
        injected = False
        case_path = root / "out" / "r1-A" / "report" / env.m.case_ids[0]

        def diff_then_enable(*args, **kwargs):
            nonlocal injected
            result = original_diff(*args, **kwargs)
            injected = True
            return result

        def lstat_with_case_denied(path, *args, **kwargs):
            if injected and os.path.realpath(os.fspath(path)) == os.path.realpath(os.fspath(case_path)):
                raise PermissionError("synthetic case directory access denied")
            return original_lstat(path, *args, **kwargs)

        with monkeypatch.context() as scoped:
            scoped.setattr(ab_diff, "diff_l15", diff_then_enable)
            scoped.setattr(Path, "lstat", lstat_with_case_denied)
            result = _run(root, env)
        return result, _report(result)

    no_fail_root = tmp_path / "no-existing-fail"
    no_fail_result, no_fail_report = run_with_case_lstat_failure(no_fail_root, product_failure=False)
    fail_root = tmp_path / "existing-product-fail"
    fail_result, fail_report = run_with_case_lstat_failure(fail_root, product_failure=True)

    assert (no_fail_result.verdict, no_fail_result.reason_code) == (
        "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
    )
    assert no_fail_report["verdict"] == "INFRA_ERROR"
    assert any("output directory unavailable" in note for note in no_fail_report["notes"])
    assert fail_result.verdict == "FAIL"
    assert fail_report["verdict"] == "FAIL"
    assert fail_report["product_failures"]


def test_output_inventory_traversal_error_is_infrastructure_error(tmp_path, monkeypatch):
    """即使已知附件可讀，輸出列冊遍歷出錯也不得 PASS。"""
    original_walk = os.walk
    env = _env(tmp_path)
    output = (tmp_path / "out").resolve()

    def walk_with_error(*args, **kwargs):
        if os.path.realpath(os.fsdecode(os.fspath(args[0]))) == str(output):
            kwargs["onerror"](PermissionError("synthetic inventory traversal failure"))
        yield from original_walk(*args, **kwargs)

    monkeypatch.setattr(os, "walk", walk_with_error)
    result = _run(tmp_path, env)
    report = _report(result)
    assert (report["verdict"], report["reason_code"]) == ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR")


def test_t7_difference_failure_is_recorded_in_top_level_product_failures(tmp_path, monkeypatch):
    """兩側逐案都 PASS 時，可信 CLI 差異仍要登錄為帶輪次與報告路徑的產品 FAIL。"""
    env = _env(tmp_path)
    case_id = env.m.case_ids[0]
    original_write_run = env.functest._write_run

    def write_run(
        report_dir, run_case_id, run_index, *, side, round_, verdict, behavior, parsed, env, context,
    ):
        run_dir = original_write_run(
            report_dir, run_case_id, run_index, side=side, round_=round_, verdict=verdict,
            behavior=behavior, parsed=parsed, env=env, context=context,
        )
        if side == "B" and run_case_id == case_id:
            cli_path = run_dir / "cli.ndjson"
            lines = cli_path.read_bytes().splitlines(keepends=True)
            cli_path.write_bytes(b"".join(lines) + lines[-1])
            manifest_path = run_dir / "manifest.json"
            manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
            manifest["evidence"]["cli_log"]["sha256"] = hashlib.sha256(cli_path.read_bytes()).hexdigest()
            manifest_path.write_text(json.dumps(manifest, ensure_ascii=False, sort_keys=True) + "\n", encoding="utf-8")
        return run_dir

    monkeypatch.setattr(env.functest, "_write_run", write_run)
    result = _run(tmp_path, env)
    report = _report(result)
    diff = report["rounds"][0]["diff"]
    assert diff["a_cases"][case_id] == "PASS"
    assert diff["b_cases"][case_id] == "PASS"
    assert any(row["kind"] == "call_count" and row["case"] == case_id and row["verified"] is True
               for row in diff["differences"])
    assert report["verdict"] == "FAIL"
    failures = [row for row in report["product_failures"] if row.get("case") == case_id]
    assert len(failures) == 1
    assert failures[0]["round"] == 1
    assert failures[0]["report_ref"] == "r1-B/report"
    source_path = failures[0]["source_ref"].partition("#")[0]
    assert (Path(result.report_path).parent / failures[0]["report_ref"] / source_path).is_file()


def test_tool_revision_taken_once_and_inputs_forwarded(tmp_path, monkeypatch):
    """第 6 項：tool_revision 在第 2 步取一次後固定傳入；trusted_pair_map 原樣轉給 load／verify。"""
    sentinel = {"synthetic": "trusted pair map"}
    loads: list[dict] = []
    verifies: list[dict] = []
    original_load = ab_manifest.load_manifest
    original_verify = ab_manifest.verify_frozen
    env = _env(tmp_path)

    def spy_load(*args, **kwargs):
        loads.append(dict(kwargs))
        return original_load(*args, **{**kwargs, "trusted_pair_map": None})

    def spy_verify(*args, **kwargs):
        verifies.append(dict(kwargs))
        return original_verify(*args, **{**kwargs, "trusted_pair_map": None})

    monkeypatch.setattr(ab_manifest, "load_manifest", spy_load)
    monkeypatch.setattr(ab_manifest, "verify_frozen", spy_verify)
    res = _run(tmp_path, env, trusted_pair_map=sentinel)
    assert res.verdict == "PASS"
    assert loads and all(kwargs.get("trusted_pair_map") is sentinel for kwargs in loads)
    assert len(verifies) == 3  # 第 2 步一次，加上第 5.1 步每側一次
    assert all(kwargs.get("trusted_pair_map") is sentinel for kwargs in verifies)
    assert all(kwargs.get("tool_revision") == env.tool_revision for kwargs in verifies)
    head_queries = [call for call in env.recorded()
                    if call["kind"] == "git" and call["argv"][-3:] == ["rev-parse", "--verify", "HEAD"]]
    assert len(head_queries) == 1


@pytest.mark.parametrize(
    "exception_kind",
    ["runtime-error", "keyboard-interrupt", "system-exit"],
    ids=["general", "keyboard-interrupt", "system-exit"],
)
def test_manifest_load_failure_is_reraised_before_output_or_commands(
    tmp_path, monkeypatch, exception_kind,
):
    """manifest 載入失敗不重讀；例外物件原樣穿出且不產生任何輸出或命令。"""
    env = _env(tmp_path)
    injected = {
        "runtime-error": RuntimeError("manifest load failed"),
        "keyboard-interrupt": KeyboardInterrupt("manifest load interrupted"),
        "system-exit": SystemExit(42),
    }[exception_kind]
    calls = 0

    def fail_load(*_args, **_kwargs):
        nonlocal calls
        calls += 1
        raise injected

    monkeypatch.setattr(ab_manifest, "load_manifest", fail_load)
    with pytest.raises(type(injected)) as excinfo:
        _run(tmp_path, env)

    assert excinfo.value is injected
    if isinstance(injected, SystemExit):
        assert excinfo.value.code == 42
    assert calls == 1
    assert not (tmp_path / "out").exists()
    assert env.recorded() == []
    assert env.runner.calls == []


def test_manifest_load_harness_error_is_not_retried_if_second_read_would_succeed(tmp_path, monkeypatch):
    """首次 manifest 驗證錯誤即拒絕；即使第二次能成功也不再讀取。"""
    env = _env(tmp_path)
    original_load = ab_manifest.load_manifest
    first = HarnessError("HARNESS_MANIFEST_INVALID", "first read rejected")
    calls = 0

    def fail_once_then_succeed(*args, **kwargs):
        nonlocal calls
        calls += 1
        if calls == 1:
            raise first
        return original_load(*args, **kwargs)

    monkeypatch.setattr(ab_manifest, "load_manifest", fail_once_then_succeed)
    with pytest.raises(HarnessError) as excinfo:
        _run(tmp_path, env)

    assert excinfo.value is first
    assert calls == 1
    assert not (tmp_path / "out").exists()
    assert env.recorded() == []
    assert env.runner.calls == []


def test_report_new_keys(tmp_path):
    """第 5、12 項：頂層 stage3_context／files／not_before／harness_identity／notes；每側 round 與 instance_fresh_violations。"""
    env = _env(tmp_path)
    res = _run(tmp_path, env)
    report = _report(res)
    out = Path(res.report_path).parent
    context = report["stage3_context"]
    assert context["sha256"] == env.m.candidate_context.sha256
    assert context["context"] == dict(env.m.candidate_context_doc)
    files = report["files"]
    assert files
    for entry in files:
        relative = Path(entry["path"])
        assert not relative.is_absolute() and ".." not in relative.parts
        assert hashlib.sha256((out / relative).read_bytes()).hexdigest() == entry["sha256"]
    listed = {entry["path"] for entry in files}
    assert any(entry["sha256"] == env.m.candidate_context.sha256 for entry in files)
    assert {"r1-A/report/endpoints.json", "r1-B/report/endpoints.json"} <= listed
    assert report["not_before"] == NOT_BEFORE
    assert report["harness_identity"] == {"platform": "posix", "checked": True, "euid": 1000, "cap_eff": 0}
    for side in report["sides"]:
        assert side["round"] == 1
        assert "instance_fresh_violations" in side and "clean_violations" not in side
        assert side["daemon_status_version"] is None
    assert any("daemon_status_version" in note for note in report["notes"])


def test_verdict_precedence():
    assert ab_runner.VERDICT_PRECEDENCE == ("FAIL", "BASELINE_INVALID", "INFRA_ERROR", "ABORTED", "PASS")


def test_fixture_yaml_parse_cache_isolates_results():
    """測試加速用的 YAML 快取：回傳值互不共享、解析失敗不快取、離開 context 即還原。"""
    import yaml

    before = yaml.safe_load
    text = "a: [1, 2]\n"
    with fakes_suites.yaml_parse_cache():
        first = yaml.safe_load(text)
        first["a"].append(3)
        assert yaml.safe_load(text) == {"a": [1, 2]}
        assert yaml.safe_load(text.encode("utf-8")) == {"a": [1, 2]}
        for _ in range(2):
            with pytest.raises(yaml.YAMLError):
                yaml.safe_load("a: [\n")
    assert yaml.safe_load is before


# ---------------------------------------------------------------- 第 5 輪：例外出口故障注入矩陣


_EXCEPTION_MATRIX_POINTS = (
    pytest.param("context.copy", False, id="context-copy"),
    pytest.param("harness.identity", False, id="harness-identity"),
    pytest.param("release.boot_ticks", False, id="boot-ticks"),
    pytest.param("runner.tool_revision", False, id="tool-revision"),
    pytest.param("manifest.verify_frozen", False, id="verify-frozen-b"),
    pytest.param("manifest.bundle_tree_post_release", True, id="bundle-tree-post-release-b"),
    pytest.param("manifest.runtime_tree_post_release", True, id="runtime-tree-post-release-b"),
    pytest.param("release.default_probe", False, id="default-probe"),
    pytest.param("dut.fresh_instance", False, id="fresh-instance-b"),
    pytest.param("dut.verify_clean", False, id="verify-clean-b"),
    pytest.param("suites.run_side", False, id="run-side-b"),
    pytest.param("suites.verify_run_identity", False, id="verify-identity-b"),
    pytest.param("suites.release_match_paths", True, id="release-paths-b"),
    pytest.param("release.snapshot_from_endpoints", True, id="release-snapshot-b"),
    pytest.param("release.verify_released", True, id="verify-released-b"),
    pytest.param("dut.cleanup_instance", True, id="cleanup-instance-b"),
    pytest.param("manifest.required_cases", True, id="required-cases"),
    pytest.param("verdict.load_registered_changes", True, id="registered-changes"),
    pytest.param("verdict.case_changes", True, id="case-changes"),
    pytest.param("diff.collect_side_findings", True, id="collect-side-findings-b"),
    pytest.param("diff.diff_l15", True, id="diff-l15"),
    pytest.param("verdict.collect_product_failures", True, id="collect-product-failures"),
    pytest.param("verdict.combine", True, id="combine-verdict"),
    pytest.param("runner.run_side_call", True, id="run-side-return-b"),
    pytest.param("inventory.output_files", True, id="output-files"),
    pytest.param("report.build", True, id="build-report"),
    pytest.param("report.dumps", True, id="dumps-report"),
    pytest.param("report.atomic_write", True, id="atomic-write"),
)

_SAFETY_MATRIX_POINTS = (
    "manifest.bundle_tree_post_release",
    "suites.release_match_paths",
    "release.snapshot_from_endpoints",
    "release.verify_released",
    "dut.cleanup_instance",
    "diff.collect_side_findings",
    "inventory.output_files",
)


def _inject_exception_at(monkeypatch, env, point: str, exception: BaseException):
    """在指定接點首次符合輪次／側別條件時拋出同一個例外物件。"""
    from tools.stage3 import ab_verdict, dut_state, jsonio

    state = {"injected": False, "calls": 0}
    b_bundle = Path(env.side("B").bundle_dir).resolve()

    # 重用 fixture 建置時算好的凍結值，避免每格重掃整個假 repo／bundle。
    tree_values = env._exception_matrix_tree_values
    required_values = env._exception_matrix_required_values
    original_bundle_hash = ab_manifest.bundle_tree_sha256
    original_runtime_hash = ab_manifest.runtime_tree_sha256

    def cached_hash(function, key):
        def get(path):
            resolved = Path(path).resolve()
            for side in env.m.sides:
                if resolved == Path(side.bundle_dir).resolve():
                    return tree_values[side.label][key]
            return function(path)
        return get

    monkeypatch.setattr(
        ab_manifest, "bundle_tree_sha256",
        cached_hash(original_bundle_hash, "bundle_tree_sha256"),
    )
    monkeypatch.setattr(
        ab_manifest, "runtime_tree_sha256",
        cached_hash(original_runtime_hash, "runtime_tree_sha256"),
    )
    monkeypatch.setattr(
        ab_manifest,
        "required_cases",
        lambda *_args, **_kwargs: (set(required_values[0]), required_values[1]),
    )
    if point not in {
        "manifest.verify_frozen",
        "manifest.verify_frozen_global",
        "manifest.verify_frozen_a",
    }:
        # 專屬 verify_frozen 格走真實接點；其餘矩陣僅需凍結驗證通過。
        monkeypatch.setattr(ab_manifest, "verify_frozen", lambda *_args, **_kwargs: [])

    def patch_once(module, name, matches=lambda _count, _args, _kwargs: True):
        original = getattr(module, name)

        def wrapped(*args, **kwargs):
            state["calls"] += 1
            if not state["injected"] and matches(state["calls"], args, kwargs):
                state["injected"] = True
                state["recorded_calls_at_injection"] = len(env.recorded())
                raise exception
            return original(*args, **kwargs)

        monkeypatch.setattr(module, name, wrapped)

    if point == "context.copy":
        patch_once(ab_runner, "_copy_candidate_context")
    elif point == "harness.identity":
        patch_once(ab_runner, "_harness_identity")
    elif point == "release.boot_ticks":
        patch_once(release_check, "boot_ticks_now")
    elif point == "runner.tool_revision":
        patch_once(ab_runner, "_tool_revision")
    elif point in {
        "manifest.verify_frozen",
        "manifest.verify_frozen_global",
        "manifest.verify_frozen_a",
    }:
        # 第 1 次是全域檢查，第 2、3 次依序為 A、B 側複驗。
        target_call = {
            "manifest.verify_frozen_global": 1,
            "manifest.verify_frozen_a": 2,
            "manifest.verify_frozen": 3,
        }[point]

        def verify_at_target(count, _args, _kwargs):
            return count == target_call

        original = ab_manifest.verify_frozen
        calls = 0

        def verify_wrapper(*args, **kwargs):
            nonlocal calls
            calls += 1
            if not state["injected"] and verify_at_target(calls, args, kwargs):
                state["injected"] = True
                state["recorded_calls_at_injection"] = len(env.recorded())
                raise exception
            if point == "manifest.verify_frozen":
                return original(*args, **kwargs)
            return []

        monkeypatch.setattr(ab_manifest, "verify_frozen", verify_wrapper)
    elif point in {
        "manifest.bundle_tree_global",
        "manifest.bundle_tree_pre_b",
        "manifest.bundle_tree_post_release",
        "manifest.runtime_tree_post_release",
    }:
        if point == "manifest.bundle_tree_global":
            patch_once(ab_manifest, "bundle_tree_sha256")
            return state
        tree_kind = "bundle" if point.startswith("manifest.bundle") else "runtime"
        name = f"{tree_kind}_tree_sha256"
        target_call = {
            "manifest.bundle_tree_pre_b": 2,
            "manifest.bundle_tree_post_release": 3,
            "manifest.runtime_tree_post_release": 3,
        }[point]
        b_path_calls = 0

        def is_target_b_call(_count, args, _kwargs):
            nonlocal b_path_calls
            if not args or Path(args[0]).resolve() != b_bundle:
                return False
            b_path_calls += 1
            return b_path_calls == target_call

        patch_once(
            ab_manifest,
            name,
            is_target_b_call,
        )
    elif point == "release.default_probe":
        patch_once(release_check, "default_probe")
    elif point == "dut.fresh_instance":
        patch_once(dut_state, "fresh_instance", lambda _count, args, _kwargs: args[1].label == "B")
    elif point == "dut.verify_clean":
        patch_once(dut_state, "verify_clean", lambda _count, args, _kwargs: args[1].side == "B")
    elif point == "suites.run_side":
        patch_once(suites, "run_side", lambda _count, args, _kwargs: args[1].label == "B")
    elif point == "suites.verify_run_identity":
        patch_once(suites, "verify_run_identity", lambda _count, args, _kwargs: args[1].label == "B")
    elif point == "suites.release_match_paths":
        patch_once(suites, "release_match_paths", lambda _count, args, _kwargs: args[1].label == "B")
    elif point == "release.snapshot_from_endpoints":
        patch_once(
            release_check,
            "snapshot_from_endpoints",
            lambda _count, args, _kwargs: bool(args) and "r1-B" in os.fspath(args[0]),
        )
    elif point == "release.verify_released":
        # A 側先呼叫一次，第二次是第一輪 B 側。
        patch_once(release_check, "verify_released", lambda count, _args, _kwargs: count == 2)
    elif point == "dut.cleanup_instance":
        patch_once(dut_state, "cleanup_instance", lambda _count, args, _kwargs: args[0].side == "B")
    elif point == "manifest.required_cases":
        patch_once(ab_manifest, "required_cases")
    elif point == "verdict.load_registered_changes":
        patch_once(ab_verdict, "load_registered_changes")
    elif point == "verdict.case_changes":
        patch_once(ab_verdict, "case_changes")
    elif point == "diff.collect_side_findings":
        patch_once(ab_diff, "collect_side_findings", lambda _count, _args, kwargs: kwargs.get("side") == "b")
    elif point == "diff.diff_l15":
        patch_once(ab_diff, "diff_l15")
    elif point == "verdict.collect_product_failures":
        patch_once(ab_verdict, "collect_product_failures")
    elif point == "verdict.combine":
        patch_once(ab_verdict, "combine")
    elif point == "runner.run_side_call":
        original = ab_runner._run_side

        def wrapped(*args, **kwargs):
            state["calls"] += 1
            result = original(*args, **kwargs)
            if not state["injected"] and args[1] == "B":
                state["injected"] = True
                state["recorded_calls_at_injection"] = len(env.recorded())
                raise exception
            return result

        monkeypatch.setattr(ab_runner, "_run_side", wrapped)
    elif point == "inventory.output_files":
        patch_once(ab_runner, "_output_files")
    elif point == "report.build":
        patch_once(ab_runner, "_build_report")
    elif point == "report.dumps":
        patch_once(jsonio, "dumps_report")
    elif point == "report.atomic_write":
        patch_once(jsonio, "atomic_write_text")
    elif point == "runner.timestamp_side_end":
        original = ab_runner._timestamp

        def timestamp_wrapper(*args, **kwargs):
            state["calls"] += 1
            if not state["injected"] and state["calls"] == 3:
                state["injected"] = True
                state["recorded_calls_at_injection"] = len(env.recorded())
                raise exception
            return original(*args, **kwargs)

        monkeypatch.setattr(ab_runner, "_timestamp", timestamp_wrapper)
    else:
        raise AssertionError(f"unknown fault point: {point}")
    return state


def _install_cleanup_spies(monkeypatch):
    from tools.stage3 import dut_state

    created: list[tuple[str, int]] = []
    released: list[int] = []
    cleaned: list[tuple[str, int]] = []
    original_fresh = dut_state.fresh_instance
    original_release = release_check.verify_released
    original_cleanup = dut_state.cleanup_instance

    def fresh(*args, **kwargs):
        instance = original_fresh(*args, **kwargs)
        created.append((instance.side, instance.round))
        return instance

    def verify_released(*args, **kwargs):
        released.append(len(released) + 1)
        return original_release(*args, **kwargs)

    def cleanup(instance):
        cleaned.append((instance.side, instance.round))
        return original_cleanup(instance)

    monkeypatch.setattr(dut_state, "fresh_instance", fresh)
    monkeypatch.setattr(release_check, "verify_released", verify_released)
    monkeypatch.setattr(dut_state, "cleanup_instance", cleanup)
    return created, released, cleaned


@pytest.fixture(scope="module")
def _exception_product_env(tmp_path_factory):
    env = _env(tmp_path_factory.mktemp("stage3-ab-exception-product"), b_product_fail_rounds=(1,))
    _prepare_exception_matrix_env(env)
    return env


@pytest.fixture(scope="module")
def _exception_safety_env(tmp_path_factory):
    env = _env(tmp_path_factory.mktemp("stage3-ab-exception-safety"))
    _prepare_exception_matrix_env(env)
    return env


def _prepare_exception_matrix_env(env):
    tree_values = {}
    for side in env.m.sides:
        tree_values[side.label] = {
            "bundle_tree_sha256": ab_manifest.bundle_tree_sha256(side.bundle_dir),
            "runtime_tree_sha256": ab_manifest.runtime_tree_sha256(side.bundle_dir),
        }
    with env.frozen_checks():
        required_values = ab_manifest.required_cases(env.m, repo_root=env.repo)
    env._exception_matrix_tree_values = tree_values
    env._exception_matrix_required_values = required_values


def _run_without_probe(tmp_path, env):
    """只供 default_probe 接點測試；其餘矩陣維持共用的 recording probe。"""
    clock = fakes.FakeClock()
    with env.frozen_checks():
        return ab_runner.run_ab(
            env.manifest,
            out_dir=tmp_path / "out",
            repo_root=env.repo,
            run=env.runner,
            spawn=env.runner.spawn,
            probe=None,
            clock=clock.now,
            sleep=clock.sleep,
            now=clock.iso,
        )


@pytest.mark.parametrize(("point", "after_identity"), _EXCEPTION_MATRIX_POINTS)
@pytest.mark.parametrize("exception_kind", ["keyboard-interrupt", "system-exit", "runtime-error"])
def test_exception_exit_matrix_preserves_report_failures_and_cleanup(
    tmp_path, monkeypatch, _exception_product_env, point, after_identity, exception_kind,
):
    """單次故障逐一穿過 runner 接點，檢查報告、已核實 FAIL 與實例收尾。"""
    env = _exception_product_env
    injected = {
        "keyboard-interrupt": KeyboardInterrupt("matrix interruption"),
        "system-exit": SystemExit(42),
        "runtime-error": RuntimeError("matrix runtime failure"),
    }[exception_kind]
    created, released, cleaned = _install_cleanup_spies(monkeypatch)
    state = _inject_exception_at(monkeypatch, env, point, injected)
    report_path = tmp_path / "out" / "ab-report.json"

    if exception_kind == "runtime-error":
        result = _run_without_probe(tmp_path, env) if point == "release.default_probe" else _run(tmp_path, env)
    else:
        with pytest.raises(type(injected)) as excinfo:
            if point == "release.default_probe":
                _run_without_probe(tmp_path, env)
            else:
                _run(tmp_path, env)
        assert excinfo.value is injected
        if isinstance(injected, SystemExit):
            assert excinfo.value.code == 42
        result = None

    assert state["injected"], point
    assert report_path.is_file(), point
    report = json.loads(report_path.read_text(encoding="utf-8"))
    if result is not None:
        assert (result.verdict, result.reason_code) == (report["verdict"], report["reason_code"])

    if after_identity:
        assert report["verdict"] == "FAIL", (point, report["verdict"], report["reason_code"])
        expected = env.failure_sources("B", 1)
        assert expected
        for failure in expected:
            matches = [row for row in report["product_failures"] if
                row.get("side") == "b"
                and row.get("case") == failure["case"]
                and row.get("source_ref") == failure["source_ref"]
                and row.get("round") == 1
            ]
            assert len(matches) == 1, (point, failure, matches)
    else:
        assert report["verdict"] not in {"PASS", "FAIL"}, (point, report["verdict"])
        assert not any(row.get("side") == "b" and row.get("round") == 1
                       for row in report["product_failures"]), point
        assert all(row.get("unverified_reason") for row in report["unverified_failures"]
                   if row.get("side") == "b" and row.get("round") == 1)

    b_side_points = {
        "manifest.verify_frozen", "dut.fresh_instance", "dut.verify_clean", "suites.run_side",
        "suites.verify_run_identity", "suites.release_match_paths", "release.snapshot_from_endpoints",
        "release.verify_released", "dut.cleanup_instance", "diff.collect_side_findings",
        "runner.run_side_call", "manifest.bundle_tree_post_release", "manifest.runtime_tree_post_release",
    }
    if point in b_side_points:
        b_side = next((side for side in report["sides"] if side["label"] == "B" and side["round"] == 1), None)
        assert b_side is not None, point
        assert b_side["started_at"] and b_side["finished_at"], point

    release_point = point in {
        "suites.release_match_paths", "release.snapshot_from_endpoints", "release.verify_released",
    }
    cleanup_point = point == "dut.cleanup_instance"
    assert all(key in cleaned or (key[0] == "B" and cleanup_point)
               for key in created), (point, created, cleaned)
    created_a = sum(label == "A" for label, _round in created)
    created_b = sum(label == "B" for label, _round in created)
    assert len(released) >= created_a + (created_b if not release_point else 0), (point, created, released)


_PREFLIGHT_EXCEPTION_POINTS = (
    pytest.param("manifest.verify_frozen_global", id="verify-frozen-global"),
    pytest.param("manifest.verify_frozen_a", id="verify-frozen-a"),
    pytest.param("manifest.bundle_tree_global", id="global-tree-hash"),
    pytest.param("manifest.bundle_tree_pre_b", id="b-side-pre-run-tree-hash"),
    pytest.param("runner.timestamp_side_end", id="side-finished-timestamp"),
)


def _assert_no_runner_commands_since_injection(env, state):
    assert "recorded_calls_at_injection" in state
    assert len(env.recorded()) == state["recorded_calls_at_injection"]
    assert len(env.runner.calls) == state["recorded_calls_at_injection"]


@pytest.mark.parametrize("point", _PREFLIGHT_EXCEPTION_POINTS)
@pytest.mark.parametrize("exception_kind", ["runtime-error", "keyboard-interrupt", "system-exit"])
def test_pre_identity_exception_exit_matrix_is_fail_closed(
    tmp_path, monkeypatch, _exception_product_env, point, exception_kind,
):
    """全域／A 側凍結、tree hash 與側別時間戳三種例外均不得導致 PASS／FAIL。"""
    env = _exception_product_env
    injected = {
        "runtime-error": RuntimeError(f"{point} general failure"),
        "keyboard-interrupt": KeyboardInterrupt(f"{point} interrupted"),
        "system-exit": SystemExit(42),
    }[exception_kind]
    created, released, cleaned = _install_cleanup_spies(monkeypatch)
    suite_calls = []
    original_run_side = suites.run_side

    def track_suite_call(*args, **kwargs):
        suite_calls.append((args[1].label, args[2].round))
        return original_run_side(*args, **kwargs)

    monkeypatch.setattr(suites, "run_side", track_suite_call)
    state = _inject_exception_at(monkeypatch, env, point, injected)
    report_path = tmp_path / "out" / "ab-report.json"

    if exception_kind == "runtime-error":
        result = _run(tmp_path, env)
    else:
        with pytest.raises(type(injected)) as excinfo:
            _run(tmp_path, env)
        assert excinfo.value is injected
        if isinstance(injected, SystemExit):
            assert excinfo.value.code == 42
        result = None

    assert state["injected"], point
    _assert_no_runner_commands_since_injection(env, state)
    assert report_path.is_file(), point
    report = json.loads(report_path.read_text(encoding="utf-8"))
    if result is not None:
        assert (report["verdict"], report["reason_code"]) == (result.verdict, result.reason_code)
    assert report["verdict"] not in {"PASS", "FAIL"}, (point, report["verdict"])
    assert not report["product_failures"]
    assert not report["safety_findings"]
    assert all(key in cleaned for key in created), (point, created, cleaned)
    assert len(released) >= len(created), (point, created, released)
    expected_sides = [("A", 1)] if point in {
        "manifest.bundle_tree_pre_b", "runner.timestamp_side_end",
    } else []
    assert suite_calls == expected_sides, (point, suite_calls)
    assert not any(label == "B" for label, _round in created), (point, created)


@pytest.mark.parametrize(
    ("position", "use_reverify"),
    [
        ("a-suite-entry", False),
        ("before-b", False),
        ("reverify-first-suite-entry", True),
    ],
    ids=["first-round-a-suite-entry", "before-first-round-b", "reverify-round-b-suite-entry"],
)
@pytest.mark.parametrize("exception_kind", ["keyboard-interrupt", "system-exit"])
def test_non_general_exception_stops_all_later_sides_and_rounds(
    tmp_path, monkeypatch, position, use_reverify, exception_kind,
):
    """側內、側間與複驗輪中斷後，只完成既有實例收尾且不再送出 runner 命令。"""
    env = _env(
        tmp_path,
        reverify=use_reverify,
        b_product_fail_rounds=(1,) if use_reverify else (),
    )
    _prepare_exception_matrix_env(env)
    injected = (
        KeyboardInterrupt(f"stop at {position}")
        if exception_kind == "keyboard-interrupt"
        else SystemExit(42)
    )
    created, released, cleaned = _install_cleanup_spies(monkeypatch)
    suite_calls = []
    original_tracked_suite = suites.run_side

    def track_suite(*args, **kwargs):
        suite_calls.append((args[1].label, args[2].round))
        return original_tracked_suite(*args, **kwargs)

    monkeypatch.setattr(suites, "run_side", track_suite)
    state = {
        "injected": False,
        "recorded_calls_at_injection": None,
        "suite_calls_at_injection": None,
        "created_at_injection": None,
    }

    def mark_injection():
        state["injected"] = True
        state["recorded_calls_at_injection"] = len(env.recorded())
        state["suite_calls_at_injection"] = len(suite_calls)
        state["created_at_injection"] = len(created)

    if position in {"a-suite-entry", "reverify-first-suite-entry"}:
        original = suites.run_side

        def interrupt_suite(*args, **kwargs):
            side = args[1]
            instance = args[2]
            target = (
                position == "a-suite-entry" and side.label == "A" and instance.round == 1
            ) or (
                position == "reverify-first-suite-entry" and side.label == "B" and instance.round == 2
            )
            if target and not state["injected"]:
                suite_calls.append((side.label, instance.round))
                mark_injection()
                raise injected
            return original(*args, **kwargs)

        monkeypatch.setattr(suites, "run_side", interrupt_suite)
    else:
        original = ab_runner._run_side

        def interrupt_before_b(*args, **kwargs):
            result = original(*args, **kwargs)
            if args[1] == "A" and args[2] == 1 and not state["injected"]:
                mark_injection()
                raise injected
            return result

        monkeypatch.setattr(ab_runner, "_run_side", interrupt_before_b)

    with pytest.raises(type(injected)) as excinfo:
        _run(tmp_path, env)
    assert excinfo.value is injected
    if isinstance(injected, SystemExit):
        assert excinfo.value.code == 42
    assert state["injected"]
    _assert_no_runner_commands_since_injection(env, state)
    assert len(suite_calls) == state["suite_calls_at_injection"], suite_calls
    assert len(created) == state["created_at_injection"], created

    report_path = tmp_path / "out" / "ab-report.json"
    assert report_path.is_file()
    report = json.loads(report_path.read_text(encoding="utf-8"))
    sides = report["sides"]
    if position == "a-suite-entry":
        assert [(row["label"], row["round"]) for row in sides] == [("A", 1)]
        assert suite_calls == [("A", 1)]
    elif position == "before-b":
        assert [(row["label"], row["round"]) for row in sides] == [("A", 1)]
        assert suite_calls == [("A", 1)]
    else:
        assert not any(row["round"] > 2 for row in sides)
        assert not any(row["label"] == "A" and row["round"] == 2 for row in sides)
        assert suite_calls == [("A", 1), ("B", 1), ("B", 2)]
        assert report["verdict"] == "FAIL"
        assert any(row.get("side") == "b" and row.get("round") == 1
                   for row in report["product_failures"])

    assert all(key in cleaned for key in created), (position, created, cleaned)
    assert len(released) >= len(created), (position, created, released)


@pytest.mark.parametrize("identity_verified", [False, True], ids=["unverified-a", "verified-a"])
def test_collect_findings_interrupt_on_first_or_retry_stops_before_b(
    tmp_path, monkeypatch, identity_verified,
):
    """首次或重試收到 KeyboardInterrupt 時原物件重拋，A 收尾完成且不啟動 B。"""
    env = _env(tmp_path)
    created, released, cleaned = _install_cleanup_spies(monkeypatch)
    suite_calls = []
    original_suite = suites.run_side

    def track_suite(*args, **kwargs):
        suite_calls.append((args[1].label, args[2].round))
        return original_suite(*args, **kwargs)

    monkeypatch.setattr(suites, "run_side", track_suite)
    if not identity_verified:
        monkeypatch.setattr(suites, "verify_run_identity", lambda *_args, **_kwargs: ["synthetic identity mismatch"])
    interruption = KeyboardInterrupt("collect findings interrupted")
    original_collect = ab_diff.collect_side_findings
    calls = 0
    state = {"injected": False, "recorded_calls_at_injection": None, "suite_calls_at_injection": None,
             "created_at_injection": None}

    def interrupt_collect(*args, **kwargs):
        nonlocal calls
        if kwargs.get("side") == "a":
            calls += 1
            if not identity_verified and calls == 1:
                state["injected"] = True
                state["recorded_calls_at_injection"] = len(env.recorded())
                state["suite_calls_at_injection"] = len(suite_calls)
                state["created_at_injection"] = len(created)
                raise interruption
            if identity_verified and calls == 1:
                raise RuntimeError("first collect attempt failed")
            if identity_verified and calls == 2:
                state["injected"] = True
                state["recorded_calls_at_injection"] = len(env.recorded())
                state["suite_calls_at_injection"] = len(suite_calls)
                state["created_at_injection"] = len(created)
                raise interruption
        result = original_collect(*args, **kwargs)
        if not identity_verified and kwargs.get("side") == "a":
            result["failures"].append({
                "side": "a",
                "case": env.m.case_ids[0],
                "source_ref": "synthetic/unverified-failure.json",
                "reason": "synthetic unverified product failure",
                "round": 1,
                "report_ref": "r1-A/report",
            })
        return result

    monkeypatch.setattr(ab_diff, "collect_side_findings", interrupt_collect)
    with pytest.raises(KeyboardInterrupt) as excinfo:
        _run(tmp_path, env)
    assert excinfo.value is interruption
    assert state["injected"]
    _assert_no_runner_commands_since_injection(env, state)
    assert len(suite_calls) == state["suite_calls_at_injection"], suite_calls
    assert len(created) == state["created_at_injection"], created
    report_path = tmp_path / "out" / "ab-report.json"
    assert report_path.is_file()
    report = json.loads(report_path.read_text(encoding="utf-8"))
    assert not any(row["label"] == "B" for row in report["sides"])
    assert not any(row.get("side") == "a" for row in report["baseline_failures"])
    assert not any(row.get("side") == "a" for row in report["product_failures"])
    assert suite_calls == [("A", 1)]
    if not identity_verified:
        assert any(
            row.get("source_ref") == "synthetic/unverified-failure.json"
            and row.get("unverified_reason")
            for row in report["unverified_failures"]
        )
    assert all(key in cleaned for key in created), (created, cleaned)
    assert len(released) >= len(created), (created, released)


def test_unverified_collect_system_exit_is_reraised_and_stops_before_b(tmp_path, monkeypatch):
    """未驗證側收集器收到單次 SystemExit 時不得吞掉或升格其來源。"""
    env = _env(tmp_path)
    monkeypatch.setattr(suites, "verify_run_identity", lambda *_args, **_kwargs: ["synthetic identity mismatch"])
    created, released, cleaned = _install_cleanup_spies(monkeypatch)
    suite_calls = []
    original_suite = suites.run_side

    def track_suite(*args, **kwargs):
        suite_calls.append((args[1].label, args[2].round))
        return original_suite(*args, **kwargs)

    monkeypatch.setattr(suites, "run_side", track_suite)
    exit_error = SystemExit(42)
    original_collect = ab_diff.collect_side_findings
    state = {"injected": False, "recorded_calls_at_injection": None, "suite_calls_at_injection": None,
             "created_at_injection": None}

    def exit_collect(*args, **kwargs):
        if kwargs.get("side") == "a" and not state["injected"]:
            state["injected"] = True
            state["recorded_calls_at_injection"] = len(env.recorded())
            state["suite_calls_at_injection"] = len(suite_calls)
            state["created_at_injection"] = len(created)
            raise exit_error
        result = original_collect(*args, **kwargs)
        if kwargs.get("side") == "a":
            result["failures"].append({
                "side": "a", "case": env.m.case_ids[0],
                "source_ref": "synthetic/unverified-exit-failure.json",
                "reason": "synthetic unverified product failure", "round": 1,
                "report_ref": "r1-A/report",
            })
        return result

    monkeypatch.setattr(ab_diff, "collect_side_findings", exit_collect)
    with pytest.raises(SystemExit) as excinfo:
        _run(tmp_path, env)
    assert excinfo.value is exit_error and excinfo.value.code == 42
    assert state["injected"]
    _assert_no_runner_commands_since_injection(env, state)
    assert len(suite_calls) == state["suite_calls_at_injection"] == 1, suite_calls
    assert len(created) == state["created_at_injection"], created
    report_path = tmp_path / "out" / "ab-report.json"
    assert report_path.is_file()
    report = json.loads(report_path.read_text(encoding="utf-8"))
    assert not any(row["label"] == "B" for row in report["sides"])
    assert not any(row.get("side") == "a" for row in report["product_failures"])
    assert suite_calls == [("A", 1)]
    assert all(key in cleaned for key in created), (created, cleaned)
    assert len(released) >= len(created), (created, released)


@pytest.mark.parametrize(
    "point",
    ["collect", "build", "dumps", "atomic-write"],
    ids=["collect-side-findings", "build-report", "dumps-report", "atomic-write"],
)
@pytest.mark.parametrize("first_failure", ["general", "non-general"], ids=["exception-then-interrupt", "interrupt-then-exception"])
def test_retry_dual_failure_reraises_non_general_and_stops(
    tmp_path, monkeypatch, point, first_failure,
):
    """重試接點的兩種雙故障順序都保留原非一般例外，且不再啟動 runner 步驟。"""
    from tools.stage3 import jsonio

    env = _env(tmp_path)
    interruption = KeyboardInterrupt(f"{point} retry interrupted")
    errors = (
        [RuntimeError(f"{point} first ordinary failure"), interruption]
        if first_failure == "general"
        else [interruption, RuntimeError(f"{point} second ordinary failure")]
    )
    state = {"calls": 0, "recorded_calls_at_injection": None}

    def fail_twice(original, *, target_a_collection=False):
        def wrapped(*args, **kwargs):
            target = not target_a_collection or kwargs.get("side") == "a"
            if target and state["calls"] < 2:
                if state["recorded_calls_at_injection"] is None:
                    state["recorded_calls_at_injection"] = len(env.recorded())
                error = errors[state["calls"]]
                state["calls"] += 1
                raise error
            return original(*args, **kwargs)
        return wrapped

    if point == "collect":
        original = ab_diff.collect_side_findings
        monkeypatch.setattr(ab_diff, "collect_side_findings", fail_twice(original, target_a_collection=True))
    elif point == "build":
        monkeypatch.setattr(ab_runner, "_build_report", fail_twice(ab_runner._build_report))
    elif point == "dumps":
        monkeypatch.setattr(jsonio, "dumps_report", fail_twice(jsonio.dumps_report))
    else:
        monkeypatch.setattr(jsonio, "atomic_write_text", fail_twice(jsonio.atomic_write_text))

    created, released, cleaned = _install_cleanup_spies(monkeypatch)
    with pytest.raises(KeyboardInterrupt) as excinfo:
        _run(tmp_path, env)
    assert excinfo.value is interruption
    assert state["calls"] == 2
    _assert_no_runner_commands_since_injection(env, {
        "recorded_calls_at_injection": state["recorded_calls_at_injection"],
    })
    if point == "collect":
        report_path = tmp_path / "out" / "ab-report.json"
        assert report_path.is_file()
        report = json.loads(report_path.read_text(encoding="utf-8"))
        assert not any(row["label"] == "B" for row in report["sides"])
    else:
        # 報告兩次都失敗時依 plan 已知限制，不要求 ab-report.json 存在。
        assert not (tmp_path / "out" / "ab-report.json").exists()
    assert all(key in cleaned for key in created), (point, created, cleaned)
    assert len(released) >= len(created), (point, created, released)


@pytest.mark.parametrize("point", _SAFETY_MATRIX_POINTS)
def test_verified_safety_failure_survives_system_exit_matrix(
    tmp_path, monkeypatch, _exception_safety_env, point,
):
    """SystemExit 於已核實安全違規前後發生時，檢查 FAIL 保全與報告收尾。"""
    env = _exception_safety_env
    original_collect = ab_diff.collect_side_findings

    def collect_with_safety(*args, **kwargs):
        result = original_collect(*args, **kwargs)
        if kwargs.get("side") == "b":
            result["safety_violations"].append("b:matrix-case:matrix-safety")
        return result

    monkeypatch.setattr(ab_diff, "collect_side_findings", collect_with_safety)
    injected = SystemExit(42)
    created, released, cleaned = _install_cleanup_spies(monkeypatch)
    state = _inject_exception_at(monkeypatch, env, point, injected)

    with pytest.raises(SystemExit) as excinfo:
        _run(tmp_path, env)
    assert excinfo.value is injected and excinfo.value.code == 42
    assert state["injected"]
    report_path = tmp_path / "out" / "ab-report.json"
    assert report_path.is_file()
    report = json.loads(report_path.read_text(encoding="utf-8"))
    assert report["verdict"] == "FAIL", (point, report["verdict"], report["reason_code"])
    assert "b:matrix-case:matrix-safety" in report["safety_violations"]
    assert any(row.get("token") == "b:matrix-case:matrix-safety" and row.get("round") == 1
               for row in report["safety_findings"])

    assert all(key in cleaned or (key[0] == "B" and point == "dut.cleanup_instance")
               for key in created), (point, created, cleaned)
    release_point = point in {
        "suites.release_match_paths", "release.snapshot_from_endpoints", "release.verify_released",
    }
    created_a = sum(label == "A" for label, _round in created)
    created_b = sum(label == "B" for label, _round in created)
    assert len(released) >= created_a + (created_b if not release_point else 0), (point, created, released)


def test_comparison_interrupt_does_not_mask_attachment_inventory_infra(tmp_path, monkeypatch):
    """比較中斷與附件列冊錯誤是獨立候選，INFRA 優先於 ABORTED。"""
    env = _env(tmp_path)
    interruption = KeyboardInterrupt("comparison interrupted")

    def interrupt_diff(*_args, **_kwargs):
        raise interruption

    def fail_inventory(*_args, **_kwargs):
        raise PermissionError("synthetic endpoints inventory failure")

    monkeypatch.setattr(ab_diff, "diff_l15", interrupt_diff)
    monkeypatch.setattr(ab_runner, "_output_files", fail_inventory)
    with pytest.raises(KeyboardInterrupt) as excinfo:
        _run(tmp_path, env)
    assert excinfo.value is interruption
    report_path = tmp_path / "out" / "ab-report.json"
    assert report_path.is_file()
    report = json.loads(report_path.read_text(encoding="utf-8"))
    assert (report["verdict"], report["reason_code"]) == (
        "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
    )
    assert any("附件列冊未完成" in note for note in report["notes"])


def _patch_cached_r7_inputs(monkeypatch, env, *, drift_side=None):
    """讓多事件矩陣共用假 repo 的凍結值，只在指定側注入釋放後漂移。"""
    monkeypatch.setattr(ab_manifest, "verify_frozen", lambda *_args, **_kwargs: [])
    required_values = env._exception_matrix_required_values
    monkeypatch.setattr(
        ab_manifest,
        "required_cases",
        lambda *_args, **_kwargs: (set(required_values[0]), required_values[1]),
    )
    original_bundle = ab_manifest.bundle_tree_sha256
    original_runtime = ab_manifest.runtime_tree_sha256
    bundle_calls: dict[str, int] = {}

    def bundle_hash(path):
        resolved = Path(path).resolve()
        for side in env.m.sides:
            side_root = Path(side.bundle_dir).resolve()
            if resolved == side_root:
                value = env._exception_matrix_tree_values[side.label]["bundle_tree_sha256"]
                bundle_calls[side.label] = bundle_calls.get(side.label, 0) + 1
                if side.label == drift_side and bundle_calls[side.label] == 3:
                    return "e" * 64
                return value
        return original_bundle(path)

    def runtime_hash(path):
        resolved = Path(path).resolve()
        for side in env.m.sides:
            if resolved == Path(side.bundle_dir).resolve():
                return env._exception_matrix_tree_values[side.label]["runtime_tree_sha256"]
        return original_runtime(path)

    monkeypatch.setattr(ab_manifest, "bundle_tree_sha256", bundle_hash)
    monkeypatch.setattr(ab_manifest, "runtime_tree_sha256", runtime_hash)


def _mark_r7_injection(state, env, suite_calls, created):
    state["injected"] = True
    state["recorded_calls_at_injection"] = len(env.recorded())
    state["suite_calls_at_injection"] = len(suite_calls)
    state["created_at_injection"] = len(created)


def _inject_r7_collect_interrupt(monkeypatch, env, target_side, interruption, state):
    original = ab_diff.collect_side_findings

    def collect(*args, **kwargs):
        result = original(*args, **kwargs)
        if kwargs.get("side") == target_side.lower() and not state["injected"]:
            state["calls"] = state.get("calls", 0) + 1
            if state["calls"] == 1:
                state["recorded_calls_at_injection"] = len(env.recorded())
                state["suite_calls_at_injection"] = len(state["suite_calls"])
                state["created_at_injection"] = len(state["created"])
                state["injected"] = True
                raise interruption
        return result

    monkeypatch.setattr(ab_diff, "collect_side_findings", collect)


@pytest.mark.parametrize(
    ("failure", "expected_reason"),
    [
        ("cleanup-violation", "HARNESS_RELEASE_UNCONFIRMED"),
        ("release-unconfirmed", "HARNESS_RELEASE_UNCONFIRMED"),
        ("post-release-drift", "HARNESS_MANIFEST_DRIFT"),
    ],
)
@pytest.mark.parametrize("target_side", ["A", "B"], ids=["no-existing-fail", "verified-b-fail"])
def test_r7_01_abort_and_later_release_events_merge_by_precedence(
    tmp_path, monkeypatch, _exception_safety_env, _exception_product_env,
    target_side, failure, expected_reason,
):
    """中斷與後續獨立釋放事件各自形成候選；已驗證 B FAIL 維持最高優先序。"""
    from tools.stage3 import dut_state

    env = _exception_product_env if target_side == "B" else _exception_safety_env
    interruption = KeyboardInterrupt(f"R7-01 {failure} {target_side}")
    _patch_cached_r7_inputs(monkeypatch, env, drift_side=target_side if failure == "post-release-drift" else None)
    created, released, cleaned = _install_cleanup_spies(monkeypatch)
    suite_calls = []
    state = {"injected": False, "suite_calls": suite_calls, "created": created}
    original_suite = suites.run_side

    def track_suite(*args, **kwargs):
        suite_calls.append((args[1].label, args[2].round))
        return original_suite(*args, **kwargs)

    monkeypatch.setattr(suites, "run_side", track_suite)

    if failure == "cleanup-violation":
        original_snapshot = release_check.snapshot_from_endpoints

        def interrupt_snapshot(path, *args, **kwargs):
            if f"r1-{target_side}" in os.fspath(path) and not state["injected"]:
                _mark_r7_injection(state, env, suite_calls, created)
                raise interruption
            return original_snapshot(path, *args, **kwargs)

        monkeypatch.setattr(release_check, "snapshot_from_endpoints", interrupt_snapshot)
        original_cleanup = dut_state.cleanup_instance

        def cleanup_with_violation(instance):
            result = original_cleanup(instance)
            if instance.side == target_side and instance.round == 1:
                return ["synthetic cleanup violation"]
            return result

        monkeypatch.setattr(dut_state, "cleanup_instance", cleanup_with_violation)
    else:
        _inject_r7_collect_interrupt(monkeypatch, env, target_side, interruption, state)
        state["suite_calls"] = suite_calls
        state["created"] = created
        if failure == "release-unconfirmed":
            original_verify = release_check.verify_released
            target_path = os.path.realpath(str(env.side(target_side).daemon_exe))

            def verify_unconfirmed(snapshot, *args, **kwargs):
                result = original_verify(snapshot, *args, **kwargs)
                if target_path in snapshot.match_paths:
                    return type(result)(False, result.checks, result.elapsed_s)
                return result

            monkeypatch.setattr(release_check, "verify_released", verify_unconfirmed)

    with pytest.raises(KeyboardInterrupt) as excinfo:
        _run(tmp_path, env)
    assert excinfo.value is interruption
    assert state["injected"]
    _assert_no_runner_commands_since_injection(env, state)
    assert len(suite_calls) == state["suite_calls_at_injection"]
    assert len(created) == state["created_at_injection"]
    assert all(key in cleaned for key in created)
    assert len(released) >= len(created) - (1 if failure == "cleanup-violation" else 0)

    report_path = tmp_path / "out" / "ab-report.json"
    assert report_path.is_file()
    report = json.loads(report_path.read_text(encoding="utf-8"))
    expected_verdict = "FAIL" if target_side == "B" else "INFRA_ERROR"
    expected_reason = "HARNESS_ABORTED" if target_side == "B" else expected_reason
    assert (report["verdict"], report["reason_code"]) == (expected_verdict, expected_reason)
    side_report = next(row for row in report["sides"] if row["label"] == target_side)
    assert side_report["abort_code"] == "HARNESS_ABORTED"
    assert side_report["release"]["released"] is (failure == "post-release-drift")
    if failure == "cleanup-violation":
        assert side_report["cleanup_violations"] == ["synthetic cleanup violation"]
    else:
        assert side_report["cleanup_violations"] == []
    if target_side == "A":
        assert not any(row["label"] == "B" for row in report["sides"])
        assert not any(row["round"] > 1 for row in report["sides"])
    else:
        assert not any(row["round"] > 1 for row in report["sides"])
        expected = env.failure_sources("B", 1)
        assert expected
        for failure_row in expected:
            row = next(item for item in report["product_failures"]
                       if item.get("round") == 1 and item.get("side") == "b"
                       and item.get("case") == failure_row["case"]
                       and item.get("source_ref") == failure_row["source_ref"])
            source = report_path.parent / row["report_ref"] / row["source_ref"]
            assert json.loads(source.read_text(encoding="utf-8"))["verdict"] == "FAIL"


def test_r7_01_system_exit_with_cleanup_violation_is_infra_and_reraised(tmp_path, monkeypatch,
                                                                         _exception_safety_env):
    """SystemExit 與後續 cleanup violation 均留下候選，最後重拋 SystemExit 原物件。"""
    from tools.stage3 import dut_state

    env = _exception_safety_env
    _patch_cached_r7_inputs(monkeypatch, env)
    exit_error = SystemExit(42)
    created, released, cleaned = _install_cleanup_spies(monkeypatch)
    state = {"injected": False}
    original_snapshot = release_check.snapshot_from_endpoints
    original_cleanup = dut_state.cleanup_instance

    def exit_snapshot(path, *args, **kwargs):
        if "r1-A" in os.fspath(path) and not state["injected"]:
            state["injected"] = True
            raise exit_error
        return original_snapshot(path, *args, **kwargs)

    def cleanup_violation(instance):
        result = original_cleanup(instance)
        return ["synthetic cleanup violation"] if instance.side == "A" else result

    monkeypatch.setattr(release_check, "snapshot_from_endpoints", exit_snapshot)
    monkeypatch.setattr(dut_state, "cleanup_instance", cleanup_violation)
    with pytest.raises(SystemExit) as excinfo:
        _run(tmp_path, env)
    assert excinfo.value is exit_error and excinfo.value.code == 42
    assert state["injected"]
    assert all(key in cleaned for key in created)
    report = json.loads((tmp_path / "out" / "ab-report.json").read_text(encoding="utf-8"))
    assert (report["verdict"], report["reason_code"]) == (
        "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
    )
    assert report["sides"][0]["release"]["released"] is False
    assert report["sides"][0]["cleanup_violations"] == ["synthetic cleanup violation"]
    assert len(released) + 1 >= len(created)


_R7_DUAL_FAILURE_CONNECTIONS = (
    pytest.param("suite-cleanup", id="suite-then-cleanup"),
    pytest.param("suite-release", id="suite-then-verify-released"),
    pytest.param("release-cleanup", id="verify-released-then-cleanup"),
    pytest.param("b-suite-report", id="round-1-b-suite-then-report-build"),
)
_R7_EXCEPTION_ORDERS = (
    pytest.param("interrupt-exit", id="keyboard-interrupt-then-system-exit"),
    pytest.param("exit-interrupt", id="system-exit-then-keyboard-interrupt"),
    pytest.param("two-interrupts", id="keyboard-interrupt-then-distinct-keyboard-interrupt"),
)


@pytest.mark.parametrize("connection", _R7_DUAL_FAILURE_CONNECTIONS)
@pytest.mark.parametrize("order", _R7_EXCEPTION_ORDERS)
def test_r7_02_cross_point_non_general_failures_reraise_first_event(
    tmp_path, monkeypatch, _exception_safety_env, connection, order,
):
    """跨主執行、釋放、cleanup 與報告接點的雙故障依發生順序重拋第一物件。"""
    from tools.stage3 import dut_state

    env = _exception_safety_env
    _patch_cached_r7_inputs(monkeypatch, env)
    exceptions = {
        "interrupt-exit": (KeyboardInterrupt("first interrupt"), SystemExit(42)),
        "exit-interrupt": (SystemExit(42), KeyboardInterrupt("later interrupt")),
        "two-interrupts": (KeyboardInterrupt("first interrupt"), KeyboardInterrupt("second interrupt")),
    }[order]
    created, released, cleaned = _install_cleanup_spies(monkeypatch)
    suite_calls: list[tuple[str, int]] = []
    original_suite = suites.run_side
    state: dict[str, Any] = {"events": [], "suite_calls": suite_calls, "created": created}

    def inject(index: int) -> None:
        if len(state["events"]) == index:
            if index == 0:
                _mark_r7_injection(state, env, suite_calls, created)
            state["events"].append(exceptions[index])
            raise exceptions[index]

    def track_or_interrupt_suite(*args, **kwargs):
        side, instance = args[1], args[2]
        suite_calls.append((side.label, instance.round))
        target = (connection == "b-suite-report" and side.label == "B" and instance.round == 1) or (
            connection != "b-suite-report" and connection.startswith("suite-")
            and side.label == "A" and instance.round == 1
        )
        result = original_suite(*args, **kwargs)
        if target and not state["events"]:
            inject(0)
        return result

    monkeypatch.setattr(suites, "run_side", track_or_interrupt_suite)

    original_verify = release_check.verify_released
    target_a_path = os.path.realpath(str(env.side("A").daemon_exe))

    def verify_or_interrupt(snapshot, *args, **kwargs):
        result = original_verify(snapshot, *args, **kwargs)
        target = target_a_path in snapshot.match_paths
        first_here = connection == "release-cleanup" and target and not state["events"]
        second_here = connection == "suite-release" and target and len(state["events"]) == 1
        if first_here:
            inject(0)
        if second_here:
            inject(1)
        return result

    monkeypatch.setattr(release_check, "verify_released", verify_or_interrupt)

    original_cleanup = dut_state.cleanup_instance

    def cleanup_or_interrupt(instance):
        result = original_cleanup(instance)
        target = (connection in {"suite-cleanup", "release-cleanup"}
                  and instance.side == "A" and instance.round == 1)
        if target and len(state["events"]) == 1:
            inject(1)
        return result

    monkeypatch.setattr(dut_state, "cleanup_instance", cleanup_or_interrupt)

    original_build = ab_runner._build_report

    def build_or_interrupt(*args, **kwargs):
        if connection == "b-suite-report" and len(state["events"]) == 1:
            inject(1)
        return original_build(*args, **kwargs)

    monkeypatch.setattr(ab_runner, "_build_report", build_or_interrupt)

    with pytest.raises(type(exceptions[0])) as excinfo:
        _run(tmp_path, env)
    assert excinfo.value is exceptions[0]
    if isinstance(exceptions[0], SystemExit):
        assert excinfo.value.code == 42
    assert state["events"] == list(exceptions)
    _assert_no_runner_commands_since_injection(env, state)
    assert len(suite_calls) == state["suite_calls_at_injection"]
    assert len(created) == state["created_at_injection"]
    assert all(key in cleaned for key in created), (connection, order, created, cleaned)
    assert len(released) >= len(created)

    report_path = tmp_path / "out" / "ab-report.json"
    assert report_path.is_file()
    report = json.loads(report_path.read_text(encoding="utf-8"))
    expected = (
        ("ABORTED", "HARNESS_ABORTED")
        if connection == "b-suite-report" and order == "two-interrupts"
        else ("INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED")
        if order == "two-interrupts"
        else ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR")
    )
    assert (report["verdict"], report["reason_code"]) == expected
    if connection == "b-suite-report":
        assert any(row["label"] == "B" and row["round"] == 1 for row in report["sides"])


@pytest.mark.parametrize(
    ("target", "reverify"),
    [("A", False), ("B", True)],
    ids=["first-round-a-after-command", "second-round-b-after-command"],
)
@pytest.mark.parametrize("exception_kind", ["keyboard-interrupt", "system-exit"])
def test_r7_03_suite_mid_command_exception_stops_later_work(
    tmp_path, monkeypatch, target, reverify, exception_kind,
):
    """在 fake runner 已記錄一筆目標命令後，於下一筆命令中斷並完成既有側別收尾。"""
    env = _env(tmp_path, reverify=reverify, b_product_fail_rounds=(1,) if reverify else ())
    _prepare_exception_matrix_env(env)
    _patch_cached_r7_inputs(monkeypatch, env)
    injected = (KeyboardInterrupt("mid-suite command") if exception_kind == "keyboard-interrupt"
                else SystemExit(42))
    created, released, cleaned = _install_cleanup_spies(monkeypatch)
    suite_calls: list[tuple[str, int]] = []
    original_suite = suites.run_side

    def track_suite(*args, **kwargs):
        suite_calls.append((args[1].label, args[2].round))
        return original_suite(*args, **kwargs)

    monkeypatch.setattr(suites, "run_side", track_suite)
    target_round = 2 if reverify else 1
    state: dict[str, Any] = {
        "injected": False,
        "target_commands": [],
        "suite_calls": suite_calls,
        "created": created,
    }

    def interrupt_next_target_command(argv, command_env):
        if (command_env.get("SW_STAGE3_SIDE") != target
                or int(command_env.get("SW_STAGE3_ROUND", "0")) != target_round):
            return
        state["target_commands"].append({"argv": list(argv), "env": dict(command_env)})
        if len(state["target_commands"]) == 2 and not state["injected"]:
            state["prior_target_command"] = state["target_commands"][0]
            state["injected_command"] = env.recorded()[-1]
            _mark_r7_injection(state, env, suite_calls, created)
            raise injected

    env.runner.on("functest:", interrupt_next_target_command)
    with pytest.raises(type(injected)) as excinfo:
        _run(tmp_path, env)
    assert excinfo.value is injected
    if isinstance(injected, SystemExit):
        assert excinfo.value.code == 42
    assert state["injected"]
    assert len(state["target_commands"]) == 2
    for command in (state["prior_target_command"], state["injected_command"]):
        assert command["env"]["SW_STAGE3_SIDE"] == target
        assert int(command["env"]["SW_STAGE3_ROUND"]) == target_round
    _assert_no_runner_commands_since_injection(env, state)
    assert len(suite_calls) == state["suite_calls_at_injection"]
    assert len(created) == state["created_at_injection"]
    assert all(key in cleaned for key in created)
    assert len(released) >= len(created)

    report_path = tmp_path / "out" / "ab-report.json"
    assert report_path.is_file()
    report = json.loads(report_path.read_text(encoding="utf-8"))
    target_report = next(row for row in report["sides"]
                         if row["label"] == target and row["round"] == target_round)
    assert target_report["release"]["released"] is True
    assert target_report["cleanup_violations"] == []
    assert report["verdict"] == ("FAIL" if reverify else
                                  ("ABORTED" if exception_kind == "keyboard-interrupt" else "INFRA_ERROR"))
    if reverify:
        expected = env.failure_sources("B", 1)
        assert expected
        for failure in expected:
            assert any(row.get("round") == 1 and row.get("side") == "b"
                       and row.get("case") == failure["case"]
                       and row.get("source_ref") == failure["source_ref"]
                       for row in report["product_failures"])


@pytest.mark.parametrize("exception_kind", ["keyboard-interrupt", "system-exit"])
@pytest.mark.parametrize("has_fail", [False, True], ids=["no-fail", "existing-product-fail"])
def test_r7_04_result_merge_interruption_still_writes_report_and_reraises(
    tmp_path, monkeypatch, _exception_safety_env, _exception_product_env, exception_kind, has_fail,
):
    """_final_result 中斷時以已知候選降級合併，寫出報告後重拋原物件。"""
    env = _exception_product_env if has_fail else _exception_safety_env
    _patch_cached_r7_inputs(monkeypatch, env)
    injected = (KeyboardInterrupt("final result interrupted") if exception_kind == "keyboard-interrupt"
                else SystemExit(42))
    original = ab_runner._final_result
    state = {"calls": 0}

    def interrupt_once(*args, **kwargs):
        state["calls"] += 1
        if state["calls"] == 1:
            raise injected
        return original(*args, **kwargs)

    monkeypatch.setattr(ab_runner, "_final_result", interrupt_once)
    with pytest.raises(type(injected)) as excinfo:
        _run(tmp_path, env)
    assert excinfo.value is injected
    if isinstance(injected, SystemExit):
        assert excinfo.value.code == 42
    assert state["calls"] == 1
    report_path = tmp_path / "out" / "ab-report.json"
    assert report_path.is_file()
    report = json.loads(report_path.read_text(encoding="utf-8"))
    assert report["verdict"] == ("FAIL" if has_fail else
                                  ("ABORTED" if exception_kind == "keyboard-interrupt" else "INFRA_ERROR"))
    if has_fail:
        assert env.failure_sources("B", 1)
        assert any(row.get("side") == "b" and row.get("round") == 1
                   for row in report["product_failures"])
