"""P7 Task 18（08-slice23-login-events.md）：`p7_ab_report.py` 的先前切片必要回歸判定與
`p7_case_coverage.py` 的 slice_2.3 涵蓋判定（合成 fixture，不讀「最新報告」）。

- 回歸階段：以預先凍結的必要集合逐節點核對——junit 任一 failure → FAIL；凍結節點缺漏／重複／skip、未授權額外節點、
  無凍結集合、rc 非 0 卻無失敗、缺 junit → INCOMPLETE；`blocked` 標記 → BLOCKED-UPSTREAM；皆不得
  PASS（審查 P7-cd7acf0-1）。func-test 階段：comparison verdict PASS 且 rc 0 才 PASS。
- 涵蓋：contract-blackbox 案例的必要節點取自凍結 A／B 集合，各恰一次 passed
  （rust_only SC 的 A 輪為 skip，或由 selector 精確 deselect 並有 collect-only 證明）；
  windows-native／realhw／F1～F6、F8～F12 regression → BLOCKED-OWNER＋B 編號；總表沒有 B 編號的 family → 缺漏；
  2.1／2.2 先前切片案例以匯入的 slice21／s22 gate 逐案證據判定（缺證據 → 缺漏）。
"""
from __future__ import annotations

import json
import pathlib
import sys

import pytest

ROOT = pathlib.Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts/rust"))
import p7_ab_report as ab  # noqa: E402
import p7_case_coverage as cov  # noqa: E402

pytestmark = [pytest.mark.core_portable]


def _junit(path: pathlib.Path, rows: dict[str, str]) -> None:
    """rows：{nodeid: passed|failed|skipped}。"""
    import xml.sax.saxutils as su
    out = []
    for nid, outcome in rows.items():
        file, name = nid.split("::", 1)
        body = {"failed": '<failure message="boom"/>', "skipped": '<skipped message="why"/>'}.get(outcome, "")
        out.append(f'<testcase classname="{su.escape(file[:-3].replace("/", "."))}" name="{su.escape(name)}">{body}</testcase>')
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text('<?xml version="1.0"?><testsuites><testsuite name="pytest">' + "".join(out)
                    + "</testsuite></testsuites>", encoding="utf-8")


def _phase(tmp: pathlib.Path, slug: str, rows: dict[str, str] | None, rc: int | None = 0) -> pathlib.Path:
    d = tmp / slug
    d.mkdir(parents=True, exist_ok=True)
    if rows is not None:
        _junit(d / "junit.xml", rows)
    if rc is not None:
        (d / "rc").write_text(f"{rc}\n", encoding="utf-8")
    return d


def _l1_report(selector: dict, rows: dict[str, str]) -> dict:
    """符合 l1-results.v1 的 pytest 報告，argv 逐字取自凍結 selector。"""
    return {
        "schema_version": 2,
        "format": "l1-results.v1",
        "runner": "pytest",
        "platform": "linux",
        "argv": ["/python/pytest/__main__.py", *selector["argv"], "--junitxml=target/junit.xml"],
        "markexpr": selector.get("markexpr", ""),
        "counts": {},
        "resources": {},
        "not_collected_platform": [],
        "core_portable_platform_skips": [],
        "collected": list(rows),
        "deselected": [],
        "results": [
            {
                "nodeid": node,
                "outcome": outcome,
                "skip_kind": "platform" if outcome == "skipped" else None,
                "phases": {
                    "setup": "passed",
                    "call": "skipped" if outcome == "skipped" else "passed",
                    "teardown": "passed",
                },
            }
            for node, outcome in rows.items()
        ],
        "exit_code": 0,
        "finished": True,
        "deployed_content": None,
    }


FROZEN = ["tests/a.py::t1", "tests/a.py::t2[shell]", "tests/a.py::t2[prpl]"]
ALL_PASS = {n: "passed" for n in FROZEN}


@pytest.mark.memory_only
@pytest.mark.parametrize("rows,rc,frozen,want", [
    (ALL_PASS, 0, FROZEN, "PASS"),
    ({**ALL_PASS, "tests/a.py::t1": "failed"}, 1, FROZEN, "FAIL"),
    ({**ALL_PASS, "tests/a.py::t1": "skipped"}, 0, FROZEN, "INCOMPLETE"),
    ({}, 0, FROZEN, "INCOMPLETE"),
    (ALL_PASS, 2, FROZEN, "INCOMPLETE"),
    (None, 0, FROZEN, "INCOMPLETE"),
    # 審查 P7-cd7acf0-1 重播：只含無關節點、rc 0 → 不得 PASS
    ({"tests/unrelated.py::test_ok": "passed"}, 0, FROZEN, "INCOMPLETE"),
    # 參數化只跑 [shell]（缺 [prpl]）→ 不得 PASS
    ({"tests/a.py::t1": "passed", "tests/a.py::t2[shell]": "passed"}, 0, FROZEN, "INCOMPLETE"),
    # 凍結節點全過但另含替代／額外節點 → 不得 PASS
    ({**ALL_PASS, "tests/a.py::t3": "passed"}, 0, FROZEN, "INCOMPLETE"),
    # 鎖中無凍結集合 → 不得 PASS
    (ALL_PASS, 0, None, "INCOMPLETE"),
], ids=[
    # 前六個 id 沿用已凍結的 nodeid（審查 P7-f9e90a9-2：不得因改參數而讓凍結節點消失）
    "rows0-0-PASS", "rows1-1-FAIL", "rows2-0-INCOMPLETE", "rows3-0-INCOMPLETE", "rows4-2-INCOMPLETE",
    "None-0-INCOMPLETE",
    "unrelated-only", "param-missing", "extra-node", "no-frozen-set",
])
def test_regression_phase_status(tmp_path, rows, rc, frozen, want):
    assert ab.judge_phase(_phase(tmp_path, "slice21-b", rows, rc), frozen)[0] == want


@pytest.mark.memory_only
def test_regression_phase_duplicate_node_is_not_pass(tmp_path):
    d = _phase(tmp_path, "slice21-b", ALL_PASS)
    xml = (d / "junit.xml").read_text(encoding="utf-8")
    dup = '<testcase classname="tests.a" name="t1"></testcase>'
    (d / "junit.xml").write_text(xml.replace("</testsuite>", dup + "</testsuite>"), encoding="utf-8")
    assert ab.judge_phase(d, FROZEN)[0] == "INCOMPLETE"


@pytest.mark.memory_only
def test_regression_phase_blocked_upstream_is_not_pass(tmp_path):
    d = _phase(tmp_path, "slice22-b", None, None)
    (d / "blocked").write_text("BLOCKED-UPSTREAM：P6", encoding="utf-8")
    assert ab.judge_phase(d, FROZEN)[0] == "BLOCKED-UPSTREAM"


@pytest.mark.memory_only
def test_slice22_report_checks_the_registered_frozen_nodes(tmp_path):
    """P6 黑箱目錄存在時，A/B 報告須以其 L1 凍結節點逐項判定。"""
    lock_path = ROOT / "tests/acceptance/l1_required.lock.json"
    set_id = ab.PHASE_SETS["slice22-b"]
    frozen = ab.load_frozen(lock_path, set_id, "linux")
    assert frozen, f"L1 鎖缺少 {set_id}.linux"
    rows = {node: "passed" for node in frozen}
    assert ab.judge_phase(_phase(tmp_path, "slice22-b", rows), frozen)[0] == "PASS"


@pytest.mark.memory_only
def test_slice21_report_accepts_od72_skips_and_l1_selector_matches(tmp_path):
    """slice21 的 8 個 OD-72 節點只可作目錄收集的 skip，L1 selector 仍須逐字相同。"""
    import tests.acceptance.l1_judge as l1_judge

    lock = json.loads((ROOT / "tests/acceptance/l1_required.lock.json").read_text(encoding="utf-8"))["sets"]
    frozen_row = lock["p7_gate:contract-blackbox-slice21-b"]["linux"]
    frozen = frozen_row["nodeids"]
    selector = frozen_row["selector"]
    od72_skips = {
        "tests/contract_blackbox/slice21/test_safety_core.py::test_stale_context_not_replayed",
        "tests/contract_blackbox/slice21/test_windows_nocom.py::test_tcp_endpoint_loopback_and_ping",
        "tests/contract_blackbox/slice21/test_windows_nocom.py::test_second_daemon_exit_2",
        "tests/contract_blackbox/slice21/test_windows_nocom.py::test_wal_share_delete_while_running",
        "tests/contract_blackbox/slice21/test_windows_nocom.py::test_config_yaml_socket_path_written",
        "tests/contract_blackbox/slice21/test_windows_nocom.py::test_deferred_methods_windows",
        "tests/contract_blackbox/slice21/test_windows_nocom.py::test_session_public_console_endpoint_null",
        "tests/contract_blackbox/slice21/test_windows_nocom.py::test_stop_exit_0",
    }
    rows = {node: "passed" for node in frozen}
    rows.update({node: "skipped" for node in od72_skips})

    phase = _phase(tmp_path, "slice21-b", rows)
    assert od72_skips == ab.OD72_SLICE21_SKIPPED_EXTRAS
    assert ab.judge_phase(phase, frozen, allowed_skipped_extra=od72_skips)[0] == "PASS"
    verdict = l1_judge.judge(_l1_report(selector, rows), frozen, platform="linux", selector=selector)
    assert verdict["verdict"] == "PASS", verdict

    # OD-72 不授權忽略其他額外 skip，凍結集合仍然 fail-closed。
    unknown = {**rows, "tests/unrelated.py::test_skipped": "skipped"}
    assert ab.judge_phase(_phase(tmp_path, "unknown-extra", unknown), frozen,
                          allowed_skipped_extra=od72_skips)[0] == "INCOMPLETE"

    duplicate_phase = _phase(tmp_path, "duplicate-extra", rows)
    xml = (duplicate_phase / "junit.xml").read_text(encoding="utf-8")
    duplicate = '<testcase classname="tests.contract_blackbox.slice21.test_safety_core" name="test_stale_context_not_replayed"><skipped message="why"/></testcase>'
    (duplicate_phase / "junit.xml").write_text(xml.replace("</testsuite>", duplicate + "</testsuite>"), encoding="utf-8")
    assert ab.judge_phase(duplicate_phase, frozen, allowed_skipped_extra=od72_skips)[0] == "INCOMPLETE"


@pytest.mark.memory_only
def test_slice22_report_uses_locked_selector(tmp_path):
    """P6 黑箱目錄存在時，slice22 報告與 L1 都以凍結 selector／nodeid 判定。"""
    import tests.acceptance.l1_judge as l1_judge

    lock_path = ROOT / "tests/acceptance/l1_required.lock.json"
    set_id = ab.PHASE_SETS["slice22-b"]
    frozen_row = json.loads(lock_path.read_text(encoding="utf-8"))["sets"][set_id]["linux"]
    frozen = frozen_row["nodeids"]
    rows = {node: "passed" for node in frozen}
    assert ab.judge_phase(_phase(tmp_path, "slice22-b", rows), frozen)[0] == "PASS"
    verdict = l1_judge.judge(_l1_report(frozen_row["selector"], rows), frozen,
                             platform="linux", selector=frozen_row["selector"])
    assert verdict["verdict"] == "PASS", verdict


@pytest.mark.memory_only
def test_run_p7_ab_passes_relative_slice22_selector():
    """slice22 必須把 lock 內的相對目錄原樣交給 pytest。"""
    script = (ROOT / "scripts/rust/run_p7_ab.sh").read_text(encoding="utf-8")
    lock = json.loads((ROOT / "tests/acceptance/l1_required.lock.json").read_text(encoding="utf-8"))["sets"]
    selector = lock["p7_gate:contract-blackbox-slice22-b"]["linux"]["selector"]
    assert selector["argv"] == ["-q", "-p", "no:cacheprovider", "tests/contract_blackbox/slice22/"]
    assert 'S22_DIR="tests/contract_blackbox/slice22"' in script
    assert 'if [[ -d "$ROOT/$S22_DIR" ]]' in script
    assert 'run_phase slice22-b "${RUST_ENV[@]}" SERIALWRAP_AB_LABEL=rust-s22 -- "$S22_DIR/"' in script


@pytest.mark.memory_only
def test_run_p7_ab_uses_locked_directory_selectors_for_slice21_and_slice22():
    """slice21／22 runner argv 必須與 L1 凍結 selector 一致，且缺少 slice22 目錄才 BLOCKED。"""
    script = (ROOT / "scripts/rust/run_p7_ab.sh").read_text(encoding="utf-8")
    lock = json.loads((ROOT / "tests/acceptance/l1_required.lock.json").read_text(encoding="utf-8"))["sets"]
    for slug, set_id in (("slice21-b", "p7_gate:contract-blackbox-slice21-b"),
                         ("slice22-b", "p7_gate:contract-blackbox-slice22-b")):
        selector = lock[set_id]["linux"]["selector"]
        assert selector["argv"][:3] == ["-q", "-p", "no:cacheprovider"]
        assert selector["argv"][3:] == selector["paths"]
        assert f"run_phase {slug} " in script
    assert 'run_phase slice21-b "${RUST_ENV[@]}" SERIALWRAP_AB_LABEL=rust-s21 -- tests/contract_blackbox/slice21/' in script
    assert "S21_NODES" not in script and "S21_NODEIDS_FILE" not in script
    assert 'S22_DIR="tests/contract_blackbox/slice22"' in script
    assert 'if [[ -d "$ROOT/$S22_DIR" ]]' in script
    assert '-- "$S22_DIR/"' in script
    assert "test_console_*.py" not in script and "不 merge P6" not in script
    od115_node = (
        "tests/contract_blackbox/test_p7_invariants.py::"
        "test_release_during_login_waits_for_handle_close"
    )
    sc30_node = "tests/contract_blackbox/test_p7_quiet_reconfirm.py::test_rust_quiet_mid_login_aborts_sc30"
    a_selector = lock["p7_gate:contract-blackbox-p7-a"]["linux"]["selector"]
    b_selector = lock["p7_gate:contract-blackbox-p7-b"]["linux"]["selector"]
    assert a_selector["argv"] == ["-q", "-p", "no:cacheprovider", *a_selector["paths"],
                                  "--deselect", od115_node, "--deselect", sc30_node]
    assert b_selector["argv"] == ["-q", "-p", "no:cacheprovider", *b_selector["paths"]]
    assert 'P7_A_TESTS=("${TESTS[@]}" "--deselect" "$OD115_NODE" "--deselect" "$SC30_NODE")' in script
    assert '--collected-a "$RUN_DIR/collected-a.txt"' in script


@pytest.mark.memory_only
@pytest.mark.parametrize("verdict,rc,want", [("PASS", 0, "PASS"), ("FAIL", 1, "FAIL"), ("PASS", 3, "INCOMPLETE"),
                                             (None, 3, "INCOMPLETE"), (None, 1, "FAIL")])
def test_func_phase_status(tmp_path, verdict, rc, want):
    d = tmp_path / "func-x"
    (d / "report" / "x").mkdir(parents=True)
    (d / "rc").write_text(str(rc), encoding="utf-8")
    if verdict is not None:
        (d / "report" / "x" / "comparison.json").write_text(json.dumps({"verdict": verdict}), encoding="utf-8")
    assert ab.judge_func(d)[0] == want


def _l1_lock(tmp: pathlib.Path, sets: dict[str, list[str]]) -> pathlib.Path:
    lock = tmp / "l1.json"
    lock.write_text(json.dumps({"sets": {k: {"linux": {"nodeids": v}} for k, v in sets.items()}}), encoding="utf-8")
    return lock


def _report_args(tmp: pathlib.Path, regression_dir: pathlib.Path | None) -> list[str]:
    """A/B 本體全 PASS 的最小輸入（合成 collect-only＝空案例集合不影響回歸段）；凍結集合以合成 L1 鎖提供。"""
    cases = tmp / "cases.yaml"
    cases.write_text("cases: []\n", encoding="utf-8")
    lock = tmp / "lock.json"
    lock.write_text(json.dumps({"sets": {"slice_2.3": []}}), encoding="utf-8")
    ja, jb, col = tmp / "a.xml", tmp / "b.xml", tmp / "col.txt"
    _junit(ja, {"tests/x.py::t": "passed"})
    _junit(jb, {"tests/x.py::t": "passed"})
    col.write_text("tests/x.py::t\n", encoding="utf-8")
    args = ["--run-id", "r", "--junit-a", str(ja), "--junit-b", str(jb), "--collected", str(col), "--rc-a", "0",
            "--rc-b", "0", "--cases", str(cases), "--cases-lock", str(lock), "--out", str(tmp / "out.md"),
            "--l1-lock", str(_l1_lock(tmp, {ab.SET_A: ["tests/x.py::t"], ab.SET_B: ["tests/x.py::t"],
                                            **{s: ["tests/r.py::ok"] for s in ab.PHASE_SETS.values()}}))]
    if regression_dir is not None:
        args += ["--regression-dir", str(regression_dir)]
    return args


@pytest.mark.process_rpc
def test_report_exit_code_follows_regression_phases(tmp_path):
    assert ab.main(_report_args(tmp_path, None)) == 0
    reg = tmp_path / "run"
    for slug, _ in ab.REGRESSION_PHASES:
        _phase(reg, slug, {"tests/r.py::ok": "passed"})
    for c in ab.FUNC_CASES:
        d = reg / f"func-{c}"
        (d / "report").mkdir(parents=True)
        (d / "rc").write_text("0", encoding="utf-8")
        (d / "report" / "comparison.json").write_text(json.dumps({"verdict": "PASS"}), encoding="utf-8")
    assert ab.main(_report_args(tmp_path, reg)) == 0
    md = (tmp_path / "out.md").read_text(encoding="utf-8")
    assert "## 先前切片必要回歸（Rust artifact）" in md and "結論：PASS" in md
    _phase(reg, "slice21-b", {"tests/r.py::ok": "passed", "tests/r.py::bad": "failed"}, 1)
    assert ab.main(_report_args(tmp_path, reg)) == 1
    _phase(reg, "slice21-b", {"tests/r.py::ok": "passed"})
    (reg / "slice22-b" / "blocked").write_text("BLOCKED-UPSTREAM", encoding="utf-8")
    assert ab.main(_report_args(tmp_path, reg)) == 3


def _cov_fixture(tmp: pathlib.Path, cases: list[dict]) -> tuple[pathlib.Path, ...]:
    cy, lk, bc = tmp / "cases.yaml", tmp / "lock.json", tmp / "bc.yaml"
    import yaml
    cy.write_text(yaml.safe_dump({"cases": cases}), encoding="utf-8")
    lk.write_text(json.dumps({"sets": {"slice_2.3": [c["case_id"] for c in cases]}}), encoding="utf-8")
    bc.write_text(yaml.safe_dump({"changes": [{"id": "SC-30", "scope": "rust_only"}]}), encoding="utf-8")
    ref = "tests/contract_blackbox/test_p7_x.py::test_a"
    sc30 = "tests/contract_blackbox/test_p7_x.py::test_sc30"
    b = [ref + "[p1]", ref + "[p2]", sc30]
    l1 = _l1_lock(tmp, {"p7_gate:contract-blackbox-p7-b": b, "p7_gate:contract-blackbox-p7-a": b[:2]})
    return cy, lk, bc, l1


@pytest.mark.memory_only
def test_coverage_requires_pass_or_numbered_owner_block(tmp_path):
    ref = "tests/contract_blackbox/test_p7_x.py::test_a"
    sc30 = "tests/contract_blackbox/test_p7_x.py::test_sc30"
    cases = [
        {"case_id": "p7-a", "suite": "contract-blackbox", "source_ref": ref, "behavior_changes": []},
        {"case_id": "p7-sc30", "suite": "contract-blackbox", "source_ref": sc30, "behavior_changes": ["SC-30"]},
        {"case_id": "win-x", "suite": "windows-native"},
        {"case_id": "p1-x", "suite": "realhw"},
        {"case_id": "f9-x", "suite": "regression", "family": "F9"},
        {"case_id": "f2-x", "suite": "regression", "family": "F2"},
        {"case_id": "f7-x", "suite": "regression", "family": "F7"},
        {"case_id": "l15-ctx", "suite": "l15-scenario", "daemon_slice": "2.2"},
    ]
    ab_dir = tmp_path / "ab"
    _junit(ab_dir / "p7-b" / "junit.xml", {ref + "[p1]": "passed", ref + "[p2]": "passed", sc30: "passed"})
    _junit(ab_dir / "p7-a" / "junit.xml", {ref + "[p1]": "passed", ref + "[p2]": "passed", sc30: "skipped"})
    rep = cov.build(ab_dir, *_cov_fixture(tmp_path, cases))
    got = {r["case_id"]: (r["status"], r["detail"]) for r in rep["rows"]}
    assert got["p7-a"][0] == "PASS" and got["p7-sc30"][0] == "PASS"
    assert got["win-x"] == ("BLOCKED-OWNER", "B-06") and got["p1-x"] == ("BLOCKED-OWNER", "B-07")
    assert got["f9-x"] == ("BLOCKED-OWNER", "B-02")
    # rulings/p7.md SPEC-GAP #4 (i)：先前切片 L2 回歸依 08 總表 B-09～B-16；總表沒有 B 編號的 family 仍為缺漏
    assert got["f2-x"] == ("BLOCKED-OWNER", "B-10")
    assert got["f7-x"][0] == "GAP" and got["l15-ctx"][0] == "GAP"
    assert rep["gaps"] == 2
    # B 輪任一節點非 passed、或 A 輪非登記 skip → 缺漏
    _junit(ab_dir / "p7-b" / "junit.xml", {ref + "[p1]": "passed", ref + "[p2]": "failed", sc30: "passed"})
    _junit(ab_dir / "p7-a" / "junit.xml", {ref + "[p1]": "passed", ref + "[p2]": "passed", sc30: "passed"})
    rep = cov.build(ab_dir, *_cov_fixture(tmp_path, cases))
    got = {r["case_id"]: r["status"] for r in rep["rows"]}
    assert got["p7-a"] == "GAP" and got["p7-sc30"] == "PASS"
    # 審查 P7-cd7acf0-1 重播：A／B 都只有 [p1]（缺凍結的 [p2]）→ 缺漏；重複節點 → 缺漏
    _junit(ab_dir / "p7-b" / "junit.xml", {ref + "[p1]": "passed", sc30: "passed"})
    _junit(ab_dir / "p7-a" / "junit.xml", {ref + "[p1]": "passed", sc30: "skipped"})
    rep = cov.build(ab_dir, *_cov_fixture(tmp_path, cases))
    assert {r["case_id"]: r["status"] for r in rep["rows"]}["p7-a"] == "GAP"

    # OD-115：Python A selector 可精確 deselect 唯一 rust_only 節點；B 仍須通過，A 不可因沒有選中而
    # 變成證據缺漏。若 selector 仍會收集該節點，JUnit 缺漏仍必須是 INCOMPLETE。
    omitted_case = {
        "case_id": "p7-df23",
        "suite": "contract-blackbox",
        "source_ref": sc30,
        "behavior_changes": ["SC-30"],
    }
    omitted = ab.judge_side(
        {}, omitted_case, "A", {"SC-30"}, [], [sc30],
        collected=[], selector_deselected={sc30},
    )
    assert omitted == ("SKIP", "Python selector 已明確 deselect rust_only 節點"), omitted
    still_collected = ab.judge_side(
        {}, omitted_case, "A", {"SC-30"}, [], [sc30],
        collected=[sc30], selector_deselected={sc30},
    )
    assert still_collected[0] == "INCOMPLETE", still_collected
    not_authorized = ab.judge_side(
        {}, omitted_case, "A", {"SC-30"}, [], [sc30],
        collected=[], selector_deselected=set(),
    )
    assert not_authorized[0] == "INCOMPLETE", not_authorized

    fixture = _cov_fixture(tmp_path, [omitted_case])
    lock = json.loads(fixture[-1].read_text(encoding="utf-8"))
    lock["sets"][ab.SET_A]["linux"]["selector"] = {
        "argv": ["-q", "--deselect", sc30],
        "paths": [],
        "markexpr": "",
    }
    fixture[-1].write_text(json.dumps(lock), encoding="utf-8")
    _junit(ab_dir / "p7-a" / "junit.xml", {})
    _junit(ab_dir / "p7-b" / "junit.xml", {sc30: "passed"})
    rep = cov.build(ab_dir, *fixture)
    assert rep["rows"] == [{
        "case_id": "p7-df23",
        "status": "PASS",
        "detail": "B 1／A selector 已明確 deselect rust_only 節點",
    }], rep["rows"]
    xml = '<testcase classname="tests.contract_blackbox.test_p7_x" name="test_a[p1]"></testcase>'
    _junit(ab_dir / "p7-b" / "junit.xml", {ref + "[p1]": "passed", ref + "[p2]": "passed", sc30: "passed"})
    bx = ab_dir / "p7-b" / "junit.xml"
    bx.write_text(bx.read_text(encoding="utf-8").replace("</testsuite>", xml + "</testsuite>"), encoding="utf-8")
    _junit(ab_dir / "p7-a" / "junit.xml", {ref + "[p1]": "passed", ref + "[p2]": "passed", sc30: "skipped"})
    rep = cov.build(ab_dir, *_cov_fixture(tmp_path, cases))
    assert {r["case_id"]: r["status"] for r in rep["rows"]}["p7-a"] == "GAP"


@pytest.mark.memory_only
@pytest.mark.parametrize("a_xml", [None, "<testsuites><testsuite>"], ids=["missing", "malformed"])
def test_coverage_rust_only_deselected_reports_unreadable_a_junit(tmp_path, a_xml):
    sc30 = "tests/contract_blackbox/test_p7_x.py::test_sc30"
    case = {
        "case_id": "p7-df23",
        "suite": "contract-blackbox",
        "source_ref": sc30,
        "behavior_changes": ["SC-30"],
    }
    fixture = _cov_fixture(tmp_path, [case])
    lock = json.loads(fixture[-1].read_text(encoding="utf-8"))
    lock["sets"][ab.SET_A]["linux"]["selector"] = {
        "argv": ["-q", "--deselect", sc30],
        "paths": [],
        "markexpr": "",
    }
    fixture[-1].write_text(json.dumps(lock), encoding="utf-8")
    ab_dir = tmp_path / "ab"
    _junit(ab_dir / "p7-b" / "junit.xml", {sc30: "passed"})
    if a_xml is not None:
        a_junit = ab_dir / "p7-a" / "junit.xml"
        a_junit.parent.mkdir(parents=True)
        a_junit.write_text(a_xml, encoding="utf-8")

    rep = cov.build(ab_dir, *fixture)

    assert rep["rows"] == [{
        "case_id": "p7-df23",
        "status": "GAP",
        "detail": "A 輪：junit 缺檔或不可解析",
    }], rep["rows"]
    assert rep["gaps"] == 1


@pytest.mark.memory_only
def test_external_evidence_path_is_locatable(tmp_path, monkeypatch):
    """審查 P7-7bb9cfd-1：repo 外的證據不得只記 basename——`--run-dir` 內記 `$RUN_DIR/<相對>`，其外記完整路徑
    （去掉開頭 `/`，不留主機絕對路徑前綴，R-21）。"""
    run = tmp_path / "p7-run-1"
    (run / "sub").mkdir(parents=True)
    monkeypatch.setattr(ab, "RUN_DIR", run)
    assert ab._rel(run / "sub" / "a.xml") == "$RUN_DIR/sub/a.xml"
    other = tmp_path / "elsewhere" / "a.xml"
    assert ab._rel(other) == "$EXTERNAL/" + other.resolve().as_posix().lstrip("/")
    assert ab._rel(ROOT / "scripts/rust/p7_ab_report.py") == "scripts/rust/p7_ab_report.py"


@pytest.mark.memory_only
def test_coverage_crate_sourced_case_uses_cargo_l1(tmp_path):
    """source_ref 在 crates/ 的案例以 gate 的 cargo L1 報告判定：恰一列 passed 才 PASS；缺報告、缺列、失敗皆缺漏。"""
    cases = [{"case_id": "df18-x", "suite": "contract-blackbox",
              "source_ref": "crates/sw-core/tests/event_store.rs::upsert_overwrites_existing_df18"}]
    nid = "cargo:sw-core::event_store::upsert_overwrites_existing_df18"
    fx = _cov_fixture(tmp_path, cases)
    rep_path = tmp_path / "cargo.json"
    for results, want in (([{"nodeid": nid, "outcome": "passed"}], "PASS"),
                          ([{"nodeid": nid, "outcome": "failed"}], "GAP"),
                          ([{"nodeid": nid, "outcome": "passed"}, {"nodeid": nid, "outcome": "passed"}], "GAP"),
                          ([], "GAP")):
        rep_path.write_text(json.dumps({"results": results}), encoding="utf-8")
        rep = cov.build(tmp_path / "ab", *fx, cargo_l1=rep_path)
        assert rep["rows"][0]["status"] == want, (results, rep["rows"][0])
    assert cov.build(tmp_path / "ab", *fx)["rows"][0]["status"] == "GAP"     # 未提供 cargo 報告


@pytest.mark.process_rpc
def test_report_header_run_dir_is_restorable(tmp_path):
    """審查 P7-7bb9cfd-1（第三輪）：repo 外 run 的表頭須記下可還原的 run_dir 基準（不得為 `$RUN_DIR/.`）。"""
    run = tmp_path / "ext-run"
    run.mkdir()
    args = _report_args(tmp_path, None) + ["--run-dir", str(run)]
    ab.main(args)
    md = (tmp_path / "out.md").read_text(encoding="utf-8")
    assert f"- run_dir: `$EXTERNAL/{run.resolve().as_posix().lstrip('/')}`" in md, md.splitlines()[:16]
    assert "$RUN_DIR/." not in md


@pytest.mark.memory_only
def test_coverage_b_numbers_for_prior_slice_regression_families(tmp_path):
    """rulings/p7.md SPEC-GAP #4 (i)：F1～F6、F8、F12 依 08 BLOCKED-OWNER 總表 B-09～B-16 記 BLOCKED-OWNER。"""
    want = {"F1": "B-09", "F2": "B-10", "F3": "B-11", "F4": "B-12", "F5": "B-13", "F6": "B-14", "F8": "B-15", "F12": "B-16"}
    cases = [{"case_id": f"{fam.lower()}-x", "suite": "regression", "family": fam} for fam in want]
    rep = cov.build(tmp_path / "ab", *_cov_fixture(tmp_path, cases))
    assert {r["case_id"]: (r["status"], r["detail"]) for r in rep["rows"]} == {
        f"{fam.lower()}-x": ("BLOCKED-OWNER", bid) for fam, bid in want.items()}
    plan = (ROOT / "docs/rust-refactor/plans/08-slice23-login-events.md").read_text(encoding="utf-8")
    for fam, bid in want.items():
        assert f"| {bid} | L2 {fam} " in plan, (fam, bid)       # 編號須登記於 08 BLOCKED-OWNER 總表


HEAD = "a" * 40
DAEMON_SHA = "d" * 64


def _p7_results(tmp: pathlib.Path, head: str = HEAD, daemon_sha: str = DAEMON_SHA,
                release_sha: str | None = DAEMON_SHA) -> pathlib.Path:
    """P7 gate 的 results.json（git_head、debug daemon 與先前切片 release daemon）。"""
    p = tmp / "p7-results.json"
    doc = {"git_head": head, "artifacts": {"target/p7-gate/r/artifacts/serialwrapd": daemon_sha,
                                            "target/p7-gate/r/artifacts/serialwrap": "c" * 64}}
    if release_sha is not None:
        doc["prior_slice_artifacts"] = {"serialwrapd_release": release_sha}
    p.write_text(json.dumps(doc), encoding="utf-8")
    return p


def _slice21_run(tmp: pathlib.Path, verdicts: dict, head: str = HEAD, daemon_sha: str = DAEMON_SHA,
                 name: str = "s21-run") -> pathlib.Path:
    """slice21 gate run 目錄：report.json（git_revision、identity.daemon_sha256）＋case_verdicts.json。"""
    d = tmp / name
    d.mkdir(exist_ok=True)
    (d / "report.json").write_text(json.dumps({"run_id": "s21g", "git_revision": head,
                                               "identity": {"daemon_sha256": daemon_sha}}), encoding="utf-8")
    (d / "case_verdicts.json").write_text(json.dumps(verdicts), encoding="utf-8")
    return d


def _s22_gate(tmp: pathlib.Path, cases: list[dict], head: str | None = HEAD, daemon_sha: str | None = DAEMON_SHA,
             name: str = "s22.json") -> pathlib.Path:
    p = tmp / name
    doc: dict = {"cases": cases, "result": "INSUFFICIENT"}
    if head is not None:
        doc["identity"] = {"git_revision": head, "daemon_sha256": daemon_sha}
    p.write_text(json.dumps(doc), encoding="utf-8")
    return p


@pytest.mark.memory_only
def test_coverage_prior_slice_cases_use_imported_slice_gate_evidence(tmp_path):
    """rulings/p7.md SPEC-GAP #4 (ii)：2.1／2.2 先前切片案例不在本 gate 重跑，以 slice21 gate（run 目錄的
    `case_verdicts.json`）與 s22 gate 輸出逐案判定——須為 PASS；缺檔、缺列、非 PASS、重複列皆缺漏。本 gate 另有同案
    證據時也須通過。匯入證據須綁定本 gate 的 HEAD 與受測 daemon（見下一支）。"""
    l15 = "tests/acceptance/l15/test_slice21_l15.py::test_case"
    cases = [
        {"case_id": "sm-01", "suite": "func-test", "daemon_slice": "2.1"},
        {"case_id": "l15-a", "suite": "l15-scenario", "daemon_slice": "2.1"},
        {"case_id": "l15-b", "suite": "l15-scenario", "daemon_slice": "2.1"},
        {"case_id": "bc02-x", "suite": "contract-blackbox", "daemon_slice": "2.2",
         "source_ref": "crates/sw-core/tests/deferred_bc02.rs::overflow_x"},
        {"case_id": "co-01", "suite": "func-test", "daemon_slice": "2.2"},
    ]
    cy, lk, bc, l1 = _cov_fixture(tmp_path, cases)
    lock = json.loads(l1.read_text(encoding="utf-8"))
    lock["sets"]["p7_gate:l15-slice21-b"] = {"linux": {"selector": {"argv": [], "markexpr": "", "paths": []},
                                                        "nodeids": [f"{l15}[rust-s21-l15-b]"]}}
    l1.write_text(json.dumps(lock), encoding="utf-8")
    ab_dir = tmp_path / "ab"
    _junit(ab_dir / "l15-slice21-b" / "junit.xml", {f"{l15}[rust-s21-l15-b]": "failed"})
    res = _p7_results(tmp_path)
    # 未提供匯入證據 → 全數缺漏（即使本 gate 自己的 l15 節點存在）
    rep = cov.build(ab_dir, cy, lk, bc, l1, p7_results=res)
    assert {r["status"] for r in rep["rows"]} == {"GAP"} and rep["gaps"] == 5, rep["rows"]
    s21 = _slice21_run(tmp_path, {"sm-01": "PASS", "l15-a": "EVIDENCE_MISSING", "l15-b": "PASS"})
    s22 = _s22_gate(tmp_path, [{"case_id": "bc02-x", "status": "PASS"}, {"case_id": "co-01", "status": "PASS"},
                               {"case_id": "co-01", "status": "PASS"}])
    cargo = tmp_path / "cargo.json"
    cargo.write_text(json.dumps({"results": [{"nodeid": "cargo:sw-core::deferred_bc02::overflow_x", "outcome": "failed"}]}),
                     encoding="utf-8")
    rep = cov.build(ab_dir, cy, lk, bc, l1, cargo_l1=cargo, slice21_run=s21, slice22_gate=s22, p7_results=res)
    got = {r["case_id"]: r["status"] for r in rep["rows"]}
    assert got == {"sm-01": "PASS", "l15-a": "GAP",          # 匯入非 PASS
                   "l15-b": "GAP",                           # 匯入 PASS 但本 gate 的同案 l15 節點 failed（取最差）
                   "bc02-x": "GAP",                          # 匯入 PASS 但本 gate 的 cargo 同名 nodeid failed
                   "co-01": "GAP"}, rep["rows"]              # s22 輸出同案重複列
    _junit(ab_dir / "l15-slice21-b" / "junit.xml", {f"{l15}[rust-s21-l15-b]": "passed"})
    cargo.write_text(json.dumps({"results": []}), encoding="utf-8")   # 本 gate 無同案 cargo 證據 → 只看匯入
    s22 = _s22_gate(tmp_path, [{"case_id": "bc02-x", "status": "PASS"}, {"case_id": "co-01", "status": "BLOCKED-OWNER"}])
    rep = cov.build(ab_dir, cy, lk, bc, l1, cargo_l1=cargo, slice21_run=s21, slice22_gate=s22, p7_results=res)
    got = {r["case_id"]: r["status"] for r in rep["rows"]}
    assert got == {"sm-01": "PASS", "l15-a": "GAP", "l15-b": "PASS", "bc02-x": "PASS", "co-01": "GAP"}, rep["rows"]
    assert rep["prior_sources"]["2.1"]["git_revision"] == HEAD and rep["prior_sources"]["2.1"]["accepted"] is True


@pytest.mark.memory_only
def test_coverage_prior_slice_evidence_must_match_p7_head_and_artifact(tmp_path):
    """審查 P7-38c150c-3：匯入的先前切片證據須綁定本 gate——來源 commit 等於 P7 `results.json` 的 git_head、受測
    daemon sha256 等於 P7 快照；手寫 verdicts、其他 commit 或其他 artifact 的輸出、缺 P7 results 或缺身分欄位一律
    不採用（該切片案例全為缺漏）。"""
    cases = [{"case_id": "sm-01", "suite": "func-test", "daemon_slice": "2.1"},
             {"case_id": "co-01", "suite": "func-test", "daemon_slice": "2.2"}]
    cy, lk, bc, l1 = _cov_fixture(tmp_path, cases)
    ab_dir = tmp_path / "ab"
    res = _p7_results(tmp_path)
    ok21 = {"sm-01": "PASS"}
    ok22 = [{"case_id": "co-01", "status": "PASS"}]
    rep = cov.build(ab_dir, cy, lk, bc, l1, slice21_run=_slice21_run(tmp_path, ok21),
                    slice22_gate=_s22_gate(tmp_path, ok22), p7_results=res)
    assert {r["case_id"]: r["status"] for r in rep["rows"]} == {"sm-01": "PASS", "co-01": "PASS"}, rep["rows"]
    bad = [  # (slice21 run, s22 輸出, slice21 是否應不採用)
        (_slice21_run(tmp_path, ok21, head="b" * 40, name="h"), _s22_gate(tmp_path, ok22, head="b" * 40, name="h.json"), True),
        (_slice21_run(tmp_path, ok21, daemon_sha="e" * 64, name="d"),
         _s22_gate(tmp_path, ok22, daemon_sha="e" * 64, name="d.json"), True),
        (_slice21_run(tmp_path, ok21, name="n"), _s22_gate(tmp_path, ok22, head=None, name="n.json"), False),
    ]
    for s21_dir, s22_path, s21_bad in bad:
        rep = cov.build(ab_dir, cy, lk, bc, l1, p7_results=res, slice21_run=s21_dir, slice22_gate=s22_path)
        got = {r["case_id"]: (r["status"], r["detail"]) for r in rep["rows"]}
        assert got["co-01"][0] == "GAP" and ("身分" in got["co-01"][1] or "不符" in got["co-01"][1]), got
        assert (got["sm-01"][0] == "GAP" and "不符" in got["sm-01"][1]) if s21_bad else got["sm-01"][0] == "PASS", got
    # 只有 case_verdicts.json（無 report.json）或缺 P7 results → 不採用
    only = tmp_path / "only"
    only.mkdir()
    (only / "case_verdicts.json").write_text(json.dumps(ok21), encoding="utf-8")
    rep = cov.build(ab_dir, cy, lk, bc, l1, slice21_run=only, p7_results=res)
    assert {r["case_id"]: r["status"] for r in rep["rows"]}["sm-01"] == "GAP"
    rep = cov.build(ab_dir, cy, lk, bc, l1, slice21_run=_slice21_run(tmp_path, ok21))
    assert {r["case_id"]: r["status"] for r in rep["rows"]}["sm-01"] == "GAP"
    no_release = _p7_results(tmp_path, release_sha=None)
    rep = cov.build(ab_dir, cy, lk, bc, l1, slice21_run=_slice21_run(tmp_path, ok21), p7_results=no_release)
    assert {r["case_id"]: r["status"] for r in rep["rows"]}["sm-01"] == "GAP"


@pytest.mark.memory_only
def test_coverage_prior_slice_evidence_binds_to_p7_release_artifact(tmp_path):
    """slice21 release 與 P7 debug SHA 不同時，須以 P7 專用 release 快照綁定來源。"""
    debug_sha, release_sha = "d" * 64, "e" * 64
    cases = [{"case_id": "sm-01", "suite": "func-test", "daemon_slice": "2.1"}]
    cy, lk, bc, l1 = _cov_fixture(tmp_path, cases)
    s21 = _slice21_run(tmp_path, {"sm-01": "PASS"}, daemon_sha=release_sha)
    results = _p7_results(tmp_path, daemon_sha=debug_sha, release_sha=release_sha)

    rep = cov.build(tmp_path / "ab", cy, lk, bc, l1, slice21_run=s21, p7_results=results)

    assert rep["prior_sources"]["2.1"]["accepted"] is True, rep["prior_sources"]["2.1"]
    assert rep["rows"] == [{"case_id": "sm-01", "status": "PASS", "detail": "slice21 gate case_verdicts PASS"}]


@pytest.mark.memory_only
def test_od59_coverage_requires_dedicated_contract_500x3_evidence(tmp_path):
    """pytest 預設的小樣本 A/B 只作快檢；slice_2.3 覆蓋須由 OD-59 專屬 500×3 A/B 列判定。"""
    ref = "tests/contract_blackbox/test_p7_latency_noise.py::test_control_latency_under_flood_with_events"
    case = {"case_id": "p7-latency-noise-control-latency-under-flood-with-events",
            "suite": "contract-blackbox", "source_ref": ref, "behavior_changes": []}
    cy, lk, bc, l1 = _cov_fixture(tmp_path, [case])
    lock = json.loads(l1.read_text(encoding="utf-8"))
    lock["sets"]["p7_gate:contract-blackbox-p7-b"]["linux"]["nodeids"] = [ref]
    lock["sets"]["p7_gate:contract-blackbox-p7-a"]["linux"]["nodeids"] = [ref]
    l1.write_text(json.dumps(lock), encoding="utf-8")
    ab_dir = tmp_path / "ab"
    _junit(ab_dir / "p7-a" / "junit.xml", {ref: "passed"})
    _junit(ab_dir / "p7-b" / "junit.xml", {ref: "passed"})

    rep = cov.build(ab_dir, cy, lk, bc, l1)
    assert rep["rows"][0]["status"] == "GAP", rep["rows"][0]

    _junit(ab_dir / "od59-contract-a" / "junit.xml", {ref: "passed"})
    _junit(ab_dir / "od59-contract-b" / "junit.xml", {ref: "passed"})
    rep = cov.build(ab_dir, cy, lk, bc, l1)
    assert rep["rows"][0]["status"] == "PASS", rep["rows"][0]

    _junit(ab_dir / "od59-contract-b" / "junit.xml", {ref: "failed"})
    rep = cov.build(ab_dir, cy, lk, bc, l1)
    assert rep["rows"][0]["status"] == "GAP", rep["rows"][0]
