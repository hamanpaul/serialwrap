"""L2／L3 逐案比較、NA 紀錄與單側 FAIL 收集的契約（T6-2 L2／L3 接線設計 §2.11、§3.3，列 C-1～C-12）。

設計只給模組名 ``tools.stage3.l23_compare``、接點名 ``round.compare_cases`` 與輸出欄位，沒有給簽名；介面以本檔為準：

- ``compare_cases(a_dir, b_dir, *, required_case_ids, frozen_manifest, frozen_cases,
  registered_case_changes, now) -> dict``：``a_dir``／``b_dir`` 是兩側的 suite 報告目錄，報告固定讀
  ``testpilot/report.json``（L2）或 ``realhw/report.json``（L3）；層、出口、平台、地點與處置表取自
  ``frozen_manifest``（同 ``ab_diff.diff_l15`` 的接法）；``reports`` 為 ``{"a"|"b": {"sha256": ...}}``。
- ``collect_side_findings(report_dir, *, layer, side, suite_status, required_case_ids, round=None,
  report_ref=None)``：回傳鍵同 ``ab_diff.collect_side_findings``。

測試資料只寫在 ``tmp_path``。處置表、分母鎖、NA 紀錄的產生端（``l23_common.select_cases``）與判定端
（``ab_verdict.combine``）都用真的；只有引擎報告是合成的。必要案例一律從處置表推導，不寫死案數。
"""

from __future__ import annotations

import functools
import hashlib
import json
import shutil
from pathlib import Path
from types import SimpleNamespace

import pytest
pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

import yaml

import fakes_ab_diff as fakes
import fakes_disposition as fd
from tools.stage3 import ab_diff, ab_manifest, ab_runner, ab_verdict, disposition
from tools.stage3.suites import l23_common


NOW = "2026-12-23T00:00:00+00:00"
LOCK_REL = "tests/acceptance/stage3_required_cases.lock.json"
# 層 → （Linux 出口、NA 紀錄的 runner、側別報告目錄內的報告路徑）。
LAYERS = {
    "l2": ("S3-L2-FULL-AB-LINUX", "regression", "testpilot/report.json"),
    "l3": ("S3-L3-P0P1-REMOTE-LINUX", "realhw", "realhw/report.json"),
}
ROLES = {"a": "baseline", "b": "candidate"}
EMPTY_NA = {"a": {}, "b": {}}


@functools.lru_cache(maxsize=None)
def _case_rows() -> dict[str, dict]:
    document = yaml.safe_load(fd.CASES_PATH.read_bytes())
    return {row["case_id"]: row for row in document["cases"]}


def _case_ids(layer: str) -> list[str]:
    """建立合成處置表之前，先從分母鎖取本層 Linux 出口的案（排序）。"""
    return sorted(fd.load_lock()["exits"][LAYERS[layer][0]]["linux"]["case_ids"])


def _other(side: str) -> str:
    return "b" if side == "a" else "a"


def _row(case_id: str, verdict: str = "PASS") -> dict:
    reason = "" if verdict == "PASS" else f"{case_id} {verdict} from fixture"
    return {"id": case_id, "verdict": verdict, "reason": reason, "evidence": []}


class _Bench:
    """一次比較所需的最小環境：分母鎖、處置表、假 run manifest 與兩側報告目錄。

    ``overrides`` 為 None 時用 repo 內凍結的處置檔原文；否則以分母鎖合成一份，再把 ``{case: 欄位}``
    套在本層的 Linux 出口。``freeze=False`` 表示 manifest 沒有凍結處置檔（檔案仍在磁碟上）。
    """

    def __init__(self, root: Path, layer: str, *, overrides: dict | None = None, freeze: bool = True) -> None:
        self.layer = layer
        self.exit_id, self.runner, self.report_rel = LAYERS[layer]
        repo = root / "repo"
        lock_bytes = fd.LOCK_PATH.read_bytes()
        (repo / LOCK_REL).parent.mkdir(parents=True)
        (repo / LOCK_REL).write_bytes(lock_bytes)
        if overrides is None:
            data = fd.CONTRACT_PATH.read_bytes()
        else:
            rows = fd.rows_for(fd.load_lock())
            for case_id, fields in overrides.items():
                rows = fd.replace_row(rows, self.exit_id, "linux", case_id, **fields)
            data = fd.dump(fd.document(rows))
        (repo / fd.CONTRACT_REL).parent.mkdir(parents=True)
        (repo / fd.CONTRACT_REL).write_bytes(data)
        self.sha256 = fd.sha256(data)
        # 正式表有 daemonless 列，loader 以凍結的案例清單確認該案的 runner（正式 manifest 一定有 case_list）。
        case_bytes = fd.CASES_PATH.read_bytes()
        case_list_rel = fd.CASES_PATH.relative_to(fd.REPO_ROOT).as_posix()
        (repo / case_list_rel).write_bytes(case_bytes)
        self.manifest = SimpleNamespace(
            case_list=ab_manifest.FrozenFile(path=case_list_rel, sha256=fd.sha256(case_bytes)),
            layer=layer,
            repo_root=repo.resolve(),
            tools=(ab_manifest.FrozenFile(path=fd.CONTRACT_REL, sha256=self.sha256),) if freeze else (),
            required_cases_lock=ab_manifest.FrozenFile(path=LOCK_REL, sha256=fd.sha256(lock_bytes)),
            exit_item_id=self.exit_id,
            platform="linux",
            execution_location=None,
        )
        table = disposition.load_disposition(
            repo / fd.CONTRACT_REL, lock=fd.load_lock(), case_runners=fd.case_runners())
        self.required = sorted(table.exit_rows(self.exit_id, "linux"))
        assert self.required, f"處置表沒有 {self.exit_id} 的列"
        self.cases = {case_id: _case_rows()[case_id] for case_id in self.required}
        self.dirs = {side: root / "out" / f"r1-{side.upper()}" / "report" for side in ("a", "b")}
        for path in self.dirs.values():
            path.mkdir(parents=True)

    # -- 產生端

    def engine_cases(self, side: str) -> list[str]:
        """用正式 adapter 的選案函式：回傳交給引擎的案，本側不跑的案由它寫 NA 紀錄。"""
        notes: list[str] = []
        selection = l23_common.select_cases(
            self.manifest, SimpleNamespace(role=ROLES[side], label=side.upper()), self.required,
            runner=self.runner, report_dir=self.dirs[side], notes=notes,
        )
        assert selection is not None and notes == [], notes
        return list(selection.engine_cases)

    def report_path(self, side: str) -> Path:
        return self.dirs[side] / self.report_rel

    def write_report(self, side: str, rows: list[dict]) -> None:
        path = self.report_path(side)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(json.dumps({"meta": {"side": side}, "results": rows}).encode("utf-8"))

    def run_side(self, side: str, verdicts: dict[str, str] | None = None, *, drop=(), extra=()) -> list[dict]:
        verdicts = verdicts or {}
        rows = [_row(case_id, verdicts.get(case_id, "PASS"))
                for case_id in self.engine_cases(side) if case_id not in drop]
        rows += list(extra)
        self.write_report(side, rows)
        return rows

    def run_both(self) -> None:
        self.run_side("a")
        self.run_side("b")

    def write_na(self, side: str, case_id: str, *, code: str = fd.NA_A, runner: str | None = None,
                 sha256: str | None = None) -> None:
        fd.write_na_run_v2(self.dirs[side], case_id, runner=runner or self.runner, disposition=code,
                           disposition_sha256=sha256 or self.sha256)


# 受測函式在呼叫當下才 import：模組不存在時只讓該節點失敗，不讓整個檔案收集失敗。


def _compare(bench: _Bench, *, registered_case_changes: dict[str, str] | None = None) -> dict:
    from tools.stage3 import l23_compare

    return l23_compare.compare_cases(
        bench.dirs["a"], bench.dirs["b"],
        required_case_ids=set(bench.required),
        frozen_manifest=bench.manifest,
        frozen_cases=bench.cases,
        registered_case_changes=registered_case_changes or {},
        now=NOW,
    )


def _collect(bench: _Bench, side: str, suite_status: str) -> dict:
    from tools.stage3 import l23_compare

    return l23_compare.collect_side_findings(
        bench.dirs[side], layer=bench.layer, side=side, suite_status=suite_status,
        required_case_ids=set(bench.required), round=1, report_ref=f"r1-{side.upper()}/report",
    )


def _combine(bench: _Bench, result: dict) -> str:
    """suite 狀態固定給 PASS：非 PASS 的判定只能來自比較輸出本身。"""
    return ab_verdict.combine(bench.layer, a_status="PASS", b_status="PASS", diff=result, registered={})[0]


def _product_cases(result: dict) -> list[str]:
    assert all(row["side"] == "b" for row in result["product_failures"]), result["product_failures"]
    return [row["case"] for row in result["product_failures"]]


# ---------------------------------------------------------------- C-1～C-3：計分與合併判定


@pytest.mark.parametrize(("layer", "scenario", "expected"), [
    pytest.param("l2", "complete", "PASS", id="l2_pass"),
    pytest.param("l3", "complete", "PASS", id="l3_pass"),
    pytest.param("l3", "b_fail", "FAIL", id="b_fail"),
    pytest.param("l2", "missing", "INFRA_ERROR", id="missing"),
])
def test_compare_result_feeds_combine(tmp_path: Path, layer: str, scenario: str, expected: str):
    bench = _Bench(tmp_path, layer)
    target = bench.required[3]
    bench.run_side("a")
    bench.run_side("b", {target: "FAIL"} if scenario == "b_fail" else {},
                   drop=(target,) if scenario == "missing" else ())
    # 給定是「完整必要案」：凍結處置表在 Linux 上兩側都交給引擎。
    assert all(not any(path.glob("*/*/1/runner-observation.json")) for path in bench.dirs.values())

    result = _compare(bench)

    assert _combine(bench, result) == expected, result
    assert {
        "verdict", "missing", "duplicates", "unknown_verdicts", "required_skips", "b_failures", "xfail_accepted",
        "expired_sentinels", "needs_review", "safety_violations", "product_failures", "integrity_problems",
        "integrity", "kind", "exit_item_id", "platform", "execution_location", "disposition_sha256",
        "not_applicable", "reports",
    } <= set(result)
    assert result["kind"] == "cases"
    assert result["exit_item_id"] == bench.exit_id
    assert result["platform"] == "linux"
    assert result["execution_location"] == "EL-1"
    assert result["disposition_sha256"] == bench.sha256
    assert result["not_applicable"] == EMPTY_NA
    assert result["safety_violations"] == []
    for side in ("a", "b"):
        assert result["reports"][side]["sha256"] == hashlib.sha256(bench.report_path(side).read_bytes()).hexdigest()
    assert _product_cases(result) == ([target] if scenario == "b_fail" else [])
    assert result["integrity"] == {"a": True, "b": scenario != "missing"}, result["integrity_problems"]
    assert result["missing"] == {"a": [], "b": [target] if scenario == "missing" else []}


@pytest.mark.parametrize("change", [
    "b_fail", "a_fail_only", "both_fail", "b_skip", "a_skip", "missing", "duplicate", "unknown",
])
def test_compare_outcomes(tmp_path: Path, change: str):
    if change in {"b_fail", "a_fail_only", "both_fail"}:
        bench = _Bench(tmp_path, "l2")
        target = bench.required[3]
        bench.run_side("a", {target: "FAIL"} if change != "b_fail" else {})
        bench.run_side("b", {target: "FAIL"} if change != "a_fail_only" else {})

        result = _compare(bench)

        assert result["verdict"] == "FAIL", result
        assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
        assert _product_cases(result) == [target]
        if change == "a_fail_only":
            assert result["needs_review"] == [{"case": target, "a": "FAIL", "b": "PASS"}]
            # 同一份報告，該案登記過行為變更就不算失敗。
            registered = _compare(bench, registered_case_changes={target: "BC-fixture"})
            assert registered["verdict"] == "PASS", registered
        return

    # 其餘列改變某一側的一案；沒有指定側別的（missing／duplicate／unknown）兩側各驗一次。
    for side in {"b_skip": ("b",), "a_skip": ("a",)}.get(change, ("a", "b")):
        bench = _Bench(tmp_path / side, "l2")
        target = bench.required[3]
        bench.run_side(_other(side))
        if change in {"a_skip", "b_skip"}:
            bench.run_side(side, {target: "SKIP"})
            field = "required_skips"
        elif change == "missing":
            bench.run_side(side, drop=(target,))
            field = "missing"
        elif change == "duplicate":
            bench.run_side(side, extra=[_row(target)])
            field = "duplicates"
        else:
            bench.run_side(side, {target: "NOT_A_VERDICT"})
            field = "unknown_verdicts"

        result = _compare(bench)

        assert result["verdict"] == "INCOMPLETE", result
        assert result[field] == {side: [target], _other(side): []}
        assert result["integrity"] == {side: False, _other(side): True}, result["integrity_problems"]
        assert result["product_failures"] == []


def test_compare_fail_beats_incomplete(tmp_path: Path):
    bench = _Bench(tmp_path, "l2")
    failed, absent = bench.required[3], bench.required[7]
    bench.run_side("a")
    bench.run_side("b", {failed: "FAIL"}, drop=(absent,))

    result = _compare(bench)

    assert result["verdict"] == "FAIL", result
    assert result["integrity"] == {"a": True, "b": False}
    assert result["missing"] == {"a": [], "b": [absent]}
    assert _product_cases(result) == [failed]
    assert _combine(bench, result) == "FAIL"


# ---------------------------------------------------------------- C-4～C-9：NA 紀錄與讀報告


@pytest.mark.parametrize("scenario", ["na_a_pass", "na_a_fail", "na_both"])
def test_na_cases_scored(tmp_path: Path, scenario: str):
    case_id = _case_ids("l2")[3]
    fields, code = (fd.na_both_fields(), fd.NA_BOTH) if scenario == "na_both" else (fd.na_a_fields(), fd.NA_A)
    bench = _Bench(tmp_path, "l2", overrides={case_id: fields})
    bench.run_side("a")
    bench.run_side("b", {case_id: "FAIL"} if scenario == "na_a_fail" else {})
    skipped = ("a", "b") if scenario == "na_both" else ("a",)
    for side in ("a", "b"):
        assert (bench.dirs[side] / case_id / "regression" / "1").is_dir() is (side in skipped)

    result = _compare(bench)

    assert result["not_applicable"] == {side: ({case_id: code} if side in skipped else {}) for side in ("a", "b")}
    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert result["integrity_problems"] == {"a": [], "b": []}
    expected = "FAIL" if scenario == "na_a_fail" else "PASS"
    assert result["verdict"] == expected, result
    assert _product_cases(result) == ([case_id] if scenario == "na_a_fail" else [])
    assert _combine(bench, result) == expected


@pytest.mark.parametrize("defect", ["missing", "runner", "sha", "code", "extra_file"])
def test_na_record_problems(tmp_path: Path, defect: str):
    case_id = _case_ids("l2")[3]
    bench = _Bench(tmp_path, "l2", overrides={case_id: fd.na_a_fields()})
    bench.run_both()
    case_dir = bench.dirs["a"] / case_id
    if defect == "extra_file":
        (case_dir / "regression" / "1" / "extra.txt").write_bytes(b"x\n")
    else:
        shutil.rmtree(case_dir)
        if defect == "runner":
            # 紀錄本身自洽，但 runner 是另一層的。
            bench.write_na("a", case_id, runner="realhw")
        elif defect == "sha":
            bench.write_na("a", case_id, sha256="0" * 64)
        elif defect == "code":
            bench.write_na("a", case_id, code=fd.NA_BOTH)

    result = _compare(bench)

    problem = (f"missing required case: {case_id}" if defect == "missing"
               else f"not-applicable record invalid: {case_id}")
    assert problem in result["integrity_problems"]["a"], result["integrity_problems"]
    assert result["integrity"] == {"a": False, "b": True}, result["integrity_problems"]
    assert result["not_applicable"] == EMPTY_NA
    assert result["verdict"] == "INCOMPLETE", result


def test_na_case_with_result_is_violation(tmp_path: Path):
    for side, fields in (("a", fd.na_a_fields()), ("b", fd.na_both_fields())):
        case_id = _case_ids("l2")[3]
        bench = _Bench(tmp_path / side, "l2", overrides={case_id: fields})
        bench.run_side(_other(side))
        bench.run_side(side, extra=[_row(case_id)])

        result = _compare(bench)

        assert f"disposition violated: {side} {case_id} executed" in result["integrity_problems"][side], (
            result["integrity_problems"])
        assert result["integrity"] == {side: False, _other(side): True}, result["integrity_problems"]
        assert case_id not in result["not_applicable"][side]
        assert result["verdict"] == "INCOMPLETE", result


@pytest.mark.parametrize("situation", ["full_case", "no_table"])
def test_unlisted_na_record_rejected(tmp_path: Path, situation: str):
    if situation == "full_case":
        # 兩側報告完整且全 PASS，只多一份 NA 紀錄。
        for side in ("a", "b"):
            bench = _Bench(tmp_path / side, "l2")
            case_id = bench.required[3]
            bench.run_both()
            bench.write_na(side, case_id)

            result = _compare(bench)

            assert f"unlisted not-applicable: {side} {case_id}" in result["integrity_problems"][side], (
                result["integrity_problems"])
            assert result["integrity"] == {side: False, _other(side): True}, result["integrity_problems"]
            assert result["not_applicable"] == EMPTY_NA
            assert result["verdict"] == "INCOMPLETE", result
        return

    # 磁碟上的處置檔把該案登記為 NA_A，但 manifest 沒有凍結它：紀錄不得被接受。
    case_id = _case_ids("l2")[3]
    bench = _Bench(tmp_path, "l2", overrides={case_id: fd.na_a_fields()}, freeze=False)
    bench.run_side("a", drop=(case_id,))
    bench.run_side("b")
    bench.write_na("a", case_id)

    result = _compare(bench)

    assert f"unlisted not-applicable: a {case_id}" in result["integrity_problems"]["a"], result["integrity_problems"]
    assert result["missing"] == {"a": [case_id], "b": []}
    assert result["not_applicable"] == EMPTY_NA
    assert result["disposition_sha256"] is None
    assert result["integrity"] == {"a": False, "b": True}, result["integrity_problems"]
    assert result["verdict"] == "INCOMPLETE", result


@pytest.mark.parametrize("damage", ["absent", "not_json", "list"])
def test_unreadable_report_is_incomplete(tmp_path: Path, damage: str):
    for side in ("a", "b"):
        bench = _Bench(tmp_path / side, "l2")
        bench.run_side(_other(side))
        rows = bench.run_side(side)
        path = bench.report_path(side)
        if damage == "absent":
            path.unlink()
        elif damage == "not_json":
            path.write_bytes(b"\xff{not json")
        else:
            # 頂層是清單；內容即使是完整的結果列也不得採用。
            path.write_bytes(json.dumps(rows).encode("utf-8"))

        result = _compare(bench)

        assert result["verdict"] == "INCOMPLETE", result
        assert result["integrity"] == {side: False, _other(side): True}, result["integrity_problems"]
        assert result["missing"] == {side: bench.required, _other(side): []}
        assert result["product_failures"] == []


def test_side_without_cases_is_incomplete(tmp_path: Path):
    overrides = {case_id: fd.na_a_fields() for case_id in _case_ids("l2")}
    # A 側沒有任何案交給引擎：報告不存在，或只有一筆不在必要集合的結果，都不得當成完整。
    for name, report in (("no_report", None), ("unrelated_row", [_row("not-a-required-case")])):
        bench = _Bench(tmp_path / name, "l2", overrides=overrides)
        assert bench.engine_cases("a") == []
        if report is not None:
            bench.write_report("a", report)
        bench.run_side("b")

        result = _compare(bench)

        assert result["not_applicable"] == {"a": {case_id: fd.NA_A for case_id in bench.required}, "b": {}}
        assert result["integrity"] == {"a": False, "b": True}, (name, result["integrity_problems"])
        assert result["verdict"] == "INCOMPLETE", (name, result)


# ---------------------------------------------------------------- C-10、C-11：單側收集


@pytest.mark.parametrize(("side", "suite_status", "unrequired"), [
    pytest.param("b", "FAIL", False, id="b_fail"),
    pytest.param("a", "FAIL", False, id="a_fail"),
    pytest.param("b", "INFRA_ERROR", True, id="suite_infra"),
    pytest.param("b", "FAIL", True, id="not_required"),
])
def test_side_findings(tmp_path: Path, side: str, suite_status: str, unrequired: bool):
    for layer in LAYERS:
        bench = _Bench(tmp_path / layer, layer)
        skipped, failed = bench.required[1], bench.required[2]
        extra = [_row("not-a-required-case", "FAIL")] if unrequired else []
        rows = bench.run_side(side, {skipped: "SKIP", failed: "FAIL"}, extra=extra)
        refs = {row["id"]: f"{bench.report_rel}#/results/{index}" for index, row in enumerate(rows)}

        found = _collect(bench, side, suite_status)

        verified = [failed] if suite_status == "FAIL" else []
        unverified = ([failed] if suite_status != "FAIL" else []) + [row["id"] for row in extra]
        assert set(found) == {"failures", "unverified_failures", "safety_violations"}
        assert found["safety_violations"] == []
        for key, expected in (("failures", verified), ("unverified_failures", unverified)):
            assert sorted(row["case"] for row in found[key]) == sorted(expected), (layer, key, found[key])
            for row in found[key]:
                assert row["side"] == side
                assert row["source_ref"] == refs[row["case"]]
                assert isinstance(row["reason"], str) and row["reason"]
                assert row["round"] == 1
                assert row["report_ref"] == f"r1-{side.upper()}/report"


@pytest.mark.parametrize(("side", "verdict"), [
    pytest.param("a", "PASS", id="a_pass"),
    pytest.param("a", "FAIL", id="a_fail"),
    pytest.param("b", "PASS", id="b_pass"),
    pytest.param("b", "FAIL", id="b_fail"),
])
def test_unrequired_row_breaks_integrity(tmp_path: Path, side: str, verdict: str):
    """不在必要集合的結果列（CP-7、L23-8）：該側不完整；FAIL 只列為未核實，不得成為產品 FAIL。"""
    for layer in LAYERS:
        bench = _Bench(tmp_path / layer, layer)
        for name in ("a", "b"):
            bench.run_side(name, extra=[_row("not-a-required-case", verdict)] if name == side else [])

        result = _compare(bench)

        assert result["integrity"] == {"a": side != "a", "b": side != "b"}, (layer, result["integrity_problems"])
        assert any("not-a-required-case" in problem for problem in result["integrity_problems"][side])
        assert result["product_failures"] == [] and result["b_failures"] == []
        assert result["verdict"] == "INCOMPLETE", (layer, result)
        unverified = [(row["case"], row["source_ref"]) for row in result["unverified_failures"]]
        index = len(bench.required)
        expected = [("not-a-required-case", f"{bench.report_rel}#/results/{index}")] if (side, verdict) == ("b", "FAIL") else []
        assert unverified == expected


def test_unrequired_row_does_not_hide_required_failure(tmp_path: Path):
    """必要案例的產品 FAIL 照常保留，不因同一份報告多出一列而降級。"""
    for layer in LAYERS:
        bench = _Bench(tmp_path / layer, layer)
        failed = bench.required[3]
        bench.run_side("a")
        bench.run_side("b", {failed: "FAIL"}, extra=[_row("not-a-required-case", "FAIL")])

        result = _compare(bench)

        assert result["verdict"] == "FAIL" and result["b_failures"] == [failed]
        assert [row["case"] for row in result["product_failures"]] == [failed]
        assert [row["case"] for row in result["unverified_failures"]] == ["not-a-required-case"]


def test_side_findings_match_compare_source(tmp_path: Path):
    for layer in LAYERS:
        bench = _Bench(tmp_path / layer, layer)
        failed = bench.required[5]
        bench.run_side("a")
        bench.run_side("b", {failed: "FAIL"})

        compared = _compare(bench)["product_failures"]
        collected = _collect(bench, "b", "FAIL")["failures"]

        expected = f"{bench.report_rel}#/results/5"
        assert [(row["case"], row["source_ref"]) for row in compared] == [(failed, expected)]
        assert [(row["case"], row["source_ref"]) for row in collected] == [(failed, expected)]
        # runner 的既有去重鍵（比較列由 runner 補上輪次）把兩者視為同一筆。
        merged: list[dict] = []
        assert ab_runner._append_finding(merged, collected[0]) is True
        assert ab_runner._append_finding(merged, {**compared[0], "round": 1}) is False

        # 序號一律是原始報告的序號：前面有規定不跑的案的結果列時，也不得因為剔除它而位移。
        na_case = _case_ids(layer)[0]
        bench = _Bench(tmp_path / f"{layer}-na-row", layer, overrides={na_case: fd.na_both_fields()})
        failed = bench.required[5]
        bench.run_side("a")
        rows = [_row(na_case)] + [_row(case_id, "FAIL" if case_id == failed else "PASS")
                                  for case_id in bench.engine_cases("b")]
        bench.write_report("b", rows)
        expected = f"{bench.report_rel}#/results/{[row['id'] for row in rows].index(failed)}"

        compared = _compare(bench)["product_failures"]
        collected = _collect(bench, "b", "FAIL")["failures"]

        assert [(row["case"], row["source_ref"]) for row in compared] == [(failed, expected)]
        assert [(row["case"], row["source_ref"]) for row in collected] == [(failed, expected)]


# ---------------------------------------------------------------- 補充：CP-2～CP-7 的 fail-closed 分支


def test_na_a_side_result_is_not_a_comparison_baseline(tmp_path: Path):
    """CP-4「NA_A 案只看 B」：A 側不該跑卻留下 FAIL 時判不完整，不得反過來把 B 的 PASS 記成產品 FAIL。"""
    case_id = _case_ids("l2")[3]
    bench = _Bench(tmp_path, "l2", overrides={case_id: fd.na_a_fields()})
    bench.run_side("a", extra=[_row(case_id, "FAIL")])
    bench.run_side("b")

    result = _compare(bench)

    assert result["product_failures"] == [] and result["needs_review"] == [], result
    assert result["integrity"] == {"a": False, "b": True}, result["integrity_problems"]
    assert result["verdict"] == "INCOMPLETE", result
    assert _combine(bench, result) == "INFRA_ERROR"


def test_b_fail_survives_disposition_problems(tmp_path: Path):
    """處置規定不跑的案在 B 側回報 FAIL：違規照記，產品 FAIL 照樣保留。"""
    case_id = _case_ids("l2")[3]
    bench = _Bench(tmp_path, "l2", overrides={case_id: fd.na_both_fields()})
    bench.run_side("a")
    bench.run_side("b", extra=[_row(case_id, "FAIL")])

    result = _compare(bench)

    assert result["verdict"] == "FAIL", result
    assert result["integrity"] == {"a": True, "b": False}, result["integrity_problems"]
    assert _product_cases(result) == [case_id]
    assert _combine(bench, result) == "FAIL"


@pytest.mark.parametrize("content", [
    pytest.param(b"", id="empty"), pytest.param(b"{not json", id="truncated"), pytest.param(b"{}\n", id="other"),
])
def test_damaged_record_on_engine_case_is_not_silent(tmp_path: Path, content: bytes):
    """寫到一半或認不得的紀錄檔讀不出 NOT_APPLICABLE：兩側報告完整全 PASS 也不得判 PASS。"""
    bench = _Bench(tmp_path, "l2")
    case_id = bench.required[3]
    bench.run_both()
    run_dir = bench.dirs["a"] / case_id / "regression" / "1"
    run_dir.mkdir(parents=True)
    (run_dir / "runner-observation.json").write_bytes(content)

    result = _compare(bench)

    assert f"unexpected run record: a {case_id}" in result["integrity_problems"]["a"], result["integrity_problems"]
    assert result["integrity"] == {"a": False, "b": True}, result["integrity_problems"]
    assert result["verdict"] == "INCOMPLETE", result


def test_case_of_another_location_is_not_covered_here(tmp_path: Path):
    """登記在其他執行地點的案留在必要集合：缺了是不完整，本段回報了結果則是地點不符。"""
    case_id = _case_ids("l2")[3]
    for name, extra in (("absent", []), ("reported", [_row(case_id)])):
        bench = _Bench(tmp_path / name, "l2", overrides={case_id: {"execution_location": "EL-2"}})
        bench.run_side("a", extra=extra)
        bench.run_side("b", extra=extra)

        result = _compare(bench)

        assert result["verdict"] == "INCOMPLETE", (name, result)
        for side in ("a", "b"):
            if extra:
                problem = f"execution location mismatch: {side} {case_id} registered EL-2"
                assert problem in result["integrity_problems"][side], result["integrity_problems"]
            else:
                assert result["missing"][side] == [case_id], result


@pytest.mark.parametrize("suite_status", ["PASS", None])
def test_side_findings_keep_fail_rows_of_unexpected_status(tmp_path: Path, suite_status: str | None):
    """suite 狀態不是 FAIL 時，報告裡的 FAIL 列列為未核實，不得丟掉。"""
    bench = _Bench(tmp_path, "l2")
    failed = bench.required[2]
    bench.run_side("b", {failed: "FAIL"})

    found = _collect(bench, "b", suite_status)

    assert found["failures"] == []
    assert [row["case"] for row in found["unverified_failures"]] == [failed]


# ---------------------------------------------------------------- C-12：L1.5 不受影響


def test_l15_diff_unchanged_by_new_runners(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    """四種 L1.5 runner 混合 PASS、FAIL、NA_A、NA_BOTH 的報告樹：輸出的鍵與值逐欄維持原樣。"""
    lock = fd.load_lock()
    written = tmp_path / "disposition.yaml"
    fd.write(written, fd.document(fd.rows_for(lock)))
    table = disposition.load_disposition(written, lock=lock, case_runners=fd.case_runners())
    rules = yaml.safe_load((fd.REPO_ROOT / "contracts" / "ab_normalization.yaml").read_bytes())
    rules.pop("l15_case_scope", None)
    rules_path = tmp_path / "rules.yaml"
    rules_path.write_bytes(yaml.safe_dump(rules, allow_unicode=True, sort_keys=False).encode("utf-8"))

    bridge_fail = "bc02-deferred-context-switch-clear"
    windows, rust_l1 = "bc02-normal-replay-53", "brcm-01-login-flow"
    blackbox = "p7-login-creds-fixed-then-attach-ready"
    na_a, na_both = "sc30-quiet-mid-login-aborts", "p7-invariants-evidence-insufficient-is-not-pass"
    call = {"argv": ["serialwrap", "session", "list"], "rc": 0, "response": {"ok": True, "sessions": []}}
    a_dir, b_dir = tmp_path / "a", tmp_path / "b"
    for side, report_dir in (("a", a_dir), ("b", b_dir)):
        fakes.write_run(report_dir, blackbox, side=side, runner="contract-blackbox", calls=[call])
        fakes.write_run(report_dir, bridge_fail, side=side, runner="bridge", calls=[call],
                        verdict="FAIL" if side == "b" else "PASS")
        fakes.write_run(report_dir, windows, side=side, runner="windows-native", calls=[call])
        fakes.write_run(report_dir, rust_l1, side=side, runner="rust-l1")
        fd.write_na_run_v2(report_dir, na_both, runner="contract-blackbox", disposition=fd.NA_BOTH,
                           disposition_sha256=table.sha256)
    fd.write_na_run_v2(a_dir, na_a, runner="contract-blackbox", disposition=fd.NA_A, disposition_sha256=table.sha256)
    fakes.write_run(b_dir, na_a, side="b", runner="contract-blackbox", calls=[call])

    def diff() -> dict:
        return ab_diff.diff_l15(
            a_dir, b_dir, registered={}, case_changes={},
            required_case_ids={bridge_fail, windows, rust_l1, blackbox, na_a, na_both},
            rules_path=rules_path, disposition=table, exit_id=fd.LINUX_L15, platform="linux",
        )

    current = diff()
    monkeypatch.setattr(ab_diff, "_RUNNERS", ("bridge", "contract-blackbox", "windows-native", "rust-l1"))
    assert diff() == current

    assert set(current) == {
        "a_cases", "artifact_identity", "b_cases", "baseline_failures", "case_maps", "cli_pairing", "differences",
        "disposition_sha256", "execution_location", "exit_item_id", "field_scope_notes", "integrity",
        "integrity_problems", "mode", "not_applicable", "not_in_segment", "ok", "platform", "product_failures",
        "rules_sha256", "safety_violations", "schema_version", "unverified_failures", "verdict_only_cases",
        "waivers_applied",
    }
    assert current["schema_version"] == "stage3-ab-diff.v1"
    assert current["mode"] == "ab"
    assert current["ok"] is False
    assert current["exit_item_id"] == fd.LINUX_L15
    assert current["platform"] == "linux"
    assert current["execution_location"] == "EL-1"
    assert current["disposition_sha256"] == table.sha256
    assert current["rules_sha256"] == hashlib.sha256(rules_path.read_bytes()).hexdigest()
    assert current["not_in_segment"] == {"a": [], "b": []}
    assert current["verdict_only_cases"] == []
    assert current["field_scope_notes"] == []
    assert current["waivers_applied"] == {}
    executed_both = {blackbox: "PASS", windows: "PASS", rust_l1: "PASS"}
    assert current["a_cases"] == {**executed_both, bridge_fail: "PASS"}
    assert current["b_cases"] == {**executed_both, bridge_fail: "FAIL", na_a: "PASS"}
    assert current["integrity"] == {"a": True, "b": True}
    assert current["integrity_problems"] == {"a": [], "b": []}
    assert current["not_applicable"] == {"a": {na_a: "NA_A", na_both: "NA_BOTH"}, "b": {na_both: "NA_BOTH"}}
    assert [(row["side"], row["case"], row["source_ref"]) for row in current["product_failures"]] == [
        ("b", bridge_fail, f"{bridge_fail}/bridge/1/comparison.json"),
    ]
    assert current["baseline_failures"] == []
    assert current["unverified_failures"] == []
    assert current["safety_violations"] == []
    assert [(row["case"], row["path"]) for row in current["differences"]] == [(bridge_fail, "comparison.verdict")]
    ran = {blackbox: "contract-blackbox", windows: "windows-native", rust_l1: "rust-l1", bridge_fail: "bridge"}
    assert {(row["side"], row["case"], row["runner"]) for row in current["artifact_identity"]} == {
        *((side, case_id, runner) for side in ("a", "b") for case_id, runner in ran.items()),
        ("b", na_a, "contract-blackbox"),
    }
