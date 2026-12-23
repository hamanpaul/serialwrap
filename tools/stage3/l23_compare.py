"""L2／L3 逐案比較、NA 紀錄與單側 FAIL 收集（T6-2 L2／L3 接線設計 §2.11，CP-1～CP-8）。

引擎的逐案結果在側別報告目錄的 ``testpilot/report.json``（L2）或 ``realhw/report.json``（L3）；處置規定本側
不跑的案，由 adapter 寫 ``<案>/<runner>/1/runner-observation.json``。本模組只讀這些檔案：不寫檔、不啟動任何
命令。計分沿用 ``ab_verdict.compare_l2_reports``，NA 紀錄的接受條件沿用 ``ab_diff._classify_side``
（DP-6、DP-10、EL-6）；處置只取自 run manifest 凍結的處置檔，沒有凍結時不接受任何 NA 紀錄。
"""

from __future__ import annotations

import hashlib
import json
from collections.abc import Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from tools.stage3 import ab_diff, ab_verdict
from tools.stage3 import disposition as _disposition
from tools.stage3.reason_codes import HarnessError
from tools.stage3.safe_text import token_label


# 層 → 側別報告目錄內的引擎報告（CP-1；與兩個 adapter 的 REPORT_SUBDIR 相同）。
_REPORT_PATHS = {"l2": "testpilot/report.json", "l3": "realhw/report.json"}
_SIDES = ("a", "b")


def _harness(detail: str) -> HarnessError:
    return HarnessError("HARNESS_COMPARATOR_ERROR", detail)


def _report_path(layer: Any) -> str:
    if not isinstance(layer, str) or layer not in _REPORT_PATHS:
        raise _harness("L2／L3 比較只接受 l2 或 l3 層")
    return _REPORT_PATHS[layer]


def _check_required(required_case_ids: Any) -> set[str]:
    if (not isinstance(required_case_ids, set) or not required_case_ids
            or any(not isinstance(case_id, str) or not case_id for case_id in required_case_ids)):
        raise _harness("required_case_ids 必須為非空字串集合")
    return set(required_case_ids)


def _read_report(report_dir: Path, relative: str) -> tuple[dict[str, Any], str | None]:
    """CP-1：回傳（報告, SHA256）。位元組只讀一次，雜湊與解析用同一份；讀不到或不是 JSON 物件一律當成空報告，
    交給完整性檢查判定，不拋例外。"""
    path = report_dir / relative
    try:
        if not path.is_file():
            return {}, None
        data = path.read_bytes()
    except OSError:
        return {}, None
    digest = hashlib.sha256(data).hexdigest()
    try:
        document = json.loads(data.decode("utf-8"))
    except (ValueError, RecursionError):
        return {}, digest
    return (document if isinstance(document, dict) else {}), digest


def _result_rows(report: Mapping[str, Any]) -> list[Any]:
    results = report.get("results")
    return results if isinstance(results, list) else []


def _row_case(item: Any) -> str | None:
    case_id = item.get("id") if isinstance(item, Mapping) else None
    return case_id if isinstance(case_id, str) else None


@dataclass(frozen=True)
class _Plan:
    """兩側每個必要案在本段的處置；沒有凍結處置表時全部是交給引擎，出口、平台與處置檔 SHA 為 None。"""

    exit_id: str | None
    platform: str | None
    location: str
    sha256: str | None
    kinds: Mapping[str, Mapping[str, str]]
    na_codes: Mapping[str, Mapping[str, str]]
    locations: Mapping[str, str]
    runners: Mapping[str, str]


def _plan(manifest: Any, required: set[str], frozen_cases: Mapping[str, Mapping[str, Any]]) -> _Plan:
    """與 ``diff_l15`` 的 ``frozen_manifest`` 接法相同：有凍結處置檔才採用 manifest 的出口、平台與執行地點。"""
    kinds: dict[str, dict[str, str]] = {side: dict.fromkeys(required, ab_diff._KIND_RUN) for side in _SIDES}
    na_codes: dict[str, dict[str, str]] = {side: {} for side in _SIDES}
    try:
        table = _disposition.load_frozen(manifest)
        if table is None:
            return _Plan(None, None, _disposition.DEFAULT_LOCATION, None, kinds, na_codes, {}, {})
        exit_id, platform = manifest.exit_item_id, manifest.platform
        location = _disposition.check_engine_location(manifest.execution_location)
        exit_rows = table.exit_rows(exit_id, platform)
        if required - set(exit_rows):
            raise _harness("required_case_ids 含處置表該出口沒有的案")
        for side in _SIDES:
            plan = _disposition.execution_plan(table, exit_id, platform, side, location)
            for case_id in required - set(plan.run_ids):
                if case_id in plan.na_rows:
                    kinds[side][case_id] = ab_diff._KIND_NA
                    na_codes[side][case_id] = plan.na_rows[case_id]
                else:
                    kinds[side][case_id] = ab_diff._KIND_ELSEWHERE
    except _disposition.DispositionError as exc:
        raise _harness(f"凍結的處置檔無效：{type(exc).__name__}") from exc
    locations = {case_id: exit_rows[case_id].location for case_id in required}
    # DP-6：NA 紀錄的 runner 依凍結的 case 列核對。
    runners = _disposition.runner_by_case(list(frozen_cases.values()))
    return _Plan(exit_id, platform, location, table.sha256, kinds, na_codes, locations, runners)


def _judge_dispositions(
    side: str,
    report_dir: Path,
    report: Mapping[str, Any],
    plan: _Plan,
    problems: list[str],
) -> tuple[dict[str, str], frozenset[str]]:
    """CP-2、CP-3：核對本側的 NA 紀錄與引擎報告。

    回傳（被接受的 NA 紀錄 ``{case: 處置碼}``, 本側不列入必要集合的案）。後者除了被接受的案，還含處置規定
    本側不跑、報告卻有結果的案：該側已判不完整，它的結果不可拿來當比較基準。屬於其他地點的案仍列為必要，
    部分案例不得湊成完整。
    """
    kinds = plan.kinds[side]
    runs = ab_diff._load_side(report_dir)
    accepted, _counted = ab_diff._classify_side(
        side, runs, kinds, plan.na_codes[side], plan.sha256, plan.runners, plan.locations, problems,
    )
    # 這兩層的逐案結果只在引擎報告裡；run 目錄出現 NA 紀錄以外的東西（含讀不懂的紀錄）不得無聲略過。
    for case_id, case_runs in sorted(runs.items()):
        for run in ab_diff._executed(case_runs):
            ab_diff._add_problem(problems, f"unexpected run record: {side} {token_label(case_id)}")
            for issue in run.problems:
                ab_diff._add_problem(problems, issue)
    reported = {case_id for case_id in map(_row_case, _result_rows(report)) if case_id is not None}
    reported_na: set[str] = set()
    for case_id, kind in sorted(kinds.items()):
        if kind == ab_diff._KIND_NA and not runs.get(case_id):
            ab_diff._add_problem(problems, f"missing required case: {case_id}")
        if case_id not in reported:
            continue
        if kind == ab_diff._KIND_NA:
            ab_diff._add_problem(problems, f"disposition violated: {side} {case_id} executed")
            accepted.pop(case_id, None)
            reported_na.add(case_id)
        elif kind == ab_diff._KIND_ELSEWHERE:
            ab_diff._add_problem(
                problems, f"execution location mismatch: {side} {case_id} registered {plan.locations[case_id]}",
            )
    return accepted, frozenset(accepted) | reported_na


def compare_cases(
    a_dir: Path,
    b_dir: Path,
    *,
    required_case_ids: set[str],
    frozen_manifest: Any,
    frozen_cases: Mapping[str, Mapping[str, Any]],
    registered_case_changes: Mapping[str, str],
    now: str,
) -> dict[str, Any]:
    """L2／L3 的逐案比較；輸出可直接交給 ``ab_verdict.combine``（``kind: cases``）。

    ``a_dir``／``b_dir`` 是兩側的 suite 報告目錄。層、出口、平台、執行地點與處置表取自 ``frozen_manifest``；
    ``frozen_cases`` 是 ``{case: cases.yaml 列}``。``now``（CP-8）由呼叫端給本次執行的 ``started_at``，
    兩輪一致。產品 FAIL 一定保留；任一側不完整時結果不會是 PASS。
    """
    relative = _report_path(getattr(frozen_manifest, "layer", None))
    required = _check_required(required_case_ids)
    if not isinstance(frozen_cases, Mapping):
        raise _harness("frozen_cases 必須是 {case: cases.yaml 列} 的映射")
    try:
        roots = {"a": Path(a_dir).resolve(), "b": Path(b_dir).resolve()}
    except (TypeError, ValueError, OSError) as exc:
        raise _harness(f"A/B 報告路徑無效：{type(exc).__name__}") from exc
    if roots["a"] == roots["b"] or roots["a"] in roots["b"].parents or roots["b"] in roots["a"].parents:
        raise _harness("A、B 報告目錄相同或互為祖先")
    plan = _plan(frozen_manifest, required, frozen_cases)

    reports: dict[str, dict[str, Any]] = {}
    digests: dict[str, str | None] = {}
    problems: dict[str, list[str]] = {"a": [], "b": []}
    accepted: dict[str, dict[str, str]] = {}
    skipped: dict[str, frozenset[str]] = {}
    for side in _SIDES:
        reports[side], digests[side] = _read_report(roots[side], relative)
        accepted[side], skipped[side] = _judge_dispositions(side, roots[side], reports[side], plan, problems[side])

    result = ab_verdict.compare_l2_reports(
        reports["a"], reports["b"],
        required_case_ids=required,
        cases=frozen_cases,
        registered_case_changes=registered_case_changes,
        now=now,
        a_report_ref=relative,
        b_report_ref=relative,
        not_applicable=skipped,
        reject_unrequested=True,
    )
    for side in _SIDES:
        for problem in problems[side]:
            ab_diff._add_problem(result["integrity_problems"][side], problem)
        result["integrity"][side] = result["integrity"][side] and not problems[side]
    # 比較器的判定算在併入處置問題之前：產品 FAIL 保留，其餘只要有一側不完整就是 INCOMPLETE。
    if result["verdict"] != ab_verdict.FAIL and not all(result["integrity"].values()):
        result["verdict"] = ab_verdict.INCOMPLETE
    result.update({
        "kind": "cases",
        "exit_item_id": plan.exit_id,
        "platform": plan.platform,
        "execution_location": plan.location,
        "disposition_sha256": plan.sha256,
        "not_applicable": {side: dict(sorted(accepted[side].items())) for side in _SIDES},
        "reports": {side: {"sha256": digests[side]} for side in _SIDES},
    })
    return result


def collect_side_findings(
    report_dir: Path,
    *,
    layer: str,
    side: str,
    suite_status: str,
    required_case_ids: set[str],
    round: int | None = None,
    report_ref: str | None = None,
) -> dict[str, list]:
    """CP-7：不依賴另一側報告，收集本側引擎報告中的 FAIL；鍵同 ``ab_diff.collect_side_findings``。

    只有 suite 狀態是 FAIL、而且案例屬於必要集合的 FAIL 列算已核實；其他 FAIL 列一律列為未核實，不丟掉。
    ``source_ref`` 與 ``compare_cases`` 同一寫法（原始報告的序號），runner 的去重鍵才會合併。
    安全違規固定為空：這兩層的逐案結果沒有安全欄位（D7：1.0.0 接受未檢查）。
    """
    relative = _report_path(layer)
    if side not in _SIDES:
        raise _harness("side 必須是小寫 a 或 b")
    required = _check_required(required_case_ids)
    if (round is None) != (report_ref is None):
        raise _harness("round 與 report_ref 必須同時提供或同時省略")
    extra: dict[str, Any] = {}
    if round is not None:
        if isinstance(round, bool) or not isinstance(round, int) or round <= 0:
            raise _harness("round 必須是正整數")
        extra = {"round": round, "report_ref": ab_verdict._validated_report_ref(report_ref, side.upper())}
    try:
        root = Path(report_dir).resolve()
    except (TypeError, ValueError, OSError) as exc:
        raise _harness(f"報告目錄參數無效：{type(exc).__name__}") from exc

    report, _digest = _read_report(root, relative)
    failures: list[dict[str, Any]] = []
    unverified: list[dict[str, Any]] = []
    for index, item in enumerate(_result_rows(report)):
        case_id = _row_case(item)
        if case_id is None or item.get("verdict") != ab_verdict.FAIL:
            continue
        reason = str(item.get("reason") or ab_verdict.FAIL)
        row = {**ab_verdict._l2_failure(case_id, item, index, reason, relative), "side": side, **extra}
        verified = suite_status == ab_verdict.FAIL and case_id in required
        (failures if verified else unverified).append(row)
    return {"failures": failures, "unverified_failures": unverified, "safety_violations": []}


__all__ = [
    "collect_side_findings",
    "compare_cases",
]
