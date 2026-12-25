"""issue 431 最後一項驗收：同一部署上 ``python3 -m realhw`` 與 plugin 的逐案結果一致（F1～F4）。

純邏輯與協調流程以假替身驗證（不啟動 docker、不碰真實序列埠）；shell 入口只做 ``--dry-run``／參數驗證。
依 T14 規則不放模組層資源 marker，逐一標在測試函式上。
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path
from typing import Any

import pytest

REPO = Path(__file__).resolve().parents[1]
RUN_TESTPILOT = REPO / "scripts" / "docker" / "run-testpilot.sh"

RESOURCE_AUDIT_WAIVERS = {
    "interactive_desktop": "僅以字串比對 tmux 前綴與假資料，測試本身未啟動 tmux 互動視窗",
}


def _rep():
    if str(REPO) not in sys.path:
        sys.path.insert(0, str(REPO))
    from scripts.docker import testpilot_report  # noqa: PLC0415

    return testpilot_report


def _runner():
    if str(REPO) not in sys.path:
        sys.path.insert(0, str(REPO))
    from scripts.docker import run_testpilot_container  # noqa: PLC0415

    return run_testpilot_container


def _row(cid: str, status: str = "PASS", category: str = "", code: str = "") -> dict[str, Any]:
    return {"id": cid, "status": status, "category": category, "reason_code": code, "reason": ""}


IDS = ["p0-doctor", "p0-selftest", "p1-cmd-modes"]


def _rows(**overrides: dict[str, Any]) -> list[dict[str, Any]]:
    out = []
    for cid in IDS:
        out.append(overrides.get(cid) or _row(cid))
    return out


# ---------------------------------------------------------------- F3：彙整比對


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_f3_all_same_is_consistent_and_lists_counts():
    rep = _rep()
    cmp = rep.compare_frontends(IDS, _rows(), _rows())
    assert cmp["consistent"] is True, cmp
    assert cmp["counts"]["expected"] == 3 and cmp["counts"]["matched"] == 3
    assert cmp["counts"]["env_unsupported_both"] == 0
    assert cmp["problems"] == []
    assert [c["id"] for c in cmp["cases"]] == IDS


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_f3_verdict_difference_fails_and_prints_both_values():
    rep = _rep()
    std = _rows(**{"p0-selftest": _row("p0-selftest", "FAIL", "test", "boom")})
    cmp = rep.compare_frontends(IDS, _rows(), std)
    assert cmp["consistent"] is False
    bad = [c for c in cmp["cases"] if not c["consistent"]]
    assert [c["id"] for c in bad] == ["p0-selftest"]
    assert "verdict" in bad[0]["fields"]
    text = "\n".join(cmp["problems"])
    assert "p0-selftest" in text and "PASS" in text and "FAIL" in text and "boom" in text, text


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_f3_reason_code_difference_fails_even_if_verdict_same():
    rep = _rep()
    plug = _rows(**{"p1-cmd-modes": _row("p1-cmd-modes", "FAIL", "test", "a_code")})
    std = _rows(**{"p1-cmd-modes": _row("p1-cmd-modes", "FAIL", "test", "b_code")})
    cmp = rep.compare_frontends(IDS, plug, std)
    assert cmp["consistent"] is False
    bad = [c for c in cmp["cases"] if not c["consistent"]]
    assert bad[0]["fields"] == ["reason_code"], bad
    assert "a_code" in "\n".join(cmp["problems"]) and "b_code" in "\n".join(cmp["problems"])


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_f3_category_difference_fails():
    rep = _rep()
    plug = _rows(**{"p0-doctor": _row("p0-doctor", "FAIL", "test", "x")})
    std = _rows(**{"p0-doctor": _row("p0-doctor", "FAIL", "environment", "x")})
    cmp = rep.compare_frontends(IDS, plug, std)
    assert cmp["consistent"] is False
    assert [c for c in cmp["cases"] if not c["consistent"]][0]["fields"] == ["category"]


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("side", ["plugin", "standalone"])
def test_f3_one_case_missing_on_either_side_fails(side: str):
    rep = _rep()
    short = [r for r in _rows() if r["id"] != "p0-selftest"]
    plug, std = (short, _rows()) if side == "plugin" else (_rows(), short)
    cmp = rep.compare_frontends(IDS, plug, std)
    assert cmp["consistent"] is False
    assert cmp["counts"][f"missing_{side}"] == 1
    assert "p0-selftest" in "\n".join(cmp["problems"])


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("side", ["plugin", "standalone"])
def test_f3_extra_case_on_either_side_fails(side: str):
    rep = _rep()
    extra = _rows() + [_row("p1-extra")]
    plug, std = (extra, _rows()) if side == "plugin" else (_rows(), extra)
    cmp = rep.compare_frontends(IDS, plug, std)
    assert cmp["consistent"] is False
    assert cmp["counts"][f"unexpected_{side}"] == 1
    assert "p1-extra" in "\n".join(cmp["problems"])


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_f3_duplicate_rows_fail():
    rep = _rep()
    cmp = rep.compare_frontends(IDS, _rows() + [_row("p0-doctor")], _rows())
    assert cmp["consistent"] is False
    assert cmp["counts"]["duplicate"] == 1


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_f3_both_env_unsupported_is_consistent_but_counted():
    rep = _rep()
    env = _row("p0-selftest", "ENV_UNSUPPORTED", "environment", "docker_unavailable")
    cmp = rep.compare_frontends(IDS, _rows(**{"p0-selftest": env}), _rows(**{"p0-selftest": dict(env)}))
    assert cmp["consistent"] is True, cmp
    assert cmp["counts"]["env_unsupported_both"] == 1


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_f3_env_unsupported_on_one_side_only_fails():
    rep = _rep()
    env = _row("p0-selftest", "ENV_UNSUPPORTED", "environment", "docker_unavailable")
    cmp = rep.compare_frontends(IDS, _rows(**{"p0-selftest": env}), _rows())
    assert cmp["consistent"] is False
    assert cmp["counts"]["env_unsupported_both"] == 0


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_f3_empty_expected_set_is_never_vacuously_consistent():
    rep = _rep()
    cmp = rep.compare_frontends([], [], [])
    assert cmp["consistent"] is False
    assert cmp["problems"], cmp


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_f3_identity_difference_makes_comparison_fail():
    rep = _rep()
    subj = {"implementation": "rust", "version": "0.5.2", "code_fingerprint": "abc", "image_sha256": "d" * 64}
    same = rep.frontend_identity_problems(
        {"version": "serialwrap 0.5.2", "subject": subj}, {"version": "serialwrap 0.5.2", "subject": dict(subj)}
    )
    assert same == []
    other = dict(subj, code_fingerprint="zzz")
    diff = rep.frontend_identity_problems(
        {"version": "serialwrap 0.5.2", "subject": subj}, {"version": "serialwrap 0.5.2", "subject": other}
    )
    assert diff and "code_fingerprint" in "\n".join(diff)
    missing = rep.frontend_identity_problems({"version": "x", "subject": subj}, {"version": "x"})
    assert missing, "standalone 缺受測身分不得視為相同"
    cmp = rep.compare_frontends(IDS, _rows(), _rows(), extra_problems=diff)
    assert cmp["consistent"] is False and "code_fingerprint" in "\n".join(cmp["problems"])


# ---------------------------------------------------------------- 兩邊報告的正規化


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_plugin_report_rows_map_excluded_env_unsupported():
    rep = _rep()
    doc = {
        "results": [{"id": "p0-doctor", "verdict": "PASS", "category": "", "reason_code": "", "reason": ""}],
        "excluded": [{"id": "p0-selftest", "kind": "env_unsupported", "reason_code": "docker_unavailable", "reason": "環境不支援"}],
    }
    rows = {r["id"]: r for r in rep.plugin_frontend_rows(doc)}
    assert rows["p0-doctor"]["status"] == "PASS"
    assert rows["p0-selftest"]["status"] == "ENV_UNSUPPORTED"
    assert rows["p0-selftest"]["category"] == "environment"
    assert rows["p0-selftest"]["reason_code"] == "docker_unavailable"


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_standalone_skip_is_env_unsupported_only_for_missing_capability():
    rep = _rep()
    doc = {
        "meta": {"capabilities_missing": {"docker": "docker_unavailable"}},
        "results": [
            {"id": "needs-docker", "verdict": "SKIP", "category": "environment", "reason_code": "docker_unavailable", "reason": "缺"},
            {"id": "broken", "verdict": "SKIP", "category": "environment", "reason_code": "broken_by:p1-x", "reason": "前置不滿足"},
            {"id": "wrong-code", "verdict": "SKIP", "category": "environment", "reason_code": "something_else", "reason": "x"},
        ],
    }
    requires = {"needs-docker": ["docker"], "broken": ["two_boards"], "wrong-code": ["docker"]}
    rows = {r["id"]: r for r in rep.standalone_frontend_rows(doc, requires_by_id=requires)}
    assert rows["needs-docker"]["status"] == "ENV_UNSUPPORTED"
    assert rows["broken"]["status"] == "SKIP"
    assert rows["wrong-code"]["status"] == "SKIP"


# ---------------------------------------------------------------- F1：選項與範圍


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_f1_frontend_scope_is_p0_p1_non_destructive_realhw_only():
    rep = _rep()
    catalog = rep.discover_case_catalog()
    scope = rep.select_catalog_scope(catalog, suite="realhw")
    ids = [i["id"] for i in rep.frontend_scope(scope)]
    assert ids, "P0＋P1 非破壞性案例不得為空"
    by_id = {i["id"]: i for i in catalog}
    for cid in ids:
        assert by_id[cid]["suite"] == "realhw"
        assert by_id[cid]["group"] in ("p0", "p1")
        assert not by_id[cid]["destructive"]
    assert "p0-doctor" in ids and "p1-rst-daemon" not in ids and "lr-mixed" not in ids


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_f1_frontend_arg_errors():
    rep = _rep()
    catalog = rep.discover_case_catalog()
    realhw = rep.select_catalog_scope(catalog, suite="realhw")
    assert rep.frontend_arg_errors("plugin", "all", rep.select_catalog_scope(catalog, suite="all")) == []
    assert rep.frontend_arg_errors("both", "realhw", realhw) == []
    assert rep.frontend_arg_errors("standalone", "realhw", realhw) == []
    assert rep.frontend_arg_errors("bogus", "realhw", realhw)
    for suite in ("regression", "rm-topo", "all"):
        errs = rep.frontend_arg_errors("both", suite, rep.select_catalog_scope(catalog, suite=suite))
        assert errs and "realhw" in errs[0], (suite, errs)
    only_destructive = rep.select_catalog_scope(catalog, suite="realhw", requested_cases=["p1-rst-daemon"])
    assert rep.frontend_arg_errors("both", "realhw", only_destructive), "沒有可比較案例必須拒絕"


def _sh(*args: str, timeout: int = 60) -> subprocess.CompletedProcess:
    return subprocess.run(
        ["bash", str(RUN_TESTPILOT), *args], cwd=REPO, capture_output=True, text=True, timeout=timeout
    )


def _bundle(tmp_path: Path) -> Path:
    sys.path.insert(0, str(REPO / "tests"))
    from test_docker_testpilot import _make_bundle  # noqa: PLC0415

    bundle, _ = _make_bundle(tmp_path / "b")
    return bundle


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_f1_entry_default_dry_run_has_no_frontend_flag(tmp_path: Path):
    bundle = _bundle(tmp_path)
    cp = _sh("--bundle", str(bundle), "--suite", "realhw", "--out", str(tmp_path / "o"), "--dry-run")
    assert cp.returncode == 0, cp.stderr
    assert "--frontend" not in cp.stdout, "預設 plugin 的 dry-run 輸出必須與既有行為相同"
    cp2 = _sh("--bundle", str(bundle), "--suite", "realhw", "--frontend", "plugin", "--out", str(tmp_path / "o2"), "--dry-run")
    assert cp2.returncode == 0 and "--frontend" not in cp2.stdout, cp2.stdout


@pytest.mark.posix_only
@pytest.mark.process_rpc
@pytest.mark.parametrize("frontend", ["both", "standalone"])
def test_f1_entry_passes_frontend_to_container_and_aggregate(tmp_path: Path, frontend: str):
    bundle = _bundle(tmp_path)
    cp = _sh("--bundle", str(bundle), "--suite", "realhw", "--frontend", frontend, "--out", str(tmp_path / "o"), "--dry-run")
    assert cp.returncode == 0, cp.stderr
    lines = [ln for ln in cp.stdout.splitlines() if ln.startswith("+ ")]
    container = [ln for ln in lines if " docker run " in f" {ln[2:]}"]
    assert container and all(f"--frontend {frontend}" in ln for ln in container), cp.stdout
    agg = [ln for ln in lines if "testpilot_report aggregate" in ln]
    assert agg and f"--frontend {frontend}" in agg[0], cp.stdout


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_f1_entry_rejects_bad_frontend_value_and_non_realhw_scope(tmp_path: Path):
    bundle = _bundle(tmp_path)
    bad = _sh("--bundle", str(bundle), "--suite", "realhw", "--frontend", "bogus", "--dry-run")
    assert bad.returncode == 2, bad.stderr
    for suite in ("regression", "rm-topo", "all"):
        cp = _sh("--bundle", str(bundle), "--suite", suite, "--frontend", "both", "--dry-run")
        assert cp.returncode == 2 and "realhw" in cp.stderr, (suite, cp.stderr)
    nothing = _sh("--bundle", str(bundle), "--suite", "realhw", "--case", "p1-rst-daemon", "--frontend", "both", "--dry-run")
    assert nothing.returncode == 2, nothing.stderr


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_f1_container_runner_frontend_default_is_plugin():
    runner = _runner()
    parser_args = runner._build_parser().parse_args(["--suite", "realhw", "--shard", "realhw", "--run-id", "x"])
    assert parser_args.frontend == "plugin"
    both = runner._build_parser().parse_args(
        ["--suite", "realhw", "--shard", "realhw", "--run-id", "x", "--frontend", "both"]
    )
    assert both.frontend == "both"
    with pytest.raises(SystemExit):
        runner._build_parser().parse_args(
            ["--suite", "realhw", "--shard", "realhw", "--run-id", "x", "--frontend", "bogus"]
        )


# ---------------------------------------------------------------- F1／F2／F4：協調流程


class _Calls:
    def __init__(self) -> None:
        self.order: list[tuple[str, tuple[str, ...]]] = []


def _phase(ids, *, status="PASS", meta=None, rows=None, errors=None):
    rows = rows if rows is not None else [_row(i, status) for i in ids]
    return {
        "observations": [{**r, "duration_s": 0.1} for r in rows],
        "errors": list(errors or []),
        "rows": rows,
        "meta": meta if meta is not None else {"version": "v", "subject": {"implementation": "rust"}},
    }


def _orch(frontend, *, plugin=None, standalone=None, reset=None, runnable=None, compare=None, static=()):
    runner = _runner()
    calls = _Calls()
    runnable = runnable if runnable is not None else IDS + ["p1-rst-daemon"]
    compare = compare if compare is not None else IDS

    def run_plugin(ids, label):
        calls.order.append(("plugin:" + label, tuple(ids)))
        return plugin(ids) if plugin else _phase(ids)

    def run_standalone(ids, label):
        calls.order.append(("standalone:" + label, tuple(ids)))
        return standalone(ids) if standalone else _phase(ids)

    def reset_start_state(label):
        calls.order.append(("reset:" + label, ()))
        return list(reset(label)) if reset else []

    out = runner._orchestrate_frontends(
        frontend=frontend,
        rel_runnable=runnable,
        compare_ids=compare,
        static_rows=list(static),
        run_plugin=run_plugin,
        run_standalone=run_standalone,
        reset_start_state=reset_start_state,
    )
    return out, calls


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_f1_plugin_frontend_runs_everything_once_and_changes_nothing():
    (obs, errs, doc), calls = _orch("plugin")
    assert [c[0] for c in calls.order] == ["plugin:all"]
    assert set(calls.order[0][1]) == set(IDS + ["p1-rst-daemon"])
    assert errs == [] and doc is None
    assert {o["id"] for o in obs} == set(IDS + ["p1-rst-daemon"])


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_f1_both_runs_plugin_then_restore_then_standalone_on_same_ids_then_rest():
    (obs, errs, doc), calls = _orch("both")
    names = [c[0] for c in calls.order]
    assert names == [
        "plugin:frontend-plugin", "reset:between-frontends", "standalone:frontend-standalone",
        "reset:before-rest", "plugin:rest",
    ], names
    assert calls.order[0][1] == calls.order[2][1] == tuple(IDS)
    assert calls.order[4][1] == ("p1-rst-daemon",)
    assert errs == []
    assert doc["requested"] == "both" and doc["comparison"]["consistent"] is True
    assert {o["id"] for o in obs} == set(IDS + ["p1-rst-daemon"]), "每案恰一列，不得重複"
    assert len(obs) == len({o["id"] for o in obs})


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_f2_restore_failure_fails_overall_and_never_compares():
    (obs, errs, doc), calls = _orch("both", reset=lambda label: ["session COM0 仍為 RECOVERING"])
    names = [c[0] for c in calls.order]
    assert not any(n.startswith("standalone:") for n in names), "起點未恢復不得執行 standalone"
    assert errs and any("COM0" in e for e in errs), errs
    assert doc["comparison"]["consistent"] is False and doc["comparison"].get("compared") is False
    assert doc["comparison"]["cases"] == []


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_f3_orchestrator_verdict_mismatch_makes_run_fail_and_lists_values():
    def std(ids):
        return _phase(ids, rows=[_row(i, "FAIL" if i == "p0-selftest" else "PASS", "test" if i == "p0-selftest" else "", "boom" if i == "p0-selftest" else "") for i in ids])

    (_obs, errs, doc), _calls = _orch("both", standalone=std)
    assert doc["comparison"]["consistent"] is False
    assert any("p0-selftest" in e and "boom" in e for e in errs), errs


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_f3_orchestrator_missing_and_extra_cases_fail():
    (_o, errs_missing, doc_m), _ = _orch("both", standalone=lambda ids: _phase([i for i in ids if i != "p0-doctor"]))
    assert doc_m["comparison"]["consistent"] is False and any("p0-doctor" in e for e in errs_missing)
    (_o, errs_extra, doc_e), _ = _orch("both", standalone=lambda ids: _phase(list(ids) + ["p1-surprise"]))
    assert doc_e["comparison"]["consistent"] is False and any("p1-surprise" in e for e in errs_extra)


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_f3_orchestrator_missing_standalone_report_fails():
    (_o, errs, doc), _ = _orch("both", standalone=lambda ids: _phase(ids, rows=None, errors=["standalone 未產出報告"]) | {"rows": None})
    assert doc["comparison"]["consistent"] is False
    assert any("standalone 未產出報告" in e for e in errs)


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_f4_identity_mismatch_between_frontends_fails():
    def std(ids):
        return _phase(ids, meta={"version": "v", "subject": {"implementation": "python"}})

    (_o, errs, doc), _ = _orch("both", standalone=std)
    assert doc["comparison"]["consistent"] is False
    assert any("implementation" in e for e in errs), errs


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_f4_static_env_unsupported_cases_are_same_on_both_sides_and_counted():
    static = [{"id": "p1-hp-cycle", "status": "ENV_UNSUPPORTED", "category": "environment",
               "reason_code": "env_unsupported:usbipd", "reason": "環境不支援", "duration_s": 0.0}]
    (obs, errs, doc), calls = _orch("both", static=static, compare=IDS + ["p1-hp-cycle"])
    assert errs == []
    assert doc["comparison"]["consistent"] is True
    assert doc["comparison"]["counts"]["env_unsupported_both"] == 1
    assert all("p1-hp-cycle" not in c[1] for c in calls.order), "靜態環境不支援案例兩邊都不執行"


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_f1_standalone_only_runs_compare_ids_by_standalone_then_rest_by_plugin():
    (obs, errs, doc), calls = _orch("standalone")
    names = [c[0] for c in calls.order]
    assert names == ["standalone:frontend-standalone", "reset:before-rest", "plugin:rest"], names
    assert errs == [] and doc["requested"] == "standalone" and doc["comparison"] is None
    assert {o["id"] for o in obs} == set(IDS + ["p1-rst-daemon"])


# ---------------------------------------------------------------- 彙整端：fail-closed


def _agg_inputs(tmp_path: Path, frontend_doc: Any, *, name: str):
    sys.path.insert(0, str(REPO / "tests"))
    import test_docker_testpilot as base  # noqa: PLC0415

    bundle, manifest, sha = base._fix3_setup(tmp_path)
    docs = base._fix3_docs(manifest, sha, "run-fe")
    if frontend_doc is not None:
        docs["realhw"]["frontend"] = frontend_doc
    mod = _rep()
    out_dir = tmp_path / f"out-{name}"
    in_dir = tmp_path / f"in-{name}"
    in_dir.mkdir(parents=True)
    path = in_dir / "container-results-realhw.json"
    path.write_text(json.dumps(docs["realhw"]), encoding="utf-8")
    argv = [
        "aggregate", "--bundle", str(bundle), "--suite", "realhw", "--case", "p0-doctor",
        "--out", str(out_dir), "--run-id", "run-fe", "--input", str(path),
        "--step", "build-testpilot=0", "--step", "container-realhw=0",
    ]
    return mod, argv, out_dir


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_aggregate_default_frontend_report_has_no_frontend_section(tmp_path: Path):
    mod, argv, out = _agg_inputs(tmp_path, None, name="plain")
    assert mod.main(argv) == 0
    rep = json.loads((out / "testpilot-report.json").read_text(encoding="utf-8"))
    assert "frontend" not in rep and rep["overall"] == "PASS"


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_aggregate_both_requires_matching_consistent_comparison(tmp_path: Path):
    good = {
        "requested": "both",
        "compare_ids": ["p0-doctor"],
        "comparison": {"requested": "both", "consistent": True, "compared": True, "problems": [],
                       "counts": {"expected": 1, "matched": 1, "env_unsupported_both": 0},
                       "cases": [{"id": "p0-doctor", "consistent": True,
                                  "plugin": {"verdict": "PASS", "category": "", "reason_code": ""},
                                  "standalone": {"verdict": "PASS", "category": "", "reason_code": ""}, "fields": []}]},
    }
    mod, argv, out = _agg_inputs(tmp_path, good, name="good")
    assert mod.main(argv + ["--frontend", "both"]) == 0
    rep = json.loads((out / "testpilot-report.json").read_text(encoding="utf-8"))
    assert rep["frontend"]["requested"] == "both" and rep["overall"] == "PASS"
    md = (out / "testpilot-report.md").read_text(encoding="utf-8")
    assert "雙前端" in md and "p0-doctor" in md

    bad_cmp = json.loads(json.dumps(good))
    bad_cmp["comparison"]["consistent"] = False
    bad_cmp["comparison"]["problems"] = ["p0-doctor：verdict plugin=PASS／standalone=FAIL"]
    mod, argv, out = _agg_inputs(tmp_path, bad_cmp, name="inconsistent")
    assert mod.main(argv + ["--frontend", "both"]) == 1
    rep = json.loads((out / "testpilot-report.json").read_text(encoding="utf-8"))
    assert rep["overall"] == "FAIL" and any("standalone=FAIL" in e for e in rep["integrity_errors"])

    # 子報告沒帶比對、或宣告的前端與要求不符：一律 FAIL（不得用 plugin 單邊結果冒充 both）
    for name, fdoc in (("absent", None), ("wrong", dict(good, requested="plugin")), ("nocmp", dict(good, comparison=None))):
        mod, argv, out = _agg_inputs(tmp_path, fdoc, name=name)
        assert mod.main(argv + ["--frontend", "both"]) == 1, name
        rep = json.loads((out / "testpilot-report.json").read_text(encoding="utf-8"))
        assert rep["overall"] == "FAIL", name


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_f1_validate_args_cli_rejects_both_outside_realhw():
    env = dict(os.environ, PYTHONPATH=str(REPO))
    ok = subprocess.run(
        [sys.executable, "-m", "scripts.docker.testpilot_report", "validate-args", "--suite", "realhw", "--frontend", "both"],
        cwd=REPO, env=env, capture_output=True, text=True, timeout=60,
    )
    assert ok.returncode == 0, ok.stderr
    bad = subprocess.run(
        [sys.executable, "-m", "scripts.docker.testpilot_report", "validate-args", "--suite", "all", "--frontend", "both"],
        cwd=REPO, env=env, capture_output=True, text=True, timeout=60,
    )
    assert bad.returncode == 2 and "realhw" in bad.stderr, bad.stderr


# ---------------------------------------------------------------- 審查 V053-d0b1a75：起點與結束碼的假通過


_STD_DOC = {
    "meta": {"version": "0.5.2"},
    "results": [{"id": "p0-doctor", "verdict": "PASS", "category": "", "reason_code": "", "reason": "", "duration_s": 1.0}],
}
_STD_CATALOG = [{"id": "p0-doctor", "plugin": "serialwrap_reliability", "group": "p0", "requires": []}]


def _run_std(monkeypatch, tmp_path: Path, *, rc: int, doc: dict[str, Any]) -> dict[str, Any]:
    runner = _runner()

    def fake_run(argv, **kw):
        report_dir = Path(argv[argv.index("--report-dir") + 1])
        report_dir.mkdir(parents=True, exist_ok=True)
        (report_dir / "report.json").write_text(json.dumps(doc), encoding="utf-8")
        return subprocess.CompletedProcess(argv, rc, "", "")

    monkeypatch.setattr(runner.subprocess, "run", fake_run)
    return runner._run_standalone_cases(
        case_ids=["p0-doctor"], env={}, work=tmp_path, raw_out=tmp_path / "raw",
        cfg_json=tmp_path / "c.json", duration="1s", catalog=_STD_CATALOG,
    )


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("rc", [1, 2, -9, 137])
def test_standalone_nonzero_exit_with_all_pass_json_is_runner_error(monkeypatch, tmp_path: Path, rc: int):
    """V053-d0b1a75-1：JSON 已寫出全 PASS，但子行程非零／被訊號終止 → 不得放行。"""
    phase = _run_std(monkeypatch, tmp_path, rc=rc, doc=_STD_DOC)
    assert phase["errors"], f"rc={rc} 卻無任何 runner error"
    assert any(str(rc) in e for e in phase["errors"]), phase["errors"]
    assert phase["rows"] is not None, "JSON 保留作診斷"


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_standalone_exit_code_must_match_rows(monkeypatch, tmp_path: Path):
    assert _run_std(monkeypatch, tmp_path, rc=0, doc=_STD_DOC)["errors"] == []
    failing = {"meta": {}, "results": [dict(_STD_DOC["results"][0], verdict="FAIL", category="test", reason_code="x")]}
    assert _run_std(monkeypatch, tmp_path, rc=1, doc=failing)["errors"] == [], "rc 1 且有 FAIL 列＝可解釋"
    assert _run_std(monkeypatch, tmp_path, rc=0, doc=failing)["errors"], "有 FAIL 列卻 rc 0 要報錯"


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_standalone_nonzero_exit_makes_orchestrated_both_fail():
    def std(ids):
        return _phase(ids, errors=["standalone realhw 結束碼 1 與逐列結果不符"])

    (obs, errs, doc), _ = _orch("both", standalone=std)
    assert errs and any("standalone" in e for e in errs)


_FAKE_TMUX = """#!/bin/bash
d="${TMUX_TMPDIR:-/nonexistent-default-socket}"
f="$d/sessions"
case "$1" in
  ls)
    if [ -f "$f" ]; then cat "$f"; else echo "no server running on $d/default" >&2; exit 1; fi ;;
  kill-session)
    [ -n "$FAKE_TMUX_NOKILL" ] && exit 0
    grep -vx -- "$3" "$f" > "$f.n"; mv "$f.n" "$f" ;;
  *) echo "unexpected: $*" >&2; exit 2 ;;
esac
"""


def _reset_fixture(monkeypatch, tmp_path: Path):
    runner = _runner()
    work = tmp_path / "work"
    env = {"PATH": f"{tmp_path / 'fakebin'}:{os.environ['PATH']}", "TMUX_TMPDIR": str(work / "tmux")}
    for key, name in (("SERIALWRAP_STATE_DIR", "state"), ("SERIALWRAP_RUN_DIR", "run"),
                      ("SERIALWRAP_EVENTS_DIR", "events"), ("SERIALWRAP_EVENTS_RUNTIME_DIR", "events-rt"),
                      ("SERIALWRAP_BY_PATH_DIR", "bypath"), ("SERIALWRAP_WAL_DIR", "wal")):
        env[key] = str(work / name)
        (work / name).mkdir(parents=True)
    (work / "tmux").mkdir()
    (tmp_path / "fakebin").mkdir()
    tmux = tmp_path / "fakebin" / "tmux"
    tmux.write_text(_FAKE_TMUX, encoding="utf-8")
    tmux.chmod(0o755)
    started: list[str] = []
    monkeypatch.setattr(runner, "BY_ID_DIR", tmp_path / "byid")
    (tmp_path / "byid").mkdir()
    monkeypatch.setattr(runner, "_cli_json", lambda *a, **k: {})
    monkeypatch.setattr(runner, "_bench_lock_held", lambda p: False)
    monkeypatch.setattr(runner, "_start_fake_boards", lambda *a, **k: (started.append("boards") or [], []))
    monkeypatch.setattr(runner, "_start_daemon_and_wait", lambda *a, **k: started.append("daemon"))
    monkeypatch.setattr(runner, "_start_fingerprint", lambda *a, **k: {})
    monkeypatch.setattr(runner, "_fingerprint_problems", lambda *a, **k: [])

    def reset():
        return runner._reset_stack(runner._Stack(), env=env, sock_path=work / "s.sock", work=work,
                                   brcm_pass="x", cpr_query="", baseline={})

    return work, env, started, reset


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_reset_sweeps_the_tmux_server_the_plugin_used(monkeypatch, tmp_path: Path):
    """V053-d0b1a75-2：預設 socket 為空、plugin 的 TMUX_TMPDIR 有殘留 session → 必須清掉才算恢復。"""
    work, env, started, reset = _reset_fixture(monkeypatch, tmp_path)
    sessions = work / "tmux" / "sessions"
    sessions.write_text("swtp-rel-abc\nunrelated\n", encoding="utf-8")
    assert reset() == []
    assert sessions.read_text(encoding="utf-8").split() == ["unrelated"]
    assert started == ["boards", "daemon"]


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_reset_fails_when_residual_tmux_session_cannot_be_killed(monkeypatch, tmp_path: Path):
    work, env, started, reset = _reset_fixture(monkeypatch, tmp_path)
    (work / "tmux" / "sessions").write_text("swtp-rel-abc\n", encoding="utf-8")
    env["FAKE_TMUX_NOKILL"] = "1"
    problems = reset()
    assert problems and any("swtp-rel-abc" in p for p in problems), problems
    assert started == [], "仍有本輪 session 不得重啟假板／daemon（更不得跑 standalone）"


@pytest.mark.posix_only
@pytest.mark.process_rpc
@pytest.mark.parametrize(
    "stderr",
    [
        "error connecting to /tmp/t/tmux-1000/default (Permission denied)",
        "error connecting to /tmp/t/tmux-1000/default (Connection timed out)",
        "boom: permission denied",
        "",
    ],
)
def test_reset_fails_when_tmux_listing_is_unreadable(monkeypatch, tmp_path: Path, stderr: str):
    """列不出 session 不等於沒有 session（V053-4beb6ca-1）；前兩筆是 tmux 3.4 真實訊息的格式。"""
    work, env, started, reset = _reset_fixture(monkeypatch, tmp_path)
    (tmp_path / "fakebin" / "tmux").write_text(f"#!/bin/bash\necho '{stderr}' >&2\nexit 1\n", encoding="utf-8")
    problems = reset()
    assert problems and started == [], problems


@pytest.mark.posix_only
@pytest.mark.process_rpc
@pytest.mark.parametrize(
    "stderr",
    [
        "no server running on /tmp/t/tmux-1000/default",
        "error connecting to /tmp/t/tmux-1000/default (No such file or directory)",
    ],
)
def test_reset_accepts_only_messages_that_prove_no_server(monkeypatch, tmp_path: Path, stderr: str):
    _work, _env, started, reset = _reset_fixture(monkeypatch, tmp_path)
    (tmp_path / "fakebin" / "tmux").write_text(f"#!/bin/bash\necho '{stderr}' >&2\nexit 1\n", encoding="utf-8")
    assert reset() == [] and started == ["boards", "daemon"]


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_reset_succeeds_when_no_tmux_server_is_running(monkeypatch, tmp_path: Path):
    _work, _env, started, reset = _reset_fixture(monkeypatch, tmp_path)
    assert reset() == [] and started == ["boards", "daemon"]


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_reset_fails_when_board_home_cannot_be_removed(monkeypatch, tmp_path: Path):
    """V053-d0b1a75-3：假板家目錄刪不乾淨不得被 ignore_errors 吞掉。"""
    runner = _runner()
    work, env, started, reset = _reset_fixture(monkeypatch, tmp_path)
    (work / "dut-home-0").mkdir()
    (work / "dut-home-0" / "leftover").write_text("x", encoding="utf-8")
    real = runner.shutil.rmtree

    def fake_rmtree(path, *a, **k):
        if Path(path).name.startswith("dut-home-"):
            if k.get("ignore_errors"):
                return  # 模擬刪除失敗被 ignore_errors 吞掉：目錄仍在
            raise PermissionError(13, "Permission denied", str(path))
        return real(path, *a, **k)

    monkeypatch.setattr(runner.shutil, "rmtree", fake_rmtree)
    problems = reset()
    assert problems and any("dut-home-0" in p for p in problems), problems
    assert started == []


@pytest.mark.posix_only
@pytest.mark.process_rpc
@pytest.mark.skipif(getattr(os, "geteuid", lambda: 1)() == 0, reason="root 不受目錄權限限制，無法製造刪不掉的殘檔")
def test_reset_fails_for_real_read_only_leftover_in_board_home(monkeypatch, tmp_path: Path):
    work, env, started, reset = _reset_fixture(monkeypatch, tmp_path)
    sub = work / "dut-home-1" / "ro"
    sub.mkdir(parents=True)
    (sub / "f").write_text("x", encoding="utf-8")
    sub.chmod(0o555)
    try:
        problems = reset()
    finally:
        sub.chmod(0o755)
    assert problems and any("dut-home-1" in p for p in problems), problems
    assert started == []


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_reset_removes_board_home_when_it_does_not_exist_is_fine(monkeypatch, tmp_path: Path):
    work, _env, started, reset = _reset_fixture(monkeypatch, tmp_path)
    (work / "dut-home-1").mkdir()
    assert reset() == [] and not (work / "dut-home-0").exists() and not (work / "dut-home-1").exists()


@pytest.mark.core_portable
@pytest.mark.process_rpc
def test_runner_imports_without_fcntl(tmp_path: Path):
    """V053-d0b1a75-4：Windows 沒有 fcntl，匯入執行器與用到的純邏輯不得失敗。"""
    code = (
        "import sys; sys.modules['fcntl'] = None\n"
        f"sys.path.insert(0, {str(REPO)!r})\n"
        "from scripts.docker import run_testpilot_container as r\n"
        "a = r._build_parser().parse_args(['--suite','realhw','--shard','realhw','--run-id','x','--frontend','both'])\n"
        "assert a.frontend == 'both'\n"
        "print('ok')\n"
    )
    cp = subprocess.run([sys.executable, "-c", code], capture_output=True, text=True, timeout=60)
    assert cp.returncode == 0 and "ok" in cp.stdout, cp.stderr
