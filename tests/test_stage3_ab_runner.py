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

import hashlib
import json
import os
import stat
from pathlib import Path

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
    acceptance = env.repo / "realhw" / "acceptance" / "longrun_acceptance.yaml"
    acceptance_before = acceptance.read_bytes()
    tools_before = fakes.tree_sha256(env.repo / "tools" / "stage3")
    res = _run(tmp_path, env)
    assert res.verdict == "PASS"
    assert recorded == []
    out = tmp_path / "out"
    # LEDGER_SUFFIX 是通用的 .ndjson；A/B 原始報告本身也有多個 NDJSON，
    # 因此以 P2 的候選帳本固定檔名確認未建立帳本。
    assert not list(out.rglob(od09_freeze.LEDGER_PATH.name))
    assert not list(out.rglob("*" + od09_freeze.CHECKPOINT_SUFFIX))
    assert (od09_freeze.LEDGER_PATH.read_bytes() if od09_freeze.LEDGER_PATH.is_file() else None) == ledger_before
    assert acceptance.read_bytes() == acceptance_before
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
